//! Insight, drops: the title passes that did not run, and why, by the names
//! of their programs (see `super`).
//!
//! Every draw, mesh dispatch and dispatch the host does not run, direct and
//! indirect, is counted by its title pipeline and a reason ([`Why`]): the
//! one its drop site gives, else the one its thread noted on the way there
//! ([`why`]: binding found no free slot, no view heap, ...), else where the
//! pipeline's host pipeline stands ([`Standing`]: left out on purpose, a
//! shader that does not translate, refused, still being made). The frame
//! line's "dropped N without a host pipeline (M being made) and K indirect"
//! are the same drops, in sums.
//!
//! Every 5 s: a line with the window's sums (`line=window`), one per reason
//! (`line=why`), and the top pipelines by drops (`line=top`, at most 15, the
//! first two of each reason among them) with the names of their programs
//! (`Shader::label`) and, by reason, the rule that leaves them out, the
//! translator's error or the host's refusal. And what device method 0x1c8
//! was handed, by the names of its programs ([`unmade`]).
//!
//! Cost: a drop takes a thread-local, an atomic add and a map entry under a
//! `try_lock` (a contended one is not entered, only counted: `unrecorded`):
//! 20 ns in a release build (measured on the user's Ryzen 7 5700X3D, one
//! thread, 200,000 drops), some 30 ns with the pipeline's state read; at the
//! up to 3,800 drops a frame of the user's run of 2026-11-28 about 0.1 ms of
//! a frame over all recording threads. Nothing is counted when no draw is
//! dropped.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::object::This;
use crate::pipeline::Shader;

mod unmade;

pub(crate) use unmade::unmade;

/// Why a draw, mesh dispatch or dispatch was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Why {
    /// Its pipeline is left out on purpose (`pipeline::make`'s rules:
    /// `VICTORY_LEAVE_OUT`, `VICTORY_WATER_LIGHT`, `VICTORY_RT_RESOLVE`,
    /// `VICTORY_ACTIVATE_RAYS`).
    LeftOut,
    /// A shader of its pipeline does not translate.
    NotTranslated,
    /// Its pipeline got no host pipeline: the host refused it, or we make
    /// none of its kind.
    Refused,
    /// Its host pipeline is still being made.
    BeingMade,
    /// A stage of the ray-tracing structure builder, which is off.
    BuilderOff,
    /// A descriptor table or a root view found no free host slot.
    NoSlots,
    /// A root view, or title memory by address, without a bound view heap.
    NoHeap,
    /// A root UAV with nothing to bind.
    NoView,
    /// Its state could not be bound, for none of the reasons above.
    Bind,
    /// A pipeline of another kind (compute for a draw, ...).
    Kind,
    /// Rectangles that are not drawn.
    Rects,
    /// Its index buffer is not in a title buffer.
    Index,
    /// Indirect: its arguments or their count are not in a title buffer.
    Arguments,
    /// Indirect: a signature the host has none for, or arguments that
    /// could not be bounded.
    Signature,
    /// Mesh draws switched off (`VICTORY_MESH_TEST`).
    MeshOff,
    /// Skipped on purpose (`VICTORY_SKIP_PIPELINES`, diagnostics builds).
    Skipped,
    /// None of the above.
    Other,
}

/// How many reasons there are.
const WHYS: usize = 17;

impl Why {
    const ALL: [Why; WHYS] = [
        Why::LeftOut,
        Why::NotTranslated,
        Why::Refused,
        Why::BeingMade,
        Why::BuilderOff,
        Why::NoSlots,
        Why::NoHeap,
        Why::NoView,
        Why::Bind,
        Why::Kind,
        Why::Rects,
        Why::Index,
        Why::Arguments,
        Why::Signature,
        Why::MeshOff,
        Why::Skipped,
        Why::Other,
    ];

    /// Its name in the lines (`apps/victory/src/insight/drops.rs` reads them).
    pub(crate) fn key(self) -> &'static str {
        match self {
            Why::LeftOut => "left_out",
            Why::NotTranslated => "not_translated",
            Why::Refused => "refused",
            Why::BeingMade => "being_made",
            Why::BuilderOff => "builder_off",
            Why::NoSlots => "no_slots",
            Why::NoHeap => "no_heap",
            Why::NoView => "no_view",
            Why::Bind => "bind",
            Why::Kind => "kind",
            Why::Rects => "rects",
            Why::Index => "index",
            Why::Arguments => "arguments",
            Why::Signature => "signature",
            Why::MeshOff => "mesh_off",
            Why::Skipped => "skipped",
            Why::Other => "other",
        }
    }
}

