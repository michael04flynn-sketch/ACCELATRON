//! Copies the card owns (`VICTORY_CARD_OWNED=1`; off by default): a big host
//! copy in the card's memory whose title range the card writes and the
//! title's CPU does not, as far as anything sees, keeps what shaders write
//! there on the card, as `VICTORY_WC_NO_BACK` does for write-combined memory
//! (no "before" hashes, no compare pass, no fetch, no landing), and nothing
//! of it goes up while title memory holds what the card was last given.
//!
//! Why: in the user's run of 2026-11-28 (RTX 5060 Ti, Ryzen 7 5700X3D, Series
//! S profile, the insight's copies lines) one buffer of 20 MB, 0x17d806a0000,
//! last written by `compute 6a6c7b7fde59134f`, held 45 % of all bytes
//! refreshed up (20.6 MB a frame) and 72 % of all bytes fetched back (11.5 MB
//! a frame, 8.2 ms of the landing threads), in 93 % of the frames. Its memory
//! is not write-watched (not the title's own: every refresh of it copied all
//! its 21,045,760 bytes, `up_mb` = refreshes x 21.0 in all 66 windows, and
//! none was ever known to copy nothing), so the insight's "no CPU write seen
//! between the card's writes" held there because nothing could see one.
//!
//! The pattern, per copy ([`Owning`]): a frame whose lists declare shader
//! writes into it counts when no CPU write was seen since the frame counted
//! before; after `VICTORY_CARD_OWNED_FRAMES` of them (60) the copy is the
//! card's. A CPU write is what the refresh finds (`Shadow::owned_wrote`):
//! - memory not write-watched: title memory is compared with the copy's CPU
//!   side, 4 KiB at a time, instead of copied (`Shadow::copy_compared`).
//!   After a landing both hold what the card wrote, so what differs is the
//!   CPU's. What it cannot see: the CPU writing the value a byte holds already.
//! - write-watched or guarded memory: a page the watch says was written,
//!   unless a landing was noted in it and it holds what was landed
//!   (`Shadow::take_landed`), and the bytes put in under shader writes
//!   (`Shadow::merge_under_writes`). Without the relay's landing threads
//!   (which note their pages) our own landings count, so such copies are
//!   never the card's there.
//!
//! On a CPU write an owned copy falls back at once, in the refresh that found
//! it: only the pages that differ (write-watched: those written) go up, whole,
//! so what shaders wrote elsewhere stays on the card, and the copy's next
//! declared write takes the whole copy and has all of it fetched and landed
//! (`Shadow::owned_fetch_all`): what the card wrote while it owned the copy
//! comes back. Until then its refreshes send only what differs. Shader bytes
//! in a page the CPU wrote are lost (title memory's older bytes go over them),
//! as with `VICTORY_WC_NO_BACK`.
//!
//! Reads, which nothing sees of the title's CPU. Weighed:
//! - A probe that leaves the range's pages no access for a frame now and then
//!   would see them, but every read of title memory of ours goes through the
//!   kernel or a copy that takes faults (`crate::host::copy_mapped`,
//!   `read_into`), and those read a page with no access as not there: the
//!   refresh would take zeros for the title's bytes, a fill zeros for
//!   constants, and the title's own file reads into it would fail. With the
//!   guards' protections (renderer port 6) on view memory beside it, not
//!   done.
//! - Small ranges are left out (`VICTORY_CARD_OWNED_MIN_KB`, 4096): small
//!   results are what titles read back (VIctory-NVIDIA's `WC_NO_BACK_MIN_KB=0`
//!   took exposure stale, cutscenes near black), and the big range measured is
//!   20 MB. Four times the least size `WC_NO_BACK` leaves: this memory the
//!   CPU may read cached, write-combined memory it does not.
//! - Our own steps that read title memory are seen, and a copy one of them
//!   reads is never the card's ([`step_reads`]): the fills of the lists'
//!   upload memory (constants), the title's buffer copies done on the CPU,
//!   steps that read title memory at submission, queue waits on a value, and
//!   copies of single views' own bytes (`crate::shadow::exact`). Not seen:
//!   textures placed in the range (refreshed from title memory).
//! - Sampled landings (`VICTORY_CARD_OWNED_EVERY=<n>`, 0: none): every n-th
//!   frame an owned copy's writes are declared as before, compared against
//!   the hashes the last landing left (all the card changed since) and
//!   landed: what the title's CPU reads is then at most n frames old, for
//!   about 1/n of the fetching.
//! - Only ranges written by named programs (`VICTORY_CARD_OWNED_WRITERS`, the
//!   hashes the insight lines name, comma-separated): a copy a program not
//!   named declares a write into is never the card's. For an A/B run of one
//!   range.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use super::Shadow;

/// What a copy's settings were when it was first looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    /// Frames of the pattern before the copy is the card's.
    pub(crate) frames: u32,
    /// The least copy, in bytes.
    pub(crate) min: u64,
    /// Every this many frames an owned copy lands (0: never).
    pub(crate) every: u32,
}

