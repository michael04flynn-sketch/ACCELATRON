//! How long textures take to be shown as the title asks (always counted; a
//! line every few seconds with the memory lines): from the moment a title
//! slot of a texture picked by index is written (or its memory is mapped or
//! written) to the moment the pass brought it up to date, apart for slots
//! whose memory was there at the first look and those that waited for it
//! (the title's streaming, or ours of its files); and from an upload's
//! recording to the slot that shows it being made from it, for a slot that
//! showed another level of the texture meanwhile (a sharper level arriving)
//! and for one that showed nothing of it (a texture new to the slot).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// What is timed.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Slot written to brought up to date, its memory there at once.
    Ready = 0,
    /// The same, after waiting for its memory.
    Waited = 1,
    /// Upload recorded to the slot showing its sharper level.
    Sharper = 2,
    /// Upload recorded to the slot showing a texture new to it.
    New = 3,
    /// A texture first viewed from a smaller level to its first view of its
    /// whole level 0 (the title's streaming, ours of its files, and ours),
    /// or to a list that copied its larger levels from the store being sent.
    Full = 4,
    /// The last look that found a slot's memory away to its upload: how
    /// late its memory's arrival was noticed, at most.
    Noticed = 5,
}

const KINDS: usize = 6;
/// Upper bounds of the buckets, in ms (the last is open).
const BOUNDS: [u64; 14] = [16, 33, 66, 100, 166, 250, 500, 1000, 2000, 4000, 8000, 16000, 32000, u64::MAX];

static COUNTS: [[AtomicU64; BOUNDS.len()]; KINDS] =
    [const { [const { AtomicU64::new(0) }; BOUNDS.len()] }; KINDS];
static SUMS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

/// One of `kind` that took from `since` (`crate::host::now_ms`) to now.
pub(crate) fn note(kind: Kind, since: u64) {
    if since == 0 {
        return;
    }
    let ms = crate::host::now_ms().saturating_sub(since);
    let bucket = BOUNDS.iter().position(|&b| ms < b).unwrap_or(BOUNDS.len() - 1);
    COUNTS[kind as usize][bucket].fetch_add(1, Relaxed);
    SUMS[kind as usize].fetch_add(ms, Relaxed);
}

/// Textures viewed from a level other than 0 so far: since when, and from
/// which level.
static PARTLY: std::sync::Mutex<Option<std::collections::HashMap<usize, u64>>> = std::sync::Mutex::new(None);

/// How often [`PARTLY`] changed (counted under its lock): what a thread
/// remembers of it ([`SEEN`]) is of the count it saw.
static PARTLY_CHANGED: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// By texture: whether [`PARTLY`] held it when this thread last looked,
    /// and [`PARTLY_CHANGED`] then.
    ///
    /// Every placed texture a draw's tables name came here, from every list
    /// thread, through the one lock of [`PARTLY`]: for a count that changes
    /// once a texture (`crate::resource::quick_lookups`).
    static SEEN: std::cell::RefCell<crate::resource::Remembered<(bool, u64)>> = std::cell::RefCell::new(Default::default());
}

/// A view of placed texture `texture` from level `first` is made.
pub(crate) fn viewed(texture: usize, first: u32) {
    viewed_in(texture, first, crate::resource::quick_lookups());
}

/// [`viewed`], what this thread saw before asked first if `quick`.
pub(crate) fn viewed_in(texture: usize, first: u32, quick: bool) {
    // Nothing would change: the texture is held as partly viewed and is
    // viewed so again, or it is not and is viewed whole.
    if quick
        && SEEN.with(|s| {
            s.borrow().get(&(texture as u64)).is_some_and(|&(held, at)| {
                held == (first != 0) && at == PARTLY_CHANGED.load(std::sync::atomic::Ordering::Acquire)
            })
        })
    {
        return;
    }
    let mut partly = crate::insight::lists::held(&PARTLY, crate::insight::lists::Lock::Partly);
    let partly = partly.get_or_insert_with(std::collections::HashMap::new);
    let changed = if first == 0 {
        let since = partly.remove(&texture);
        if let Some(since) = since {
            note(Kind::Full, since);
        }
        since.is_some()
    } else if partly.len() < 1 << 20 && !partly.contains_key(&texture) {
        partly.insert(texture, crate::host::now_ms());
        true
    } else {
        false
    };
    let at = if changed {
        PARTLY_CHANGED.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1
    } else {
        PARTLY_CHANGED.load(std::sync::atomic::Ordering::Acquire)
    };
    if quick {
        let held = partly.contains_key(&texture);
        SEEN.with(|s| {
            let mut s = s.borrow_mut();
            if s.len() >= crate::resource::REMEMBERED_MOST {
                s.clear();
            }
            s.insert(texture as u64, (held, at));
        });
    }
}

