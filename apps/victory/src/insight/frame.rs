//! The report's section from the log's "insight frame:" lines (the frame's
//! anatomy: which path set each frame's length (the title's own threads, our
//! submitting thread, the card), what the title waited for, and what happened
//! in the frames that took longest), written every 5 s by
//! crates/victory-gpu/src/insight/frame.rs: a window's frames by the path that
//! bound them (with their frame times in buckets), its average frame field by
//! field, and its slowest frames over 100 ms with every field
//! ("insight frame spike:").

use std::collections::BTreeMap;
use std::fmt::Write;

/// The paths a frame is bound by, as the lines name them.
const BOUNDS: [&str; 3] = ["card", "submit", "title"];
/// The upper edges of the frame-time buckets of the lines' "hist_" fields
/// (ms; a last bucket for the longer ones), as the lines are written.
const HIST_MS: [f64; 8] = [34.0, 50.0, 67.0, 100.0, 150.0, 200.0, 300.0, 500.0];
/// The worst frames in the table.
const WORST: usize = 15;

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

/// One of the slowest frames of a window.
#[derive(Debug, Default)]
struct Spike {
    bound: String,
    cause: String,
    values: BTreeMap<String, f64>,
}

impl Spike {
    fn get(&self, key: &str) -> f64 {
        self.values.get(key).copied().unwrap_or(0.0)
    }
}

/// The lines of a run, added up.
#[derive(Debug, Default)]
struct Run {
    windows: usize,
    frames: f64,
    secs: f64,
    /// Frames by [`BOUNDS`].
    bound: [f64; 3],
    /// And by their time ([`HIST_MS`]).
    hist: [[f64; 9]; 3],
    /// Each average field times the frames of its window.
    sums: BTreeMap<String, f64>,
    spikes: Vec<Spike>,
}

impl Run {
    fn read(log: &str) -> Run {
        let mut run = Run::default();
        for line in log.lines() {
            if let Some(f) = fields(line, "insight frame: ") {
                let frames = number(&f, "frames");
                if frames <= 0.0 {
                    continue;
                }
                run.windows += 1;
                run.frames += frames;
                run.secs += number(&f, "secs");
                for (i, bound) in BOUNDS.iter().enumerate() {
                    run.bound[i] += number(&f, &format!("bound_{bound}"));
                    if let Some(hist) = f.get(format!("hist_{bound}").as_str()) {
                        for (n, count) in hist.split('/').enumerate().take(HIST_MS.len() + 1) {
                            run.hist[i][n] += count.parse::<f64>().unwrap_or(0.0);
                        }
                    }
                }
                const COUNTS: [&str; 5] = ["frames", "secs", "fps", "left_out", "lane"];
                for (key, value) in &f {
                    if COUNTS.contains(key) || key.starts_with("bound_") || key.starts_with("hist_")
                    {
                        continue;
                    }
                    if let Ok(v) = value.parse::<f64>() {
                        *run.sums.entry((*key).to_owned()).or_default() += v * frames;
                    }
                }
            } else if let Some(f) = fields(line, "insight frame spike: ") {
                run.spikes.push(Spike {
                    bound: f.get("bound").copied().unwrap_or("").to_owned(),
                    cause: f.get("cause").copied().unwrap_or("").to_owned(),
                    values: f
                        .iter()
                        .filter_map(|(k, v)| Some(((*k).to_owned(), v.parse().ok()?)))
                        .collect(),
                });
            }
        }
        run.spikes
            .sort_by(|a, b| b.get("frame_ms").total_cmp(&a.get("frame_ms")));
        run
    }

    /// The average frame's field `key`.
    fn mean(&self, key: &str) -> f64 {
        if self.frames > 0.0 {
            self.sums.get(key).copied().unwrap_or(0.0) / self.frames
        } else {
            0.0
        }
    }

