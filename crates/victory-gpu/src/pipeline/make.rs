//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and
//! the title's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//!
//! The default budget is half a second per title frame for the first
//! [`WARMUP_FRAMES`] (boot and one-shot init passes compile reliably), then
//! [`STEADY_MS`]: half a second in every frame that met a new pipeline made
//! the intro and menus stutter while a cold library was filled (edsuuu
//! f04d0178e). A pass the title runs only once and whose pipeline takes
//! longer is lost. Passes over the
//! screen (no vertex input, no depth) have workers and a longer budget of
//! their own ([`screen_budget`]): the title fills its lighting tables with
//! such draws once, at the world's first frame, and behind a world's worth of
//! pipelines they were dropped; that run had no lamps and no diffuse light to
//! its end (run textures-d2, the first after a new translation; Belobug
//! 18e57db8 found the same).
//!
//! A pipeline is waited for in the first frame that asks for it only
//! ([`wait_once`]): a slow one made every later frame wait out its budget
//! again. While a worker makes a pipeline a draw asked for, that worker runs
//! at normal priority ([`raise_requested`]): the title's threads wait for it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    /// Taken by a worker from [`Queue::slow`].
    was_slow: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw or dispatch has requested it yet.
    key: String,
    used: AtomicBool,
    /// A pass over the screen ([`GraphicsState::screen_pass`]).
    screen: bool,
    /// The first title frame in which a thread waited for it (`u64::MAX`:
    /// none yet); with [`wait_once`] only that frame waits.
    waited_frame: AtomicU64,
    /// Why it is left out on purpose, if it is ([`Rules`]): never queued,
    /// never made.
    left_out: Option<&'static str>,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    /// Whether the host pipeline is made (or refused) already.
    pub(super) fn is_made(&self) -> bool {
        self.made.get().is_some()
    }

    /// Whether it is made and the host has it.
    pub(super) fn has_host(&self) -> bool {
        self.made.get().is_some_and(Option::is_some)
    }

    /// Whether it is left out on purpose ([`Rules`]): it is never made.
    pub(super) fn is_left_out(&self) -> bool {
        self.left_out.is_some()
    }

    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let mut key = blake3::Hasher::new();
        for s in &shaders {
            key.update(s.stage.as_bytes());
            key.update(s.hash.as_bytes());
        }
        key.update(graphics.as_ref().map(|g| g.describe()).unwrap_or_default().as_bytes());
        // (Found once a shader, not at each of the title's creations.)
        let left_out = shaders.iter().find_map(|s| s.left_out());
        Pending {
            screen: graphics.as_ref().is_some_and(|g| g.screen_pass()),
            left_out,
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            made: OnceLock::new(),
            key: key.finalize().to_hex()[..32].to_owned(),
            used: AtomicBool::new(false),
            waited_frame: AtomicU64::new(u64::MAX),
        }
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    fn make(&self) {
        // Not through `OnceLock::get_or_init`: a worker the driver's compiler
        // crashed under stays inside the call for good (see [`guard_start`]),
        // and anyone else asking would wait for it forever.
        if self.made.get().is_none() {
            let made = if is_bad_key(&self.key) {
                SKIPPED_BAD.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(key = self.key, shaders = ?self.shaders, "not made: the driver's compiler crashed on it before");
                None
            } else {
                let _building = crate::timeline::span("pipeline: build a host pipeline");
                let began = Instant::now();
                let made = HostPipeline::new(&self.shaders, self.graphics.as_deref());
                let took = began.elapsed();
                WORK_US.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
                super::library::note_time(&self.key, took.as_millis() as u64);
                made
            };
            let _ = self.made.set(made);
        }
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
}

/// The pipelines left out on purpose (from VIctory-NVIDIA, trustno1-coder):
/// never queued, translated or compiled, never started early or before the
/// title (`super::preload`); their draws and dispatches are dropped and
/// counted as those of a shader that does not translate, and [`LEFT_OUT`]
/// counts them apart for the frame line. A pipeline is left out when one of
/// its shaders is ([`shader_left_out`], asked once a shader and logged then).
/// The rules, each with its switch, in the order they are asked:
/// - `VICTORY_LEAVE_OUT=<16 hex digits>[,..]`: shaders by hash, none by
///   default. VIctory-NVIDIA's launcher names `02384a60fda6f2d0` (the decal
///   heap's `CS_DefragHeap_ComputeRelocations`: 11.85 ms of the card a frame
///   in the first gameplay area, measured in VIctory-NVIDIA, RTX 5070, timing
///   run of 2026-11-26; refused by the driver in our tester's runs, RTX 5060)
///   and `731a39171b568298` (the heat haze).
/// - [`WATER_LIGHT`] on a host of 32-lane waves (`VICTORY_WATER_LIGHT=1`:
///   made).
/// - `CS_RaytracingResolve` while the ray-tracing structure builder is off
///   (`VICTORY_BVH_BUILDER` not 1, as `super::builder_runs` reads it;
///   `VICTORY_RT_RESOLVE=1`: made). Without the structures they shade no
///   hits; in VIctory-NVIDIA some 1,000 of them filled the compilers' queue on
///   a cold cache, and some 630 of their dispatches a frame in gameplay were
///   dropped as "being made". Our tester's run made 2,438 pipelines with the
///   workers on about 5 of 12 logical processors the whole run.
/// - `CS_ScreenProbes_ActivateRays` while the builder is off
///   (`VICTORY_ACTIVATE_RAYS=1`: made; with the builder on,
///   `VICTORY_ACTIVATE_RAYS=0` leaves them out).
#[derive(Debug)]
struct Rules {
    /// Shader hashes (lower case).
    listed: Vec<String>,
    /// Whether [`WATER_LIGHT`] is left out on a host of 32-lane waves.
    water_light: bool,
    /// Whether `CS_RaytracingResolve` and `CS_ScreenProbes_ActivateRays` are.
    rt_resolve: bool,
    activate_rays: bool,
}

