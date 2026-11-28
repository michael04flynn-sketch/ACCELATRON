//! The title's memory, block by block (`VICTORY_MEMORY_CENSUS`; off by
//! default): a measuring mode that tells, for every block of the title's
//! memory the card sees, what it is for and who writes and who reads it, so
//! that one run says where each block belongs on a PC: the card's memory, an
//! upload heap the CPU writes through ReBAR, read-back memory, or neither.
//! On the console the CPU and the card share one memory; here host copies,
//! guards, write watching, refreshes and the copy-back stand in for it, and
//! they cost the title's own threads 19 ms a frame in guard faults (290 a
//! frame) beside 28 MB a frame refreshed up and the copy-back thread (the
//! user's run of 2026-11-28 05:05, RTX 5060 Ti, ReBAR on). Nothing moves
//! here: what lives where is as without the census.
//!
//! A block is a range of title memory the card reads or writes (a host copy's
//! title range: a title buffer, or a window of title memory outside buffers),
//! keyed as the insight's copies lines key it; memory the CPU touches outside
//! all of them is a block of the resource or allocation it lies in. For each,
//! in each window of 5 s (the copies lines' window,
//! `crate::insight::copies::flush`):
//! - what it is for: the title's allocations as it asked for them
//!   ([`title_memory_asked`]: `XMemVirtualAlloc`'s kind, flags and
//!   protection) and what it placed in them by its D3D12.X calls ([`placed`]:
//!   buffers, textures, render targets, depth, unordered access, descriptor
//!   heaps), and by use ([`used_as`]: indirect arguments and counts, copies'
//!   sources and destinations);
//! - card reads: what a list's draws, dispatches and copies read
//!   (`Shadow::refresh`, by the program bound: [`Bound`]); the title's
//!   constants read into the lists' upload memory and its buffer copies'
//!   sources ([`filled`], [`copied`]);
//! - card writes: what shaders are declared to write (`Shadow::gpu_writes`,
//!   by program), and copies' destinations;
//! - CPU writes: the title's write faults on guarded view memory
//!   ([`title_wrote`], `crate::watch`), and what refreshes found written in
//!   watched memory (the copies' bytes up, less what came back unchanged);
//! - CPU reads, which nothing else sees: the sampled probe ([`probe`]).
//!
//! Each block then falls in one of six classes ([`Class`]), and the lines
//! say so: "insight memory: window ..." and "insight memory: block ..." for
//! the blocks first by traffic and those the probe looked at, every 5 s,
//! which `victory report` adds up (apps/victory/src/insight/memory.rs).
//!
//! What it costs: off, each hook is a load and a branch (the mode is read
//! once). On: a thread-local look and some adds per range read or written
//! (as the copies lines' hooks), a map insert per resource or allocation the
//! title makes, a thread-local add per guard fault, and the probe's changes
//! of protection ([`probe`]). It needs the insight lines (`VICTORY_INSIGHT`,
//! on by default), whose window it shares.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::hash::BuildHasherDefault;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, TryLockError};

use crate::host::AddressHash;
use crate::pipeline::Shader;
use crate::shadow::Shadow;

pub(crate) mod probe;

/// The census's two modes (`VICTORY_MEMORY_CENSUS`): `1` (or `probe`) with
/// the probe of the CPU's reads; `counts` without it; unset or `0` off.
pub(crate) fn mode() -> u8 {
    #[cfg(test)]
    if MODE_IN_TEST.get() != 0 {
        return MODE_IN_TEST.get();
    }
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| mode_of(std::env::var("VICTORY_MEMORY_CENSUS").ok().as_deref()))
}

/// [`mode`] for the variable's value: 0 off, 1 counts, 2 counts and probe.
fn mode_of(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        None | Some("" | "0") => 0,
        Some("counts") => 1,
        Some(_) => 2,
    }
}

#[cfg(test)]
thread_local! {
    /// [`mode`], for what this thread does.
    pub(crate) static MODE_IN_TEST: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Whether the census counts.
#[inline]
pub(crate) fn on() -> bool {
    mode() != 0
}

// ---------------------------------------------------------------------------
// The registry: what the title's memory is for.

/// The title's code: its images' ranges (`[start, end)`), as the runtime
/// mapped them ([`title_code`]). A fault there is the title's own access.
static CODE: [(AtomicUsize, AtomicUsize); 16] =
    [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 16];

/// The runtime mapped an image of the title's at `[base, base + len)`: its
/// code's accesses are the title's (for the probe). Always kept: a few
/// stores, once per image.
pub fn title_code(base: usize, len: usize) {
    if len == 0 {
        return;
    }
    for (start, end) in &CODE {
        if start.load(Ordering::Acquire) == base {
            end.store(base + len, Ordering::Release);
            return;
        }
    }
    for (start, end) in &CODE {
        if start
            .compare_exchange(0, base, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            end.store(base + len, Ordering::Release);
            return;
        }
    }
}

/// Whether `at` is in the title's code ([`title_code`]). No lock: the probe
/// asks in its fault handler.
#[inline]
pub(crate) fn is_title_code(at: usize) -> bool {
    CODE.iter().any(|(start, end)| {
        let start = start.load(Ordering::Acquire);
        start != 0 && start <= at && at < end.load(Ordering::Acquire)
    })
}

/// An allocation of the title's as it asked for it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Asked {
    len: u64,
    /// `XMemVirtualAlloc`'s kind (with the console's page bits), flags and
    /// protection (with the console's bits: 0x400 write-combined, 0x200
    /// uncached, 0x800 and up the GPU's).
    kind: u32,
    flags: u64,
    protect: u32,
    /// A reservation for physical pages (a placeholder the title maps pages
    /// into, `XMemMapPhysicalPages`).
    pages: bool,
}

/// What a resource is ([`placed`]), as bits.
pub(crate) mod what {
    pub(crate) const BUFFER: u16 = 1;
    pub(crate) const TEXTURE: u16 = 2;
    pub(crate) const TARGET: u16 = 4;
    pub(crate) const DEPTH: u16 = 8;
    pub(crate) const UNORDERED: u16 = 16;
    pub(crate) const HEAP: u16 = 32;
    pub(crate) const DESCRIPTORS: u16 = 64;
}

/// A resource the title placed in its memory, by its creation call.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Made {
    what: u16,
    call: &'static str,
    /// Width, height and format of a texture.
    shape: [u32; 3],
}

/// The registry: allocations by address, resources by address and bytes.
#[derive(Default)]
struct Registry {
    asked: BTreeMap<u64, Asked>,
    made: BTreeMap<(u64, u64), Made>,
    /// Resources not kept for [`MADE_MOST`].
    dropped: u64,
    /// Since the start: allocations and their bytes, resources made.
    allocations: u64,
    allocated: u64,
    resources: u64,
}

/// The most resources the registry keeps (a few tens of MB): the title makes
/// some 10,000 at its start and places textures by the thousand as it streams.
const MADE_MOST: usize = 1 << 18;

static REGISTRY: RwLock<Option<Registry>> = RwLock::new(None);