    /// Of the slowest tenth of the frames, the shares by [`BOUNDS`] (from the
    /// buckets: the last one reached is taken in part, alike), and about where
    /// it begins (ms: within that bucket as if its frames lay evenly in it).
    fn slowest_tenth(&self) -> ([f64; 3], f64) {
        let all: f64 = self.hist.iter().flatten().sum();
        let mut left = (all * 0.1).ceil();
        let mut taken = [0.0; 3];
        let mut edge = 0.0;
        for n in (0..=HIST_MS.len()).rev() {
            if left <= 0.0 {
                break;
            }
            let in_bucket: f64 = self.hist.iter().map(|h| h[n]).sum();
            if in_bucket <= 0.0 {
                continue;
            }
            let take = in_bucket.min(left);
            for (t, h) in taken.iter_mut().zip(&self.hist) {
                *t += h[n] * take / in_bucket;
            }
            left -= take;
            let lower = if n == 0 { 0.0 } else { HIST_MS[n - 1] };
            // (The last bucket has no upper edge: its lower one.)
            let upper = HIST_MS.get(n).copied().unwrap_or(lower);
            edge = lower + (upper - lower) * (1.0 - take / in_bucket);
        }
        let sum: f64 = taken.iter().sum();
        (
            taken.map(|t| if sum > 0.0 { 100.0 * t / sum } else { 0.0 }),
            edge,
        )
    }

    fn share(&self, bound: usize) -> f64 {
        let all: f64 = self.bound.iter().sum();
        if all > 0.0 {
            100.0 * self.bound[bound] / all
        } else {
            0.0
        }
    }
}

/// What a spike's cause word says.
fn cause_words(cause: &str) -> &str {
    match cause {
        "card" => "the card",
        "lists_pipelines" => "our list threads waiting for pipelines",
        "lists_textures" => "the texture pass on our list threads",
        "lists_translating" => "our list threads translating",
        "waits" => "a queue's wait not met",
        "copies" => "title memory copies",
        "textures" => "texture refreshes",
        "preparing" => "the rest of preparing",
        "card_wait" => "waiting for the card in submissions",
        "sending" => "sending, after the sending, presenting",
        "page_map" => "page-mapping copies",
        "faults" => "guard faults",
        "frame_wait" => "the title's frame clock",
        "waited" => "waiting for our line",
        "title_work" => "the title's own work",
        other => other,
    }
}

/// What a bound word says.
fn bound_words(bound: &str) -> &str {
    match bound {
        "card" => "the card",
        "submit" => "our line",
        "title" => "the title",
        other => other,
    }
}