impl Rules {
    /// The rules for the switches `var` gives.
    fn from(var: impl Fn(&str) -> Option<String>) -> Rules {
        let is = |name: &str, value: &str| var(name).is_some_and(|v| v == value);
        // Set, to anything but 0.
        let asked = |name: &str| var(name).is_some_and(|v| v != "0");
        let builder = is("VICTORY_BVH_BUILDER", "1");
        Rules {
            listed: parse_hashes(&var("VICTORY_LEAVE_OUT").unwrap_or_default(), "VICTORY_LEAVE_OUT"),
            water_light: !is("VICTORY_WATER_LIGHT", "1"),
            rt_resolve: !builder && !asked("VICTORY_RT_RESOLVE"),
            activate_rays: if builder {
                is("VICTORY_ACTIVATE_RAYS", "0")
            } else {
                !asked("VICTORY_ACTIVATE_RAYS")
            },
        }
    }
}

/// The rules of the run's switches, read once.
fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| {
        let rules = Rules::from(|name| std::env::var(name).ok());
        tracing::info!(
            listed = ?rules.listed,
            water_light = rules.water_light,
            rt_resolve = rules.rt_resolve,
            activate_rays = rules.activate_rays,
            "pipelines left out on purpose (VICTORY_LEAVE_OUT, VICTORY_WATER_LIGHT, VICTORY_RT_RESOLVE, VICTORY_ACTIVATE_RAYS)"
        );
        rules
    })
}

/// Shader hashes from a switch's list (`<16 hex digits>[,..]`), in lower
/// case; what is not one is said and skipped.
pub(super) fn parse_hashes(value: &str, switch: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(hash, switch, "a shader hash is 16 hexadecimal digits: skipped");
                None
            }
        })
        .collect()
}

/// The light in the water's volume, in tiles
/// (`water_shading:CS_TransmissionVolumetrics_Tiled` and `_Tiled_LocalLights`,
/// GTA VI 1.0.2.1): programs of one 64-lane wave a group, which a host of
/// 32-lane waves gets in the wave-wide form only. In that form they leave
/// whole tiles of open water dark (around boats, along shores, under
/// bridges) and take about 15 ms of the card a frame: measured in
/// VIctory-NVIDIA (RTX 5070, runs r_water1 and r_water3 of 2026-11-26: 25 fps
/// with them, 30 without, the blocks gone). Left out, the water has no light
/// of its own depth (darker, bluer) and no blocks.
const WATER_LIGHT: [&str; 2] = ["5dc3b25986622949", "6f225b641c5b0708"];

/// Why the pipelines of the shader `hash` of `stage` (`container`) are left
/// out under `rules`, if they are; `wave` gives the host's widest wave, asked
/// for the water's light only.
fn left_out_by(rules: &Rules, stage: &str, hash: &str, container: &[u8], wave: impl FnOnce() -> u32) -> Option<&'static str> {
    if rules.listed.iter().any(|listed| listed == hash) {
        return Some("named in VICTORY_LEAVE_OUT");
    }
    if rules.water_light && WATER_LIGHT.contains(&hash) && wave() == 32 {
        return Some("the water's tiled light on a host of 32-lane waves, dark blocks (VICTORY_WATER_LIGHT=1 makes it)");
    }
    if stage != "compute" || !(rules.rt_resolve || rules.activate_rays) {
        return None;
    }
    let named = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if rules.rt_resolve && named(b"CS_RaytracingResolve") {
        return Some("shades ray-tracing hits while the structure builder is off (VICTORY_RT_RESOLVE=1 makes it)");
    }
    if rules.activate_rays && named(b"CS_ScreenProbes_ActivateRays") {
        return Some("activates screen-probe rays while the structure builder is off (VICTORY_ACTIVATE_RAYS=1 makes it)");
    }
    None
}

/// Why the pipelines of a shader are left out on purpose ([`Rules`]), if
/// they are (`super::Shader::left_out` asks once a shader).
pub(super) fn shader_left_out(stage: &str, hash: &str, container: &[u8]) -> Option<&'static str> {
    left_out_by(rules(), stage, hash, container, host_wave)
}

/// The host's widest wave. It is known once the host device is open; a
/// shader the title passes before that opens it (its translation would).
fn host_wave() -> u32 {
    let wave = victory_shader::emit::host_settings()[0];
    if wave != 0 {
        return wave;
    }
    let _ = crate::host::host();
    victory_shader::emit::host_settings()[0]
}

