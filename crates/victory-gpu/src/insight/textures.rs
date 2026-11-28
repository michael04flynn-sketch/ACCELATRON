//! Insight, textures: textures drawn before they were there (stand-ins), by
//! the passes that drew them, and textures uploaded again and again
//! (flicker) (see `super`).
//!
//! Which textures a draw reads is known for the ones its tables name; most
//! of the title's are picked from the view heap by an index its shaders
//! compute, which the CPU does not see. So one draw or dispatch in
//! [`SAMPLE_EVERY`] of each thread is looked at ([`begin`], [`bound`]):
//!
//! - the textures its tables name, as `crate::draw` `readable` made them
//!   ready: there, or not (no host copy, or its upload left out for want of
//!   a staging buffer: [`table_read`]);
//! - of a draw whose programs pick from the view heap ([`gate`]), the words
//!   of its root constants, of the small buffers its tables name and of the
//!   title's material records (where its character shaders keep their
//!   slots, `crate::draw` `slots_text`), as slot numbers: each that names a
//!   texture view of the heap is a texture the draw may pick, and its host
//!   slot says whether it shows that texture or a stand-in (nothing: a null
//!   view or the neutral texture; the view it showed before, kept until the
//!   new one's upload has run; or none at all, past a capped host heap). A
//!   word that is a small number by chance and names a texture counts too:
//!   noise over many slots, where the slots a pass picks come back at every
//!   look. Every draw of the title's bake is looked at so ([`baking`]): what
//!   it samples stays in the character's texture for the run.
//!
//! The textures uploaded again because their bytes changed after the upload
//! ([`uploaded_again`]: a texture picked by index found changed by a later
//! look, or one a table names found changed by a refresh) are counted by
//! address; for the most, the lines say what may have written them: a
//! texture the host renders to or copies into that lies in that memory, or
//! its pages being the title's at other addresses too, and (looked at in the
//! draws after) the pass that draws into that target ([`WATCH`]).
//!
//! And the pass over the textures picked by index: what ended each run of
//! it ([`pass_ended`]), and the queue it serves ([`queue_line`]).
//!
//! What it costs: a thread-local add per draw and per texture a table
//! names; a looked-at draw whose words are read some 1-3 microseconds (a
//! few hundred words, a lookup in the title's view records for each that
//! may be a slot), at most [`SCANS_PER_FRAME`] a frame: about 0.1-0.2 ms a
//! frame. Maps are updated under a lock nobody waits for (a draw that finds
//! it taken is counted as busy and left out).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use victory_shader::native::RootType;
use victory_shader::ResourceType;

use crate::descriptor::View;
use crate::draw::Root;
use crate::object::This;
use crate::pipeline::host::{HostPipeline, Stage};

/// One draw or dispatch in this many of each thread is looked at.
pub(crate) const SAMPLE_EVERY: u32 = 32;

/// Of those, the most a frame whose words are read (a bake's always are).
const SCANS_PER_FRAME: u64 = 64;

/// Lines of each kind every 5 s: the passes, textures and addresses that
/// stand out most.
const TOP: usize = 15;

/// Bake lines every 5 s (the rest is counted on the window's line).
const BAKE_LINES: usize = 8;

/// Passes, textures and addresses kept in a window; more are counted
/// ([`Window::dropped`]), not kept.
const KEPT: usize = 4096;

/// Bytes read of one small buffer, and the size up to which a buffer a
/// table names counts as small (as the frame listing reads them).
const READ_BYTES: usize = 512;
const SMALL_BUFFER: u64 = 2048;

/// Slot numbers one look takes, and textures not there it keeps.
const SLOTS_PER_LOOK: usize = 256;
const MISSING_PER_LOOK: usize = 16;

/// Where the title's character shaders (`PS_DeferredPedTexturedNC`) keep
/// the slots they pick, from their native code (`crate::draw`
/// `slots_text`): the material record at the byte offset the draw's
/// constants (table 1, dword 56) hold at 0x1c, of the buffer at table 0,
/// dword 160; and the record at the byte offset the second root constant
/// holds, of the buffer at table 0, dword 688.
const MATERIALS: u32 = 160;
const GLOBAL: u32 = 688;
const DRAW_CONSTANTS: u32 = 56;

/// What a host slot showed where the texture it should show was not there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Shown {
    /// Nothing: a null view, or the neutral texture.
    #[default]
    Null,
    /// The view the slot showed before (kept until the new one's upload has
    /// run).
    Older,
    /// No host slot: the title's slot lies past the host heap (capped).
    PastHeap,
    /// A texture a table names whose upload was left out (no staging
    /// buffer).
    LeftOut,
    /// A texture a table names that has no host copy.
    NoCopy,
}

impl Shown {
    fn name(self) -> &'static str {
        match self {
            Shown::Null => "null",
            Shown::Older => "older",
            Shown::PastHeap => "past_heap",
            Shown::LeftOut => "left_out",
            Shown::NoCopy => "no_copy",
        }
    }
}

/// A texture as the title described it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Desc {
    /// Its memory (of the levels the view shows).
    address: u64,
    bytes: u64,
    width: u64,
    height: u32,
    format: u32,
    levels: u32,
    /// Array slices (a volume's depth): the bytes alone did not tell 128x128
    /// R16 depth textures of six slices from ones of twelve.
    layers: u32,
    /// A texture the title placed in memory (else a texture object).
    placed: bool,
}

/// A texture a look found not there.
#[derive(Clone, Copy, Debug)]
struct Missing {
    /// (heap, title slot); (0, resource) for a texture a table names.
    key: (usize, u64),
    shown: Shown,
    desc: Desc,
}

/// What one look at a draw found.
#[derive(Default)]
struct Look {
    /// Its words were read; its programs pick from the heap but it was not
    /// read (the frame's reads were spent); whether they pick is not known
    /// yet.
    scanned: bool,
    unscanned: bool,
    unknown: bool,
    /// Texture slots its words name: shown, shown while queued (uploaded in
    /// part, or to be looked at again), and the stand-ins by [`Shown`]:
    /// null, older, past the heap.
    found: [u32; 5],
    /// Of the textures its tables name: read, not there.
    tabled: [u32; 2],
    missing: Vec<Missing>,
    /// Watched textures ([`WATCH`]) it draws into or writes.
    wrote: Vec<usize>,
}

impl Look {
    /// Slots it picks that were not there.
    fn stand_ins(&self) -> u32 {
        self.found[2] + self.found[3] + self.found[4]
    }
}

/// A pass (the draw's pixel program, else its last; a dispatch's compute
/// program) in a window.
#[derive(Default)]
struct Pass {
    label: String,
    compute: bool,
    /// Its draws looked at; of them read; not read; not known yet.
    looked: u64,
    scanned: u64,
    unscanned: u64,
    unknown: u64,
    /// [`Look::found`] summed.
    found: [u64; 5],
    /// Looked-at draws that picked or read a texture not there.
    draws_missing: u64,
    /// [`Look::tabled`] summed.
    tabled: [u64; 2],
    bakes: u64,
}

impl Pass {
    fn add(&mut self, look: &Look, bake: bool) {
        self.looked += 1;
        self.scanned += u64::from(look.scanned);
        self.unscanned += u64::from(look.unscanned);
        self.unknown += u64::from(look.unknown);
        for (sum, n) in self.found.iter_mut().zip(look.found) {
            *sum += u64::from(n);
        }
        for (sum, n) in self.tabled.iter_mut().zip(look.tabled) {
            *sum += u64::from(n);
        }
        self.draws_missing += u64::from(look.stand_ins() > 0 || look.tabled[1] > 0);
        self.bakes += u64::from(bake);
    }

