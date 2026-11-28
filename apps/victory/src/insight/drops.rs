//! The report's section from the log's "insight drops:" lines
//! (crates/victory-gpu/src/insight/drops.rs): the title passes that did not
//! run, and why (left out, not translated, refused, still being made, no
//! slots, ...), by the names of their programs; and what device method
//! 0x1c8, which we decline, was handed. The one-time warnings name the
//! programs too (`name=`, `names=`): those that do not translate, those left
//! out and those the host refused are listed from them whole.

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// The `key=value` fields of a line's text from `at` on; a value in `"`
/// runs to the next `"`.
pub(super) fn fields(text: &str) -> BTreeMap<&str, &str> {
    let mut out = BTreeMap::new();
    let mut rest = text;
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].rsplit(' ').next().unwrap_or("");
        let after = &rest[eq + 1..];
        let (value, next) = match after.strip_prefix('"') {
            Some(quoted) => match quoted.find('"') {
                Some(end) => (&quoted[..end], &quoted[end + 1..]),
                None => (quoted, ""),
            },
            None => match after.find(' ') {
                Some(end) => (&after[..end], &after[end..]),
                None => (after, ""),
            },
        };
        if !key.is_empty() {
            out.insert(key, value);
        }
        rest = next;
    }
    out
}

/// A field as a number (0 when it is not one).
fn number(f: &BTreeMap<&str, &str>, key: &str) -> f64 {
    f.get(key).and_then(|v| v.parse().ok()).unwrap_or(0.0)
}

/// The words of a reason in the section.
fn reason(why: &str) -> &str {
    match why {
        "left_out" => "left out on purpose",
        "not_translated" => "a shader does not translate",
        "refused" => "refused by the host (or of a kind not made)",
        "being_made" => "still being made",
        "builder_off" => "the ray-tracing structure builder is off",
        "no_slots" => "no free descriptor slots",
        "no_heap" => "no view heap bound",
        "no_view" => "a root UAV with nothing to bind",
        "bind" => "its state could not be bound",
        "kind" => "a pipeline of another kind",
        "rects" => "rectangles not drawn",
        "index" => "its index buffer not in a title buffer",
        "arguments" => "indirect arguments not in a title buffer",
        "signature" => "an indirect signature the host has none for",
        "mesh_off" => "mesh draws switched off",
        "skipped" => "skipped on purpose (VICTORY_SKIP_PIPELINES)",
        _ => "other",
    }
}

/// Over the run, one reason.
#[derive(Default)]
struct Reason {
    dropped: f64,
    indirect: f64,
    /// The most a frame in a window.
    peak: f64,
}

/// Over the run, the programs of a pipeline dropped for one reason (as far
/// as the top lines of each 5 s show them).
#[derive(Default)]
struct Programs {
    dropped: f64,
    peak: f64,
    windows: usize,
    detail: String,
}

/// A program named in a one-time warning.
struct Named {
    name: String,
    stage: String,
    hash: String,
    /// The translator's error, or the rule that leaves it out.
    what: String,
}

/// What the lines say over the run.
#[derive(Default)]
struct Run {
    windows: usize,
    frames: f64,
    dropped: f64,
    indirect: f64,
    peak: f64,
    unrecorded: f64,
    reasons: BTreeMap<String, Reason>,
    /// By (reason, programs).
    programs: BTreeMap<(String, String), Programs>,
    untranslated: Vec<Named>,
    left_out: Vec<Named>,
    /// The host's refusals: (names, why).
    refused: Vec<(String, String)>,
    /// Device method 0x1c8: its last sums, and its sets of names
    /// (descriptions, calls, names).
    unmade: Option<BTreeMap<String, String>>,
    unmade_named: Vec<(f64, f64, String)>,
    /// `VICTORY_WAVE64_PAIRED=1` is among the run's settings.
    paired: bool,
}

/// The value of a warning's field written last on its line (`error=...`,
/// unquoted to its end).
fn tail<'a>(line: &'a str, key: &str) -> &'a str {
    line.find(key).map_or("", |at| line[at + key.len()..].trim())
}

/// A translator's error in short, as the drops lines give it.
fn short_error(error: &str) -> String {
    let from = error.find("GFX10 code at ").map_or(error, |at| &error[at + "GFX10 code ".len()..]);
    from.strip_suffix(" is not supported").unwrap_or(from).to_owned()
}