/// Texture `texture`'s larger levels were copied from the store (the list
/// that did it has been sent): shown whole from now on.
pub(crate) fn whole(texture: usize) {
    let since = {
        let mut partly = PARTLY.lock().unwrap_or_else(|e| e.into_inner());
        let since = partly.as_mut().and_then(|p| p.remove(&texture));
        if since.is_some() {
            PARTLY_CHANGED.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
        since
    };
    if let Some(since) = since {
        note(Kind::Full, since);
    }
}

/// A texture is let go: no longer waited for.
pub(crate) fn gone(texture: usize) {
    if let Some(partly) = PARTLY.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        && partly.remove(&texture).is_some()
    {
        PARTLY_CHANGED.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// The bucket bound under which `share` of `counts` lie.
fn under(counts: &[u64], share: f64) -> String {
    let all: u64 = counts.iter().sum();
    if all == 0 {
        return "-".into();
    }
    let want = (all as f64 * share).ceil() as u64;
    let mut seen = 0;
    for (i, &c) in counts.iter().enumerate() {
        seen += c;
        if seen >= want {
            return match BOUNDS[i] {
                u64::MAX => ">32 s".into(),
                b => format!("<{b} ms"),
            };
        }
    }
    "-".into()
}

/// The line: per kind, how many since the start, their mean, and under
/// which bound half, nine tenths and 99 in 100 of them were.
pub(crate) fn line() -> String {
    const NAMES: [&str; KINDS] = [
        "written to shown up to date, memory there",
        "the same after waiting for memory",
        "upload to a sharper level shown",
        "upload to a new texture shown",
        "first viewed in part to shown whole",
        "last look that found the memory away to the upload",
    ];
    let mut parts = Vec::new();
    for (k, name) in NAMES.iter().enumerate() {
        let counts: Vec<u64> = COUNTS[k].iter().map(|c| c.load(Relaxed)).collect();
        let n: u64 = counts.iter().sum();
        let mean = SUMS[k].load(Relaxed) as f64 / n.max(1) as f64;
        parts.push(format!(
            "{name}: {n}, mean {mean:.0} ms, half {}, 90% {}, 99% {}",
            under(&counts, 0.5),
            under(&counts, 0.9),
            under(&counts, 0.99)
        ));
    }
    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a thread saw of the textures viewed from a smaller level holds
    /// until the table changes: one viewed so is in it, viewed whole it
    /// leaves, and another thread's change is seen.
    #[test]
    fn what_a_thread_saw_holds_until_a_change() {
        // An address no texture has.
        let t = 0x7ff1_2345_6780usize;
        let held = || PARTLY.lock().unwrap().as_ref().is_some_and(|p| p.contains_key(&t));
        viewed_in(t, 3, true);
        assert!(held());
        viewed_in(t, 2, true);
        assert!(held());
        std::thread::spawn(move || whole(t)).join().unwrap();
        assert!(!held());
        viewed_in(t, 3, true);
        assert!(held());
        viewed_in(t, 0, true);
        assert!(!held());
        viewed_in(t, 0, true);
        assert!(!held());
        viewed_in(t, 1, true);
        assert!(held());
        gone(t);
        assert!(!held());
        viewed_in(t, 4, true);
        assert!(held());
        gone(t);
    }

    #[test]
    fn shares_by_bucket() {
        let counts = [0, 5, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        assert_eq!(under(&counts, 0.5), "<33 ms");
        assert_eq!(under(&counts, 0.9), "<100 ms");
        assert_eq!(under(&counts, 0.99), ">32 s");
        assert_eq!(under(&[0; 14], 0.5), "-");
    }
}