    /// Of its draws a frame, the estimate: all, and those that picked or
    /// read a texture not there (a share of the read ones, for what their
    /// words name; of all looked at, for their tables).
    fn per_frame(&self, frames: f64) -> (f64, f64) {
        let all = self.looked as f64 * f64::from(SAMPLE_EVERY) / frames.max(1.0);
        let share = self.draws_missing as f64 / self.looked.max(1) as f64;
        (all, all * share)
    }
}

/// A texture not there, in a window.
struct Texture {
    desc: Desc,
    shown: Shown,
    /// Looked-at draws that found it not there.
    draws: u64,
    /// The passes that did (the first few).
    passes: Vec<usize>,
    /// The frame a look first found it not there (in this window or the
    /// ones before without a break).
    since: u64,
}

/// A draw of the title's bake.
struct Bake {
    frame: u64,
    pass: usize,
    found: [u32; 5],
    first: Option<Desc>,
}

/// A texture uploaded again, by address, in a window.
#[derive(Default)]
struct Reupload {
    bytes: u64,
    times: u64,
    /// Frames between two uploads: summed, how many, the fewest.
    gaps: u64,
    gapped: u64,
    gap_min: u64,
    /// Found changed by the pass over textures picked by index, by a
    /// table's refresh.
    picked: bool,
    tabled: bool,
}

#[derive(Default)]
struct Window {
    passes: HashMap<usize, Pass>,
    textures: HashMap<(usize, u64), Texture>,
    bakes: Vec<Bake>,
    bakes_all: u64,
    bakes_missing: u64,
    reuploads: HashMap<u64, Reupload>,
    /// Watched textures ([`WATCH`]) drawn into or written: by which pass,
    /// how often.
    writers: HashMap<usize, (usize, u64)>,
    /// Entries not kept: the maps were full.
    dropped: u64,
}

/// Whether a shader's programs pick from the view heap: asked, no, yes.
const ASKED: u8 = 0;
const NO: u8 = 1;
const YES: u8 = 2;

#[derive(Default)]
struct State {
    window: Window,
    /// Frames counted since the last lines, and when they were written.
    frames: f64,
    since: Option<std::time::Instant>,
    /// By shader: [`ASKED`], [`NO`], [`YES`] ([`gate`]).
    gates: HashMap<usize, u8>,
    /// When a look first found each texture of the last window not there.
    first_seen: HashMap<(usize, u64), u64>,
    /// By address: the frame of the last upload again.
    last_upload: HashMap<u64, u64>,
    /// Watched textures: the pass that drew into them last ([`WATCH`]).
    drawn_by: HashMap<usize, String>,
    /// The counters of `crate::draw` at the last lines (for the changes).
    before: [u64; 4],
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(Default::default)
}

/// Looks and updates left out since the last lines because the lock was
/// taken.
static BUSY: AtomicU64 = AtomicU64::new(0);

/// The frame of the last scan, and the scans in it.
static SCANS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Textures the host draws into that lie in the memory of the textures
/// uploaded again most (the last lines'): a looked-at draw that draws into
/// one, or writes it, says which pass it is.
static WATCH: [AtomicUsize; TOP] = [const { AtomicUsize::new(0) }; TOP];

/// The title's view heap the last look read (for the queue's line).
static VIEW_HEAP: AtomicUsize = AtomicUsize::new(0);

/// The pass over textures picked by index since the last lines: by what
/// ended each run ([`Ended`]), the runs of each kind (the world's, a
/// frame's first, a bake's), the slots held back for want of room, and the
/// microseconds the runs took.
static ENDED: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
static RUNS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static HELD: AtomicU64 = AtomicU64::new(0);
static RUN_US: AtomicU64 = AtomicU64::new(0);

/// What a draw being bound on this thread is to this module.
#[derive(Clone, Copy)]
struct Now {
    /// Draws since the last look.
    count: u32,
    /// The draw is looked at; it is the title's bake.
    looked: bool,
    bake: bool,
    /// The upload `crate::texture::upload_from` was asked for last was left
    /// out.
    left_out: bool,
    /// [`Look::tabled`].
    tabled: [u32; 2],
}

