//! Pipelines from precompiled pieces: device method 0x1c8, which we do not
//! implement, and 0x218 while it is declined (`crate::device`). The title
//! calls 0x1c8 about 25,450 times a run, with 25,208 distinct descriptions,
//! all within some 1.3 s of its loading (runs of 2026-11-28, report8 and
//! report13), and goes without each pipeline we refuse.
//!
//! The description, as the logged words show it: our root signature (the
//! first word points at a `crate::root` object: its table, then the blob's
//! size, address and size), then eight pairs of an address and a size:
//!
//! ```text
//! +0x08 regs   0x17c-0x200 B   unaligned, packed with the next ones
//! +0x18 pmeta  0x50-0xbc B     right after regs
//! +0x28 a.code 0x140-0x4a40 B  in memory of its own aligned to 256 B
//! +0x38 a.meta 0x30-0x5b0 B    packed after pmeta (or with the others')
//! +0x48 b.code, +0x58 b.meta; +0x68 c.code, +0x78 c.meta (its size at
//!       +0x80, past the 16 words logged)
//! ```
//!
//! A stage's pair may be zero (one description has only `b`). The pairs
//! are the pieces of a `FSPX` blob as 0x218's are (registers, pipeline
//! metadata, then code and program metadata, whose third word counts the
//! code's dwords), for up to three hardware stages. None of their code's
//! first 64 bytes was found among the title's containers' programs
//! (`insight drops: line=unmade`), so whether they are the same programs as
//! the containers' is open; the catalog (`pipeline::catalog`) and this mode
//! say more.
//!
//! Always (with the catalog on): each distinct description is read once,
//! through `host::read_into` (an unmapped piece fails the read, not the
//! thread): its words, then its pieces, hashed; the catalog notes it by
//! content (`pipeline::catalog::note_refused`). Some 10 microseconds a new
//! description, only while the title loads.
//!
//! `VICTORY_PSO_PIECES=1` measures more: what the metadata's records are,
//! whether the pieces read as a `FSPX` program, whether their code is a
//! program of the title's containers (by the hash of the whole code, of the
//! code its metadata counts, and of its first 64 bytes), what the title
//! creates next on the same thread after a refusal, and draws without a
//! pipeline; it writes the first [`DUMP_MAX`] descriptions with their
//! pieces' bytes into `pso-pieces` in the cache folder (game-derived: never
//! into the source tree), and `insight pso:` lines every 5 s.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::object::This;

/// The words of a description read: the root signature, eight pairs, and
/// seven more words to see what follows them.
const WORDS: usize = 24;
const PAIRS: usize = 8;
/// What each pair is, by its place.
const NAMES: [&str; PAIRS] = ["regs", "pmeta", "a.code", "a.meta", "b.code", "b.meta", "c.code", "c.meta"];
/// The most read of a piece: a size past it is taken for no piece.
const PIECE_MAX: usize = 1 << 20;
/// How much of a code piece finds a program by its first bytes (as
/// `insight::drops::unmade` does).
const HEAD: usize = 64;
/// Distinct descriptions remembered by their words; past these only counted.
const KEPT_MAX: usize = 1 << 17;
/// Descriptions written to the cache folder, and their bytes, at most.
const DUMP_MAX: usize = 256;
const DUMP_BYTES: usize = 16 << 20;
/// Examples written to the log per shape, and in all.
const EXAMPLES_PER_SHAPE: usize = 2;
const EXAMPLES_MAX: usize = 24;
/// The time the frame meter's thread spends each 5 s on the containers.
const LOOK_BUDGET: Duration = Duration::from_millis(40);

/// `VICTORY_PSO_PIECES=1`: the measuring mode.
pub(crate) fn mode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PSO_PIECES").is_some_and(|v| v == "1"))
}

/// One pair of a description, and its bytes if they could be read.
#[derive(Clone, Debug)]
struct Piece {
    at: usize,
    size: usize,
    bytes: Option<Vec<u8>>,
}

/// The words of a description; `None` if they cannot be read.
fn words(desc: usize) -> Option<[u64; WORDS]> {
    let mut bytes = [0u8; 8 * WORDS];
    if desc == 0 || !crate::host::read_into(desc as *const u8, &mut bytes) {
        // The last words may lie past the end of what is mapped.
        let mut first = [0u8; 8 * 17];
        if desc == 0 || !crate::host::read_into(desc as *const u8, &mut first) {
            return None;
        }
        bytes[..first.len()].copy_from_slice(&first);
    }
    Some(std::array::from_fn(|i| u64::from_le_bytes(bytes[8 * i..8 * i + 8].try_into().unwrap_or_default())))
}

