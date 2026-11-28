//! One line per presented frame in a CSV file (`VICTORY_FRAMES_CSV=<file>`),
//! in every build: what each frame cost and where the time and memory went,
//! so that one route through the world can be measured the same way before
//! and after a change.
//!
//! The frame-rate line gives averages over a second and only at the info log
//! level; a stutter of one frame, or memory that grows over a session, hides
//! in it. Here each present is a row: the frame's time, what preparing it
//! took (copies, textures, copying back), how long the card stood idle, how
//! long the title waited for its frame clock and for our presents, the
//! title's page mappings, draws and dropped draws, pipelines made, and the
//! process's private memory and the card's memory once a second.
//!
//! The present path only notes the counts (a lock and a few loads); a thread
//! of ours writes the rows once a second. The counts the frame-rate line takes
//! back to 0 every second are read before it does and counted from 0 after
//! ([`line_taken`]).
//!
//! The columns after `shared_used_mb` are what is needed to say which path set
//! a frame's length and what the title waited for (`crate::insight::frame`,
//! which gets every row while the insight is on, with or without the file):
//! our submitting thread's work and what it stood for, the title's waits for
//! room in its line and in drains, our list threads' translating, pipeline
//! waits and texture pass, the guard faults of the title's writes, and
//! DirectStorage. A wait or a piece of work is counted in the row of the
//! frame in which it ended, but for the two that a frame's end falls into
//! every frame ([`stretch`]).

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How many counts [`SINCE_START`] has.
const COUNTS: usize = 16;
/// Counts kept from the start for these rows alone (never taken back).
pub(crate) static SINCE_START: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// [`SINCE_START`]: microseconds the title slept in its frame waits.
pub(crate) const FRAME_WAIT_US: usize = 0;
/// [`SINCE_START`]: microseconds the title's presents waited for ours.
pub(crate) const PRESENT_WAIT_US: usize = 1;
/// [`SINCE_START`]: microseconds in the title's page-mapping copies.
pub(crate) const PAGE_MAP_US: usize = 2;
/// [`SINCE_START`]: pages those calls mapped.
pub(crate) const PAGE_MAP_PAGES: usize = 3;
/// [`SINCE_START`]: microseconds our submitting thread did the line's work
/// (`crate::queue::behind`: preparing, sending, after the sending, presents;
/// its waits for the card inside).
pub(crate) const SUBMIT_BUSY_US: usize = 4;
/// [`SINCE_START`]: microseconds it stood with nothing free to go, for a
/// submission whose lists our list threads were still translating.
pub(crate) const SUBMIT_FOR_LISTS_US: usize = 5;
/// [`SINCE_START`]: microseconds it stood at a queue's wait (a fence or a
/// memory value) not met.
pub(crate) const SUBMIT_FOR_WAITS_US: usize = 6;
/// [`SINCE_START`]: microseconds the title's threads waited for room in the
/// line of submissions.
pub(crate) const ROOM_WAIT_US: usize = 7;
/// [`SINCE_START`]: microseconds they waited for it to be sent as far as it
/// could (a read-back, a fence waited for without an event).
pub(crate) const DRAIN_WAIT_US: usize = 8;
/// [`SINCE_START`]: microseconds our list threads translated (all of them).
pub(crate) const TRANSLATE_US: usize = 9;
/// [`SINCE_START`]: microseconds draws waited for a pipeline (all threads).
pub(crate) const PIPELINE_WAIT_US: usize = 10;
/// [`SINCE_START`]: microseconds in the pass that uploads textures picked by
/// index (on the threads that record: ours with `VICTORY_THIN`).
pub(crate) const TEXTURE_PASS_US: usize = 11;
/// [`SINCE_START`]: faults of writes into guarded blocks not of our copies
/// (the title's), and the microseconds our handler took for them (the
/// system's dispatch of each, some microseconds, is not in it).
pub(crate) const GUARD_FAULTS: usize = 12;
pub(crate) const GUARD_FAULT_US: usize = 13;
/// [`SINCE_START`]: DirectStorage requests done: the bytes delivered, and the
/// microseconds its workers took (reading, inflating, unpacking).
pub(crate) const DSTORAGE_BYTES: usize = 14;
pub(crate) const DSTORAGE_US: usize = 15;