thread_local! {
    static NOW: std::cell::Cell<Now> = const {
        std::cell::Cell::new(Now { count: 0, looked: false, bake: false, left_out: false, tabled: [0; 2] })
    };
    /// The textures a looked-at draw's tables name that are not there, and
    /// the watched textures it writes.
    static TABLED: std::cell::RefCell<Vec<Missing>> = const { std::cell::RefCell::new(Vec::new()) };
    static WROTE: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A draw or dispatch being bound (`crate::draw` `State::bind`); at its end
/// nothing more is noted of it.
pub(crate) struct Bind(());

impl Drop for Bind {
    fn drop(&mut self) {
        let mut now = NOW.get();
        if now.looked || now.bake {
            now.looked = false;
            now.bake = false;
            NOW.set(now);
        }
    }
}

/// A draw or dispatch is bound: whether it is looked at (one in
/// [`SAMPLE_EVERY`] of this thread's).
pub(crate) fn begin() -> Bind {
    if super::on() {
        let mut now = NOW.get();
        now.count += 1;
        if now.count >= SAMPLE_EVERY {
            now.count = 0;
            look_from(&mut now);
        }
        NOW.set(now);
    }
    Bind(())
}

fn look_from(now: &mut Now) {
    now.looked = true;
    now.left_out = false;
    now.tabled = [0; 2];
    TABLED.with(|t| t.borrow_mut().clear());
    WROTE.with(|w| w.borrow_mut().clear());
}

/// The draw being bound is one of the title's bake (`crate::draw`
/// `early_textures`): it is looked at.
pub(crate) fn baking(bake: bool) {
    if !bake || !super::on() {
        return;
    }
    let mut now = NOW.get();
    if !now.looked {
        look_from(&mut now);
    }
    now.bake = true;
    NOW.set(now);
}

/// The upload of a texture was left out (no staging buffer could be had).
pub(crate) fn left_out() {
    let mut now = NOW.get();
    // (Not one of the pass over textures picked by index.)
    if now.looked && crate::texture::PICKING.get().is_none() {
        now.left_out = true;
        NOW.set(now);
    }
}

/// A table of the draw being bound names texture `resource`, and
/// `crate::draw` `readable` made it ready (`aliased`: it shows a texture the
/// host writes): whether it is there.
pub(crate) fn table_read(resource: This, aliased: bool) {
    let mut now = NOW.get();
    // (The pass over textures picked by index makes them ready the same
    // way: not a table's.)
    // A null view (of no resource) is what the title wrote there: nothing
    // is missing. Counted as a texture without a host copy, the null
    // views of the skinning dispatches' tables led run report6's list
    // ("0x0 f0, 0 levels", 35,573 draws of `CS_PedStandardSkinning_*`).
    if !now.looked
        || resource.is_null()
        || crate::texture::PICKING.get().is_some()
        || crate::resource::buffer_bytes(resource).is_some()
    {
        return;
    }
    let left_out = std::mem::take(&mut now.left_out);
    now.tabled[0] += 1;
    let shown = if aliased {
        None
    } else {
        match crate::resource::made_copy(resource) {
            None => Some(Shown::NoCopy),
            // A target, depth or unordered access texture: the host's own.
            Some(copy) if copy.flags() & 0x7 != 0 => None,
            Some(_) => left_out.then_some(Shown::LeftOut),
        }
    };
    if let Some(shown) = shown {
        now.tabled[1] += 1;
        TABLED.with(|t| {
            let mut t = t.borrow_mut();
            if t.len() < MISSING_PER_LOOK {
                t.push(Missing { key: (0, resource as u64), shown, desc: object_desc(resource as usize) });
            }
        });
    }
    NOW.set(now);
}

/// The draw being bound writes texture `resource` through unordered access.
pub(crate) fn written(resource: usize) {
    if NOW.get().looked && watched(resource) {
        WROTE.with(|w| {
            let mut w = w.borrow_mut();
            if w.len() < 4 {
                w.push(resource);
            }
        });
    }
}

fn watched(resource: usize) -> bool {
    resource != 0 && WATCH.iter().any(|w| w.load(Relaxed) == resource)
}

/// The draw or dispatch `p` is bound (its heaps `heaps`, its root arguments
/// `roots`, its targets `targets`): if it is looked at, what it picks.
pub(crate) fn bound(p: &HostPipeline, heaps: [usize; 2], roots: &[Root], targets: &[usize]) {
    let now = NOW.get();
    if !now.looked {
        return;
    }
    let Some(pass) = pass_stage(p) else {
        return;
    };
    let frame = crate::frame::current();
    let mut look = Look { tabled: now.tabled, ..Default::default() };
    look.missing = TABLED.with(|t| std::mem::take(&mut *t.borrow_mut()));
    look.wrote = WROTE.with(|w| std::mem::take(&mut *w.borrow_mut()));
    look.wrote.extend(targets.iter().copied().filter(|&t| watched(t)));
    match gate(p) {
        Some(true) if now.bake || scan_allowed(frame) => {
            if let Some(heap) = heaps
                .iter()
                .filter(|&&h| h != 0)
                .map(|&h| crate::descriptor::heap(h as This))
                .find(|h| !h.samplers())
                && let Some(host) = heap.host()
            {
                VIEW_HEAP.store(std::ptr::from_ref(heap) as usize, Relaxed);
                scan(p, heap, host, roots, &mut look);
                look.scanned = true;
            }
        }
        Some(true) => look.unscanned = true,
        Some(false) => {}
        None => look.unknown = true,
    }
    // (Read once, outside the lock.)
    let _ = pass.shader.name();
    record(pass, p.compute, look, now.bake, frame);
}

/// The stage a pass is named by: a draw's pixel program, else its last; a
/// dispatch's compute program.
fn pass_stage(p: &HostPipeline) -> Option<&Stage> {
    p.stages.iter().find(|s| s.shader.stage == "pixel").or(p.stages.last())
}

/// Whether a scan may be made in `frame` ([`SCANS_PER_FRAME`]).
fn scan_allowed(frame: u64) -> bool {
    if SCANS[0].swap(frame, Relaxed) != frame {
        SCANS[1].store(0, Relaxed);
    }
    SCANS[1].fetch_add(1, Relaxed) < SCANS_PER_FRAME
}

/// Whether a program of `p` picks from the view heap: `None` until a
/// thread of ours has read their programs ([`ask`]).
fn gate(p: &HostPipeline) -> Option<bool> {
    let Ok(mut state) = state().try_lock() else {
        BUSY.fetch_add(1, Relaxed);
        return None;
    };
    let mut known = Some(false);
    for stage in &p.stages {
        let key = Arc::as_ptr(&stage.shader) as usize;
        match state.gates.get(&key) {
            Some(&YES) => return Some(true),
            Some(&NO) => {}
            Some(_) => known = None,
            None => {
                state.gates.insert(key, ASKED);
                ask(stage.shader.clone());
                known = None;
            }
        }
    }
    known
}

/// Has a thread of ours read whether `shader`'s programs pick from the
/// view heap (a parameter of theirs is its address): reading a container's
/// programs takes up to a millisecond, too long for the thread that binds.
fn ask(shader: Arc<crate::pipeline::Shader>) {
    use std::sync::mpsc::{Sender, channel};
    static ASKS: OnceLock<Option<Mutex<Sender<Arc<crate::pipeline::Shader>>>>> = OnceLock::new();
    let asks = ASKS.get_or_init(|| {
        let (send, asks) = channel::<Arc<crate::pipeline::Shader>>();
        std::thread::Builder::new()
            .name("victory-insight".into())
            .spawn(move || {
                use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
                // SAFETY: this thread's own.
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
                for shader in asks {
                    let yes = shader.programs().is_some_and(|all| {
                        all.iter().any(|program| program.layout.iter().any(|p| p.root == RootType::ResourceHeap))
                    });
                    let key = Arc::as_ptr(&shader) as usize;
                    state().lock().unwrap_or_else(|e| e.into_inner()).gates.insert(key, if yes { YES } else { NO });
                }
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    if let Some(asks) = asks {
        let _ = asks.lock().unwrap_or_else(|e| e.into_inner()).send(shader);
    }
}

/// Appends the words of the `len` bytes of title memory at `address` (at
/// most [`READ_BYTES`]) to `words`; nothing if a page of them is not there.
fn read_words(words: &mut Vec<u32>, address: u64, len: usize) {
    let mut bytes = [0u8; READ_BYTES];
    let n = len.min(READ_BYTES) & !3;
    if n == 0 || !crate::host::read_into(address as *const u8, &mut bytes[..n]) {
        return;
    }
    words.extend(bytes[..n].chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])));
}

/// The slot numbers among `words`: not 0, below `most`, each once, at most
/// [`SLOTS_PER_LOOK`] (the first ones found).
fn candidates(words: &[u32], most: u32) -> Vec<u32> {
    let mut slots: Vec<u32> = words.iter().copied().filter(|&w| w != 0 && w < most).collect();
    slots.sort_unstable();
    slots.dedup();
    slots.truncate(SLOTS_PER_LOOK);
    slots
}

/// Reads the words of the draw's root constants, small buffers and the
/// title's material records as slot numbers of `heap` (see the module's
/// notes), and notes in `look` what its host slots show.
fn scan(p: &HostPipeline, heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, roots: &[Root], look: &mut Look) {
    let mut words: Vec<u32> = Vec::with_capacity(512);
    for root in roots {
        if let Root::Constants(values) = root {
            words.extend(values.iter().take(64));
        }
    }
    let entry = |slot: u8, dwords: u32| -> Option<View> {
        match roots.get(usize::from(slot)) {
            Some(Root::Table(table)) => crate::descriptor::view(table + u64::from(dwords) * 4),
            _ => None,
        }
    };
    let range = |view: &View| match view {
        View::Constant(address, size) => Some((*address, u64::from(*size))),
        other => crate::descriptor::host::buffer_range(other),
    };
    for stage in &p.stages {
        let t = stage.translated();
        let mut material = None;
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let Some((address, len)) = entry(u.slot, u.table_offset_dwords).as_ref().and_then(range) else {
                continue;
            };
            if len > SMALL_BUFFER {
                continue;
            }
            read_words(&mut words, address, len as usize);
            if u.slot == 1 && u.table_offset_dwords == DRAW_CONSTANTS && len >= 0x20 {
                let mut word = [0u8; 4];
                if crate::host::read_into((address + 0x1c) as *const u8, &mut word) {
                    material = Some(u64::from(u32::from_le_bytes(word)));
                }
            }
        }
        let uses = |slot: u8, dwords: u32| {
            t.used.iter().any(|u| u.root == RootType::Table && u.slot == slot && u.table_offset_dwords == dwords)
        };
        if let Some(at) = material
            && uses(0, MATERIALS)
            && let Some((base, len)) = entry(0, MATERIALS).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            if at + 64 <= len {
                read_words(&mut words, base + at, 64);
            }
            if at + 1936 + 512 <= len {
                read_words(&mut words, base + at + 1936, 512);
            }
        }
        if uses(0, GLOBAL)
            && let Some(slot) = t.used.iter().find(|u| u.root == RootType::Constants).map(|u| u.slot)
            && let Some(Root::Constants(values)) = roots.get(usize::from(slot))
            && let Some(&at) = values.get(1)
            && let Some((base, len)) = entry(0, GLOBAL).as_ref().and_then(crate::descriptor::host::buffer_range)
            && u64::from(at) + 64 <= len
        {
            read_words(&mut words, base + u64::from(at), 64);
        }
    }
    // (A title heap has some 1.2 million slots; most words are floats, far
    // past that.)
    let heap_at = std::ptr::from_ref(heap) as usize;
    for index in candidates(&words, 1 << 22) {
        let Some(handle) = heap.handle(index) else {
            continue;
        };
        if crate::descriptor::record_at(handle).is_none() {
            continue;
        }
        let Some(view) = crate::descriptor::view(handle) else {
            continue;
        };
        if !crate::descriptor::host::is_texture_view(&view) {
            continue;
        }
        let (shown, queued) = host.insight_shown(index, handle);
        let shown = match shown {
            0 => {
                look.found[usize::from(queued)] += 1;
                continue;
            }
            1 => Shown::Null,
            2 => Shown::Older,
            _ => Shown::PastHeap,
        };
        look.found[2 + shown as usize] += 1;
        if look.missing.len() < MISSING_PER_LOOK {
            look.missing.push(Missing { key: (heap_at, u64::from(index)), shown, desc: view_desc(&view) });
        }
    }
}

