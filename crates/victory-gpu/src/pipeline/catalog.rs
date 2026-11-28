//! The pipeline catalog (`VICTORY_PIPELINE_CATALOG`, on unless `0`): every
//! pipeline the title asks for, through the methods we make pipelines of
//! and through those we refuse (device method 0x1c8's precompiled pieces,
//! 0x218's declined ones: `crate::pieces`), and every program in them, kept
//! across runs, so that normal play builds up a full list of what the title
//! wants and what came of it: which programs, root signature and state, made,
//! refused or failed, how often drawn, first and last run seen; per program
//! what it reads and writes, which special operations it uses, whether it
//! translates (and why not) and its neighbours in the frame.
//!
//! Three files, all of the title's own data (names, hashes, what its
//! programs read), in the cache folder and the run's log folder, never in
//! the repository:
//! - `pipeline-catalog.txt` beside the pipeline book (`known`): a line per
//!   run (`R`), pipeline (`P`) and program (`S`), tab-separated. Read on the
//!   catalog's own thread at the start; rewritten whole (into a file beside
//!   it, then renamed) when something new was noted, at most every
//!   [`WRITE_EVERY`], and at the end of the run.
//! - `pipeline-manifest.txt` beside it: the same as readable blocks, one per
//!   pipeline and per program; at most every [`MANIFEST_EVERY`] and at the end.
//! - `pipelines-<stamp>.txt` in the run's log folder: the run's totals, then
//!   the blocks of what the run met first (`victory report` reads it).
//!
//! The cost on the title's threads: a hash of the pipeline's key and a map
//! insert per creation, under a lock no draw takes; one atomic add per draw
//! (`super::drawn`); a thread-local per bind (`super::bound`). Programs are
//! looked at once each, on the catalog's thread, at most [`LOOK_BUDGET`]
//! each [`TICK`].

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use super::Shader;
use super::make::Pending;
use crate::insight::drops::Standing;
use crate::object::This;

const STORE: &str = "pipeline-catalog.txt";
const MANIFEST: &str = "pipeline-manifest.txt";
/// Neighbours kept of a program, before it and after it.
const NEIGHBOURS: usize = 4;
const TICK: Duration = Duration::from_secs(5);
const WRITE_EVERY: Duration = Duration::from_secs(120);
const MANIFEST_EVERY: Duration = Duration::from_secs(600);
const LOOK_BUDGET: Duration = Duration::from_millis(50);
/// Lines of each list in the run's totals.
const TOP: usize = 12;

/// Whether the catalog is kept (`VICTORY_PIPELINE_CATALOG`, on unless `0`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_CATALOG").is_none_or(|v| v != "0"))
}

/// What earlier runs recorded of a pipeline or program.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Earlier {
    first: u32,
    last: u32,
    runs: u32,
    created: u64,
    drawn: u64,
    outcome: &'static str,
}

/// The outcomes the catalog writes, as kept (one of these, or `other`).
const OUTCOMES: [&str; 9] =
    ["made", "refused", "declined", "pieces-not-understood", "left-out", "host-refused", "untranslated", "not-drawn", "being-made"];

fn token(outcome: &str) -> &'static str {
    OUTCOMES.iter().find(|o| **o == outcome).copied().unwrap_or("other")
}

/// One pipeline the title asked for, as the writer keeps it: what it
/// asked (fixed), what earlier runs recorded, and this run's part.
#[derive(Clone, Default)]
struct Pipe {
    method: u16,
    /// The root signature's hash and size, `-` for none.
    root: Arc<str>,
    /// `stage:hash` of each program, `,`-separated; `-` for none.
    programs: Arc<str>,
    /// `GraphicsState::summary`, `-` for none.
    state: Arc<str>,
    /// A refused method's pieces as `crate::pieces` reads them; `-`.
    pieces: Arc<str>,
    earlier: Option<Earlier>,
    /// This run's, shared with the title's side; `None` while not met.
    now: Option<Arc<Now>>,
}

/// A pipeline's part of this run, counted on the title's side without the
/// writer: its number, creations, draws (the counter its title pipelines
/// add to), its host side and what came of it.
#[derive(Default)]
struct Now {
    number: u32,
    created: AtomicU64,
    draws: Arc<AtomicU64>,
    host: OnceLock<Weak<Pending>>,
    /// 1 + an index into [`OUTCOMES`]; 0: none yet.
    outcome: AtomicU8,
}

impl Now {
    fn outcome(&self) -> Option<&'static str> {
        let n = self.outcome.load(Ordering::Relaxed) as usize;
        n.checked_sub(1).and_then(|i| OUTCOMES.get(i).copied())
    }

    fn set_outcome(&self, outcome: &str) {
        if let Some(i) = OUTCOMES.iter().position(|o| *o == outcome) {
            self.outcome.store(i as u8 + 1, Ordering::Relaxed);
        }
    }
}

/// One program (shader container) as the writer keeps it, by its hash.
#[derive(Clone, Default)]
struct Program {
    stage: Arc<str>,
    name: Arc<str>,
    /// `translated`, `fails: <why>`; empty while not asked.
    translation: Arc<str>,
    /// What it wants, items ` ; `-separated (empty until looked at).
    facts: Arc<str>,
    before: Vec<String>,
    after: Vec<String>,
    earlier: Option<Earlier>,
    /// This run's, once met.
    now: Option<Arc<ProgNow>>,
}

/// A program's part of this run: its container, and what the title's side
/// learns of it (why it does not translate, its neighbours).
struct ProgNow {
    shader: Arc<Shader>,
    seen: Mutex<ProgSeen>,
}

#[derive(Default)]
struct ProgSeen {
    failure: Option<String>,
    before: Vec<String>,
    after: Vec<String>,
}

/// Adds `hash` to a list of neighbours, if it is not full and not there.
fn add(list: &mut Vec<String>, hash: &str) {
    if list.len() < NEIGHBOURS && !list.iter().any(|h| h == hash) {
        list.push(hash.to_owned());
    }
}

/// An outcome's class: made, refused, failed or not drawn.
fn class(outcome: &str) -> &'static str {
    match outcome {
        "made" => "made",
        "refused" | "declined" | "pieces-not-understood" | "left-out" => "refused",
        "host-refused" | "untranslated" => "failed",
        _ => "not_drawn",
    }
}

/// Whether an outcome says what came of a pipeline (not only that it waits).
fn decided(outcome: &str) -> bool {
    !matches!(outcome, "not-drawn" | "being-made" | "")
}

/// A pipeline's numbers over all runs.
struct View {
    first: u32,
    last: u32,
    runs: u32,
    created: u64,
    drawn: u64,
    created_now: u64,
    drawn_now: u64,
    outcome: &'static str,
}

impl Pipe {
    fn seen(&self) -> bool {
        self.now.is_some()
    }

    fn created_now(&self) -> u64 {
        self.now.as_ref().map_or(0, |n| n.created.load(Ordering::Relaxed))
    }