/// Where a title pipeline's host pipeline stands (`pipeline::make::standing`),
/// read without asking for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    /// Left out on purpose, by this rule.
    LeftOut(&'static str),
    /// Never asked for.
    NotAsked,
    /// Asked for and not made yet.
    BeingMade,
    /// Not made: a shader of it does not translate.
    NotTranslated,
    /// Not made: the host refused it, or we make none of its kind.
    Refused,
    /// Made.
    Made,
}

impl Standing {
    /// The reason a drop of a pipeline standing so has when nothing else
    /// gave one (`builder`: one of the ray-tracing structure builder's).
    fn why(self, builder: bool) -> Why {
        match self {
            Standing::LeftOut(_) => Why::LeftOut,
            Standing::NotTranslated => Why::NotTranslated,
            Standing::Refused => Why::Refused,
            Standing::BeingMade => Why::BeingMade,
            // The builder's dispatches are dropped before their host
            // pipeline is asked for, while it is off.
            Standing::NotAsked if builder => Why::BuilderOff,
            Standing::NotAsked | Standing::Made => Why::Other,
        }
    }
}

thread_local! {
    /// Why the draw this thread is preparing cannot run ([`why`]).
    static NOTED: Cell<Option<Why>> = const { Cell::new(None) };
}

/// Notes why the draw or dispatch this thread is preparing cannot run (at a
/// failure on the way, where the drop site does not see it); the drop takes
/// it ([`dropped`]).
pub(crate) fn why(why: Why) {
    NOTED.set(Some(why));
}

/// As [`why`], from the reasons the host's indirect execution gives
/// (`draw::State::execute_indirect`); "prepare failed" keeps what binding
/// noted.
pub(crate) fn why_indirect(what: &str) {
    let why = if what.starts_with("pipeline mismatch") {
        Some(Why::Kind)
    } else if what.contains("outside title buffers") {
        Some(Why::Arguments)
    } else if what.contains("signature") || what.contains("bounded") {
        Some(Why::Signature)
    } else if what.contains("mesh") {
        Some(Why::MeshOff)
    } else {
        None
    };
    match why {
        Some(why) => NOTED.set(Some(why)),
        None if NOTED.get().is_none() => NOTED.set(Some(Why::Bind)),
        None => {}
    }
}

/// What is counted of one title pipeline in a window.
struct Entry {
    /// Its shaders, as when it was counted first.
    shaders: Vec<Arc<Shader>>,
    /// The rule that leaves it out, if one does.
    rule: Option<&'static str>,
    /// Drops by reason, and the indirect ones of them.
    counts: [u64; WHYS],
    indirect: [u64; WHYS],
}

impl Entry {
    fn new(shaders: &[Arc<Shader>], rule: Option<&'static str>) -> Entry {
        Entry { shaders: shaders.to_vec(), rule, counts: [0; WHYS], indirect: [0; WHYS] }
    }

    /// Whether it is of the pipeline with `shaders` (the title may have
    /// released the one counted and made another at its address).
    fn is_of(&self, shaders: &[Arc<Shader>]) -> bool {
        self.shaders.len() == shaders.len() && self.shaders.iter().zip(shaders).all(|(a, b)| Arc::ptr_eq(a, b))
    }
}

/// The window's drops by title pipeline (its address).
static MAP: Mutex<Option<HashMap<usize, Entry>>> = Mutex::new(None);
/// The window's drops by reason, direct and indirect: all of them, also
/// those [`MAP`] did not take.
static TOTALS: [[AtomicU64; WHYS]; 2] = [const { [const { AtomicU64::new(0) }; WHYS] }; 2];
/// Drops not entered in [`MAP`] (it was taken by another thread).
static UNRECORDED: AtomicU64 = AtomicU64::new(0);

