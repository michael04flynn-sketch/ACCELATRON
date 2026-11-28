//! What device method 0x1c8 is handed (`crate::device`'s
//! `unknown_pipeline`), by the names of its programs.
//!
//! The method makes a pipeline of precompiled pieces, which we decline, so
//! the title goes without that pipeline, or makes it again the usual way.
//! Its description is the root signature and then pieces, each an address
//! and a size (`[root, 904b186f4, 184, 904b18878, bc, 948a27300, 200,
//! 904b18934, d0, 948a27500, 200, 904b18a04, b0, 0, 0, 0]` in the user's
//! run of 2026-11-28): registers and metadata, and two programs' code, each
//! in memory of its own aligned to 256 bytes, as device method 0x218's
//! compute code is (`device::create_compute_from_pieces`). The code carries
//! no name, so a piece's program is looked up by its first bytes among the
//! programs of the containers the title handed the other pipeline methods
//! ([`HEAD`]); a piece that is a container, or holds a name, names itself.
//!
//! Each distinct description (by its words) is read once, through
//! `host::read_into` (an unmapped piece fails the read, not the thread):
//! at most seven reads of under a KB in the user's run, a few microseconds a
//! call, during loading. The containers are looked at by the frame meter's
//! thread, at most [`LOOK_BUDGET`] each 5 s, while a description has no
//! names yet. Every 5 s: the method's sums since the start
//! (`line=unmade`), and each set of names once, when first found
//! (`line=unmade_named`, at most [`NAMED_LINES`] a window; the rest wait).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::pipeline::Shader;

/// The words of a description read: the root signature, then seven pieces.
const WORDS: usize = 16;
/// The most read of a piece that is not a container, and of one that is.
const PIECE_MAX: usize = 64 << 10;
const CONTAINER_MAX: usize = 16 << 20;
/// How much of a program's code finds it: its first 64 bytes, the console
/// compiler's header (which carries the program's hash in its first 36,
/// after fxceless' `VICTORY_NATIVE_HEADS`, which matched the code of these
/// methods against the containers by them) and the first instructions. Two
/// programs of other names with the same first bytes are counted
/// (`ambiguous`): then the names found are not to be trusted.
const HEAD: usize = 64;
/// Distinct descriptions kept; past these only counted.
const KEPT_MAX: usize = 1 << 16;
/// The time the frame meter's thread spends each 5 s on the containers.
const LOOK_BUDGET: Duration = Duration::from_millis(40);
/// Sets of names written each 5 s, at most.
const NAMED_LINES: usize = 15;

/// One distinct description.
struct Description {
    slot: usize,
    calls: u64,
    /// Its pieces' sizes.
    sizes: Vec<usize>,
    /// The first bytes of its code pieces (at 256-byte aligned addresses).
    heads: Vec<[u8; HEAD]>,
    /// Its programs' names once known (`name | name`), and how they were
    /// found: in its pieces' own bytes ("text") or by its code ("code").
    names: Option<(String, &'static str)>,
}

/// The method's calls since the start.
#[derive(Default)]
struct Calls {
    calls: HashMap<usize, u64>,
    descriptions: HashMap<u64, Description>,
    /// Distinct descriptions past [`KEPT_MAX`], and descriptions that could
    /// not be read.
    beyond: u64,
    unreadable: u64,
    /// The sets of names found, and those not written yet, oldest first.
    names: HashSet<String>,
    to_write: VecDeque<String>,
    /// The sums last written.
    last: String,
}

impl Calls {
    /// Description `key` is named `names` (found `by`).
    fn named(&mut self, key: u64, names: String, by: &'static str) {
        let Some(d) = self.descriptions.get_mut(&key) else { return };
        if self.names.insert(names.clone()) {
            self.to_write.push_back(names.clone());
        }
        d.names = Some((names, by));
    }
}

static CALLS: Mutex<Option<Calls>> = Mutex::new(None);

/// The programs of the title's containers, by the first bytes of their code.
struct Programs {
    /// Shaders looked at (by address: none is ever let go).
    seen: HashSet<usize>,
    heads: HashMap<[u8; HEAD], Arc<Shader>>,
    /// Programs whose first bytes another one of another name has.
    ambiguous: u64,
}

static PROGRAMS: Mutex<Option<Programs>> = Mutex::new(None);

/// The 64-bit words at `at`; `None` if they cannot be read.
fn words(at: usize) -> Option<[u64; WORDS]> {
    let mut bytes = [0u8; 8 * WORDS];
    (at != 0 && crate::host::read_into(at as *const u8, &mut bytes)).then(|| {
        std::array::from_fn(|i| u64::from_le_bytes(bytes[8 * i..8 * i + 8].try_into().unwrap_or_default()))
    })
}

/// `len` bytes of title memory at `at`; `None` if a page of them is not there.
fn bytes(at: usize, len: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0u8; len];
    (at != 0 && crate::host::read_into(at as *const u8, &mut bytes)).then_some(bytes)
}