/// A texture view's texture as the title described it.
fn view_desc(view: &View) -> Desc {
    match view {
        View::Placed(false, resource, desc) => {
            let first = crate::resource::first_mip(desc);
            Desc {
                address: u64::from(desc[10]) | u64::from(desc[11]) << 32,
                bytes: crate::resource::placed_bytes_from(resource, first).unwrap_or(0),
                ..placed_desc(resource)
            }
        }
        View::Shader(object, _) => object_desc(*object),
        _ => Desc::default(),
    }
}

/// What the words of a resource description say of a texture's shape
/// (`crate::resource::ResourceDesc`: width at words 4 and 5, height at 6,
/// layers and levels at 7, format at 8).
fn placed_desc(resource: &[u32; 14]) -> Desc {
    Desc {
        width: u64::from(resource[4]) | u64::from(resource[5]) << 32,
        height: resource[6],
        levels: resource[7] >> 16,
        layers: resource[7] & 0xffff,
        format: resource[8],
        placed: true,
        ..Desc::default()
    }
}

/// A texture object as the title described it.
fn object_desc(object: usize) -> Desc {
    let this = object as This;
    let Some((at, desc)) = crate::resource::texture_memory(this) else {
        return Desc::default();
    };
    let [width, height, format, levels] = desc.shape();
    let bytes = crate::resource::title_texture(this).map_or(0, |(_, _, size)| size as u64);
    Desc { address: at as u64, bytes, width: u64::from(width), height, format, levels, layers: desc.layers(), placed: false }
}

/// Notes a look at a draw of `pass` (`compute`: a dispatch's) in `frame`.
fn record(pass: &Stage, compute: bool, look: Look, bake: bool, frame: u64) {
    let Ok(mut guard) = state().try_lock() else {
        BUSY.fetch_add(1, Relaxed);
        return;
    };
    let state = &mut *guard;
    let key = Arc::as_ptr(&pass.shader) as usize;
    let w = &mut state.window;
    if !w.passes.contains_key(&key) && w.passes.len() >= KEPT {
        w.dropped += 1;
        return;
    }
    w.passes
        .entry(key)
        .or_insert_with(|| Pass { label: pass.shader.label(), compute, ..Default::default() })
        .add(&look, bake);
    for &target in &look.wrote {
        let writer = w.writers.entry(target).or_insert((key, 0));
        *writer = (key, writer.1 + 1);
    }
    if bake {
        w.bakes_all += 1;
        w.bakes_missing += u64::from(look.stand_ins() > 0 || look.tabled[1] > 0);
        if w.bakes.len() < 64 {
            w.bakes.push(Bake { frame, pass: key, found: look.found, first: look.missing.first().map(|m| m.desc) });
        }
    }
    for m in look.missing {
        if state.first_seen.len() >= 4 * KEPT && !state.first_seen.contains_key(&m.key) {
            state.first_seen.clear();
        }
        let since = *state.first_seen.entry(m.key).or_insert(frame);
        if !w.textures.contains_key(&m.key) && w.textures.len() >= KEPT {
            w.dropped += 1;
            continue;
        }
        let t = w.textures.entry(m.key).or_insert_with(|| Texture {
            desc: m.desc,
            shown: m.shown,
            draws: 0,
            passes: Vec::new(),
            since,
        });
        t.draws += 1;
        t.shown = m.shown;
        if !t.passes.contains(&key) && t.passes.len() < 4 {
            t.passes.push(key);
        }
    }
}

/// A texture of `bytes` at title address `at` was uploaded again because
/// its bytes changed after its upload: found by the pass over textures
/// picked by index (`picked`), or by a refresh for a draw that reads it
/// through a table.
pub(crate) fn uploaded_again(at: u64, bytes: u64, picked: bool) {
    if !super::on() {
        return;
    }
    let frame = crate::frame::current();
    let Ok(mut guard) = state().try_lock() else {
        BUSY.fetch_add(1, Relaxed);
        return;
    };
    let state = &mut *guard;
    if state.last_upload.len() >= 4 * KEPT && !state.last_upload.contains_key(&at) {
        state.last_upload.clear();
    }
    let last = state.last_upload.insert(at, frame);
    let w = &mut state.window;
    if !w.reuploads.contains_key(&at) && w.reuploads.len() >= KEPT {
        w.dropped += 1;
        return;
    }
    let r = w.reuploads.entry(at).or_insert_with(|| Reupload { bytes, gap_min: u64::MAX, ..Default::default() });
    r.times += 1;
    r.bytes = r.bytes.max(bytes);
    r.picked |= picked;
    r.tabled |= !picked;
    if let Some(last) = last {
        let gap = frame.saturating_sub(last);
        r.gaps += gap;
        r.gapped += 1;
        r.gap_min = r.gap_min.min(gap);
    }
}

/// What ended a run of the pass over textures picked by index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    /// It served all it was handed.
    Served,
    /// It served all it was handed, and that was the most a run is handed:
    /// more were due.
    Count,
    /// Its time (`VICTORY_TEXTURE_STAGE_MS`, or an early run's or a bake's).
    Time,
    /// What the frame's runs had left of their shared time
    /// (`VICTORY_TEXSPK_PASS_MS`, `crate::draw` `frame_pass_ms`), less than
    /// its own.
    Frame,
    /// Its bytes (`VICTORY_TEXTURE_STAGE_MB`, or the frame's).
    Bytes,
    /// The card had no room: more than 256 slots held back.
    Room,
    /// A staging buffer was refused or put off (`crate::residency`).
    Staging,
}

const ENDS: [Ended; 7] = [Ended::Served, Ended::Count, Ended::Time, Ended::Frame, Ended::Bytes, Ended::Room, Ended::Staging];

impl Ended {
    fn name(self) -> &'static str {
        match self {
            Ended::Served => "served",
            Ended::Count => "count",
            Ended::Time => "time",
            Ended::Frame => "frame",
            Ended::Bytes => "bytes",
            Ended::Room => "room",
            Ended::Staging => "staging",
        }
    }
}