/// The settings, if `VICTORY_CARD_OWNED=1`.
pub(crate) fn settings() -> Option<Settings> {
    #[cfg(test)]
    if let Some(s) = IN_TEST.get() {
        return Some(s);
    }
    static SETTINGS: OnceLock<Option<Settings>> = OnceLock::new();
    *SETTINGS.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        settings_of(
            var("VICTORY_CARD_OWNED").as_deref(),
            var("VICTORY_CARD_OWNED_FRAMES").as_deref(),
            var("VICTORY_CARD_OWNED_MIN_KB").as_deref(),
            var("VICTORY_CARD_OWNED_EVERY").as_deref(),
        )
    })
}

/// [`settings`] for the variables' values: on only with `1`; unset, frames
/// 60, the least size 4096 KiB, no sampled landings.
fn settings_of(
    on: Option<&str>,
    frames: Option<&str>,
    min_kb: Option<&str>,
    every: Option<&str>,
) -> Option<Settings> {
    let number = |v: Option<&str>, unset: u64| {
        v.and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(unset)
    };
    (on.map(str::trim) == Some("1")).then(|| Settings {
        frames: number(frames, 60).clamp(1, u64::from(u32::MAX)) as u32,
        min: number(min_kb, 4096).saturating_mul(1024),
        every: number(every, 0).min(u64::from(u32::MAX)) as u32,
    })
}

/// The programs named in `VICTORY_CARD_OWNED_WRITERS` (their hashes, as the
/// insight lines give them); none: any.
fn writers() -> &'static [String] {
    #[cfg(test)]
    if let Some(named) = WRITERS_IN_TEST.with_borrow(|w| w.clone()) {
        return Vec::leak(named);
    }
    static NAMED: OnceLock<Vec<String>> = OnceLock::new();
    NAMED.get_or_init(|| writers_of(std::env::var("VICTORY_CARD_OWNED_WRITERS").ok().as_deref()))
}

/// [`writers`] of the variable's value: hashes cut by commas or spaces, a
/// `compute ` or other stage word before one, and a name around one in
/// brackets, as the lines show them, taken too.
fn writers_of(value: Option<&str>) -> Vec<String> {
    let Some(value) = value else {
        return Vec::new();
    };
    value
        .split([',', ' ', '(', ')'])
        .map(str::trim)
        .filter(|w| w.len() == 16 && w.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Whether only copies written by named programs may be the card's: the
/// insight's note of the program bound (`crate::insight::copies::writer`) is
/// kept then even with the insight off.
pub(crate) fn by_writers() -> bool {
    settings().is_some() && !writers().is_empty()
}

/// Whether the program of this hash is named.
fn named(hash: &str) -> bool {
    writers().iter().any(|w| w.eq_ignore_ascii_case(hash))
}

#[cfg(test)]
thread_local! {
    /// [`settings`], for what this thread does.
    pub(crate) static IN_TEST: std::cell::Cell<Option<Settings>> = const { std::cell::Cell::new(None) };
    /// [`frame`], for what this thread does.
    pub(crate) static FRAME_IN_TEST: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// [`writers`], for what this thread does.
    pub(crate) static WRITERS_IN_TEST: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// The frame the declarations are counted in.
pub(crate) fn frame() -> u64 {
    #[cfg(test)]
    if let Some(frame) = FRAME_IN_TEST.get() {
        return frame;
    }
    crate::frame::current()
}

/// A copy's state ([`Owning::state`]).
pub(crate) const UNTRACKED: u8 = 0;
/// Its declared writes are counted.
pub(crate) const WATCHING: u8 = 1;
/// The card's: what shaders write stays there.
pub(crate) const OWNED: u8 = 2;
/// Never the card's (a step of ours reads it, a program not named writes it).
pub(crate) const NEVER: u8 = 3;

/// What a declared shader write into a copy becomes ([`Owning::declared`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Declare {
    /// Declared as it is.
    AsBefore,
    /// Declared for the whole copy, to bring back what the card wrote while
    /// it owned it.
    Whole,
    /// Not declared: it stays on the card.
    Left,
}

/// Why a copy left the card's hands, or was never to be in them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// The refresh found the title's CPU wrote it.
    Wrote,
    /// A step of ours read its title memory.
    Read,
    /// A program not named in `VICTORY_CARD_OWNED_WRITERS` wrote it.
    Writer,
}

impl Why {
    fn text(self) -> &'static str {
        match self {
            Why::Wrote => "the title's CPU wrote it",
            Why::Read => "a step of ours reads its title memory",
            Why::Writer => "a program not named in VICTORY_CARD_OWNED_WRITERS writes it",
        }
    }
}

/// A copy's part in this (`Shadow::owning`).
#[derive(Default)]
pub(crate) struct Owning {
    /// [`UNTRACKED`] and the others; changed under `count`'s lock.
    state: AtomicU8,
    /// The frame of the last declaration counted (a frame counts once).
    counted: AtomicU64,
    count: Mutex<Count>,
    /// What the card wrote while it owned the copy has not come back yet.
    catch_up: AtomicBool,
    /// The copy's settings: frames needed, and the landing's period.
    need: AtomicU32,
    every: AtomicU32,
}

#[derive(Default)]
struct Count {
    /// Frames of the pattern so far.
    frames: u32,
    /// A CPU write was seen since the frame counted last.
    wrote: bool,
}

