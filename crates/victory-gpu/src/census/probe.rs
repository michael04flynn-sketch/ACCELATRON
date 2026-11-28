//! The census's probe of the CPU's reads (`VICTORY_MEMORY_CENSUS=1`): what
//! nothing else sees, whether the title's CPU reads a block the card writes.
//!
//! A few pages of 4 KiB at a time ([`ROUND`], at most [`SLOTS`]) of the
//! blocks the card writes (then of those it reads; `super::candidates`) are
//! made no-access, a round of [`ROUND_FRAMES`] frames long (a second at
//! most), by a thread of ours ([`run`]), and given their protection back
//! when the round ends. A fault on such a page is taken first of all by the guards'
//! handler (`crate::watch::install`, [`fault`]): the page gets its protection
//! back (read-only if the guards hold it so, as they left it), and the access
//! is made again, so it goes on with the right bytes; a write to a guarded
//! page then faults into the guards as it would have. Whose the access was
//! is told by the faulting code's address: in the title's images
//! (`super::title_code`) a CPU read or write of the title's, with that
//! address; else ours (our copies and landings, the driver, the system),
//! counted, and the page probed again at the next frame (at most [`REARMS`]
//! times a round), since our own copies touch the blocks the card writes
//! every frame. A page no one touched until its round ends was not read by
//! the title's CPU in that time; how long each page was armed is counted,
//! so the share of the time the probe saw is known.
//!
//! What must never fail:
//! - Our own reads and writes of title memory take faults
//!   (`crate::safecopy`, on by default): a probed page is opened for them like
//!   for the title's. Where they go through the kernel instead
//!   (`VICTORY_SAFE_COPY=0`), which would read such a page as not there, the
//!   probe is off ([`may_probe`]).
//! - The kernel's accesses do not fault into any handler: the runtime tells
//!   of the file reads and DirectStorage writes it serves and of the title's
//!   file writes (`crate::watch::kernel_writing`, `kernel_will_write`,
//!   `kernel_reading`, `title_memory_written`): probed pages there are opened
//!   first, and the pages never probed again ([`kernel`]; once that list is
//!   full, no page at all). Not told, and so a risk: kernel reads the title
//!   makes through other calls (`fwrite`'s own `WriteFile` inside the CRT,
//!   sockets) of a page probed just then fail as if the page were not there.
//! - The guards (renderer port 6) and the journal (port 7): a page is armed
//!   with the guards' lock held alone and no change of mapping under way
//!   (`crate::watch::probe_hold`), not where the kernel writes or the runtime
//!   unmaps; every change of protection the guards make is told first
//!   ([`protecting`]), and the probe of a page in it ends there, its
//!   protection back as the guards left it, so what the guards find is what
//!   they expect. Changes of mapping and frees end the probes in them
//!   ([`forget`]). The probe itself takes no lock in the handler: a slot's
//!   state is taken by one thread at a time ([`Slot::state`]), and who finds it
//!   taken waits for one change of protection.
//! - Only title buffers the title has not released (and windows of
//!   write-combined memory) are probed, and only pages wholly inside them:
//!   no stack, no CPU data beside them.
//! - Not seen: a read through another view of the same physical page (the
//!   probe is of one address), nor what the title's own `VirtualQuery` makes
//!   of a probed page (no access, for the moment).
//!
//! What it costs: off, one load and a branch in the guards' fault handler and
//! where the guards change protection. On: per round 16 changes of
//! protection to arm and as many to end, a look at 32 slots per fault of the
//! guards' and per change of protection of theirs, and per probed page that
//! is touched one fault (a few microseconds) and one change of protection;
//! each change of protection takes the kernel's address-space lock, which the
//! runtime's mapping calls take as well. Arming holds the guards' lock alone
//! for its changes of protection (some 16, tens of microseconds): faults of
//! the title's wait for it meanwhile. The probe's own faults are not counted
//! as the guards' (`crate::frames::fault`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_GUARD,
    PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, VirtualProtect, VirtualQuery,
};

