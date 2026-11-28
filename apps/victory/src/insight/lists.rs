//! The report's section from the log's "insight lists:" lines (what
//! translating the title's lists costs our list threads), written every 5 s
//! by crates/victory-gpu/src/insight/lists.rs: a window's calls and their
//! time, the share of it the threads were on the processor ("window"); by
//! kind of call ("kinds": calls a frame / ms a frame); inside draws and
//! dispatches by step, from the sampled ones ("steps": ms a frame / entries a
//! sampled call); how the draws' tables were bound and where the host
//! descriptors of their slots came from ("views": a frame); the waits at the
//! locks every draw takes ("locks": the list threads' ms and waits a frame /
//! the other threads'); the copies of single buffer views' bytes made, made in
//! spare buffers and let go ("exact": a frame); and the window's slowest
//! calls ("worst").

use std::collections::BTreeMap;
use std::fmt::Write;

/// The slowest calls in the table.
const WORST: usize = 15;

/// What the kinds of calls are, as the lines name them.
const KINDS: [(&str, &str); 21] = [
    ("draw", "draws"),
    ("indexed", "indexed draws"),
    ("mesh", "mesh dispatches"),
    ("dispatch", "dispatches"),
    ("indirect", "indirect executions"),
    ("tables", "root tables"),
    ("roots", "root constants and views"),
    ("pipeline", "pipelines set"),
    ("heaps", "heaps set"),
    ("targets", "render targets"),
    ("fixed", "viewports, scissors, blend, stencil, topology"),
    ("buffers", "vertex and index buffers"),
    ("barriers", "barriers and syncs"),
    ("copies", "copies"),
    ("clears", "clears"),
    ("resolves", "resolves"),
    ("queries", "queries"),
    ("values", "memory values written or waited for"),
    ("begin", "resets"),
    ("close", "closes (with the waits for the heap pass)"),
    ("upload", "memory handed out"),
];

/// What the steps are.
const STEPS: [(&str, &str); 25] = [
    ("own", "the call's own code and the host list's methods"),
    ("lookup", "the pipeline lookup"),
    ("set", "heaps, root signature and pipeline state set"),
    ("texture_pass", "the pass over textures picked by index"),
    ("tables", "descriptor tables: planning, hashing, tables made before"),
    ("views", "host descriptors of table slots looked up (records, views, made before)"),
    ("made", "host views made by the driver (Create*View) and our making"),
    ("copied", "made views copied into table slots, their resources held"),
    ("hosted", "host copies of textures found (and made) for views"),
    ("create", "resources made and let go by the driver (buffers, textures, heaps; made resident, mapped)"),
    ("slots", "dynamic slots taken"),
    ("constants", "constant buffers copied"),
    ("checks", "what table views read made ready, the rest"),
    ("placed", "resources of placed texture views found"),
    ("alias", "textures the host writes in the same memory"),
    ("upload", "texture uploads asked for"),
    ("find", "host copies of buffers found (and made)"),
    ("refresh", "host-copy ranges noted to refresh or as written"),
    ("states", "texture states and depth twins"),
    ("memory", "title memory by address"),
    ("user_data", "user data of the root signature"),
    ("root_views", "root views"),
    ("heap_pass", "the pass over the heap's buffer views"),
    ("vertex", "vertex and index buffers"),
    ("insight", "the textures insight's look"),
];

/// What the views line counts, a frame (crates/victory-gpu/src/insight/lists.rs
/// `Count`), in the order of the table.
const VIEWS: [(&str, &str); 13] = [
    ("tables_in_place", "tables bound where they lie in the host heap"),
    ("afresh_constant", "tables made afresh: for a constant buffer in them (256 bytes on the host, 16 on the console)"),
    ("afresh_run", "tables made afresh: for want of one run of host slots"),
    ("afresh_other", "tables made afresh: for a view read as another kind"),
    ("afresh_later", "tables made afresh: for a texture not to be shown in place yet (new, nothing uploaded)"),
    ("afresh_again", "of those, the same table again in the list (nothing made)"),
    ("made", "slots of tables made afresh: views made by the driver"),
    ("copied", "slots of tables made afresh: views the list made before, copied"),
    ("null", "slots of tables made afresh: null views"),
    ("constant", "slots of tables made afresh: constant buffers"),
    ("unchanged", "slots of tables in place: made before and unchanged"),
    ("mirrored", "slots of tables in place: made now"),
    ("switched", "a thread's views let go for another list (VICTORY_LIST_VIEWS_HELD=0)"),
];