impl Owning {
    pub(crate) fn state(&self) -> u8 {
        self.state.load(Relaxed)
    }

    pub(crate) fn owned(&self) -> bool {
        self.state() == OWNED
    }

    fn count(&self) -> std::sync::MutexGuard<'_, Count> {
        self.count.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The copy is looked at from now on, with `settings`. Whether it was
    /// not before.
    pub(crate) fn track(&self, settings: Settings) -> bool {
        let _count = self.count();
        if self.state() != UNTRACKED {
            return false;
        }
        self.need.store(settings.frames.max(1), Relaxed);
        self.every.store(settings.every, Relaxed);
        self.state.store(WATCHING, Relaxed);
        true
    }

    /// Shaders are declared to write the copy in `frame`: what becomes of the
    /// declaration, and whether the copy became the card's with it. The first
    /// declaration of a frame counts it.
    pub(crate) fn declared(&self, frame: u64) -> (Declare, bool) {
        let mut entered = false;
        if self.counted.load(Relaxed) != frame && self.counted.swap(frame, Relaxed) != frame {
            let mut count = self.count();
            if count.wrote {
                count.wrote = false;
            } else {
                count.frames = count.frames.saturating_add(1);
            }
            if self.state() == WATCHING
                && count.frames >= self.need.load(Relaxed)
                && !self.catch_up.load(Relaxed)
            {
                self.state.store(OWNED, Relaxed);
                entered = true;
            }
        }
        let declare = match self.state() {
            OWNED => {
                let every = u64::from(self.every.load(Relaxed));
                if every > 0 && frame.is_multiple_of(every) {
                    Declare::AsBefore
                } else {
                    Declare::Left
                }
            }
            UNTRACKED => Declare::AsBefore,
            _ if self.catch_up.load(Relaxed) => Declare::Whole,
            _ => Declare::AsBefore,
        };
        (declare, entered)
    }

    /// The title's CPU wrote the copy: the count starts again. Whether the
    /// copy was the card's (it is not any more).
    pub(crate) fn wrote(&self) -> bool {
        let mut count = self.count();
        count.wrote = true;
        count.frames = 0;
        self.give_back(WATCHING) == Some(true)
    }

    /// The copy is never to be the card's: whether it was (it is not any
    /// more), `None` if it was not looked at or never to be already.
    pub(crate) fn never(&self) -> Option<bool> {
        let _count = self.count();
        self.give_back(NEVER)
    }

    /// Leaves the card's hands for `to`, under `count`'s lock: what the card
    /// wrote is to come back. Whether it was in them, `None` if the copy is
    /// not looked at or never to be the card's.
    fn give_back(&self, to: u8) -> Option<bool> {
        let was = self.state();
        if was == UNTRACKED || was == NEVER {
            return None;
        }
        self.state.store(to, Relaxed);
        if was == OWNED {
            self.catch_up.store(true, Relaxed);
        }
        Some(was == OWNED)
    }

    /// How a refresh of memory that is not write-watched takes title memory:
    /// `None` copied as before; else compared with the CPU's side, and
    /// `Some(true)` all of it goes up as before (only looked at), `Some(false)`
    /// only what differs (the card holds what shaders wrote elsewhere).
    pub(crate) fn compares(&self) -> Option<bool> {
        let catch_up = self.catch_up.load(Relaxed);
        match self.state() {
            WATCHING => Some(!catch_up),
            OWNED => Some(false),
            NEVER if catch_up => Some(false),
            _ => None,
        }
    }

    /// Whether a submission's declared ranges of the copy are all to be
    /// fetched: what the card wrote while it owned it is to come back. Done
    /// with if `whole` (they hold all of the copy).
    pub(crate) fn fetch_all(&self, whole: bool) -> bool {
        if !self.catch_up.load(Relaxed) {
            return false;
        }
        if whole {
            self.catch_up.store(false, Relaxed);
        }
        true
    }

    /// Whether what the card wrote while it owned the copy is still to come
    /// back.
    pub(crate) fn catching_up(&self) -> bool {
        self.catch_up.load(Relaxed)
    }
}

/// Counts since the last line ([`line`]), by their place.
mod stat {
    /// Copies that became the card's.
    pub(super) const ENTERED: usize = 0;
    /// Owned copies that fell back, by [`super::Why`].
    pub(super) const FELL: usize = 1;
    /// Copies never to be owned, by [`super::Why`] (not owned then).
    pub(super) const NEVER: usize = 4;
    /// Bytes declared written that stayed on the card.
    pub(super) const LEFT: usize = 7;
    /// Bytes declared written in owned copies' sampled landings.
    pub(super) const SAMPLED: usize = 8;
    /// Refreshes' bytes compared and found as the CPU's side held them, not
    /// sent up (owned, or catching up).
    pub(super) const UNSENT: usize = 9;
    /// Copies fetched whole after falling back.
    pub(super) const WHOLE: usize = 10;
    pub(super) const COUNT: usize = 11;
}

static STATS: [AtomicU64; stat::COUNT] = [const { AtomicU64::new(0) }; stat::COUNT];