fn registry_mut() -> std::sync::RwLockWriteGuard<'static, Option<Registry>> {
    REGISTRY.write().unwrap_or_else(|e| e.into_inner())
}

/// The title's `XMemVirtualAlloc` gave it `[at, at + len)` as it asked:
/// `kind`, `flags` and `protect` as passed (the console's bits in them);
/// `pages`: a reservation for physical pages.
pub fn title_memory_asked(at: usize, len: usize, kind: u32, flags: u64, protect: u32, pages: bool) {
    if !on() || at == 0 || len == 0 {
        return;
    }
    let mut r = registry_mut();
    let r = r.get_or_insert_with(Registry::default);
    // A commit inside a reservation noted before is the reservation's.
    if let Some((&start, a)) = r.asked.range(..=at as u64).next_back()
        && start + a.len >= (at + len) as u64
        && (start, a.len) != (at as u64, len as u64)
    {
        return;
    }
    r.allocations += 1;
    r.allocated += len as u64;
    r.asked.insert(
        at as u64,
        Asked {
            len: len as u64,
            kind,
            flags,
            protect,
            pages,
        },
    );
}

/// The title let go of `[at, at + len)` (`len` 0: the allocation at `at`).
pub(crate) fn title_memory_freed(at: usize, len: usize) {
    if !on() {
        return;
    }
    let mut r = registry_mut();
    let Some(r) = r.as_mut() else { return };
    if len == 0
        || r.asked
            .get(&(at as u64))
            .is_some_and(|a| a.len <= len as u64)
    {
        r.asked.remove(&(at as u64));
    }
}

/// The title made a resource of `len` bytes at `at` by `call` (`what` bits,
/// a texture's `shape`).
pub(crate) fn placed(at: u64, len: u64, what: u16, call: &'static str, shape: [u32; 3]) {
    if !on() || at == 0 {
        return;
    }
    let mut r = registry_mut();
    let r = r.get_or_insert_with(Registry::default);
    r.resources += 1;
    if r.made.len() >= MADE_MOST && !r.made.contains_key(&(at, len)) {
        r.dropped += 1;
        return;
    }
    r.made.insert((at, len), Made { what, call, shape });
}

impl Registry {
    /// What the title placed at exactly `key`, else the smallest resource
    /// that holds it.
    fn made_at(&self, (at, len): Key) -> Option<(Key, &Made)> {
        if let Some(m) = self.made.get(&(at, len)) {
            return Some(((at, len), m));
        }
        // Of the resources that begin before it, the nearest few (what holds
        // a block begins close to it, or is a heap: one of the title's few).
        const NEAREST: usize = 256;
        self.made
            .range(..=(at, u64::MAX))
            .rev()
            .take(NEAREST)
            .filter(|((start, n), _)| *start <= at && at + len <= start + n)
            .min_by_key(|((_, n), _)| *n)
            .map(|(&key, m)| (key, m))
    }

    /// The allocation that holds `at`.
    fn asked_at(&self, at: u64) -> Option<(u64, &Asked)> {
        self.asked
            .range(..=at)
            .next_back()
            .filter(|(start, a)| at < **start + a.len)
            .map(|(&start, a)| (start, a))
    }

    /// A block's name: what was placed there, and in what the title asked.
    fn name(&self, key: Key) -> (String, String) {
        let made = self
            .made_at(key)
            .map_or_else(String::new, |(at, m)| made_text(m, at != key));
        let asked = self
            .asked_at(key.0)
            .map_or_else(String::new, |(start, a)| asked_text(start, a));
        (made, asked)
    }
}

/// A resource as the lines name it: `buffer, unordered access (committed)`.
fn made_text(m: &Made, inside: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    if m.what & what::HEAP != 0 {
        parts.push("heap".to_owned());
    } else if m.what & what::DESCRIPTORS != 0 {
        parts.push("descriptor heap".to_owned());
    } else if m.what & what::TEXTURE != 0 {
        parts.push(format!(
            "texture {}x{} f{}",
            m.shape[0], m.shape[1], m.shape[2]
        ));
    } else {
        parts.push("buffer".to_owned());
    }
    for (bit, text) in [
        (what::TARGET, "render target"),
        (what::DEPTH, "depth"),
        (what::UNORDERED, "unordered access"),
    ] {
        if m.what & bit != 0 {
            parts.push(text.to_owned());
        }
    }
    format!(
        "{}{} ({})",
        if inside { "in a " } else { "" },
        parts.join(", "),
        m.call
    )
}

/// An allocation as the lines name it.
fn asked_text(start: u64, a: &Asked) -> String {
    let mut text = format!(
        "{} {} at {start:#x}, kind {:#x}, flags {:#x}, protection {:#x}",
        if a.pages {
            "page reservation"
        } else {
            "XMemVirtualAlloc"
        },
        mb_text(a.len),
        a.kind,
        a.flags,
        a.protect
    );
    if a.protect & 0x400 != 0 {
        text.push_str(", write-combined");
    }
    if a.protect & 0x200 != 0 {
        text.push_str(", uncached");
    }
    text
}