use super::Key;

/// The unit probed: the kernel's page.
pub(crate) const PAGE: usize = 4096;
/// Pages probed at once at most.
const SLOTS: usize = 32;
/// Pages a round arms (the rest of [`SLOTS`] is room while ended ones wait to
/// be reaped).
const ROUND: usize = 16;
/// Frames a round lasts, and how long at most (a loading screen presents
/// no frames).
const ROUND_FRAMES: u64 = 8;
const ROUND_MOST: std::time::Duration = std::time::Duration::from_secs(1);
/// Times a page whose probe our own access ended is probed again in a round.
const REARMS: u32 = 8;
/// How often the probe's thread looks.
const TICK: std::time::Duration = std::time::Duration::from_millis(4);

/// A slot's states ([`Slot::state`]).
mod state {
    pub(super) const EMPTY: u8 = 0;
    /// Taken by one thread: being armed, ended or reaped.
    pub(super) const BUSY: u8 = 1;
    pub(super) const ARMED: u8 = 2;
    /// Ended, its protection given back; to be reaped.
    pub(super) const ENDED: u8 = 3;
}

/// How a probe ended ([`Ended::how`]); see `super::Probed`.
pub(crate) mod how {
    pub(crate) const READ: u8 = 1;
    pub(crate) const WRITE: u8 = 2;
    pub(crate) const OURS: u8 = 3;
    pub(crate) const GUARDS: u8 = 4;
    pub(crate) const KERNEL: u8 = 5;
    pub(crate) const MAPPING: u8 = 6;
    pub(crate) const UNTOUCHED: u8 = 7;
    pub(crate) const LOST: u8 = 8;
}

/// One probed page.
struct Slot {
    /// [`state`]: who changes the rest holds it [`state::BUSY`].
    state: AtomicU8,
    /// The page's address (0: none).
    page: AtomicUsize,
    /// Its protection before the probe.
    old: AtomicU32,
    /// The block it was armed for.
    at: AtomicU64,
    len: AtomicU64,
    /// When it was armed and ended (`now_ns`).
    armed: AtomicU64,
    ended: AtomicU64,
    how: AtomicU8,
    /// The faulting code's address.
    code: AtomicUsize,
    rearms: AtomicU32,
}

impl Slot {
    const fn new() -> Slot {
        Slot {
            state: AtomicU8::new(state::EMPTY),
            page: AtomicUsize::new(0),
            old: AtomicU32::new(0),
            at: AtomicU64::new(0),
            len: AtomicU64::new(0),
            armed: AtomicU64::new(0),
            ended: AtomicU64::new(0),
            how: AtomicU8::new(0),
            code: AtomicUsize::new(0),
            rearms: AtomicU32::new(0),
        }
    }
}

static SLOT: [Slot; SLOTS] = [const { Slot::new() }; SLOTS];

/// Slots being armed or armed: while none are, the handler looks no further.
static LIVE: AtomicUsize = AtomicUsize::new(0);
/// Whether a page was ever probed: until then the handler asks nothing more.
static EVER: AtomicBool = AtomicBool::new(false);

/// Pages given their protection back lately: a fault raised on one before
/// that, whose handler finds no probe any more, is made again (if the page
/// allows it now).
static RECENT: [AtomicUsize; 64] = [const { AtomicUsize::new(0) }; 64];
static RECENT_NEXT: AtomicUsize = AtomicUsize::new(0);

fn now_ns() -> u64 {
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
}

/// A probe that ended, for the window (`super::window`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ended {
    pub(crate) key: Key,
    pub(crate) page: usize,
    pub(crate) how: u8,
    pub(crate) code: usize,
    /// How long it was armed.
    pub(crate) armed_ns: u64,
}