/// What the locks are, and the switch that leaves it behind where one does.
const LOCKS: [(&str, &str); 14] = [
    ("views", "the title's views"),
    ("placed", "resources of placed texture views (VICTORY_QUICK_LOOKUPS)"),
    ("partly", "textures viewed from a smaller level (VICTORY_QUICK_LOOKUPS)"),
    ("targets", "textures the host writes, by address (VICTORY_QUICK_LOOKUPS)"),
    ("host_written", "textures the host copied into (VICTORY_QUICK_LOOKUPS)"),
    ("buffers", "title buffers and their copies (VICTORY_COPY_APART)"),
    ("texture", "a texture's host copy"),
    ("exact", "copies of single views' bytes and their spare buffers (VICTORY_EXACT_RECYCLE)"),
    ("aside", "the queue new memory is waited for with (VICTORY_WAIT_RESIDENT)"),
    ("tracked", "host copies the card may own (VICTORY_CARD_OWNED)"),
    ("through", "copy buffers of views placed in a texture the host writes"),
    ("pool_textures", "the blocks textures are cut from (VICTORY_TEXTURE_POOL)"),
    ("loose", "windows of title memory outside buffers"),
    ("staging", "the textures' staging buffers"),
];

/// What the exact line counts, a frame, in the order of the table.
const EXACT: [(&str, &str); 9] = [
    ("asked", "asked for"),
    ("asked_raw", "of them only by the rule for structured views without raw twins (on their element, off 16 bytes; NVIDIA)"),
    ("new_raw", "copies new for those (made or in a spare)"),
    ("made", "made in a buffer made for it"),
    ("reused", "made in the spare buffer of one let go"),
    ("let_go", "buffers let go (no room among the spares, or made twice)"),
    ("made_ms", "ms the driver took to make those buffers (all threads)"),
    ("spares", "spare buffers kept at the window's end"),
    ("spare_mb", "MB of them"),
];

/// The `key=value` fields of `line` after `prefix` (values without spaces,
/// or in double quotes); `None` if the line has no `prefix`.
fn fields<'a>(line: &'a str, prefix: &str) -> Option<BTreeMap<&'a str, &'a str>> {
    let mut rest = &line[line.find(prefix)? + prefix.len()..];
    let mut out = BTreeMap::new();
    loop {
        rest = rest.trim_start();
        let Some(eq) = rest.find('=') else { break };
        let key = &rest[..eq];
        if key.is_empty() || key.contains(' ') {
            break;
        }
        rest = &rest[eq + 1..];
        let value = if let Some(quoted) = rest.strip_prefix('"') {
            let end = quoted.find('"').unwrap_or(quoted.len());
            rest = quoted.get(end + 1..).unwrap_or("");
            &quoted[..end]
        } else {
            let end = rest.find(' ').unwrap_or(rest.len());
            let value = &rest[..end];
            rest = &rest[end..];
            value
        };
        out.insert(key, value);
    }
    Some(out)
}

fn number(fields: &BTreeMap<&str, &str>, key: &str) -> f64 {
    fields.get(key).and_then(|v| v.parse().ok()).unwrap_or(0.0)
}

/// The `/`-separated numbers of a field.
fn parts(value: &str) -> Vec<f64> {
    value.split('/').map(|p| p.parse().unwrap_or(0.0)).collect()
}

/// One of the slowest calls.
#[derive(Debug, Default)]
struct Worst {
    kind: String,
    us: f64,
    frame: u64,
    step: String,
    step_us: f64,
    stages: String,
}