/// A draw, mesh dispatch or dispatch of the title's pipeline `pipeline`
/// (`indirect`: an indirect execution) was dropped: for `why` if the drop
/// site knows, else for what its thread noted ([`why`]), else for where the
/// pipeline's host pipeline stands. Nothing is asked of the pipeline.
pub(crate) fn dropped(pipeline: usize, why: Option<Why>, indirect: bool) {
    let noted = NOTED.take();
    if !super::on() {
        return;
    }
    let this = pipeline as This;
    let facts = crate::pipeline::standing(this);
    let why = why
        .or(noted)
        .or_else(|| facts.map(|(_, standing)| standing.why(crate::pipeline::is_builder(this))))
        .unwrap_or(Why::Other);
    TOTALS[usize::from(indirect)][why as usize].fetch_add(1, Relaxed);
    let Ok(mut map) = MAP.try_lock() else {
        UNRECORDED.fetch_add(1, Relaxed);
        return;
    };
    let (shaders, rule) = match facts {
        Some((shaders, Standing::LeftOut(rule))) => (shaders, Some(rule)),
        Some((shaders, _)) => (shaders, None),
        None => (&[][..], None),
    };
    let entry = map
        .get_or_insert_with(HashMap::new)
        .entry(pipeline)
        .and_modify(|e| {
            if !e.is_of(shaders) {
                *e = Entry::new(shaders, rule);
            }
        })
        .or_insert_with(|| Entry::new(shaders, rule));
    entry.counts[why as usize] += 1;
    if indirect {
        entry.indirect[why as usize] += 1;
    }
}

/// The shaders that do not translate, by hash: the translator's error, in
/// short ([`untranslated`]).
static UNTRANSLATED: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
/// Pipelines that got no host pipeline, by their shaders' hashes: why
/// ([`refused`]).
static REFUSED: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// A shader that does not translate, and the translator's error (at its
/// one-time warning).
pub(crate) fn untranslated(hash: &str, error: &str) {
    let mut map = UNTRANSLATED.lock().unwrap_or_else(|e| e.into_inner());
    map.get_or_insert_with(HashMap::new).insert(hash.to_owned(), short_error(error));
}

/// A pipeline of `shaders` that gets no host pipeline, and why (at its
/// warning): the host's refusal, or a kind we make none of.
pub(crate) fn refused(shaders: &[Arc<Shader>], what: &str) {
    let mut map = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    let what: String = what.chars().take(200).collect();
    map.get_or_insert_with(HashMap::new).insert(hashes(shaders), what);
}

/// The names the title gave the programs of `shaders` (their stage where a
/// container has none), for the warnings: `name | name`.
pub(crate) fn names(shaders: &[Arc<Shader>]) -> String {
    let names: Vec<&str> = shaders.iter().map(|s| s.name().unwrap_or(s.stage)).collect();
    names.join(" | ")
}

/// The hashes of `shaders`, as the key of [`REFUSED`].
fn hashes(shaders: &[Arc<Shader>]) -> String {
    let hashes: Vec<&str> = shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

/// A translator's error in short: from where in the code on
/// (`converter shader.dxil v1: GFX10 code at 0x218: a lane mask exchanged
/// where not every lane runs is not supported` becomes `at 0x218: a lane
/// mask exchanged where not every lane runs`).
fn short_error(error: &str) -> String {
    let from = error.find("GFX10 code at ").map_or(error, |at| &error[at + "GFX10 code ".len()..]);
    let short = from.strip_suffix(" is not supported").unwrap_or(from);
    short.chars().take(160).collect()
}

/// `text` as a quoted field value (the report reads up to the next `"`).
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "'"))
}

/// The switch a left-out rule names (`... (VICTORY_RT_RESOLVE=1 makes it)`,
/// `named in VICTORY_LEAVE_OUT`), else `-`.
fn rule_switch(rule: &str) -> &str {
    let Some(at) = rule.find("VICTORY_") else {
        return "-";
    };
    let rest = &rule[at..];
    let end = rest.find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')).unwrap_or(rest.len());
    &rest[..end]
}

/// One (pipeline, reason) of a window, for the top lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Item {
    pipeline: usize,
    why: Why,
    dropped: u64,
}