/// Draws and dispatches (direct and indirect) asked of a pipeline left out
/// on purpose ([`Rules`]) since the last [`take_left_out`]; they are counted
/// as dropped too.
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// See [`LEFT_OUT`] (for the frame line).
pub(crate) fn take_left_out() -> u64 {
    LEFT_OUT.swap(0, Ordering::Relaxed)
}

/// Pipelines not made for being on the list of those the driver's compiler
/// crashes on.
static SKIPPED_BAD: AtomicU64 = AtomicU64::new(0);

/// Microseconds the workers spent making host pipelines, all of it: the
/// shaders' translations, the library's load or the driver's compile, and
/// the rest (for the telemetry).
pub(crate) static WORK_US: AtomicU64 = AtomicU64::new(0);

/// The keys of the pipelines the driver's compiler crashed or hung on
/// (`warm-bad.txt` beside the pipeline library). Recorded entries use
/// `<key> fp=<fingerprint> ...` so older binaries still see the key in
/// column one while driver or translator changes retry them automatically;
/// bare `<key> ...` lines remain compatible and `#` begins a comment.
/// Loaded on first use; `VICTORY_WARM_BAD=0` leaves the file unread.
static BAD_KEYS: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);

fn bad_keys<R>(f: impl FnOnce(&mut std::collections::HashSet<String>) -> R) -> R {
    let mut keys = BAD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
    let keys = keys.get_or_insert_with(|| {
        if super::known::bad_list_disabled() {
            return Default::default();
        }
        let listed = super::library::folder()
            .and_then(|d| std::fs::read_to_string(d.join(super::known::WARM_BAD_FILE)).ok())
            .unwrap_or_default();
        if listed.is_empty() {
            return Default::default();
        }
        super::known::parse_bad_keys(&listed, &super::known::fingerprint())
    });
    f(keys)
}

fn is_bad_key(key: &str) -> bool {
    bad_keys(|keys| keys.contains(key))
}

/// Whether the driver's compiler crashes are caught
/// (`VICTORY_COMPILER_GUARD=0`: not).
fn guard_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COMPILER_GUARD").is_none_or(|v| v != "0"))
}

/// Worker threads that can be told apart by the guard, over the run.
const MAX_SLOTS: usize = 128;
/// Per worker slot: its compile crashed (set in the handler), where.
static CRASHED: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];
static FAULT_ADDR: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static FAULT_RIP: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
/// The event the handler signals (a Win32 handle).
static CRASH_EVENT: AtomicUsize = AtomicUsize::new(0);
/// What each slot's worker is making, and whether it takes passes over the
/// screen alone. Never locked by the handler.
static ACTIVE_JOBS: Mutex<Vec<Option<(Arc<Pending>, bool)>>> = Mutex::new(Vec::new());

thread_local! {
    /// This worker's slot (`usize::MAX`: none).
    static WORKER_SLOT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    /// Whether this thread is inside the compile of a pipeline.
    static COMPILING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A worker's compile of `p`: noted for the guard while it lasts.
struct Compile {
    slot: usize,
}

impl Compile {
    fn begin(slot: usize, p: &Arc<Pending>, screens_only: bool) -> Compile {
        if slot < MAX_SLOTS && guard_on() {
            let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if jobs.len() < MAX_SLOTS {
                jobs.resize(MAX_SLOTS, None);
            }
            jobs[slot] = Some((p.clone(), screens_only));
            COMPILING.set(true);
        }
        Compile { slot }
    }
}

impl Drop for Compile {
    fn drop(&mut self) {
        if COMPILING.replace(false) && self.slot < MAX_SLOTS {
            let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(job) = jobs.get_mut(self.slot) {
                *job = None;
            }
        }
    }
}

/// Installs the handler for the driver's compiler crashing (AMD's does on an
/// RX 9070 XT, and not on the same pipelines in every run: an access of the
/// first pages in `amdxc64.dll`) and the thread that deals with what it
/// left. The handler does the least there is: it notes where, signals, and
/// leaves the worker asleep for good. No allocation, no lock, no file: the
/// crash may have been under any of them. The watcher puts the pipeline on
/// the list of those left out (`warm-bad.txt`), says it is not made, gives
/// the worker's place in the counts back and starts another worker.
fn guard_start() {
    use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    use windows_sys::Win32::System::Threading::CreateEventW;
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !guard_on() {
        return;
    }
    ONCE.call_once(|| {
        // SAFETY: an unnamed auto-reset event, no security attributes.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            tracing::warn!("no event for the driver's compiler crashes: they are not caught");
            return;
        }
        CRASH_EVENT.store(event as usize, Ordering::Release);
        let spawned = std::thread::Builder::new().name("victory-pipeline-watch".into()).spawn(watch);
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "no thread for the driver's compiler crashes: they are not caught");
            return;
        }
        // SAFETY: a handler that lives as long as the process.
        unsafe {
            AddVectoredExceptionHandler(1, Some(compiler_crashed));
        }
        tracing::info!("the driver's compiler crashing on a worker is caught (VICTORY_COMPILER_GUARD=0: not)");
    });
}