/// An error without where in the code (`at 0x218: `), for grouping.
fn kind_of_error(error: &str) -> &str {
    match error.strip_prefix("at 0x") {
        Some(rest) => rest.split_once(": ").map_or(rest, |(_, what)| what),
        None => error,
    }
}

fn read(log: &str) -> Run {
    let mut run = Run::default();
    for line in log.lines() {
        if line.trim_start().starts_with("VICTORY_WAVE64_PAIRED=1") {
            run.paired = true;
        }
        if let Some(at) = line.find("insight drops: ") {
            let f = fields(&line[at + "insight drops: ".len()..]);
            match f.get("line").copied() {
                Some("window") => {
                    let frames = number(&f, "frames");
                    run.windows += 1;
                    run.frames += frames;
                    run.dropped += number(&f, "dropped");
                    run.indirect += number(&f, "indirect");
                    run.unrecorded += number(&f, "unrecorded");
                    run.peak = run.peak.max(number(&f, "per_frame"));
                }
                Some("why") => {
                    let r = run.reasons.entry(f.get("why").copied().unwrap_or("other").to_owned()).or_default();
                    r.dropped += number(&f, "dropped");
                    r.indirect += number(&f, "indirect");
                    r.peak = r.peak.max(number(&f, "per_frame"));
                }
                Some("top") => {
                    let why = f.get("why").copied().unwrap_or("other").to_owned();
                    let stages = f.get("stages").copied().unwrap_or("").to_owned();
                    let p = run.programs.entry((why, stages)).or_default();
                    p.dropped += number(&f, "dropped");
                    p.peak = p.peak.max(number(&f, "per_frame"));
                    p.windows += 1;
                    if p.detail.is_empty() {
                        p.detail = match (f.get("rule"), f.get("detail")) {
                            (Some(rule), _) => (*rule).to_owned(),
                            (None, Some(detail)) => (*detail).to_owned(),
                            _ => String::new(),
                        };
                    }
                }
                Some("unmade") => run.unmade = Some(f.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()),
                Some("unmade_named") => run.unmade_named.push((
                    number(&f, "descriptions"),
                    number(&f, "calls"),
                    f.get("names").copied().unwrap_or("").to_owned(),
                )),
                _ => {}
            }
            continue;
        }
        let named = |f: &BTreeMap<&str, &str>, what: String| Named {
            name: f.get("name").copied().unwrap_or("").to_owned(),
            stage: f.get("stage").copied().unwrap_or("").to_owned(),
            hash: f.get("hash").copied().unwrap_or("").to_owned(),
            what,
        };
        if let Some(at) = line.find("shader does not translate; its pipelines' draws are dropped ") {
            let text = &line[at..];
            // (The error runs to the end of the line, unquoted.)
            let head = text.find(" error=").map_or(text, |e| &text[..e]);
            let n = named(&fields(head), short_error(tail(text, " error=")));
            // (A shader is said once a process; a run may say it again.)
            if !run.untranslated.iter().any(|u| u.hash == n.hash) {
                run.untranslated.push(n);
            }
        } else if let Some(at) = line.find("shader left out on purpose: ") {
            let f = fields(&line[at..]);
            let why = f.get("why").copied().unwrap_or("").to_owned();
            let n = named(&f, why);
            if !run.left_out.iter().any(|u| u.hash == n.hash) {
                run.left_out.push(n);
            }
        } else if (line.contains("host pipeline refused") || line.contains("host mesh pipeline refused") || line.contains("host root signature refused"))
            && line.contains(" names=")
        {
            let f = fields(line);
            let error = f.get("error").copied().unwrap_or("");
            // (The error is unquoted: up to the next field.)
            let error = tail(line, "error=").split(" shaders=").next().unwrap_or(error).trim();
            let refusal = (f.get("names").copied().unwrap_or("").to_owned(), error.to_owned());
            if !run.refused.contains(&refusal) {
                run.refused.push(refusal);
            }
        } else if let Some(at) = line.find("no host pipeline: ")
            && line.contains(" names=")
        {
            // Ours: a kind of pipeline not made (logged once a reason).
            let why = line[at + "no host pipeline: ".len()..].split(" (logged once)").next().unwrap_or("");
            run.refused.push((fields(line).get("names").copied().unwrap_or("").to_owned(), why.to_owned()));
        }
    }
    run
}