/// A markdown section ending in a blank line, or nothing when the log has no such lines.
pub fn section(log: &str) -> String {
    let run = Run::read(log);
    if run.windows == 0 {
        return String::new();
    }
    let m = |key: &str| run.mean(key);
    let mut page = String::new();
    let _ = writeln!(page, "## Where the frames' time went\n");
    let _ = writeln!(
        page,
        "Which path set each frame's length (the insight's frame lines, every 5 s): the card's when the card was busy for 90 % \
         of the frame or more; else our submission line's when the title's threads waited for it (at presents, for room in \
         it, in drains) for a quarter of the frame or more; else the title's own threads'.\n"
    );
    let [card, submit, title] = [0, 1, 2].map(|i| run.share(i));
    let _ = writeln!(
        page,
        "- {:.0} frames in {:.0} s ({} windows): bound by our submission line {submit:.0} %, by the title's threads {title:.0} %, \
         by the card {card:.0} %",
        run.frames, run.secs, run.windows
    );
    let (slow, edge) = run.slowest_tenth();
    let _ = writeln!(
        page,
        "- the slowest 10 % of the frames (from about {edge:.0} ms on): our line {:.0} %, the title {:.0} %, the card {:.0} %",
        slow[1], slow[2], slow[0]
    );
    let _ = writeln!(
        page,
        "- the average frame: {:.1} ms; the card busy {:.1} ms of it ({:.0} %)\n",
        m("frame_ms"),
        m("card_busy_ms"),
        if m("frame_ms") > 0.0 {
            100.0 * m("card_busy_ms") / m("frame_ms")
        } else {
            0.0
        }
    );

    // The average frame's anatomy.
    let rest = (m("submit_busy_ms") - m("prepare_ms") - m("card_wait_ms")).max(0.0);
    let _ = writeln!(page, "| the average frame | ms | of it |\n|---|---|---|");
    let rows = [
        (
            "the card busy",
            m("card_busy_ms"),
            format!("idle {:.1}", m("card_idle_ms")),
        ),
        (
            "our submitting thread at work",
            m("submit_busy_ms"),
            format!(
                "preparing {:.1} (copies {:.1} for {:.1} MB, textures {:.1} for {:.1} MB), waiting for the card {:.1}, sending, after \
                 the sending and presenting {rest:.1}",
                m("prepare_ms"),
                m("copy_ms"),
                m("copy_mb"),
                m("texture_ms"),
                m("texture_mb"),
                m("card_wait_ms")
            ),
        ),
        (
            "it stood for lists being translated",
            m("submit_for_lists_ms"),
            format!(
                "our list threads together: translating {:.1}, of it waiting for pipelines {:.1}, the texture pass {:.1}",
                m("translate_ms"),
                m("pipeline_wait_ms"),
                m("texture_pass_ms")
            ),
        ),
        (
            "it stood at queues' waits",
            m("submit_for_waits_ms"),
            String::new(),
        ),
        (
            "it had nothing to do",
            m("submit_idle_ms"),
            "the title had not submitted".to_owned(),
        ),
        (
            "the thread that copies back",
            m("back_ms"),
            format!("{:.1} MB", m("back_mb")),
        ),
        (
            "the title's threads waited for our line",
            m("waited_for_us_ms"),
            format!(
                "at presents {:.1}, for room in it {:.1}, in drains {:.1}",
                m("present_wait_ms"),
                m("room_wait_ms"),
                m("drain_wait_ms")
            ),
        ),
        (
            "the title's threads in our code",
            m("page_map_ms") + m("guard_fault_ms"),
            format!(
                "page-mapping copies {:.1} ({:.0} pages), guard faults {:.1} ({:.0} faults); its frame clock {:.1}",
                m("page_map_ms"),
                m("page_map_pages"),
                m("guard_fault_ms"),
                m("guard_faults"),
                m("frame_wait_ms")
            ),
        ),
        (
            "DirectStorage's workers",
            m("dstorage_ms"),
            format!("{:.1} MB", m("dstorage_mb")),
        ),
    ];
    for (what, ms, of) in rows {
        let _ = writeln!(page, "| {what} | {ms:.1} | {of} |");
    }
    page.push('\n');

    // The worst frames.
    if !run.spikes.is_empty() {
        let _ = writeln!(
            page,
            "The {} longest frames named (over 100 ms, at most 5 every 5 s), ms:\n",
            run.spikes.len().min(WORST)
        );
        let _ = writeln!(
            page,
            "| frame | at s | ms | bound | cause | card busy | our thread: work / for lists / at waits | title waited for us | \
             preparing (copies, textures) | back MB | list threads: translating / pipelines / texture pass | page maps | \
             guard faults | DirectStorage MB |"
        );
        let _ = writeln!(
            page,
            "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"
        );
        for s in run.spikes.iter().take(WORST) {
            let _ = writeln!(
                page,
                "| {:.0} | {:.1} | {:.0} | {} | {} | {:.0} | {:.0} / {:.0} / {:.0} | {:.0} | {:.0} ({:.0}, {:.0}) | {:.1} | {:.0} / {:.0} / {:.0} | \
                 {:.1} | {:.0} in {:.1} ms | {:.1} |",
                s.get("frame"),
                s.get("t_s"),
                s.get("frame_ms"),
                bound_words(&s.bound),
                cause_words(&s.cause),
                s.get("card_busy_ms"),
                s.get("submit_busy_ms"),
                s.get("submit_for_lists_ms"),
                s.get("submit_for_waits_ms"),
                s.get("waited_for_us_ms"),
                s.get("prepare_ms"),
                s.get("copy_ms"),
                s.get("texture_ms"),
                s.get("back_mb"),
                s.get("translate_ms"),
                s.get("pipeline_wait_ms"),
                s.get("texture_pass_ms"),
                s.get("page_map_ms"),
                s.get("guard_faults"),
                s.get("guard_fault_ms"),
                s.get("dstorage_mb"),
            );
        }
        page.push('\n');
    }

    // Findings.
    let findings = findings(&run, slow, edge);
    let _ = writeln!(page, "Findings:\n");
    for f in &findings {
        let _ = writeln!(page, "- {f}");
    }
    page.push('\n');
    page
}