    fn view(&self, run: u32) -> View {
        let e = self.earlier.as_ref();
        let seen = self.seen();
        let drawn_now = self.now.as_ref().map_or(0, |n| n.draws.load(Ordering::Relaxed));
        let now = self.now.as_ref().and_then(|n| n.outcome());
        let before = e.map(|e| e.outcome);
        let outcome = match (now, before) {
            (Some(n), Some(b)) if !decided(n) && decided(b) => b,
            (Some(n), _) => n,
            (None, Some(b)) => b,
            (None, None) => "not-drawn",
        };
        View {
            first: e.map_or(run, |e| e.first),
            last: if seen { run } else { e.map_or(run, |e| e.last) },
            runs: e.map_or(0, |e| e.runs) + u32::from(seen),
            created: e.map_or(0, |e| e.created) + self.created_now(),
            drawn: e.map_or(0, |e| e.drawn) + drawn_now,
            created_now: self.created_now(),
            drawn_now,
            outcome,
        }
    }

    fn is_new(&self) -> bool {
        self.earlier.is_none() && self.seen()
    }

    fn hashes(&self) -> impl Iterator<Item = &str> {
        hashes(&self.programs)
    }
}

impl Program {
    fn seen(&self) -> bool {
        self.now.is_some()
    }
}

/// The program hashes of a pipeline's `stage:hash,...`.
fn hashes(programs: &str) -> impl Iterator<Item = &str> {
    programs.split(',').filter_map(|p| p.split_once(':').map(|(_, h)| h))
}


/// The writer's catalog: everything known, from earlier runs and this one.
/// Only the writer takes its lock (the catalog's thread, and the end of the
/// run): the title's threads never wait for its formatting or the disk.
#[derive(Default)]
struct Catalog {
    dir: PathBuf,
    /// The store was read (the run's number is known from then on).
    loaded: bool,
    runs: Vec<(u32, String)>,
    pipes: HashMap<[u8; 16], Pipe>,
    programs: HashMap<String, Program>,
    /// Programs met this run and not looked at yet.
    to_look: Vec<String>,
    /// Something new since the last write.
    dirty: bool,
}

impl Catalog {
    /// This run's number: one past the last the store has.
    fn run(&self) -> u32 {
        self.runs.last().map_or(0, |r| r.0) + 1
    }
}

/// The title's side: this run's pipelines and programs, and those met since
/// the writer last took them. Its lock is held for a look-up and an insert
/// per creation, and by the writer only to swap the new ones out ([`sync`]).
#[derive(Default)]
struct Live {
    pipes: HashMap<[u8; 16], Arc<Now>>,
    /// Each of this run's pipelines' programs (`stage:hash,...`), by number.
    numbered: Vec<Arc<str>>,
    programs: HashMap<String, Arc<ProgNow>>,
    fresh: Vec<([u8; 16], Pipe)>,
    fresh_programs: Vec<(String, Arc<ProgNow>)>,
    dirty: bool,
}

struct Kept {
    live: Mutex<Live>,
    book: Mutex<Catalog>,
}

static KEPT: OnceLock<Option<Kept>> = OnceLock::new();

/// The catalog, once the cache folder is known (pipelines created before
/// are not noted).
fn kept() -> Option<&'static Kept> {
    if let Some(k) = KEPT.get() {
        return k.as_ref();
    }
    if !on() {
        return None;
    }
    let dir = super::library::folder()?;
    KEPT.get_or_init(|| {
        // Game-derived: never into the source tree.
        if victory_core::ensure_outside_repo(&dir).is_err() {
            tracing::warn!(dir = %dir.display(), "the pipeline catalog stays off: its folder is inside the repository");
            return None;
        }
        std::thread::Builder::new()
            .name("victory-catalog".into())
            .spawn(background)
            .ok()?;
        Some(Kept { live: Mutex::default(), book: Mutex::new(Catalog { dir, ..Default::default() }) })
    })
    .as_ref()
}

