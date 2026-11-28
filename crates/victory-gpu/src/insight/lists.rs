//! Insight, lists: what translating the title's command lists costs our
//! list threads, call by call (see `super`).
//!
//! With `VICTORY_THIN=1` the title's list calls are written down and our
//! list threads make them later (`crate::list::thin`). In the RTX 5060 Ti
//! run of 2026-11-28 those threads took 392 ms of thread time a frame for
//! 36,000 to 56,000 calls, 13 to 21 us a call where the console's driver
//! writes a call in about a microsecond; and the telemetry had them on the
//! processor for 1.4 cores of the 4.5 their time came to: two thirds of it
//! they stood. These lines say in which calls, in what inside them, and at
//! which locks:
//!
//! - every call of a stream ([`Calls`]): its kind ([`Kind`]) and its time,
//!   one clock read a call (the end of one call is the start of the next);
//! - of each list thread's draws, mesh dispatches, dispatches and indirect
//!   executions one in [`SAMPLE_EVERY`]: the time of the steps inside it
//!   ([`Step`], [`step`]: each step's own, less the steps inside it), two
//!   clock reads a step;
//! - every wait of any thread at the locks of [`Lock`] that another thread
//!   held ([`held`], [`read`], [`write`]): the lock is tried first, and the
//!   clock read only when the try fails;
//! - per piece of stream a list thread translates (some 150 calls), its
//!   time on the processor ([`Piece`]: the thread's cycles, two asks a
//!   piece): what of the translating it stood;
//! - the [`WORST`] slowest calls of the window: their kind, time and frame,
//!   the programs of the pipeline the list had set, and the step that took
//!   most of a sampled one.
//! - of every draw's and dispatch's tables ([`Count`], [`count`]): how each
//!   table was bound (where it lies, or afresh and why) and where the host
//!   descriptor of each slot came from (made by the driver, copied from a
//!   view the list made before, made and unchanged): the views line.
//!
//! Counted per thread, in a lane of its own that only its thread writes
//! (plain loads and stores of atomics), and merged at the flush.
//!
//! What it costs (measured on this PC's Ryzen, release build,
//! `tests::bench_the_clock_and_the_hooks`): a call counted 9 ns (one read of
//! the time-stamp counter, 9 ns against `Instant::now`'s 31, and a few
//! thread-local adds), 0.5 ms of thread time for 50,000 calls against the
//! 392 ms they took; a step outside a sampled call 2 ns, inside one some
//! 20 ns, a few dozen in one draw in eight (0.3 ms a frame for 2,600
//! draws); the thread's cycles 0.34 us an ask, two a piece (0.3 ms a frame
//! for 380 pieces); a lock nobody else holds the same 4 ns as before. Some
//! 1 ms of the list threads' 392 a frame, a quarter of a percent.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError};
use std::time::Instant;

use crate::pipeline::Shader;

/// Of each list thread's draws, mesh dispatches, dispatches and indirect
/// executions, one in this many has its steps timed.
pub(crate) const SAMPLE_EVERY: u32 = 8;

/// The slowest calls of a window that are named.
pub(crate) const WORST: usize = 10;

/// What a list call is, by the method the title called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Draw,
    Indexed,
    Mesh,
    Dispatch,
    Indirect,
    /// Root descriptor tables.
    Tables,
    /// Root constants and root views.
    Roots,
    Pipeline,
    Heaps,
    /// Render targets and depth.
    Targets,
    /// Viewports, scissors, blend factor, stencil reference, depth bounds,
    /// topology.
    Fixed,
    /// Vertex and index buffers.
    Buffers,
    /// Barriers and pipeline syncs.
    Barriers,
    Copies,
    Clears,
    Resolves,
    Queries,
    /// Writes of and waits for memory values.
    Values,
    /// Reset (the recording begins), close, memory handed out.
    Begin,
    Close,
    Upload,
}

const KINDS: usize = 21;

impl Kind {
    pub(crate) const ALL: [Kind; KINDS] = [
        Kind::Draw,
        Kind::Indexed,
        Kind::Mesh,
        Kind::Dispatch,
        Kind::Indirect,
        Kind::Tables,
        Kind::Roots,
        Kind::Pipeline,
        Kind::Heaps,
        Kind::Targets,
        Kind::Fixed,
        Kind::Buffers,
        Kind::Barriers,
        Kind::Copies,
        Kind::Clears,
        Kind::Resolves,
        Kind::Queries,
        Kind::Values,
        Kind::Begin,
        Kind::Close,
        Kind::Upload,
    ];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Kind::Draw => "draw",
            Kind::Indexed => "indexed",
            Kind::Mesh => "mesh",
            Kind::Dispatch => "dispatch",
            Kind::Indirect => "indirect",
            Kind::Tables => "tables",
            Kind::Roots => "roots",
            Kind::Pipeline => "pipeline",
            Kind::Heaps => "heaps",
            Kind::Targets => "targets",
            Kind::Fixed => "fixed",
            Kind::Buffers => "buffers",
            Kind::Barriers => "barriers",
            Kind::Copies => "copies",
            Kind::Clears => "clears",
            Kind::Resolves => "resolves",
            Kind::Queries => "queries",
            Kind::Values => "values",
            Kind::Begin => "begin",
            Kind::Close => "close",
            Kind::Upload => "upload",
        }
    }

    /// A draw or dispatch of any kind: its steps may be timed, and the
    /// programs it ran are named.
    pub(crate) fn drawn(self) -> bool {
        matches!(self, Kind::Draw | Kind::Indexed | Kind::Mesh | Kind::Dispatch | Kind::Indirect)
    }
}