/// The slots one run of the pass is handed at most (`crate::draw`
/// `heap_textures`; a bake's more).
const HANDED_MOST: usize = 4096;

/// What ended a run: past its bytes (`bytes_up`) or its time (`time_up`)
/// when it stopped, the slots it held back for want of room (`refused`),
/// whether it served all it was handed (`served`), and how many those were
/// (`handed`).
fn ended(time_up: bool, bytes_up: bool, refused: u32, served: bool, handed: usize) -> Ended {
    if bytes_up && !served {
        Ended::Bytes
    } else if time_up && !served {
        Ended::Time
    } else if refused > 256 {
        Ended::Room
    } else if !served {
        Ended::Staging
    } else if handed >= HANDED_MOST {
        Ended::Count
    } else {
        Ended::Served
    }
}

/// [`ended`]'s answer, with a run out of time by the frame's share of it
/// (`frame_up`: that share was less than the run's own time) as
/// [`Ended::Frame`].
fn by_frame(end: Ended, frame_up: bool) -> Ended {
    if end == Ended::Time && frame_up { Ended::Frame } else { end }
}

/// A run of the pass over textures picked by index ended (`crate::draw`
/// `heap_textures`): `bake` is its budget's (`None`: the world's own run;
/// `Some(false)`: a frame's first; `Some(true)`: before a bake), `took` its
/// time, `frame_up` whether its time was the frame's share ([`by_frame`]),
/// and the rest as [`ended`] takes them.
pub(crate) fn pass_ended(
    bake: Option<bool>,
    took: std::time::Duration,
    [time_up, bytes_up, frame_up]: [bool; 3],
    refused: u32,
    served: bool,
    handed: usize,
) {
    if !super::on() {
        return;
    }
    let end = by_frame(ended(time_up, bytes_up, refused, served, handed), frame_up);
    let at = ENDS.iter().position(|&e| e == end).unwrap_or(0);
    ENDED[at].fetch_add(1, Relaxed);
    RUNS[match bake {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    }]
    .fetch_add(1, Relaxed);
    HELD.fetch_add(u64::from(refused), Relaxed);
    RUN_US.fetch_add(took.as_micros() as u64, Relaxed);
}

/// What the queue of textures picked by index holds of a slot, by
/// `crate::descriptor::host::HostHeap::insight_queue`'s state.
fn why(state: u64) -> &'static str {
    match state {
        0 => "due",
        1 => "due_later",
        2 => "memory_not_mapped",
        3 => "in_part",
        4 => "no_room_held",
        5 => "looked_at_again",
        _ => "not_queued",
    }
}

/// The window's lines (`super::flush`, every second): written every 5 s,
/// `frames` frames since the call before.
pub(crate) fn flush(frames: f64) {
    let (window, frames, counts, drawn_by) = {
        let mut state = state().lock().unwrap_or_else(|e| e.into_inner());
        state.frames += frames;
        let Some(since) = state.since else {
            state.since = Some(std::time::Instant::now());
            return;
        };
        if since.elapsed() < std::time::Duration::from_millis(4900) {
            return;
        }
        state.since = Some(std::time::Instant::now());
        let window = std::mem::take(&mut state.window);
        let frames = std::mem::take(&mut state.frames).max(1.0);
        state.first_seen.retain(|key, _| window.textures.contains_key(key));
        for (target, (pass, _)) in &window.writers {
            if let Some(p) = window.passes.get(pass) {
                state.drawn_by.insert(*target, p.label.clone());
            }
        }
        let now = [
            crate::draw::HEAP_TEXTURES.load(Relaxed),
            crate::draw::HEAP_TEXTURE_BYTES.load(Relaxed),
            crate::draw::HEAP_TEXTURES_FULL.load(Relaxed),
            crate::draw::HEAP_TEXTURES_RECHECKED[1].load(Relaxed),
        ];
        let before = std::mem::replace(&mut state.before, now);
        (window, frames, [now, before], state.drawn_by.clone())
    };
    let frame = crate::frame::current();
    let now_ms = crate::host::now_ms();
    // The queue as it is now, if its lock is free, with the bytes of its
    // backlog (looked up while the heap is known to be there).
    let heap = VIEW_HEAP.load(Relaxed);
    let queue = (heap != 0)
        .then(|| {
            crate::descriptor::with_heap(heap, |heap| {
                let slots = heap.host()?.insight_queue(frame)?;
                let bytes = |index: u32| {
                    let view = crate::descriptor::view(heap.handle(index)?)?;
                    crate::descriptor::host::is_texture_view(&view).then(|| view_desc(&view).bytes)
                };
                let summary = summary(&slots, frame, now_ms, &bytes);
                Some((slots, summary))
            })
        })
        .flatten()
        .flatten();
    // Of the textures listed that the queue does not hold, why, where the
    // heap knows (`HostHeap::insight_unqueued`): a dozen lookups.
    let unqueued: Unqueued = (heap != 0)
        .then(|| {
            crate::descriptor::with_heap(heap, |h| {
                let Some(host) = h.host() else {
                    return Unqueued::new();
                };
                let held = |index: u64| {
                    queue.as_ref().is_some_and(|(slots, _)| slots.binary_search_by_key(&index, |s| u64::from(s.0)).is_ok())
                };
                listed(&window, frame)
                    .into_iter()
                    .filter(|(key, t)| key.0 == heap && matches!(t.shown, Shown::Null | Shown::Older) && !held(key.1))
                    .filter_map(|(key, _)| {
                        let index = u32::try_from(key.1).ok()?;
                        let view = crate::descriptor::view(h.handle(index)?)?;
                        Some((*key, host.insight_unqueued(index, &view, frame)?))
                    })
                    .collect()
            })
        })
        .flatten()
        .unwrap_or_default();
    let at = At { frames, frame, now_ms };
    for line in lines(&window, at, counts, queue.as_ref(), &drawn_by, &unqueued) {
        tracing::info!("insight textures: {line}");
    }
    tracing::info!("insight textures: {}", writers_line());
}

/// The line of textures the host renders to or writes that are shown
/// through another at their memory (`crate::resource::share_writers`), since
/// the start, and of the slots that wait for a host copy now.
fn writers_line() -> String {
    let shared = &crate::resource::SHARED;
    let (textures, slots) = crate::descriptor::waiting_now();
    format!(
        "writers shared={} slices_apart={} made_due={} slots_made={} unlike_made={} waiting_textures={textures} waiting_slots={slots}",
        shared[0].load(Relaxed),
        shared[1].load(Relaxed),
        shared[2].load(Relaxed),
        crate::descriptor::SLOTS_THROUGH_WRITER.load(Relaxed),
        shared[3].load(Relaxed),
    )
}

/// When a window's lines are written: its frames, the frame and the
/// moment (`crate::host::now_ms`).
#[derive(Clone, Copy)]
struct At {
    frames: f64,
    frame: u64,
    now_ms: u64,
}

/// A texture's shape on a line.
fn desc_fields(d: &Desc) -> String {
    format!(
        "address={:#x} bytes={} width={} height={} format={} levels={} layers={} kind={}",
        d.address,
        d.bytes,
        d.width,
        d.height,
        d.format,
        d.levels,
        d.layers,
        if d.placed { "placed" } else { "object" }
    )
}

