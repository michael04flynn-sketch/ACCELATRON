//! The view map (`VICTORY_VIEW_MAP`): title view slots past those a host view
//! heap keeps in place get host slots of their own, by pages of
//! [`PAGE`] slots, where there is room.
//!
//! The RTX 5060 Ti takes a shader-visible view heap of 1,000,000 views and
//! no more (driver 621.14, measured); the title's heap has 1,245,184 slots.
//! Without the map the host keeps its slots 0 to 737,853 in place and the
//! rest have no host slot: tables there are made afresh in the dynamic
//! slots, and a view a shader picks there by an index it computes reads
//! null (`VICTORY_VIEW_PICK_NULL`): textures at title slots 742,955 to
//! 1,221,832, 60,149 reads in run 2026-11-28-02-43-55 (people, cables,
//! shadows).
//!
//! With the map a host view heap is, in host slots:
//! - the title's slots kept in place, `0..in_place` (a whole number of
//!   pages, from what the dynamic slots leave of the heap);
//! - the pool, `in_place..in_place + pool`: whole pages given to title pages
//!   past `in_place` when the host first makes a view there (a record the
//!   title writes there that no draw's table holds, a texture or buffer the
//!   passes for views picked by index bring up to date);
//! - the dynamic slots, then the heap's null slot.
//!
//! A shader that picks a view by index reads its page's entry of the map
//! (`victory_shader::emit::VIEW_MAP`, in the buffer of strides) and adds the
//! slot's place in the page; a page with no host slots gives the null slot.
//! Tables are given as host slots where their title slots lie in one run of
//! host slots, else made afresh in the dynamic slots, as before. A page,
//! once given, stays the title page's: what lies in the pool is never
//! anything else's, and a list that reads it never finds it changed under
//! it. When the pool is empty a page is refused, and its slots read null as
//! they did; that is counted.
//!
//! Title pages next to each other get host pages next to each other where
//! that can be ([`ViewMap::place`]), so that a table across their border
//! stays one run.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// Bits of a title slot below its page.
pub(crate) const SHIFT: u32 = victory_shader::emit::VIEW_MAP_SHIFT;
/// Slots of a page.
pub(crate) const PAGE: u32 = 1 << SHIFT;
/// A page without host slots.
const NONE: u32 = u32::MAX;

/// Where a host view heap's parts lie, in host slots ([`ViewMap`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    /// Title slots kept in place, from 0: a multiple of [`PAGE`] where the
    /// title's slots go past them (else all of them).
    pub(crate) in_place: u32,
    /// The title's slots (the map's): those from `in_place` on have host
    /// slots only where a page was given.
    pub(crate) title: u32,
    /// Host slots of the pool, from `in_place`: a multiple of [`PAGE`].
    pub(crate) pool: u32,
    /// The first dynamic slot, and how many there are.
    pub(crate) dynamic: u32,
    pub(crate) dynamic_count: u32,
    /// The heap's null slot (past the dynamic slots), which a page without
    /// host slots reads.
    pub(crate) null: u32,
}

impl Layout {
    /// The layout of a host heap whose null slot is `null`, for a title heap
    /// of `title` slots, with `dynamic` dynamic slots asked for and a pool of
    /// `pool` slots asked for (rounded up to pages). The title's slots in
    /// place are those the dynamic slots leave, rounded up to a page (the
    /// dynamic slots give the rest); the pool comes out of the dynamic slots,
    /// at most what leaves `least` of them, and no more than the title's
    /// pages past the slots in place. A title heap that fits whole has no
    /// pool. Pure, for testing.
    pub(crate) fn new(null: u32, title: u32, dynamic: u32, pool: u32, least: u32) -> Layout {
        let title = title.min(victory_shader::emit::VIEW_MAP_PAGES.saturating_sub(1) * PAGE);
        let in_place = null.saturating_sub(dynamic).next_multiple_of(PAGE).min(null);
        if title <= in_place {
            // Everything in place, the dynamic slots right after the title's,
            // as without the map.
            let dynamic_count = null.saturating_sub(title).min(dynamic);
            return Layout { in_place: title, title, pool: 0, dynamic: title, dynamic_count, null };
        }
        let left = null - in_place;
        let wanted = (title - in_place).next_multiple_of(PAGE);
        let most = left.saturating_sub(least) / PAGE * PAGE;
        let pool = pool.min(wanted).next_multiple_of(PAGE).min(most);
        Layout { in_place, title, pool, dynamic: in_place + pool, dynamic_count: left - pool, null }
    }