fn mb_text(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{} MB", bytes >> 20)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

// ---------------------------------------------------------------------------
// How today's path handles a block.

/// The path bits ([`path`]).
pub(crate) mod path {
    /// A host copy in the PC's memory.
    pub(crate) const HOST_COPY: u16 = 1;
    /// A copy in the card's memory (its CPU side staged in the PC's).
    pub(crate) const CARD_COPY: u16 = 2;
    /// A window of title memory outside the title's buffers.
    pub(crate) const WINDOW: u16 = 4;
    /// A window in card memory the CPU maps.
    pub(crate) const MAPPED: u16 = 8;
    /// Title memory in place (`crate::inplace`): no copy.
    pub(crate) const IN_PLACE: u16 = 16;
    /// Asked for write-combined.
    pub(crate) const WRITE_COMBINED: u16 = 32;
    /// The card owns the copy now (`VICTORY_CARD_OWNED`).
    pub(crate) const CARD_OWNED: u16 = 64;
    /// Its title memory is guarded (view memory, read-only after a refresh).
    pub(crate) const GUARDS: u16 = 128;
    /// Write-watched by the kernel.
    pub(crate) const WATCHED: u16 = 256;
    /// Neither: compared or copied whole at every refresh.
    pub(crate) const UNWATCHED: u16 = 512;
}

/// A copy's path bits: its insight kind (`crate::insight::copies::kind`),
/// whether it is write-combined and the card's, and how its title memory is
/// watched (`watched`: the copy's own state, 0 unknown, 1 the kernel's, 2
/// none, 3 guards).
pub(crate) fn path(kind: u8, write_combined: bool, owned: bool, watched: u8) -> u16 {
    use crate::insight::copies as c;
    let mut bits = 0;
    if kind & c::IN_PLACE != 0 {
        bits |= path::IN_PLACE;
    } else if kind & c::CARD != 0 {
        bits |= path::CARD_COPY;
    } else if kind & c::MAPPED == 0 {
        bits |= path::HOST_COPY;
    }
    if kind & c::WINDOW != 0 {
        bits |= path::WINDOW;
    }
    if kind & c::MAPPED != 0 {
        bits |= path::MAPPED;
    }
    if write_combined {
        bits |= path::WRITE_COMBINED;
    }
    if owned {
        bits |= path::CARD_OWNED;
    }
    bits |= match watched {
        1 => path::WATCHED,
        2 => path::UNWATCHED,
        3 => path::GUARDS,
        _ => 0,
    };
    bits
}

/// The path as the lines say it: `host-copy,window,guards`.
fn path_text(bits: u16) -> String {
    const NAMES: [(u16, &str); 10] = [
        (path::HOST_COPY, "host-copy"),
        (path::CARD_COPY, "card-copy"),
        (path::WINDOW, "window"),
        (path::MAPPED, "mapped"),
        (path::IN_PLACE, "in-place"),
        (path::WRITE_COMBINED, "write-combined"),
        (path::CARD_OWNED, "card-owned"),
        (path::GUARDS, "guards"),
        (path::WATCHED, "write-watch"),
        (path::UNWATCHED, "unwatched"),
    ];
    let names: Vec<&str> = NAMES
        .iter()
        .filter(|(bit, _)| bits & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if names.is_empty() {
        "-".to_owned()
    } else {
        names.join(",")
    }
}

// ---------------------------------------------------------------------------
// The counts, per thread.

/// A block: its first address and its bytes.
pub(crate) type Key = (u64, u64);

/// The 64 KiB block of the CPU's faults and the steps by address.
const BLOCK: u64 = 64 << 10;

/// What a block is used as ([`used_as`]), as bits.
pub(crate) mod used {
    pub(crate) const ARGUMENTS: u8 = 1;
    pub(crate) const COUNT: u8 = 2;
    pub(crate) const COPY_SOURCE: u8 = 4;
    pub(crate) const COPY_DESTINATION: u8 = 8;
    pub(crate) const CONSTANTS: u8 = 16;
}

/// A range's counts, by their place in [`Rec::n`].
mod n {
    /// Ranges a list was declared to read (`Shadow::refresh`), their bytes.
    pub(super) const READS: usize = 0;
    pub(super) const READ_BYTES: usize = 1;
    /// Ranges shaders were declared to write (`Shadow::gpu_writes`), their bytes.
    pub(super) const WRITES: usize = 2;
    pub(super) const WRITE_BYTES: usize = 3;
    pub(super) const COUNT: usize = 4;
}

/// The most programs named for a block's reads or writes; the rest are
/// counted together.
const PROGRAMS: usize = 4;

/// The programs of a block's reads or writes, and how many each declared.
#[derive(Clone, Default)]
struct Programs {
    named: Vec<(Arc<Shader>, u64)>,
    /// Of programs past [`PROGRAMS`].
    other: u64,
    /// With no program bound: vertex and index buffers, copies, indirect
    /// arguments and the other steps of a list.
    none: u64,
}

impl Programs {
    fn add(&mut self, program: Option<&Arc<Shader>>, n: u64) {
        let Some(program) = program else {
            self.none += n;
            return;
        };
        if let Some(e) = self.named.iter_mut().find(|e| Arc::ptr_eq(&e.0, program)) {
            e.1 += n;
        } else if self.named.len() < PROGRAMS {
            self.named.push((program.clone(), n));
        } else {
            self.other += n;
        }
    }

    fn merge(&mut self, other: Programs) {
        for (program, n) in other.named {
            self.add(Some(&program), n);
        }
        self.other += other.other;
        self.none += other.none;
    }

    fn any(&self) -> bool {
        !self.named.is_empty() || self.other != 0 || self.none != 0
    }

    /// `label xN|label xM|others xK|none xL`, most first.
    fn text(&self) -> String {
        let mut named: Vec<&(Arc<Shader>, u64)> = self.named.iter().collect();
        named.sort_by_key(|e| std::cmp::Reverse(e.1));
        let mut parts: Vec<String> = named
            .iter()
            .map(|(p, n)| format!("{} x{n}", p.label().replace('"', "'")))
            .collect();
        if self.other != 0 {
            parts.push(format!("others x{}", self.other));
        }
        if self.none != 0 {
            parts.push(format!("no program x{}", self.none));
        }
        parts.join("|")
    }
}

/// What a window counted of one range.
#[derive(Clone, Default)]
struct Rec {
    path: u16,
    n: [u64; n::COUNT],
    used: u8,
    readers: Programs,
    writers: Programs,
}

impl Rec {
    fn merge(&mut self, other: Rec) {
        self.path |= other.path;
        for (a, b) in self.n.iter_mut().zip(other.n) {
            *a += b;
        }
        self.used |= other.used;
        self.readers.merge(other.readers);
        self.writers.merge(other.writers);
    }
}

/// What a window counted of one 64 KiB block by address.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Spot {
    /// Write faults of the title's (guarded view memory), and the last code
    /// address of one.
    faults: u64,
    fault_at: usize,
    /// Bytes read into the lists' upload memory (constants), and of the
    /// title's buffer copies read and written (done by us, on the CPU, at
    /// submission).
    filled: u64,
    copied_from: u64,
    copied_to: u64,
}

impl Spot {
    fn merge(&mut self, other: Spot) {
        self.faults += other.faults;
        if other.fault_at != 0 {
            self.fault_at = other.fault_at;
        }
        self.filled += other.filled;
        self.copied_from += other.copied_from;
        self.copied_to += other.copied_to;
    }
}

/// A thread's counts since it last handed them over.
#[derive(Default)]
struct Local {
    index: HashMap<Key, usize, BuildHasherDefault<AddressHash>>,
    recs: Vec<(Key, Rec)>,
    last: Option<(Key, usize)>,
    spots: HashMap<u64, Spot, BuildHasherDefault<AddressHash>>,
    frame: u64,
}

/// What a thread handed over.
struct Taken {
    recs: Vec<(Key, Rec)>,
    spots: Vec<(u64, Spot)>,
}

/// Counts handed over, for the window ([`window`]).
static PUBLISHED: Mutex<Vec<Taken>> = Mutex::new(Vec::new());

/// The most hand-overs [`PUBLISHED`] keeps between windows.
const TAKEN_MOST: usize = 1 << 14;

/// Since the start: hand-overs put off for a contended lock, and dropped.
static HELD: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);

impl Local {
    fn tick(&mut self, frame: u64) {
        if frame != self.frame {
            self.publish();
            self.frame = frame;
        }
    }

    /// The counts of `key` (its path asked only for a range new to the thread).
    fn rec(&mut self, key: Key, path: impl FnOnce() -> u16, frame: u64) -> &mut Rec {
        self.tick(frame);
        let at = match self.last {
            Some((last, at)) if last == key => at,
            _ => {
                let recs = &mut self.recs;
                let at = *self.index.entry(key).or_insert_with(|| {
                    recs.push((
                        key,
                        Rec {
                            path: path(),
                            ..Rec::default()
                        },
                    ));
                    recs.len() - 1
                });
                self.last = Some((key, at));
                at
            }
        };
        &mut self.recs[at].1
    }