/// Since the start: rounds begun, pages armed, refused (their protection was
/// not ours to change, or they could not be had: probed already, no slot,
/// no hold), and left out as the kernel's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stats {
    pub(crate) rounds: u64,
    pub(crate) armed: u64,
    pub(crate) refused: u64,
    pub(crate) skipped: u64,
}

static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const ROUNDS: usize = 0;
const ARMS: usize = 1;
const REFUSED: usize = 2;
const SKIPPED: usize = 3;

pub(crate) fn stats() -> Stats {
    let get = |i: usize| STATS[i].load(Ordering::Relaxed);
    Stats {
        rounds: get(ROUNDS),
        armed: get(ARMS),
        refused: get(REFUSED),
        skipped: get(SKIPPED),
    }
}

/// Ended probes reaped, until the window takes them ([`drain`]).
static REAPED: Mutex<Vec<Ended>> = Mutex::new(Vec::new());
const REAPED_MOST: usize = 1 << 14;

/// Pages the kernel writes or reads for the title ([`kernel`]): never probed.
/// First page and past the last, by first page.
static KERNEL: Mutex<std::collections::BTreeMap<usize, usize>> =
    Mutex::new(std::collections::BTreeMap::new());
const KERNEL_MOST: usize = 1 << 16;
/// [`KERNEL`] had no room for one more: no page is probed any more (one the
/// kernel reads or writes might be among them).
static KERNEL_FULL: AtomicBool = AtomicBool::new(false);

fn wait() {
    for _ in 0..64 {
        std::hint::spin_loop();
    }
    std::thread::yield_now();
}

/// Whether probes are made: the census's probe mode, with our own copies of
/// title memory taking faults (`crate::safecopy`).
pub(crate) fn wanted() -> bool {
    super::mode() >= 2 && crate::safecopy::on()
}

/// Whether a probe may be armed now.
#[inline]
pub(crate) fn live() -> bool {
    LIVE.load(Ordering::Acquire) != 0
}

/// The guards' handler, first of all: an access of `kind` (0 read, 1 write,
/// 8 execute) by the code at `code` faulted at `at`. Whether it was a probed
/// page's, given its protection back, so the access is to be made again.
#[inline]
pub(crate) fn fault(kind: usize, at: usize, code: usize) -> bool {
    if !EVER.load(Ordering::Relaxed) {
        return false;
    }
    fault_slow(kind, at, code)
}

