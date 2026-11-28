//! Insight, copies: which of the title's buffers the submitting thread's
//! copies are for (see `super`). Per range of title memory with a host copy
//! (its title address and bytes): what was refreshed up from title memory
//! into the copy and in how long, the refreshes that copied nothing (asked
//! and found nothing, or known to copy nothing without asking), what went on
//! to the card's side of a copy in the card's memory, what came back (fetched
//! from the card or compared, put into title memory, and the landing threads'
//! time), whether the title's CPU wrote what came back before the card wrote
//! it again, what shaders were declared to write and the title's program
//! (`Shader::label`) last declared to, how many frames of the window touched
//! it, and what kind of copy it is. On the console none of this exists: the
//! CPU and the card share the memory.
//!
//! The frame line's "copies" are the refreshes, the fills of the lists'
//! upload memory (constants and other small reads: counted in the summary
//! line, not by range) and the title's own buffer copies; "copying back" is
//! the landing; the split line's "copies in the card's memory" is what goes
//! to the card's side.
//!
//! Every hook is a thread-local borrow, a table look (the last range asked is
//! kept: a copy's refreshes and pieces come in runs) and some adds; the
//! landing and the refresh add a clock read. Each thread hands its counts
//! over when the frame number moves on ([`Local::publish`]: a `try_lock`, put
//! off to its next frame when that is contended, nothing lost), and the
//! frame meter's thread merges them every second and writes the lines every
//! 5 s ([`flush`]): a summary, then the ranges of the top 15 by bytes
//! refreshed up, by bytes copied back and by refreshes that copied nothing,
//! each once, saying which lists it is in.
//!
//! What the CPU does with what came back, as far as the tree knows it:
//! - Writes. Guarded view memory faults on the title's first write to a
//!   64 KiB block after a refresh took it (`crate::watch`, renderer port 6),
//!   write-watched memory is asked (the kernel's write watch); renderer port
//!   7 keeps the answers in the journal. Our own landing is a write to both
//!   unless it went beside the guards (`VICTORY_LAND_BESIDE`) and was noted
//!   as held (`VICTORY_LAND_TAKEN`), so "written since the landing" alone
//!   does not say who wrote. Two places tell it, and are counted here: a
//!   copy in the card's memory notes the 4 KiB pages a landing put into
//!   (`Shadow::note_landing`), and a refresh that takes such a page compares
//!   title memory with what was landed (`Shadow::take_landed`,
//!   `VICTORY_LAND_ECHO`): the same bytes (`same_mb`), or bytes the title's
//!   CPU changed in between (`changed_mb`). A page still noted when the card
//!   lands in it again (`again_mb`) was taken by no refresh in between: no
//!   write of the title's to it was found (the watch saw none, or no list
//!   read the range). `same_mb + again_mb` against `changed_mb` is the share
//!   the card wrote again with no CPU write seen.
//! - Reads: not seen at all. The guards are read-only protections: a read
//!   never faults, and nothing else in the tree sees one. Design note for
//!   counting them: right after a landing, give a few 64 KiB blocks of the
//!   top copy-back ranges no access at all (`PAGE_NOACCESS` on the title's
//!   view; at most some 16 blocks a window), and have the fault handler
//!   (`crate::watch::install`) recognise them before the guards' own work:
//!   restore the block's guard protection under the guards' lock (read-only
//!   if it was guarded, else read-write), count "read or written by the CPU
//!   before the card wrote it again", and go on. A block the next landing
//!   finds still closed was not touched by the CPU in between. What it costs
//!   and risks: one protection change at the landing and one at the fault
//!   per sampled block, under the address-space lock the runtime's mapping
//!   calls take as well (5,000 changes of protection a frame took the frame
//!   from 105 to 140 ms, `crate::land::anytime`); a read by the kernel on the
//!   title's behalf (a file read into the block, DirectStorage) fails with an
//!   access violation instead of faulting into the handler; and it reaches
//!   into the guards' state (`protected`, `clean`), which renderer port 6
//!   changes under its shared lock. Done for every landed block (some 14,000
//!   pages of 4 KiB a frame in the user's run) it is far over the budget, so
//!   it is left out here: for write-combined memory the console's own rule
//!   stands in for it (the CPU writes such memory and does not read it back).
//!   The memory census (`crate::census`, `VICTORY_MEMORY_CENSUS=1`) makes a
//!   sampled probe of that kind, a few pages at a time, as a measuring mode.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use crate::host::AddressHash;
use crate::pipeline::Shader;
use crate::shadow::Shadow;