    fn spot(&mut self, at: u64, frame: u64) -> &mut Spot {
        self.tick(frame);
        self.spots.entry(at / BLOCK).or_default()
    }

    fn publish(&mut self) {
        if self.recs.is_empty() && self.spots.is_empty() {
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
            spots: self.spots.drain().collect(),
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
    fn drop(&mut self) {
        if !self.recs.is_empty() || !self.spots.is_empty() {
            self.publish_into(&mut PUBLISHED.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }
}

thread_local! {
    static LOCAL: RefCell<Local> = RefCell::new(Local::default());
    /// The program of the stage being bound on this thread, while it is
    /// ([`Bound`]).
    static BOUND: RefCell<Option<Arc<Shader>>> = const { RefCell::new(None) };
}

/// `f` with the counts of `shadow`'s range on this thread.
fn count(shadow: &Shadow, f: impl FnOnce(&mut Rec)) {
    let key = shadow.span();
    let frame = crate::frame::current();
    let _ = LOCAL.try_with(|local| {
        if let Ok(mut local) = local.try_borrow_mut() {
            f(local.rec(key, || shadow.census_path(), frame));
        }
    });
}

/// `f` with this thread's counts of the 64 KiB block of `at`.
fn count_spot(at: u64, f: impl FnOnce(&mut Spot)) {
    let frame = crate::frame::current();
    let _ = LOCAL.try_with(|local| {
        if let Ok(mut local) = local.try_borrow_mut() {
            f(local.spot(at, frame));
        }
    });
}

/// While it lives, what this thread declares read or written is `shader`'s
/// (`State::bind`, a stage's program; the insight's [`crate::insight::copies::Writer`]
/// is for stages that store alone).
pub(crate) struct Bound(bool);

impl Bound {
    #[inline]
    pub(crate) fn of(shader: &Arc<Shader>) -> Bound {
        if !on() {
            return Bound(false);
        }
        let set = BOUND.try_with(|b| match b.try_borrow_mut() {
            Ok(mut b) => {
                if !b.as_ref().is_some_and(|had| Arc::ptr_eq(had, shader)) {
                    *b = Some(shader.clone());
                }
                true
            }
            Err(_) => false,
        });
        Bound(set.unwrap_or(false))
    }
}

impl Drop for Bound {
    fn drop(&mut self) {
        if self.0 {
            let _ = BOUND.try_with(|b| {
                if let Ok(mut b) = b.try_borrow_mut() {
                    *b = None;
                }
            });
        }
    }
}

/// `f` with the program bound on this thread, if one is.
fn with_bound(f: impl FnOnce(Option<&Arc<Shader>>)) {
    let mut f = Some(f);
    let _ = BOUND.try_with(|b| {
        if let Ok(b) = b.try_borrow()
            && let Some(f) = f.take()
        {
            f(b.as_ref());
        }
    });
    if let Some(f) = f {
        f(None);
    }
}

/// A list was declared to read `len` bytes of `shadow` (`Shadow::refresh`).
#[inline]
pub(crate) fn card_reads(shadow: &Shadow, len: u64) {
    if !on() {
        return;
    }
    with_bound(|program| {
        count(shadow, |r| {
            r.n[n::READS] += 1;
            r.n[n::READ_BYTES] += len;
            r.readers.add(program, 1);
        });
    });
}

/// Shaders of a list were declared to write `len` bytes of `shadow`
/// (`Shadow::gpu_writes`: before what it does with it, so with
/// `VICTORY_WC_NO_BACK` and card-owned copies too).
#[inline]
pub(crate) fn card_writes(shadow: &Shadow, len: u64) {
    if !on() {
        return;
    }
    with_bound(|program| {
        count(shadow, |r| {
            r.n[n::WRITES] += 1;
            r.n[n::WRITE_BYTES] += len;
            r.writers.add(program, 1);
        });
    });
}

/// `shadow`'s range is read as `use_` ([`used`]: indirect arguments, a count).
#[inline]
pub(crate) fn used_as(shadow: &Shadow, use_: u8) {
    if !on() {
        return;
    }
    count(shadow, |r| r.used |= use_);
}

/// A write fault of the title's code at `code` opened the guarded block of
/// `at` (`crate::watch`'s handler, or a store it made beside the guard).
#[inline]
pub(crate) fn title_wrote(at: usize, code: usize) {
    if !on() {
        return;
    }
    count_spot(at as u64, |s| {
        s.faults += 1;
        s.fault_at = code;
    });
}

/// `len` bytes of title memory at `src` were read into a list's upload
/// memory (constants: `HostList::defer_fill`'s step).
#[inline]
pub(crate) fn filled(src: usize, len: usize) {
    if !on() {
        return;
    }
    count_spot(src as u64, |s| s.filled += len as u64);
}

/// A title buffer copy of `len` bytes from `src` to `dst`, done on the CPU at
/// submission (the console's card does it).
#[inline]
pub(crate) fn copied(dst: usize, src: usize, len: usize) {
    if !on() {
        return;
    }
    count_spot(src as u64, |s| s.copied_from += len as u64);
    count_spot(dst as u64, |s| s.copied_to += len as u64);
}

// ---------------------------------------------------------------------------
// The window: the copies lines' figures, these counts, the probe's ends.

/// What the copies lines counted of a range in the window
/// (`crate::insight::copies::flush`), in bytes and counts of the window.
#[derive(Clone, Copy, Default)]
pub(crate) struct Copied {
    pub(crate) key: Key,
    pub(crate) kind: u8,
    pub(crate) frames: u32,
    pub(crate) up: u64,
    pub(crate) refreshes: u64,
    pub(crate) known: u64,
    pub(crate) card: u64,
    pub(crate) fetched: u64,
    pub(crate) back: u64,
    pub(crate) same: u64,
    pub(crate) changed: u64,
    pub(crate) declared: u64,
}

/// What the probe found of a block in the window ([`probe::Ended`] added up).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Probed {
    /// Probes armed in it, and for how long in all (ms).
    pub(crate) probes: u64,
    pub(crate) armed_ms: u64,
    /// How they ended: the title's code read or wrote the page; other code
    /// did (ours, the driver's, the system's); the guards changed its
    /// protection (our own write, or a refresh); the kernel was about to
    /// write it for the title (file reads, DirectStorage); the title's
    /// mapping changed; no one touched it until the round ended; or its
    /// protection was not ours any more then.
    pub(crate) reads: u64,
    pub(crate) writes: u64,
    pub(crate) ours: u64,
    pub(crate) guards: u64,
    pub(crate) kernel: u64,
    pub(crate) mapping: u64,
    pub(crate) untouched: u64,
    pub(crate) lost: u64,
    /// The code address of the title's last read there, and of other code's.
    pub(crate) read_at: usize,
    pub(crate) ours_at: usize,
}

impl Probed {
    pub(crate) fn add(&mut self, end: &probe::Ended) {
        use probe::how;
        self.probes += 1;
        self.armed_ms += end.armed_ns / 1_000_000;
        match end.how {
            how::READ => {
                self.reads += 1;
                self.read_at = end.code;
            }
            how::WRITE => self.writes += 1,
            how::OURS => {
                self.ours += 1;
                self.ours_at = end.code;
            }
            how::GUARDS => self.guards += 1,
            how::KERNEL => self.kernel += 1,
            how::MAPPING => self.mapping += 1,
            how::UNTOUCHED => self.untouched += 1,
            _ => self.lost += 1,
        }
    }

    /// Probes that said something of the CPU: it read or wrote, or no one
    /// touched the page for the whole round.
    fn telling(&self) -> u64 {
        self.reads + self.writes + self.untouched
    }
}

/// The classes of [`classify`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Class {
    /// The card reads or writes it, the CPU does neither as far as seen: the
    /// card's memory.
    CardOnly,
    /// The CPU writes it and the card reads it, nothing else: an upload heap
    /// the CPU writes in the card's memory (ReBAR).
    CpuToCard,
    /// The card writes it and the CPU reads it, the CPU writes nothing:
    /// read-back memory.
    CardToCpu,
    /// Both write it, or both read it with neither writing: as today.
    Both,
    /// The CPU alone: the PC's memory, no copy.
    CpuOnly,
    /// Nothing seen.
    Untouched,
}

impl Class {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Class::CardOnly => "card_only",
            Class::CpuToCard => "cpu_writes_card_reads",
            Class::CardToCpu => "card_writes_cpu_reads",
            Class::Both => "both",
            Class::CpuOnly => "cpu_only",
            Class::Untouched => "untouched",
        }
    }
}