/// What a draw or dispatch is doing, as `crate::draw` and `crate::list`
/// say ([`step`]); a step's time is its own, less the steps inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// None of the others: the call's own code and the host list's methods.
    Own,
    /// The host pipeline of the title's (`crate::pipeline::host_pipeline`).
    Lookup,
    /// Heaps, root signature and pipeline state set on the host list.
    Set,
    /// The pass over the textures picked by index ahead of a draw
    /// (`State::early_textures`).
    TexturePass,
    /// The descriptor tables of a stage (`State::tables`): planning,
    /// hashing, finding tables made before.
    Tables,
    /// Host descriptors of table slots looked up: the records, the title's
    /// views, the views a list made before, slots made and unchanged; less
    /// the steps below.
    Views,
    /// Of those: views made by the driver (`Create*View`, with what our
    /// making of one asks before), less the host copies found and the
    /// buffers made for them ([`Step::Create`]).
    Made,
    /// Of those: made views copied into a table's slots
    /// (`CopyDescriptorsSimple`), the resource the slot shows held.
    Copied,
    /// Of those: the host copies of textures (and the resources of placed
    /// texture views) a view is made of, found and made on first use.
    Hosted,
    /// Inside any step: resources made and let go by the driver (host
    /// buffers, textures, heaps), with the waits until new memory is
    /// resident and mapped (`crate::host::resident`, `crate::host::mapped`).
    /// The copies of single views' bytes (`crate::shadow::exact`) were most
    /// of `Made`: 1.38 ms each in the RTX 5060 Ti run of 2026-11-28, some
    /// 450 a frame in the streets.
    Create,
    /// Dynamic slots taken for tables and root views.
    Slots,
    /// Constant buffers copied into upload memory for a table.
    Constants,
    /// What a table's view reads made ready (`readable`), less the steps
    /// below.
    Checks,
    /// Of those: the resource made for a placed texture view.
    Placed,
    /// Of those: the texture the host writes in the same memory.
    Alias,
    /// Of those: a texture's upload asked for.
    Upload,
    /// Host copies of title buffers found (and made).
    Find,
    /// Ranges of host copies noted to be brought up to date, and declared
    /// written.
    Refresh,
    /// Texture states and depth twins.
    States,
    /// Title memory by address (`State::memory_ready`).
    Memory,
    /// The user data of the root signature.
    UserData,
    /// Root views and the one-view tables of root views.
    RootViews,
    /// The pass over the heap's buffer views (`State::heap_buffers`).
    HeapPass,
    /// Vertex and index buffers.
    Vertex,
    /// The textures insight's look at a draw.
    Insight,
}

const STEPS: usize = 25;

impl Step {
    pub(crate) const ALL: [Step; STEPS] = [
        Step::Own,
        Step::Lookup,
        Step::Set,
        Step::TexturePass,
        Step::Tables,
        Step::Views,
        Step::Made,
        Step::Copied,
        Step::Hosted,
        Step::Create,
        Step::Slots,
        Step::Constants,
        Step::Checks,
        Step::Placed,
        Step::Alias,
        Step::Upload,
        Step::Find,
        Step::Refresh,
        Step::States,
        Step::Memory,
        Step::UserData,
        Step::RootViews,
        Step::HeapPass,
        Step::Vertex,
        Step::Insight,
    ];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Step::Own => "own",
            Step::Lookup => "lookup",
            Step::Set => "set",
            Step::TexturePass => "texture_pass",
            Step::Tables => "tables",
            Step::Views => "views",
            Step::Made => "made",
            Step::Copied => "copied",
            Step::Hosted => "hosted",
            Step::Create => "create",
            Step::Slots => "slots",
            Step::Constants => "constants",
            Step::Checks => "checks",
            Step::Placed => "placed",
            Step::Alias => "alias",
            Step::Upload => "upload",
            Step::Find => "find",
            Step::Refresh => "refresh",
            Step::States => "states",
            Step::Memory => "memory",
            Step::UserData => "user_data",
            Step::RootViews => "root_views",
            Step::HeapPass => "heap_pass",
            Step::Vertex => "vertex",
            Step::Insight => "insight",
        }
    }
}

/// The locks whose waits are counted: the ones every draw's tables take,
/// on all list threads at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lock {
    /// The title's views (`crate::descriptor` `VIEWS`).
    Views,
    /// The resources made for placed texture views
    /// (`crate::resource::texture_at`).
    Placed,
    /// Textures viewed from a smaller level (`crate::texlate`).
    Partly,
    /// The textures the host writes, by address (`crate::resource`
    /// `alias_of`).
    Targets,
    /// Textures the host copied into (`crate::texture::upload_from`).
    HostWritten,
    /// Title buffers and their copies (`crate::shadow` `BUFFERS`).
    Buffers,
    /// A texture's host copy (`crate::resource` `hosted`).
    Texture,
    /// The copies of single views' bytes and their spare buffers
    /// (`crate::shadow` `EXACT`).
    Exact,
    /// The queue new memory is waited for with (`crate::host::mapped`).
    Aside,
    /// The copies the card may own (`crate::shadow::owned` `TRACKED`).
    Tracked,
    /// The copy buffers of views placed in a texture the host writes
    /// (`crate::texture` `THROUGH`).
    Through,
    /// The blocks textures are cut from (`crate::pool` `TEXTURES`).
    PoolTextures,
    /// Windows of title memory outside buffers (`crate::shadow` `LOOSE`).
    Loose,
    /// The textures' staging buffers (`crate::texture` `STAGING`).
    Staging,
}

const LOCKS: usize = 14;

impl Lock {
    pub(crate) const ALL: [Lock; LOCKS] = [
        Lock::Views,
        Lock::Placed,
        Lock::Partly,
        Lock::Targets,
        Lock::HostWritten,
        Lock::Buffers,
        Lock::Texture,
        Lock::Exact,
        Lock::Aside,
        Lock::Tracked,
        Lock::Through,
        Lock::PoolTextures,
        Lock::Loose,
        Lock::Staging,
    ];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Lock::Views => "views",
            Lock::Placed => "placed",
            Lock::Partly => "partly",
            Lock::Targets => "targets",
            Lock::HostWritten => "host_written",
            Lock::Buffers => "buffers",
            Lock::Texture => "texture",
            Lock::Exact => "exact",
            Lock::Aside => "aside",
            Lock::Tracked => "tracked",
            Lock::Through => "through",
            Lock::PoolTextures => "pool_textures",
            Lock::Loose => "loose",
            Lock::Staging => "staging",
        }
    }
}