fn fault_slow(kind: usize, at: usize, code: usize) -> bool {
    let page = at & !(PAGE - 1);
    if LIVE.load(Ordering::Acquire) != 0 {
        for slot in &SLOT {
            if slot.page.load(Ordering::Acquire) != page {
                continue;
            }
            loop {
                match slot.state.load(Ordering::Acquire) {
                    state::ARMED => {
                        if slot
                            .state
                            .compare_exchange(
                                state::ARMED,
                                state::BUSY,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_err()
                        {
                            continue;
                        }
                        if slot.page.load(Ordering::Acquire) != page {
                            // Armed again for another page meanwhile: as it was.
                            slot.state.store(state::ARMED, Ordering::Release);
                            break;
                        }
                        let how = if !super::is_title_code(code) {
                            how::OURS
                        } else if kind == 1 {
                            how::WRITE
                        } else {
                            how::READ
                        };
                        end(slot, how, code, false);
                        return true;
                    }
                    state::BUSY => wait(),
                    _ => break,
                }
            }
        }
    }
    // Given back by another thread after this fault was raised.
    RECENT.iter().any(|r| r.load(Ordering::Acquire) == page) && permits(page, kind)
}

/// Whether the page at `page` lets an access of `kind` be made now.
fn permits(page: usize, kind: usize) -> bool {
    let Some(info) = query(page) else {
        return false;
    };
    if info.State != MEM_COMMIT || info.Protect & PAGE_GUARD != 0 {
        return false;
    }
    let p = info.Protect & 0xff;
    match kind {
        1 => matches!(p, PAGE_READWRITE | PAGE_EXECUTE_READWRITE),
        _ => matches!(
            p,
            PAGE_READONLY | PAGE_READWRITE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE
        ),
    }
}

fn query(at: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    (n != 0).then_some(info)
}

/// Whether the page is still no-access by our hand: committed, no access.
fn still_ours(page: usize) -> bool {
    query(page).is_some_and(|info| info.State == MEM_COMMIT && info.Protect == PAGE_NOACCESS)
}

/// Ends the probe of `slot`, which this thread holds [`state::BUSY`]: its
/// protection back (unless `ask` finds it is not ours any more: then lost),
/// and noted as ended `how`.
fn end(slot: &Slot, how: u8, code: usize, ask: bool) {
    let page = slot.page.load(Ordering::Acquire);
    let old = slot.old.load(Ordering::Acquire);
    let how = if ask && !still_ours(page) {
        how::LOST
    } else {
        let mut was = 0;
        // SAFETY: a page we made no-access; it gets what it had.
        unsafe { VirtualProtect(page as *const _, PAGE, old, &mut was) };
        how
    };
    let at = RECENT_NEXT.fetch_add(1, Ordering::Relaxed) % RECENT.len();
    RECENT[at].store(page, Ordering::Release);
    slot.how.store(how, Ordering::Relaxed);
    slot.code.store(code, Ordering::Relaxed);
    slot.ended.store(now_ns(), Ordering::Relaxed);
    slot.state.store(state::ENDED, Ordering::Release);
    LIVE.fetch_sub(1, Ordering::AcqRel);
}

/// Ends the probes of pages in `[from, to)` as `how`, waiting for any being
/// armed or ended there.
fn end_in(from: usize, to: usize, how: u8) {
    for slot in &SLOT {
        loop {
            let page = slot.page.load(Ordering::Acquire);
            if page == 0 || page + PAGE <= from || page >= to {
                break;
            }
            match slot.state.load(Ordering::Acquire) {
                state::ARMED => {
                    if slot
                        .state
                        .compare_exchange(
                            state::ARMED,
                            state::BUSY,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        if slot.page.load(Ordering::Acquire) == page {
                            end(slot, how, 0, true);
                        } else {
                            slot.state.store(state::ARMED, Ordering::Release);
                            continue;
                        }
                    }
                }
                state::BUSY => wait(),
                _ => break,
            }
        }
    }
}

/// The guards are about to change the protection of blocks `[first, last)`
/// of `bytes` each: the probes there end first, their pages as the guards
/// left them, so that the guards find what they expect.
#[inline]
pub(crate) fn protecting(first: usize, last: usize, bytes: usize) {
    if !live() {
        return;
    }
    end_in(
        first.saturating_mul(bytes),
        last.saturating_mul(bytes),
        how::GUARDS,
    );
}

/// The title's mapping of `[at, at + len)` changes, or it frees it: the
/// probes there end (their protection back while the pages are there).
#[inline]
pub(crate) fn forget(at: usize, len: usize) {
    if !live() {
        return;
    }
    end_in(at, at.saturating_add(len), how::MAPPING);
}

/// The kernel is about to write (or read) `[at, at + len)` for the title,
/// which does not fault into any handler: the probes there end, and the
/// pages are never probed again.
pub(crate) fn kernel(at: usize, len: usize) {
    if !wanted() || len == 0 {
        return;
    }
    let (first, last) = (
        at & !(PAGE - 1),
        at.saturating_add(len).div_ceil(PAGE) * PAGE,
    );
    {
        let mut k = KERNEL.lock().unwrap_or_else(|e| e.into_inner());
        let (mut from, mut to) = (first, last);
        // Joined with those it touches.
        let touching: Vec<(usize, usize)> = k
            .range(..=last)
            .rev()
            .take_while(|(_, end)| **end >= first)
            .map(|(&s, &e)| (s, e))
            .collect();
        for (s, e) in touching {
            from = from.min(s);
            to = to.max(e);
            k.remove(&s);
        }
        if k.len() < KERNEL_MOST {
            k.insert(from, to);
        } else {
            KERNEL_FULL.store(true, Ordering::SeqCst);
        }
    }
    // (Either the arming finds the pages the kernel's, or this finds its slot.)
    std::sync::atomic::fence(Ordering::SeqCst);
    if live() {
        end_in(first, last, how::KERNEL);
    }
}

/// Whether the page at `page` is one the kernel writes or reads ([`kernel`]).
fn kernel_page(page: usize) -> bool {
    let k = KERNEL.lock().unwrap_or_else(|e| e.into_inner());
    k.range(..=page)
        .next_back()
        .is_some_and(|(_, &end)| page < end)
}

/// Why a page was not armed ([`arm`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The kernel writes it now, or the runtime is unmapping it.
    Busy,
    /// It is probed already.
    Twice,
    /// No slot is free.
    Full,
    /// The kernel writes or reads it for the title.
    Kernel,
    /// Its protection is not ours to change (not read-write or read-only by
    /// the guards' hand, or the kernel refused: memory in place).
    Protection,
}