/// The handler: a worker inside a compile read or wrote one of the first
/// pages. See [`guard_start`].
unsafe extern "system" fn compiler_crashed(
    info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    use windows_sys::Win32::System::Threading::{SetEvent, Sleep};
    const ACCESS_VIOLATION: i32 = 0xc000_0005_u32 as i32;
    const CONTINUE_SEARCH: i32 = 0;
    // SAFETY: the system passes a live record.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != ACCESS_VIOLATION || record.NumberParameters < 2 || record.ExceptionInformation[1] >= 0x10000 {
        return CONTINUE_SEARCH;
    }
    if !COMPILING.try_with(|c| c.get()).unwrap_or(false) {
        return CONTINUE_SEARCH;
    }
    let slot = WORKER_SLOT.try_with(|s| s.get()).unwrap_or(usize::MAX);
    if slot >= MAX_SLOTS {
        return CONTINUE_SEARCH;
    }
    let _ = COMPILING.try_with(|c| c.set(false));
    FAULT_ADDR[slot].store(record.ExceptionInformation[1] as u64, Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the system passes a live context.
    FAULT_RIP[slot].store(unsafe { (*(*info).ContextRecord).Rip }, Ordering::Relaxed);
    CRASHED[slot].store(true, Ordering::Release);
    let event = CRASH_EVENT.load(Ordering::Acquire);
    if event != 0 {
        // SAFETY: the event lives as long as the process.
        unsafe { SetEvent(event as windows_sys::Win32::Foundation::HANDLE) };
    }
    loop {
        // SAFETY: a plain sleep.
        unsafe { Sleep(u32::MAX - 1) };
    }
}

/// The thread that deals with the workers the compiler crashed under.
fn watch() {
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    loop {
        let event = CRASH_EVENT.load(Ordering::Acquire);
        // SAFETY: the event lives as long as the process.
        unsafe { WaitForSingleObject(event as windows_sys::Win32::Foundation::HANDLE, INFINITE) };
        for slot in 0..MAX_SLOTS {
            if CRASHED[slot].swap(false, Ordering::AcqRel) {
                lost(slot);
            }
        }
    }
}

/// The worker at `slot` is gone with the pipeline it was making.
fn lost(slot: usize) {
    let job = {
        let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
        jobs.get_mut(slot).and_then(Option::take)
    };
    let Some((p, screens_only)) = job else {
        return;
    };
    tracing::error!(
        key = p.key,
        shaders = ?p.shaders,
        rip = format_args!("{:#x}", FAULT_RIP[slot].load(Ordering::Relaxed)),
        address = format_args!("{:#x}", FAULT_ADDR[slot].load(Ordering::Relaxed)),
        "the driver's compiler crashed making a pipeline: it is left out, the worker is replaced"
    );
    let known = bad_keys(|keys| !keys.insert(p.key.clone()));
    if !known && let Some(dir) = super::library::folder() {
        use std::io::Write;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(super::known::WARM_BAD_FILE));
        if let Ok(mut f) = file {
            let fingerprint = super::known::fingerprint();
            let reason = format!("ended the compiler in a run: {:?}", p.shaders);
            let _ = writeln!(f, "{}", super::known::format_bad_entry(&p.key, &fingerprint, &reason));
        }
    }
    let _ = p.made.set(None);
    if p.was_slow.swap(false, Ordering::Relaxed) {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.slow_now = queue.slow_now.saturating_sub(1);
        AVAILABLE.notify_all();
    }
    {
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        drained();
    }
    if !spawn_worker(screens_only) {
        tracing::warn!("no worker to take the place of the one the compiler crashed under");
    }
}

/// Why a pipeline has no host pipeline (diagnostics): left out on purpose
/// ([`Rules`]), its shaders that do not translate, else "refused" or "being
/// made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    if let Some(why) = p.left_out {
        return Some(format!("left out on purpose: {why}"));
    }
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// Where `p`'s host pipeline stands, for the insight lines
/// (`crate::insight::drops`): nothing is asked or started.
pub(crate) fn standing(p: &Pending) -> crate::insight::drops::Standing {
    use crate::insight::drops::Standing;
    if let Some(rule) = p.left_out {
        return Standing::LeftOut(rule);
    }
    match p.made.get() {
        Some(Some(_)) => Standing::Made,
        Some(None) if p.shaders.iter().any(|s| matches!(s.translated.get(), Some(None))) => Standing::NotTranslated,
        Some(None) => Standing::Refused,
        None if p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED => Standing::NotAsked,
        None => Standing::BeingMade,
    }
}

/// The hashes of the shaders `p` is made of.
pub(crate) fn hashes(p: &Pending) -> String {
    let hashes: Vec<&str> = p.shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Title frames that get [`WARMUP_MS`] of waiting.
const WARMUP_FRAMES: u64 = 60;
const WARMUP_MS: u64 = 500;
/// Waiting per frame after the warm-up frames.
const STEADY_MS: u64 = 8;

/// Waiting allowed in title frame `frame`, over all threads;
/// `VICTORY_PIPELINE_WAIT_MS` sets it for every frame.
fn wait_budget(frame: u64) -> Duration {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    let set = *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_PIPELINE_WAIT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok());
        tracing::info!(?millis, "host pipeline wait budget per frame (none: {WARMUP_MS} ms, then {STEADY_MS} ms)");
        millis.map(Duration::from_millis)
    });
    set.unwrap_or(Duration::from_millis(if frame < WARMUP_FRAMES { WARMUP_MS } else { STEADY_MS }))
}

/// As [`wait_budget`], for passes over the screen (`VICTORY_SCREEN_WAIT_MS`,
/// 10 s; 0: like the others). Below the title's 30 s watchdog.
fn screen_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_SCREEN_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(millis)
    })
}