/// What happens to the tables of draws and dispatches and to their slots,
/// counted on every call (not only the sampled ones): how a table is bound,
/// and where the host descriptor of each slot made afresh comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Count {
    /// Tables bound where they lie in the host heap.
    InPlace,
    /// Tables made afresh in dynamic slots: for a constant buffer in them
    /// (the host wants 256 bytes, the console 16), for want of one run of
    /// host slots, for a view read as another kind; the same table again in
    /// the list, nothing made.
    AfreshConstant,
    AfreshRun,
    AfreshOther,
    /// (And: for a texture it reads that is not to be shown where it lies
    /// before the draw's list has run: new, or nothing uploaded into it yet.)
    AfreshLater,
    Again,
    /// Slots of tables made afresh: a view made by the driver, one the list
    /// made before copied, a null view, a constant buffer's.
    Made,
    Copied,
    Null,
    Constant,
    /// Slots of tables in place the draw reads: found made and unchanged,
    /// made now.
    Unchanged,
    Mirrored,
    /// The views a thread made for a list let go because it went on with
    /// another list (`VICTORY_LIST_VIEWS_HELD=0`).
    Switched,
}

const COUNTED: usize = 13;

impl Count {
    pub(crate) const ALL: [Count; COUNTED] = [
        Count::InPlace,
        Count::AfreshConstant,
        Count::AfreshRun,
        Count::AfreshOther,
        Count::AfreshLater,
        Count::Again,
        Count::Made,
        Count::Copied,
        Count::Null,
        Count::Constant,
        Count::Unchanged,
        Count::Mirrored,
        Count::Switched,
    ];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Count::InPlace => "tables_in_place",
            Count::AfreshConstant => "afresh_constant",
            Count::AfreshRun => "afresh_run",
            Count::AfreshOther => "afresh_other",
            Count::AfreshLater => "afresh_later",
            Count::Again => "afresh_again",
            Count::Made => "made",
            Count::Copied => "copied",
            Count::Null => "null",
            Count::Constant => "constant",
            Count::Unchanged => "unchanged",
            Count::Mirrored => "mirrored",
            Count::Switched => "switched",
        }
    }
}

/// Where in a lane's counts each thing is: calls and ticks by kind, the
/// sampled ones of them and their ticks, steps' ticks and entries, locks'
/// waits and ticks, and pieces, their ticks and the thread's cycles in
/// them.
const CALLS: usize = 0;
const TICKS: usize = CALLS + KINDS;
const SAMPLED: usize = TICKS + KINDS;
const SAMPLED_TICKS: usize = SAMPLED + KINDS;
const STEP_TICKS: usize = SAMPLED_TICKS + KINDS;
const STEP_ENTRIES: usize = STEP_TICKS + STEPS;
const WAITS: usize = STEP_ENTRIES + STEPS;
const WAITED: usize = WAITS + LOCKS;
const PIECES: usize = WAITED + LOCKS;
const PIECE_TICKS: usize = PIECES + 1;
const PIECE_CYCLES: usize = PIECE_TICKS + 1;
const VIEWS: usize = PIECE_CYCLES + 1;
const COUNTS: usize = VIEWS + COUNTED;

/// The counts of a window, of one thread or added up.
type Counts = [u64; COUNTS];

/// One of the slowest calls.
#[derive(Clone, Debug)]
struct Worst {
    ticks: u64,
    kind: Kind,
    frame: u64,
    /// The programs of the pipeline the list had set (draws and
    /// dispatches).
    shaders: Vec<Arc<Shader>>,
    /// Of a sampled call, the step that took most, and its ticks.
    step: Option<(Step, u64)>,
}

/// One thread's counts: written by that thread alone, read at the flush.
struct Lane {
    /// A list thread (`victory-list-*`).
    list: bool,
    n: [AtomicU64; COUNTS],
    /// The window's slowest calls of this thread, and the time a call must
    /// take to be one of them (0 until there are [`WORST`]).
    worst: Mutex<Vec<Worst>>,
    floor: AtomicU64,
}

impl Lane {
    /// Adds `n` to count `at` (this lane's thread alone writes it).
    #[inline]
    fn add(&self, at: usize, n: u64) {
        let c = &self.n[at];
        c.store(c.load(Relaxed).wrapping_add(n), Relaxed);
    }

    fn counts(&self) -> Counts {
        std::array::from_fn(|i| self.n[i].load(Relaxed))
    }
}

/// Every thread's lane, and its counts as the last flush read them.
static LANES: Mutex<Vec<(Arc<Lane>, Counts)>> = Mutex::new(Vec::new());

fn register() -> Arc<Lane> {
    let list = std::thread::current().name().is_some_and(|n| n.starts_with("victory-list"));
    let lane = Arc::new(Lane {
        list,
        n: [const { AtomicU64::new(0) }; COUNTS],
        worst: Mutex::new(Vec::new()),
        floor: AtomicU64::new(0),
    });
    clock_start();
    LANES.lock().unwrap_or_else(|e| e.into_inner()).push((lane.clone(), [0; COUNTS]));
    lane
}

/// The call a thread is translating: whether its steps are timed, the step
/// it is in and since when, and the draws until the next timed one.
#[derive(Clone, Copy)]
struct Now {
    sampling: bool,
    top: u8,
    mark: u64,
    count: u32,
}

thread_local! {
    static LANE: Arc<Lane> = register();
    static NOW: Cell<Now> = const { Cell::new(Now { sampling: false, top: 0, mark: 0, count: 0 }) };
    /// The steps' ticks and entries of the sampled call.
    static STEP_NOW: [Cell<u64>; STEPS] = const { [const { Cell::new(0) }; STEPS] };
    static ENTERED_NOW: [Cell<u64>; STEPS] = const { [const { Cell::new(0) }; STEPS] };
}