/// Whether the counts are kept: from the first row on (they are only read
/// as differences from it). A load is all a count costs before, and all one
/// costs without the file and the insight; and nothing is looked up the
/// first time in a fault handler.
static NOTING: AtomicBool = AtomicBool::new(false);

/// Adds `n` to the count `what` of [`SINCE_START`] (when rows are noted; a
/// load and nothing else otherwise).
pub(crate) fn add(what: usize, n: u64) {
    if NOTING.load(Ordering::Relaxed) {
        SINCE_START[what].fetch_add(n, Ordering::Relaxed);
    }
}

/// The counts of one thread each that the end of a row falls into, as a
/// rule: our submitting thread ends the row inside its present, while the
/// title's thread waits at its own present for exactly that one. Counted at
/// their end, the whole wait went into the next frame's row: in the frames
/// CSV of the RTX 5060 Ti run of 2026-11-28 a frame's row then showed the
/// wait of the frame before, and 61 % of the frames looked bound by our line
/// where 76 % were.
const STRETCHED: [usize; 2] = [PRESENT_WAIT_US, SUBMIT_BUSY_US];
/// Since when the stretch of [`STRETCHED`] going on began
/// ([`crate::host::now_us`] plus one; 0: none, or not noted).
static GOING: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A stretch of count `what` (one of [`STRETCHED`]) going on until dropped:
/// a row ending meanwhile takes the part up to it.
pub(crate) struct Stretch(Option<usize>);

/// Begins a stretch of count `what`.
pub(crate) fn stretch(what: usize) -> Stretch {
    match STRETCHED.iter().position(|&s| s == what) {
        Some(i) if NOTING.load(Ordering::Relaxed) => {
            GOING[i].store(crate::host::now_us() + 1, Ordering::Relaxed);
            Stretch(Some(i))
        }
        _ => Stretch(None),
    }
}

impl Drop for Stretch {
    fn drop(&mut self) {
        if let Some(i) = self.0 {
            end(
                &GOING[i],
                &SINCE_START[STRETCHED[i]],
                crate::host::now_us() + 1,
            );
        }
    }
}

/// At the end of a row: the stretches going on count up to now in it.
fn cut_stretches() {
    let now = crate::host::now_us() + 1;
    for (going, &what) in GOING.iter().zip(&STRETCHED) {
        cut(going, &SINCE_START[what], now);
    }
}

/// The part up to `now` of a stretch going on since `going` (0: none) goes
/// into `into`; it goes on from `now`. (Whichever of this and [`end`] comes
/// first takes a part; none is counted twice.)
fn cut(going: &AtomicU64, into: &AtomicU64, now: u64) {
    let since = going.load(Ordering::Relaxed);
    if since != 0
        && going
            .compare_exchange(since, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        into.fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    }
}

/// The stretch going on since `going` ends at `now`: what is left of it goes
/// into `into`.
fn end(going: &AtomicU64, into: &AtomicU64, now: u64) {
    let since = going.swap(0, Ordering::Relaxed);
    if since != 0 {
        into.fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    }
}

/// Counts the microseconds until it is dropped into a count, and once into
/// another (if any): nothing, and no clock read, while rows are not noted.
pub(crate) struct Timed(Option<(usize, Option<usize>, Instant)>);

impl Timed {
    fn begin(what: usize, times: Option<usize>) -> Timed {
        Self::begin_if(NOTING.load(Ordering::Relaxed), what, times)
    }