/// Whether passes over the screen go before the others.
fn screens_first() -> bool {
    !screen_budget().is_zero()
}

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    // (Nor is one left out put on the early list for the next run.)
    if p.left_out.is_some() {
        LEFT_OUT.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // A still-pending pipeline was requested by the title too. Prewarm it
    // on the next launch, even if this run never got to use it.
    if !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed) {
        super::library::note_used(&p.key);
    }
    if p.made.get().is_none() {
        start(p, REQUESTED);
        let frame = crate::frame::current();
        if !wait_once() || first_wait(p, frame) {
            wait(p, frame);
        }
    }
    p.made.get()?.as_ref()
}

/// Whether a pipeline is waited for only in the first frame that asks for it
/// (edsuuu dc3fa30bf, from fxceless/victory-fork PR #867): a slow or hung one
/// made every later frame wait out its whole budget again, while the draws of
/// those frames went without it anyway. On by default;
/// `VICTORY_PIPELINE_WAIT_ONCE=0` waits in every frame, as before.
fn wait_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_ONCE").is_none_or(|v| v != "0"))
}

/// Whether `frame` is the first frame that waits for `p`; notes it if no frame
/// did yet. Threads of the same frame all wait (within its shared budget).
fn first_wait(p: &Pending, frame: u64) -> bool {
    match p.waited_frame.compare_exchange(u64::MAX, frame, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => true,
        Err(first) => first == frame,
    }
}

/// Whether a worker making a pipeline a draw asked for runs at normal priority
/// meanwhile: at the lowest one the title's waiting threads stood behind it.
/// On by default; `VICTORY_PIPELINE_RAISE=0` keeps every worker low.
fn raise_requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_RAISE").is_none_or(|v| v != "0"))
}

/// Makes `p` on this thread if it is not made yet (waiting for a worker
/// that is making it); whether it has a host pipeline.
pub(crate) fn now(p: &Arc<Pending>) -> bool {
    if p.left_out.is_some() {
        return false;
    }
    p.make();
    p.made.get().is_some_and(|made| made.is_some())
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it).
pub(crate) fn early(p: &Arc<Pending>) {
    // (One made before the title started, `super::preload`.)
    if p.is_made() || p.left_out.is_some() {
        return;
    }
    if !p.shaders.is_empty() && super::library::wanted_early(&p.key) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, EARLY);
    }
}

/// Whether the frame's budget is one for all threads together: a thread
/// that waits takes what is left of it and gives back what it did not
/// use. Counted only when a wait had ended, the budget was one per thread:
/// each of the title's five recording threads began its first wait of a
/// frame with nothing counted yet and waited the whole half second, 2.5 s
/// of waiting in every frame in which pipelines were being made (runs
/// 34-49: "2504 ms waiting for pipelines" in each such frame).
/// On by default; `VICTORY_PIPELINE_WAIT_SHARED=0` counts as before.
fn shared_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_SHARED").is_none_or(|v| v != "0"))
}

/// Waits for `p` while frame `frame` has budget left.
fn wait(p: &Pending, frame: u64) {
    let screen = p.screen && screens_first();
    let budget = if screen { screen_budget() } else { wait_budget(frame) };
    if budget.is_zero() {
        return;
    }
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now); of the passes over the screen too.
    static SPENT: [Mutex<(u64, Duration)>; 2] = [const { Mutex::new((u64::MAX, Duration::ZERO)) }; 2];
    let spent_of = &SPENT[usize::from(screen)];
    let shared = shared_budget();
    let left = {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        if shared {
            spent.1 += left;
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let waiting = crate::timeline::span("pipeline: first use waits for a host pipeline");
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(held);
    let waited = started.elapsed().min(left);
    waiting.end();
    crate::frames::add(crate::frames::PIPELINE_WAIT_US, waited.as_micros() as u64);
    if screen && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            shaders = ?p.shaders,
            "a pass over the screen was waited for (VICTORY_SCREEN_WAIT_MS=0: dropped past half a second a frame)"
        );
    }
    {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            if shared {
                spent.1 = spent.1.saturating_sub(left - waited);
            } else {
                spent.1 += waited;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

const NOT_QUEUED: u8 = 0;
const EARLY: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// How many workers may make pipelines at once that are known to take long
/// and that no draw has asked for: a quarter of them. On a fresh cache (a
/// change of the translator or the driver) the early list begins with
/// programs that take tens of seconds each: all 16 workers were in them
/// through the whole of the title's loading, 97 pipelines made in 20 s, and
/// the first minute and a half of the world ran at 0.5 to 1.6 s a frame,
/// dropping up to 2,900 draws a frame (run shaders-1).
/// `VICTORY_PIPELINE_SLOW=0`: in the order the title creates them, as before.
fn slow_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if std::env::var_os("VICTORY_PIPELINE_SLOW").is_some_and(|v| v == "0") {
            usize::MAX
        } else {
            (worker_count(None, std::thread::available_parallelism().map_or(2, |n| n.get())) / 4).max(1)
        }
    })
}