/// The processor's time-stamp counter (constant-rate on the processors the
/// title needs, and what the threads' cycle counts are counted in); on
/// others the nanoseconds since [`clock_start`].
#[inline]
#[allow(unused_unsafe)]
pub(crate) fn ticks() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: reads the time-stamp counter; nothing else.
        unsafe { std::arch::x86_64::_rdtsc() }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        clock_start().0.elapsed().as_nanos() as u64
    }
}

/// When the counter was first read, and what it said then: the
/// nanoseconds a tick are measured from there ([`ns_per_tick`]).
fn clock_start() -> &'static (Instant, u64) {
    static START: OnceLock<(Instant, u64)> = OnceLock::new();
    START.get_or_init(|| (Instant::now(), if cfg!(target_arch = "x86_64") { ticks() } else { 0 }))
}

/// Nanoseconds a tick, from the time since [`clock_start`].
fn ns_per_tick() -> f64 {
    if !cfg!(target_arch = "x86_64") {
        return 1.0;
    }
    let (at, then) = *clock_start();
    let ns = at.elapsed().as_nanos() as f64;
    let ticks = ticks().wrapping_sub(then) as f64;
    if ticks > 0.0 && ns > 0.0 { ns / ticks } else { 0.25 }
}

/// The time this thread was on the processor since it began, in the
/// counter's ticks (Windows counts a thread's cycles in them).
pub(crate) fn thread_cycles() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
    }
    let mut cycles = 0u64;
    // SAFETY: the pseudo handle of this thread, and a valid out pointer.
    unsafe { QueryThreadCycleTime(windows_sys::Win32::System::Threading::GetCurrentThread(), &mut cycles) };
    cycles
}

/// A piece of stream a list thread translates: its time, and the thread's
/// on the processor in it.
pub(crate) struct Piece {
    ticks: u64,
    cycles: u64,
}

impl Piece {
    pub(crate) fn begin() -> Option<Piece> {
        super::on().then(|| Piece { ticks: ticks(), cycles: thread_cycles() })
    }

    pub(crate) fn end(self) {
        let (ticks, cycles) = (ticks().wrapping_sub(self.ticks), thread_cycles().wrapping_sub(self.cycles));
        let _ = LANE.try_with(|lane| {
            lane.add(PIECES, 1);
            lane.add(PIECE_TICKS, ticks);
            lane.add(PIECE_CYCLES, cycles.min(ticks));
        });
    }
}

/// The clock of the calls of a piece of stream (`crate::list::thin`).
pub(crate) struct Calls {
    at: u64,
    on: bool,
}

impl Calls {
    pub(crate) fn begin() -> Calls {
        let on = super::on();
        Calls { at: if on { ticks() } else { 0 }, on }
    }

    /// Before a call of `kind`: one draw in [`SAMPLE_EVERY`] has its steps
    /// timed.
    #[inline]
    pub(crate) fn before(&mut self, kind: Kind) {
        if !self.on || !kind.drawn() {
            return;
        }
        let mut now = NOW.get();
        now.count += 1;
        if now.count >= SAMPLE_EVERY {
            now = Now { sampling: true, top: Step::Own as u8, mark: self.at, count: 0 };
        }
        NOW.set(now);
    }

    /// After the call: its time. `pipeline` names the title pipeline the
    /// list has set (asked of a call slow enough to be among the slowest).
    #[inline]
    pub(crate) fn after(&mut self, kind: Kind, pipeline: impl FnOnce() -> usize) {
        if !self.on {
            return;
        }
        let at = ticks();
        let took = at.wrapping_sub(self.at);
        self.at = at;
        let now = NOW.get();
        let sampled = now.sampling;
        let mut most: Option<(Step, u64)> = None;
        if sampled {
            STEP_NOW.with(|s| s[usize::from(now.top)].set(s[usize::from(now.top)].get() + at.wrapping_sub(now.mark)));
            NOW.set(Now { sampling: false, ..now });
        }
        let _ = LANE.try_with(|lane| {
            lane.add(CALLS + kind as usize, 1);
            lane.add(TICKS + kind as usize, took);
            if sampled {
                lane.add(SAMPLED + kind as usize, 1);
                lane.add(SAMPLED_TICKS + kind as usize, took);
                STEP_NOW.with(|s| {
                    ENTERED_NOW.with(|e| {
                        for i in 0..STEPS {
                            let (t, n) = (s[i].take(), e[i].take());
                            if t != 0 {
                                lane.add(STEP_TICKS + i, t);
                                if most.is_none_or(|m| t > m.1) {
                                    most = Some((Step::ALL[i], t));
                                }
                            }
                            if n != 0 {
                                lane.add(STEP_ENTRIES + i, n);
                            }
                        }
                    })
                });
            }
            if took > lane.floor.load(Relaxed) {
                worst(lane, took, kind, most, pipeline);
            }
        });
    }
}

/// A call that took `took` ticks may be among the slowest of its thread's
/// window (a busy list of them is left alone).
#[cold]
fn worst(lane: &Lane, took: u64, kind: Kind, step: Option<(Step, u64)>, pipeline: impl FnOnce() -> usize) {
    let Ok(mut worst) = lane.worst.try_lock() else {
        return;
    };
    let shaders = if kind.drawn() {
        let p = pipeline();
        crate::pipeline::standing(p as crate::object::This).map(|(s, _)| s.to_vec()).unwrap_or_default()
    } else {
        Vec::new()
    };
    let one = Worst { ticks: took, kind, frame: crate::frame::current(), shaders, step };
    keep_worst(&mut worst, one);
    lane.floor.store(if worst.len() >= WORST { worst[WORST - 1].ticks } else { 0 }, Relaxed);
}