    fn begin_if(on: bool, what: usize, times: Option<usize>) -> Timed {
        Timed(on.then(|| (what, times, Instant::now())))
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        if let Some((what, times, began)) = self.0 {
            SINCE_START[what].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
            if let Some(times) = times {
                SINCE_START[times].fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Times what follows, into count `what`, until dropped.
pub(crate) fn timed(what: usize) -> Timed {
    Timed::begin(what, None)
}

/// A fault of a title's write into a guarded block, until dropped (in the
/// fault handler: a load, two clock reads and two adds).
pub(crate) fn fault() -> Timed {
    Timed::begin(GUARD_FAULT_US, Some(GUARD_FAULTS))
}

/// A DirectStorage request was done: `bytes` delivered, in `took` of a worker.
pub(crate) fn streamed(bytes: u64, took: Duration) {
    add(DSTORAGE_BYTES, bytes);
    add(DSTORAGE_US, took.as_micros() as u64);
}

/// The file asked for with `VICTORY_FRAMES_CSV`.
fn path() -> Option<&'static PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        let path = std::env::var("VICTORY_FRAMES_CSV").ok().filter(|p| !p.is_empty())?;
        // `{stamp}`: the run log's date and time.
        Some(PathBuf::from(path.replace("{stamp}", victory_core::logging::stamp())))
    })
    .as_ref()
}

/// Whether rows are noted: for the file, or for the frame's anatomy of the
/// insight lines (`crate::insight::frame`).
pub(crate) fn on() -> bool {
    path().is_some() || crate::insight::frame::on()
}

/// The frame-rate line's counts as they stand (it takes them back to 0 every
/// second): microseconds preparing submissions and waiting for the card;
/// title memory copies (microseconds, bytes) and texture refreshes
/// (microseconds, bytes); copying back (microseconds, bytes); the card's clock
/// (microseconds idle, idle while we worked, our thread standing); dropped
/// draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) submission_us: [u64; 2],
    pub(crate) preparing: [u64; 4],
    pub(crate) copy_back: [u64; 2],
    pub(crate) card_clock_us: [u64; 3],
    pub(crate) dropped: u64,
}

impl Counts {
    /// What was added since `before` (a count taken back to 0 meanwhile
    /// counts from 0).
    fn since(&self, before: &Counts) -> Counts {
        let d = |now: u64, then: u64| now.saturating_sub(then);
        Counts {
            submission_us: std::array::from_fn(|i| {
                d(self.submission_us[i], before.submission_us[i])
            }),
            preparing: std::array::from_fn(|i| d(self.preparing[i], before.preparing[i])),
            copy_back: std::array::from_fn(|i| d(self.copy_back[i], before.copy_back[i])),
            card_clock_us: std::array::from_fn(|i| {
                d(self.card_clock_us[i], before.card_clock_us[i])
            }),
            dropped: d(self.dropped, before.dropped),
        }
    }
}

/// Counts that only grow: draws run, pipelines made and loaded from the
/// library, and [`SINCE_START`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Totals {
    pub(crate) drawn: u64,
    pub(crate) made: u64,
    pub(crate) loaded: u64,
    pub(crate) since_start: [u64; COUNTS],
}

impl Totals {
    fn now(drawn: u64) -> Totals {
        let (made, loaded) = crate::pipeline::made_and_loaded();
        Totals {
            drawn,
            made,
            loaded,
            since_start: SINCE_START.each_ref().map(|c| c.load(Ordering::Relaxed)),
        }
    }

    fn since(&self, before: &Totals) -> Totals {
        let d = |now: u64, then: u64| now.saturating_sub(then);
        Totals {
            drawn: d(self.drawn, before.drawn),
            made: d(self.made, before.made),
            loaded: d(self.loaded, before.loaded),
            since_start: std::array::from_fn(|i| d(self.since_start[i], before.since_start[i])),
        }
    }
}

/// One presented frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    frame: u64,
    /// Seconds since the first row.
    at: f64,
    /// Since the present before (0 for the first).
    frame_ms: f64,
    counts: Counts,
    totals: Totals,
    /// Pipelines queued and not made yet.
    waiting: u64,
    /// Whether the player held a stick during the frame ([`steered`]).
    steered: bool,
}

/// Set when the player holds a stick ([`steered`]), taken back with each row.
static STEERED: AtomicBool = AtomicBool::new(false);

/// The title's input read a pad with a stick held (`victory_hle`'s
/// GameInput): the frame's row says so (`steered`), so that the report can
/// tell the frame rate while the player moves through the world from the
/// rest of the game's (the user's runs: 30 fps in menus, 5-6 when steering).
pub(crate) fn steered() {
    STEERED.store(true, Ordering::Relaxed);
}