    /// Pages of the pool.
    fn pool_pages(&self) -> u32 {
        self.pool / PAGE
    }
}

/// What asked for a page ([`ViewMap::grant`]), for the counts of the log's
/// line: what took the pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cause {
    /// The title wrote a view there (a descriptor call, or a record the
    /// sync of copied records found) that no draw's table holds.
    Written = 0,
    /// A draw or a pass made it for a draw: the pass over buffers a shader
    /// picks from the whole heap, a table read in place.
    Draw = 1,
    /// The pass over textures picked by index, with the texture's memory
    /// there.
    Textures = 2,
}

/// What [`ViewMap::grant`] did for a slot's page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grant {
    /// The page has host slots: the slot's.
    Slot(u32),
    /// The page was given its host slots now, the first from this one: the
    /// slot's is in the page as above. The map's entry is to be written.
    New { slot: u32, page: u32, first: u32 },
    /// No room: the page has no host slots.
    Refused,
}

/// The title's pages past those in place and the host pages they were given
/// ([`Layout`] says where).
pub(crate) struct ViewMap {
    pub(crate) layout: Layout,
    /// By title page from `in_place / PAGE` on: the host slot of its first
    /// slot, or [`NONE`].
    pages: Box<[AtomicU32]>,
    /// Which pages of the pool are given, under which the pages are given.
    pub(super) pool: Mutex<Vec<bool>>,
    /// Title pages refused (bits, by page from `in_place / PAGE`): asked
    /// without the lock. A page refused stays so: the pool only fills (no
    /// page is given back), and a page is refused only when it is full.
    refused_pages: Box<[AtomicU64]>,
    /// Since the start: pages given, by [`Cause`]; pages refused.
    given: [AtomicU32; 3],
    refused: AtomicU32,
    /// Since the last frame line ([`ViewMap::take_counts`]): views made at
    /// title slots past those in place, makes refused for want of room.
    made: AtomicU64,
    unmade: AtomicU64,
}