/// A range of title memory: its first address and its bytes.
type Key = (u64, u64);

/// A range's counts, by their place in [`Rec::n`].
mod n {
    /// Refreshes done (`Shadow::update`), the bytes they copied, their
    /// nanoseconds (the threads' sum), and those that copied nothing.
    pub(super) const REFRESHES: usize = 0;
    pub(super) const UP: usize = 1;
    pub(super) const UP_NS: usize = 2;
    pub(super) const EMPTY: usize = 3;
    /// Refreshes known to copy nothing, not asked (`Shadow::nothing_new`).
    pub(super) const KNOWN: usize = 4;
    /// Bytes sent on to the card's side of a copy in the card's memory, in
    /// how many ranges.
    pub(super) const CARD: usize = 5;
    pub(super) const CARD_RANGES: usize = 6;
    /// Bytes of the pieces landed (fetched from the card, or compared with
    /// the snapshot), bytes put into title memory, pieces, and the landing
    /// threads' nanoseconds.
    pub(super) const FETCHED: usize = 7;
    pub(super) const BACK: usize = 8;
    pub(super) const PIECES: usize = 9;
    pub(super) const LAND_NS: usize = 10;
    /// Pages of 4 KiB noted as landed in, and of them those still noted
    /// from a landing before (taken by no refresh in between).
    pub(super) const NOTED: usize = 11;
    pub(super) const AGAIN: usize = 12;
    /// Bytes of landed pages a refresh took: the title's bytes as landed,
    /// and bytes the title had changed.
    pub(super) const SAME: usize = 13;
    pub(super) const CHANGED: usize = 14;
    /// Bytes shaders were declared to write, in how many declarations.
    pub(super) const DECLARED: usize = 15;
    pub(super) const DECLARATIONS: usize = 16;
    pub(super) const COUNT: usize = 17;
}

/// Counts of no range, by their place in [`Local::extra`].
mod x {
    /// Fills of the lists' upload memory from title memory, and their bytes.
    pub(super) const FILLS: usize = 0;
    pub(super) const FILL_BYTES: usize = 1;
    /// The title's buffer copies into title memory, and their bytes.
    pub(super) const COPIES: usize = 2;
    pub(super) const COPY_BYTES: usize = 3;
    /// Calls of the hooks (what they cost).
    pub(super) const EVENTS: usize = 4;
    pub(super) const COUNT: usize = 5;
}

/// What a copy is ([`Rec::kind`]): a window of title memory outside the
/// title's buffers, one in card memory the CPU maps, in the card's memory,
/// no copy but title memory in place. None of these: a title buffer's copy
/// in the PC's memory.
pub(crate) const WINDOW: u8 = 1;
pub(crate) const MAPPED: u8 = 2;
pub(crate) const CARD: u8 = 4;
pub(crate) const IN_PLACE: u8 = 8;

/// [`WINDOW`] and the others of a copy (`Shadow::insight_kind`).
pub(crate) fn kind(window: bool, mapped: bool, card: bool, in_place: bool) -> u8 {
    (u8::from(window) * WINDOW)
        | (u8::from(mapped) * MAPPED)
        | (u8::from(card) * CARD)
        | (u8::from(in_place) * IN_PLACE)
}