/// The lines' items: at most `most`, the first `each` of every reason among
/// them, then the others by drops; most drops first (ties by reason and
/// pipeline, so the same counts give the same lines).
fn pick(mut items: Vec<Item>, most: usize, each: usize) -> Vec<Item> {
    items.sort_unstable_by(|a, b| b.dropped.cmp(&a.dropped).then(a.why.cmp(&b.why)).then(a.pipeline.cmp(&b.pipeline)));
    let mut taken = vec![false; items.len()];
    let mut per_why = [0usize; WHYS];
    let mut count = 0;
    for (i, item) in items.iter().enumerate() {
        if count < most && per_why[item.why as usize] < each {
            per_why[item.why as usize] += 1;
            taken[i] = true;
            count += 1;
        }
    }
    for t in &mut taken {
        if count >= most {
            break;
        }
        if !*t {
            *t = true;
            count += 1;
        }
    }
    items.into_iter().zip(taken).filter(|(_, t)| *t).map(|(item, _)| item).collect()
}

/// The top lines of a window.
const TOP: usize = 15;
/// Of them, the most taken for each reason before the others.
const TOP_EACH: usize = 2;
/// A window's length: `super::flush` is called with the frame meter's lines,
/// about every second; these lines are written every 5 s.
const WINDOW: Duration = Duration::from_millis(4_500);

/// When the window began, and its frames so far.
static FRAMES: Mutex<(Option<Instant>, f64)> = Mutex::new((None, 0.0));

/// The window's lines (`super::flush`), `frames` frames since the last
/// call: written once the window is 5 s long.
pub(crate) fn flush(frames: f64) {
    let frames = {
        let mut window = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
        window.1 += frames;
        let now = Instant::now();
        let began = *window.0.get_or_insert(now);
        if now.duration_since(began) < WINDOW {
            return;
        }
        let frames = window.1;
        *window = (Some(now), 0.0);
        frames
    };
    lines(frames);
    unmade::lines();
}