struct Queue {
    /// Requested passes over the screen: before all others, and the only ones
    /// [`SCREEN_WORKERS`] take.
    screen: VecDeque<Arc<Pending>>,
    early: VecDeque<Arc<Pending>>,
    /// Those of the early ones known to take long, and how many of them are
    /// being made ([`slow_limit`]).
    slow: VecDeque<Arc<Pending>>,
    slow_now: usize,
    requested: VecDeque<Arc<Pending>>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            screen: VecDeque::new(),
            early: VecDeque::new(),
            slow: VecDeque::new(),
            slow_now: 0,
            requested: VecDeque::new(),
        }
    }

    /// Queues an unrequested pipeline or promotes one queued at creation.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_as(p, priority, slow_limit() != usize::MAX && super::library::slow(&p.key))
    }

    fn push_as(&mut self, p: &Arc<Pending>, priority: u8, slow: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED && p.screen && screens_first() {
            self.screen.push_back(p.clone());
        } else if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if slow {
            self.slow.push_back(p.clone());
        } else {
            self.early.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self, screens_only: bool, slow_limit: usize) -> Option<Arc<Pending>> {
        // An early entry can have been promoted and claimed already.
        let unclaimed = |list: &mut VecDeque<Arc<Pending>>| {
            std::iter::from_fn(|| list.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == EARLY)
        };
        let mut p = self.screen.pop_front();
        if p.is_none() && !screens_only {
            p = self.requested.pop_front().or_else(|| unclaimed(&mut self.early));
            if p.is_none() && self.slow_now < slow_limit {
                p = unclaimed(&mut self.slow);
                if let Some(p) = &p {
                    p.was_slow.store(true, Ordering::Relaxed);
                    self.slow_now += 1;
                }
            }
        }
        let p = p?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Start or promote work for a draw without waiting behind the entire early
/// list. Queue changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    if p.queue_state.load(Ordering::Relaxed) >= priority || p.left_out.is_some() {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        // (One woken could be a worker that takes passes over the screen
        // alone: it would leave the pipeline to nobody.)
        AVAILABLE.notify_all();
    }
}

/// Queues `p` for the workers before the title starts (`super::preload`): as
/// one a draw asked for, so that those known to take long are not held back
/// for the title's sake ([`slow_limit`]); the title is not running yet.
pub(super) fn start_before_title(p: &Arc<Pending>) {
    start(p, REQUESTED);
}

/// Waits until a worker has made a pipeline, or `most` has passed.
pub(super) fn wait_for_one(most: Duration) {
    let (lock, done) = &DONE;
    let held = lock.lock().unwrap_or_else(|e| e.into_inner());
    let _ = done.wait_timeout(held, most);
}

/// Workers that make passes over the screen alone, besides the others.
const SCREEN_WORKERS: usize = 2;

fn next(screens_only: bool) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(p) = queue.pop(screens_only, slow_limit()) {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: `asked` (`VICTORY_PIPELINE_WORKERS`, 1 to
/// 64), else two thirds of the logical processors, 2 to 16. They run below the
/// title's own threads, and a cold cache queues hundreds at once.
fn worker_count(asked: Option<usize>, processors: usize) -> usize {
    match asked {
        Some(n) => n.clamp(1, 64),
        None => (processors * 2 / 3).clamp(2, 16),
    }
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count(
            std::env::var("VICTORY_PIPELINE_WORKERS")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
            std::thread::available_parallelism().map_or(2, |n| n.get()),
        );
        tracing::info!(workers, "pipeline workers");
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        guard_start();
        for i in 0..workers + screens {
            if spawn_worker(i >= workers) {
                running = true;
            }
        }
        running
    })
}