/// The kind as the lines say it.
fn kind_text(kind: u8) -> String {
    let mut text = String::from(match (kind & WINDOW != 0, kind & MAPPED != 0) {
        (true, true) => "mapped-window",
        (true, false) => "window",
        (false, _) => "buffer",
    });
    if kind & CARD != 0 {
        text.push_str(",card");
    }
    if kind & IN_PLACE != 0 {
        text.push_str(",in-place");
    }
    text
}

/// Frames a range is told touched in, by their number modulo this: more
/// than a window of 5 s holds below 100 fps.
const FRAME_BITS: usize = 512;

/// What a window counted of one range.
#[derive(Clone, Default)]
struct Rec {
    kind: u8,
    frames: [u64; FRAME_BITS / 64],
    n: [u64; n::COUNT],
    /// The program last declared to write it.
    writer: Option<Arc<Shader>>,
}

impl Rec {
    fn touch(&mut self, frame: u64) {
        let bit = (frame % FRAME_BITS as u64) as usize;
        self.frames[bit / 64] |= 1 << (bit % 64);
    }

    fn merge(&mut self, other: Rec) {
        self.kind |= other.kind;
        for (a, b) in self.frames.iter_mut().zip(other.frames) {
            *a |= b;
        }
        for (a, b) in self.n.iter_mut().zip(other.n) {
            *a += b;
        }
        if other.writer.is_some() {
            self.writer = other.writer;
        }
    }

    fn frames_touched(&self) -> u32 {
        self.frames.iter().map(|w| w.count_ones()).sum()
    }
}

/// A thread's counts since it last handed them over.
#[derive(Default)]
struct Local {
    index: HashMap<Key, usize, BuildHasherDefault<AddressHash>>,
    recs: Vec<(Key, Rec)>,
    /// The range asked last, and its place in `recs`.
    last: Option<(Key, usize)>,
    /// The frame the counts are of.
    frame: u64,
    extra: [u64; x::COUNT],
}

/// What a thread handed over.
struct Taken {
    recs: Vec<(Key, Rec)>,
    extra: [u64; x::COUNT],
}

/// Counts handed over, for the meter's thread ([`flush`]).
static PUBLISHED: Mutex<Vec<Taken>> = Mutex::new(Vec::new());

/// The most hand-overs [`PUBLISHED`] keeps: with no flush (nothing
/// presented) the rest are dropped, not kept without end.
const TAKEN_MOST: usize = 1 << 14;

/// Since the start: hand-overs put off for a contended lock, and dropped for
/// want of a flush.
static HELD: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);

impl Local {
    /// The frame is `frame`: the counts of an earlier one are handed over.
    fn tick(&mut self, frame: u64) {
        if frame != self.frame {
            self.publish();
            self.frame = frame;
        }
        self.extra[x::EVENTS] += 1;
    }

    /// The counts of range `key` (of `kind`, asked only for a range new to
    /// the thread), touched in `frame`.
    fn rec(&mut self, key: Key, kind: impl FnOnce() -> u8, frame: u64) -> &mut Rec {
        self.tick(frame);
        let at = match self.last {
            Some((last, at)) if last == key => at,
            _ => {
                let recs = &mut self.recs;
                let at = *self.index.entry(key).or_insert_with(|| {
                    recs.push((
                        key,
                        Rec {
                            kind: kind(),
                            ..Rec::default()
                        },
                    ));
                    recs.len() - 1
                });
                self.last = Some((key, at));
                at
            }
        };
        let rec = &mut self.recs[at].1;
        rec.touch(frame);
        rec
    }

    /// Hands the counts over, unless another thread holds the lock: then
    /// at the next frame.
    fn publish(&mut self) {
        if self.recs.is_empty() && self.extra == [0; x::COUNT] {
            return;
        }
        let mut out = match PUBLISHED.try_lock() {
            Ok(out) => out,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => {
                HELD.fetch_add(1, Ordering::Relaxed);
                return;
            }
        };
        self.publish_into(&mut out);
    }