/// `one` among the slowest of `worst` (slowest first, at most [`WORST`]).
fn keep_worst(worst: &mut Vec<Worst>, one: Worst) {
    let at = worst.partition_point(|w| w.ticks >= one.ticks);
    if at < WORST {
        worst.insert(at, one);
        worst.truncate(WORST);
    }
}

/// While it lives, the sampled call this thread translates is in `step`
/// (nothing is timed in calls that are not sampled, nor on other threads).
pub(crate) struct In(u8);

const OUT: u8 = u8::MAX;

/// The call this thread translates enters `step` until the guard is
/// dropped.
#[inline]
pub(crate) fn step(step: Step) -> In {
    let now = NOW.get();
    if !now.sampling {
        return In(OUT);
    }
    let at = ticks();
    STEP_NOW.with(|s| s[usize::from(now.top)].set(s[usize::from(now.top)].get() + at.wrapping_sub(now.mark)));
    ENTERED_NOW.with(|e| e[step as usize].set(e[step as usize].get() + 1));
    NOW.set(Now { top: step as u8, mark: at, ..now });
    In(now.top)
}

impl Drop for In {
    #[inline]
    fn drop(&mut self) {
        if self.0 == OUT {
            return;
        }
        let now = NOW.get();
        if !now.sampling {
            return;
        }
        let at = ticks();
        STEP_NOW.with(|s| s[usize::from(now.top)].set(s[usize::from(now.top)].get() + at.wrapping_sub(now.mark)));
        NOW.set(Now { top: self.0, mark: at, ..now });
    }
}

/// `what` happened `n` times on this thread ([`Count`]): a plain add to its
/// own lane, some 2 ns.
#[inline]
pub(crate) fn count(what: Count, n: u64) {
    if n == 0 || !super::on() {
        return;
    }
    let _ = LANE.try_with(|lane| lane.add(VIEWS + what as usize, n));
}

/// A wait of this thread at `lock` that began at `began`.
#[cold]
fn waited(lock: Lock, began: u64) {
    let took = ticks().wrapping_sub(began);
    let _ = LANE.try_with(|lane| {
        lane.add(WAITS + lock as usize, 1);
        lane.add(WAITED + lock as usize, took);
    });
}

/// `m` locked, its wait counted as one at `lock` if another thread held it.
#[inline]
pub(crate) fn held<T>(m: &Mutex<T>, lock: Lock) -> MutexGuard<'_, T> {
    match m.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let began = ticks();
            let guard = m.lock().unwrap_or_else(|e| e.into_inner());
            if super::on() {
                waited(lock, began);
            }
            guard
        }
    }
}

/// [`held`] for reading `m`.
#[inline]
pub(crate) fn read<T>(m: &RwLock<T>, lock: Lock) -> RwLockReadGuard<'_, T> {
    match m.try_read() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let began = ticks();
            let guard = m.read().unwrap_or_else(|e| e.into_inner());
            if super::on() {
                waited(lock, began);
            }
            guard
        }
    }
}

/// [`held`] for writing `m`.
#[inline]
pub(crate) fn write<T>(m: &RwLock<T>, lock: Lock) -> RwLockWriteGuard<'_, T> {
    match m.try_write() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let began = ticks();
            let guard = m.write().unwrap_or_else(|e| e.into_inner());
            if super::on() {
                waited(lock, began);
            }
            guard
        }
    }
}

/// A window's counts and slowest calls, of the list threads and of the
/// others; lanes of threads that ended are let go once read.
fn take() -> (Counts, Counts, usize, Vec<Worst>) {
    let mut lanes = LANES.lock().unwrap_or_else(|e| e.into_inner());
    let (mut list, mut other, mut threads) = ([0u64; COUNTS], [0u64; COUNTS], 0);
    let mut worst = Vec::new();
    lanes.retain_mut(|(lane, last)| {
        let now = lane.counts();
        let sum = if lane.list { &mut list } else { &mut other };
        let mut moved = false;
        for i in 0..COUNTS {
            let d = now[i].wrapping_sub(last[i]);
            sum[i] += d;
            moved |= d != 0;
        }
        *last = now;
        if lane.list && moved {
            threads += 1;
        }
        worst.extend(std::mem::take(&mut *lane.worst.lock().unwrap_or_else(|e| e.into_inner())));
        lane.floor.store(0, Relaxed);
        moved || Arc::strong_count(lane) > 1
    });
    drop(lanes);
    worst.sort_by_key(|w| std::cmp::Reverse(w.ticks));
    worst.truncate(WORST);
    (list, other, threads, worst)
}

/// The window's lines (`super::flush`), `frames` frames since the last.
pub(crate) fn flush(frames: f64) {
    let (list, other, threads, worst) = take();
    let apart = crate::shadow::COPIES_APART.each_ref().map(|c| c.load(Relaxed));
    let ns = ns_per_tick();
    let lines = lines(frames, &list, &other, threads, &worst, apart, ns);
    for line in &lines {
        tracing::info!("{line}");
    }
    // The copies of single views' bytes since the last flush (a line with
    // the window's, whose frames the report counts them by).
    static LAST: Mutex<[u64; crate::shadow::EXACT_COUNTS]> = Mutex::new([0; crate::shadow::EXACT_COUNTS]);
    let now = crate::shadow::EXACT_TOTALS.each_ref().map(|c| c.load(Relaxed));
    let since = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let since: [u64; crate::shadow::EXACT_COUNTS] = std::array::from_fn(|i| now[i].wrapping_sub(last[i]));
        *last = now;
        since
    };
    if !lines.is_empty()
        && let Some(line) = exact_line(frames, &since, crate::shadow::exact_spares(), ns)
    {
        tracing::info!("{line}");
    }
}