/// Starts one worker: one for passes over the screen alone, or one of the
/// others.
fn spawn_worker(screens_only: bool) -> bool {
    let slot = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name(format!("victory-pipelines-{slot}"))
        .spawn(move || {
            WORKER_SLOT.set(slot);
            // Below the title's own threads (loading, recording),
            // and the streaming one, which is below normal itself
            // (`VICTORY_PIPELINE_LOWEST=0`: level with it, as before).
            let lowest = !screens_only && std::env::var_os("VICTORY_PIPELINE_LOWEST").is_none_or(|v| v != "0");
            // SAFETY: a plain call on our own thread.
            unsafe {
                use windows::Win32::System::Threading::*;
                let priority = if lowest { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL };
                let _ = SetThreadPriority(GetCurrentThread(), priority);
            }
            let set_priority = |priority| {
                // SAFETY: a plain call on our own thread.
                unsafe {
                    use windows::Win32::System::Threading::*;
                    let _ = SetThreadPriority(GetCurrentThread(), priority);
                }
            };
            loop {
                let p = next(screens_only);
                // A pipeline a draw asked for: the title waits for it, so it
                // is made at normal priority ([`raise_requested`]).
                let raised = lowest && raise_requested() && p.used.load(Ordering::Relaxed);
                if raised {
                    set_priority(windows::Win32::System::Threading::THREAD_PRIORITY_NORMAL);
                }
                {
                    // (If the compiler crashes in here this thread never
                    // returns: `lost` does what follows for it.)
                    let _compile = Compile::begin(slot, &p, screens_only);
                    p.make();
                }
                if raised {
                    set_priority(windows::Win32::System::Threading::THREAD_PRIORITY_LOWEST);
                }
                if p.was_slow.load(Ordering::Relaxed) {
                    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                    queue.slow_now -= 1;
                    AVAILABLE.notify_all();
                }
                if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                    drained();
                } else {
                    super::library::save(false);
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "no pipeline worker");
        false
    } else {
        true
    }
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s).
fn drained() {
    use super::library::{EARLY, LOADED, MADE, MADE_FOR_SAMPLERS};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            made_for_static_samplers = MADE_FOR_SAMPLERS.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipelines all made"
        );
    }
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_count_follows_the_processors_and_the_switch() {
        assert_eq!(worker_count(None, 1), 2);
        assert_eq!(worker_count(None, 24), 16);
        assert_eq!(worker_count(None, 64), 16);
        assert_eq!(worker_count(Some(0), 24), 1);
        assert_eq!(worker_count(Some(20), 24), 20);
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert_ne!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    /// The rules from the switches: all on without any, each one off with
    /// its own, the ray-tracing ones off with the structure builder.
    #[test]
    fn pipelines_are_left_out_as_the_switches_say() {
        let with = |set: &[(&str, &str)]| {
            let set: Vec<(String, String)> = set.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
            let rules = Rules::from(|name| set.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()));
            (rules.listed, rules.water_light, rules.rt_resolve, rules.activate_rays)
        };
        assert_eq!(with(&[]), (vec![], true, true, true));
        assert_eq!(
            with(&[("VICTORY_LEAVE_OUT", "02384a60fda6f2d0, 731A39171B568298")]),
            (vec!["02384a60fda6f2d0".to_owned(), "731a39171b568298".to_owned()], true, true, true)
        );
        assert_eq!(with(&[("VICTORY_WATER_LIGHT", "1")]), (vec![], false, true, true));
        assert_eq!(with(&[("VICTORY_WATER_LIGHT", "0")]), (vec![], true, true, true));
        assert_eq!(with(&[("VICTORY_RT_RESOLVE", "1")]), (vec![], true, false, true));
        assert_eq!(with(&[("VICTORY_RT_RESOLVE", "0")]), (vec![], true, true, true));
        assert_eq!(with(&[("VICTORY_ACTIVATE_RAYS", "1")]), (vec![], true, true, false));
        assert_eq!(with(&[("VICTORY_BVH_BUILDER", "1")]), (vec![], true, false, false));
        assert_eq!(with(&[("VICTORY_BVH_BUILDER", "0")]), (vec![], true, true, true));
        assert_eq!(
            with(&[("VICTORY_BVH_BUILDER", "1"), ("VICTORY_ACTIVATE_RAYS", "0")]),
            (vec![], true, false, true)
        );
    }

    #[test]
    fn hash_lists_take_full_hashes_only() {
        assert!(parse_hashes("", "VICTORY_LEAVE_OUT").is_empty());
        assert!(parse_hashes(" , ", "VICTORY_LEAVE_OUT").is_empty());
        assert_eq!(
            parse_hashes(" 0123456789ABCDEF,0123456789abcde, xyz,0123456789abcdef0, 0011223344556677,", "VICTORY_LEAVE_OUT"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    /// A shader by its hash, the water's light by its hash and the host's
    /// waves, the ray-tracing passes by their names in compute containers.
    #[test]
    fn shaders_are_left_out_by_hash_wave_and_name() {
        let rules = Rules::from(|name| (name == "VICTORY_LEAVE_OUT").then(|| "0011223344556677".to_owned()));
        let asked = std::cell::Cell::new(0);
        let wave = |lanes: u32| {
            let asked = &asked;
            move || {
                asked.set(asked.get() + 1);
                lanes
            }
        };
        let resolve = b"..CS_RaytracingResolve_3f1a2b4c_Wrapped..";
        let activate = b"..CS_ScreenProbes_ActivateRays_9d8e7f60..";
        assert_eq!(left_out_by(&rules, "pixel", "0011223344556677", b"", wave(64)), Some("named in VICTORY_LEAVE_OUT"));
        assert!(left_out_by(&rules, "compute", WATER_LIGHT[0], b"", wave(32)).is_some());
        assert!(left_out_by(&rules, "compute", WATER_LIGHT[1], b"", wave(32)).is_some());
        assert!(left_out_by(&rules, "compute", WATER_LIGHT[0], b"", wave(64)).is_none());
        // The host's waves are asked for the water's light alone.
        asked.set(0);
        assert!(left_out_by(&rules, "compute", "8899aabbccddeeff", b"", wave(32)).is_none());
        assert_eq!(asked.get(), 0);
        assert!(left_out_by(&rules, "compute", "8899aabbccddeeff", resolve, wave(32)).is_some());
        assert!(left_out_by(&rules, "compute", "8899aabbccddeeff", activate, wave(32)).is_some());
        // Names count in compute containers only.
        assert!(left_out_by(&rules, "pixel", "8899aabbccddeeff", resolve, wave(32)).is_none());
        assert!(left_out_by(&rules, "compute", "8899aabbccddeeff", b"CS_RaytracingRes", wave(32)).is_none());

        let made = Rules::from(|name| {
            matches!(name, "VICTORY_WATER_LIGHT" | "VICTORY_RT_RESOLVE" | "VICTORY_ACTIVATE_RAYS").then(|| "1".to_owned())
        });
        assert!(left_out_by(&made, "compute", WATER_LIGHT[0], b"", wave(32)).is_none());
        assert!(left_out_by(&made, "compute", "8899aabbccddeeff", resolve, wave(32)).is_none());
        assert!(left_out_by(&made, "compute", "8899aabbccddeeff", activate, wave(32)).is_none());
    }

    /// A pipeline is left out when one of its shaders is, as the shader
    /// found once.
    #[test]
    fn a_pipeline_is_left_out_with_its_shader() {
        let shader = super::super::shader("compute", b"a shader left out in a test of make.rs");
        let _ = shader.left_out.set(Some("left out in a test"));
        let other = super::super::shader("pixel", b"a shader not left out in a test of make.rs");
        let _ = other.left_out.set(None);
        assert_eq!(Pending::new(vec![other.clone(), shader.clone()], None).left_out, Some("left out in a test"));
        assert!(Pending::new(vec![shader], None).is_left_out());
        assert!(!Pending::new(vec![other], None).is_left_out());
    }

    /// A pipeline left out is never queued, made or put on the early list;
    /// its draws are counted as left out (and dropped by the caller).
    #[test]
    fn pipelines_left_out_are_counted_and_never_queued() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "pipelines-left-out-are-counted-and-never-queued".to_owned();
        p.left_out = Some("shades ray-tracing hits while the structure builder is off");
        let p = Arc::new(p);
        let before = LEFT_OUT.load(Ordering::Relaxed);
        assert!(ready(&p).is_none());
        assert!(ready(&p).is_none());
        assert!(!now(&p));
        early(&p);
        start_before_title(&p);
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        assert!(p.made.get().is_none());
        assert!(!super::super::library::wanted_early(&p.key));
        assert!(LEFT_OUT.load(Ordering::Relaxed) >= before + 2);
        #[cfg(feature = "diagnostics")]
        assert_eq!(
            missing(&p).as_deref(),
            Some("left out on purpose: shades ray-tracing hits while the structure builder is off")
        );
    }

    /// A pipeline the compiler crashed on is not made again: no compile.
    #[test]
    fn a_pipeline_on_the_bad_list_is_not_compiled() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "bad-pipeline-test".to_owned();
        bad_keys(|keys| keys.insert(p.key.clone()));
        let before = SKIPPED_BAD.load(Ordering::Relaxed);
        p.make();
        assert!(matches!(p.made.get(), Some(None)));
        assert!(SKIPPED_BAD.load(Ordering::Relaxed) > before);
    }

    #[test]
    fn pending_pipeline_is_recorded_for_the_next_launch() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "pending-pipeline-test".to_owned();
        // Simulate a worker that has taken the job but cannot finish it yet.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);

        assert!(!super::super::library::wanted_early(&p.key));
        assert!(ready(&p).is_none());
        assert!(p.made.get().is_none());
        assert!(super::super::library::wanted_early(&p.key));
    }

    #[test]
    fn draws_promote_early_pipelines_without_claiming_them_twice() {
        let earlier = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();

        assert_eq!(queue.push(&earlier, EARLY), Some(true));
        assert_eq!(queue.push(&promoted, EARLY), Some(true));
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(queue.push(&promoted, REQUESTED), Some(false));
        assert_eq!(queue.push(&promoted, REQUESTED), None);

        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &requested));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &promoted));
        assert_eq!(queue.push(&promoted, REQUESTED), None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &earlier));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn pipelines_known_to_take_long_leave_workers_for_the_others() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, longer, asked, quick) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &longer, &asked] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        // The quick one first, then one long one at a time; one a draw asks
        // for waits for nobody.
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &quick));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &long));
        assert!(queue.pop(false, 1).is_none());
        assert_eq!(queue.push_as(&asked, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert!(!asked.was_slow.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1).is_none());
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &longer));
        assert!(queue.pop(false, 1).is_none());
    }

    /// Passes over the screen go before all others, and workers of their own
    /// take nothing else.
    #[test]
    fn passes_over_the_screen_go_first() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (world, screen) = (of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push(&world, REQUESTED), Some(true));
        assert_eq!(queue.push(&screen, REQUESTED), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &screen));
        assert!(queue.pop(true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &world));
    }

    /// The first frame that waits for a pipeline is noted; that frame may
    /// wait again (its other threads), later frames may not.
    #[test]
    fn only_the_first_frame_waits_for_a_pipeline() {
        let p = Pending::new(Vec::new(), None);
        assert!(first_wait(&p, 7));
        assert!(first_wait(&p, 7));
        assert!(!first_wait(&p, 8));
        assert!(!first_wait(&p, 6));
    }

    /// A pipeline a worker is still making, already waited for in an
    /// earlier frame, does not hold up this one (edsuuu dc3fa30bf).
    #[test]
    fn a_slow_pipeline_holds_up_one_frame_only() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "a-slow-pipeline-holds-up-one-frame-only".to_owned();
        // Taken by a worker that has not finished it.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let frame = crate::frame::current();
        // (Another frame, and not the "never waited" mark.)
        p.waited_frame.store(if frame == 0 { 1 } else { frame - 1 }, Ordering::Relaxed);
        let p = Arc::new(p);
        let started = Instant::now();
        assert!(ready(&p).is_none());
        assert!(started.elapsed() < Duration::from_millis(50), "a later frame waited for the pipeline");
    }
}