impl ViewMap {
    pub(crate) fn new(layout: Layout) -> ViewMap {
        let far = layout.title.saturating_sub(layout.in_place).div_ceil(PAGE) as usize;
        ViewMap {
            layout,
            pages: (0..far).map(|_| AtomicU32::new(NONE)).collect(),
            pool: Mutex::new(vec![false; layout.pool_pages() as usize]),
            refused_pages: (0..far.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            given: [const { AtomicU32::new(0) }; 3],
            refused: AtomicU32::new(0),
            made: AtomicU64::new(0),
            unmade: AtomicU64::new(0),
        }
    }

    /// The host slot of slot `index` of the host heap's own numbering:
    /// title slots `0..title` (in place, or in a page given; `None`: in a
    /// page with none), then the dynamic slots from `title` on.
    pub(crate) fn host_of(&self, index: u32) -> Option<u32> {
        let l = &self.layout;
        if index >= l.title {
            let at = index - l.title;
            return (at < l.dynamic_count).then(|| l.dynamic + at);
        }
        if index < l.in_place {
            return Some(index);
        }
        let first = self.pages[((index - l.in_place) >> SHIFT) as usize].load(std::sync::atomic::Ordering::Acquire);
        (first != NONE).then(|| first + (index & (PAGE - 1)))
    }

    /// Whether title slot `index` lies past the slots in place (inside the
    /// title's heap).
    pub(crate) fn far(&self, index: u32) -> bool {
        (self.layout.in_place..self.layout.title).contains(&index)
    }

    /// The host slot of title slot `index`, its page given host slots now if
    /// it has none and the pool has room (`cause` asked for it).
    /// `publish(page, first)` writes the map's entry of a page given now,
    /// before any other thread finds the page given.
    ///
    /// A page given or refused is told without the pool's lock (its entry,
    /// its refused bit): a slot of a page refused is asked for again by every
    /// draw and pass that comes by it, from the recording threads at once.
    pub(crate) fn grant(&self, index: u32, cause: Cause, publish: impl FnOnce(u32, u32)) -> Grant {
        if let Some(slot) = self.host_of(index) {
            return Grant::Slot(slot);
        }
        if !self.far(index) {
            return Grant::Refused;
        }
        let page = (index - self.layout.in_place) >> SHIFT;
        let (word, bit) = (page as usize / 64, 1u64 << (page % 64));
        if self.refused_pages[word].load(Relaxed) & bit != 0 {
            self.unmade.fetch_add(1, Relaxed);
            return Grant::Refused;
        }
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        // Given meanwhile by another thread.
        if let Some(slot) = self.host_of(index) {
            return Grant::Slot(slot);
        }
        let Some(at) = self.place(&pool, page) else {
            // (Under the lock: a page refused once is so before the lock is
            // let go, for whoever takes it next.)
            if self.refused_pages[word].fetch_or(bit, Relaxed) & bit == 0 {
                self.refused.fetch_add(1, Relaxed);
            }
            drop(pool);
            self.unmade.fetch_add(1, Relaxed);
            return Grant::Refused;
        };
        pool[at] = true;
        let first = self.layout.in_place + at as u32 * PAGE;
        let title_page = (self.layout.in_place >> SHIFT) + page;
        publish(title_page, first);
        self.pages[page as usize].store(first, std::sync::atomic::Ordering::Release);
        self.given[cause as usize].fetch_add(1, Relaxed);
        Grant::New { slot: first + (index & (PAGE - 1)), page: title_page, first }
    }

    /// The pool page for title page `page` (counted from `in_place`), of the
    /// free ones in `pool`: right after the host page of the title page
    /// before it, or right before that of the title page after it, where
    /// those are free; else the middle of the longest run of free pages, so
    /// that the pages around it have room on both sides. `None`: the pool is
    /// full.
    fn place(&self, pool: &[bool], page: u32) -> Option<usize> {
        let pool_page = |first: u32| {
            let at = first.checked_sub(self.layout.in_place)? / PAGE;
            ((at as usize) < pool.len()).then_some(at as usize)
        };
        let host_page = |title: u32| -> Option<u32> {
            // (The page before the first past the slots in place is in place.)
            match title.checked_sub(self.layout.in_place >> SHIFT) {
                None => Some(title * PAGE),
                Some(at) => self.pages.get(at as usize).map(|p| p.load(Relaxed)).filter(|&p| p != NONE),
            }
        };
        let title = (self.layout.in_place >> SHIFT) + page;
        let after = title.checked_sub(1).and_then(host_page).and_then(|first| pool_page(first + PAGE));
        let before = host_page(title + 1).and_then(|first| first.checked_sub(PAGE)).and_then(pool_page);
        if let Some(at) = after.filter(|&at| !pool[at]).or(before.filter(|&at| !pool[at])) {
            return Some(at);
        }
        let (mut best, mut run) = (None::<(usize, usize)>, None::<usize>);
        for at in 0..=pool.len() {
            match (pool.get(at).copied(), run) {
                (Some(false), None) => run = Some(at),
                (Some(false), Some(_)) => {}
                (_, Some(start)) => {
                    if best.is_none_or(|(_, len)| at - start > len) {
                        best = Some((start, at - start));
                    }
                    run = None;
                }
                (_, None) => {}
            }
        }
        best.map(|(start, len)| start + len / 2)
    }

    /// The host slot of title slot `first` if title slots `first..=last` lie
    /// in one run of host slots (in place, or in pages given one after
    /// another); `None` if not, or if one of them has none.
    pub(crate) fn run(&self, first: u32, last: u32) -> Option<u32> {
        let host = self.host_of(first)?;
        if last <= first || last < self.layout.in_place {
            return Some(host);
        }
        if last >= self.layout.title {
            return None;
        }
        // Each page's first slot where the run would have it.
        let mut page = first & !(PAGE - 1);
        while page <= last {
            let at = page.max(first);
            if self.host_of(at)? != host + (at - first) {
                return None;
            }
            page += PAGE;
        }
        Some(host)
    }

    /// The map's entry for title page `page` (of all of them): the host slot
    /// of its first slot, or the null slot.
    pub(crate) fn entry(&self, page: u32) -> u32 {
        let first = page.saturating_mul(PAGE);
        match self.host_of(first) {
            Some(slot) if first < self.layout.title => slot,
            _ => self.layout.null,
        }
    }

    /// The title slot host slot `slot` shows, if it shows one (in place or in
    /// a page given; diagnostics).
    #[cfg(any(test, feature = "diagnostics"))]
    pub(crate) fn title_of(&self, slot: u32) -> Option<u32> {
        let l = &self.layout;
        if slot < l.in_place {
            return Some(slot);
        }
        if slot >= l.in_place + l.pool {
            return None;
        }
        // (The pool's pages start on pages: `in_place` is a whole number.)
        let first = slot & !(PAGE - 1);
        let page = self.pages.iter().position(|p| p.load(Relaxed) == first)? as u32;
        Some(l.in_place + page * PAGE + (slot - first))
    }

    /// Whether title slot `index` lies in a page refused for want of room
    /// (and still has no host slots).
    pub(crate) fn refused(&self, index: u32) -> bool {
        if !self.far(index) || self.host_of(index).is_some() {
            return false;
        }
        let page = (index - self.layout.in_place) >> SHIFT;
        self.refused_pages[page as usize / 64].load(Relaxed) & 1 << (page % 64) != 0
    }

    /// A view was made at title slot `index` (counted when it lies past
    /// the slots in place).
    pub(crate) fn made(&self, index: u32) {
        if self.far(index) {
            self.made.fetch_add(1, Relaxed);
        }
    }

    /// Pages given by [`Cause`] and pages refused since the start; views made
    /// past the slots in place and makes refused since the last call.
    pub(crate) fn take_counts(&self) -> Counts {
        Counts {
            given: self.given.each_ref().map(|n| n.load(Relaxed)),
            refused: self.refused.load(Relaxed),
            made: self.made.swap(0, Relaxed),
            unmade: self.unmade.swap(0, Relaxed),
        }
    }
}

/// [`ViewMap::take_counts`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// Pages given since the start, by [`Cause`].
    pub(crate) given: [u32; 3],
    /// Pages refused since the start.
    pub(crate) refused: u32,
    /// Since the last call: views made past the slots in place, and views
    /// not made there for want of room.
    pub(crate) made: u64,
    pub(crate) unmade: u64,
}