/// Programs as a table cell: their names (and hashes), `+` between them.
fn cell(stages: &str) -> String {
    if stages.is_empty() {
        return "(none)".to_owned();
    }
    stages.split(" | ").map(|s| format!("`{s}`")).collect::<Vec<_>>().join(" + ")
}

/// Names, the first `most` of them, `a`, `b`, ... and how many more.
fn some(names: &[String], most: usize) -> String {
    let mut out: Vec<String> = names.iter().take(most).map(|n| format!("`{n}`")).collect();
    if names.len() > most {
        out.push(format!("{} more", names.len() - most));
    }
    out.join(", ")
}

/// A program's name, else its stage and hash.
fn label(n: &Named) -> String {
    if n.name.is_empty() { format!("{} {}", n.stage, n.hash) } else { format!("{} ({})", n.name, n.hash) }
}

/// A markdown section ending in a blank line, or nothing when the log has no such lines.
pub fn section(log: &str) -> String {
    if !log.contains("insight drops: ") {
        return String::new();
    }
    let run = read(log);
    let frames = run.frames.max(1.0);
    let mut page = String::new();
    let _ = writeln!(page, "## Passes that did not run\n");
    let _ = writeln!(
        page,
        "Draws and dispatches the host did not run, by reason and by the title's programs (the log's `insight drops:` lines: {} windows of 5 s, {:.0} frames).\n",
        run.windows, run.frames
    );
    let _ = writeln!(
        page,
        "- dropped: {:.1} a frame over the run ({:.0} % of them indirect), at most {:.1} a frame in a window{}",
        run.dropped / frames,
        100.0 * run.indirect / run.dropped.max(1.0),
        run.peak,
        if run.unrecorded > 0.0 { format!("; {:.0} of them not entered by pipeline (the map was busy)", run.unrecorded) } else { String::new() }
    );
    let mut reasons: Vec<(&String, &Reason)> = run.reasons.iter().collect();
    reasons.sort_by(|a, b| b.1.dropped.total_cmp(&a.1.dropped).then(a.0.cmp(b.0)));
    let by_reason: Vec<String> = reasons
        .iter()
        .map(|(why, r)| format!("{} {:.1} (most {:.1})", reason(why), r.dropped / frames, r.peak))
        .collect();
    if !by_reason.is_empty() {
        let _ = writeln!(page, "- by reason, a frame over the run (the most a frame in a window): {}", by_reason.join("; "));
    }
    page.push('\n');

    // The programs, per reason (the first three of each, then the most).
    let mut rows: Vec<(&(String, String), &Programs)> = run.programs.iter().collect();
    rows.sort_by(|a, b| b.1.dropped.total_cmp(&a.1.dropped).then(a.0.cmp(b.0)));
    let mut shown = vec![false; rows.len()];
    let mut per: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, (key, _)) in rows.iter().enumerate() {
        let n = per.entry(key.0.as_str()).or_default();
        if *n < 3 {
            *n += 1;
            shown[i] = true;
        }
    }
    let mut left = 25usize.saturating_sub(shown.iter().filter(|s| **s).count());
    for s in shown.iter_mut().filter(|s| !**s) {
        if left == 0 {
            break;
        }
        *s = true;
        left -= 1;
    }
    if !rows.is_empty() {
        let _ = writeln!(page, "| reason | programs | a frame over the run | most a frame | windows | rule, error or refusal |");
        let _ = writeln!(page, "|---|---|---|---|---|---|");
        let mut shown_rows: Vec<&(&(String, String), &Programs)> = rows.iter().zip(&shown).filter(|(_, s)| **s).map(|(r, _)| r).collect();
        // By reason, the one that lost the most first; in each, the most first.
        let total = |why: &str| run.reasons.get(why).map_or(0.0, |r| r.dropped);
        shown_rows.sort_by(|a, b| {
            total(&b.0.0).total_cmp(&total(&a.0.0)).then(a.0.0.cmp(&b.0.0)).then(b.1.dropped.total_cmp(&a.1.dropped))
        });
        for ((why, stages), p) in shown_rows {
            let _ = writeln!(
                page,
                "| {} | {} | {:.1} | {:.1} | {} | {} |",
                reason(why),
                cell(stages),
                p.dropped / frames,
                p.peak,
                p.windows,
                p.detail.replace('|', "/")
            );
        }
        let _ = writeln!(page, "\n(From the top lines of each 5 s: a pipeline counts in the windows it was among them.)\n");
    }

    // The programs the one-time warnings name, whole.
    if !run.untranslated.is_empty() {
        let mut by_error: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for n in &run.untranslated {
            by_error.entry(kind_of_error(&n.what)).or_default().push(label(n));
        }
        let _ = writeln!(page, "**Programs that do not translate** ({}):\n", run.untranslated.len());
        for (error, names) in &by_error {
            let _ = writeln!(page, "- {error} ({}): {}", names.len(), some(names, 12));
        }
        page.push('\n');
    }
    if !run.left_out.is_empty() {
        let mut by_rule: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for n in &run.left_out {
            by_rule.entry(n.what.as_str()).or_default().push(label(n));
        }
        let _ = writeln!(page, "**Programs left out on purpose** ({}):\n", run.left_out.len());
        for (rule, names) in &by_rule {
            let _ = writeln!(page, "- {rule} ({}): {}", names.len(), some(names, 8));
        }
        page.push('\n');
    }
    if !run.refused.is_empty() {
        let _ = writeln!(page, "**Pipelines the host refused** ({}):\n", run.refused.len());
        for (names, error) in run.refused.iter().take(12) {
            let _ = writeln!(page, "- {}: {error}", cell(names));
        }
        if run.refused.len() > 12 {
            let _ = writeln!(page, "- and {} more", run.refused.len() - 12);
        }
        page.push('\n');
    }

    // Device method 0x1c8.
    let unmade = run.unmade.as_ref().map(|u| {
        let n = |k: &str| u.get(k).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        (n("calls"), n("distinct"), n("named"), n("unnamed"), n("with_code"), n("programs_known"), n("ambiguous"))
    });
    if let Some((calls, distinct, named, unnamed, with_code, known, ambiguous)) = unmade {
        let _ = writeln!(
            page,
            "**Device method 0x1c8** (pipelines of precompiled pieces, declined): {calls:.0} calls, {distinct:.0} distinct descriptions, {named:.0} named by their programs, {unnamed:.0} not ({with_code:.0} with code pieces; {known:.0} programs of the title's containers known by their code{}).\n",
            if ambiguous > 0.0 {
                format!("; {ambiguous:.0} of them begin as one of another name does, so names found by code may be wrong")
            } else {
                String::new()
            }
        );
        let mut sets = run.unmade_named.clone();
        sets.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.2.cmp(&b.2)));
        for (descriptions, calls, names) in sets.iter().take(15) {
            let _ = writeln!(page, "- {}: {descriptions:.0} descriptions, {calls:.0} calls", cell(names));
        }
        if sets.len() > 15 {
            let _ = writeln!(page, "- and {} more sets of programs", sets.len() - 15);
        }
        if !sets.is_empty() {
            page.push('\n');
        }
    }

    // Findings: what to look at next, the most draws first.
    let mut findings: Vec<(f64, String)> = Vec::new();
    let lost = |why: &str| run.reasons.get(why).map_or(0.0, |r| r.dropped / frames);
    let untranslated_of = |what: &str| -> Vec<String> {
        run.untranslated.iter().filter(|n| n.what.contains(what)).map(label).collect()
    };
    let wave64 = untranslated_of("wave64");
    if !wave64.is_empty() {
        let try_it = if run.paired {
            "VICTORY_WAVE64_PAIRED=1 is on and they still do not translate: the translator's paired form does not take them".to_owned()
        } else {
            "try VICTORY_WAVE64_PAIRED=1 (two of the console's lanes in each lane of the host)".to_owned()
        };
        findings.push((
            lost("not_translated") + 0.1,
            format!(
                "**Wave64 programs that do not translate: {}** ({}; all programs that do not translate lose {:.1} draws a frame): {try_it}.",
                wave64.len(),
                some(&wave64, 6),
                lost("not_translated")
            ),
        ));
    }
    let masks = untranslated_of("lane mask");
    if !masks.is_empty() {
        findings.push((
            lost("not_translated"),
            format!(
                "**{} programs stop the translator at a lane mask exchanged where not every lane runs** ({}): a gap of the translator (victory-shader emit/lower.rs), not a switch.",
                masks.len(),
                some(&masks, 6)
            ),
        ));
    }
    if lost("left_out") >= 1.0 {
        let mut rules: Vec<(&String, usize)> = Vec::new();
        for n in &run.left_out {
            match rules.iter_mut().find(|(r, _)| **r == n.what) {
                Some(r) => r.1 += 1,
                None => rules.push((&n.what, 1)),
            }
        }
        let rules: Vec<String> = rules.iter().map(|(r, n)| format!("{n} by \"{r}\"")).collect();
        findings.push((
            lost("left_out"),
            format!(
                "**{:.1} draws a frame are left out on purpose** ({}): those passes are missing from the picture by choice; the switch each rule names makes them, at the card time its note measured.",
                lost("left_out"),
                if rules.is_empty() { "see the table".to_owned() } else { rules.join(", ") }
            ),
        ));
    }
    if lost("being_made") >= 1.0 {
        findings.push((
            lost("being_made"),
            format!(
                "**{:.1} draws a frame went without their pipeline while it was being made** (most {:.1}): VICTORY_PRELOAD=1 and the warm-up make them before the game.",
                lost("being_made"),
                run.reasons.get("being_made").map_or(0.0, |r| r.peak)
            ),
        ));
    }
    let slots = lost("no_slots") + lost("no_heap") + lost("no_view") + lost("bind");
    if slots >= 1.0 {
        findings.push((
            slots,
            format!("**{slots:.1} draws a frame could not be bound** (no free descriptor slots, no view heap, nothing to bind): see the rows of those reasons for the programs."),
        ));
    }
    if lost("refused") >= 1.0 {
        findings.push((
            lost("refused"),
            format!("**{:.1} draws a frame have pipelines the host refused**: their programs are in the table and the refusals above.", lost("refused")),
        ));
    }
    // The most draws first; one with a switch to try (wave64) and the one of
    // device method 0x1c8 always among the three.
    findings.sort_by(|a, b| b.0.total_cmp(&a.0));
    let keep = if unmade.is_some() { 2 } else { 3 };
    if let Some(at) = findings.iter().position(|f| f.1.contains("Wave64 programs that do not translate"))
        && at >= keep
    {
        let wave64 = findings.remove(at);
        findings.insert(keep - 1, wave64);
    }
    findings.truncate(keep);
    if let Some((_, distinct, named, unnamed, with_code, _, _)) = unmade {
        let text = if with_code == 0.0 && named == 0.0 {
            format!(
                "**Device method 0x1c8:** none of its {distinct:.0} pipelines has a piece where code was looked for (at a 256-byte aligned address): its programs could not be looked up, and which passes the title goes without stays open."
            )
        } else if unnamed == 0.0 {
            format!(
                "**Device method 0x1c8:** all {named:.0} of its pipelines are programs the title also hands the usual way (found by their code): it makes them again, so 0x1c8 itself loses no pass; their drops, if any, are in the table."
            )
        } else if named > 0.0 {
            format!(
                "**Device method 0x1c8:** {named:.0} of its {distinct:.0} pipelines are programs the title also hands the usual way; {unnamed:.0} are not (yet): their passes run nowhere unless the title makes them later. Making 0x1c8 build them from their pieces, as 0x218 does, would bring them."
            )
        } else {
            format!(
                "**Device method 0x1c8:** none of its {distinct:.0} pipelines was found among the title's containers by its code: either the title goes without all of them, or their code differs from the containers' (the first 64 bytes are compared)."
            )
        };
        findings.push((0.0, text));
    }
    if !findings.is_empty() {
        let _ = writeln!(page, "Findings:\n");
        for (_, f) in &findings {
            let _ = writeln!(page, "- {f}");
        }
        page.push('\n');
    }
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "settings in effect: 2 (2 from victory.toml, the rest from the environment)
  VICTORY_WAVE64_PAIRED=0  (victory.toml)