/// The `n` entries of `items` that come first by `key` (largest first), of
/// those for which it is not 0.
fn top<T, K: Ord + Default + Copy>(items: impl Iterator<Item = T>, n: usize, key: impl Fn(&T) -> K) -> Vec<T> {
    let mut all: Vec<T> = items.filter(|t| key(t) != K::default()).collect();
    all.sort_by_key(|t| std::cmp::Reverse(key(t)));
    all.truncate(n);
    all
}

/// The queue's slots, as `crate::descriptor::host::HostHeap::insight_queue`
/// gives them, and what they say ([`summary`]).
type Queue = (Vec<(u32, [u64; 3])>, Summary);

/// Of the textures a window lists, the ones the queue does not hold, by
/// key: why, where the host heap knows (`HostHeap::insight_unqueued`: a
/// texture the host writes, with or without its host copy; a placed view
/// made stale; a slot of draws' tables); the others are `not_queued`.
type Unqueued = HashMap<(usize, u64), &'static str>;

/// The textures of window `w` its lines list at `frame`, in their order.
fn listed(w: &Window, frame: u64) -> Vec<(&(usize, u64), &Texture)> {
    top(w.textures.iter(), TOP, |(_, t)| (t.draws, frame.saturating_sub(t.since)))
}

/// The lines of window `w` (`at`); `counts` are the counters of
/// `crate::draw` now and at the last lines, `queue` the queue now,
/// `drawn_by` the passes that drew into watched textures, and `unqueued`
/// what is known of listed textures the queue does not hold.
fn lines(
    w: &Window,
    at: At,
    counts: [[u64; 4]; 2],
    queue: Option<&Queue>,
    drawn_by: &HashMap<usize, String>,
    unqueued: &Unqueued,
) -> Vec<String> {
    let At { frames, frame, now_ms } = at;
    let mut out = Vec::new();
    let sum = |i: usize| w.passes.values().map(|p| p.found[i]).sum::<u64>();
    let all = |f: fn(&Pass) -> u64| w.passes.values().map(f).sum::<u64>();
    out.push(format!(
        "window frames={frames:.0} sample_every={SAMPLE_EVERY} looked={} scanned={} unscanned={} unknown={} draws_missing={} \
         shown={} shown_queued={} null={} older={} past_heap={} tabled={} tabled_missing={} bakes={} bakes_missing={} busy={} dropped={}",
        all(|p| p.looked),
        all(|p| p.scanned),
        all(|p| p.unscanned),
        all(|p| p.unknown),
        all(|p| p.draws_missing),
        sum(0),
        sum(1),
        sum(2),
        sum(3),
        sum(4),
        all(|p| p.tabled[0]),
        all(|p| p.tabled[1]),
        w.bakes_all,
        w.bakes_missing,
        BUSY.swap(0, Relaxed),
        w.dropped,
    ));
    let label = |key: &usize| w.passes.get(key).map_or("?", |p| p.label.as_str());
    for (rank, (key, p)) in top(w.passes.iter(), TOP, |(_, p)| p.draws_missing).into_iter().enumerate() {
        let (per_frame, missing) = p.per_frame(frames);
        let textures = w.textures.values().filter(|t| t.passes.contains(key)).count();
        out.push(format!(
            "pass rank={} pass=\"{}\" kind={} looked={} scanned={} unscanned={} draws_missing={} draws_per_frame={per_frame:.1} \
             missing_per_frame={missing:.1} textures_missing={textures} shown={} null={} older={} past_heap={} tabled={} tabled_missing={} bakes={}",
            rank + 1,
            p.label,
            if p.compute { "compute" } else { "draw" },
            p.looked,
            p.scanned,
            p.unscanned,
            p.draws_missing,
            p.found[0] + p.found[1],
            p.found[2],
            p.found[3],
            p.found[4],
            p.tabled[0],
            p.tabled[1],
            p.bakes,
        ));
    }
    let slots = queue.map_or(&[][..], |(slots, _)| slots.as_slice());
    let queued = |index: u64| slots.binary_search_by_key(&index, |s| u64::from(s.0)).ok().map(|at| slots[at].1);
    for (rank, (key, t)) in listed(w, frame).into_iter().enumerate() {
        let (slot, in_queue) = match key.0 {
            0 => (None, None),
            _ => (Some(key.1), queued(key.1)),
        };
        let since = frame.saturating_sub(t.since);
        let (why, waited_frames, waited_ms) = match (t.shown, in_queue) {
            (Shown::LeftOut, _) => ("staging_left_out", since, None),
            (Shown::NoCopy, _) => ("no_host_copy", since, None),
            (Shown::PastHeap, _) => ("past_host_heap", since, None),
            (_, Some([written, began, state])) => (why(state), frame.saturating_sub(written), Some(now_ms.saturating_sub(began))),
            (_, None) => (unqueued.get(key).copied().unwrap_or(why(u64::MAX)), since, None),
        };
        let mut line = format!("texture rank={} ", rank + 1);
        if let Some(slot) = slot {
            let _ = write!(line, "slot={slot} ");
        }
        let _ = write!(
            line,
            "{} shown={} why={why} waited_frames={waited_frames} waited_ms={} draws={} passes={} first_pass=\"{}\"",
            desc_fields(&t.desc),
            t.shown.name(),
            waited_ms.map_or("-".to_owned(), |ms| ms.to_string()),
            t.draws,
            t.passes.len(),
            t.passes.first().map_or("?", label),
        );
        out.push(line);
    }
    let bakes = w.bakes.iter().filter(|b| b.found[2..].iter().any(|&n| n > 0) || b.first.is_some());
    for b in bakes.take(BAKE_LINES) {
        let mut line = format!(
            "bake frame={} pass=\"{}\" shown={} null={} older={} past_heap={}",
            b.frame,
            label(&b.pass),
            b.found[0] + b.found[1],
            b.found[2],
            b.found[3],
            b.found[4]
        );
        if let Some(d) = &b.first {
            let _ = write!(line, " first_missing_address={:#x} first_missing_bytes={}", d.address, d.bytes);
        }
        out.push(line);
    }
    // The targets of these addresses are watched from now on.
    for target in &WATCH {
        target.store(0, Relaxed);
    }
    let mut watching = 0;
    let reuploads = top(w.reuploads.iter(), TOP, |(_, r)| if r.times > 1 { r.times } else { 0 });
    for (rank, (&address, r)) in reuploads.into_iter().enumerate() {
        let (writer, elsewhere, target) = writer_of(address, r.bytes);
        if let Some(target) = target
            && watching < TOP
        {
            WATCH[watching].store(target, Relaxed);
            watching += 1;
        }
        let drawn = target.and_then(|t| drawn_by.get(&t)).map_or("-", String::as_str);
        out.push(format!(
            "reupload rank={} address={address:#x} bytes={} times={} per_frame={:.2} gap_min={} gap_mean={:.1} found_by={} \
             writer=\"{writer}\" drawn_by=\"{drawn}\" blocks_elsewhere={elsewhere}",
            rank + 1,
            r.bytes,
            r.times,
            r.times as f64 / frames,
            if r.gapped > 0 { r.gap_min } else { 0 },
            if r.gapped > 0 { r.gaps as f64 / r.gapped as f64 } else { 0.0 },
            match (r.picked, r.tabled) {
                (true, true) => "both",
                (true, false) => "picked",
                _ => "table",
            },
        ));
    }
    out.push(queue_line(frames, counts, queue.map(|(_, s)| s)));
    out
}