/// The lines of a run, added up: per frame figures times their window's
/// frames.
#[derive(Debug, Default)]
struct Run {
    windows: usize,
    frames: f64,
    /// Window fields (calls, ms, drawn, drawn_ms, pieces, threads) times
    /// frames; on_cpu times the window's ms.
    sums: BTreeMap<String, f64>,
    /// By kind: calls and ms.
    kinds: BTreeMap<String, [f64; 2]>,
    /// By step: ms, entries (times sampled calls), and the frames of the
    /// windows that had steps; the sampled calls.
    steps: BTreeMap<String, [f64; 2]>,
    step_frames: f64,
    sampled: f64,
    sampled_us: f64,
    /// By lock: list threads' ms and waits, the others' ms and waits.
    locks: BTreeMap<String, [f64; 4]>,
    /// The views line's counts a frame, times the window's frames; and the
    /// frames of the windows that had one.
    views: BTreeMap<String, f64>,
    view_frames: f64,
    worst: Vec<Worst>,
    /// Host copies of title buffers made with the table let go since the
    /// start, and of them the ones made twice (the last window's).
    apart: [f64; 2],
    /// The exact line's counts a frame, times the window's frames (the
    /// spares: the last window's); and the frames of the windows that had
    /// one.
    exact: BTreeMap<String, f64>,
    exact_frames: f64,
}

impl Run {
    fn read(log: &str) -> Run {
        let mut run = Run::default();
        // The frames of the window the lines that follow are of.
        let mut frames = 0.0;
        for line in log.lines() {
            let Some(f) = fields(line, "insight lists: ") else { continue };
            match f.get("line").copied() {
                Some("window") => {
                    frames = number(&f, "frames");
                    if frames <= 0.0 {
                        continue;
                    }
                    run.windows += 1;
                    run.frames += frames;
                    for key in ["calls", "ms", "drawn", "drawn_ms", "pieces", "threads"] {
                        *run.sums.entry(key.to_owned()).or_default() += number(&f, key) * frames;
                    }
                    *run.sums.entry("on_cpu".to_owned()).or_default() += number(&f, "on_cpu") * number(&f, "ms") * frames;
                    if let Some(apart) = f.get("copies_apart") {
                        let p = parts(apart);
                        run.apart = [p.first().copied().unwrap_or(0.0), p.get(1).copied().unwrap_or(0.0)];
                    }
                }
                Some("kinds") => {
                    for (key, value) in f.iter().filter(|(k, _)| **k != "line") {
                        let p = parts(value);
                        let k = run.kinds.entry((*key).to_owned()).or_default();
                        k[0] += p.first().copied().unwrap_or(0.0) * frames;
                        k[1] += p.get(1).copied().unwrap_or(0.0) * frames;
                    }
                }
                Some("steps") => {
                    let sampled = number(&f, "sampled");
                    run.sampled += sampled;
                    run.sampled_us += number(&f, "sampled_us") * sampled;
                    run.step_frames += frames;
                    for (key, value) in f.iter().filter(|(k, _)| !["line", "sampled", "sampled_us"].contains(*k)) {
                        let p = parts(value);
                        let s = run.steps.entry((*key).to_owned()).or_default();
                        s[0] += p.first().copied().unwrap_or(0.0) * frames;
                        s[1] += p.get(1).copied().unwrap_or(0.0) * sampled;
                    }
                }
                Some("views") => {
                    run.view_frames += frames;
                    for (key, value) in f.iter().filter(|(k, _)| **k != "line") {
                        *run.views.entry((*key).to_owned()).or_default() += value.parse::<f64>().unwrap_or(0.0) * frames;
                    }
                }
                Some("locks") => {
                    for (key, value) in f.iter().filter(|(k, _)| **k != "line") {
                        let p = parts(value);
                        let l = run.locks.entry((*key).to_owned()).or_default();
                        for (i, v) in l.iter_mut().enumerate() {
                            *v += p.get(i).copied().unwrap_or(0.0) * frames;
                        }
                    }
                }
                Some("exact") => {
                    run.exact_frames += frames;
                    for (key, value) in f.iter().filter(|(k, _)| **k != "line") {
                        let v = value.parse::<f64>().unwrap_or(0.0);
                        if matches!(*key, "spares" | "spare_mb") {
                            run.exact.insert((*key).to_owned(), v);
                        } else {
                            *run.exact.entry((*key).to_owned()).or_default() += v * frames;
                        }
                    }
                }
                Some("worst") => run.worst.push(Worst {
                    kind: f.get("kind").copied().unwrap_or("").to_owned(),
                    us: number(&f, "us"),
                    frame: number(&f, "frame") as u64,
                    step: f.get("step").copied().unwrap_or("").to_owned(),
                    step_us: number(&f, "step_us"),
                    stages: f.get("stages").copied().unwrap_or("").to_owned(),
                }),
                _ => {}
            }
        }
        run.worst.sort_by(|a, b| b.us.total_cmp(&a.us));
        run.worst.truncate(WORST);
        run
    }