/// The window's line of the copies of single buffer views' bytes
/// (`crate::shadow::exact`), a frame over `frames`: asked for, made with a
/// buffer of their own, made in a spare buffer (`VICTORY_EXACT_RECYCLE`),
/// buffers let go; the MB of those made and of those reused, the ms the
/// making of buffers took (all threads), and the spares kept now (count,
/// MB), and of those asked for the ones asked only by the rule for
/// structured views without raw twins with the copies new for them
/// (`asked_raw`, `new_raw`). `since` are [`crate::shadow::EXACT_TOTALS`]'
/// growth since the last line, `spares` [`crate::shadow::exact_spares`],
/// `ns` nanoseconds a tick. Nothing while none was asked for.
fn exact_line(frames: f64, since: &[u64; crate::shadow::EXACT_COUNTS], spares: (u64, u64), ns: f64) -> Option<String> {
    use crate::shadow::exact_count as at;
    if since[at::ASKED] == 0 {
        return None;
    }
    let frames = frames.max(1.0);
    let per = |i: usize| since[i] as f64 / frames;
    let mb = |i: usize| since[i] as f64 / frames / (1 << 20) as f64;
    Some(format!(
        "insight lists: line=exact asked={:.1} made={:.1} reused={:.1} let_go={:.1} made_mb={:.2} reused_mb={:.2} made_ms={:.2} spares={} spare_mb={:.1} asked_raw={:.1} new_raw={:.1}",
        per(at::ASKED),
        per(at::MADE),
        per(at::REUSED),
        per(at::LET_GO),
        mb(at::MADE_BYTES),
        mb(at::REUSED_BYTES),
        since[at::MADE_TICKS] as f64 * ns / 1e6 / frames,
        spares.0,
        spares.1 as f64 / (1 << 20) as f64,
        per(at::ASKED_RAW),
        per(at::NEW_RAW),
    ))
}

/// `text` as a quoted field value (the report reads up to the next `"`).
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "'"))
}