/// Now: copies owned, their bytes, copies looked at (owned or not).
static NOW: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Owned copies that fell back since the start.
static FELL_ALL: AtomicU64 = AtomicU64::new(0);

/// Copies looked at ([`Owning::track`]) and not refused since: their title
/// memory `[start, end)` and number, for [`step_reads`].
#[allow(clippy::type_complexity)]
static TRACKED: RwLock<Vec<(u64, u64, u64, Weak<Shadow>)>> = RwLock::new(Vec::new());

/// [`TRACKED`] to read, and to change; their waits counted by the insight
/// (`Lock::Tracked`): every copy looked at that goes takes it to change.
fn tracked_read() -> std::sync::RwLockReadGuard<'static, Vec<(u64, u64, u64, Weak<Shadow>)>> {
    crate::insight::lists::read(&TRACKED, crate::insight::lists::Lock::Tracked)
}

fn tracked_write() -> std::sync::RwLockWriteGuard<'static, Vec<(u64, u64, u64, Weak<Shadow>)>> {
    crate::insight::lists::write(&TRACKED, crate::insight::lists::Lock::Tracked)
}

/// The lowest start and highest end in [`TRACKED`] (only ever wider): most
/// steps read far from every copy looked at, and are told so without a lock.
static SPAN: [AtomicU64; 2] = [AtomicU64::new(u64::MAX), AtomicU64::new(0)];

/// `shadow` is looked at from now on.
pub(crate) fn tracked(shadow: &Arc<Shadow>) {
    let (start, len) = shadow.span();
    tracked_write().push((
        start,
        start + len,
        shadow.id(),
        Arc::downgrade(shadow),
    ));
    SPAN[0].fetch_min(start, Relaxed);
    SPAN[1].fetch_max(start + len, Relaxed);
    NOW[2].fetch_add(1, Relaxed);
}

/// A copy looked at goes (`Drop for Shadow`); `owned`: it was the card's.
pub(crate) fn gone(len: u64, owned: bool, state: u8) {
    if owned {
        NOW[0].fetch_sub(1, Relaxed);
        NOW[1].fetch_sub(len, Relaxed);
    }
    if state != NEVER {
        NOW[2].fetch_sub(1, Relaxed);
    }
    tracked_write().retain(|e| e.3.strong_count() > 0);
}

/// A step of ours reads title memory `[at, at + len)` on the CPU: a copy
/// looked at that holds some of it is never the card's (an owned one falls
/// back), for title memory there is older than what the card holds.
pub(crate) fn step_reads(at: usize, len: usize) {
    let (at, end) = (at as u64, at.saturating_add(len.max(1)) as u64);
    if SPAN[1].load(Relaxed) <= at || SPAN[0].load(Relaxed) >= end {
        return;
    }
    let hits: Vec<Arc<Shadow>> = tracked_read()
        .iter()
        .filter(|e| e.0 < end && at < e.1)
        .filter_map(|e| e.3.upgrade())
        .collect();
    for shadow in hits {
        shadow.owned_never(Why::Read);
    }
}

/// Whether a program declared to write a copy looked at keeps it from being
/// the card's: one is bound ([`crate::insight::copies::writer`]) and it is not
/// named. Declarations with no program known (title copies, root views
/// outside a binding) do not count against it.
pub(crate) fn writer_refused() -> bool {
    by_writers() && crate::insight::copies::writer().is_some_and(|w| !named(&w.hash))
}

/// Says the rarer events, the first 32 and then at powers of two.
fn say() -> bool {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let said = SAID.fetch_add(1, Relaxed) + 1;
    said <= 32 || said.is_power_of_two()
}

/// `shadow` became the card's.
pub(crate) fn entered(shadow: &Shadow, frames: u32) {
    let (start, len) = shadow.span();
    STATS[stat::ENTERED].fetch_add(1, Relaxed);
    NOW[0].fetch_add(1, Relaxed);
    NOW[1].fetch_add(len, Relaxed);
    if say() {
        tracing::info!(
            start = format_args!("{start:#x}"),
            len,
            frames,
            "a host copy is the card's now: what shaders write in it stays there, nothing goes up while title memory \
             holds what the card was given (VICTORY_CARD_OWNED)"
        );
    }
}

/// `shadow` left the card's hands (`owned`), or will never be in them.
pub(crate) fn left(shadow: &Shadow, why: Why, owned: bool) {
    let (start, len) = shadow.span();
    let why_at = match why {
        Why::Wrote => 0,
        Why::Read => 1,
        Why::Writer => 2,
    };
    if owned {
        STATS[stat::FELL + why_at].fetch_add(1, Relaxed);
        FELL_ALL.fetch_add(1, Relaxed);
        NOW[0].fetch_sub(1, Relaxed);
        NOW[1].fetch_sub(len, Relaxed);
    } else {
        STATS[stat::NEVER + why_at].fetch_add(1, Relaxed);
    }
    if why != Why::Wrote {
        // No step needs to be told of it any more: the fills of a heap a
        // ring of constants lies in come by the thousand a frame.
        NOW[2].fetch_sub(1, Relaxed);
        let id = shadow.id();
        tracked_write().retain(|e| e.2 != id && e.3.strong_count() > 0);
    }
    if (owned || why != Why::Wrote) && say() {
        tracing::info!(
            start = format_args!("{start:#x}"),
            len,
            why = why.text(),
            "{}",
            if owned {
                "a host copy the card owned falls back: what the card wrote comes back with its next declared write \
                 (VICTORY_CARD_OWNED)"
            } else {
                "a host copy is never to be the card's (VICTORY_CARD_OWNED)"
            }
        );
    }
}