/// What is noted between presents.
struct State {
    started: Instant,
    last: Option<Instant>,
    frame: u64,
    counts: Counts,
    totals: Totals,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static ROWS: Mutex<Vec<Row>> = Mutex::new(Vec::new());

/// A frame was presented: notes its row (`counts`: the frame-rate line's
/// counts as they stand; `drawn`: draws run so far). On the present path.
pub(crate) fn present(counts: Counts, drawn: u64) {
    if !on() {
        return;
    }
    NOTING.store(true, Ordering::Relaxed);
    cut_stretches();
    let now = Instant::now();
    let totals = Totals::now(drawn);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = state.get_or_insert_with(|| {
        start_writer();
        State {
            started: now,
            last: None,
            frame: 0,
            counts,
            totals,
        }
    });
    let row = Row {
        frame: state.frame,
        at: now.duration_since(state.started).as_secs_f64(),
        frame_ms: state
            .last
            .map_or(0.0, |last| now.duration_since(last).as_secs_f64() * 1e3),
        counts: counts.since(&state.counts),
        totals: totals.since(&state.totals),
        waiting: crate::pipeline::making(),
        steered: STEERED.swap(false, Ordering::Relaxed),
    };
    (state.last, state.frame, state.counts, state.totals) =
        (Some(now), state.frame + 1, counts, totals);
    crate::insight::frame::note(anatomy(&row));
    if path().is_some() {
        ROWS.lock().unwrap_or_else(|e| e.into_inner()).push(row);
    }
}

/// A row as the insight's frame (`crate::insight::frame`), its fields named as
/// the columns are.
fn anatomy(row: &Row) -> crate::insight::frame::Frame {
    let ms = |us: u64| us as f64 / 1e3;
    let mb = |bytes: u64| bytes as f64 / 1e6;
    let (c, t) = (&row.counts, &row.totals.since_start);
    crate::insight::frame::Frame {
        frame: row.frame,
        t_s: row.at,
        frame_ms: row.frame_ms,
        card_idle_ms: ms(c.card_clock_us[0]),
        submit_busy_ms: ms(t[SUBMIT_BUSY_US]),
        submit_for_lists_ms: ms(t[SUBMIT_FOR_LISTS_US]),
        submit_for_waits_ms: ms(t[SUBMIT_FOR_WAITS_US]),
        prepare_ms: ms(c.submission_us[0]),
        copy_ms: ms(c.preparing[0]),
        copy_mb: mb(c.preparing[1]),
        texture_ms: ms(c.preparing[2]),
        texture_mb: mb(c.preparing[3]),
        card_wait_ms: ms(c.submission_us[1]),
        back_ms: ms(c.copy_back[0]),
        back_mb: mb(c.copy_back[1]),
        translate_ms: ms(t[TRANSLATE_US]),
        pipeline_wait_ms: ms(t[PIPELINE_WAIT_US]),
        texture_pass_ms: ms(t[TEXTURE_PASS_US]),
        present_wait_ms: ms(t[PRESENT_WAIT_US]),
        room_wait_ms: ms(t[ROOM_WAIT_US]),
        drain_wait_ms: ms(t[DRAIN_WAIT_US]),
        frame_wait_ms: ms(t[FRAME_WAIT_US]),
        page_map_ms: ms(t[PAGE_MAP_US]),
        page_map_pages: t[PAGE_MAP_PAGES] as f64,
        guard_faults: t[GUARD_FAULTS] as f64,
        guard_fault_ms: ms(t[GUARD_FAULT_US]),
        dstorage_mb: mb(t[DSTORAGE_BYTES]),
        dstorage_ms: ms(t[DSTORAGE_US]),
        draws: row.totals.drawn as f64,
        dropped: c.dropped as f64,
        pipelines_waiting: row.waiting as f64,
    }
}

/// The frame-rate line took its counts back to 0: the next row counts from 0.
pub(crate) fn line_taken() {
    if !on() {
        return;
    }
    if let Some(state) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        state.counts = Counts::default();
    }
}

/// The columns, in the order [`line`] writes them.
const HEADER: &str = "frame,t_s,frame_ms,prepare_ms,card_wait_ms,copy_ms,copy_mb,texture_ms,texture_mb,\
back_ms,back_mb,card_idle_ms,card_idle_while_we_worked_ms,stood_for_card_ms,frame_wait_ms,present_wait_ms,\
page_map_ms,page_map_pages,draws,dropped,pipelines_made,pipelines_loaded,pipelines_waiting,\
private_mb,vram_used_mb,vram_budget_mb,shared_used_mb,\
submit_busy_ms,submit_for_lists_ms,submit_for_waits_ms,room_wait_ms,drain_wait_ms,translate_ms,pipeline_wait_ms,\
texture_pass_ms,guard_faults,guard_fault_ms,dstorage_mb,dstorage_ms,steered";