/// A block's class from who was seen to touch it: the CPU writing and
/// reading, the card writing and reading.
pub(crate) fn classify(
    cpu_writes: bool,
    cpu_reads: bool,
    card_writes: bool,
    card_reads: bool,
) -> Class {
    match (cpu_writes, cpu_reads, card_writes, card_reads) {
        (false, false, false, false) => Class::Untouched,
        (_, _, false, false) => Class::CpuOnly,
        (false, false, _, _) => Class::CardOnly,
        (true, false, false, true) => Class::CpuToCard,
        (false, true, true, _) => Class::CardToCpu,
        _ => Class::Both,
    }
}

/// A block of the window, all that is known of it.
#[derive(Clone, Default)]
struct Row {
    copied: Copied,
    rec: Rec,
    spot: Spot,
    probed: Probed,
}

impl Row {
    /// Bytes the CPU was seen to write: what refreshes took up of watched
    /// memory, less what came back unchanged (our landing's own bytes).
    /// Unwatched memory is copied whole whatever was written: not counted.
    fn cpu_bytes(&self) -> u64 {
        if self.rec.path & path::UNWATCHED != 0 {
            return 0;
        }
        self.copied.up.saturating_sub(self.copied.same)
    }

    fn cpu_writes(&self) -> bool {
        self.cpu_bytes() > 0
            || self.spot.faults > 0
            || self.probed.writes > 0
            || self.copied.changed > 0
    }

    fn cpu_reads(&self) -> bool {
        self.probed.reads > 0
    }

    fn card_writes(&self) -> bool {
        self.rec.n[n::WRITES] > 0
            || self.copied.declared > 0
            || self.copied.back > 0
            || self.spot.copied_to > 0
    }

    fn card_reads(&self) -> bool {
        self.rec.n[n::READS] > 0
            || self.copied.refreshes + self.copied.known > 0
            || self.spot.filled > 0
            || self.spot.copied_from > 0
    }

    fn class(&self) -> Class {
        classify(
            self.cpu_writes(),
            self.cpu_reads(),
            self.card_writes(),
            self.card_reads(),
        )
    }

    /// Bytes moved for it in the window: up, to the card, fetched back, and
    /// what was declared read and written.
    fn traffic(&self) -> u64 {
        self.copied.up
            + self.copied.card
            + self.copied.fetched
            + self.rec.n[n::WRITE_BYTES]
            + self.spot.filled
            + self.spot.copied_to
    }
}

/// The window's counts so far.
#[derive(Default)]
struct Window {
    recs: HashMap<Key, Rec, BuildHasherDefault<AddressHash>>,
    spots: HashMap<u64, Spot, BuildHasherDefault<AddressHash>>,
}

impl Window {
    fn merge(&mut self, taken: Taken) {
        for (key, rec) in taken.recs {
            self.recs.entry(key).or_default().merge(rec);
        }
        for (block, spot) in taken.spots {
            self.spots.entry(block).or_default().merge(spot);
        }
    }

    /// The rows: the copies' ranges, the ranges counted here, the probe's
    /// ranges; then the spots, each in the rows over its block, or in a row of
    /// the resource or allocation it lies in.
    fn rows(
        self,
        copies: Vec<Copied>,
        ended: &[probe::Ended],
        registry: Option<&Registry>,
    ) -> Vec<(Key, Row)> {
        let mut rows: HashMap<Key, Row, BuildHasherDefault<AddressHash>> = HashMap::default();
        for c in copies {
            rows.entry(c.key).or_default().copied = c;
        }
        for (key, rec) in self.recs {
            rows.entry(key).or_default().rec.merge(rec);
        }
        for end in ended {
            rows.entry(end.key).or_default().probed.add(end);
        }
        let mut spots: Vec<(u64, Spot)> = self.spots.into_iter().collect();
        spots.sort_unstable_by_key(|s| s.0);
        // Each row takes the spots of its blocks (one look for where they
        // begin); a spot no row is over goes to what holds it.
        let mut covered = vec![false; spots.len()];
        for (&(at, len), row) in rows.iter_mut() {
            let (first, last) = (at / BLOCK, (at + len.max(1) - 1) / BLOCK);
            let from = spots.partition_point(|s| s.0 < first);
            for (k, (block, spot)) in spots.iter().enumerate().skip(from) {
                if *block > last {
                    break;
                }
                row.spot.merge(*spot);
                covered[k] = true;
            }
        }
        let mut alone: HashMap<Key, Spot, BuildHasherDefault<AddressHash>> = HashMap::default();
        for ((block, spot), covered) in spots.into_iter().zip(covered) {
            if covered {
                continue;
            }
            let from = block * BLOCK;
            let key = registry
                .and_then(|r| {
                    r.made_at((from, 1))
                        .map(|(k, _)| k)
                        .or_else(|| r.asked_at(from).map(|(start, a)| (start, a.len)))
                })
                .unwrap_or((from, BLOCK));
            alone.entry(key).or_default().merge(spot);
        }
        for (key, spot) in alone {
            rows.entry(key).or_default().spot.merge(spot);
        }
        let mut out: Vec<(Key, Row)> = rows.into_iter().collect();
        out.sort_unstable_by_key(|(key, _)| *key);
        out
    }
}

/// The window's counts between [`window`]s.
static OPEN: Mutex<Option<Window>> = Mutex::new(None);