/// `bytes` declared written stayed on the card (`sampled`: were declared in
/// an owned copy's sampled landing).
pub(crate) fn declared(bytes: u64, sampled: bool) {
    STATS[if sampled { stat::SAMPLED } else { stat::LEFT }].fetch_add(bytes, Relaxed);
}

/// A refresh compared `bytes` of title memory that held what the CPU's side
/// holds, and sent none of them up.
pub(crate) fn unsent(bytes: u64) {
    STATS[stat::UNSENT].fetch_add(bytes, Relaxed);
}

/// A copy that fell back is fetched whole.
pub(crate) fn fetched_whole() {
    STATS[stat::WHOLE].fetch_add(1, Relaxed);
}

/// With the frame line: the copies owned now, what stayed on the card per
/// frame over `frames`, and what entered and fell back since the last line.
/// Nothing with the switch off, or while no copy is looked at and nothing
/// happened.
pub(crate) fn line(frames: f64) {
    if settings().is_none() {
        return;
    }
    let s: [u64; stat::COUNT] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    let [owned, bytes, watched] = [0, 1, 2].map(|i| NOW[i].load(Relaxed));
    if watched == 0 && owned == 0 && s.iter().all(|&n| n == 0) {
        return;
    }
    let frames = frames.max(1.0);
    let mb = |b: u64| b as f64 / 1e6 / frames;
    let fell = s[stat::FELL] + s[stat::FELL + 1] + s[stat::FELL + 2];
    tracing::info!(
        "card-owned copies (VICTORY_CARD_OWNED): owned={owned} looked_at={watched} owned_mb={:.1} left_mb={:.2} sampled_mb={:.2} \
         unsent_mb={:.2} entered={} fell={fell} fell_cpu_write={} fell_step_read={} fell_writer={} never_step_read={} \
         never_writer={} fetched_whole={} fell_all={}",
        bytes as f64 / 1e6,
        mb(s[stat::LEFT]),
        mb(s[stat::SAMPLED]),
        mb(s[stat::UNSENT]),
        s[stat::ENTERED],
        s[stat::FELL],
        s[stat::FELL + 1],
        s[stat::FELL + 2],
        s[stat::NEVER + 1],
        s[stat::NEVER + 2],
        s[stat::WHOLE],
        FELL_ALL.load(Relaxed),
    );
}