/// Memory sampled once a second for the rows written then: the process's
/// private bytes, and the card's own memory in use and its budget, and the
/// PC's memory shared with the card in use (bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Memory {
    private: u64,
    vram_used: u64,
    vram_budget: u64,
    shared_used: u64,
}

/// One row as a CSV line.
fn line(row: &Row, memory: &Memory) -> String {
    let ms = |us: u64| us as f64 / 1e3;
    let mb = |bytes: u64| bytes as f64 / 1e6;
    let (c, t) = (&row.counts, &row.totals);
    let s = &t.since_start;
    format!(
        "{},{:.3},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{},{},{},{},{},{},{},{},{},{},\
         {:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{},{:.2},{:.2},{:.2},{}",
        row.frame,
        row.at,
        row.frame_ms,
        ms(c.submission_us[0]),
        ms(c.submission_us[1]),
        ms(c.preparing[0]),
        mb(c.preparing[1]),
        ms(c.preparing[2]),
        mb(c.preparing[3]),
        ms(c.copy_back[0]),
        mb(c.copy_back[1]),
        ms(c.card_clock_us[0]),
        ms(c.card_clock_us[1]),
        ms(c.card_clock_us[2]),
        ms(t.since_start[FRAME_WAIT_US]),
        ms(t.since_start[PRESENT_WAIT_US]),
        ms(t.since_start[PAGE_MAP_US]),
        t.since_start[PAGE_MAP_PAGES],
        t.drawn,
        c.dropped,
        t.made,
        t.loaded,
        row.waiting,
        memory.private >> 20,
        memory.vram_used >> 20,
        memory.vram_budget >> 20,
        memory.shared_used >> 20,
        ms(s[SUBMIT_BUSY_US]),
        ms(s[SUBMIT_FOR_LISTS_US]),
        ms(s[SUBMIT_FOR_WAITS_US]),
        ms(s[ROOM_WAIT_US]),
        ms(s[DRAIN_WAIT_US]),
        ms(s[TRANSLATE_US]),
        ms(s[PIPELINE_WAIT_US]),
        ms(s[TEXTURE_PASS_US]),
        s[GUARD_FAULTS],
        ms(s[GUARD_FAULT_US]),
        mb(s[DSTORAGE_BYTES]),
        ms(s[DSTORAGE_US]),
        u8::from(row.steered),
    )
}

/// The process's private bytes and the card's memory, now.
fn memory() -> Memory {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    let card = crate::host::host()
        .and_then(|h| h.video_memory())
        .unwrap_or_default();
    Memory {
        private: c.PagefileUsage as u64,
        vram_used: card[1],
        vram_budget: card[0],
        shared_used: card[3],
    }
}

/// The lines at the top of the file: what was measured, with which switches.
fn preamble() -> String {
    let mut switches: Vec<String> = std::env::vars()
        .filter(|(k, _)| k.starts_with("VICTORY_") && k != "VICTORY_FRAMES_CSV")
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    switches.sort();
    format!(
        "# VIctory frames: one line per presented frame; times in ms, sizes in MB (private and card memory: MiB, \
         sampled once a second)\n# victory-gpu {}\n# switches: {}\n{HEADER}\n",
        env!("CARGO_PKG_VERSION"),
        if switches.is_empty() {
            "none".to_owned()
        } else {
            switches.join(" ")
        }
    )
}