/// The lines of a window of `frames` frames: the list threads' counts
/// `list`, the other threads' `other` (their waits at the locks), the list
/// threads that translated, the slowest calls, the copies of title buffers
/// made apart since the start and of them the ones made twice
/// (`crate::shadow` `copy_apart`); `ns` nanoseconds a tick.
fn lines(frames: f64, list: &Counts, other: &Counts, threads: usize, worst: &[Worst], apart: [u64; 2], ns: f64) -> Vec<String> {
    let all_calls: u64 = list[CALLS..CALLS + KINDS].iter().sum();
    let other_waits: u64 = other[WAITS..WAITS + LOCKS].iter().sum();
    if all_calls == 0 && other_waits == 0 {
        return Vec::new();
    }
    let frames = frames.max(1.0);
    let ms = |ticks: u64| ticks as f64 * ns / 1e6 / frames;
    let per = |n: u64| n as f64 / frames;
    let all_ticks: u64 = list[TICKS..TICKS + KINDS].iter().sum();
    let on_cpu = if list[PIECE_TICKS] > 0 { list[PIECE_CYCLES] as f64 / list[PIECE_TICKS] as f64 } else { 0.0 };
    let drawn = |at: usize| -> u64 { Kind::ALL.iter().filter(|k| k.drawn()).map(|&k| list[at + k as usize]).sum() };
    let (drawn_calls, drawn_ticks, sampled, sampled_ticks) = (drawn(CALLS), drawn(TICKS), drawn(SAMPLED), drawn(SAMPLED_TICKS));
    let mut out = vec![format!(
        "insight lists: line=window frames={frames:.0} threads={threads} calls={:.0} ms={:.1} us_call={:.2} on_cpu={on_cpu:.3} pieces={:.1} drawn={:.0} drawn_ms={:.1} sampled={sampled} copies_apart={}/{}",
        per(all_calls),
        ms(all_ticks),
        if all_calls > 0 { all_ticks as f64 * ns / 1e3 / all_calls as f64 } else { 0.0 },
        per(list[PIECES]),
        per(drawn_calls),
        ms(drawn_ticks),
        apart[0],
        apart[1],
    )];
    let kinds: Vec<String> = Kind::ALL
        .iter()
        .filter(|&&k| list[CALLS + k as usize] > 0)
        .map(|&k| format!("{}={:.1}/{:.2}", k.key(), per(list[CALLS + k as usize]), ms(list[TICKS + k as usize])))
        .collect();
    if !kinds.is_empty() {
        out.push(format!("insight lists: line=kinds {}", kinds.join(" ")));
    }
    if sampled > 0 && sampled_ticks > 0 {
        // The sampled calls stand for all draws and dispatches by time.
        let scale = drawn_ticks as f64 / sampled_ticks as f64;
        let steps: Vec<String> = Step::ALL
            .iter()
            .filter(|&&s| list[STEP_TICKS + s as usize] > 0)
            .map(|&s| {
                format!(
                    "{}={:.2}/{:.2}",
                    s.key(),
                    ms(list[STEP_TICKS + s as usize]) * scale,
                    list[STEP_ENTRIES + s as usize] as f64 / sampled as f64
                )
            })
            .collect();
        out.push(format!(
            "insight lists: line=steps sampled={sampled} sampled_us={:.2} {}",
            sampled_ticks as f64 * ns / 1e3 / sampled as f64,
            steps.join(" ")
        ));
    }
    if list[VIEWS..VIEWS + COUNTED].iter().any(|&n| n > 0) {
        let views: Vec<String> = Count::ALL.iter().map(|&c| format!("{}={:.1}", c.key(), per(list[VIEWS + c as usize]))).collect();
        out.push(format!("insight lists: line=views {}", views.join(" ")));
    }
    let locks: Vec<String> = Lock::ALL
        .iter()
        .filter(|&&l| list[WAITS + l as usize] + other[WAITS + l as usize] > 0)
        .map(|&l| {
            let i = l as usize;
            format!("{}={:.2}/{:.1}/{:.2}/{:.1}", l.key(), ms(list[WAITED + i]), per(list[WAITS + i]), ms(other[WAITED + i]), per(other[WAITS + i]))
        })
        .collect();
    if !locks.is_empty() {
        out.push(format!("insight lists: line=locks {}", locks.join(" ")));
    }
    for (rank, w) in worst.iter().enumerate() {
        let stages: Vec<String> = w.shaders.iter().map(|s| s.label()).collect();
        let stages = if stages.is_empty() { "-".to_owned() } else { stages.join(" | ") };
        let step = match w.step {
            Some((s, t)) => format!(" step={} step_us={:.1}", s.key(), t as f64 * ns / 1e3),
            None => String::new(),
        };
        out.push(format!(
            "insight lists: line=worst rank={} kind={} us={:.1} frame={}{step} stages={}",
            rank + 1,
            w.kind.key(),
            w.ticks as f64 * ns / 1e3,
            w.frame,
            quoted(&stages)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worst(ticks: u64, kind: Kind) -> Worst {
        Worst { ticks, kind, frame: 7, shaders: Vec::new(), step: Some((Step::Tables, ticks / 2)) }
    }

    /// The slowest calls are kept slowest first, ten at most.
    #[test]
    fn the_slowest_calls_are_kept_in_order() {
        let mut kept = Vec::new();
        for t in [5u64, 50, 1, 30, 70, 2, 9, 11, 13, 17, 19, 23, 3] {
            keep_worst(&mut kept, worst(t, Kind::Draw));
        }
        let ticks: Vec<u64> = kept.iter().map(|w| w.ticks).collect();
        assert_eq!(ticks, [70, 50, 30, 23, 19, 17, 13, 11, 9, 5]);
    }

    /// A thread's calls are counted by kind, a sampled draw's steps by their
    /// own time, and the flush reads what was added since the last.
    #[test]
    fn calls_and_steps_are_counted_and_read_once() {
        // On a thread of its own: its lane is its alone.
        let lane = std::thread::Builder::new()
            .name("victory-list-insight-test".into())
            .spawn(|| {
                let mut calls = Calls { at: ticks(), on: true };
                for _ in 0..SAMPLE_EVERY * 2 {
                    calls.before(Kind::Draw);
                    {
                        let _tables = step(Step::Tables);
                        let _views = step(Step::Views);
                        std::hint::black_box(ticks());
                    }
                    calls.after(Kind::Draw, || 0);
                }
                calls.before(Kind::Barriers);
                calls.after(Kind::Barriers, || 0);
                // A step outside a sampled call is not timed.
                drop(step(Step::Find));
                LANE.with(Arc::clone)
            })
            .unwrap()
            .join()
            .unwrap();
        let n = lane.counts();
        assert!(lane.list);
        assert_eq!(n[CALLS + Kind::Draw as usize], u64::from(SAMPLE_EVERY) * 2);
        assert_eq!(n[CALLS + Kind::Barriers as usize], 1);
        assert_eq!(n[SAMPLED + Kind::Draw as usize], 2);
        assert_eq!(n[STEP_ENTRIES + Step::Tables as usize], 2);
        assert_eq!(n[STEP_ENTRIES + Step::Views as usize], 2);
        assert_eq!(n[STEP_ENTRIES + Step::Find as usize], 0);
        // The steps' own times add up to the sampled calls' time.
        let steps: u64 = (0..STEPS).map(|i| n[STEP_TICKS + i]).sum();
        assert_eq!(steps, n[SAMPLED_TICKS + Kind::Draw as usize]);
        let (list, _, _, _) = take();
        assert!(list[CALLS + Kind::Draw as usize] >= u64::from(SAMPLE_EVERY) * 2);
        // Read once; and once nothing holds the lane of a thread that ended
        // but the list of lanes, it is let go.
        let (again, ..) = take();
        assert_eq!(again[CALLS + Kind::Barriers as usize], 0);
        drop(lane);
        let _ = take();
        assert!(LANES.lock().unwrap().iter().all(|(l, _)| l.n[CALLS + Kind::Barriers as usize].load(Relaxed) == 0 || Arc::strong_count(l) > 1));
    }

    /// A wait at a lock another thread holds is counted; one at a free lock
    /// is not.
    #[test]
    fn waits_are_counted_where_the_lock_was_taken() {
        let m = Arc::new(Mutex::new(0u32));
        let (lane, n) = std::thread::scope(|s| {
            let free = held(&m, Lock::Partly);
            drop(free);
            let guard = m.lock().unwrap();
            let waiter = s.spawn(|| {
                *held(&m, Lock::Partly) += 1;
                let lane = LANE.with(Arc::clone);
                let n = lane.counts();
                (lane, n)
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(guard);
            waiter.join().unwrap()
        });
        assert!(!lane.list);
        assert_eq!(n[WAITS + Lock::Partly as usize], 1);
        assert!(n[WAITED + Lock::Partly as usize] > 0);
        assert_eq!(*m.lock().unwrap(), 1);
    }

    /// The lines carry what the report reads.
    #[test]
    fn the_lines_say_calls_steps_locks_and_the_slowest() {
        let mut list = [0u64; COUNTS];
        list[CALLS + Kind::Draw as usize] = 1000;
        list[TICKS + Kind::Draw as usize] = 100_000_000;
        list[CALLS + Kind::Tables as usize] = 4000;
        list[TICKS + Kind::Tables as usize] = 4_000_000;
        list[SAMPLED + Kind::Draw as usize] = 125;
        list[SAMPLED_TICKS + Kind::Draw as usize] = 12_500_000;
        list[STEP_TICKS + Step::Placed as usize] = 5_000_000;
        list[STEP_ENTRIES + Step::Placed as usize] = 1250;
        list[STEP_TICKS + Step::Own as usize] = 7_500_000;
        list[WAITS + Lock::Placed as usize] = 300;
        list[WAITED + Lock::Placed as usize] = 30_000_000;
        list[PIECES] = 40;
        list[PIECE_TICKS] = 104_000_000;
        list[PIECE_CYCLES] = 31_200_000;
        let other = [0u64; COUNTS];
        let lines = lines(10.0, &list, &other, 12, &[worst(4_000_000, Kind::Dispatch)], [4281, 3], 0.25);
        assert_eq!(lines.len(), 5, "{lines:#?}");
        assert!(lines[0].starts_with("insight lists: line=window frames=10 threads=12 calls=500 ms=2.6 us_call=5.20 on_cpu=0.300"), "{}", lines[0]);
        assert!(lines[1].contains("draw=100.0/2.50") && lines[1].contains("tables=400.0/0.10"), "{}", lines[1]);
        // 1.25 ms of the sampled eighth stands for 10 ms: a frame's 1.00.
        assert!(lines[2].contains("placed=1.00/10.00") && lines[2].contains("sampled=125"), "{}", lines[2]);
        assert!(lines[3].contains("placed=0.75/30.0/0.00/0.0"), "{}", lines[3]);
        assert!(lines[4].contains("rank=1 kind=dispatch us=1000.0 frame=7 step=tables step_us=500.0 stages=\"-\""), "{}", lines[4]);
        assert!(lines[0].ends_with("copies_apart=4281/3"), "{}", lines[0]);
        assert!(super::lines(10.0, &[0; COUNTS], &other, 0, &[], [0; 2], 0.25).is_empty());
    }

    /// The views line: how the tables were bound and where their slots'
    /// descriptors came from, a frame, every count named; none without
    /// counts.
    #[test]
    fn the_views_line_says_how_tables_were_bound_a_frame() {
        let mut list = [0u64; COUNTS];
        list[CALLS + Kind::Draw as usize] = 10;
        list[VIEWS + Count::InPlace as usize] = 40;
        list[VIEWS + Count::Made as usize] = 25;
        let other = [0u64; COUNTS];
        let all = lines(10.0, &list, &other, 1, &[], [0; 2], 0.25);
        let views = all.iter().find(|l| l.contains("line=views")).expect("a views line");
        assert!(views.contains("tables_in_place=4.0 ") && views.contains(" made=2.5 ") && views.ends_with("switched=0.0"), "{views}");
        assert_eq!(views.matches('=').count(), 1 + COUNTED);
        list[VIEWS..VIEWS + COUNTED].fill(0);
        assert!(!lines(10.0, &list, &other, 1, &[], [0; 2], 0.25).iter().any(|l| l.contains("line=views")));
    }

    /// The copies of single views' bytes: a frame's, named as the report
    /// reads them; nothing in a window without any asked for.
    #[test]
    fn the_exact_line_says_made_and_reused_a_frame() {
        use crate::shadow::exact_count as at;
        let mut since = [0u64; crate::shadow::EXACT_COUNTS];
        since[at::ASKED] = 20_000;
        since[at::MADE] = 400;
        since[at::REUSED] = 3_600;
        since[at::LET_GO] = 10;
        since[at::MADE_BYTES] = 400 << 16;
        since[at::REUSED_BYTES] = 3_600 << 16;
        since[at::MADE_TICKS] = 4_000_000_000;
        since[at::ASKED_RAW] = 5_000;
        since[at::NEW_RAW] = 120;
        let line = exact_line(10.0, &since, (512, 512 << 16), 0.25).expect("a line");
        assert_eq!(
            line,
            "insight lists: line=exact asked=2000.0 made=40.0 reused=360.0 let_go=1.0 made_mb=2.50 reused_mb=22.50 made_ms=100.00 spares=512 spare_mb=32.0 asked_raw=500.0 new_raw=12.0"
        );
        assert!(exact_line(10.0, &[0; crate::shadow::EXACT_COUNTS], (0, 0), 0.25).is_none());
    }

    /// What reading the clock and a lock costs (release build:
    /// `cargo test --release -p victory-gpu --lib insight::lists -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn bench_the_clock_and_the_hooks() {
        const N: u64 = 2_000_000;
        let timed = |what: &str, f: &dyn Fn()| {
            let began = Instant::now();
            for _ in 0..N {
                f();
            }
            println!("{what}: {:.1} ns", began.elapsed().as_nanos() as f64 / N as f64);
        };
        timed("ticks()", &|| {
            std::hint::black_box(ticks());
        });
        timed("Instant::now()", &|| {
            std::hint::black_box(Instant::now());
        });
        timed("a step outside a sampled call", &|| {
            std::hint::black_box(step(Step::Find));
        });
        let m = Mutex::new(0u64);
        timed("Mutex::lock", &|| {
            *m.lock().unwrap() += 1;
        });
        timed("held()", &|| {
            *held(&m, Lock::Views) += 1;
        });
        let began = Instant::now();
        for _ in 0..N / 100 {
            std::hint::black_box(thread_cycles());
        }
        println!("QueryThreadCycleTime: {:.1} ns", began.elapsed().as_nanos() as f64 / (N / 100) as f64);
        let mut calls = Calls { at: ticks(), on: true };
        let began = Instant::now();
        for _ in 0..N {
            calls.before(Kind::Tables);
            calls.after(Kind::Tables, || 0);
        }
        println!("a call counted: {:.1} ns", began.elapsed().as_nanos() as f64 / N as f64);
        let began = Instant::now();
        for _ in 0..N / 8 {
            calls.before(Kind::Draw);
            for _ in 0..20 {
                let _s = step(Step::Checks);
            }
            calls.after(Kind::Draw, || 0);
        }
        println!("a draw with 20 steps: {:.1} ns", began.elapsed().as_nanos() as f64 / (N / 8) as f64);
        println!("ns a tick: {:.4}", ns_per_tick());
        // A thread that spins is on the processor all of its time: its
        // cycles are counted in the counter's ticks if this is about 1.
        let piece = Piece { ticks: ticks(), cycles: thread_cycles() };
        let began = Instant::now();
        while began.elapsed() < std::time::Duration::from_millis(200) {
            std::hint::spin_loop();
        }
        let (t, c) = (ticks() - piece.ticks, thread_cycles() - piece.cycles);
        println!("a spinning thread's cycles over the ticks: {:.3}", c as f64 / t as f64);
    }
}