/// Makes `page` no-access for the block `key`, with `hold` held (the guards
/// alone, no change of mapping).
pub(crate) fn arm(
    hold: &crate::watch::ProbeHold,
    key: Key,
    page: usize,
    rearms: u32,
) -> Result<(), Refused> {
    if hold.busy(page) {
        return Err(Refused::Busy);
    }
    if SLOT.iter().any(|s| {
        s.page.load(Ordering::Acquire) == page && s.state.load(Ordering::Acquire) != state::EMPTY
    }) {
        return Err(Refused::Twice);
    }
    let Some(slot) = SLOT.iter().find(|s| {
        s.state
            .compare_exchange(
                state::EMPTY,
                state::BUSY,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_ok()
    }) else {
        return Err(Refused::Full);
    };
    EVER.store(true, Ordering::SeqCst);
    LIVE.fetch_add(1, Ordering::SeqCst);
    slot.page.store(page, Ordering::SeqCst);
    // (Either [`kernel`] finds this slot, or this finds its pages.)
    std::sync::atomic::fence(Ordering::SeqCst);
    let release = |why: Refused| {
        slot.page.store(0, Ordering::Release);
        slot.state.store(state::EMPTY, Ordering::Release);
        LIVE.fetch_sub(1, Ordering::AcqRel);
        Err(why)
    };
    if KERNEL_FULL.load(Ordering::SeqCst) || kernel_page(page) {
        return release(Refused::Kernel);
    }
    crate::watch::install();
    let mut old = 0;
    // SAFETY: a page of title memory, wholly inside a title buffer; only its
    // protection changes, and it gets it back.
    let done = unsafe { VirtualProtect(page as *const _, PAGE, PAGE_NOACCESS, &mut old) } != 0;
    if !done || !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
        if done {
            // SAFETY: as above.
            unsafe { VirtualProtect(page as *const _, PAGE, old, &mut old) };
        }
        return release(Refused::Protection);
    }
    slot.old.store(old, Ordering::Release);
    slot.at.store(key.0, Ordering::Relaxed);
    slot.len.store(key.1, Ordering::Relaxed);
    slot.armed.store(now_ns(), Ordering::Relaxed);
    slot.rearms.store(rearms, Ordering::Relaxed);
    slot.how.store(0, Ordering::Relaxed);
    slot.code.store(0, Ordering::Relaxed);
    slot.state.store(state::ARMED, Ordering::Release);
    STATS[ARMS].fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Takes the ended probes out of their slots: into [`REAPED`], and those our
/// own access ended into `again` (to be armed again) while `round` is on.
fn reap(again: Option<&mut Vec<(Key, usize, u32)>>) {
    let mut again = again;
    let mut out = Vec::new();
    for slot in &SLOT {
        if slot
            .state
            .compare_exchange(
                state::ENDED,
                state::BUSY,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_err()
        {
            continue;
        }
        let end = Ended {
            key: (
                slot.at.load(Ordering::Relaxed),
                slot.len.load(Ordering::Relaxed),
            ),
            page: slot.page.load(Ordering::Acquire),
            how: slot.how.load(Ordering::Relaxed),
            code: slot.code.load(Ordering::Relaxed),
            armed_ns: slot
                .ended
                .load(Ordering::Relaxed)
                .saturating_sub(slot.armed.load(Ordering::Relaxed)),
        };
        let rearms = slot.rearms.load(Ordering::Relaxed);
        slot.page.store(0, Ordering::Release);
        slot.state.store(state::EMPTY, Ordering::Release);
        if let Some(again) = again.as_deref_mut()
            && matches!(end.how, how::OURS | how::GUARDS)
            && rearms < REARMS
        {
            again.push((end.key, end.page, rearms + 1));
        }
        out.push(end);
    }
    if !out.is_empty() {
        let mut reaped = REAPED.lock().unwrap_or_else(|e| e.into_inner());
        let room = REAPED_MOST.saturating_sub(reaped.len());
        reaped.extend(out.into_iter().take(room));
    }
}

/// Ends every probe armed: untouched, unless its page is not ours any more.
fn end_round() {
    for slot in &SLOT {
        loop {
            match slot.state.load(Ordering::Acquire) {
                state::ARMED => {
                    if slot
                        .state
                        .compare_exchange(
                            state::ARMED,
                            state::BUSY,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        end(slot, how::UNTOUCHED, 0, true);
                        break;
                    }
                }
                state::BUSY => wait(),
                _ => break,
            }
        }
    }
}

/// The probes that ended since the last call (for `super::window`).
pub(crate) fn drain() -> Vec<Ended> {
    reap(None);
    std::mem::take(&mut *REAPED.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The blocks to probe, most wanted first (`super::candidates`), and how
/// many times each was probed so far (which page is next).
struct Candidates {
    keys: Vec<Key>,
    /// Of them, the windows (the rest are title buffers).
    windows: std::collections::BTreeSet<Key>,
    next: usize,
    times: std::collections::BTreeMap<Key, u32>,
}

static CANDIDATES: Mutex<Candidates> = Mutex::new(Candidates {
    keys: Vec::new(),
    windows: std::collections::BTreeSet::new(),
    next: 0,
    times: std::collections::BTreeMap::new(),
});

/// The window's blocks to probe from now on, and whether each is a window.
pub(crate) fn candidates(keys: Vec<(Key, bool)>) {
    let mut c = CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
    c.windows = keys.iter().filter(|k| k.1).map(|k| k.0).collect();
    c.keys = keys.into_iter().map(|k| k.0).collect();
    c.next = 0;
    let keys = c.keys.clone();
    c.times.retain(|k, _| keys.contains(k));
}

/// Whether the block `key` is still what it was when it became a
/// candidate: a window, or a title buffer the title has not released (its
/// memory may hold anything since, a stack too).
fn alive(key: Key) -> bool {
    CANDIDATES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .windows
        .contains(&key)
        || crate::shadow::peek(key.0, key.1).is_some_and(|s| s.span() == key)
}

/// The next round's pages: [`ROUND`] blocks in turn, a page of each, each
/// time another one ([`page_of`]).
fn next_round() -> Vec<(Key, usize)> {
    let mut c = CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    let n = c.keys.len();
    for _ in 0..n.min(ROUND) {
        let key = c.keys[c.next % n];
        c.next += 1;
        let time = c.times.entry(key).or_insert(0);
        let k = *time;
        *time += 1;
        if let Some(page) = page_of(key, k) {
            out.push((key, page));
        }
    }
    out
}

/// The `k`-th page probed of the block `(start, len)`: of its pages wholly
/// inside it, spread over it.
pub(crate) fn page_of((start, len): Key, k: u32) -> Option<usize> {
    let first = (start as usize).div_ceil(PAGE) * PAGE;
    let end = (start as usize).saturating_add(len as usize) / PAGE * PAGE;
    let pages = end.saturating_sub(first) / PAGE;
    if pages == 0 {
        return None;
    }
    Some(first + (k as usize * 7919 + (start as usize >> 12)) % pages * PAGE)
}

/// Whether a block of `path` (`super::path` bits) may be probed: a title
/// buffer, or a window of write-combined memory (what the CPU only writes:
/// no stack, no CPU data), with a page wholly inside it; not in place nor a
/// mapped window (the card's memory); and the probe wanted.
pub(crate) fn may_probe(key: Key, path: u16) -> bool {
    use super::path as p;
    wanted()
        && path & (p::IN_PLACE | p::MAPPED) == 0
        && (path & p::WINDOW == 0 || path & p::WRITE_COMBINED != 0)
        && page_of(key, 0).is_some()
}

/// Starts the probe's thread, once.
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !wanted() {
        return;
    }
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("victory census probe".to_owned())
            .spawn(run);
    });
}

/// The probe's thread: a round every [`ROUND_FRAMES`] frames (or
/// [`ROUND_MOST`]); between, what our own accesses ended is armed again at
/// the next frame.
fn run() {
    let mut todo: Vec<(Key, usize, u32)> = Vec::new();
    let (mut began, mut began_at) = (0u64, None::<std::time::Instant>);
    let mut last = u64::MAX;
    // Whether the last try found the guards or a mapping busy.
    let mut again = false;
    loop {
        std::thread::sleep(TICK);
        reap(Some(&mut todo));
        let frame = crate::frame::current();
        let over = frame.saturating_sub(began) >= ROUND_FRAMES
            || began_at.is_none_or(|at| at.elapsed() >= ROUND_MOST);
        if over {
            end_round();
            reap(None);
            todo = next_round()
                .into_iter()
                .map(|(key, page)| (key, page, 0))
                .collect();
            (began, began_at) = (frame, Some(std::time::Instant::now()));
            if !todo.is_empty() {
                STATS[ROUNDS].fetch_add(1, Ordering::Relaxed);
            }
        } else if frame == last && !again {
            // What our accesses ended is armed again at the next frame.
            continue;
        }
        last = frame;
        // (Asked without the hold: the buffers' lock is not taken under the guards'.)
        todo.retain(|(key, ..)| alive(*key));
        if todo.is_empty() {
            continue;
        }
        let Some(hold) = crate::watch::probe_hold() else {
            // The guards or a mapping are busy: at the next look.
            again = true;
            continue;
        };
        again = false;
        let mut later = Vec::new();
        for (key, page, rearms) in todo.drain(..) {
            match arm(&hold, key, page, rearms) {
                Ok(()) => {}
                Err(Refused::Busy) => later.push((key, page, rearms)),
                Err(Refused::Kernel) => {
                    STATS[SKIPPED].fetch_add(1, Ordering::Relaxed);
                }
                Err(_) => {
                    STATS[REFUSED].fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        drop(hold);
        todo = later;
    }
}

/// The code address `at` as the lines name it: the module it lies in and the
/// offset (`victory.exe+0x1234`), else the address.
pub(crate) fn code_name(at: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    // SAFETY: an address to look up and an out pointer; the count is not changed.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            at as *const u16,
            &mut module,
        )
    } != 0;
    if !found || module.is_null() {
        return format!("{at:#x}");
    }
    let mut name = [0u16; 260];
    // SAFETY: room for `name.len()` characters.
    let n = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&name[..n.min(name.len())]);
    let file = path.rsplit(['\\', '/']).next().unwrap_or("?");
    format!("{file}+{:#x}", at - module as usize)
}

#[cfg(test)]
mod tests;