/// Starts the thread that writes the rows once a second.
fn start_writer() {
    let Some(path) = path() else { return };
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path);
    let mut out = match file {
        Ok(file) => std::io::BufWriter::new(file),
        Err(e) => {
            tracing::warn!(error = %e, path = %path.display(), "the frames CSV could not be made; no rows are written");
            return;
        }
    };
    tracing::info!(path = %path.display(), "frames CSV: one line per presented frame");
    let spawned = std::thread::Builder::new()
        .name("victory-frames".into())
        .spawn(move || {
            let _ = out.write_all(preamble().as_bytes());
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let rows = std::mem::take(&mut *ROWS.lock().unwrap_or_else(|e| e.into_inner()));
                if rows.is_empty() {
                    continue;
                }
                let memory = memory();
                for row in &rows {
                    let _ = writeln!(out, "{}", line(row, &memory));
                }
                if out.flush().is_err() {
                    tracing::warn!("the frames CSV could not be written; no more rows");
                    return;
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "no thread for the frames CSV");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_taken_back_to_zero_count_from_zero() {
        let before = Counts {
            submission_us: [500, 40],
            dropped: 7,
            ..Counts::default()
        };
        let now = Counts {
            submission_us: [900, 30],
            dropped: 9,
            ..Counts::default()
        };
        let d = now.since(&before);
        assert_eq!(d.submission_us, [400, 0]);
        assert_eq!(d.dropped, 2);
    }

    #[test]
    fn a_row_has_a_value_for_every_column() {
        let row = Row {
            frame: 3,
            at: 1.5,
            frame_ms: 33.3,
            counts: Counts {
                submission_us: [48_000, 1_000],
                preparing: [10_000, 5_000_000, 2_000, 1_000_000],
                copy_back: [4_000, 16_000_000],
                card_clock_us: [3_000, 1_000, 500],
                dropped: 2,
            },
            totals: Totals {
                drawn: 3_000,
                made: 1,
                loaded: 4,
                since_start: [
                    12_000, 2_000, 45_000, 238, 30_000, 7_000, 1_500, 250, 0, 90_000, 4_000, 6_000,
                    270, 1_350, 8_000_000, 11_000,
                ],
            },
            waiting: 5,
            steered: true,
        };
        let memory = Memory {
            private: 40 << 30,
            vram_used: 12 << 30,
            vram_budget: 15 << 30,
            shared_used: 1 << 30,
        };
        let text = line(&row, &memory);
        assert_eq!(text.split(',').count(), HEADER.split(',').count());
        assert!(text.starts_with("3,1.500,33.30,48.00,1.00,10.00,5.00,2.00,1.00,4.00,16.00,3.00,1.00,0.50,12.00,2.00,45.00,238,3000,2,1,4,5,"));
        assert!(text.contains(",40960,12288,15360,1024,"));
        assert!(
            text.ends_with(",1024,30.00,7.00,1.50,0.25,0.00,90.00,4.00,6.00,270,1.35,8.00,11.00,1"),
            "{text}"
        );
        // The insight's frame has the same values under the columns' names.
        let frame = anatomy(&row);
        let header: Vec<&str> = HEADER.split(',').collect();
        let values: Vec<&str> = text.split(',').collect();
        for (name, value) in frame.fields() {
            if let Some(at) = header.iter().position(|h| *h == name) {
                let column: f64 = values[at].parse().unwrap();
                assert!(
                    (column - value).abs() < 0.01,
                    "{name}: {column} in the row, {value} in the frame"
                );
            }
        }
        assert!((frame.card_busy_ms() - 30.3).abs() < 1e-9);
    }

    /// A stretch going on when a row ends counts up to then in that row and
    /// the rest in the next; whichever of the two comes first, nothing twice.
    #[test]
    fn a_stretch_is_split_where_a_row_ends() {
        let (going, into) = (AtomicU64::new(0), AtomicU64::new(0));
        cut(&going, &into, 50);
        end(&going, &into, 60);
        assert_eq!(into.load(Ordering::Relaxed), 0, "nothing going on");
        going.store(100, Ordering::Relaxed);
        cut(&going, &into, 150);
        assert_eq!(into.load(Ordering::Relaxed), 50);
        cut(&going, &into, 160);
        assert_eq!(into.load(Ordering::Relaxed), 60);
        end(&going, &into, 175);
        assert_eq!(into.load(Ordering::Relaxed), 75);
        cut(&going, &into, 200);
        end(&going, &into, 210);
        assert_eq!(into.load(Ordering::Relaxed), 75, "it had ended");
    }

    /// A timed piece counts its microseconds (and itself) only when noted.
    #[test]
    fn a_timed_piece_counts_only_while_rows_are_noted() {
        assert!(
            Timed::begin_if(false, TEXTURE_PASS_US, Some(GUARD_FAULTS))
                .0
                .is_none()
        );
        let before = SINCE_START[TEXTURE_PASS_US].load(Ordering::Relaxed);
        {
            let _timed = Timed::begin_if(true, TEXTURE_PASS_US, None);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(SINCE_START[TEXTURE_PASS_US].load(Ordering::Relaxed) - before >= 2_000);
    }
}