/// One to three findings: what bound most frames and what that path did, the
/// slowest frames and their causes, and the card's idle time.
fn findings(run: &Run, slow: [f64; 3], edge: f64) -> Vec<String> {
    let m = |key: &str| run.mean(key);
    let mut out = Vec::new();
    let most = (0..3)
        .max_by(|&a, &b| run.share(a).total_cmp(&run.share(b)))
        .unwrap_or(2);
    match BOUNDS[most] {
        "submit" => {
            let rest = (m("submit_busy_ms") - m("prepare_ms") - m("card_wait_ms")).max(0.0);
            let parts = [
                ("lists", m("submit_for_lists_ms")),
                ("copies", m("copy_ms")),
                ("textures", m("texture_ms")),
                ("preparing", (m("prepare_ms") - m("copy_ms") - m("texture_ms")).max(0.0)),
                ("card_wait", m("card_wait_ms")),
                ("sending", rest),
                ("waits", m("submit_for_waits_ms")),
            ];
            let largest = parts.iter().copied().fold(("", f64::MIN), |a, b| if b.1 > a.1 { b } else { a }).0;
            let next = match largest {
                "lists" => format!(
                    "the lists' translating: our list threads took {:.1} ms a frame together, {:.1} of it waiting for pipelines \
                     and {:.1} in the texture pass",
                    m("translate_ms"),
                    m("pipeline_wait_ms"),
                    m("texture_pass_ms")
                ),
                "copies" => format!(
                    "the title memory copies, {:.1} MB a frame (for which of the title's buffers: the copies section)",
                    m("copy_mb")
                ),
                "textures" => format!("the texture refreshes, {:.1} MB a frame", m("texture_mb")),
                "preparing" => "the rest of preparing (the log's line \"preparing per frame, the submitting thread\" splits it)".to_owned(),
                "card_wait" => "the waits for the card inside submissions".to_owned(),
                "sending" => "sending, what follows the sending, and presenting".to_owned(),
                _ => "the queues' waits for fences and memory values that were not met in time".to_owned(),
            };
            out.push(format!(
                "**{:.0} % of the frames waited for our submission line**: the title had its next frame ready, and its threads \
                 waited {:.1} ms a frame for our line ({:.1} at presents). The submitting thread's frame: {:.1} ms at work \
                 (preparing {:.1}: copies {:.1}, textures {:.1}; waiting for the card {:.1}; sending, after the sending and \
                 presenting {rest:.1}), {:.1} ms standing for lists our list threads were translating, {:.1} at queues' \
                 waits, {:.1} with nothing to do. None of this exists on the console. Look at {next} first.",
                run.share(1),
                m("waited_for_us_ms"),
                m("present_wait_ms"),
                m("submit_busy_ms"),
                m("prepare_ms"),
                m("copy_ms"),
                m("texture_ms"),
                m("card_wait_ms"),
                m("submit_for_lists_ms"),
                m("submit_for_waits_ms"),
                m("submit_idle_ms"),
            ));
        }
        "title" => {
            out.push(format!(
                "**{:.0} % of the frames were the title's own threads'**: of the average frame's {:.1} ms they spent {:.1} in \
                 page-mapping copies and {:.1} in guard faults of their writes ({:.0} faults), and slept {:.1} for their frame \
                 clock; the rest is the title's own work, as on the console, unless a call of ours inside it is slow (the \
                 timeline, VICTORY_TIMELINE, says which).",
                run.share(2),
                m("frame_ms"),
                m("page_map_ms"),
                m("guard_fault_ms"),
                m("guard_faults"),
                m("frame_wait_ms"),
            ));
        }
        _ => out.push(format!(
            "**{:.0} % of the frames were the card's**: it was busy {:.1} of {:.1} ms a frame. What it runs, by pipeline, is \
             in the drops and textures sections; the CPU paths waited for it.",
            run.share(0),
            m("card_busy_ms"),
            m("frame_ms")
        )),
    }
    if !run.spikes.is_empty() {
        let mut causes: BTreeMap<&str, usize> = BTreeMap::new();
        for s in &run.spikes {
            *causes.entry(s.cause.as_str()).or_default() += 1;
        }
        let mut causes: Vec<(&str, usize)> = causes.into_iter().collect();
        causes.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let named: Vec<String> = causes
            .iter()
            .take(3)
            .map(|(c, n)| format!("{} ({n})", cause_words(c)))
            .collect();
        out.push(format!(
            "**The slowest 10 % of the frames** (from about {edge:.0} ms on) were our line's {:.0} %, the title's {:.0} %, the \
             card's {:.0} %. Of the {} frames over 100 ms named, most were long for {}.",
            slow[1],
            slow[2],
            slow[0],
            run.spikes.len(),
            named.join(", ")
        ));
    }
    let busy = if m("frame_ms") > 0.0 {
        m("card_busy_ms") / m("frame_ms")
    } else {
        1.0
    };
    if BOUNDS[most] != "card" && busy < 0.6 {
        out.push(format!(
            "**The card was busy only {:.0} % of the average frame** ({:.1} of {:.1} ms): it waited for the paths above; a \
             faster card would not make these frames shorter.",
            busy * 100.0,
            m("card_busy_ms"),
            m("frame_ms")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
2026-11-28T00:29:32.430570Z  INFO victory_gpu::host: 11.4 fps, 87.6 ms/frame (31.6 preparing: copies 10.8 ms 83.7 MB)
2026-11-28T00:29:37.430570Z  INFO victory_gpu::insight::frame: insight frame: frames=40 secs=5.0 fps=8.0 left_out=0 bound_card=2 bound_submit=30 bound_title=8 hist_card=0/0/0/2/0/0/0/0/0 hist_submit=0/0/0/10/12/5/2/1/0 hist_title=0/0/8/0/0/0/0/0/0 frame_ms=120.0 card_busy_ms=50.0 card_idle_ms=70.0 submit_busy_ms=45.0 submit_for_lists_ms=30.0 submit_for_waits_ms=2.00 submit_idle_ms=43.0 prepare_ms=40.0 copy_ms=16.0 copy_mb=50.0 texture_ms=2.00 texture_mb=15.0 card_wait_ms=1.00 back_ms=18.0 back_mb=40.0 translate_ms=260.0 pipeline_wait_ms=20.0 texture_pass_ms=6.00 waited_for_us_ms=50.0 present_wait_ms=48.0 room_wait_ms=2.00 drain_wait_ms=0.00 frame_wait_ms=1.00 page_map_ms=5.00 page_map_pages=900.0 guard_faults=270.0 guard_fault_ms=1.50 dstorage_mb=12.0 dstorage_ms=30.0 draws=3000 dropped=300.0 pipelines_waiting=4.00 lane=1.00 title_ms=70.0
2026-11-28T00:29:37.430580Z  INFO victory_gpu::insight::frame: insight frame spike: frame=3370 t_s=200.130 bound=submit cause=lists_pipelines frame_ms=420.0 card_busy_ms=90.0 card_idle_ms=330.0 submit_busy_ms=60.0 submit_for_lists_ms=300.0 submit_for_waits_ms=0.00 prepare_ms=50.0 copy_ms=20.0 texture_ms=3.00 back_mb=44.0 translate_ms=800.0 pipeline_wait_ms=500.0 texture_pass_ms=10.0 waited_for_us_ms=360.0 page_map_ms=2.00 guard_faults=300.0 guard_fault_ms=2.00 dstorage_mb=5.00
2026-11-28T00:29:37.430590Z  INFO victory_gpu::insight::frame: insight frame spike: frame=3371 t_s=200.600 bound=submit cause=copies frame_ms=180.0 waited_for_us_ms=100.0
2026-11-28T00:29:42.430570Z  INFO victory_gpu::insight::frame: insight frame: frames=60 secs=5.0 fps=12.0 left_out=0 bound_card=0 bound_submit=40 bound_title=20 hist_card=0/0/0/0/0/0/0/0/0 hist_submit=0/0/20/20/0/0/0/0/0 hist_title=0/20/0/0/0/0/0/0/0 frame_ms=80.0 card_busy_ms=30.0 card_idle_ms=50.0 submit_busy_ms=40.0 submit_for_lists_ms=10.0 prepare_ms=35.0 copy_ms=20.0 copy_mb=60.0 waited_for_us_ms=30.0 present_wait_ms=30.0 lane=1.00
2026-11-28T00:29:42.430590Z  INFO victory_gpu::insight::frame: insight frame spike: frame=3460 t_s=209.000 bound=title cause=page_map frame_ms=250.0 page_map_ms=150.0 note=\"a quoted value\" dropped=4
";

    #[test]
    fn fields_are_read_with_and_without_quotes() {
        let f = fields(LOG.lines().last().unwrap(), "insight frame spike: ").unwrap();
        assert_eq!(f["frame"], "3460");
        assert_eq!(f["note"], "a quoted value");
        assert_eq!(f["dropped"], "4");
        assert!(fields("no such line", "insight frame: ").is_none());
    }

    /// The windows add up by their frames; the slowest tenth comes out of the
    /// buckets, the slowest first.
    #[test]
    fn windows_add_up_by_their_frames() {
        let run = Run::read(LOG);
        assert_eq!((run.windows, run.frames, run.secs), (2, 100.0, 10.0));
        assert_eq!(run.bound, [2.0, 70.0, 28.0]);
        assert_eq!(run.mean("frame_ms"), (120.0 * 40.0 + 80.0 * 60.0) / 100.0);
        assert_eq!(
            run.mean("submit_for_lists_ms"),
            (30.0 * 40.0 + 10.0 * 60.0) / 100.0
        );
        assert_eq!(run.mean("room_wait_ms"), 2.0 * 40.0 / 100.0);
        // Ten frames: 1 of 300-500 ms, 2 of 200-300, 5 of 150-200, and 2 of
        // the 12 of 100-150; all ours.
        let (slow, edge) = run.slowest_tenth();
        assert_eq!(slow, [0.0, 100.0, 0.0]);
        // The slowest 2 of the 12 between 100 and 150 ms: from about 142.
        assert!((edge - (150.0 - 50.0 * 2.0 / 12.0)).abs() < 1e-9, "{edge}");
        assert_eq!(run.spikes.len(), 3);
        assert_eq!(run.spikes[0].get("frame"), 3370.0);
        assert_eq!(run.spikes[2].cause, "copies");
    }

    #[test]
    fn the_section_names_the_bound_paths_the_anatomy_and_the_worst_frames() {
        let page = section(LOG);
        assert!(
            page.starts_with("## Where the frames' time went\n"),
            "{page}"
        );
        assert!(page.contains("- 100 frames in 10 s (2 windows): bound by our submission line 70 %, by the title's threads 28 %, by the card 2 %"), "{page}");
        assert!(
            page.contains("the slowest 10 % of the frames (from about 142 ms on): our line 100 %"),
            "{page}"
        );
        assert!(page.contains("| it stood for lists being translated | 18.0 | our list threads together: translating 104.0"), "{page}");
        assert!(page.contains("| 3370 | 200.1 | 420 | our line | our list threads waiting for pipelines | 90 | 60 / 300 / 0 | 360 |"), "{page}");
        assert!(
            page.contains("| 3460 | 209.0 | 250 | the title | page-mapping copies |"),
            "{page}"
        );
        assert!(
            page.contains("**70 % of the frames waited for our submission line**"),
            "{page}"
        );
        assert!(page.contains("Look at the title memory copies"), "{page}");
        assert!(page.contains("Of the 3 frames over 100 ms named, most were long for title memory copies (1), our list threads waiting for pipelines (1), page-mapping copies (1)"), "{page}");
        assert!(
            page.contains("- the average frame: 96.0 ms; the card busy 38.0 ms of it (40 %)"),
            "{page}"
        );
        assert!(
            page.contains("**The card was busy only 40 % of the average frame** (38.0 of 96.0 ms)"),
            "{page}"
        );
        assert!(page.ends_with("\n\n"));
        // A log of before these lines: nothing.
        assert_eq!(
            section("2026-11-28T00:29:37.430570Z  INFO victory_gpu::host: 11.4 fps, 87.6 ms/frame"),
            ""
        );
    }
}