/// What may have written the texture memory of `bytes` at `at`, a texture
/// uploaded again: a texture the host draws into or writes there (or at an
/// address that shows the same pages), one the host copied into, or the
/// pages alone being the title's at other addresses too; the number of its
/// 64 KiB blocks shown elsewhere, and the target found.
fn writer_of(at: u64, bytes: u64) -> (String, usize, Option<usize>) {
    let end = at + bytes.max(1);
    let elsewhere = crate::inplace::shown_elsewhere(at as usize & !0xffff, end as usize);
    // Where the same pages begin at other addresses.
    let mut starts = vec![at];
    if let Some((page, others)) = elsewhere.first() {
        let delta = (*page as u64).saturating_sub(at & !0xffff);
        starts.extend(others.iter().map(|&o| (o as u64).wrapping_sub(delta) | (at & 0xffff)));
    }
    for (i, &start) in starts.iter().enumerate().take(8) {
        let there = if i == 0 { "" } else { " (the same pages at another address)" };
        if let Some((t_at, target, [width, height, format])) = crate::resource::target_over(start, start + bytes.max(1)) {
            let back = if crate::texback::wanted(target as This) { ", copied back to title memory" } else { "" };
            return (format!("target {t_at:#x} {width}x{height} f{format}{there}{back}"), elsewhere.len(), Some(target));
        }
        if let Some((c_at, c_bytes, width, height, format)) = crate::texture::host_written_over(start, start + bytes.max(1)) {
            return (format!("host copy into {c_at:#x} {c_bytes} bytes {width}x{height} f{format}{there}"), elsewhere.len(), None);
        }
    }
    let writer = match elsewhere.first() {
        None => "unknown: no target, copy or other mapping of its memory found".to_owned(),
        Some((_, others)) => format!("its pages are the title's at {} other address(es) too: written there", others.len()),
    };
    (writer, elsewhere.len(), None)
}

/// The queue's line: the census of the last run of the pass (`crate::draw`
/// `HEAP_TEXTURES_QUEUE`), what the queue holds now (`queue`, if its lock
/// was free), the uploads since the last lines (`counts`: `crate::draw`'s
/// counters now and then), and what ended the runs of the pass.
fn queue_line(frames: f64, [now, before]: [[u64; 4]; 2], queue: Option<&Summary>) -> String {
    let [slots, due, memory, part, oldest] = crate::draw::HEAP_TEXTURES_QUEUE.each_ref().map(|c| c.load(Relaxed));
    let d = |i: usize| now[i].saturating_sub(before[i]);
    let mut line = format!(
        "queue slots={slots} due={due} waiting_memory={memory} in_part={part} oldest_due_frames={oldest} \
         uploads_per_frame={:.1} uploaded_mb_per_frame={:.1} changed_after_upload={} no_room_runs={}",
        d(0) as f64 / frames,
        d(1) as f64 / frames / f64::from(1 << 20),
        d(3),
        d(2),
    );
    match queue {
        Some(s) => {
            let _ = write!(
                line,
                " held={} due_later={} looked_again={} backlog={} backlog_mb={:.0} oldest_backlog_frames={} oldest_backlog_ms={}",
                s.counts[4], s.counts[1], s.counts[5], s.backlog, s.backlog_mb, s.oldest_frames, s.oldest_ms
            );
        }
        None => line.push_str(" held=- backlog=-"),
    }
    let runs = RUNS.each_ref().map(|r| r.swap(0, Relaxed));
    let _ = write!(
        line,
        " runs={} early_runs={} bake_runs={} run_ms_per_frame={:.1} held_back={}",
        runs[0],
        runs[1],
        runs[2],
        RUN_US.swap(0, Relaxed) as f64 / 1e3 / frames,
        HELD.swap(0, Relaxed)
    );
    for (end, count) in ENDS.iter().zip(&ENDED) {
        let _ = write!(line, " ended_{}={}", end.name(), count.swap(0, Relaxed));
    }
    let setting = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| "-".to_owned());
    let _ = write!(
        line,
        " stage_ms={} stage_mb={} frame_ms={}",
        setting("VICTORY_TEXTURE_STAGE_MS"),
        setting("VICTORY_TEXTURE_STAGE_MB"),
        setting("VICTORY_TEXSPK_PASS_MS")
    );
    line
}

/// What the queue's slots say: how many in each state, and of the backlog
/// (due, uploaded in part or held back: what a run would upload) how many,
/// their megabytes (of at most 4,096 looked up, the rest taken as those),
/// and the longest one has waited since it was written.
struct Summary {
    counts: [u64; 6],
    backlog: u64,
    backlog_mb: f64,
    oldest_frames: u64,
    oldest_ms: u64,
}