/// Whether the catalog is kept in this run (on, and its folder known).
pub(crate) fn active() -> bool {
    kept().is_some()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn id_of(h: blake3::Hasher) -> [u8; 16] {
    h.finalize().as_bytes()[..16].try_into().unwrap_or_default()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A root signature as the catalog names it.
pub(crate) fn root_text(root: Option<(u64, usize)>) -> String {
    root.map_or_else(|| "-".to_owned(), |(hash, size)| format!("{hash:016x}/{size:#x}"))
}

/// Fields of the store hold no tabs or line ends.
fn plain(text: &str) -> String {
    text.replace(['\t', '\n', '\r'], " ")
}

/// This run's part of pipeline `id`, if met already: one more creation.
fn again(live: &Live, id: &[u8; 16]) -> Option<(Arc<AtomicU64>, u32)> {
    let now = live.pipes.get(id)?;
    now.created.fetch_add(1, Ordering::Relaxed);
    Some((now.draws.clone(), now.number))
}

/// A pipeline met for the first time this run (what it asked: `pipe`,
/// its programs `shaders`); its counter and number.
fn first(live: &mut Live, id: [u8; 16], mut pipe: Pipe, shaders: &[Arc<Shader>], outcome: Option<&str>) -> (Arc<AtomicU64>, u32) {
    let now = Arc::new(Now { number: live.numbered.len() as u32, created: AtomicU64::new(1), ..Default::default() });
    if let Some(o) = outcome {
        now.set_outcome(o);
    }
    live.numbered.push(pipe.programs.clone());
    live.pipes.insert(id, now.clone());
    for s in shaders {
        if !live.programs.contains_key(&s.hash) {
            let p = Arc::new(ProgNow { shader: s.clone(), seen: Mutex::default() });
            live.programs.insert(s.hash.clone(), p.clone());
            live.fresh_programs.push((s.hash.clone(), p));
        }
    }
    pipe.now = Some(now.clone());
    live.fresh.push((id, pipe));
    live.dirty = true;
    (now.draws.clone(), now.number)
}

/// The title created a pipeline of `shaders` through device method
/// `method` with root signature `root`; its host side is `host`. Returns
/// the counter its draws add to and its number in this run's catalog.
pub(crate) fn note(method: u16, root: This, host: &Arc<Pending>, shaders: &[Arc<Shader>]) -> (Arc<AtomicU64>, u32) {
    let Some(k) = kept() else { return (Arc::default(), u32::MAX) };
    let root = crate::root::digest(root);
    let mut h = blake3::Hasher::new();
    h.update(&method.to_le_bytes());
    h.update(&root.map_or(0, |r| r.0).to_le_bytes());
    h.update(host.key().as_bytes());
    let id = id_of(h);
    if let Some(known) = again(&lock(&k.live), &id) {
        return known;
    }
    // New: what it asks for, put in words outside the lock.
    let list: Vec<String> = shaders.iter().map(|s| format!("{}:{}", s.stage, s.hash)).collect();
    let pipe = Pipe {
        method,
        root: root_text(root).into(),
        programs: if list.is_empty() { "-".into() } else { list.join(",").into() },
        state: host.graphics.as_ref().map_or_else(|| "-".into(), |g| g.summary().into()),
        pieces: "-".into(),
        ..Default::default()
    };
    let mut live = lock(&k.live);
    // (Another thread may have met it meanwhile.)
    if let Some(known) = again(&live, &id) {
        return known;
    }
    let (draws, number) = first(&mut live, id, pipe, shaders, None);
    if let Some(now) = live.pipes.get(&id) {
        let _ = now.host.set(Arc::downgrade(host));
    }
    (draws, number)
}

/// The title asked device method `method` for a pipeline we did not make
/// (`outcome`: `refused`, `declined`, ...), with root signature `root` and
/// pieces `pieces` (asked only the first time `id` is met). `id` names
/// what was asked, by content.
pub(crate) fn note_refused(id: [u8; 16], method: u16, root: Option<(u64, usize)>, outcome: &'static str, pieces: impl FnOnce() -> String) {
    let Some(k) = kept() else { return };
    if again(&lock(&k.live), &id).is_some() {
        return;
    }
    let pipe = Pipe {
        method,
        root: root_text(root).into(),
        programs: "-".into(),
        state: "-".into(),
        pieces: plain(&pieces()).into(),
        ..Default::default()
    };
    let mut live = lock(&k.live);
    if again(&live, &id).is_none() {
        first(&mut live, id, pipe, &[], Some(outcome));
    }
}

/// A program does not translate (`super::Shader::translated`).
pub(crate) fn untranslated(hash: &str, error: &str) {
    let Some(k) = kept() else { return };
    let program = {
        let mut live = lock(&k.live);
        live.dirty = true;
        live.programs.get(hash).cloned()
    };
    if let Some(p) = program {
        lock(&p.seen).failure = Some(format!("fails: {}", plain(error).replace(';', ",")));
    }
}

/// Pipeline number `this` of this run was bound for the first time, after
/// number `before` on the same thread: their programs are neighbours.
pub(crate) fn neighbours(before: u32, this: u32) {
    if before == u32::MAX || this == u32::MAX || before == this {
        return;
    }
    let Some(k) = kept() else { return };
    link(&lock(&k.live), before, this);
}

/// Programs of pipeline `this` were bound after those of `before`.
fn link(live: &Live, before: u32, this: u32) {
    let of = |n: u32| -> Vec<&str> { live.numbered.get(n as usize).map(|p| hashes(p).collect()).unwrap_or_default() };
    let (first, then) = (of(before), of(this));
    for h in &then {
        if let Some(p) = live.programs.get(*h) {
            let mut seen = lock(&p.seen);
            first.iter().filter(|f| *f != h).for_each(|f| add(&mut seen.before, f));
        }
    }
    for h in &first {
        if let Some(p) = live.programs.get(*h) {
            let mut seen = lock(&p.seen);
            then.iter().filter(|t| *t != h).for_each(|t| add(&mut seen.after, t));
        }
    }
}

/// The catalog's thread: reads the store, then every [`TICK`] takes in what
/// the title met, looks at new programs and writes what changed.
fn background() {
    // (The thread starts before `kept` has stored the catalog.)
    let k = loop {
        match KEPT.get() {
            Some(Some(k)) => break k,
            Some(None) => return,
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    {
        let mut book = lock(&k.book);
        let text = std::fs::read_to_string(book.dir.join(STORE)).unwrap_or_default();
        merge(&mut book, parse(&text));
        tracing::info!(
            pipelines = book.pipes.len(),
            programs = book.programs.len(),
            run = book.run(),
            "pipeline catalog: what earlier runs asked for is read"
        );
    }
    let (mut wrote, mut manifest) = (Instant::now(), Instant::now());
    loop {
        std::thread::sleep(TICK);
        let mut book = lock(&k.book);
        sync(k, &mut book);
        look(&mut book, LOOK_BUDGET);
        let now = Instant::now();
        if book.dirty && now.duration_since(wrote) >= WRITE_EVERY {
            let whole = now.duration_since(manifest) >= MANIFEST_EVERY;
            write(k, &mut book, whole);
            wrote = now;
            if whole {
                manifest = now;
            }
        }
    }
}

/// Writes the catalog now (`last`: at the end of the run, the manifest too).
pub(crate) fn flush(last: bool) {
    let Some(Some(k)) = KEPT.get() else { return };
    let mut book = lock(&k.book);
    if !book.loaded {
        return;
    }
    if last {
        // (At the end of the run, which waits for it.)
        sync(k, &mut book);
        look(&mut book, Duration::from_millis(300));
    }
    write(k, &mut book, last);
}

/// Takes the title side's new entries into the writer's catalog: a swap
/// under the title side's lock (returned: how long it was held), the merge
/// outside it.
fn sync(k: &Kept, book: &mut Catalog) -> Duration {
    let (fresh, programs, dirty, held) = {
        let mut live = lock(&k.live);
        let began = Instant::now();
        let fresh = std::mem::take(&mut live.fresh);
        let programs = std::mem::take(&mut live.fresh_programs);
        let dirty = std::mem::take(&mut live.dirty);
        (fresh, programs, dirty, began.elapsed())
    };
    book.dirty |= dirty;
    for (id, pipe) in fresh {
        match book.pipes.get_mut(&id) {
            Some(known) => known.now = pipe.now,
            None => {
                book.pipes.insert(id, pipe);
            }
        }
    }
    let Catalog { programs: known, to_look, .. } = book;
    for (hash, now) in programs {
        let p = known.entry(hash.clone()).or_default();
        if p.stage.is_empty() {
            p.stage = now.shader.stage.into();
        }
        if p.facts.is_empty() {
            to_look.push(hash);
        }
        p.now = Some(now);
    }
    held
}

/// What a store's text holds.
#[derive(Default)]
struct Loaded {
    runs: Vec<(u32, String)>,
    pipes: Vec<([u8; 16], Pipe)>,
    programs: Vec<(String, Program)>,
}

fn parse(text: &str) -> Loaded {
    let mut out = Loaded::default();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let n = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        match f.first().copied() {
            Some("R") if f.len() >= 3 => out.runs.push((n(1) as u32, f[2].to_owned())),
            Some("P") if f.len() >= 13 => {
                let mut id = [0u8; 16];
                for (i, b) in id.iter_mut().enumerate() {
                    *b = f[1].get(2 * i..2 * i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()).unwrap_or(0);
                }
                let pipe = Pipe {
                    method: u16::from_str_radix(f[2].trim_start_matches("0x"), 16).unwrap_or(0),
                    root: f[4].into(),
                    programs: f[5].into(),
                    state: f[6].into(),
                    pieces: f[7].into(),
                    earlier: Some(Earlier {
                        first: n(8) as u32,
                        last: n(9) as u32,
                        runs: n(10) as u32,
                        created: n(11),
                        drawn: n(12),
                        outcome: token(f[3]),
                    }),
                    ..Default::default()
                };
                out.pipes.push((id, pipe));
            }
            Some("S") if f.len() >= 11 => {
                let list = |s: &str| -> Vec<String> { s.split(',').filter(|h| !h.is_empty() && *h != "-").map(str::to_owned).collect() };
                let program = Program {
                    stage: f[2].into(),
                    name: f[3].into(),
                    translation: f[4].into(),
                    facts: f[5].into(),
                    before: list(f[6]),
                    after: list(f[7]),
                    earlier: Some(Earlier { first: n(8) as u32, last: n(9) as u32, runs: n(10) as u32, ..Default::default() }),
                    now: None,
                };
                out.programs.push((f[1].to_owned(), program));
            }
            _ => {}
        }
    }
    out
}

/// Takes in what earlier runs recorded, beside what this run noted already.
fn merge(c: &mut Catalog, loaded: Loaded) {
    c.runs = loaded.runs;
    for (id, pipe) in loaded.pipes {
        match c.pipes.get_mut(&id) {
            Some(now) => now.earlier = pipe.earlier,
            None => {
                c.pipes.insert(id, pipe);
            }
        }
    }
    for (hash, program) in loaded.programs {
        match c.programs.get_mut(&hash) {
            Some(now) => {
                now.earlier = program.earlier;
                if now.facts.is_empty() {
                    now.facts = program.facts;
                }
                if now.translation.is_empty() {
                    now.translation = program.translation;
                }
                if now.name.is_empty() {
                    now.name = program.name;
                }
                program.before.iter().for_each(|h| add(&mut now.before, h));
                program.after.iter().for_each(|h| add(&mut now.after, h));
            }
            None => {
                c.programs.insert(hash, program);
            }
        }
    }
    // (Programs known from earlier runs are not looked at again.)
    let programs = &c.programs;
    c.to_look.retain(|h| programs.get(h).is_none_or(|p| p.facts.is_empty()));
    c.loaded = true;
}

/// Looks at the programs met and not looked at yet, for `budget` at most.
fn look(book: &mut Catalog, budget: Duration) {
    let began = Instant::now();
    while began.elapsed() < budget {
        let Some(hash) = book.to_look.pop() else { return };
        let Some(p) = book.programs.get_mut(&hash) else { continue };
        let Some(now) = p.now.clone() else { continue };
        if p.facts.is_empty() {
            p.facts = facts(&now.shader).into();
            p.name = now.shader.name().unwrap_or("").into();
            book.dirty = true;
        }
    }
}

/// What a program wants, as far as its console programs say: one item per
/// fact, ` ; `-separated.
fn facts(shader: &Shader) -> String {
    let Some(programs) = shader.programs() else {
        return "native: no console program known in its container".to_owned();
    };
    if programs.is_empty() {
        return "native: none (a PC container)".to_owned();
    }
    let items: Vec<String> = programs.iter().flat_map(program_facts).collect();
    items.join(" ; ").replace('\t', " ")
}

/// The facts of one console program.
fn program_facts(p: &victory_shader::NativeProgram) -> Vec<String> {
    use victory_shader::native::{ResourceType, RootType, StageIo};
    let code_hash = hex(&blake3::hash(&p.code).as_bytes()[..8]);
    let mut head = format!(
        "native {:?} wave{} vgprs={} code={:#x} B code_hash={code_hash}",
        p.stage,
        if p.wave64 { 64 } else { 32 },
        p.vgprs,
        p.code.len()
    );
    let mut items = Vec::new();
    match &p.io {
        StageIo::Cs(cs) => {
            let _ = write!(head, " threads={}x{}x{} lds={}", cs.threads[0], cs.threads[1], cs.threads[2], cs.lds_bytes());
        }
        StageIo::Ms(ms) => {
            let _ = write!(head, " threads={} outputs={}", ms.threads, ms.outputs.len());
        }
        StageIo::Vs { inputs, outputs } => items.push(format!("vertex inputs={} outputs={}", inputs.len(), outputs.len())),
        StageIo::Ps { inputs, db_shader_control, patches, .. } => items.push(format!(
            "pixel inputs={} targets_exported={} depth_export={} kill={}",
            inputs.len(),
            patches.len(),
            u8::from(db_shader_control & 1 != 0),
            u8::from(db_shader_control >> 6 & 1 != 0)
        )),
        StageIo::None => {}
    }
    items.insert(0, head);
    let used: Vec<String> = p
        .used
        .iter()
        .map(|u| {
            let (kind, reg) = match u.kind {
                ResourceType::Srv => ("srv", 't'),
                ResourceType::Uav => ("uav", 'u'),
                ResourceType::Cbv => ("cbv", 'b'),
                ResourceType::Sampler => ("sampler", 's'),
                ResourceType::Other(_) => ("other", '?'),
            };
            let by = match u.root {
                RootType::Table => format!("table slot {} +{}", u.slot, u.table_offset_dwords),
                RootType::Descriptor => format!("root view slot {}", u.slot),
                RootType::ImmediateSampler => "fixed".to_owned(),
                other => format!("{other:?} slot {}", u.slot),
            };
            let stride = if u.stride != 0 { format!(" stride {}", u.stride) } else { String::new() };
            format!("{kind} {reg}{} {by}{stride}", u.lower_bound)
        })
        .collect();
    let writes = p.used.iter().filter(|u| u.kind == ResourceType::Uav).count();
    if !used.is_empty() {
        items.push(format!("resources ({} read, {writes} writable): {}", used.len() - writes, used.join(", ")));
    }
    let heap = p.layout.iter().any(|r| matches!(r.root, RootType::ResourceHeap | RootType::SamplerHeap));
    let roots: Vec<String> = p.layout.iter().map(|r| format!("{}:{:?}@{}", r.slot, r.root, r.user_data)).collect();
    if !roots.is_empty() {
        items.push(format!(
            "root layout {}{}",
            roots.join(" "),
            if heap { " (picks views from the heap by index)" } else { "" }
        ));
    }
    items.extend(ops(&p.code, p.wave64));
    items
}

/// The special operations of a program's code, and the constants it reads
/// by immediate offsets (`s_buffer_load`, by the SGPRs of its descriptor).
fn ops(code: &[u8], wave64: bool) -> Vec<String> {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(code) else {
        return vec!["code: does not decode".to_owned()];
    };
    let mut counts: BTreeMap<&str, u32> = BTreeMap::new();
    let mut constants: BTreeMap<u32, (u32, u32)> = BTreeMap::new();
    for i in &code {
        let name = i.name().unwrap_or("");
        let w0 = i.words.first().copied().unwrap_or(0);
        let kind = match i.encoding {
            _ if name.contains("atomic") => Some("atomics"),
            _ if name.contains("lane") || name.contains("permute") || name.contains("swizzle") || name.contains("mbcnt") => {
                Some("lane ops")
            }
            Encoding::Vop1 | Encoding::Vop2 | Encoding::Vopc if matches!(w0 & 0x1ff, 0xfa | 0xe9 | 0xea) => Some("dpp"),
            _ if name.contains("saveexec") || name.contains("ballot") || name.starts_with("s_bcnt") => Some("lane masks"),
            Encoding::Ds => Some("lds"),
            _ if name == "s_barrier" => Some("barriers"),
            Encoding::Mimg if name.contains("store") => Some("image stores"),
            Encoding::Mubuf | Encoding::Mtbuf | Encoding::Global | Encoding::Flat if name.contains("store") => Some("buffer stores"),
            Encoding::Scratch => Some("scratch"),
            _ => None,
        };
        if let Some(kind) = kind {
            *counts.entry(kind).or_default() += 1;
        }
        // SMEM (GFX10): sbase in bits 0-5 (in SGPR pairs); the byte offset
        // in the second word's low 21 bits (signed; added to soffset).
        if i.encoding == Encoding::Smem && name.starts_with("s_buffer_load") {
            let dwords = name.rsplit_once("dwordx").and_then(|(_, n)| n.parse().ok()).unwrap_or(1u32);
            let offset = i.words.get(1).map_or(0, |w| ((w << 11) as i32 >> 11).max(0) as u32);
            let e = constants.entry((w0 & 0x3f) * 2).or_insert((u32::MAX, 0));
            e.0 = e.0.min(offset);
            e.1 = e.1.max(offset + 4 * dwords);
        }
    }
    let mut out = Vec::new();
    if !counts.is_empty() {
        let list: Vec<String> = counts.iter().map(|(k, n)| format!("{k} {n}")).collect();
        out.push(format!("operations ({} instructions, wave{}): {}", code.len(), if wave64 { 64 } else { 32 }, list.join(", ")));
    }
    if !constants.is_empty() {
        let list: Vec<String> = constants.iter().map(|(s, (lo, hi))| format!("s[{s}:{}] {lo:#x}..{hi:#x}", s + 3)).collect();
        out.push(format!("constants by offset: {}", list.join(", ")));
    }
    out
}

/// The outcome of a pipeline we make, from its host side (nothing is asked).
fn outcome_of(p: &Pending) -> &'static str {
    match super::make::standing(p) {
        Standing::Made => "made",
        Standing::LeftOut(_) => "left-out",
        Standing::NotTranslated => "untranslated",
        Standing::Refused => "host-refused",
        Standing::BeingMade => "being-made",
        Standing::NotAsked => "not-drawn",
    }
}

/// Writes the store and this run's file (`manifest`: the manifest too).
/// Only the swap of what the title met since the last write takes the
/// title side's lock ([`sync`]); the rest is the writer's.
fn write(k: &Kept, book: &mut Catalog, manifest: bool) {
    let began = Instant::now();
    let held = sync(k, book);
    refresh(book);
    book.dirty = false;
    let stamp = victory_core::logging::stamp();
    let store = store_text(book, stamp);
    let mut wrote = vec![write_whole(&book.dir.join(STORE), &store)];
    if manifest {
        wrote.push(write_whole(&book.dir.join(MANIFEST), &manifest_text(book)));
    }
    if let Some(logs) = victory_core::logging::folder() {
        let at = logs.join(format!("pipelines-{stamp}.txt"));
        wrote.push(write_whole(&at, &run_text(book, stamp)));
    }
    if let Some(Err(e)) = wrote.into_iter().find(Result::is_err) {
        tracing::warn!(error = %e, "pipeline catalog: a file could not be written");
    }
    tracing::info!(
        ms = began.elapsed().as_millis() as u64,
        lock_held_us = held.as_micros() as u64,
        bytes = store.len(),
        "pipeline catalog written"
    );
}

/// Writes `text` into a file beside `at`, then renames it over `at`.
fn write_whole(at: &Path, text: &str) -> std::io::Result<()> {
    let next = at.with_extension("txt.new");
    std::fs::write(&next, text)?;
    std::fs::rename(&next, at)
}

/// This run's outcomes from the host side (kept in each pipeline's part,
/// for when the title has let it go), and its programs' translations and
/// neighbours, into the writer's catalog.
fn refresh(book: &mut Catalog) {
    for pipe in book.pipes.values() {
        if let Some(now) = &pipe.now
            && let Some(p) = now.host.get().and_then(Weak::upgrade)
        {
            now.set_outcome(outcome_of(&p));
        }
    }
    for p in book.programs.values_mut() {
        let Some(now) = p.now.clone() else { continue };
        let seen = lock(&now.seen);
        if let Some(failure) = &seen.failure {
            p.translation = failure.as_str().into();
        } else if p.translation.is_empty() && matches!(now.shader.translated.get(), Some(Some(_))) {
            p.translation = "translated".into();
        }
        seen.before.iter().for_each(|h| add(&mut p.before, h));
        seen.after.iter().for_each(|h| add(&mut p.after, h));
    }
}

fn store_text(c: &Catalog, stamp: &str) -> String {
    let run = c.run();
    let mut out = String::with_capacity(c.pipes.len() * 200 + c.programs.len() * 300);
    out.push_str("# VIctory pipeline catalog 1: R run stamp | P id method outcome root programs state pieces first last runs created drawn | S hash stage name translation facts before after first last runs\n");
    for (n, s) in &c.runs {
        let _ = writeln!(out, "R\t{n}\t{s}");
    }
    let _ = writeln!(out, "R\t{run}\t{stamp}");
    let mut ids: Vec<&[u8; 16]> = c.pipes.keys().collect();
    ids.sort_unstable();
    for id in ids {
        let p = &c.pipes[id];
        let v = p.view(run);
        let _ = writeln!(
            out,
            "P\t{}\t{:#x}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            hex(id),
            p.method,
            v.outcome,
            p.root,
            p.programs,
            p.state,
            p.pieces,
            v.first,
            v.last,
            v.runs,
            v.created,
            v.drawn
        );
    }
    let mut hashes: Vec<&String> = c.programs.keys().collect();
    hashes.sort_unstable();
    for h in hashes {
        let p = &c.programs[h];
        let e = p.earlier.as_ref();
        let seen = p.seen();
        let _ = writeln!(
            out,
            "S\t{h}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            plain(&p.stage),
            plain(&p.name),
            p.translation,
            p.facts,
            if p.before.is_empty() { "-".to_owned() } else { p.before.join(",") },
            if p.after.is_empty() { "-".to_owned() } else { p.after.join(",") },
            e.map_or(run, |e| e.first),
            if seen { run } else { e.map_or(run, |e| e.last) },
            e.map_or(0, |e| e.runs) + u32::from(seen)
        );
    }
    out
}

/// A program as the blocks name it: its name and hash, else stage and hash.
fn label(c: &Catalog, hash: &str) -> String {
    match c.programs.get(hash) {
        Some(p) if !p.name.is_empty() => format!("{} ({hash})", p.name),
        Some(p) if !p.stage.is_empty() => format!("{} {hash}", p.stage),
        _ => hash.to_owned(),
    }
}

/// The programs whose console code has each hash (`code_hash=` in their
/// facts), for the pieces of refused pipelines.
fn by_code(c: &Catalog) -> HashMap<&str, &str> {
    let mut map = HashMap::new();
    for (hash, p) in &c.programs {
        for part in p.facts.split("code_hash=").skip(1) {
            if let Some(code) = part.get(..16) {
                map.insert(code, hash.as_str());
            }
        }
    }
    map
}

/// The code pieces of a refused pipeline (`#hash` and `~hash` in its
/// pieces) and the programs they are, where known: (pieces, found).
fn matched<'a>(pieces: &str, codes: &HashMap<&str, &'a str>) -> (usize, Vec<&'a str>) {
    let mut n = 0;
    let mut found = Vec::new();
    for item in pieces.split(' ').filter(|i| i.contains(".code=")) {
        n += 1;
        let hashes = item.split(['#', '~']).skip(1).filter_map(|h| h.get(..16));
        if let Some(p) = hashes.filter_map(|h| codes.get(h)).next() {
            found.push(*p);
        }
    }
    (n, found)
}

fn method_name(method: u16) -> &'static str {
    match method {
        0x50 => "graphics",
        0x58 => "compute",
        0x1f0 => "compute with extensions",
        0x218 => "compute from pieces",
        0x1c8 => "pipeline from precompiled pieces",
        0x2b0 => "stream",
        _ => "other",
    }
}