/// The pieces a description's words name, (address, size) after the root
/// signature, up to the first that is none (or whose size is none).
fn pieces(words: &[u64; WORDS]) -> Vec<(usize, usize)> {
    words[1..]
        .chunks_exact(2)
        .map(|p| (p[0] as usize, p[1] as usize))
        .take_while(|&(at, size)| at != 0 && size != 0 && size <= CONTAINER_MAX)
        .collect()
}

/// A description's pieces read: their sizes, the first bytes of its code,
/// and the names they hold.
fn read(words: &[u64; WORDS], slot: usize) -> (Description, Vec<String>) {
    let mut d = Description { slot, calls: 1, sizes: Vec::new(), heads: Vec::new(), names: None };
    let mut names = Vec::new();
    for (at, size) in pieces(words) {
        d.sizes.push(size);
        let Some(mut piece) = bytes(at, size.min(PIECE_MAX)) else {
            continue;
        };
        // A whole shader container, as the other pipeline methods take.
        if piece.starts_with(b"DXBC") && size > PIECE_MAX {
            match bytes(at, size) {
                Some(whole) => piece = whole,
                None => continue,
            }
        }
        if let Some(name) = super::super::shader_name(&piece) {
            names.push(name);
        }
        if at % 256 == 0
            && let Some(head) = piece.first_chunk::<HEAD>()
        {
            d.heads.push(*head);
        }
    }
    (d, names)
}

/// A description's key: its slot and pieces (the root signature left out).
fn key(slot: usize, words: &[u64; WORDS]) -> u64 {
    let mut h = blake3::Hasher::new();
    h.update(&slot.to_le_bytes());
    for w in &words[1..] {
        h.update(&w.to_le_bytes());
    }
    u64::from_le_bytes(h.finalize().as_bytes()[..8].try_into().unwrap_or_default())
}

/// Device method `slot` was called with the description at `desc`, and
/// declined: the title goes without that pipeline.
pub(crate) fn unmade(slot: usize, desc: usize) {
    if !super::super::on() {
        return;
    }
    let words = words(desc);
    let mut calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    let calls = calls.get_or_insert_with(Calls::default);
    *calls.calls.entry(slot).or_default() += 1;
    let Some(words) = words else {
        calls.unreadable += 1;
        return;
    };
    let key = key(slot, &words);
    if let Some(d) = calls.descriptions.get_mut(&key) {
        d.calls += 1;
        return;
    }
    if calls.descriptions.len() >= KEPT_MAX {
        calls.beyond += 1;
        return;
    }
    let (d, names) = read(&words, slot);
    calls.descriptions.insert(key, d);
    if !names.is_empty() {
        calls.named(key, names.join(" | "), "text");
    }
}

/// Looks at the containers not looked at yet, for `budget` at most: the
/// first bytes of each of their programs' code.
fn look(programs: &mut Programs, budget: Duration) {
    let began = Instant::now();
    for shader in crate::pipeline::every_shader() {
        if began.elapsed() >= budget {
            break;
        }
        if !programs.seen.insert(Arc::as_ptr(&shader) as usize) {
            continue;
        }
        for program in shader.programs().unwrap_or_default() {
            let Some(head) = program.code.first_chunk::<HEAD>() else { continue };
            match programs.heads.entry(*head) {
                std::collections::hash_map::Entry::Occupied(known) => {
                    if known.get().name() != shader.name() {
                        programs.ambiguous += 1;
                    }
                }
                std::collections::hash_map::Entry::Vacant(free) => {
                    free.insert(shader.clone());
                }
            }
        }
    }
}

/// The descriptions without names whose every code piece is a program of a
/// known container (`heads`, `label` its name): their keys and names,
/// `label | label`.
fn by_code<T>(
    descriptions: &HashMap<u64, Description>,
    heads: &HashMap<[u8; HEAD], T>,
    label: impl Fn(&T) -> String,
) -> Vec<(u64, String)> {
    let mut named: Vec<(u64, String)> = descriptions
        .iter()
        .filter(|(_, d)| d.names.is_none() && !d.heads.is_empty())
        .filter_map(|(&key, d)| {
            let found: Option<Vec<String>> = d.heads.iter().map(|h| heads.get(h).map(&label)).collect();
            Some((key, found?.join(" | ")))
        })
        .collect();
    // The same order for the same calls.
    named.sort_unstable();
    named
}