#[cfg(test)]
mod card_tests {
    use super::*;
    use crate::host::{Host, HostList, host, transition};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
    };

    const BYTES: usize = 256;

    /// A submission of `frame` that refreshes all of the copy and declares
    /// shader writes into all of it, as the compute pass measured does, with
    /// a stand-in for the shader: a copy of `byte`s into the card's side at
    /// offset `at`. Whether the copy was the card's when the list was
    /// recorded.
    fn submit(
        host: &Host,
        shadow: &Arc<Shadow>,
        frame: u64,
        at: usize,
        byte: u8,
        kept: &mut Vec<HostList>,
    ) -> bool {
        FRAME_IN_TEST.set(Some(frame));
        let (start, len) = shadow.span();
        let list = host.new_list().unwrap();
        shadow.refresh(&list, start, len);
        shadow.gpu_writes(&list, start, len);
        let owned = shadow.owning.owned();
        let (upload, data) = host.upload_buffer(BYTES as u64).unwrap();
        // SAFETY: the mapping; an open list and live buffers.
        unsafe {
            std::ptr::write_bytes(data, byte, BYTES);
            list.list
                .CopyBufferRegion(&shadow.buffer, at as u64, &upload, 0, BYTES as u64);
            list.list.ResourceBarrier(&[transition(
                &shadow.buffer,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
        list.keep(&upload);
        list.close();
        host.execute(&[&list]);
        kept.push(list);
        owned
    }

    /// What the card's side holds at offset `at`.
    fn on_card(host: &Host, shadow: &Shadow, at: usize, kept: &mut Vec<HostList>) -> Vec<u8> {
        let (held, data) = host.shared_buffer(BYTES as u64).unwrap();
        let look = host.new_list().unwrap();
        // SAFETY: an open list; live buffers.
        unsafe {
            look.list
                .CopyBufferRegion(&held, 0, &shadow.buffer, at as u64, BYTES as u64)
        };
        look.keep(&held);
        look.close();
        host.execute(&[&look]);
        kept.push(look);
        // SAFETY: the mapping; the list has run.
        unsafe { std::slice::from_raw_parts(data, BYTES) }.to_vec()
    }

    /// What title memory holds at offset `at` of the copy.
    fn in_title(shadow: &Shadow, at: usize) -> Vec<u8> {
        // SAFETY: memory of ours, the copy's.
        unsafe { std::slice::from_raw_parts((shadow.span().0 as usize + at) as *const u8, BYTES) }
            .to_vec()
    }

    /// `VICTORY_CARD_OWNED`, in memory that is not write-watched (as the 20
    /// MB measured, which is not the title's own): what the shader's stand-in
    /// writes into a big copy in the card's memory is landed while the copy
    /// is looked at; once it is the card's it stays on the card, and title
    /// memory keeps what was landed before; when the title's CPU writes the
    /// copy, what it wrote goes up with that submission, the copy falls back,
    /// and what the card wrote meanwhile comes back with the next one.
    #[test]
    fn shader_writes_into_a_card_owned_copy_stay_on_the_card_until_the_cpu_writes() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
        };
        let _one = crate::watch::write_watch_tests();
        let Some(host) = host() else {
            return;
        };
        // On the card at every budget's least size (16 MiB at most).
        const LEN: usize = 16 << 20;
        // Where the shader writes, where it writes after the fall back, and
        // where the title's CPU writes (a page of its own).
        const AT: usize = 0x1_0400;
        const ELSE: usize = 0x8_2000;
        const CPU: usize = 0x30_0000;
        // SAFETY: memory of our own, not write-watched, never freed (its
        // copy stays).
        let start = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                LEN,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(start, 0);
        crate::shadow::register(0x0c0b_0021, start as u64, LEN as u64);
        let shadow = crate::shadow::find(start as u64, 64).expect("a copy");
        assert!(shadow.carded(), "the copy is in the card's memory");
        IN_TEST.set(Some(Settings {
            frames: 2,
            min: 1 << 20,
            every: 0,
        }));
        let mut kept = Vec::new();
        // Looked at: landed, frame after frame, until the copy is the card's.
        let (mut frame, mut landed) = (0u64, 0u8);
        loop {
            frame += 1;
            assert!(frame < 8, "the copy became the card's");
            let byte = 0x10 + frame as u8;
            if submit(host, &shadow, frame, AT, byte, &mut kept) {
                // Not declared: on the card, and title memory keeps the last
                // landing's bytes.
                assert_eq!(
                    on_card(host, &shadow, AT, &mut kept),
                    [byte; BYTES],
                    "the card's write, owned"
                );
                assert_eq!(
                    in_title(&shadow, AT),
                    [landed; BYTES],
                    "title memory, owned"
                );
                break;
            }
            assert_eq!(
                in_title(&shadow, AT),
                [byte; BYTES],
                "frame {frame}, looked at: landed"
            );
            landed = byte;
        }
        assert_ne!(landed, 0, "landed at least once before");
        assert!(shadow.leaves_writes_on_card());
        frame += 1;
        assert!(
            submit(host, &shadow, frame, AT, 0x77, &mut kept),
            "still the card's"
        );
        assert_eq!(on_card(host, &shadow, AT, &mut kept), [0x77; BYTES]);
        assert_eq!(in_title(&shadow, AT), [landed; BYTES], "nothing came back");
        // The title's CPU writes the copy.
        // SAFETY: memory of ours, the copy's.
        unsafe { std::ptr::write_bytes((start + CPU) as *mut u8, 0xc3, BYTES) };
        frame += 1;
        assert!(
            submit(host, &shadow, frame, AT, 0x88, &mut kept),
            "recorded before the write was seen"
        );
        assert!(
            !shadow.owning.owned(),
            "the refresh saw the write: fallen back"
        );
        assert!(shadow.owning.catching_up());
        assert_eq!(
            on_card(host, &shadow, CPU, &mut kept),
            [0xc3; BYTES],
            "what the CPU wrote went up"
        );
        assert_eq!(
            on_card(host, &shadow, AT, &mut kept),
            [0x88; BYTES],
            "and the card's write beside it stays"
        );
        assert_eq!(in_title(&shadow, AT), [landed; BYTES]);
        // The next declared write: the whole copy is fetched.
        frame += 1;
        assert!(!submit(host, &shadow, frame, ELSE, 0x99, &mut kept));
        assert!(!shadow.owning.catching_up(), "back");
        assert_eq!(
            in_title(&shadow, AT),
            [0x88; BYTES],
            "what the card wrote while it owned the copy came back"
        );
        assert_eq!(
            in_title(&shadow, ELSE),
            [0x99; BYTES],
            "and what it wrote now"
        );
        assert_eq!(
            in_title(&shadow, CPU),
            [0xc3; BYTES],
            "the CPU's write stays"
        );
        assert_eq!(on_card(host, &shadow, CPU, &mut kept), [0xc3; BYTES]);
        IN_TEST.set(None);
        FRAME_IN_TEST.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watched(frames: u32, every: u32) -> Owning {
        let owning = Owning::default();
        assert!(owning.track(Settings {
            frames,
            min: 0,
            every
        }));
        assert!(
            !owning.track(Settings {
                frames,
                min: 0,
                every
            }),
            "tracked once"
        );
        owning
    }

    #[test]
    fn the_settings_are_off_unless_one_and_have_their_defaults() {
        assert_eq!(settings_of(None, None, None, None), None);
        assert_eq!(settings_of(Some("0"), Some("5"), None, None), None);
        assert_eq!(
            settings_of(Some("1"), None, None, None),
            Some(Settings {
                frames: 60,
                min: 4096 << 10,
                every: 0
            })
        );
        assert_eq!(
            settings_of(Some(" 1 "), Some("8"), Some("1024"), Some("16")),
            Some(Settings {
                frames: 8,
                min: 1 << 20,
                every: 16
            })
        );
        assert_eq!(
            settings_of(Some("1"), Some("0"), Some("x"), None).map(|s| (s.frames, s.min)),
            Some((1, 4096 << 10))
        );
        assert!(writers_of(None).is_empty());
        assert_eq!(
            writers_of(Some(
                "compute 6a6c7b7fde59134f, CS_ResetTiles_9bc0c143_Wrapped (9EF9A9D818B27236),bad"
            )),
            ["6a6c7b7fde59134f", "9ef9a9d818b27236"]
        );
    }

    /// Enter after the frames, each frame counted once however many lists
    /// declare in it; a CPU write gives the copy back at once, its next
    /// declarations take the whole copy until a whole one was fetched, and
    /// the count starts again.
    #[test]
    fn a_copy_is_the_cards_after_its_frames_and_falls_back_on_a_cpu_write() {
        let o = watched(3, 0);
        assert_eq!(o.declared(10), (Declare::AsBefore, false));
        assert_eq!(
            o.declared(10),
            (Declare::AsBefore, false),
            "a frame counts once"
        );
        assert_eq!(o.declared(11), (Declare::AsBefore, false));
        assert_eq!(o.compares(), Some(true), "looked at: all goes up as before");
        assert_eq!(
            o.declared(12),
            (Declare::Left, true),
            "the third frame: the card's"
        );
        assert_eq!(o.declared(12), (Declare::Left, false));
        assert!(o.owned());
        assert_eq!(
            o.compares(),
            Some(false),
            "owned: only what differs goes up"
        );
        assert_eq!(o.declared(13), (Declare::Left, false));
        assert!(!o.fetch_all(true), "nothing to bring back while owned");
        // The title's CPU writes it.
        assert!(o.wrote(), "it was the card's");
        assert!(!o.owned());
        assert!(!o.wrote(), "not twice");
        assert_eq!(
            o.compares(),
            Some(false),
            "until what the card wrote is back, only what differs goes up"
        );
        assert_eq!(
            o.declared(13),
            (Declare::Whole, false),
            "the next declared write takes the whole copy"
        );
        assert!(o.fetch_all(false), "a part: all of it fetched");
        assert!(o.catching_up(), "and still to bring back");
        assert!(o.fetch_all(true));
        assert!(!o.catching_up(), "the whole copy: back");
        assert_eq!(o.declared(13), (Declare::AsBefore, false));
        assert_eq!(o.compares(), Some(true));
        // Frame 14 had the write before it; 15, 16, 17 count.
        for frame in 14..17 {
            assert_eq!(
                o.declared(frame),
                (Declare::AsBefore, false),
                "frame {frame}"
            );
        }
        assert_eq!(
            o.declared(17),
            (Declare::Left, true),
            "three frames without a CPU write again"
        );
        // A write while looked at only starts the count again.
        let o = watched(2, 0);
        assert!(!o.declared(1).1);
        assert!(!o.wrote(), "not owned");
        assert_eq!(
            o.declared(2),
            (Declare::AsBefore, false),
            "the frame after a write does not count"
        );
        assert_eq!(o.declared(3), (Declare::AsBefore, false));
        assert_eq!(o.declared(4), (Declare::Left, true));
        // Frames with no declaration neither count nor break the count.
        let o = watched(2, 0);
        o.declared(100);
        assert_eq!(o.declared(250), (Declare::Left, true));
    }

    /// The refresh of memory that is not write-watched, for a copy looked at
    /// or owned (`Shadow::copy_compared`): only the 4 KiB pages the title's
    /// CPU changed are taken; owned, only they go up, looked at, all of it as
    /// before. On one thread and on several.
    #[test]
    fn a_refresh_compares_and_takes_only_the_pages_the_cpu_changed() {
        const KIB4: usize = 4096;
        const BLOCK: usize = 64 << 10;
        for len in [3 * BLOCK + 5000, 2 * (1 << 20) + 100] {
            let layout = std::alloc::Layout::from_size_align(len, BLOCK).unwrap();
            // SAFETY: a size above zero.
            let title = unsafe { std::alloc::alloc_zeroed(layout) };
            assert!(!title.is_null());
            // SAFETY: just allocated, `len` bytes.
            let title_bytes = unsafe { std::slice::from_raw_parts_mut(title, len) };
            for (i, b) in title_bytes.iter_mut().enumerate() {
                *b = (i * 7 + i / 4096) as u8;
            }
            let mut side = title_bytes.to_vec();
            let copy = Shadow::unbacked(title as u64, side.as_mut_ptr(), len as u64, true);
            let dirty = || std::mem::take(&mut *copy.card.as_ref().unwrap().dirty.lock().unwrap());
            let (from, to) = (title as usize, title as usize + len);
            assert_eq!(
                copy.copy_compared(from, to, false),
                (0, false),
                "{len}: the same: nothing taken"
            );
            assert!(dirty().is_empty(), "{len}: nothing goes up");
            assert_eq!(
                copy.copy_compared(from, to, true),
                (len, false),
                "{len}: looked at: all of it, as before"
            );
            assert_eq!(dirty(), [(0, len)]);
            // The title's CPU changes a byte in one page, two in pages side by
            // side, and the last byte.
            for at in [BLOCK + 10, 2 * BLOCK + KIB4 - 1, 2 * BLOCK + KIB4, len - 1] {
                title_bytes[at] ^= 0x5a;
            }
            let last = (len - 1) / KIB4 * KIB4;
            let pages = [
                (BLOCK, BLOCK + KIB4),
                (2 * BLOCK, 2 * BLOCK + 2 * KIB4),
                (last, len),
            ];
            let taken: usize = pages.iter().map(|p| p.1 - p.0).sum();
            assert_eq!(
                copy.copy_compared(from, to, false),
                (taken, true),
                "{len}: the pages changed"
            );
            assert_eq!(dirty(), pages, "{len}: only they go up");
            assert_eq!(
                side, title_bytes,
                "{len}: the CPU's side holds title memory"
            );
            title_bytes[3 * KIB4] ^= 1;
            assert_eq!(
                copy.copy_compared(from, to, true),
                (len, true),
                "{len}: looked at, a change"
            );
            assert_eq!(dirty(), [(0, len)]);
            assert_eq!(side, title_bytes);
            // SAFETY: allocated above with this layout; the copy is not used
            // any more.
            unsafe { std::alloc::dealloc(title, layout) };
        }
    }

    /// What a refresh of the 20 MB measured costs the thread that submits
    /// (ignored: a measurement; run it in a release build with
    /// `--ignored --nocapture`): the copy of all of it as before, the compare
    /// of a copy looked at (all of it goes up) and of an owned one (nothing
    /// changed, nothing goes up).
    #[test]
    #[ignore]
    fn refresh_costs() {
        const LEN: usize = 21_045_760;
        let layout = std::alloc::Layout::from_size_align(LEN, 64 << 10).unwrap();
        // SAFETY: a size above zero.
        let title = unsafe { std::alloc::alloc_zeroed(layout) };
        // SAFETY: just allocated, `LEN` bytes.
        let title_bytes = unsafe { std::slice::from_raw_parts_mut(title, LEN) };
        for (i, b) in title_bytes.iter_mut().enumerate() {
            *b = (i * 7 + i / 4096) as u8;
        }
        let mut side = title_bytes.to_vec();
        let copy = Shadow::unbacked(title as u64, side.as_mut_ptr(), LEN as u64, true);
        let (from, to) = (title as usize, title as usize + LEN);
        let clear = || copy.card.as_ref().unwrap().dirty.lock().unwrap().clear();
        for _ in 0..5 {
            let time = |f: &dyn Fn()| {
                let t = std::time::Instant::now();
                f();
                clear();
                t.elapsed().as_secs_f64() * 1e3
            };
            let copied = time(&|| {
                copy.copy(from, to);
            });
            let looked = time(&|| {
                copy.copy_compared(from, to, true);
            });
            let owned = time(&|| {
                copy.copy_compared(from, to, false);
            });
            println!(
                "21 MB: copied {copied:.2} ms, compared looked at {looked:.2} ms, compared owned {owned:.2} ms \
                 ({} helpers)",
                super::super::wide_threads()
            );
        }
        // SAFETY: allocated above with this layout; the copy is not used any
        // more.
        unsafe { std::alloc::dealloc(title, layout) };
    }

    #[test]
    fn an_owned_copy_lands_every_so_many_frames_and_a_copy_never_owned_stays_so() {
        let o = watched(1, 4);
        assert_eq!(o.declared(5), (Declare::Left, true));
        assert_eq!(o.declared(6), (Declare::Left, false));
        assert_eq!(
            o.declared(8),
            (Declare::AsBefore, false),
            "every 4th frame lands"
        );
        assert_eq!(o.declared(9), (Declare::Left, false));
        // A step of ours reads it: given back, and never again.
        assert_eq!(o.never(), Some(true));
        assert_eq!(o.state(), NEVER);
        assert_eq!(
            o.declared(10),
            (Declare::Whole, false),
            "what the card wrote comes back"
        );
        assert!(o.fetch_all(true));
        assert_eq!(o.compares(), None, "copied as before");
        for frame in 11..20 {
            assert_eq!(o.declared(frame), (Declare::AsBefore, false));
        }
        assert!(!o.wrote() && o.never().is_none());
        // One looked at, never owned.
        let o = watched(5, 0);
        assert_eq!(o.never(), Some(false));
        assert_eq!(o.declared(1), (Declare::AsBefore, false));
        assert!(!o.catching_up(), "nothing of it is on the card alone");
        // Untracked copies are as before.
        let o = Owning::default();
        assert_eq!(o.declared(1), (Declare::AsBefore, false));
        assert_eq!(o.compares(), None);
        assert!(!o.wrote() && o.never().is_none() && !o.fetch_all(true));
    }
}