fn pipe_block(c: &Catalog, id: &[u8; 16], p: &Pipe, codes: &HashMap<&str, &str>, out: &mut String) {
    let v = p.view(c.run());
    let _ = writeln!(out, "pipeline {}  method {:#x} ({})  {}", hex(id), p.method, method_name(p.method), v.outcome);
    if &*p.programs != "-" {
        let labels: Vec<String> = p
            .programs
            .split(',')
            .map(|sp| match sp.split_once(':') {
                Some((stage, h)) => format!("{stage} {}", label(c, h)),
                None => sp.to_owned(),
            })
            .collect();
        let _ = writeln!(out, "  programs: {}", labels.join(" | "));
    }
    let _ = writeln!(out, "  root: {}", p.root);
    if &*p.state != "-" {
        let _ = writeln!(out, "  state: {}", p.state);
    }
    if &*p.pieces != "-" {
        let _ = writeln!(out, "  pieces: {}", p.pieces);
        let (n, found) = matched(&p.pieces, codes);
        let names: Vec<String> = found.iter().map(|h| label(c, h)).collect();
        let _ = writeln!(out, "  known programs among its {n} code pieces: {}", if names.is_empty() { "none".to_owned() } else { names.join(" | ") });
    }
    let _ = writeln!(
        out,
        "  uses: created {} (this run {}), drawn {} (this run {}); runs {}-{} (seen in {})\n",
        v.created, v.created_now, v.drawn, v.drawn_now, v.first, v.last, v.runs
    );
}