/// How many blocks a window's lines name by traffic, and at most how many
/// more the probe looked at.
const TOP: usize = 20;
const PROBED_MORE: usize = 12;

/// The ranges the probe looks at next: those the card writes first, then
/// those it reads, by bytes.
const CANDIDATES: usize = 64;

/// The window's lines: `frames` frames, the copies lines' ranges `copies`
/// (`crate::insight::copies::flush`, when its window ends), and what was
/// counted here since the last.
pub(crate) fn window(copies: Vec<Copied>, frames: f64) {
    if !on() {
        return;
    }
    let taken = std::mem::take(&mut *PUBLISHED.lock().unwrap_or_else(|e| e.into_inner()));
    let mut w = OPEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    for taken in taken {
        w.merge(taken);
    }
    let ended = probe::drain();
    // (Of the spots as counted: a row over another's blocks takes them too.)
    let spots = w.spots.values().fold(Spot::default(), |mut all, s| {
        all.merge(*s);
        all
    });
    let (rows, counts) = {
        let registry = REGISTRY.read().unwrap_or_else(|e| e.into_inner());
        let counts = registry.as_ref().map_or([0; 4], |r| {
            [r.allocations, r.allocated, r.resources, r.dropped]
        });
        (w.rows(copies, &ended, registry.as_ref()), counts)
    };
    if mode() >= 2 {
        probe::candidates(candidates(&rows));
        probe::start();
    }
    // (The registry's lock is taken for each name alone.)
    let name = |key: Key| {
        REGISTRY
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or_else(Default::default, |r| r.name(key))
    };
    let lines = lines(&rows, frames, counts, spots, &name, &probe::stats());
    for line in lines {
        tracing::info!("{line}");
    }
}

/// The probe's next ranges ([`CANDIDATES`]): of the rows the card writes
/// (by bytes declared and fetched back), then of those it reads (by bytes
/// up), those [`probe::may_probe`] allows; and whether each is a window
/// (else a title buffer, which the probe finds alive before it arms a page
/// of it).
fn candidates(rows: &[(Key, Row)]) -> Vec<(Key, bool)> {
    let mut writes: Vec<(&Key, u64, bool)> = Vec::new();
    let mut reads: Vec<(&Key, u64, bool)> = Vec::new();
    for (key, row) in rows {
        let path = row.rec.path | row_kind_path(row);
        if !probe::may_probe(*key, path) {
            continue;
        }
        let window = path & path::WINDOW != 0;
        if row.card_writes() {
            writes.push((
                key,
                row.rec.n[n::WRITE_BYTES] + row.copied.fetched + 1,
                window,
            ));
        } else if row.card_reads() {
            reads.push((key, row.copied.up + row.rec.n[n::READ_BYTES] + 1, window));
        }
    }
    writes.sort_by_key(|e| std::cmp::Reverse(e.1));
    reads.sort_by_key(|e| std::cmp::Reverse(e.1));
    writes
        .into_iter()
        .chain(reads)
        .take(CANDIDATES)
        .map(|(k, _, window)| (*k, window))
        .collect()
}

/// The path bits the copies lines' kind says of a row counted only there.
fn row_kind_path(row: &Row) -> u16 {
    if row.rec.path != 0 {
        0
    } else {
        path(row.copied.kind, false, false, 0)
    }
}

/// The window's lines from its rows.
fn lines(
    rows: &[(Key, Row)],
    frames: f64,
    [allocations, allocated, resources, dropped]: [u64; 4],
    spot: Spot,
    name: &dyn Fn(Key) -> (String, String),
    probe: &probe::Stats,
) -> Vec<String> {
    let frames = frames.max(1.0);
    let whole = frames.round() as u64;
    let mb = |bytes: u64| bytes as f64 / 1e6 / frames;
    let per = |count: u64| count as f64 / frames;
    let mut classes: BTreeMap<Class, (u64, u64, u64)> = BTreeMap::new();
    let mut probed = Probed::default();
    for (key, row) in rows {
        let c = classes.entry(row.class()).or_default();
        c.0 += 1;
        c.1 += key.1;
        c.2 += row.traffic();
        let p = &row.probed;
        for (a, b) in [
            (&mut probed.probes, p.probes),
            (&mut probed.armed_ms, p.armed_ms),
            (&mut probed.reads, p.reads),
            (&mut probed.writes, p.writes),
            (&mut probed.ours, p.ours),
            (&mut probed.guards, p.guards),
            (&mut probed.kernel, p.kernel),
            (&mut probed.mapping, p.mapping),
            (&mut probed.untouched, p.untouched),
            (&mut probed.lost, p.lost),
        ] {
            *a += b;
        }
    }
    let class_text: Vec<String> = classes
        .iter()
        .map(|(class, (n, bytes, traffic))| {
            format!("{}={n}/{}/{:.3}", class.text(), bytes >> 20, mb(*traffic))
        })
        .collect();
    let mut lines = vec![format!(
        "insight memory: window frames={whole} blocks={} classes={} faults={:.1} fill_mb={:.3} probes={} armed_ms={} cpu_reads={} \
         cpu_writes={} ours={} guards={} kernel={} mapping={} untouched={} lost={} rounds={} refused={} skipped={} allocations={allocations} \
         allocated_mb={} resources={resources} resources_dropped={dropped} held={} dropped={}",
        rows.len(),
        class_text.join(","),
        per(spot.faults),
        mb(spot.filled),
        probed.probes,
        probed.armed_ms,
        probed.reads,
        probed.writes,
        probed.ours,
        probed.guards,
        probed.kernel,
        probed.mapping,
        probed.untouched,
        probed.lost,
        probe.rounds,
        probe.refused,
        probe.skipped,
        allocated >> 20,
        HELD.load(Ordering::Relaxed),
        DROPPED.load(Ordering::Relaxed),
    )];
    // The blocks first by traffic, then those the probe told something of.
    let mut order: Vec<usize> = (0..rows.len())
        .filter(|&i| rows[i].1.traffic() > 0 || rows[i].1.spot.faults > 0)
        .collect();
    order.sort_by_key(|&i| std::cmp::Reverse((rows[i].1.traffic(), rows[i].1.spot.faults)));
    order.truncate(TOP);
    let mut more: Vec<usize> = (0..rows.len())
        .filter(|&i| rows[i].1.probed.probes > 0 && !order.contains(&i))
        .collect();
    more.sort_by_key(|&i| {
        std::cmp::Reverse((
            rows[i].1.probed.reads + rows[i].1.probed.writes,
            rows[i].1.probed.telling(),
        ))
    });
    more.truncate(PROBED_MORE);
    for i in order.into_iter().chain(more) {
        let ((at, len), row) = &rows[i];
        let (made, asked) = name((*at, *len));
        let c = &row.copied;
        let p = &row.probed;
        let mut text = format!(
            "insight memory: block at={at:#x} len={len:#x} class={} path={} frames={}/{whole} up_mb={:.3} cpu_mb={:.3} card_mb={:.3} \
             fetched_mb={:.3} back_mb={:.3} declared_mb={:.3} reads={:.1} read_mb={:.3} writes={:.1} write_mb={:.3} faults={:.1} \
             fill_mb={:.3} copy_from_mb={:.3} copy_to_mb={:.3} probes={} armed_ms={} cpu_reads={} cpu_writes={} ours={} guards={} \
             kernel={} mapping={} untouched={} lost={}",
            row.class().text(),
            path_text(row.rec.path | row_kind_path(row)),
            u64::from(c.frames).min(whole.max(1)),
            mb(c.up),
            mb(row.cpu_bytes()),
            mb(c.card),
            mb(c.fetched),
            mb(c.back),
            mb(c.declared),
            per(row.rec.n[n::READS]),
            mb(row.rec.n[n::READ_BYTES]),
            per(row.rec.n[n::WRITES]),
            mb(row.rec.n[n::WRITE_BYTES]),
            per(row.spot.faults),
            mb(row.spot.filled),
            mb(row.spot.copied_from),
            mb(row.spot.copied_to),
            p.probes,
            p.armed_ms,
            p.reads,
            p.writes,
            p.ours,
            p.guards,
            p.kernel,
            p.mapping,
            p.untouched,
            p.lost,
        );
        let used = used_text(
            row.rec.used
                | if row.spot.filled > 0 {
                    used::CONSTANTS
                } else {
                    0
                },
        );
        if !used.is_empty() {
            text.push_str(&format!(" used={used}"));
        }
        for (key, at) in [
            ("read_at", p.read_at),
            ("ours_at", p.ours_at),
            ("fault_at", row.spot.fault_at),
        ] {
            if at != 0 {
                text.push_str(&format!(" {key}={}", probe::code_name(at)));
            }
        }
        if !made.is_empty() {
            text.push_str(&format!(" name=\"{made}\""));
        }
        if !asked.is_empty() {
            text.push_str(&format!(" in=\"{asked}\""));
        }
        if row.rec.readers.any() {
            text.push_str(&format!(" readers=\"{}\"", row.rec.readers.text()));
        }
        if row.rec.writers.any() {
            text.push_str(&format!(" writers=\"{}\"", row.rec.writers.text()));
        }
        lines.push(text);
    }
    lines
}