/// The method's lines, every 5 s (`super::flush`): its sums since the start.
pub(super) fn lines() {
    // Anything to name: then the containers are looked at, outside the lock
    // the title's calls take.
    let unnamed = {
        let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(calls) = calls.as_ref() else { return };
        calls.descriptions.values().any(|d| d.names.is_none() && !d.heads.is_empty())
    };
    let mut programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner());
    let programs = programs.get_or_insert_with(|| Programs { seen: HashSet::new(), heads: HashMap::new(), ambiguous: 0 });
    if unnamed && programs.seen.len() < crate::pipeline::kept()[0] as usize {
        look(programs, LOOK_BUDGET);
    }
    let mut calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(calls) = calls.as_mut() else { return };
    if unnamed {
        for (key, names) in by_code(&calls.descriptions, &programs.heads, |s| s.label()) {
            calls.named(key, names, "code");
        }
    }
    // Of each set of names: its descriptions, their calls, how found, and
    // the first one's pieces' sizes.
    let mut of_names: HashMap<&str, (u64, u64, &str, &[usize])> = HashMap::new();
    for d in calls.descriptions.values() {
        if let Some((names, by)) = &d.names {
            let e = of_names.entry(names.as_str()).or_insert((0, 0, *by, d.sizes.as_slice()));
            e.0 += 1;
            e.1 += d.calls;
        }
    }
    let written: Vec<String> = (0..NAMED_LINES).map_while(|_| calls.to_write.pop_front()).collect();
    for names in &written {
        let Some(&(descriptions, n, by, sizes)) = of_names.get(names.as_str()) else { continue };
        let sizes: Vec<String> = sizes.iter().map(|s| format!("{s:x}")).collect();
        tracing::info!(
            "insight drops: line=unmade_named descriptions={descriptions} calls={n} by={by} sizes={} names={}",
            sizes.join(","),
            super::quoted(names)
        );
    }
    let mut slots: Vec<(usize, u64)> = calls.calls.iter().map(|(&s, &n)| (s, n)).collect();
    slots.sort_unstable();
    let mut sums = String::new();
    for (slot, n) in slots {
        let of_slot = || calls.descriptions.values().filter(move |d| d.slot == slot);
        let distinct = of_slot().count();
        let named = of_slot().filter(|d| d.names.is_some()).count();
        let with_code = of_slot().filter(|d| !d.heads.is_empty()).count();
        let _ = writeln!(
            sums,
            "insight drops: line=unmade slot={slot:#x} calls={n} distinct={distinct} named={named} unnamed={} with_code={with_code} \
             name_sets={} waiting={} beyond={} unreadable={} containers_looked_at={} programs_known={} ambiguous={}",
            distinct - named,
            calls.names.len(),
            calls.to_write.len(),
            calls.beyond,
            calls.unreadable,
            programs.seen.len(),
            programs.heads.len(),
            programs.ambiguous
        );
    }
    // Written again only when they changed.
    if sums != calls.last {
        for line in sums.lines() {
            tracing::info!("{line}");
        }
        calls.last = sums;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_descriptions_pieces_end_at_the_first_that_is_none() {
        let mut w = [0u64; WORDS];
        w[0] = 0x2347bfdaca0;
        let pairs = [(0x904b186f4, 0x184), (0x904b18878, 0xbc), (0x948a27300, 0x200), (0x904b18934, 0xd0), (0x948a27500, 0x200), (0x904b18a04, 0xb0)];
        for (i, (at, size)) in pairs.iter().enumerate() {
            w[1 + 2 * i] = *at;
            w[2 + 2 * i] = *size;
        }
        assert_eq!(pieces(&w), pairs.iter().map(|&(a, s)| (a as usize, s as usize)).collect::<Vec<_>>());
        // A size past what a piece can be ends them too.
        let mut long = w;
        long[4] = (CONTAINER_MAX + 1) as u64;
        assert_eq!(pieces(&long).len(), 1);
        // The root signature is not part of the key.
        let mut other = w;
        other[0] = 1;
        assert_eq!(key(0x1c8, &w), key(0x1c8, &other));
        other[5] += 0x100;
        assert_ne!(key(0x1c8, &w), key(0x1c8, &other));
        assert_ne!(key(0x1c8, &w), key(0x218, &w));
    }

    #[test]
    fn a_description_is_named_once_all_its_code_is_known_and_each_set_written_once() {
        let d = |heads: Vec<[u8; HEAD]>| Description { slot: 0x1c8, calls: 1, sizes: vec![0x200; heads.len()], heads, names: None };
        let mut calls = Calls::default();
        calls.descriptions.insert(1, d(vec![[1; HEAD], [2; HEAD]]));
        calls.descriptions.insert(2, d(vec![[1; HEAD], [3; HEAD]]));
        calls.descriptions.insert(3, d(Vec::new()));
        calls.descriptions.insert(4, d(vec![[1; HEAD], [2; HEAD]]));
        let mut heads = HashMap::new();
        heads.insert([1; HEAD], "mesh:MS_Grass_01234567");
        heads.insert([2; HEAD], "ptfx_PS_Transmission_aba1527f");
        let label = |s: &&str| s.to_string();
        let named = by_code(&calls.descriptions, &heads, label);
        let names = "mesh:MS_Grass_01234567 | ptfx_PS_Transmission_aba1527f".to_owned();
        assert_eq!(named, vec![(1, names.clone()), (4, names.clone())]);
        for (key, names) in named {
            calls.named(key, names, "code");
        }
        // One set of names to write, for two descriptions.
        assert_eq!(calls.to_write, VecDeque::from([names]));
        // Not again; the one with an unknown program stays unnamed.
        assert!(by_code(&calls.descriptions, &heads, label).is_empty());
        assert!(calls.descriptions[&2].names.is_none() && calls.descriptions[&3].names.is_none());
    }
}