fn program_block(c: &Catalog, hash: &str, p: &Program, out: &mut String) {
    let _ = writeln!(out, "program {hash}  {}  {}", p.stage, if p.name.is_empty() { "(no name)" } else { &*p.name });
    let _ = writeln!(out, "  translation: {}", if p.translation.is_empty() { "not asked yet" } else { &*p.translation });
    for item in p.facts.split(" ; ").filter(|i| !i.is_empty()) {
        let _ = writeln!(out, "  {item}");
    }
    let near = |list: &[String]| -> String {
        if list.is_empty() { "-".to_owned() } else { list.iter().map(|h| label(c, h)).collect::<Vec<_>>().join(" | ") }
    };
    let _ = writeln!(out, "  bound after: {}", near(&p.before));
    let _ = writeln!(out, "  bound before: {}", near(&p.after));
    let e = p.earlier.as_ref();
    let seen = p.seen();
    let run = c.run();
    let _ = writeln!(
        out,
        "  runs {}-{} (seen in {})\n",
        e.map_or(run, |e| e.first),
        if seen { run } else { e.map_or(run, |e| e.last) },
        e.map_or(0, |e| e.runs) + u32::from(seen)
    );
}

fn manifest_text(c: &Catalog) -> String {
    let codes = by_code(c);
    let mut out = format!(
        "VIctory pipeline manifest: every pipeline and program the title asked for, over {} runs\n\n",
        c.run()
    );
    let mut ids: Vec<&[u8; 16]> = c.pipes.keys().collect();
    ids.sort_unstable_by_key(|id| (c.pipes[*id].method, **id));
    for id in ids {
        pipe_block(c, id, &c.pipes[id], &codes, &mut out);
    }
    let mut hashes: Vec<&String> = c.programs.keys().collect();
    hashes.sort_unstable();
    for h in hashes {
        program_block(c, h, &c.programs[h], &mut out);
    }
    out
}