impl Counts {
    /// Pages given, whatever asked.
    pub(crate) fn given(&self) -> u32 {
        self.given.iter().sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The RTX 5060 Ti's heap (null slot 999,999) for the retail title's
    /// 1,245,184 slots, with 2^18 dynamic slots asked for.
    fn retail(pool: u32) -> Layout {
        Layout::new(999_999, 1_245_184, 1 << 18, pool, 1 << 17)
    }

    #[test]
    fn the_layout_keeps_the_slots_in_place_and_takes_the_pool_from_the_dynamic_slots() {
        let l = retail(1 << 16);
        // Today's 737,855 in place, rounded up to a page.
        assert_eq!(l.in_place, 738_304);
        assert_eq!(l.in_place % PAGE, 0);
        assert_eq!((l.pool, l.dynamic), (1 << 16, 738_304 + (1 << 16)));
        assert_eq!(l.dynamic + l.dynamic_count, l.null, "the dynamic slots end below the null slot");
        assert_eq!(l.dynamic_count, 999_999 - 738_304 - (1 << 16));
        // A pool of a few slots is a page; one past what the dynamic slots
        // can give is what leaves them their least.
        assert_eq!(retail(1).pool, PAGE);
        let most = retail(u32::MAX);
        assert_eq!(most.dynamic_count, (1 << 17) + (999_999 - 738_304 - (1 << 17)) % PAGE);
        assert!(most.dynamic_count >= 1 << 17);
        // No more than the title's pages past the slots in place.
        let small = Layout::new(999_999, 740_000, 1 << 18, 1 << 20, 0);
        assert_eq!(small.pool, 2 * PAGE);
        // A title heap that fits has everything in place, the dynamic slots
        // right after it, as without the map.
        let fits = Layout::new(999_999, 500_000, 1 << 18, 1 << 16, 1 << 17);
        assert_eq!((fits.in_place, fits.pool, fits.dynamic, fits.dynamic_count), (500_000, 0, 500_000, 1 << 18));
        let map = ViewMap::new(fits);
        assert_eq!(map.host_of(499_999), Some(499_999));
        assert_eq!(map.host_of(500_000), Some(500_000), "the first dynamic slot");
        assert_eq!(map.grant(499_999, Cause::Written, |_, _| panic!()), Grant::Slot(499_999));
    }

    #[test]
    fn slots_in_place_are_their_own_and_dynamic_ones_follow_the_title() {
        let map = ViewMap::new(retail(1 << 16));
        let l = map.layout;
        assert_eq!(map.host_of(0), Some(0));
        assert_eq!(map.host_of(l.in_place - 1), Some(l.in_place - 1));
        // Not given yet.
        assert_eq!(map.host_of(742_955), None);
        assert_eq!(map.host_of(l.title - 1), None);
        // Dynamic slots, numbered after the title's.
        assert_eq!(map.host_of(l.title), Some(l.dynamic));
        assert_eq!(map.host_of(l.title + l.dynamic_count - 1), Some(l.null - 1));
        assert_eq!(map.host_of(l.title + l.dynamic_count), None);
        // The map's entries: in place, then the null slot.
        assert_eq!(map.entry(0), 0);
        assert_eq!(map.entry(l.in_place / PAGE - 1), l.in_place - PAGE);
        assert_eq!(map.entry(l.in_place / PAGE), l.null);
        assert_eq!(map.entry(victory_shader::emit::VIEW_MAP_PAGES - 1), l.null);
    }

    #[test]
    fn a_page_is_given_once_and_its_neighbours_follow_it() {
        let map = ViewMap::new(retail(1 << 16));
        let l = map.layout;
        let mut published = Vec::new();
        // The first page past those in place: right after them.
        let g = map.grant(l.in_place + 5, Cause::Written, |page, first| published.push((page, first)));
        assert_eq!(g, Grant::New { slot: l.in_place + 5, page: l.in_place / PAGE, first: l.in_place });
        assert_eq!(map.grant(l.in_place + 7, Cause::Written, |_, _| panic!("given already")), Grant::Slot(l.in_place + 7));
        // A page far off: the middle of the rest of the pool.
        let far = 983_054;
        let Grant::New { slot, first, .. } = map.grant(far, Cause::Written, |page, first| published.push((page, first))) else {
            panic!("given");
        };
        assert_eq!(slot, first + far % PAGE);
        let pool_page = (first - l.in_place) / PAGE;
        assert_eq!(pool_page, 1 + (64 - 1) / 2);
        // Its neighbours on either side: next to it.
        let Grant::New { first: next, .. } = map.grant(far + PAGE, Cause::Draw, |_, _| {}) else { panic!() };
        assert_eq!(next, first + PAGE);
        let Grant::New { first: before, .. } = map.grant(far - PAGE, Cause::Textures, |_, _| {}) else { panic!() };
        assert_eq!(before, first - PAGE);
        assert_eq!(published, [(l.in_place / PAGE, l.in_place), (far / PAGE, first)]);
        assert_eq!(map.entry(far / PAGE), first);
        // A table across the three pages is one run; one into a page with
        // none is not.
        assert_eq!(map.run(far - PAGE, far + PAGE), Some(first - PAGE + (far - PAGE) % PAGE));
        assert_eq!(map.run(far - 3, far + 3), map.host_of(far - 3));
        assert_eq!(map.run(far, far + 3 * PAGE), None);
        // In place, and across the border to the first page given.
        assert_eq!(map.run(10, 20), Some(10));
        assert_eq!(map.run(l.in_place - 4, l.in_place + 4), Some(l.in_place - 4));
        assert_eq!(map.title_of(slot), Some(far));
        assert_eq!(map.title_of(l.in_place - 1), Some(l.in_place - 1));
        // Given by what asked.
        let counts = map.take_counts();
        assert_eq!((counts.given, counts.given(), counts.refused), ([2, 1, 1], 4, 0));
    }

    #[test]
    fn a_full_pool_refuses_pages_and_counts_them_once() {
        let map = ViewMap::new(retail(4 * PAGE));
        let l = map.layout;
        assert_eq!(l.pool, 4 * PAGE);
        let slots = [742_955, 983_054, 1_221_832, 1_100_000];
        for slot in slots {
            assert!(matches!(map.grant(slot, Cause::Written, |_, _| {}), Grant::New { .. }), "{slot}");
        }
        // Each in a page of its own, each of the pool's pages given.
        let mut firsts: Vec<u32> = slots.iter().map(|&s| map.host_of(s).unwrap() & !(PAGE - 1)).collect();
        firsts.sort_unstable();
        firsts.dedup();
        assert_eq!(firsts.len(), 4);
        assert!(firsts.iter().all(|&f| (l.in_place..l.in_place + l.pool).contains(&f)));
        assert_eq!(map.grant(800_000, Cause::Written, |_, _| panic!("no room")), Grant::Refused);
        assert_eq!(map.grant(800_001, Cause::Written, |_, _| panic!("no room")), Grant::Refused);
        assert_eq!(map.grant(900_000, Cause::Written, |_, _| panic!("no room")), Grant::Refused);
        assert_eq!(map.host_of(800_000), None);
        assert_eq!(map.entry(800_000 / PAGE), l.null);
        assert!(map.refused(800_000) && map.refused(800_500));
        assert!(!map.refused(742_955), "given");
        assert!(!map.refused(1_000_000), "never asked for");
        assert!(!map.refused(17), "in place");
        map.made(slots[0]);
        map.made(5);
        let counts = |made, unmade| Counts { given: [4, 0, 0], refused: 2, made, unmade };
        assert_eq!(map.take_counts(), counts(1, 3));
        assert_eq!(map.take_counts(), counts(0, 0));
        // A page refused is refused again without the pool's lock (held
        // here by another thread), and counted as a view not made.
        std::thread::scope(|s| {
            let held = map.pool.lock().unwrap();
            let (told, answer) = std::sync::mpsc::channel();
            let map = &map;
            s.spawn(move || told.send(map.grant(800_123, Cause::Draw, |_, _| panic!("no room"))));
            let got = answer.recv_timeout(std::time::Duration::from_secs(10));
            drop(held);
            assert_eq!(got, Ok(Grant::Refused), "refused while the lock was held");
        });
        assert_eq!(map.take_counts(), counts(0, 1));
        // Slots in place and past the title's heap are no page's.
        assert_eq!(map.grant(17, Cause::Written, |_, _| panic!()), Grant::Slot(17));
        assert_eq!(map.grant(l.title, Cause::Written, |_, _| panic!()), Grant::Slot(l.dynamic));
        assert_eq!(map.grant(l.title + l.dynamic_count, Cause::Written, |_, _| panic!()), Grant::Refused);
    }

    /// Pages given from several threads at once: each once, each in a page
    /// of the pool of its own.
    #[test]
    fn pages_given_from_threads_at_once_are_each_given_once() {
        let map = ViewMap::new(retail(1 << 16));
        let l = map.layout;
        let published = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for t in 0..8 {
                let (map, published) = (&map, &published);
                s.spawn(move || {
                    for k in 0..64 {
                        let slot = l.in_place + ((k * 7 + t) % 64) * PAGE + t;
                        map.grant(slot, Cause::Written, |page, first| published.lock().unwrap().push((page, first)));
                    }
                });
            }
        });
        let mut published = published.into_inner().unwrap();
        assert_eq!(published.len(), 64);
        published.sort_unstable();
        let mut firsts: Vec<u32> = published.iter().map(|p| p.1).collect();
        firsts.sort_unstable();
        firsts.dedup();
        assert_eq!(firsts.len(), 64);
        for (page, first) in published {
            assert_eq!(map.entry(page), first);
        }
    }
}