/// The drops' lines over `frames` frames.
fn lines(frames: f64) {
    let map = MAP.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let totals: [[u64; WHYS]; 2] = std::array::from_fn(|i| std::array::from_fn(|w| TOTALS[i][w].swap(0, Relaxed)));
    let unrecorded = UNRECORDED.swap(0, Relaxed);
    let all: u64 = totals.iter().flatten().sum();
    if all == 0 {
        return;
    }
    let per = |n: u64| n as f64 / frames.max(1.0);
    let indirect: u64 = totals[1].iter().sum();
    tracing::info!(
        "insight drops: line=window frames={frames:.0} dropped={all} per_frame={:.1} indirect={indirect} pipelines={} unrecorded={unrecorded}",
        per(all),
        map.len()
    );
    for why in Why::ALL {
        let [direct, indirect] = [0, 1].map(|i| totals[i][why as usize]);
        if direct + indirect == 0 {
            continue;
        }
        let pipelines = map.values().filter(|e| e.counts[why as usize] > 0).count();
        tracing::info!(
            "insight drops: line=why why={} dropped={} per_frame={:.1} indirect={indirect} pipelines={pipelines}",
            why.key(),
            direct + indirect,
            per(direct + indirect)
        );
    }
    let items = map
        .iter()
        .flat_map(|(&pipeline, e)| {
            Why::ALL.into_iter().filter(|w| e.counts[*w as usize] > 0).map(move |why| Item { pipeline, why, dropped: e.counts[why as usize] })
        })
        .collect();
    let untranslated = UNTRANSLATED.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    for (rank, item) in pick(items, TOP, TOP_EACH).into_iter().enumerate() {
        let e = &map[&item.pipeline];
        let detail = match item.why {
            Why::LeftOut => e.rule.map(|rule| format!(" rule={} detail={}", rule_switch(rule), quoted(rule))),
            Why::NotTranslated => {
                let errors: Vec<String> = e
                    .shaders
                    .iter()
                    .filter_map(|s| untranslated.get(&s.hash).map(|error| format!("{}: {error}", s.hash)))
                    .collect();
                (!errors.is_empty()).then(|| format!(" detail={}", quoted(&errors.join("; "))))
            }
            Why::Refused => refused.get(&hashes(&e.shaders)).map(|what| format!(" detail={}", quoted(what))),
            _ => None,
        };
        let stages: Vec<String> = e.shaders.iter().map(|s| s.label()).collect();
        let stages = if stages.is_empty() { "(no pipeline set)".to_owned() } else { stages.join(" | ") };
        tracing::info!(
            "insight drops: line=top rank={} why={} pipeline={:#x} dropped={} per_frame={:.1} indirect={}{} stages={}",
            rank + 1,
            item.why.key(),
            item.pipeline,
            item.dropped,
            per(item.dropped),
            e.indirect[item.why as usize],
            detail.unwrap_or_default(),
            quoted(&stages)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(pipeline: usize, why: Why, dropped: u64) -> Item {
        Item { pipeline, why, dropped }
    }

    #[test]
    fn the_top_takes_each_reasons_first_and_then_the_most() {
        let items = vec![
            item(1, Why::LeftOut, 500),
            item(2, Why::LeftOut, 400),
            item(3, Why::LeftOut, 300),
            item(4, Why::NotTranslated, 2),
            item(5, Why::BeingMade, 50),
            item(6, Why::LeftOut, 200),
        ];
        // Four lines: the first two left out, the one not translated and the
        // one being made, though the third left out has more drops.
        let top = pick(items.clone(), 4, 2);
        assert_eq!(top.iter().map(|i| i.pipeline).collect::<Vec<_>>(), vec![1, 2, 5, 4]);
        // More room: the rest by drops.
        let top = pick(items.clone(), 5, 2);
        assert_eq!(top.iter().map(|i| i.pipeline).collect::<Vec<_>>(), vec![1, 2, 3, 5, 4]);
        // At most `most`, whatever the reasons.
        assert_eq!(pick(items.clone(), 2, 2).len(), 2);
        assert_eq!(pick(items, 15, 2).len(), 6);
        assert!(pick(Vec::new(), 15, 2).is_empty());
    }

    #[test]
    fn ties_keep_their_order() {
        let items = vec![item(9, Why::Other, 5), item(3, Why::Other, 5), item(7, Why::LeftOut, 5)];
        let top = pick(items, 15, 2);
        assert_eq!(top, vec![item(7, Why::LeftOut, 5), item(3, Why::Other, 5), item(9, Why::Other, 5)]);
    }

    #[test]
    fn a_standing_gives_its_reason() {
        assert_eq!(Standing::LeftOut("x").why(false), Why::LeftOut);
        assert_eq!(Standing::BeingMade.why(false), Why::BeingMade);
        assert_eq!(Standing::NotAsked.why(true), Why::BuilderOff);
        assert_eq!(Standing::NotAsked.why(false), Why::Other);
        assert_eq!(Standing::Made.why(true), Why::Other);
        assert_eq!(Why::ALL.len(), WHYS);
        for (i, why) in Why::ALL.into_iter().enumerate() {
            assert_eq!(why as usize, i);
        }
    }

    #[test]
    fn errors_rules_and_reasons_in_short() {
        assert_eq!(
            short_error("converter shader.dxil v1: GFX10 code at 0x218: a lane mask exchanged where not every lane runs is not supported"),
            "at 0x218: a lane mask exchanged where not every lane runs"
        );
        assert_eq!(short_error("the container does not parse"), "the container does not parse");
        assert_eq!(rule_switch("shades ray-tracing hits while the structure builder is off (VICTORY_RT_RESOLVE=1 makes it)"), "VICTORY_RT_RESOLVE");
        assert_eq!(rule_switch("named in VICTORY_LEAVE_OUT"), "VICTORY_LEAVE_OUT");
        assert_eq!(rule_switch("no switch"), "-");
        assert_eq!(quoted("a \"b\" c"), "\"a 'b' c\"");
        NOTED.set(None);
        why_indirect("arguments outside title buffers");
        assert_eq!(NOTED.take(), Some(Why::Arguments));
        why(Why::NoSlots);
        why_indirect("prepare failed");
        assert_eq!(NOTED.take(), Some(Why::NoSlots));
        why_indirect("prepare failed");
        assert_eq!(NOTED.take(), Some(Why::Bind));
        why_indirect("pipeline mismatch (compute true, mesh false, topology 4)");
        assert_eq!(NOTED.take(), Some(Why::Kind));
        why_indirect("not bounded (no clamp, or arguments not 4-byte aligned)");
        assert_eq!(NOTED.take(), Some(Why::Signature));
    }
}