/// The eight pairs after the root signature, with their bytes.
fn read_pieces(words: &[u64; WORDS], read: impl Fn(usize, usize) -> Option<Vec<u8>>) -> Vec<Option<Piece>> {
    (0..PAIRS)
        .map(|n| {
            let (at, size) = (words[1 + 2 * n] as usize, words[2 + 2 * n] as usize);
            (at != 0 && size != 0 && size <= PIECE_MAX).then(|| Piece { at, size, bytes: read(at, size) })
        })
        .collect()
}

fn title_bytes(at: usize, len: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0u8; len];
    crate::host::read_into(at as *const u8, &mut bytes).then_some(bytes)
}

fn hash16(bytes: &[u8]) -> String {
    blake3::hash(bytes).as_bytes()[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// The code's length its stage's metadata counts (its third word, in
/// dwords, as 0x218's program metadata does); `None` if it does not fit.
fn counted(code: &Piece, meta: Option<&Piece>) -> Option<usize> {
    let meta = meta?.bytes.as_ref()?;
    let dwords = u32::from_le_bytes(meta.get(8..12)?.try_into().ok()?) as usize;
    (dwords > 0 && 4 * dwords <= code.size).then_some(4 * dwords)
}

/// A description's shape: its stages with code, and its registers' size
/// (`ab/184`).
fn shape(pieces: &[Option<Piece>]) -> String {
    let stages: String = ['a', 'b', 'c'].iter().enumerate().filter(|(i, _)| pieces[2 + 2 * i].is_some()).map(|(_, c)| *c).collect();
    let regs = pieces[0].as_ref().map_or(0, |p| p.size);
    format!("{}/{regs:x}", if stages.is_empty() { "-" } else { &stages })
}

/// The pieces as the catalog keeps them: `shape=ab/184 regs=184#<hash>
/// ... a.code=200#<hash>~<hash of the counted code>@1f0 ...` (`!` for a
/// piece that could not be read).
fn describe(pieces: &[Option<Piece>]) -> String {
    let mut out = format!("shape={}", shape(pieces));
    for (n, p) in pieces.iter().enumerate() {
        let Some(p) = p else { continue };
        out.push_str(&format!(" {}={:x}", NAMES[n], p.size));
        match &p.bytes {
            None => out.push('!'),
            Some(b) => {
                out.push('#');
                out.push_str(&hash16(b));
                if n >= 2 && n % 2 == 0
                    && let Some(len) = counted(p, pieces[n + 1].as_ref())
                {
                    out.push_str(&format!("~{}@{len:x}", hash16(&b[..len])));
                }
            }
        }
    }
    out
}

/// What names a description across runs: the method, its root signature
/// and its pieces' contents (not where they lie).
fn content_id(method: u16, root: Option<(u64, usize)>, pieces: &[Option<Piece>]) -> [u8; 16] {
    let mut h = blake3::Hasher::new();
    h.update(&method.to_le_bytes());
    h.update(&root.map_or(0, |r| r.0).to_le_bytes());
    for (n, p) in pieces.iter().enumerate() {
        h.update(&[n as u8]);
        if let Some(p) = p {
            h.update(&(p.size as u64).to_le_bytes());
            match &p.bytes {
                Some(b) => h.update(b),
                None => h.update(&(p.at as u64).to_le_bytes()),
            };
        }
    }
    h.finalize().as_bytes()[..16].try_into().unwrap_or_default()
}

/// What the mode found since the start.
#[derive(Default)]
struct Found {
    calls: u64,
    distinct: u64,
    unreadable: u64,
    shapes: BTreeMap<String, u64>,
    /// The first word of each stage's metadata, and the tags of its 32-byte
    /// records from +0x18 (as 0x218's: 0x41 resource, 0x42 view, 0x43 hash).
    meta_heads: BTreeMap<u32, u64>,
    record_tags: BTreeMap<u8, u64>,
    /// Stages whose pieces read as a `FSPX` program, and why the others not.
    fspx: BTreeMap<String, u64>,
    /// The code pieces' hashes (whole, counted) and first bytes, to look up.
    codes: Vec<(String, Option<String>, Option<[u8; HEAD]>)>,
    /// Words past the eighth pair: how often each is non-zero.
    beyond_pairs: [u64; WORDS - 1 - 2 * PAIRS],
    /// Right after a refusal on the same thread: another refusal, or a
    /// creation through method (by method), and how soon.
    again: u64,
    next: BTreeMap<u16, u64>,
    next_soon: [u64; 4],
    /// Creations through other methods while refusals came (within 100 ms
    /// of one, on any thread), and after.
    beside: u64,
    after: u64,
    last_refusal: Option<Instant>,
    examples: Vec<String>,
    per_shape: HashMap<String, usize>,
    /// To write into the cache folder.
    dumps: Vec<([u8; 16], u16, [u64; WORDS], Vec<Option<Piece>>)>,
    dump_bytes: usize,
    dumped: usize,
    last: String,
}

#[derive(Default)]
struct Seen {
    by_words: HashMap<u64, [u8; 16]>,
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
static FOUND: Mutex<Option<Found>> = Mutex::new(None);
/// Draws and dispatches without a pipeline set.
static WITHOUT: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The time of this thread's last refusal (the mode only).
    static REFUSED_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn lock<T>(m: &Mutex<Option<T>>) -> std::sync::MutexGuard<'_, Option<T>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A draw or dispatch without a pipeline set (`pipeline::drawn`).
pub(crate) fn without_pipeline() {
    WITHOUT.fetch_add(1, Ordering::Relaxed);
}

/// Device method `method` refused the description at `desc` (`outcome`:
/// `refused`, `declined`, ...).
pub(crate) fn refused(method: u16, desc: usize, outcome: &'static str) {
    let catalog = crate::pipeline::catalog::active();
    let mode = mode();
    if !catalog && !mode {
        return;
    }
    let Some(words) = words(desc) else {
        if mode {
            lock(&FOUND).get_or_insert_with(Found::default).unreadable += 1;
        }
        return;
    };
    let mut h = blake3::Hasher::new();
    h.update(&method.to_le_bytes());
    for w in &words[1..] {
        h.update(&w.to_le_bytes());
    }
    let key = u64::from_le_bytes(h.finalize().as_bytes()[..8].try_into().unwrap_or_default());
    let known = lock(&SEEN).get_or_insert_with(Seen::default).by_words.get(&key).copied();
    if mode {
        after_refusal();
    }
    if let Some(id) = known {
        crate::pipeline::catalog::note_refused(id, method, None, outcome, String::new);
        if mode {
            lock(&FOUND).get_or_insert_with(Found::default).calls += 1;
        }
        return;
    }
    let root = crate::root::digest(words[0] as This);
    let pieces = read_pieces(&words, title_bytes);
    let id = content_id(method, root, &pieces);
    {
        let mut seen = lock(&SEEN);
        let seen = seen.get_or_insert_with(Seen::default);
        if seen.by_words.len() < KEPT_MAX {
            seen.by_words.insert(key, id);
        }
    }
    crate::pipeline::catalog::note_refused(id, method, root, outcome, || describe(&pieces));
    if mode {
        measure(id, method, &words, pieces);
    }
}

/// A refusal on this thread: what came right before it was a refusal too,
/// or not; noted for the next creation.
fn after_refusal() {
    let now = Instant::now();
    let before = REFUSED_AT.with(|r| r.replace(Some(now)));
    let mut found = lock(&FOUND);
    let found = found.get_or_insert_with(Found::default);
    if before.is_some() {
        found.again += 1;
    }
    found.last_refusal = Some(now);
}

/// The title created a pipeline through method `method` (`pipeline::hand_out`).
pub(crate) fn created(method: u16) {
    if !mode() {
        return;
    }
    let now = Instant::now();
    let since = REFUSED_AT.with(Cell::take).map(|at| now.duration_since(at));
    let mut found = lock(&FOUND);
    let found = found.get_or_insert_with(Found::default);
    if let Some(since) = since {
        *found.next.entry(method).or_default() += 1;
        let ms = since.as_secs_f64() * 1e3;
        found.next_soon[if ms < 1.0 { 0 } else if ms < 10.0 { 1 } else if ms < 100.0 { 2 } else { 3 }] += 1;
    }
    match found.last_refusal {
        Some(at) if now.duration_since(at) < Duration::from_millis(100) => found.beside += 1,
        Some(_) => found.after += 1,
        None => {}
    }
}

/// The mode's look at a new description.
fn measure(id: [u8; 16], method: u16, words: &[u64; WORDS], pieces: Vec<Option<Piece>>) {
    let mut found = lock(&FOUND);
    let f = found.get_or_insert_with(Found::default);
    f.calls += 1;
    f.distinct += 1;
    let shape = format!("{method:#x}:{}", shape(&pieces));
    *f.shapes.entry(shape.clone()).or_default() += 1;
    for (n, w) in words[1 + 2 * PAIRS..].iter().enumerate() {
        f.beyond_pairs[n] += u64::from(*w != 0);
    }
    for stage in 0..3 {
        let (code, meta) = (pieces[2 + 2 * stage].as_ref(), pieces[3 + 2 * stage].as_ref());
        if let Some(m) = meta.and_then(|m| m.bytes.as_ref()) {
            if let Some(head) = m.get(..4) {
                *f.meta_heads.entry(u32::from_le_bytes(head.try_into().unwrap_or_default())).or_default() += 1;
            }
            for r in m.get(0x18..).unwrap_or(&[]).chunks_exact(32) {
                *f.record_tags.entry(r[0]).or_default() += 1;
                if !matches!(r[0], 0x41 | 0x42) {
                    break;
                }
            }
        }
        let Some(code) = code else { continue };
        let Some(bytes) = code.bytes.as_ref() else { continue };
        let len = counted(code, meta);
        f.codes.push((hash16(bytes), len.map(|l| hash16(&bytes[..l])), bytes.first_chunk::<HEAD>().copied()));
        let verdict = fspx_verdict(pieces[0].as_ref(), pieces[1].as_ref(), code, meta, len);
        *f.fspx.entry(verdict).or_default() += 1;
    }
    let per = f.per_shape.entry(shape.clone()).or_default();
    if *per < EXAMPLES_PER_SHAPE && f.examples.len() < EXAMPLES_MAX {
        *per += 1;
        let heads: Vec<String> = pieces
            .iter()
            .enumerate()
            .filter_map(|(n, p)| {
                let b = p.as_ref()?.bytes.as_ref()?;
                Some(format!("{}={}", NAMES[n], b.iter().take(32).map(|x| format!("{x:02x}")).collect::<String>()))
            })
            .collect();
        let tail: Vec<String> = words[1 + 2 * PAIRS..].iter().map(|w| format!("{w:x}")).collect();
        f.examples.push(format!("kind={shape} {} after_pairs=[{}]", heads.join(" "), tail.join(",")));
    }
    let bytes: usize = pieces.iter().flatten().map(|p| p.bytes.as_ref().map_or(0, Vec::len)).sum();
    if f.dumps.len() + f.dumped < DUMP_MAX && f.dump_bytes + bytes <= DUMP_BYTES {
        f.dump_bytes += bytes;
        f.dumps.push((id, method, *words, pieces));
    }
}

/// Whether a stage's pieces read as a `FSPX` program, as 0x218's do
/// (`victory_shader::native::fspx_program`, which reads them as compute).
fn fspx_verdict(regs: Option<&Piece>, pmeta: Option<&Piece>, code: &Piece, meta: Option<&Piece>, len: Option<usize>) -> String {
    let bytes = |p: Option<&Piece>| p.and_then(|p| p.bytes.clone()).unwrap_or_default();
    let (Some(len), Some(code)) = (len, code.bytes.as_ref()) else {
        return "no code count in the metadata".to_owned();
    };
    let (regs, pmeta, meta) = (bytes(regs), bytes(pmeta), bytes(meta));
    let parts: Vec<(u32, &[u8])> =
        [(0, regs.as_slice()), (1, pmeta.as_slice()), (6, &code[..len]), (7, meta.as_slice())].into_iter().filter(|p| !p.1.is_empty()).collect();
    match victory_shader::native::fspx_program(&crate::device::fspx(&parts)) {
        Ok(p) => format!("reads as FSPX ({} resources)", p.used.len()),
        Err(e) => format!("not FSPX: {e}"),
    }
}

/// The programs of the title's containers by their code's hashes and first
/// bytes (looked at on the frame meter's thread, within a budget).
#[derive(Default)]
struct Programs {
    seen: HashSet<usize>,
    whole: HashMap<String, String>,
    heads: HashMap<[u8; HEAD], String>,
}

static PROGRAMS: Mutex<Option<Programs>> = Mutex::new(None);

fn look(p: &mut Programs, budget: Duration) {
    let began = Instant::now();
    for shader in crate::pipeline::every_shader() {
        if began.elapsed() >= budget {
            break;
        }
        if !p.seen.insert(std::sync::Arc::as_ptr(&shader) as usize) {
            continue;
        }
        for program in shader.programs().unwrap_or_default() {
            p.whole.insert(hash16(&program.code), shader.label());
            if let Some(head) = program.code.first_chunk::<HEAD>() {
                p.heads.insert(*head, shader.label());
            }
        }
    }
}

/// The mode's lines, every 5 s (`crate::insight::flush`), and the dumps.
pub(crate) fn flush() {
    if !mode() {
        return;
    }
    let mut programs = lock(&PROGRAMS);
    let programs = programs.get_or_insert_with(Programs::default);
    look(programs, LOOK_BUDGET);
    let (line, examples, dumps) = {
        let mut found = lock(&FOUND);
        let Some(f) = found.as_mut() else { return };
        let (mut whole, mut counted_n, mut head, mut named) = (0, 0, 0, Vec::new());
        for (w, c, h) in &f.codes {
            let by_whole = programs.whole.get(w);
            let by_counted = c.as_ref().and_then(|c| programs.whole.get(c));
            let by_head = h.as_ref().and_then(|h| programs.heads.get(h));
            whole += usize::from(by_whole.is_some());
            counted_n += usize::from(by_counted.is_some());
            head += usize::from(by_head.is_some());
            if let Some(name) = by_whole.or(by_counted).or(by_head)
                && named.len() < 8
            {
                named.push(name.clone());
            }
        }
        let map = |m: &BTreeMap<String, u64>| -> String { m.iter().map(|(k, n)| format!("{k}={n}")).collect::<Vec<_>>().join(",") };
        let hexmap = |m: &BTreeMap<u32, u64>| -> String { m.iter().take(8).map(|(k, n)| format!("{k:#x}={n}")).collect::<Vec<_>>().join(",") };
        let tags: Vec<String> = f.record_tags.iter().map(|(k, n)| format!("{k:#x}={n}")).collect();
        let next: Vec<String> = f.next.iter().map(|(m, n)| format!("{m:#x}={n}")).collect();
        let beyond: Vec<String> = f.beyond_pairs.iter().map(u64::to_string).collect();
        let line = format!(
            "insight pso: line=pieces calls={} distinct={} unreadable={} code_pieces={} matched_whole={whole} matched_counted={counted_n} matched_head={head} \
             programs_known={} containers_looked_at={} next_refusal={} next_creation={} next_within=[{}] beside={} after={} without_pipeline={} \
             dumped={} meta_heads={} record_tags={} words_past_pairs=[{}] fspx=\"{}\" shapes=\"{}\" named=\"{}\"",
            f.calls,
            f.distinct,
            f.unreadable,
            f.codes.len(),
            programs.whole.len(),
            programs.seen.len(),
            f.again,
            if next.is_empty() { "-".to_owned() } else { next.join(",") },
            f.next_soon.iter().map(u64::to_string).collect::<Vec<_>>().join(","),
            f.beside,
            f.after,
            WITHOUT.load(Ordering::Relaxed),
            f.dumped + f.dumps.len(),
            hexmap(&f.meta_heads),
            tags.join(","),
            beyond.join(","),
            map(&f.fspx),
            map(&f.shapes),
            named.join(" | ")
        );
        let line = (line != f.last).then(|| {
            f.last = line.clone();
            line
        });
        let dumps = std::mem::take(&mut f.dumps);
        f.dumped += dumps.len();
        (line, std::mem::take(&mut f.examples), dumps)
    };
    if let Some(line) = line {
        tracing::info!("{line}");
    }
    for e in examples {
        tracing::info!("insight pso: line=example {e}");
    }
    if !dumps.is_empty() {
        dump(&dumps);
    }
}

/// Writes descriptions with their pieces' bytes into `pso-pieces` in the
/// cache folder: `VPSO`, version 1, the method, the words, then per piece
/// its place, address, size, and the bytes read (none if unreadable).
fn dump(dumps: &[([u8; 16], u16, [u64; WORDS], Vec<Option<Piece>>)]) {
    let Some(dir) = crate::pipeline::cache_folder().map(|d| d.join("pso-pieces")) else { return };
    if victory_core::ensure_outside_repo(&dir).is_err() || std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    for (id, method, words, pieces) in dumps {
        let mut out = b"VPSO".to_vec();
        out.extend(1u32.to_le_bytes());
        out.extend(u32::from(*method).to_le_bytes());
        out.extend(words.iter().flat_map(|w| w.to_le_bytes()));
        for (n, p) in pieces.iter().enumerate() {
            let Some(p) = p else { continue };
            let bytes = p.bytes.as_deref().unwrap_or(&[]);
            out.extend((n as u32).to_le_bytes());
            out.extend((p.at as u64).to_le_bytes());
            out.extend((p.size as u32).to_le_bytes());
            out.extend((bytes.len() as u32).to_le_bytes());
            out.extend(bytes);
        }
        let name: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let _ = std::fs::write(dir.join(format!("{name}.bin")), out);
    }
    tracing::info!(descriptions = dumps.len(), dir = %dir.display(), "insight pso: descriptions written for study");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A description as the logged words have it: registers, pipeline
    /// metadata, then stage `a` and `b` code and metadata, in memory of
    /// the test's own.
    fn description(pieces: &[Vec<u8>; 6]) -> [u64; WORDS] {
        let mut w = [0u64; WORDS];
        for (n, p) in pieces.iter().enumerate() {
            w[1 + 2 * n] = p.as_ptr() as u64;
            w[2 + 2 * n] = p.len() as u64;
        }
        w
    }

    fn sample() -> [Vec<u8>; 6] {
        let meta = |dwords: u32, len: usize| {
            let mut m = vec![0u8; len];
            m[..4].copy_from_slice(&0x403u32.to_le_bytes());
            m[8..12].copy_from_slice(&dwords.to_le_bytes());
            m[0x18] = 0x41;
            m[0x38] = 0x43;
            m
        };
        [vec![1; 0x184], vec![2; 0xbc], vec![3; 0x200], meta(0x7c, 0xd0), vec![4; 0x200], meta(0x200, 0xb0)]
    }

    #[test]
    fn a_description_is_read_by_its_pairs_and_named_by_content() {
        let p = sample();
        let w = description(&p);
        let pieces = read_pieces(&w, title_bytes);
        assert_eq!(pieces.iter().filter(|p| p.is_some()).count(), 6);
        assert_eq!(shape(&pieces), "ab/184");
        let text = describe(&pieces);
        assert!(text.starts_with("shape=ab/184 regs=184#"), "{text}");
        // Stage a's metadata counts 0x7c dwords: 0x1f0 bytes of its 0x200.
        assert!(text.contains(&format!("a.code=200#{}~{}@1f0", hash16(&p[2]), hash16(&p[2][..0x1f0]))), "{text}");
        // Stage b's counts more than there is: no counted code.
        assert!(text.contains(&format!("b.code=200#{} ", hash16(&p[4]))), "{text}");
        // The same bytes elsewhere are the same description; other bytes not.
        let copy = p.clone();
        let again = read_pieces(&description(&copy), title_bytes);
        assert_eq!(content_id(0x1c8, None, &pieces), content_id(0x1c8, None, &again));
        let mut other = p.clone();
        other[4][9] = 5;
        let changed = read_pieces(&description(&other), title_bytes);
        assert_ne!(content_id(0x1c8, None, &pieces), content_id(0x1c8, None, &changed));
        assert_ne!(content_id(0x1c8, None, &pieces), content_id(0x218, None, &pieces));
    }

    #[test]
    fn a_missing_stage_and_an_unreadable_piece_are_kept_apart() {
        let p = sample();
        let mut w = description(&p);
        // No stage a, as the third logged description has it.
        w[5..9].fill(0);
        // Stage b's code at an address with nothing there.
        w[9] = 0x10;
        let pieces = read_pieces(&w, title_bytes);
        assert_eq!(shape(&pieces), "b/184");
        let text = describe(&pieces);
        assert!(text.contains("b.code=200!"), "{text}");
        assert!(!text.contains("a.code"), "{text}");
    }

    #[test]
    fn the_stage_pieces_are_tried_as_fspx() {
        let p = sample();
        let pieces = read_pieces(&description(&p), title_bytes);
        let code = pieces[2].as_ref().unwrap();
        let len = counted(code, pieces[3].as_ref());
        assert_eq!(len, Some(0x1f0));
        // Registers of 0x184 bytes are no compute program's: some verdict,
        // not a panic.
        let v = fspx_verdict(pieces[0].as_ref(), pieces[1].as_ref(), code, pieces[3].as_ref(), len);
        assert!(v.starts_with("reads as FSPX") || v.starts_with("not FSPX"), "{v}");
        assert_eq!(fspx_verdict(None, None, code, None, None), "no code count in the metadata");
    }
}