/// This run's file: its totals (`# <part>: key=value ...` lines, which
/// `victory report` reads), then what it met first.
fn run_text(c: &Catalog, stamp: &str) -> String {
    let run = c.run();
    let codes = by_code(c);
    let mut out = String::new();
    let _ = writeln!(out, "# VIctory pipelines of run {stamp}: run {run} of the catalog in {}", c.dir.display());
    let count = |seen_only: bool| {
        let mut n: BTreeMap<&'static str, u64> = BTreeMap::new();
        for p in c.pipes.values().filter(|p| !seen_only || p.seen()) {
            *n.entry(class(p.view(run).outcome)).or_default() += 1;
        }
        n
    };
    let line = |n: &BTreeMap<&str, u64>| -> String {
        ["made", "refused", "failed", "not_drawn"].iter().map(|k| format!("{k}={}", n.get(k).copied().unwrap_or(0))).collect::<Vec<_>>().join(" ")
    };
    let now: Vec<&Pipe> = c.pipes.values().filter(|p| p.seen()).collect();
    let new_pipes = now.iter().filter(|p| p.is_new()).count();
    let new_programs = c.programs.values().filter(|p| p.earlier.is_none() && p.seen()).count();
    let creations: u64 = now.iter().map(|p| p.created_now()).sum();
    let draws: u64 = now.iter().map(|p| p.view(run).drawn_now).sum();
    let _ = writeln!(
        out,
        "# this_run: asked={} creations={creations} draws={draws} {} new={new_pipes} new_programs={new_programs}",
        now.len(),
        line(&count(true))
    );
    let _ = writeln!(out, "# catalog: pipelines={} programs={} runs={run} {}", c.pipes.len(), c.programs.len(), line(&count(false)));
    let mut by_method: BTreeMap<u16, (u64, u64)> = BTreeMap::new();
    for p in &now {
        let e = by_method.entry(p.method).or_default();
        e.0 += 1;
        e.1 += u64::from(p.is_new());
    }
    let methods: Vec<String> = by_method.iter().map(|(m, (n, new))| format!("{m:#x}={n}/{new}")).collect();
    let _ = writeln!(out, "# methods: {} (asked/new this run)", methods.join(" "));
    // The refused ones by what they are: their pieces' shape, and how many
    // of their code pieces are programs we know.
    let mut shapes: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
    let (mut all, mut some, mut none, mut pieces_n) = (0u64, 0u64, 0u64, 0u64);
    for p in now.iter().filter(|p| &*p.pieces != "-") {
        let shape = p.pieces.split(' ').next().unwrap_or("-").to_owned();
        let e = shapes.entry(format!("{:#x}:{shape}", p.method)).or_default();
        e.0 += 1;
        e.1 += p.created_now();
        let (n, found) = matched(&p.pieces, &codes);
        pieces_n += n as u64;
        match (n, found.len()) {
            (0, _) => {}
            (n, f) if f == n => all += 1,
            (_, 0) => none += 1,
            _ => some += 1,
        }
        e.2 += u64::from(!found.is_empty());
    }
    let mut shapes: Vec<(String, (u64, u64, u64))> = shapes.into_iter().collect();
    shapes.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(&b.0)));
    let _ = writeln!(
        out,
        "# pieces: refused={} code_pieces={pieces_n} matched_all={all} matched_some={some} matched_none={none} programs_by_code={}",
        now.iter().filter(|p| &*p.pieces != "-").count(),
        codes.len()
    );
    for (shape, (n, calls, known)) in shapes.iter().take(TOP) {
        let _ = writeln!(out, "# shape: kind={shape} descriptions={n} calls={calls} with_known_code={known}");
    }
    let failing: Vec<(&String, &Program)> =
        c.programs.iter().filter(|(_, p)| p.seen() && p.translation.starts_with("fails")).collect();
    let _ = writeln!(out, "# untranslated: programs={}", failing.len());
    let mut used: Vec<(&[u8; 16], &Pipe, u64)> =
        c.pipes.iter().filter(|(_, p)| p.seen()).map(|(id, p)| (id, p, p.view(run).drawn_now)).collect();
    used.sort_unstable_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)));
    for (id, p, n) in used.iter().take(TOP).filter(|u| u.2 > 0) {
        let names: Vec<String> = p.hashes().map(|h| label(c, h)).collect();
        let _ = writeln!(out, "# most_drawn: id={} draws={n} method={:#x} programs=\"{}\"", hex(*id), p.method, names.join(" | "));
    }
    out.push('\n');
    let _ = writeln!(out, "## Pipelines first asked for in this run ({new_pipes})\n");
    let mut ids: Vec<&[u8; 16]> = c.pipes.iter().filter(|(_, p)| p.is_new()).map(|(id, _)| id).collect();
    ids.sort_unstable_by_key(|id| (c.pipes[*id].method, **id));
    for id in ids {
        pipe_block(c, id, &c.pipes[id], &codes, &mut out);
    }
    let _ = writeln!(out, "## Programs first met in this run ({new_programs})\n");
    let mut hashes: Vec<&String> =
        c.programs.iter().filter(|(_, p)| p.earlier.is_none() && p.seen()).map(|(h, _)| h).collect();
    hashes.sort_unstable();
    for h in hashes {
        program_block(c, h, &c.programs[h], &mut out);
    }
    // The ones that fail, again when known from before: the replacements
    // to write.
    let old: Vec<&(&String, &Program)> = failing.iter().filter(|(_, p)| p.earlier.is_some()).collect();
    if !old.is_empty() {
        let _ = writeln!(out, "## Programs that do not translate, known from earlier runs ({})\n", old.len());
        for (h, p) in old {
            program_block(c, h, p, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_id(n: u8) -> [u8; 16] {
        [n; 16]
    }

    fn pipe(method: u16, programs: &str, pieces: &str) -> Pipe {
        Pipe {
            method,
            root: "00000000000000aa/0x530".into(),
            programs: programs.into(),
            state: "-".into(),
            pieces: pieces.into(),
            ..Default::default()
        }
    }

    /// This run's part of a pipeline, as the title's side counts it.
    fn now_of(number: u32, created: u64, draws: u64, outcome: Option<&str>) -> Option<Arc<Now>> {
        let now = Now { number, created: AtomicU64::new(created), draws: Arc::new(AtomicU64::new(draws)), ..Default::default() };
        if let Some(o) = outcome {
            now.set_outcome(o);
        }
        Some(Arc::new(now))
    }

    fn program(stage: &str, name: &str, facts: &str) -> Program {
        Program { stage: stage.into(), name: name.into(), facts: facts.into(), ..Default::default() }
    }

    #[test]
    fn the_store_comes_back_and_counts_add_up_over_runs() {
        let mut c = Catalog { loaded: true, runs: vec![(1, "2026-11-27-10-00-00".into())], ..Default::default() };
        let mut made = pipe(0x2b0, "vertex:1111111111111111,pixel:2222222222222222", "-");
        made.earlier = Some(Earlier { first: 1, last: 1, runs: 1, created: 5, drawn: 100, outcome: "made" });
        // Not drawn this run: the outcome of the run before stands.
        made.now = now_of(0, 2, 40, Some("not-drawn"));
        c.pipes.insert(test_id(1), made);
        let mut refused = pipe(0x1c8, "-", "shape=ab/184 regs=184#aaaaaaaaaaaaaaaa a.code=200#3333333333333333~4444444444444444");
        refused.now = now_of(1, 3, 0, Some("refused"));
        c.pipes.insert(test_id(2), refused);
        c.programs.insert(
            "1111111111111111".into(),
            program("vertex", "VS_A_01", "native Vs wave32 vgprs=8 code=0x40 B code_hash=4444444444444444"),
        );
        let text = store_text(&c, "2026-11-28-10-00-00");
        let back = parse(&text);
        assert_eq!(back.runs, vec![(1, "2026-11-27-10-00-00".into()), (2, "2026-11-28-10-00-00".into())]);
        let get = |id| back.pipes.iter().find(|(i, _)| *i == id).map(|(_, p)| p.earlier.unwrap()).unwrap();
        assert_eq!(get(test_id(1)), Earlier { first: 1, last: 2, runs: 2, created: 7, drawn: 140, outcome: "made" });
        assert_eq!(get(test_id(2)), Earlier { first: 2, last: 2, runs: 1, created: 3, drawn: 0, outcome: "refused" });
        assert_eq!(back.programs.len(), 1);
        assert_eq!(&*back.programs[0].1.name, "VS_A_01");

        // A third run reads it and sees neither again: the counts stay.
        let mut next = Catalog::default();
        merge(&mut next, back);
        assert_eq!(next.run(), 3);
        let again = parse(&store_text(&next, "2026-11-29-10-00-00"));
        let p = again.pipes.iter().find(|(i, _)| *i == test_id(1)).unwrap().1.earlier.unwrap();
        assert_eq!((p.first, p.last, p.runs, p.created, p.drawn), (1, 2, 2, 7, 140));
    }

    #[test]
    fn the_run_file_has_totals_the_new_ones_and_the_known_code() {
        let mut c = Catalog { loaded: true, ..Default::default() };
        let mut refused = pipe(0x1c8, "-", "shape=ab/184 regs=184#aaaaaaaaaaaaaaaa a.code=200#3333333333333333~4444444444444444 b.code=200#5555555555555555");
        refused.now = now_of(0, 1, 0, Some("refused"));
        c.pipes.insert(test_id(2), refused);
        c.programs.insert(
            "1111111111111111".into(),
            program("vertex", "VS_A_01", "native Vs wave32 vgprs=8 code=0x40 B code_hash=4444444444444444"),
        );
        let text = run_text(&c, "2026-11-28-10-00-00");
        assert!(text.contains("# this_run: asked=1 creations=1 draws=0 made=0 refused=1 failed=0 not_drawn=0 new=1"), "{text}");
        assert!(text.contains("# pieces: refused=1 code_pieces=2 matched_all=0 matched_some=1 matched_none=0"), "{text}");
        assert!(text.contains("# shape: kind=0x1c8:shape=ab/184 descriptions=1 calls=1 with_known_code=1"), "{text}");
        assert!(text.contains("known programs among its 2 code pieces: VS_A_01 (1111111111111111)"), "{text}");
        assert!(text.contains("method 0x1c8 (pipeline from precompiled pieces)  refused"), "{text}");
    }

    /// The title's side as the title's threads fill it: creations counted
    /// once each, refusals with their outcome, programs and neighbours; the
    /// writer takes what is new and keeps what the title's side learned.
    #[test]
    fn the_title_side_is_taken_in_by_the_writer() {
        let shaders: Vec<Arc<Shader>> = (0..6u8).map(|n| super::super::shader("pixel", &[n; 8])).collect();
        let mut live = Live::default();
        for (n, s) in shaders.iter().enumerate() {
            let p = pipe(0x2b0, &format!("pixel:{}", s.hash), "-");
            assert_eq!(first(&mut live, test_id(n as u8), p, std::slice::from_ref(s), None).1, n as u32);
        }
        assert_eq!(again(&live, &test_id(0)).map(|a| a.1), Some(0));
        first(&mut live, test_id(9), pipe(0x1c8, "-", "shape=b/17c"), &[], Some("refused"));
        // Pipelines 1 to 5 each bound before pipeline 0, and 0 before 1.
        for n in 1..6 {
            link(&live, n, 0);
        }
        link(&live, 0, 1);
        let k = Kept { live: Mutex::new(live), book: Mutex::new(Catalog { loaded: true, ..Default::default() }) };
        let mut book = lock(&k.book);
        sync(&k, &mut book);
        assert!(book.dirty);
        assert_eq!((book.pipes.len(), book.programs.len(), book.to_look.len()), (7, 6, 6));
        assert!(lock(&k.live).fresh.is_empty());
        let zero = book.pipes[&test_id(0)].view(1);
        assert_eq!((zero.created_now, zero.outcome), (2, "not-drawn"));
        assert_eq!(book.pipes[&test_id(9)].view(1).outcome, "refused");
        refresh(&mut book);
        let (h0, h1) = (&shaders[0].hash, &shaders[1].hash);
        assert_eq!(book.programs[h0].before.len(), NEIGHBOURS);
        assert_eq!(book.programs[h0].after, std::slice::from_ref(h1));
        assert_eq!(book.programs[h1].before, std::slice::from_ref(h0));
        assert_eq!(book.programs[h1].after, std::slice::from_ref(h0));
        // A program that does not translate says why, in the next write.
        lock(&book.programs[h1].now.clone().unwrap().seen).failure = Some("fails: an instruction".into());
        refresh(&mut book);
        assert_eq!(&*book.programs[h1].translation, "fails: an instruction");
    }

    #[test]
    fn operations_and_constants_are_read_off_the_code() {
        // s_buffer_load_dwordx4 s[4:7], s[0:3], 0x40; ds_read_b32; v_readlane;
        // s_barrier; s_endpgm.
        let words: [u32; 8] = [0xf428_0100, 0xfa00_0040, 0xd8d8_0000, 0x0100_0000, 0xd760_0000, 0x0000_0101, 0xbf8a_0000, 0xbf81_0000];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let items = ops(&code, false);
        let all = items.join(" | ");
        assert!(all.contains("lds 1"), "{all}");
        assert!(all.contains("barriers 1"), "{all}");
        assert!(all.contains("lane ops 1"), "{all}");
        assert!(all.contains("constants by offset: s[0:3] 0x40..0x50"), "{all}");
        assert_eq!(ops(&[0xff; 3], true), vec!["code: does not decode".to_owned()]);
    }

    #[test]
    fn a_state_is_summed_up_in_a_line() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        let mut g = super::super::host::GraphicsState::default();
        g.targets.NumRenderTargets = 2;
        g.targets.RTFormats[0] = DXGI_FORMAT(28);
        g.targets.RTFormats[1] = DXGI_FORMAT(10);
        g.blend.RenderTarget[1].BlendEnable = true.into();
        g.depth_format = DXGI_FORMAT(40);
        let s = g.summary();
        assert!(s.contains("targets=28,10 depth_format=40") && s.contains("blend=0x2"), "{s}");
    }

    /// A catalog of the size a few runs reach (120,000 pipelines, 20,000
    /// programs) and a loading burst's worth of new ones on the title's
    /// side (40,000): the writer holds the title side's lock only to swap
    /// the new ones out, whatever the catalog's size.
    #[test]
    fn a_large_catalog_is_written_without_the_title_sides_lock() {
        let mut book = Catalog { loaded: true, runs: vec![(1, "2026-11-27-10-00-00".into())], ..Default::default() };
        for n in 0..20_000u32 {
            let facts = format!(
                "native Ps wave64 vgprs=32 code=0x800 B code_hash={n:016x} ; resources (3 read, 1 writable): srv t0 table slot 1 +0, srv t1 table slot 1 +8, cbv b0 root view slot 0, uav u0 table slot 2 +0 ; operations (512 instructions, wave64): lds 12, barriers 2"
            );
            let mut p = program("pixel", &format!("PS_Program_{n:08x}"), &facts);
            p.translation = "translated".into();
            p.before = vec![format!("{:016x}", n + 1)];
            book.programs.insert(format!("{n:016x}"), p);
        }
        let entry = |n: u32| {
            let mut id = [0u8; 16];
            id[..4].copy_from_slice(&n.to_le_bytes());
            let mut p = pipe(0x2b0, &format!("vertex:{:016x},pixel:{:016x}", n % 20_000, (n + 7) % 20_000), "-");
            p.state = "topology=3 targets=28,10 depth_format=40 depth=4+write stencil=0 blend=0x1 cull=3 samples=1 inputs=3".into();
            (id, p)
        };
        for n in 0..120_000u32 {
            let (id, mut p) = entry(n);
            p.earlier = Some(Earlier { first: 1, last: 1, runs: 1, created: 3, drawn: 10, outcome: "made" });
            book.pipes.insert(id, p);
        }
        let mut live = Live::default();
        for n in 80_000..120_000u32 {
            let (id, p) = entry(n);
            first(&mut live, id, p, &[], None);
        }
        let k = Kept { live: Mutex::new(live), book: Mutex::new(book) };
        let mut book = lock(&k.book);
        let began = Instant::now();
        let held = sync(&k, &mut book);
        refresh(&mut book);
        let store = store_text(&book, "2026-11-28-10-00-00");
        let run = run_text(&book, "2026-11-28-10-00-00");
        let whole = manifest_text(&book);
        let writing = began.elapsed();
        eprintln!(
            "catalog of {} pipelines ({} new on the title's side) and {} programs: the title side's lock held {held:?}; the writer's work {writing:?} without it ({} + {} + {} B)",
            book.pipes.len(),
            40_000,
            book.programs.len(),
            store.len(),
            run.len(),
            whole.len()
        );
        assert_eq!(parse(&store).pipes.len(), 120_000);
        assert!(lock(&k.live).fresh.is_empty() && book.pipes.values().filter(|p| p.seen()).count() == 40_000);
        assert!(held < Duration::from_millis(5), "lock held {held:?}");
    }

    #[test]
    fn classes_sum_the_outcomes() {
        assert_eq!(class("made"), "made");
        assert_eq!(class("refused"), "refused");
        assert_eq!(class("declined"), "refused");
        assert_eq!(class("untranslated"), "failed");
        assert_eq!(class("host-refused"), "failed");
        assert_eq!(class("not-drawn"), "not_drawn");
        assert!(!decided("being-made") && decided("left-out"));
        assert_eq!(token("made"), "made");
        assert_eq!(token("something else"), "other");
    }
}