    fn publish_into(&mut self, out: &mut Vec<Taken>) {
        let taken = Taken {
            recs: std::mem::take(&mut self.recs),
            extra: std::mem::replace(&mut self.extra, [0; x::COUNT]),
        };
        if out.len() < TAKEN_MOST {
            out.push(taken);
        } else {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        self.index.clear();
        self.last = None;
    }
}

impl Drop for Local {
    /// A thread that ends hands its last counts over.
    fn drop(&mut self) {
        if !self.recs.is_empty() || self.extra != [0; x::COUNT] {
            self.publish_into(&mut PUBLISHED.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }
}

thread_local! {
    static LOCAL: RefCell<Local> = RefCell::new(Local::default());
    /// While a stage that stores is bound (`State::bind`): its program, and
    /// whether the binding is on (kept after it, so that binding the same
    /// program again takes no count of its own).
    static WRITER: RefCell<(Option<Arc<Shader>>, bool)> = const { RefCell::new((None, false)) };
}

/// `f` with the counts of `shadow`'s range on this thread.
fn count(shadow: &Shadow, f: impl FnOnce(&mut Rec)) {
    if !super::on() {
        return;
    }
    let key = shadow.span();
    let frame = crate::frame::current();
    let _ = LOCAL.try_with(|local| {
        if let Ok(mut local) = local.try_borrow_mut() {
            f(local.rec(key, || shadow.insight_kind(), frame));
        }
    });
}

/// `f` with this thread's counts of no range.
fn count_extra(f: impl FnOnce(&mut [u64; x::COUNT])) {
    if !super::on() {
        return;
    }
    let frame = crate::frame::current();
    let _ = LOCAL.try_with(|local| {
        if let Ok(mut local) = local.try_borrow_mut() {
            local.tick(frame);
            f(&mut local.extra);
        }
    });
}

/// A refresh of `shadow` copied `copied` bytes in `took` (`Batch::update`).
pub(crate) fn refreshed(shadow: &Shadow, copied: usize, took: Duration) {
    count(shadow, |r| {
        r.n[n::REFRESHES] += 1;
        r.n[n::UP] += copied as u64;
        r.n[n::UP_NS] += took.as_nanos() as u64;
        r.n[n::EMPTY] += u64::from(copied == 0);
    });
}

/// A refresh of `shadow` was asked whether it would copy nothing, and
/// `same` says it knew so (`Shadow::nothing_new`).
pub(crate) fn known_nothing(shadow: &Shadow, same: bool) {
    if same {
        count(shadow, |r| r.n[n::KNOWN] += 1);
    }
}

/// `bytes` in `ranges` went to the card's side of `shadow` (`Host::card_before`).
pub(crate) fn sent(shadow: &Shadow, bytes: u64, ranges: usize) {
    count(shadow, |r| {
        r.n[n::CARD] += bytes;
        r.n[n::CARD_RANGES] += ranges as u64;
    });
}

/// Shaders were declared to write `len` bytes of `shadow`
/// (`HostList::defer_gpu_write`), by the program bound now if one is.
pub(crate) fn declared(shadow: &Shadow, len: usize) {
    count(shadow, |r| {
        r.n[n::DECLARED] += len as u64;
        r.n[n::DECLARATIONS] += 1;
        let _ = WRITER.try_with(|w| {
            let Ok(w) = w.try_borrow() else { return };
            if let (Some(writer), true) = &*w
                && !r
                    .writer
                    .as_ref()
                    .is_some_and(|had| Arc::ptr_eq(had, writer))
            {
                r.writer = Some(writer.clone());
            }
        });
    });
}

/// A fill of `len` bytes of a list's upload memory from title memory.
pub(crate) fn filled(len: usize) {
    count_extra(|e| {
        e[x::FILLS] += 1;
        e[x::FILL_BYTES] += len as u64;
    });
}

/// A title buffer copy of `len` bytes into title memory.
pub(crate) fn title_copied(len: usize) {
    count_extra(|e| {
        e[x::COPIES] += 1;
        e[x::COPY_BYTES] += len as u64;
    });
}

/// A landing noted `pages` pages of 4 KiB of `shadow` as landed in;
/// `again` counts those noted already (`Shadow::note_landing`).
pub(crate) fn noted(shadow: &Shadow, pages: usize, again: impl FnOnce() -> usize) {
    count(shadow, |r| {
        r.n[n::NOTED] += pages as u64;
        r.n[n::AGAIN] += again() as u64;
    });
}

/// A refresh took `bytes` of a landed page of `shadow`: `changed`, the
/// title had changed them since (`Shadow::take_landed`).
pub(crate) fn echo(shadow: &Shadow, bytes: usize, changed: bool) {
    count(shadow, |r| {
        r.n[if changed { n::CHANGED } else { n::SAME }] += bytes as u64
    });
}

/// When a piece's landing begins, if it is counted.
pub(crate) fn landing_begins() -> Option<Instant> {
    super::on().then(Instant::now)
}

/// A piece of `copy` was landed (`crate::land::piece`): `parts` of it looked
/// at, `put` bytes put into title memory, from `began` on.
pub(crate) fn landed(
    copy: *const Shadow,
    parts: &[(usize, usize)],
    put: u64,
    began: Option<Instant>,
) {
    let Some(began) = began else {
        return;
    };
    // SAFETY: null, or the copy the piece was landed through, which the
    // caller of `crate::land::piece` holds for the call.
    let Some(shadow) = (unsafe { copy.as_ref() }) else {
        return;
    };
    let took = began.elapsed();
    count(shadow, |r| {
        r.n[n::FETCHED] += parts
            .iter()
            .map(|p| p.1.saturating_sub(p.0) as u64)
            .sum::<u64>();
        r.n[n::BACK] += put;
        r.n[n::PIECES] += 1;
        r.n[n::LAND_NS] += took.as_nanos() as u64;
    });
}

/// While it lives, the declared writes of this thread are `shader`'s
/// (`State::bind`, for a stage that stores).
pub(crate) struct Writer(bool);

impl Writer {
    pub(crate) fn of(shader: &Arc<Shader>, stores: bool) -> Writer {
        // (Kept with the insight off too where `VICTORY_CARD_OWNED` names
        // its programs: `crate::shadow::owned`.)
        if !stores || !(super::on() || crate::shadow::owned_by_writers()) {
            return Writer(false);
        }
        let on = WRITER.try_with(|w| {
            let Ok(mut w) = w.try_borrow_mut() else {
                return false;
            };
            if !w.0.as_ref().is_some_and(|had| Arc::ptr_eq(had, shader)) {
                w.0 = Some(shader.clone());
            }
            w.1 = true;
            true
        });
        Writer(on.unwrap_or(false))
    }
}

/// The program whose declared writes these are now ([`Writer`]), if one is.
pub(crate) fn writer() -> Option<Arc<Shader>> {
    WRITER
        .try_with(|w| match w.try_borrow() {
            Ok(w) if w.1 => w.0.clone(),
            _ => None,
        })
        .ok()
        .flatten()
}

impl Drop for Writer {
    fn drop(&mut self) {
        if self.0 {
            let _ = WRITER.try_with(|w| {
                if let Ok(mut w) = w.try_borrow_mut() {
                    w.1 = false;
                }
            });
        }
    }
}

/// The counts merged since the window began.
#[derive(Default)]
struct Window {
    since: Option<Instant>,
    frames: f64,
    ranges: HashMap<Key, Rec, BuildHasherDefault<AddressHash>>,
    extra: [u64; x::COUNT],
}

/// The window being counted.
static OPEN: Mutex<Option<Window>> = Mutex::new(None);

/// How long a window is.
const WINDOW_LENGTH: Duration = Duration::from_millis(4_900);

/// How many ranges each of the window's lists names.
const TOP: usize = 15;

impl Window {
    fn merge(&mut self, taken: Taken) {
        for (key, rec) in taken.recs {
            self.ranges.entry(key).or_default().merge(rec);
        }
        for (a, b) in self.extra.iter_mut().zip(taken.extra) {
            *a += b;
        }
    }

    /// The window's lines: the summary, then each range of the top lists
    /// once. `held` and `dropped` are [`HELD`] and [`DROPPED`].
    fn lines(&self, held: u64, dropped: u64) -> Vec<String> {
        let frames = self.frames.max(1.0);
        let whole = self.frames.round().max(0.0) as u64;
        let mut all: Vec<(&Key, &Rec)> = self.ranges.iter().collect();
        all.sort_unstable_by_key(|(key, _)| **key);
        let total = |i: usize| all.iter().map(|(_, r)| r.n[i]).sum::<u64>();
        let top = |score: &dyn Fn(&Rec) -> u64| -> Vec<usize> {
            let mut order: Vec<usize> = (0..all.len()).filter(|&i| score(all[i].1) > 0).collect();
            // (Stable: equal scores in address order.)
            order.sort_by_key(|&i| std::cmp::Reverse(score(all[i].1)));
            order.truncate(TOP);
            order
        };
        let up = top(&|r| r.n[n::UP]);
        let back = top(&|r| r.n[n::FETCHED].max(r.n[n::BACK]));
        let noop = top(&|r| r.n[n::KNOWN] + r.n[n::EMPTY]);
        let share = |list: &[usize], i: usize| {
            let kept: u64 = list.iter().take(10).map(|&k| all[k].1.n[i]).sum();
            kept as f64 / total(i).max(1) as f64
        };
        let mb = |bytes: u64| bytes as f64 / 1e6 / frames;
        let ms = |ns: u64| ns as f64 / 1e6 / frames;
        let per = |count: u64| count as f64 / frames;
        let pages_mb = |pages: u64| mb(pages * 4096);
        let figures = |get: &dyn Fn(usize) -> u64| {
            format!(
                "up_mb={:.3} up_ms={:.3} refreshes={:.1} empty={:.1} known={:.1} card_mb={:.3} card_ranges={:.1} fetched_mb={:.3} \
                 back_mb={:.3} land_ms={:.3} pieces={:.1} noted_mb={:.3} again_mb={:.3} same_mb={:.3} changed_mb={:.3} \
                 declared_mb={:.3} declarations={:.1}",
                mb(get(n::UP)),
                ms(get(n::UP_NS)),
                per(get(n::REFRESHES)),
                per(get(n::EMPTY)),
                per(get(n::KNOWN)),
                mb(get(n::CARD)),
                per(get(n::CARD_RANGES)),
                mb(get(n::FETCHED)),
                mb(get(n::BACK)),
                ms(get(n::LAND_NS)),
                per(get(n::PIECES)),
                pages_mb(get(n::NOTED)),
                pages_mb(get(n::AGAIN)),
                mb(get(n::SAME)),
                mb(get(n::CHANGED)),
                mb(get(n::DECLARED)),
                per(get(n::DECLARATIONS)),
            )
        };
        let e = &self.extra;
        let mut lines = vec![format!(
            "insight copies: window frames={whole} ranges={} {} fills={:.1} fill_mb={:.3} title_copies={:.1} title_copy_mb={:.3} \
             top10_up={:.3} top10_back={:.3} events={:.0} held={held} dropped={dropped}",
            all.len(),
            figures(&total),
            per(e[x::FILLS]),
            mb(e[x::FILL_BYTES]),
            per(e[x::COPIES]),
            mb(e[x::COPY_BYTES]),
            share(&up, n::UP),
            share(&back, n::FETCHED),
            per(e[x::EVENTS]),
        )];
        // Each range once, with the lists it is in.
        let mut named: Vec<usize> = Vec::new();
        for &i in up.iter().chain(&back).chain(&noop) {
            if !named.contains(&i) {
                named.push(i);
            }
        }
        for i in named {
            let (&(at, len), rec) = all[i];
            let ranks: Vec<String> = [("up", &up), ("back", &back), ("noop", &noop)]
                .iter()
                .filter_map(|(name, list)| {
                    list.iter()
                        .position(|&k| k == i)
                        .map(|at| format!("{name}:{}", at + 1))
                })
                .collect();
            let writer = rec
                .writer
                .as_ref()
                .map_or(String::new(), |s| format!(" writer=\"{}\"", s.label()));
            lines.push(format!(
                "insight copies: range at={at:#x} len={len:#x} kind={} top={} frames={}/{whole} {}{writer}",
                kind_text(rec.kind),
                ranks.join(","),
                u64::from(rec.frames_touched()).min(whole.max(1)),
                figures(&|k| rec.n[k]),
            ));
        }
        lines
    }
}

/// The window's lines: `frames` frames since the last call (`super::flush`,
/// once a window of 5 s has passed; the hand-overs of the window's threads,
/// at most [`TAKEN_MOST`], are merged here).
pub(crate) fn flush(frames: f64) {
    let taken = std::mem::take(&mut *PUBLISHED.lock().unwrap_or_else(|e| e.into_inner()));
    let mut window = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    let w = window.get_or_insert_with(Window::default);
    let since = *w.since.get_or_insert_with(Instant::now);
    w.frames += frames;
    for taken in taken {
        w.merge(taken);
    }
    if since.elapsed() < WINDOW_LENGTH {
        return;
    }
    let lines = w.lines(
        HELD.load(Ordering::Relaxed),
        DROPPED.load(Ordering::Relaxed),
    );
    // The memory census's window is this one: it gets the ranges' figures.
    let census = crate::census::on().then(|| (w.census(), w.frames));
    *window = Some(Window {
        since: Some(Instant::now()),
        ..Window::default()
    });
    drop(window);
    for line in lines {
        tracing::info!("{line}");
    }
    if let Some((ranges, frames)) = census {
        crate::census::window(ranges, frames);
    }
}

impl Window {
    /// The ranges' figures as the memory census takes them.
    fn census(&self) -> Vec<crate::census::Copied> {
        self.ranges
            .iter()
            .map(|(&key, r)| crate::census::Copied {
                key,
                kind: r.kind,
                frames: r.frames_touched(),
                up: r.n[n::UP],
                refreshes: r.n[n::REFRESHES],
                known: r.n[n::KNOWN],
                card: r.n[n::CARD],
                fetched: r.n[n::FETCHED],
                back: r.n[n::BACK],
                same: r.n[n::SAME],
                changed: r.n[n::CHANGED],
                declared: r.n[n::DECLARED],
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thread's counts, made as the hooks make them.
    fn local(events: &[(Key, u8, u64, usize, u64)]) -> Local {
        let mut local = Local::default();
        for &(key, kind, frame, which, value) in events {
            local.frame = frame;
            local.rec(key, || kind, frame).n[which] += value;
        }
        local
    }

    #[test]
    fn ranges_are_counted_per_thread_and_merged_at_the_flush() {
        const A: Key = (0x9_4800_0000, 0x400_0000);
        const B: Key = (0x9_9870_0000, 0x1_0000);
        let mut one = local(&[
            (A, CARD, 7, n::UP, 100),
            (A, CARD, 7, n::UP, 50),
            (B, WINDOW, 7, n::KNOWN, 1),
        ]);
        let mut two = local(&[
            (A, CARD, 8, n::BACK, 30),
            (A, CARD, 9, n::UP, 1),
            (B, WINDOW, 9, n::KNOWN, 2),
        ]);
        // The last range is kept: a run of one copy's counts is one entry.
        assert_eq!(one.recs.len(), 2);
        let mut out = Vec::new();
        one.publish_into(&mut out);
        two.publish_into(&mut out);
        assert!(one.recs.is_empty() && one.index.is_empty() && one.last.is_none());
        let mut window = Window {
            frames: 3.0,
            ..Window::default()
        };
        for taken in out {
            window.merge(taken);
        }
        let a = &window.ranges[&A];
        assert_eq!((a.n[n::UP], a.n[n::BACK], a.kind), (151, 30, CARD));
        // Frames 7, 8 and 9, whichever thread saw them.
        assert_eq!(a.frames_touched(), 3);
        let b = &window.ranges[&B];
        assert_eq!((b.n[n::KNOWN], b.frames_touched(), b.kind), (3, 2, WINDOW));
        assert_eq!(window.extra[x::EVENTS], 6);
    }

    #[test]
    fn a_new_frame_hands_the_counts_over() {
        let mut local = local(&[((0x1000, 0x1000), 0, 5, n::UP, 1)]);
        let held = HELD.load(Ordering::Relaxed);
        local.rec((0x1000, 0x1000), || 0, 6).n[n::UP] += 1;
        assert_eq!(local.frame, 6);
        // Handed over to the meter's thread (the new frame's count alone is
        // left), or put off while another thread hands its own over.
        let up = local.recs[0].1.n[n::UP];
        assert!(
            up == 1 || (up == 2 && HELD.load(Ordering::Relaxed) > held),
            "{up}"
        );
    }

    #[test]
    fn the_lines_name_each_top_range_once_with_its_lists() {
        let mut window = Window {
            frames: 10.0,
            ..Window::default()
        };
        // Twenty ranges refreshed up, the biggest also copied back; one
        // range of no-op refreshes alone.
        for i in 0..20u64 {
            let mut rec = Rec {
                kind: CARD,
                ..Rec::default()
            };
            rec.n[n::UP] = (i + 1) * 1_000_000;
            rec.n[n::REFRESHES] = 10;
            rec.touch(i);
            if i == 19 {
                rec.n[n::FETCHED] = 50_000_000;
                rec.n[n::BACK] = 40_000_000;
                rec.n[n::AGAIN] = 100;
            }
            window
                .ranges
                .insert((0x9_0000_0000 + (i << 24), 1 << 24), rec);
        }
        let mut idle = Rec {
            kind: WINDOW,
            ..Rec::default()
        };
        idle.n[n::KNOWN] = 5_000;
        window.ranges.insert((0x1_0000_0000, 4 << 20), idle);
        window.extra[x::FILLS] = 100;
        let lines = window.lines(0, 0);
        assert!(
            lines[0].starts_with("insight copies: window frames=10 ranges=21 up_mb=21.000 "),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains(" fills=10.0 "), "{}", lines[0]);
        // The top 10 by bytes up hold 155 of 210 MB.
        assert!(
            lines[0].contains(" top10_up=0.738 top10_back=1.000 "),
            "{}",
            lines[0]
        );
        // 15 by bytes up (the biggest also first by bytes back), and the
        // no-op range.
        assert_eq!(lines.len(), 1 + 15 + 1);
        assert!(
            lines[1].starts_with("insight copies: range at=0x913000000 len=0x1000000 kind=buffer,card top=up:1,back:1 frames=1/10 up_mb=2.000 "),
            "{}",
            lines[1]
        );
        assert!(
            lines[1].contains(" fetched_mb=5.000 back_mb=4.000 "),
            "{}",
            lines[1]
        );
        assert!(lines[1].contains(" again_mb=0.041 "), "{}", lines[1]);
        assert!(
            lines[16].contains("at=0x100000000 len=0x400000 kind=window top=noop:1 "),
            "{}",
            lines[16]
        );
        assert!(lines[16].contains(" known=500.0 "), "{}", lines[16]);
        // Lines with no writer have no writer field.
        assert!(!lines.iter().any(|l| l.contains("writer=")));
        assert_eq!(
            kind_text(kind(true, true, true, false)),
            "mapped-window,card"
        );
        assert_eq!(
            kind_text(kind(false, false, false, true)),
            "buffer,in-place"
        );
    }
}