fn summary(slots: &[(u32, [u64; 3])], frame: u64, now_ms: u64, bytes: &dyn Fn(u32) -> Option<u64>) -> Summary {
    const LOOKED_UP: usize = 4096;
    let mut s = Summary { counts: [0; 6], backlog: 0, backlog_mb: 0.0, oldest_frames: 0, oldest_ms: 0 };
    let (mut looked, mut sum) = (0usize, 0u64);
    for &(index, [written, since, state]) in slots {
        if let Some(c) = s.counts.get_mut(state as usize) {
            *c += 1;
        }
        if !matches!(state, 0 | 3 | 4) {
            continue;
        }
        s.backlog += 1;
        s.oldest_frames = s.oldest_frames.max(frame.saturating_sub(written));
        s.oldest_ms = s.oldest_ms.max(now_ms.saturating_sub(since));
        if looked < LOOKED_UP {
            looked += 1;
            sum += bytes(index).unwrap_or(0);
        }
    }
    if looked > 0 {
        s.backlog_mb = sum as f64 * s.backlog as f64 / looked as f64 / f64::from(1 << 20);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_numbers_are_the_small_words_once() {
        let words = [0, 7, 0x3f80_0000, 7, 1_200_000, 3, u32::MAX, 3, 9];
        assert_eq!(candidates(&words, 1 << 22), vec![3, 7, 9, 1_200_000]);
        assert_eq!(candidates(&words, 8), vec![3, 7]);
        let many: Vec<u32> = (1..5000).collect();
        assert_eq!(candidates(&many, 1 << 22).len(), SLOTS_PER_LOOK);
    }

    #[test]
    fn a_run_of_the_pass_ends_by_what_stopped_it() {
        assert_eq!(ended(false, true, 0, false, 100), Ended::Bytes);
        assert_eq!(ended(true, false, 0, false, 100), Ended::Time);
        // Past its time once all was served: served.
        assert_eq!(ended(true, false, 0, true, 100), Ended::Served);
        assert_eq!(ended(false, false, 300, true, 100), Ended::Room);
        assert_eq!(ended(false, false, 10, false, 100), Ended::Staging);
        assert_eq!(ended(false, false, 0, true, HANDED_MOST), Ended::Count);
        assert_eq!(ended(false, false, 0, true, 10), Ended::Served);
        // Out of time by the frame's share: frame; else as it was.
        assert_eq!(by_frame(Ended::Time, true), Ended::Frame);
        assert_eq!(by_frame(Ended::Time, false), Ended::Time);
        assert_eq!(by_frame(Ended::Served, true), Ended::Served);
        assert_eq!(by_frame(Ended::Bytes, true), Ended::Bytes);
    }

    #[test]
    fn the_top_are_the_largest_and_not_the_empty() {
        let items = [(1, 5), (2, 0), (3, 9), (4, 5), (5, 1)];
        let got: Vec<i32> = top(items.iter(), 3, |&&(_, k)| k).into_iter().map(|&(id, _)| id).collect();
        assert_eq!(got, vec![3, 1, 4]);
        assert!(top(items.iter(), 5, |&&(_, k)| k).iter().all(|&&(_, k)| k > 0));
    }

    #[test]
    fn a_pass_sums_its_looks_and_estimates_its_draws() {
        let mut pass = Pass::default();
        let missing = Look { scanned: true, found: [3, 1, 2, 0, 0], tabled: [4, 0], ..Default::default() };
        let fine = Look { scanned: true, found: [5, 0, 0, 0, 0], tabled: [2, 0], ..Default::default() };
        let table = Look { tabled: [1, 1], ..Default::default() };
        pass.add(&missing, false);
        pass.add(&fine, false);
        pass.add(&table, true);
        assert_eq!((pass.looked, pass.scanned, pass.draws_missing, pass.bakes), (3, 2, 2, 1));
        assert_eq!(pass.found, [8, 1, 2, 0, 0]);
        assert_eq!(pass.tabled, [7, 1]);
        // Three looked at in 32 frames: three draws a frame, two of them
        // with a texture not there.
        let (all, missing) = pass.per_frame(32.0);
        assert!((all - 3.0).abs() < 1e-9 && (missing - 2.0).abs() < 1e-9);
    }

    #[test]
    fn the_queue_summary_counts_the_backlog_and_its_bytes() {
        // (slot, [written, since ms, state]).
        let slots = [
            (1, [90, 1000, 0]),
            (2, [10, 500, 2]),
            (3, [50, 800, 4]),
            (4, [95, 1500, 3]),
            (5, [99, 1900, 5]),
            (6, [99, 1900, 1]),
        ];
        let s = summary(&slots, 100, 2000, &|index| Some(u64::from(index) << 20));
        assert_eq!(s.counts, [1, 1, 1, 1, 1, 1]);
        assert_eq!(s.backlog, 3);
        assert!((s.backlog_mb - 8.0).abs() < 1e-9, "slots 1, 3 and 4");
        assert_eq!((s.oldest_frames, s.oldest_ms), (50, 1200));
    }

    #[test]
    fn a_placed_description_reads_as_the_title_wrote_it() {
        let mut words = [0u32; 14];
        words[0] = 3;
        words[4] = 960;
        words[6] = 576;
        words[7] = 10 << 16 | 1;
        words[8] = 28;
        let d = placed_desc(&words);
        assert_eq!((d.width, d.height, d.levels, d.format, d.placed), (960, 576, 10, 28, true));
    }

    #[test]
    fn the_lines_of_a_window_name_its_passes_textures_and_uploads() {
        let mut w = Window::default();
        let ped = Pass {
            label: "ped:PS_DeferredPedTexturedNC_1234abcd (0123456789abcdef)".into(),
            looked: 10,
            scanned: 10,
            draws_missing: 4,
            found: [20, 0, 6, 1, 0],
            ..Default::default()
        };
        w.passes.insert(1, ped);
        w.passes.insert(2, Pass { label: "pixel aaaa".into(), looked: 5, scanned: 5, found: [9, 0, 0, 0, 0], ..Default::default() });
        let desc = Desc { address: 0x5000_0000, bytes: 65536, width: 256, height: 256, format: 71, levels: 9, layers: 1, placed: true };
        w.textures.insert((7, 42), Texture { desc, shown: Shown::Null, draws: 4, passes: vec![1], since: 90 });
        w.reuploads.insert(0x5_4c40_0000, Reupload { bytes: 2_211_840, times: 12, gaps: 44, gapped: 11, gap_min: 4, picked: true, tabled: false });
        w.reuploads.insert(0x6000_0000, Reupload { bytes: 4096, times: 1, gap_min: u64::MAX, tabled: true, ..Default::default() });
        let at = At { frames: 50.0, frame: 100, now_ms: 0 };
        let out = lines(&w, at, [[0; 4]; 2], None, &HashMap::new(), &Unqueued::new());
        assert!(out[0].starts_with("window frames=50 sample_every=32 looked=15 scanned=15"), "{}", out[0]);
        assert!(out[0].contains(" null=6 older=1 "), "{}", out[0]);
        // One pass with textures not there, then the texture, the address
        // uploaded again more than once, and the queue.
        assert!(out[1].starts_with("pass rank=1 pass=\"ped:PS_DeferredPedTexturedNC_1234abcd (0123456789abcdef)\" kind=draw"), "{}", out[1]);
        assert!(out[1].contains(" draws_per_frame=6.4 missing_per_frame=2.6 textures_missing=1 "), "{}", out[1]);
        assert!(out[2].starts_with("texture rank=1 slot=42 address=0x50000000 bytes=65536 width=256 height=256 format=71 levels=9 layers=1 kind=placed shown=null why=not_queued waited_frames=10"), "{}", out[2]);
        assert!(out[2].ends_with("first_pass=\"ped:PS_DeferredPedTexturedNC_1234abcd (0123456789abcdef)\""), "{}", out[2]);
        assert!(out[3].starts_with("reupload rank=1 address=0x54c400000 bytes=2211840 times=12"), "{}", out[3]);
        assert!(out[3].contains(" per_frame=0.24 gap_min=4 gap_mean=4.0 found_by=picked "), "{}", out[3]);
        assert!(out[3].contains(" writer=\"unknown: no target, copy or other mapping of its memory found\" drawn_by=\"-\""), "{}", out[3]);
        assert!(out[4].starts_with("queue slots="), "{}", out[4]);
        assert!(out[4].contains(" held=- backlog=- "), "{}", out[4]);
        assert_eq!(out.len(), 5);
    }

    /// A texture the queue does not hold says why where the heap knows; a
    /// texture the queue holds says its state there.
    #[test]
    fn a_texture_not_queued_says_why_where_that_is_known() {
        let mut w = Window::default();
        w.passes.insert(1, Pass { label: "pixel shadows".into(), looked: 3, scanned: 3, ..Default::default() });
        let desc = Desc { address: 0x9_86dc_0000, bytes: 393_216, width: 128, height: 128, format: 53, levels: 1, layers: 6, placed: false };
        for (slot, draws) in [(2047, 9), (2048, 8), (45, 7)] {
            w.textures.insert((7, slot), Texture { desc, shown: Shown::Null, draws, passes: vec![1], since: 90 });
        }
        let unqueued: Unqueued = [((7, 2047), "host_writes_no_copy"), ((7, 2048), "stale")].into_iter().collect();
        let summary = summary(&[(45, [95, 0, 2])], 100, 0, &|_| None);
        let queue: Queue = (vec![(45, [95, 0, 2])], summary);
        let out = lines(&w, At { frames: 5.0, frame: 100, now_ms: 0 }, [[0; 4]; 2], Some(&queue), &HashMap::new(), &unqueued);
        let texture = |slot: u64| out.iter().find(|l| l.starts_with("texture ") && l.contains(&format!(" slot={slot} "))).cloned().unwrap_or_default();
        assert!(texture(2047).contains(" why=host_writes_no_copy waited_frames=10 "), "{out:?}");
        assert!(texture(2048).contains(" why=stale "), "{out:?}");
        assert!(texture(45).contains(" why=memory_not_mapped waited_frames=5 "), "{out:?}");
    }

    #[test]
    fn a_texture_uploaded_again_counts_by_address_with_the_frames_between() {
        // (Its own address range: other tests may note uploads too.)
        let at = 0x7_7700_0000;
        for _ in 0..3 {
            uploaded_again(at, 4096, false);
        }
        let state = state().lock().unwrap_or_else(|e| e.into_inner());
        let r = &state.window.reuploads[&at];
        assert_eq!((r.times, r.gapped, r.gap_min, r.tabled, r.picked), (3, 2, 0, true, false));
    }
}