    /// A window field's average a frame.
    fn mean(&self, key: &str) -> f64 {
        if self.frames > 0.0 { self.sums.get(key).copied().unwrap_or(0.0) / self.frames } else { 0.0 }
    }

    /// The share of their translating time the list threads were on the
    /// processor.
    fn on_cpu(&self) -> f64 {
        let ms = self.sums.get("ms").copied().unwrap_or(0.0);
        if ms > 0.0 { self.sums.get("on_cpu").copied().unwrap_or(0.0) / ms } else { 0.0 }
    }

    /// By kind: calls and ms a frame, most time first.
    fn kinds(&self) -> Vec<(String, f64, f64)> {
        let f = self.frames.max(1.0);
        let mut out: Vec<_> = self.kinds.iter().map(|(k, v)| (k.clone(), v[0] / f, v[1] / f)).collect();
        out.sort_by(|a, b| b.2.total_cmp(&a.2));
        out
    }

    /// By step: ms a frame and entries a sampled call, most time first.
    fn steps(&self) -> Vec<(String, f64, f64)> {
        let f = self.step_frames.max(1.0);
        let n = self.sampled.max(1.0);
        let mut out: Vec<_> = self.steps.iter().map(|(k, v)| (k.clone(), v[0] / f, v[1] / n)).collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out
    }

    /// A views count a frame.
    fn view(&self, key: &str) -> f64 {
        if self.view_frames > 0.0 { self.views.get(key).copied().unwrap_or(0.0) / self.view_frames } else { 0.0 }
    }

    /// An exact count a frame (the spares as the last window had them).
    fn exact(&self, key: &str) -> f64 {
        let v = self.exact.get(key).copied().unwrap_or(0.0);
        if matches!(key, "spares" | "spare_mb") {
            v
        } else if self.exact_frames > 0.0 {
            v / self.exact_frames
        } else {
            0.0
        }
    }

    /// By lock: the list threads' ms and waits a frame, the others', most
    /// list threads' time first.
    fn locks(&self) -> Vec<(String, [f64; 4])> {
        let f = self.frames.max(1.0);
        let mut out: Vec<_> = self.locks.iter().map(|(k, v)| (k.clone(), v.map(|x| x / f))).collect();
        out.sort_by(|a, b| (b.1[0] + b.1[2]).total_cmp(&(a.1[0] + a.1[2])));
        out
    }
}

fn named<'a>(names: &[(&str, &'a str)], key: &str) -> Option<&'a str> {
    names.iter().find(|(k, _)| *k == key).map(|(_, n)| *n)
}

fn share(part: f64, whole: f64) -> f64 {
    if whole > 0.0 { 100.0 * part / whole } else { 0.0 }
}