2026-11-28T00:25:40.699815Z  WARN victory_gpu::pipeline: shader does not translate; its pipelines' draws are dropped stage=\"compute\" hash=17af85f170e66f30 name=\"waterSim:CS_Ripples_0badf00d\" error=converter shader.dxil v1: GFX10 code at 0x218: a lane mask exchanged where not every lane runs is not supported
2026-11-28T00:25:47.125556Z  WARN victory_gpu::pipeline: shader does not translate; its pipelines' draws are dropped stage=\"compute\" hash=369cbe906ea72764 name=\"alphaResolve:CS_AlphTransmissionPrefilterMip_610a2fad\" error=converter shader.dxil v1: GFX10 code at 0x0: no wave32 lowering for this wave64 program is not supported
2026-11-28T00:25:48.000000Z  WARN victory_gpu::pipeline: shader does not translate; its pipelines' draws are dropped stage=\"compute\" hash=369cbe906ea72764 name=\"alphaResolve:CS_AlphTransmissionPrefilterMip_610a2fad\" error=converter shader.dxil v1: GFX10 code at 0x0: no wave32 lowering for this wave64 program is not supported
2026-11-28T00:26:04.985793Z  INFO victory_gpu::pipeline: shader left out on purpose: its pipelines are not made, their draws and dispatches are dropped stage=\"compute\" hash=7f05ddab771799a9 name=\"rt:CS_RaytracingResolve_12345678\" why=\"shades ray-tracing hits while the structure builder is off (VICTORY_RT_RESOLVE=1 makes it)\"
2026-11-28T00:26:05.000000Z  WARN victory_gpu::pipeline::host: host pipeline refused error=Parametro incorreto. (0x80070057) shaders=[compute 02384a60fda6f2d0] names=\"decals:CS_DefragHeap_ComputeRelocations_aa\"
2026-11-28T00:27:00.000000Z  INFO victory_gpu::insight::drops: insight drops: line=window frames=50 dropped=30000 per_frame=600.0 indirect=28500 pipelines=40 unrecorded=3
2026-11-28T00:27:00.000000Z  INFO victory_gpu::insight::drops: insight drops: line=why why=left_out dropped=28500 per_frame=570.0 indirect=28500 pipelines=38
2026-11-28T00:27:00.000000Z  INFO victory_gpu::insight::drops: insight drops: line=why why=not_translated dropped=1500 per_frame=30.0 indirect=0 pipelines=2
2026-11-28T00:27:00.000000Z  INFO victory_gpu::insight::drops: insight drops: line=top rank=1 why=left_out pipeline=0x1000 dropped=2000 per_frame=40.0 indirect=2000 rule=VICTORY_RT_RESOLVE detail=\"shades ray-tracing hits while the structure builder is off (VICTORY_RT_RESOLVE=1 makes it)\" stages=\"rt:CS_RaytracingResolve_12345678 (7f05ddab771799a9)\"
2026-11-28T00:27:00.000000Z  INFO victory_gpu::insight::drops: insight drops: line=top rank=2 why=not_translated pipeline=0x2000 dropped=1000 per_frame=20.0 indirect=0 detail=\"369cbe906ea72764: at 0x0: no wave32 lowering for this wave64 program\" stages=\"alphaResolve:CS_AlphTransmissionPrefilterMip_610a2fad (369cbe906ea72764)\"
2026-11-28T00:27:05.000000Z  INFO victory_gpu::insight::drops: insight drops: line=window frames=50 dropped=1000 per_frame=20.0 indirect=0 pipelines=1 unrecorded=0
2026-11-28T00:27:05.000000Z  INFO victory_gpu::insight::drops: insight drops: line=why why=being_made dropped=1000 per_frame=20.0 indirect=0 pipelines=1
2026-11-28T00:27:05.000000Z  INFO victory_gpu::insight::drops: insight drops: line=top rank=1 why=being_made pipeline=0x3000 dropped=1000 per_frame=20.0 indirect=0 stages=\"mesh:MS_Grass_01234567 (aaaaaaaaaaaaaaaa) | ptfx_PS_Transmission_aba1527f (bbbbbbbbbbbbbbbb)\"
2026-11-28T00:27:05.000000Z  INFO victory_gpu::insight::drops: insight drops: line=unmade_named descriptions=12 calls=40 by=code sizes=184,bc,200,d0,200,b0 names=\"mesh:MS_Grass_01234567 (aaaaaaaaaaaaaaaa) | ptfx_PS_Transmission_aba1527f (bbbbbbbbbbbbbbbb)\"
2026-11-28T00:27:05.000000Z  INFO victory_gpu::insight::drops: insight drops: line=unmade slot=0x1c8 calls=9000 distinct=8000 named=7990 unnamed=10 with_code=8000 name_sets=700 waiting=0 beyond=0 unreadable=0 containers_looked_at=5000 programs_known=9000
";

    #[test]
    fn fields_are_read_quoted_or_not() {
        let f = fields("line=top why=left_out detail=\"a b = c\" stages=\"x | y\" n=3");
        assert_eq!(f["line"], "top");
        assert_eq!(f["detail"], "a b = c");
        assert_eq!(f["stages"], "x | y");
        assert_eq!(f["n"], "3");
        assert!(fields("no fields here").is_empty());
    }

    #[test]
    fn the_run_is_summed_from_its_windows() {
        let run = read(LOG);
        assert_eq!(run.windows, 2);
        assert_eq!(run.frames, 100.0);
        assert_eq!(run.dropped, 31000.0);
        assert_eq!(run.peak, 600.0);
        assert_eq!(run.reasons["left_out"].dropped, 28500.0);
        assert_eq!(run.programs.len(), 3);
        let p = &run.programs[&("left_out".to_owned(), "rt:CS_RaytracingResolve_12345678 (7f05ddab771799a9)".to_owned())];
        assert_eq!((p.dropped, p.peak, p.windows), (2000.0, 40.0, 1));
        assert_eq!(p.detail, "VICTORY_RT_RESOLVE");
        assert_eq!(run.untranslated.len(), 2);
        assert_eq!(run.untranslated[0].name, "waterSim:CS_Ripples_0badf00d");
        assert_eq!(run.untranslated[0].what, "at 0x218: a lane mask exchanged where not every lane runs");
        assert_eq!(kind_of_error(&run.untranslated[1].what), "no wave32 lowering for this wave64 program");
        assert_eq!(run.left_out[0].hash, "7f05ddab771799a9");
        assert_eq!(run.refused, vec![("decals:CS_DefragHeap_ComputeRelocations_aa".to_owned(), "Parametro incorreto. (0x80070057)".to_owned())]);
        assert_eq!(run.unmade.as_ref().map(|u| u["named"].as_str()), Some("7990"));
        assert_eq!(run.unmade_named.len(), 1);
        assert!(!run.paired);
    }

    #[test]
    fn the_section_names_the_passes_and_says_what_to_try() {
        let s = section(LOG);
        assert!(s.starts_with("## Passes that did not run\n"), "{s}");
        // 31,000 over 100 frames.
        assert!(s.contains("dropped: 310.0 a frame over the run"), "{s}");
        assert!(s.contains("left out on purpose 285.0 (most 570.0)"), "{s}");
        assert!(s.contains("| left out on purpose | `rt:CS_RaytracingResolve_12345678 (7f05ddab771799a9)` | 20.0 | 40.0 | 1 | VICTORY_RT_RESOLVE |"), "{s}");
        assert!(s.contains("`mesh:MS_Grass_01234567 (aaaaaaaaaaaaaaaa)` + `ptfx_PS_Transmission_aba1527f (bbbbbbbbbbbbbbbb)`"), "{s}");
        assert!(s.contains("- no wave32 lowering for this wave64 program (1): `alphaResolve:CS_AlphTransmissionPrefilterMip_610a2fad (369cbe906ea72764)`"), "{s}");
        assert!(s.contains("**Wave64 programs that do not translate: 1**"), "{s}");
        // The reason that lost the most first.
        assert!(s.find("| left out on purpose |") < s.find("| still being made |"), "{s}");
        assert!(s.contains("try VICTORY_WAVE64_PAIRED=1"), "{s}");
        assert!(s.contains("**Device method 0x1c8** (pipelines of precompiled pieces, declined): 9000 calls, 8000 distinct descriptions, 7990 named"), "{s}");
        assert!(s.contains("7990 of its 8000 pipelines are programs the title also hands the usual way; 10 are not"), "{s}");
        // At most three findings.
        assert_eq!(s.split("Findings:").nth(1).map(|f| f.matches("\n- ").count()), Some(3), "{s}");
        assert!(s.ends_with("\n\n"));
    }

    #[test]
    fn an_old_log_has_no_section() {
        assert_eq!(section("2026-11-28T00:25:40.699815Z  WARN victory_gpu::pipeline: shader does not translate; its pipelines' draws are dropped stage=\"compute\" hash=17af85f170e66f30 error=x"), "");
        assert_eq!(section(""), "");
    }
}