/// What a block is used as, as the lines say it.
fn used_text(bits: u8) -> String {
    const NAMES: [(u8, &str); 5] = [
        (used::ARGUMENTS, "indirect-arguments"),
        (used::COUNT, "indirect-count"),
        (used::COPY_SOURCE, "copy-source"),
        (used::COPY_DESTINATION, "copy-destination"),
        (used::CONSTANTS, "constants"),
    ];
    NAMES
        .iter()
        .filter(|(bit, _)| bits & bit != 0)
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_has_two_modes_and_is_off_unless_set() {
        assert_eq!(mode_of(None), 0);
        assert_eq!(mode_of(Some("0")), 0);
        assert_eq!(mode_of(Some(" ")), 0);
        assert_eq!(mode_of(Some("counts")), 1);
        assert_eq!(mode_of(Some("1")), 2);
        assert_eq!(mode_of(Some("probe")), 2);
        // Off (this thread's test setting is unset): the hooks count nothing.
        assert!(!on());
        title_wrote(0x9_0000_0000, 0x1400_0000);
        filled(0x9_0000_0000, 64);
        LOCAL.with(|l| assert!(l.borrow().spots.is_empty()));
    }

    #[test]
    fn classes_follow_who_touches_a_block() {
        use Class::*;
        // (cpu writes, cpu reads, card writes, card reads)
        assert_eq!(classify(false, false, false, false), Untouched);
        assert_eq!(classify(true, false, false, false), CpuOnly);
        assert_eq!(classify(true, true, false, false), CpuOnly);
        assert_eq!(classify(false, false, true, false), CardOnly);
        assert_eq!(classify(false, false, true, true), CardOnly);
        assert_eq!(classify(false, false, false, true), CardOnly);
        assert_eq!(classify(true, false, false, true), CpuToCard);
        assert_eq!(classify(false, true, true, false), CardToCpu);
        assert_eq!(classify(false, true, true, true), CardToCpu);
        assert_eq!(classify(true, false, true, true), Both);
        assert_eq!(classify(true, true, true, true), Both);
        assert_eq!(classify(false, true, false, true), Both);
        assert_eq!(classify(true, true, false, true), Both);
    }

    fn registry() -> Registry {
        let mut r = Registry::default();
        r.asked.insert(
            0x9_4800_0000,
            Asked {
                len: 0x4000_0000,
                kind: 0x2000_3000,
                flags: 3,
                protect: 0x2404,
                pages: false,
            },
        );
        r.asked.insert(
            0x2_0000_0000,
            Asked {
                len: 0x1_0000_0000,
                kind: 0x6000_2000,
                flags: 3,
                protect: 0x1,
                pages: true,
            },
        );
        r.made.insert(
            (0x9_4810_0000, 0x10_0000),
            Made {
                what: what::BUFFER | what::UNORDERED,
                call: "committed",
                shape: [0; 3],
            },
        );
        r.made.insert(
            (0x9_4800_0000, 0x400_0000),
            Made {
                what: what::HEAP,
                call: "heap",
                shape: [0; 3],
            },
        );
        r.made.insert(
            (0x2_0001_0000, 0x80_0000),
            Made {
                what: what::TEXTURE | what::TARGET,
                call: "at an address",
                shape: [1920, 1080, 28],
            },
        );
        r
    }

    #[test]
    fn a_block_is_named_by_what_was_placed_there_and_where() {
        let r = registry();
        let (made, asked) = r.name((0x9_4810_0000, 0x10_0000));
        assert_eq!(made, "buffer, unordered access (committed)");
        assert_eq!(
            asked,
            "XMemVirtualAlloc 1024 MB at 0x948000000, kind 0x20003000, flags 0x3, protection 0x2404, write-combined"
        );
        // Inside a resource: the smallest that holds it.
        let (made, _) = r.name((0x9_4810_0100, 0x100));
        assert_eq!(made, "in a buffer, unordered access (committed)");
        let (made, _) = r.name((0x9_4820_0000, 0x1000));
        assert_eq!(made, "in a heap (heap)");
        let (made, asked) = r.name((0x2_0001_0000, 0x80_0000));
        assert_eq!(made, "texture 1920x1080 f28, render target (at an address)");
        assert!(
            asked.starts_with("page reservation 4096 MB at 0x200000000"),
            "{asked}"
        );
        // Outside everything: nothing to say.
        assert_eq!(r.name((0x10_0000, 0x1000)), (String::new(), String::new()));
    }

    #[test]
    fn the_path_says_how_today_s_path_handles_a_block() {
        use crate::insight::copies as c;
        assert_eq!(
            path_text(path(c::CARD, true, true, 3)),
            "card-copy,write-combined,card-owned,guards"
        );
        assert_eq!(
            path_text(path(c::WINDOW, false, false, 1)),
            "host-copy,window,write-watch"
        );
        assert_eq!(
            path_text(path(c::WINDOW | c::MAPPED, false, false, 2)),
            "window,mapped,unwatched"
        );
        assert_eq!(path_text(path(c::IN_PLACE, false, false, 0)), "in-place");
    }

    /// A thread's counts as the hooks make them.
    fn local_with(f: impl FnOnce(&mut Local)) -> Local {
        let mut local = Local::default();
        f(&mut local);
        local
    }

    #[test]
    fn counts_are_merged_and_cpu_work_lands_in_the_rows_over_it() {
        const RING: Key = (0x9_4800_0000, 0x400_0000);
        const SMALL: Key = (0x9_9870_0000, 0x1_0000);
        let mut one = local_with(|l| {
            l.frame = 7;
            let r = l.rec(RING, || path::CARD_COPY | path::GUARDS, 7);
            r.n[n::READS] += 3;
            r.n[n::READ_BYTES] += 3 << 20;
            r.readers.add(None, 3);
            let s = l.spot(RING.0 + 0x1_2345, 7);
            s.faults += 2;
            s.fault_at = 0x1_4000_1000;
        });
        let mut two = local_with(|l| {
            l.frame = 8;
            let r = l.rec(SMALL, || path::HOST_COPY | path::WATCHED, 8);
            r.n[n::WRITES] += 1;
            r.n[n::WRITE_BYTES] += 4096;
            r.writers.add(None, 1);
            // Constants read beside every range: a block of its own allocation.
            l.spot(0x9_0000_0000, 8).filled += 256;
            l.spot(RING.0 + 0x1_0000, 8).faults += 1;
        });
        let mut out = Vec::new();
        one.publish_into(&mut out);
        two.publish_into(&mut out);
        assert!(one.recs.is_empty() && one.spots.is_empty() && one.last.is_none());
        let mut w = Window::default();
        for taken in out {
            w.merge(taken);
        }
        let mut reg = registry();
        reg.asked.insert(
            0x9_0000_0000,
            Asked {
                len: 0x100_0000,
                kind: 0x3000,
                flags: 3,
                protect: 4,
                pages: false,
            },
        );
        let copies = vec![Copied {
            key: RING,
            up: 5 << 20,
            same: 1 << 20,
            refreshes: 4,
            frames: 2,
            ..Copied::default()
        }];
        let ended = vec![probe::Ended {
            key: SMALL,
            page: SMALL.0 as usize,
            how: probe::how::READ,
            code: 0x1_4000_2000,
            armed_ns: 3_000_000,
        }];
        let rows = w.rows(copies, &ended, Some(&reg));
        let get = |key: Key| &rows.iter().find(|r| r.0 == key).unwrap().1;
        let ring = get(RING);
        // Both blocks' faults are the ring's (the ring is over both).
        assert_eq!((ring.spot.faults, ring.spot.fault_at), (3, 0x1_4000_1000));
        assert_eq!(ring.cpu_bytes(), 4 << 20);
        assert_eq!(ring.class(), Class::CpuToCard);
        let small = get(SMALL);
        assert_eq!(
            (
                small.probed.reads,
                small.probed.read_at,
                small.probed.armed_ms
            ),
            (1, 0x1_4000_2000, 3)
        );
        assert_eq!(small.class(), Class::CardToCpu);
        // The constants beside them: the allocation's row.
        let alone = get((0x9_0000_0000, 0x100_0000));
        assert_eq!(alone.spot.filled, 256);
        assert_eq!(alone.class(), Class::CardOnly);
        let spots = Spot {
            faults: 3,
            filled: 256,
            ..Spot::default()
        };
        let lines = lines(
            &rows,
            2.0,
            [reg.allocations, reg.allocated, reg.resources, reg.dropped],
            spots,
            &|key| reg.name(key),
            &probe::Stats::default(),
        );
        assert!(
            lines[0].starts_with("insight memory: window frames=2 blocks=3 classes="),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("card_only=1/16/0.000,"), "{}", lines[0]);
        assert!(lines[0].contains(" faults=1.5 "), "{}", lines[0]);
        assert!(
            lines[0].contains(" probes=1 armed_ms=3 cpu_reads=1 "),
            "{}",
            lines[0]
        );
        let ring_line = lines
            .iter()
            .find(|l| l.contains("at=0x948000000 len=0x4000000"))
            .unwrap();
        assert!(
            ring_line.contains(" class=cpu_writes_card_reads path=card-copy,guards frames=2/2 "),
            "{ring_line}"
        );
        assert!(
            ring_line.contains(" up_mb=2.621 cpu_mb=2.097 "),
            "{ring_line}"
        );
        // (Code no module holds is named by its address.)
        assert!(ring_line.contains(" fault_at=0x140001000"), "{ring_line}");
        assert!(ring_line.contains(" name=\"heap (heap)\""), "{ring_line}");
        assert!(
            ring_line.contains(" readers=\"no program x3\""),
            "{ring_line}"
        );
        let small_line = lines.iter().find(|l| l.contains("at=0x998700000")).unwrap();
        assert!(
            small_line.contains(" class=card_writes_cpu_reads "),
            "{small_line}"
        );
        assert!(small_line.contains(" read_at=0x140002000"), "{small_line}");
        assert!(
            small_line.contains(" writers=\"no program x1\""),
            "{small_line}"
        );
        let alone_line = lines.iter().find(|l| l.contains("at=0x900000000")).unwrap();
        assert!(alone_line.contains(" used=constants"), "{alone_line}");
    }

    #[test]
    fn unwatched_memory_tells_no_cpu_writes_by_its_bytes_up() {
        let row = Row {
            copied: Copied {
                up: 20 << 20,
                refreshes: 10,
                ..Copied::default()
            },
            rec: Rec {
                path: path::CARD_COPY | path::UNWATCHED,
                ..Rec::default()
            },
            ..Row::default()
        };
        assert_eq!(row.cpu_bytes(), 0);
        assert_eq!(row.class(), Class::CardOnly);
    }

    #[test]
    fn the_probe_s_candidates_are_card_written_first() {
        let mk = |read: u64, write: u64| Row {
            rec: Rec {
                path: path::HOST_COPY | path::WATCHED,
                n: [u64::from(read > 0), read, u64::from(write > 0), write],
                ..Rec::default()
            },
            ..Row::default()
        };
        let rows = vec![
            ((0x1_0000_0000, 1 << 20), mk(10 << 20, 0)),
            ((0x2_0000_0000, 1 << 20), mk(0, 1 << 10)),
            ((0x3_0000_0000, 1 << 20), mk(0, 1 << 20)),
            // Too small for a page of its own: never probed.
            ((0x4_0000_0100, 0x100), mk(0, 1 << 30)),
        ];
        // (Only with the probe asked for.)
        assert!(candidates(&rows).is_empty());
        MODE_IN_TEST.set(2);
        let got = candidates(&rows);
        MODE_IN_TEST.set(0);
        assert_eq!(
            got,
            vec![
                ((0x3_0000_0000, 1 << 20), false),
                ((0x2_0000_0000, 1 << 20), false),
                ((0x1_0000_0000, 1 << 20), false)
            ]
        );
    }
}