pub fn section(log: &str) -> String {
    let run = Run::read(log);
    if run.windows == 0 {
        return String::new();
    }
    let mut page = String::new();
    let _ = writeln!(page, "## What translating the title's lists costs\n");
    let _ = writeln!(
        page,
        "Our list threads (`VICTORY_THIN=1`) make the title's list calls on host lists (the insight's list lines, every 5 s): \
         every call is timed by its kind; one draw or dispatch in eight of each thread by the steps inside it (each step's own \
         time); waits at the locks every draw takes are counted where another thread held the lock.\n"
    );
    let (calls, ms) = (run.mean("calls"), run.mean("ms"));
    let on_cpu = run.on_cpu();
    let _ = writeln!(
        page,
        "- {:.0} frames ({} windows): {calls:.0} list calls a frame in {ms:.1} ms of the list threads' time ({:.1} us a call), \
         on {:.1} threads; on the processor {:.0} % of that time, standing {:.0} %",
        run.frames,
        run.windows,
        if calls > 0.0 { 1000.0 * ms / calls } else { 0.0 },
        run.mean("threads"),
        100.0 * on_cpu,
        100.0 * (1.0 - on_cpu)
    );
    let (drawn, drawn_ms) = (run.mean("drawn"), run.mean("drawn_ms"));
    let _ = writeln!(
        page,
        "- draws and dispatches of every kind: {drawn:.0} a frame in {drawn_ms:.1} ms ({:.0} % of the time, {:.1} us each); \
         {:.0} of them sampled, {:.1} us each",
        share(drawn_ms, ms),
        if drawn > 0.0 { 1000.0 * drawn_ms / drawn } else { 0.0 },
        run.sampled,
        if run.sampled > 0.0 { run.sampled_us / run.sampled } else { 0.0 }
    );
    if run.apart[0] > 0.0 {
        let _ = writeln!(
            page,
            "- host copies of title buffers made with the table of buffers let go (VICTORY_COPY_APART): {:.0} in the run, {:.0} \
             of them made twice by two threads at once (one let go unused)",
            run.apart[0], run.apart[1]
        );
    }
    let _ = writeln!(page);

    let kinds = run.kinds();
    if !kinds.is_empty() {
        let _ = writeln!(page, "| calls | a frame | ms a frame | us a call | of the time |\n|---|---|---|---|---|");
        for (key, n, k_ms) in &kinds {
            let _ = writeln!(
                page,
                "| {} | {n:.0} | {k_ms:.2} | {:.2} | {:.0} % |",
                named(&KINDS, key).unwrap_or(key),
                if *n > 0.0 { 1000.0 * k_ms / n } else { 0.0 },
                share(*k_ms, ms)
            );
        }
        let _ = writeln!(page);
    }

    let steps = run.steps();
    let steps_ms: f64 = steps.iter().map(|s| s.1).sum();
    if !steps.is_empty() {
        let _ = writeln!(
            page,
            "Inside draws and dispatches (from the sampled ones, scaled to all by time; a step's own time, less the steps \
             inside it):\n"
        );
        let _ = writeln!(page, "| step | ms a frame | of draws' time | times in a call |\n|---|---|---|---|");
        for (key, s_ms, n) in &steps {
            let _ = writeln!(page, "| {} | {s_ms:.2} | {:.0} % | {n:.1} |", named(&STEPS, key).unwrap_or(key), share(*s_ms, steps_ms));
        }
        let _ = writeln!(page);
    }

    if run.view_frames > 0.0 {
        let _ = writeln!(
            page,
            "The draws' tables and where the host descriptors of their slots came from, a frame \
             (`VICTORY_LIST_VIEWS_HELD`, `VICTORY_LIST_HOLDS`):\n"
        );
        let _ = writeln!(page, "| tables and slots | a frame |\n|---|---|");
        for (key, name) in VIEWS {
            let _ = writeln!(page, "| {name} | {:.1} |", run.view(key));
        }
        let _ = writeln!(page);
    }

    if run.exact_frames > 0.0 {
        let _ = writeln!(
            page,
            "Copies of single buffer views' own bytes (views off their copy's elements, `crate::shadow::exact`), a frame \
             (`VICTORY_EXACT_RECYCLE`, `VICTORY_EXACT_RELEASE_ASIDE`):\n"
        );
        let _ = writeln!(page, "| copies of views' bytes | a frame |\n|---|---|");
        for (key, name) in EXACT {
            let value = run.exact(key);
            let more = match key {
                "made" => format!(" ({:.1} MB)", run.exact("made_mb")),
                "reused" => format!(" ({:.1} MB, {:.0} % of those made)", run.exact("reused_mb"), share(value, value + run.exact("made"))),
                _ => String::new(),
            };
            let _ = writeln!(page, "| {name} | {value:.1}{more} |");
        }
        let _ = writeln!(page);
    }

    let locks = run.locks();
    let lock_ms: f64 = locks.iter().map(|l| l.1[0]).sum();
    if !locks.is_empty() {
        let _ = writeln!(page, "Waits at locks another thread held, a frame:\n");
        let _ = writeln!(page, "| lock | list threads ms | waits | other threads ms | waits |\n|---|---|---|---|---|");
        for (key, [l_ms, l_n, o_ms, o_n]) in &locks {
            let _ = writeln!(page, "| {} | {l_ms:.2} | {l_n:.0} | {o_ms:.2} | {o_n:.0} |", named(&LOCKS, key).unwrap_or(key));
        }
        let _ = writeln!(page);
    }

    if !run.worst.is_empty() {
        let _ = writeln!(page, "The slowest calls of the run (the {} slowest of each window's ten):\n", WORST);
        let _ = writeln!(page, "| call | us | frame | the step that took most | programs |\n|---|---|---|---|---|");
        for w in &run.worst {
            let step = if w.step.is_empty() { String::new() } else { format!("{} {:.0} us", named(&STEPS, &w.step).unwrap_or(&w.step), w.step_us) };
            let stages = if w.stages.is_empty() || w.stages == "-" { String::new() } else { format!("`{}`", w.stages) };
            let _ = writeln!(page, "| {} | {:.0} | {} | {step} | {stages} |", named(&KINDS, &w.kind).unwrap_or(&w.kind), w.us, w.frame);
        }
        let _ = writeln!(page);
    }

    let mut findings = Vec::new();
    if ms > 0.0 && on_cpu < 0.6 {
        let top: Vec<String> = locks
            .iter()
            .filter(|l| l.1[0] >= 0.05)
            .take(3)
            .map(|(key, v)| format!("{} {:.1} ms", named(&LOCKS, key).unwrap_or(key), v[0]))
            .collect();
        findings.push(format!(
            "**Our list threads stood for {:.0} % of their translating** ({:.1} of {ms:.1} ms a frame not on the processor): \
             the locks counted here made them wait {lock_ms:.1} ms a frame{}; the rest is other waits (the driver, page faults, \
             the heap pass at a list's close: the closes' time).",
            100.0 * (1.0 - on_cpu),
            ms * (1.0 - on_cpu),
            if top.is_empty() { String::new() } else { format!(" ({})", top.join(", ")) }
        ));
    }
    if drawn_ms > 0.0 && !steps.is_empty() {
        let top: Vec<String> = steps
            .iter()
            .take(3)
            .map(|(key, s_ms, _)| format!("{} {s_ms:.1} ms ({:.0} %)", named(&STEPS, key).unwrap_or(key), share(*s_ms, steps_ms)))
            .collect();
        findings.push(format!(
            "**Draws and dispatches take {:.0} % of the list threads' time**, {:.1} us each where the console records one in about \
             a microsecond; inside them most in: {}.",
            share(drawn_ms, ms),
            if drawn > 0.0 { 1000.0 * drawn_ms / drawn } else { 0.0 },
            top.join(", ")
        ));
    }
    let afresh: f64 = ["afresh_constant", "afresh_run", "afresh_other", "afresh_later"].iter().map(|k| run.view(k)).sum();
    let slots: f64 = ["made", "copied", "null", "constant"].iter().map(|k| run.view(k)).sum();
    if slots > 0.0 && afresh > 0.0 {
        findings.push(format!(
            "**{:.0} % of the tables were made afresh** ({afresh:.0} a frame, {:.0} % of them for a constant buffer), \
             {slots:.0} slots a frame: {:.0} % of them views made by the driver, {:.0} % copied from views the list made before.",
            share(afresh, afresh + run.view("tables_in_place")),
            share(run.view("afresh_constant"), afresh),
            share(run.view("made"), slots),
            share(run.view("copied"), slots)
        ));
    }
    if let Some((key, n, k_ms)) = kinds.iter().find(|k| !matches!(k.0.as_str(), "draw" | "indexed" | "mesh" | "dispatch" | "indirect"))
        && share(*k_ms, ms) >= 10.0
    {
        findings.push(format!(
            "**{} take {:.0} % of the time** ({n:.0} a frame, {:.1} us each): more than such a call should cost.",
            named(&KINDS, key).unwrap_or(key),
            share(*k_ms, ms),
            if *n > 0.0 { 1000.0 * k_ms / n } else { 0.0 }
        ));
    }
    if !findings.is_empty() {
        let _ = writeln!(page, "Findings:\n");
        for f in findings.iter().take(4) {
            let _ = writeln!(page, "- {f}");
        }
        let _ = writeln!(page);
    }
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
2026-11-28T01:47:00Z  INFO victory_gpu::insight::lists: insight lists: line=window frames=50 threads=12 calls=45000 ms=400.0 us_call=8.89 on_cpu=0.300 pieces=350.0 drawn=2600 drawn_ms=320.0 sampled=16250
2026-11-28T01:47:00Z  INFO victory_gpu::insight::lists: insight lists: line=kinds draw=1500.0/180.00 indexed=900.0/120.00 dispatch=200.0/20.00 tables=20000.0/30.00 barriers=1000.0/50.00
2026-11-28T01:47:00Z  INFO victory_gpu::insight::lists: insight lists: line=steps sampled=16250 sampled_us=123.00 placed=100.00/10.00 checks=60.00/10.00 own=40.00/1.00 tables=20.00/2.00
2026-11-28T01:47:00Z  INFO victory_gpu::insight::lists: insight lists: line=locks placed=90.00/5000.0/1.00/10.0 views=20.00/800.0/5.00/100.0
2026-11-28T01:47:00Z  INFO victory_gpu::insight::lists: insight lists: line=worst rank=1 kind=draw us=5400.0 frame=2038 step=find step_us=5000.0 stages=\"VS_A (1) | PS_B (2)\"
2026-11-28T01:47:00Z  INFO victory_gpu::insight::lists: insight lists: line=worst rank=2 kind=close us=900.0 frame=2040 stages=\"-\"
2026-11-28T01:47:05Z  INFO victory_gpu::insight::lists: insight lists: line=window frames=50 threads=12 calls=55000 ms=600.0 us_call=10.91 on_cpu=0.400 pieces=360.0 drawn=2600 drawn_ms=480.0 sampled=16250 copies_apart=4281/3
2026-11-28T01:47:05Z  INFO victory_gpu::insight::lists: insight lists: line=kinds draw=1500.0/280.00 indexed=900.0/180.00 dispatch=200.0/20.00 tables=30000.0/40.00 barriers=1000.0/80.00
2026-11-28T01:47:05Z  INFO victory_gpu::insight::lists: insight lists: line=steps sampled=16250 sampled_us=184.00 placed=200.00/10.00 checks=100.00/10.00 own=60.00/1.00 tables=40.00/2.00 made=30.00/4.00
2026-11-28T01:47:05Z  INFO victory_gpu::insight::lists: insight lists: line=exact asked=2000.0 made=40.0 reused=360.0 let_go=1.0 made_mb=2.50 reused_mb=22.50 made_ms=50.00 spares=512 spare_mb=32.0 asked_raw=500.0 new_raw=12.0
2026-11-28T01:47:05Z  INFO victory_gpu::insight::lists: insight lists: line=views tables_in_place=1000.0 afresh_constant=2400.0 afresh_run=100.0 afresh_other=0.0 afresh_again=500.0 made=6000.0 copied=14000.0 null=0.0 constant=2500.0 unchanged=3000.0 mirrored=10.0 switched=0.0
";

    #[test]
    fn the_lines_add_up_over_the_run() {
        let run = Run::read(LOG);
        assert_eq!(run.windows, 2);
        assert_eq!(run.frames, 100.0);
        assert_eq!(run.mean("calls"), 50000.0);
        assert_eq!(run.mean("ms"), 500.0);
        // Weighted by the windows' time: (0.3 * 400 + 0.4 * 600) / 1000.
        assert!((run.on_cpu() - 0.36).abs() < 1e-9);
        let kinds = run.kinds();
        assert_eq!(kinds[0], ("draw".to_owned(), 1500.0, 230.0));
        let steps = run.steps();
        assert_eq!(steps[0].0, "placed");
        assert!((steps[0].1 - 150.0).abs() < 1e-9 && (steps[0].2 - 10.0).abs() < 1e-9);
        // The lock line of one window over the run's frames.
        let locks = run.locks();
        assert_eq!(locks[0].0, "placed");
        assert!((locks[0].1[0] - 45.0).abs() < 1e-9 && (locks[0].1[1] - 2500.0).abs() < 1e-9);
        assert_eq!(run.worst.len(), 2);
        assert_eq!((run.worst[0].kind.as_str(), run.worst[0].frame), ("draw", 2038));
    }

    #[test]
    fn the_section_says_where_the_time_went() {
        let page = section(LOG);
        assert!(page.starts_with("## What translating the title's lists costs"), "{page}");
        assert!(page.contains("50000 list calls a frame in 500.0 ms"), "{page}");
        assert!(page.contains("on the processor 36 % of that time, standing 64 %"), "{page}");
        assert!(page.contains("| draws | 1500 | 230.00 | 153.33 | 46 % |"), "{page}");
        assert!(page.contains("| resources of placed texture views found | 150.00 |"), "{page}");
        assert!(page.contains("| resources of placed texture views (VICTORY_QUICK_LOOKUPS) | 45.00 | 2500 |"), "{page}");
        assert!(page.contains("| draws | 5400 | 2038 | host copies of buffers found (and made) 5000 us | `VS_A (1) | PS_B (2)` |"), "{page}");
        assert!(page.contains("**Our list threads stood for 64 % of their translating**"), "{page}");
        assert!(page.contains("**Draws and dispatches take 80 % of the list threads' time**"), "{page}");
        assert!(page.contains("**barriers and syncs take 13 % of the time**"), "{page}");
        assert!(page.contains("(VICTORY_COPY_APART): 4281 in the run, 3 of them made twice"), "{page}");
        // The views line of one window over its own frames.
        assert!(page.contains("| tables made afresh: for a constant buffer in them (256 bytes on the host, 16 on the console) | 2400.0 |"), "{page}");
        assert!(page.contains("| slots of tables made afresh: views made by the driver | 6000.0 |"), "{page}");
        assert!(page.contains("| host views made by the driver (Create*View) and our making | 15.00 |"), "{page}");
        assert!(page.contains("**71 % of the tables were made afresh** (2500 a frame, 96 % of them for a constant buffer), 22500 slots a frame: 27 % of them views made by the driver, 62 % copied"), "{page}");
        // The exact line of one window over its own frames.
        assert!(page.contains("| made in a buffer made for it | 40.0 (2.5 MB) |"), "{page}");
        assert!(page.contains("| made in the spare buffer of one let go | 360.0 (22.5 MB, 90 % of those made) |"), "{page}");
        assert!(page.contains("| spare buffers kept at the window's end | 512.0 |"), "{page}");
        assert!(page.contains("| of them only by the rule for structured views without raw twins (on their element, off 16 bytes; NVIDIA) | 500.0 |"), "{page}");
        assert!(page.contains("| copies new for those (made or in a spare) | 12.0 |"), "{page}");
        assert_eq!(section("no lines of ours\n"), "");
    }
}
