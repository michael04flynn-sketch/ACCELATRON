//! `victory report`: one Markdown page per run from what the run left in its
//! `logs` folder: the log (`victory-<stamp>.log`), the frame file
//! (`frames-<stamp>.csv`) and the telemetry (`telemetry-<stamp>.csv`), the
//! last two when the run wrote them. The page has the machine, the switches
//! the environment set, an overview, findings the numbers point to, a
//! timeline and the warnings grouped. Without the CSV files the timeline
//! comes from the log's frame-rate lines.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The files of one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub stamp: String,
    pub log: PathBuf,
    pub frames: Option<PathBuf>,
    pub telemetry: Option<PathBuf>,
}

pub fn run(paths: Vec<PathBuf>, out: Option<PathBuf>, runs: usize) -> Result<()> {
    let paths = if paths.is_empty() { vec![PathBuf::from("logs")] } else { paths };
    let mut found = Vec::new();
    for path in &paths {
        if path.is_dir() {
            found.extend(find_runs(path, runs.max(1))?);
        } else {
            let dir = path.parent().unwrap_or(Path::new("."));
            let stamp = stamp_of(path).with_context(|| format!("{} is no run log (victory-<stamp>.log)", path.display()))?;
            found.extend(find_runs(dir, usize::MAX)?.into_iter().filter(|r| r.stamp == stamp));
        }
    }
    anyhow::ensure!(!found.is_empty(), "no run logs (victory-<stamp>.log) in {}", paths[0].display());
    for run in &found {
        let page = report(run)?;
        let dir = out.clone().unwrap_or_else(|| run.log.parent().unwrap_or(Path::new(".")).to_owned());
        std::fs::create_dir_all(&dir)?;
        let at = dir.join(format!("report-{}.md", run.stamp));
        std::fs::write(&at, page).with_context(|| format!("writing {}", at.display()))?;
        println!("report         {}", at.display());
    }
    Ok(())
}

/// `2026-11-27-14-05-09` from `victory-2026-11-27-14-05-09.log`.
fn stamp_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    Some(name.strip_prefix("victory-")?.strip_suffix(".log")?.to_owned())
}

/// The newest `runs` runs of `dir`, newest first, each with the CSV files of
/// its stamp, or else the frame file of the same minute (older starters
/// named it by the time they renamed it).
pub fn find_runs(dir: &Path, runs: usize) -> Result<Vec<Run>> {
    let mut logs: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter_map(|p| stamp_of(&p).map(|s| (s, p)))
        .collect();
    logs.sort();
    // Each run's next one (a renamed frame file falls between the two).
    let next: Vec<Option<String>> = (0..logs.len()).map(|i| logs.get(i + 1).map(|l| l.0.clone())).collect();
    let mut logs: Vec<(String, PathBuf, Option<String>)> =
        logs.into_iter().zip(next).map(|((s, p), n)| (s, p, n)).collect();
    logs.reverse();
    logs.truncate(runs);
    let named = |prefix: &str, stamp: &str| {
        let exact = dir.join(format!("{prefix}-{stamp}.csv"));
        exact.is_file().then_some(exact)
    };
    let all_frames: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("frames-") && n.ends_with(".csv")))
        .collect();
    Ok(logs
        .into_iter()
        .map(|(stamp, log, next)| {
            let frames = named("frames", &stamp).or_else(|| {
                // the frame file renamed when the run ended: the first one after the log's start,
                // before the next run's
                let mut later: Vec<&PathBuf> = all_frames
                    .iter()
                    .filter(|p| {
                        p.file_stem().and_then(|n| n.to_str()).is_some_and(|n| {
                            let at = &n["frames-".len()..];
                            at > stamp.as_str() && next.as_deref().is_none_or(|next| at < next)
                        })
                    })
                    .collect();
                later.sort();
                later.first().map(|p| (*p).clone())
            });
            Run { telemetry: named("telemetry", &stamp), frames, log, stamp }
        })
        .collect())
}

/// The page of one run.
pub fn report(run: &Run) -> Result<String> {
    let read = |p: &Path| std::fs::read(p).map(|b| String::from_utf8_lossy(&b).into_owned());
    let log = read(&run.log).with_context(|| format!("reading {}", run.log.display()))?;
    let frames = run.frames.as_deref().map(read).transpose()?;
    let telemetry = run.telemetry.as_deref().map(read).transpose()?;
    let page = build(&run.stamp, &log, frames.as_deref(), telemetry.as_deref());
    // The pipeline catalog's file of the run, beside the log.
    let catalog = run.log.with_file_name(format!("pipelines-{}.txt", run.stamp));
    let catalog = catalog.is_file().then(|| read(&catalog)).transpose()?;
    Ok(with_pipelines(page, &crate::insight::pipelines(&log, catalog.as_deref())))
}

/// `page` with the pipeline sections before its timeline (at its end if it
/// has none).
fn with_pipelines(mut page: String, sections: &str) -> String {
    match page.find("## Timeline") {
        Some(at) => page.insert_str(at, sections),
        None => page.push_str(sections),
    }
    page
}

/// A CSV file of ours: `#` lines, a header, then numbers.
#[derive(Debug, Default)]
struct Table {
    comments: Vec<String>,
    header: Vec<String>,
    rows: Vec<Vec<f64>>,
}

impl Table {
    fn parse(text: &str) -> Table {
        let mut table = Table::default();
        for line in text.lines() {
            if let Some(c) = line.strip_prefix('#') {
                table.comments.push(c.trim().to_owned());
            } else if table.header.is_empty() {
                table.header = line.split(',').map(|h| h.trim().to_owned()).collect();
            } else if !line.trim().is_empty() {
                table.rows.push(line.split(',').map(|v| v.trim().parse().unwrap_or(0.0)).collect());
            }
        }
        table
    }

    fn col(&self, name: &str) -> Option<usize> {
        self.header.iter().position(|h| h == name)
    }

    /// The values of column `name` (none if there is no such column).
    fn values(&self, name: &str) -> Vec<f64> {
        let Some(c) = self.col(name) else { return Vec::new() };
        self.rows.iter().filter_map(|r| r.get(c).copied()).collect()
    }
}

fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    v[(((v.len() - 1) as f64) * p / 100.0).round() as usize]
}

fn max(values: &[f64]) -> f64 {
    values.iter().copied().fold(0.0, f64::max)
}

/// The log's block of settings: from its "settings in effect" line up to
/// the first line with a time. (The console's lines of the run's start may
/// come before it, with their times: `victory_core::logging::say`.)
fn settings_block(log: &str) -> Vec<&str> {
    log.lines()
        .skip_while(|l| !l.starts_with("settings in effect"))
        .take_while(|l| seconds(l).is_none())
        .collect()
}

/// The switch a diagnosis starter names its run with (`VICTORY_RUN_LABEL`,
/// e.g. `Diagnose-H-ohne-Umleitungstabelle`), as the log's settings have it.
const RUN_LABEL: &str = "VICTORY_RUN_LABEL";

/// The run's label, if a starter gave it one ([`RUN_LABEL`]).
fn run_label(log: &str) -> Option<String> {
    settings_block(log).iter().find_map(|l| {
        let value = l.trim().strip_prefix(RUN_LABEL)?.strip_prefix('=')?;
        let value = value.split("  (").next().unwrap_or(value).trim().trim_matches(['\'', '"']);
        (!value.is_empty()).then(|| value.to_owned())
    })
}

/// A frame of more draws than this is one of the game itself: the menus,
/// the loading screens and the intro draw a few hundred at most (and run at
/// 30 fps), the world thousands.
const GAME_DRAWS: f64 = 1000.0;

/// The overview's first lines: the frame rate of the game itself (frames of
/// more than [`GAME_DRAWS`] draws), and of the frames the player steered in
/// (a stick held: the frame file's `steered`, from builds of 2026-11-28 on).
/// The whole run's average hides it: the user's runs averaged 12.9 fps with
/// the menus at 30, and played at 6-8, 5-6 while steering.
fn game_frames(game_ms: &[f64], steered_ms: &[f64], steered_known: bool) -> String {
    let mut out = String::new();
    let line = |what: &str, ms: &[f64]| {
        let seconds = ms.iter().sum::<f64>() / 1e3;
        let slow = ms.iter().filter(|&&m| m > 125.0).sum::<f64>() / 1e3;
        format!(
            "- **{what}: {:.1} fps** ({} frames in {:.0} s; median {:.0} ms, 95 % {:.0} ms; {:.0} % of that time in frames slower than 8 fps)\n",
            ms.len() as f64 / seconds.max(1e-9),
            ms.len(),
            seconds,
            percentile(ms, 50.0),
            percentile(ms, 95.0),
            slow * 100.0 / seconds.max(1e-9)
        )
    };
    if game_ms.is_empty() {
        return out;
    }
    out += &line("In the game", game_ms);
    if !steered_ms.is_empty() {
        out += &line("While the player steered (a stick held)", steered_ms);
    } else if steered_known {
        out += "- while the player steered: no frame of the game had a stick held\n";
    }
    out
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() { 0.0 } else { values.iter().sum::<f64>() / values.len() as f64 }
}

/// One stretch of the timeline.
#[derive(Debug, Default, Clone)]
struct Bucket {
    from: f64,
    frames: usize,
    frame_ms: Vec<f64>,
    drawn: f64,
    dropped: f64,
    waiting: f64,
    private_mb: f64,
    vram_mb: f64,
    vram_budget_mb: f64,
    shared_mb: f64,
    /// Telemetry, averaged: total and the groups, in cores.
    cpu: Vec<f64>,
    cpu_rows: usize,
    commit_mb: f64,
    avail_mb: f64,
}

/// The frame-rate lines of a log (`<time> ... 14.0 fps, 71.5 ms/frame ...,
/// 877 draws/frame, dropped 530 without a host pipeline (1217 being made)`):
/// seconds since the first line, fps, ms a frame, draws a frame, dropped in
/// that second, pipelines being made.
fn log_frame_lines(log: &str) -> Vec<[f64; 6]> {
    let mut out = Vec::new();
    let mut first = None;
    for line in log.lines() {
        let Some(at) = seconds(line) else { continue };
        let first = *first.get_or_insert(at);
        let Some(fps_at) = line.find(" fps, ") else { continue };
        let number_before = |end: usize| -> Option<f64> {
            let head = &line[..end];
            let start = head.rfind(|c: char| !(c.is_ascii_digit() || c == '.')).map_or(0, |i| i + 1);
            head[start..].parse().ok()
        };
        let number_after = |key: &str| -> Option<f64> {
            let at = line.find(key)? + key.len();
            let rest = &line[at..];
            let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
            rest[..end].parse().ok()
        };
        let Some(fps) = number_before(fps_at) else { continue };
        let ms = line.find(" ms/frame").and_then(number_before).unwrap_or(0.0);
        let draws = line.find(" draws/frame").and_then(number_before).unwrap_or(0.0);
        let dropped = number_after("dropped ").unwrap_or(0.0);
        let making = line.find(" being made").and_then(|e| {
            let head = &line[..e];
            let start = head.rfind('(')? + 1;
            head[start..].trim().parse().ok()
        });
        out.push([at - first, fps, ms, draws, dropped, making.unwrap_or(0.0)]);
    }
    out
}

/// Seconds of the day of a log line's leading time (`2026-11-27T03:52:46.100399Z`).
fn seconds(line: &str) -> Option<f64> {
    let t = line.get(11..26)?;
    if line.get(10..11)? != "T" {
        return None;
    }
    let h: f64 = t.get(0..2)?.parse().ok()?;
    let m: f64 = t.get(3..5)?.parse().ok()?;
    let s: f64 = t.get(6..)?.trim_end_matches('Z').parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + s)
}

/// A warning's text with its numbers, addresses and values taken out, for
/// counting alike ones together.
fn shape(message: &str) -> String {
    let mut out = String::new();
    for word in message.split_whitespace() {
        if let Some((key, _)) = word.split_once('=') {
            out.push_str(key);
            out.push_str("= ");
            continue;
        }
        let digits = word.chars().filter(|c| c.is_ascii_digit()).count();
        if digits * 2 >= word.len().max(1) {
            out.push_str("# ");
        } else {
            out.push_str(word);
            out.push(' ');
        }
    }
    out.chars().take(150).collect::<String>().trim().to_owned()
}

/// The page.
pub fn build(stamp: &str, log: &str, frames: Option<&str>, telemetry: Option<&str>) -> String {
    let frames = frames.map(Table::parse);
    let telemetry = telemetry.map(Table::parse);
    let mut page = String::new();
    let _ = writeln!(page, "# VIctory run {stamp}\n");

    // The machine and the switches.
    let _ = writeln!(page, "## Machine and switches\n");
    match telemetry.as_ref().and_then(|t| t.comments.iter().find_map(|c| c.strip_prefix("system: "))) {
        Some(system) => {
            for part in system.split("; ") {
                let _ = writeln!(page, "- {part}");
            }
        }
        None => {
            let _ = writeln!(page, "- (no telemetry file: the machine is not known here)");
        }
    }
    let settings = settings_block(log);
    if let Some(head) = settings.first() {
        let _ = writeln!(page, "- {}", head.trim());
    }
    if let Some(label) = run_label(log) {
        let _ = writeln!(page, "- this run: **{label}**");
    }
    let changed: Vec<&str> = settings.iter().filter(|l| l.contains("(environment")).map(|l| l.trim()).collect();
    if changed.is_empty() {
        let _ = writeln!(page, "- no switch set outside victory.toml");
    } else {
        let _ = writeln!(page, "- set outside victory.toml (a diagnosis starter, or the shell):");
        for c in changed {
            let _ = writeln!(page, "  - `{c}`");
        }
    }
    page.push('\n');

    // The timeline, in buckets.
    let log_lines = log_frame_lines(log);
    let duration = frames
        .as_ref()
        .and_then(|f| f.values("t_s").last().copied())
        .or_else(|| telemetry.as_ref().and_then(|t| t.values("t_s").last().copied()))
        .or_else(|| log_lines.last().map(|l| l[0]))
        .unwrap_or(0.0);
    let step = if duration > 600.0 { 60.0 } else if duration > 180.0 { 30.0 } else { 15.0 };
    let mut buckets: BTreeMap<u64, Bucket> = BTreeMap::new();
    let bucket = |buckets: &mut BTreeMap<u64, Bucket>, t: f64| -> u64 {
        let k = (t / step).floor().max(0.0) as u64;
        buckets.entry(k).or_insert_with(|| Bucket { from: k as f64 * step, ..Default::default() });
        k
    };
    let mut all_ms = Vec::new();
    // The frames of the game itself, and of them those the player steered in
    // (`game_frames`).
    let (mut game_ms, mut steered_ms, mut steered_known) = (Vec::new(), Vec::new(), false);
    let (mut drawn_all, mut dropped_all) = (0.0, 0.0);
    if let Some(f) = frames.as_ref().filter(|f| !f.rows.is_empty()) {
        let c = |n: &str| f.col(n);
        steered_known = c("steered").is_some();
        for r in &f.rows {
            let get = |n: &str| c(n).and_then(|i| r.get(i).copied()).unwrap_or(0.0);
            let k = bucket(&mut buckets, get("t_s"));
            let b = buckets.get_mut(&k).expect("bucket");
            b.frames += 1;
            let ms = get("frame_ms");
            if ms > 0.0 {
                b.frame_ms.push(ms);
                all_ms.push(ms);
                if get("draws") > GAME_DRAWS {
                    game_ms.push(ms);
                    if get("steered") > 0.5 {
                        steered_ms.push(ms);
                    }
                }
            }
            b.drawn += get("draws");
            b.dropped += get("dropped");
            drawn_all += get("draws");
            dropped_all += get("dropped");
            b.waiting = b.waiting.max(get("pipelines_waiting"));
            b.private_mb = b.private_mb.max(get("private_mb"));
            b.vram_mb = b.vram_mb.max(get("vram_used_mb"));
            b.vram_budget_mb = get("vram_budget_mb");
            b.shared_mb = b.shared_mb.max(get("shared_used_mb"));
        }
    } else {
        // From the log's frame-rate lines (a line a second).
        for l in &log_lines {
            let k = bucket(&mut buckets, l[0]);
            let b = buckets.get_mut(&k).expect("bucket");
            let frames_in_second = l[1].max(0.0);
            b.frames += frames_in_second.round() as usize;
            if l[2] > 0.0 {
                b.frame_ms.push(l[2]);
                all_ms.push(l[2]);
            }
            b.drawn += l[3] * frames_in_second;
            b.dropped += l[4];
            drawn_all += l[3] * frames_in_second;
            dropped_all += l[4];
            b.waiting = b.waiting.max(l[5]);
        }
    }
    let groups = ["cpu_total", "cpu_title", "cpu_lists", "cpu_submit", "cpu_pipelines", "cpu_dstorage", "cpu_driver"];
    if let Some(t) = telemetry.as_ref() {
        for r in &t.rows {
            let get = |n: &str| t.col(n).and_then(|i| r.get(i).copied()).unwrap_or(0.0);
            let k = bucket(&mut buckets, get("t_s"));
            let b = buckets.get_mut(&k).expect("bucket");
            if b.cpu.is_empty() {
                b.cpu = vec![0.0; groups.len()];
            }
            for (i, g) in groups.iter().enumerate() {
                b.cpu[i] += get(g);
            }
            b.cpu_rows += 1;
            b.commit_mb = b.commit_mb.max(get("commit_used_mb"));
            let avail = get("avail_phys_mb");
            b.avail_mb = if b.avail_mb == 0.0 { avail } else { b.avail_mb.min(avail) };
            if frames.is_none() {
                b.private_mb = b.private_mb.max(get("private_mb"));
                b.vram_mb = b.vram_mb.max(get("vram_used_mb"));
                b.vram_budget_mb = get("vram_budget_mb");
                b.shared_mb = b.shared_mb.max(get("shared_used_mb"));
            }
        }
    }

    // The overview.
    let _ = writeln!(page, "## Overview\n");
    let total_frames: usize = buckets.values().map(|b| b.frames).sum();
    let _ = page.write_str(&game_frames(&game_ms, &steered_ms, steered_known));
    let _ = writeln!(
        page,
        "- {:.0} s, {total_frames} frames, {:.1} fps on average over the whole run (menus and loading at 30 fps included)",
        duration,
        total_frames as f64 / duration.max(1.0)
    );
    if !all_ms.is_empty() {
        let over = |limit: f64| all_ms.iter().filter(|&&m| m > limit).count() as f64 * 100.0 / all_ms.len() as f64;
        let _ = writeln!(
            page,
            "- frame time: median {:.1} ms, 95 % {:.1} ms, 99 % {:.1} ms, longest {:.0} ms; {:.1} % of frames over 50 ms, {:.1} % over 100 ms",
            percentile(&all_ms, 50.0),
            percentile(&all_ms, 95.0),
            percentile(&all_ms, 99.0),
            max(&all_ms),
            over(50.0),
            over(100.0)
        );
    }
    let dropped_share = if drawn_all + dropped_all > 0.0 { dropped_all * 100.0 / (drawn_all + dropped_all) } else { 0.0 };
    let _ = writeln!(page, "- draws run {drawn_all:.0}, dropped {dropped_all:.0} ({dropped_share:.1} %)");
    let waiting_max = buckets.values().map(|b| b.waiting).fold(0.0, f64::max);
    if let Some(t) = telemetry.as_ref() {
        let made = t.values("pipelines_made");
        let loaded = t.values("pipelines_loaded");
        let translated = t.values("shaders_translated");
        let _ = writeln!(
            page,
            "- pipelines: {:.0} made by the driver, {:.0} loaded from the library, at most {waiting_max:.0} waiting; {:.0} shaders translated",
            max(&made),
            max(&loaded),
            max(&translated)
        );
        if let Some(line) = pipeline_costs(t) {
            let _ = writeln!(page, "- {line}");
        }
        let cores: f64 = t
            .comments
            .iter()
            .find_map(|c| c.split("; ").find_map(|p| p.strip_prefix("logical_cores=")).and_then(|v| v.parse().ok()))
            .unwrap_or(0.0);
        let names = [
            "title", "lists", "submit", "pipelines", "dstorage", "textures", "copyback", "ours_other", "driver", "system",
        ];
        let parts: Vec<String> = names
            .iter()
            .map(|n| (n, mean(&t.values(&format!("cpu_{n}")))))
            .filter(|(_, v)| *v >= 0.05)
            .map(|(n, v)| format!("{n} {v:.2}"))
            .collect();
        let _ = writeln!(
            page,
            "- CPU, cores busy on average: {:.2} of {cores:.0} ({})",
            mean(&t.values("cpu_total")),
            parts.join(", ")
        );
        let _ = writeln!(
            page,
            "- memory: private up to {:.1} GB, commit up to {:.1} of {:.1} GB, free RAM down to {:.1} GB; page faults up to {:.0} thousand a second",
            max(&t.values("private_mb")) / 1024.0,
            max(&t.values("commit_used_mb")) / 1024.0,
            max(&t.values("commit_limit_mb")) / 1024.0,
            t.values("avail_phys_mb").iter().copied().fold(f64::MAX, f64::min).min(1e12) / 1024.0,
            max(&t.values("page_faults_k"))
        );
    } else if waiting_max > 0.0 {
        let _ = writeln!(page, "- pipelines: at most {waiting_max:.0} waiting");
    }
    if let Some(line) = preload_line(log) {
        let _ = writeln!(page, "- {line}");
    }
    let card_busy = card_busy(log);
    if let Some((mean_busy, low_fps_busy)) = card_busy {
        let _ = write!(page, "- the card busy about {mean_busy:.0} % of the time on average");
        if let Some(b) = low_fps_busy {
            let _ = write!(page, ", {b:.0} % while the frame rate was under 20 fps");
        }
        let _ = writeln!(page, " (the log's card clock lines)");
    }
    let vram_max = buckets.values().map(|b| b.vram_mb).fold(0.0, f64::max);
    let budget = buckets.values().map(|b| b.vram_budget_mb).fold(0.0, f64::max);
    let shared_max = buckets.values().map(|b| b.shared_mb).fold(0.0, f64::max);
    if budget > 0.0 {
        let _ = writeln!(
            page,
            "- card memory: up to {:.1} of {:.1} GB budget, shared memory up to {:.1} GB",
            vram_max / 1024.0,
            budget / 1024.0,
            shared_max / 1024.0
        );
    }
    page.push('\n');

    // Warnings.
    let mut warnings: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for line in log.lines() {
        let Some(level_at) = line.find(" WARN ").or_else(|| line.find(" ERROR ")) else { continue };
        let message = line[level_at..].trim_start_matches(" WARN ").trim_start_matches(" ERROR ").trim();
        let entry = warnings.entry(shape(message)).or_insert((0, message.chars().take(300).collect()));
        entry.0 += 1;
    }
    let translate_fail: Vec<String> = hashes(log, "does not translate");
    let refused: Vec<String> = hashes(log, "host pipeline refused");

    // Findings.
    let _ = writeln!(page, "## Findings\n");
    let mut findings = Vec::new();
    let worst = buckets
        .values()
        .map(|b| {
            let share = if b.drawn + b.dropped > 0.0 { b.dropped * 100.0 / (b.drawn + b.dropped) } else { 0.0 };
            (share, b.from, b.waiting)
        })
        .fold((0.0, 0.0, 0.0), |a, b| if b.0 > a.0 { b } else { a });
    if dropped_share > 10.0 || (worst.0 > 25.0 && worst.2 > 100.0) {
        findings.push(format!(
            "**Draws dropped for want of pipelines:** {dropped_share:.0} % of all draws, up to {:.0} % from {:.0} s on, with up to {waiting_max:.0} pipelines waiting. Whole passes are missing (a black or partial picture) while the driver makes them. Make them ahead: VICTORY_PRELOAD = 1 makes the ones earlier runs used before the game starts (the loading bar), and Shader-vorbereiten.cmd (warm --used) fills the driver's cache; then play again.",
            worst.0, worst.1
        ));
    }
    // The fullest moment, against the budget of that moment (it shrinks as
    // other programs take the card's memory).
    let fullest = buckets
        .values()
        .filter(|b| b.vram_budget_mb > 0.0)
        .map(|b| (b.vram_mb / b.vram_budget_mb, b.vram_mb, b.vram_budget_mb, b.from))
        .fold((0.0, 0.0, 0.0, 0.0), |a, b| if b.0 > a.0 { b } else { a });
    if fullest.0 > 0.95 {
        findings.push(format!(
            "**Card memory full:** {:.1} of a budget of {:.1} GB at {:.0} s. What does not fit is read over PCIe from RAM; textures go missing or come late. Smaller textures (VICTORY_TEXTURE_MAX) or a smaller output help.",
            fullest.1 / 1024.0,
            fullest.2 / 1024.0,
            fullest.3
        ));
    }
    let no_room = log.matches("the card has no room for more").count();
    if no_room > 0 {
        findings.push(
            "**Textures waited for room on the card** (the texture pool was full): they show late or blurred. VICTORY_TEXTURE_MAX = 256 makes them smaller."
                .to_owned(),
        );
    }
    if let Some(t) = telemetry.as_ref() {
        let limit = max(&t.values("commit_limit_mb"));
        let used = max(&t.values("commit_used_mb"));
        let avail = t.values("avail_phys_mb").iter().copied().fold(f64::MAX, f64::min);
        if (limit > 0.0 && used > limit * 0.9) || avail < 1536.0 {
            findings.push(format!(
                "**System memory short:** commit up to {:.1} of {:.1} GB, free RAM down to {:.1} GB. Windows pages; a bigger page file (fixed, on an SSD) and closing other programs help.",
                used / 1024.0,
                limit / 1024.0,
                avail / 1024.0
            ));
        }
        let cores: f64 = t
            .comments
            .iter()
            .find_map(|c| c.split("; ").find_map(|p| p.strip_prefix("logical_cores=")).and_then(|v| v.parse().ok()))
            .unwrap_or(0.0);
        let busy = t.values("cpu_total");
        if cores > 0.0 && !busy.is_empty() {
            let saturated = busy.iter().filter(|&&b| b > cores * 0.85).count() as f64 / busy.len() as f64;
            if saturated > 0.3 {
                findings.push(format!(
                    "**CPU saturated:** over 85 % of the {cores:.0} logical cores busy in {:.0} % of the seconds.",
                    saturated * 100.0
                ));
            }
        }
        let pipes = t.values("cpu_pipelines");
        let waiting = t.values("pipelines_waiting");
        let starved = pipes.iter().zip(&waiting).filter(|(p, w)| **w > 100.0 && **p < 1.0).count();
        if starved > 10 {
            findings.push(format!(
                "**Pipeline workers starved:** in {starved} seconds over 100 pipelines waited while the workers had less than one core between them."
            ));
        }
        if cores > 0.0 && !pipes.is_empty() {
            // While the title draws (frames counted), not during a loading bar.
            let playing: Vec<f64> = pipes
                .iter()
                .zip(t.values("frames"))
                .filter(|(_, f)| *f > 0.0)
                .map(|(p, _)| *p)
                .collect();
            let share = mean(&playing);
            if share > cores * 0.25 {
                findings.push(format!(
                    "**Pipeline work takes the title's CPU:** {share:.1} of the {cores:.0} logical cores on average while the game ran, making pipelines. VICTORY_PRELOAD = 1 makes those of earlier runs before the game starts instead."
                ));
            }
        }
        if t.comments.iter().any(|c| c.starts_with("system: ") && c.contains("rebar=no")) {
            findings.push(
                "**Resizable BAR is off** (rebar=no): the CPU cannot write into the card's memory, so every buffer the title changes is copied up and what the card wrote is copied back, each frame. Turn on \"Above 4G Decoding\" and \"Re-Size BAR Support\" (also called Resizable BAR or Smart Access Memory) in the BIOS; CSM must be off (Windows booted in UEFI mode)."
                    .to_owned(),
            );
        }
        let faults = max(&t.values("page_faults_k"));
        if faults > 100.0 {
            findings.push(format!("**Heavy paging:** up to {faults:.0} thousand page faults a second."));
        }
    }
    if let Some((_, Some(busy))) = card_busy
        && busy < 60.0
    {
        findings.push(format!(
            "**The CPU holds the frame, not the card:** under 20 fps the card was busy only about {busy:.0} % of the time and waited for the title's work for the rest. What the CPU does is in the overview (CPU by group); a faster card would not help here."
        ));
    }
    if !all_ms.is_empty() && percentile(&all_ms, 95.0) > 100.0 {
        findings.push(format!(
            "**Stutter:** 5 % of the frames take over {:.0} ms.",
            percentile(&all_ms, 95.0)
        ));
    }
    if !translate_fail.is_empty() {
        findings.push(format!("**Shaders that do not translate** (their draws are dropped): {}", translate_fail.join(", ")));
    }
    if !refused.is_empty() {
        findings.push(format!("**Pipelines the driver refused:** {}", refused.join(", ")));
    }
    if log.contains("unhandled exception") || log.contains("device removed") || log.contains("DEVICE_REMOVED") {
        findings.push("**A crash or device removal** is in the log (see the warnings below and crashes.log).".to_owned());
    }
    if findings.is_empty() {
        let _ = writeln!(page, "- nothing stands out");
    }
    for f in &findings {
        let _ = writeln!(page, "- {f}");
    }
    page.push('\n');

    // What the title itself did, by name, and where the frames' time went
    // (the log's insight lines).
    page.push_str(&crate::insight::sections(log));

    // The timeline.
    let _ = writeln!(page, "## Timeline (every {step:.0} s)\n");
    let with_cpu = buckets.values().any(|b| b.cpu_rows > 0);
    let _ = write!(page, "| from s | fps | 95 % ms | draws/s | dropped % | pipelines waiting |");
    if with_cpu {
        let _ = write!(page, " CPU cores (title/lists/submit/pipelines/dstorage/driver) |");
    }
    let _ = writeln!(page, " private GB | card GB | shared GB |");
    let _ = write!(page, "|---|---|---|---|---|---|");
    if with_cpu {
        let _ = write!(page, "---|");
    }
    let _ = writeln!(page, "---|---|---|");
    for b in buckets.values() {
        let fps = b.frames as f64 / step;
        let share = if b.drawn + b.dropped > 0.0 { b.dropped * 100.0 / (b.drawn + b.dropped) } else { 0.0 };
        let _ = write!(
            page,
            "| {:.0} | {fps:.1} | {:.0} | {:.0} | {share:.0} | {:.0} |",
            b.from,
            percentile(&b.frame_ms, 95.0),
            b.drawn / step,
            b.waiting
        );
        if with_cpu {
            if b.cpu_rows > 0 {
                let c: Vec<f64> = b.cpu.iter().map(|v| v / b.cpu_rows as f64).collect();
                let _ = write!(page, " {:.1} ({:.1}/{:.1}/{:.1}/{:.1}/{:.1}/{:.1}) |", c[0], c[1], c[2], c[3], c[4], c[5], c[6]);
            } else {
                let _ = write!(page, " |");
            }
        }
        let _ = writeln!(
            page,
            " {:.1} | {:.1} | {:.1} |",
            b.private_mb / 1024.0,
            b.vram_mb / 1024.0,
            b.shared_mb / 1024.0
        );
    }
    page.push('\n');

    let _ = writeln!(page, "## Warnings, grouped (most first)\n");
    let mut grouped: Vec<(usize, String, String)> = warnings.into_iter().map(|(k, (n, e))| (n, k, e)).collect();
    grouped.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    if grouped.is_empty() {
        let _ = writeln!(page, "- none");
    }
    for (n, _, example) in grouped.iter().take(25) {
        let _ = writeln!(page, "- {n} x `{}`", example.replace('`', "'"));
    }
    page
}

/// The shader hashes named on the lines that say `what`.
/// What a pipeline cost on average, from the telemetry's thread
/// milliseconds of pipeline work (rows of a second each).
fn pipeline_costs(t: &Table) -> Option<String> {
    let sum = |name: &str| t.values(name).iter().sum::<f64>();
    // (Telemetry of builds before these columns has none.)
    t.col("ms_pipelines")?;
    let (made, loaded) = (max(&t.values("pipelines_made")), max(&t.values("pipelines_loaded")));
    let all = sum("ms_pipelines");
    if all <= 0.0 {
        return None;
    }
    let each = |ms: f64, n: f64| if n > 0.0 { format!("{:.0} ms", ms / n) } else { "-".to_owned() };
    Some(format!(
        "pipeline work: {:.0} s of thread time in all, {} per pipeline loaded from the library, {} per one compiled by the driver, {:.0} s getting shaders' translations",
        all / 1e3,
        each(sum("ms_load"), loaded),
        each(sum("ms_compile"), made),
        sum("ms_translate") / 1e3
    ))
}

/// The loading bar's line of the log (`VICTORY_PRELOAD=1`).
fn preload_line(log: &str) -> Option<String> {
    let line = log.lines().find(|l| l.contains("pipelines made before the title started"))?;
    let field = |name: &str| {
        line.split_whitespace()
            .find_map(|w| w.strip_prefix(&format!("{name}=")))
            .map(|v| v.trim_matches('"').to_owned())
            .unwrap_or_default()
    };
    Some(format!(
        "loading bar: {} of {} pipelines made before the game started, in {} s ({} from the library, {} compiled, {} refused)",
        field("done"),
        field("total"),
        field("seconds"),
        field("loaded"),
        field("compiled"),
        field("refused")
    ))
}

/// How busy the card was by the log's card clock lines: on average, and in
/// the stretches under 20 fps (from the frame-rate line before each).
fn card_busy(log: &str) -> Option<(f64, Option<f64>)> {
    let (mut all, mut slow) = (Vec::new(), Vec::new());
    let mut fps = None;
    for line in log.lines() {
        if let Some(at) = line.find(" fps, ")
            && line[..at].contains("victory_gpu::host: ")
        {
            fps = line[..at].rsplit(' ').next().and_then(|v| v.parse::<f64>().ok());
        }
        let Some(at) = line.find("the card about ") else { continue };
        let Some(busy) = line[at + 15..].split('%').next().and_then(|v| v.trim().parse::<f64>().ok()) else {
            continue;
        };
        all.push(busy);
        if fps.is_some_and(|f| f > 0.0 && f < 20.0) {
            slow.push(busy);
        }
    }
    (!all.is_empty()).then(|| (mean(&all), (slow.len() >= 3).then(|| mean(&slow))))
}

fn hashes(log: &str, what: &str) -> Vec<String> {
    let mut out: Vec<String> = log
        .lines()
        .filter(|l| l.contains(what))
        .flat_map(|l| {
            l.split(|c: char| !c.is_ascii_hexdigit())
                .filter(|w| w.len() == 16)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "settings in effect: 3 (2 from victory.toml, the rest from the environment)
  VICTORY_THIN=1  (victory.toml)
  VICTORY_SRV_FROM_UAV=0  (environment)
2026-11-27T03:52:46.100399Z  INFO victory_gpu::host: 1.8 fps, 542.1 ms/frame (0.0 preparing), 0 draws/frame, dropped 1 without a host pipeline (0 being made) and 0 indirect
2026-11-27T03:54:08.983458Z  INFO victory_gpu::host: 14.0 fps, 71.5 ms/frame (38.7 preparing), 877 draws/frame, dropped 9000 without a host pipeline (1217 being made) and 1137 indirect
2026-11-27T03:54:09.983458Z  WARN victory_gpu::pipeline::host: host pipeline refused error=Parametro incorreto. (0x80070057) shaders=[compute 2da4beb386509b77]
2026-11-27T03:54:10.983458Z  WARN victory_gpu::draw: textures picked by index: the card has no room for more; they wait
2026-11-27T03:54:11.983458Z  WARN victory_gpu::draw: textures picked by index: the card has no room for more; they wait
";

    #[test]
    fn the_settings_and_the_label_are_found_after_the_console_lines() {
        let log = "2026-11-28T12:27:35.100000Z  INFO console: log            C:\\x\\logs\\victory-1.log
settings in effect: 3 (2 from victory.toml, the rest from the environment)
  VICTORY_THIN=1  (victory.toml)
  VICTORY_RUN_LABEL=Diagnose-H-ohne-Umleitungstabelle  (environment)
  VICTORY_VIEW_MAP=0  (environment, over victory.toml's 1)
2026-11-28T12:27:36.801730Z  INFO victory_gpu::host: started
";
        let block = settings_block(log);
        assert_eq!(block.len(), 4, "{block:?}");
        assert_eq!(run_label(log).as_deref(), Some("Diagnose-H-ohne-Umleitungstabelle"));
        assert_eq!(run_label(LOG), None);
        assert_eq!(settings_block(LOG).len(), 3);
    }

    #[test]
    fn the_game_and_the_steering_get_their_own_frame_rates() {
        // 8 frames of the game at 100 ms, 4 of them steered at 200 ms.
        let game = [100.0, 100.0, 100.0, 100.0, 200.0, 200.0, 200.0, 200.0];
        let page = game_frames(&game, &game[4..], true);
        assert!(page.contains("**In the game: 6.7 fps** (8 frames in 1 s; median 200 ms"), "{page}");
        assert!(page.contains("67 % of that time in frames slower than 8 fps"), "{page}");
        assert!(page.contains("**While the player steered (a stick held): 5.0 fps** (4 frames"), "{page}");
        assert!(game_frames(&game, &[], true).contains("no frame of the game had a stick held"));
        assert!(!game_frames(&game, &[], false).contains("steered"));
        assert!(game_frames(&[], &[], true).is_empty());
    }

    #[test]
    fn frame_rate_lines_are_read_from_the_log() {
        let lines = log_frame_lines(LOG);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1][1], 14.0);
        assert_eq!(lines[1][2], 71.5);
        assert_eq!(lines[1][3], 877.0);
        assert_eq!(lines[1][4], 9000.0);
        assert_eq!(lines[1][5], 1217.0);
        assert!((lines[1][0] - 82.883).abs() < 0.01);
    }

    #[test]
    fn a_log_alone_gives_the_pipeline_finding_and_the_overrides() {
        let page = build("x", LOG, None, None);
        assert!(page.contains("Draws dropped for want of pipelines"), "{page}");
        assert!(page.contains("`VICTORY_SRV_FROM_UAV=0  (environment)`"), "{page}");
        assert!(page.contains("Pipelines the driver refused:** 2da4beb386509b77"), "{page}");
        assert!(page.contains("2 x `victory_gpu::draw: textures picked by index"), "{page}");
        assert!(page.contains("Textures waited for room on the card"), "{page}");
    }

    #[test]
    fn telemetry_gives_cpu_memory_and_their_findings() {
        let telemetry = format!(
            "# VIctory telemetry\n# system: cpu=Test; logical_cores=4; ram_mb=32000\n{}\n{}\n{}\n",
            "t_s,frames,fps,frame_ms_p50,frame_ms_p95,frame_ms_max,cpu_total,cpu_title,cpu_lists,cpu_submit,cpu_pipelines,cpu_dstorage,cpu_textures,cpu_copyback,cpu_ours_other,cpu_driver,cpu_system,threads,private_mb,working_set_mb,page_faults_k,commit_used_mb,commit_limit_mb,avail_phys_mb,read_mb_s,write_mb_s,vram_used_mb,vram_budget_mb,shared_used_mb,shared_budget_mb,draws_s,dropped_s,pipelines_waiting,pipelines_made,pipelines_loaded,shaders_translated",
            "1,30,30,33,34,40,3.9,1,1,1,0.5,0.2,0,0,0.1,0.1,0,90,20000,18000,5,31000,32768,800,10,1,6000,6100,3000,16000,1000,0,500,10,0,2000",
            "2,30,30,33,34,40,3.9,1,1,1,0.5,0.2,0,0,0.1,0.1,0,90,20000,18000,5,31000,32768,800,10,1,6000,6100,3000,16000,1000,0,500,12,0,2100"
        );
        let page = build("x", LOG, None, Some(&telemetry));
        assert!(page.contains("- cpu=Test"), "{page}");
        assert!(page.contains("System memory short"), "{page}");
        assert!(page.contains("Card memory full"), "{page}");
        assert!(page.contains("CPU saturated"), "{page}");
        assert!(page.contains("CPU cores (title/lists/submit/pipelines/dstorage/driver)"), "{page}");
    }

    #[test]
    fn pipeline_costs_the_card_and_rebar_give_their_findings() {
        let head = "t_s,frames,fps,frame_ms_p50,frame_ms_p95,frame_ms_max,cpu_total,cpu_title,cpu_lists,cpu_submit,cpu_pipelines,cpu_dstorage,cpu_textures,cpu_copyback,cpu_ours_other,cpu_driver,cpu_system,threads,private_mb,working_set_mb,page_faults_k,commit_used_mb,commit_limit_mb,avail_phys_mb,read_mb_s,write_mb_s,vram_used_mb,vram_budget_mb,shared_used_mb,shared_budget_mb,draws_s,dropped_s,pipelines_waiting,pipelines_made,pipelines_loaded,shaders_translated,ms_translate,ms_load,ms_compile,ms_pipelines";
        let row = |t: u32, made: u32, loaded: u32| {
            format!("{t},3,3,300,340,400,8,1.5,1,0.2,5,0.1,0,0.3,0.1,0,0,120,19000,17000,30,40000,65000,3000,10,10,5600,7000,6000,16000,9000,1000,800,{made},{loaded},2000,1000,2000,3000,5000")
        };
        let telemetry = format!(
            "# system: cpu=Test; logical_cores=12; rebar=no
{head}
{}
{}
",
            row(1, 1, 2),
            row(2, 2, 4)
        );
        let log = "settings in effect: 1
                   2026-11-27T05:20:00.000000Z  INFO victory_gpu::pipeline::preload: pipelines made before the title started (VICTORY_PRELOAD=1) total=2939 done=2939 refused=3 loaded=2700 compiled=236 other=0 seconds=\"95.2\" stopped=false
                   2026-11-27T05:24:00.000000Z  INFO victory_gpu::host: 2.9 fps, 349.8 ms/frame (108.7 preparing)
                   2026-11-27T05:24:01.000000Z  INFO victory_gpu::host: the card's clock per frame: nothing of ours queued 223.9 ms (the card about 36% busy by this count)
                   2026-11-27T05:24:08.000000Z  INFO victory_gpu::host: the card's clock per frame: nothing of ours queued 230.6 ms (the card about 32% busy by this count)
                   2026-11-27T05:24:16.000000Z  INFO victory_gpu::host: the card's clock per frame: nothing of ours queued 192.5 ms (the card about 40% busy by this count)
";
        let page = build("x", log, None, Some(&telemetry));
        // 4 s of loads for 4 loaded, 6 s of compiles for 2 compiled.
        assert!(page.contains("1000 ms per pipeline loaded from the library, 3000 ms per one compiled"), "{page}");
        assert!(page.contains("loading bar: 2939 of 2939 pipelines made before the game started, in 95.2 s"), "{page}");
        assert!(page.contains("the card busy about 36 % of the time on average, 36 % while the frame rate was under 20 fps"), "{page}");
        assert!(page.contains("The CPU holds the frame, not the card"), "{page}");
        assert!(page.contains("Pipeline work takes the title's CPU"), "{page}");
        assert!(page.contains("Resizable BAR is off"), "{page}");
    }

    #[test]
    fn runs_are_found_with_their_files() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for name in [
            "victory-2026-11-27-00-52-38.log",
            "frames-2026-11-27-00-57-24.csv",
            "victory-2026-11-27-01-10-00.log",
            "frames-2026-11-27-01-10-00.csv",
            "telemetry-2026-11-27-01-10-00.csv",
        ] {
            std::fs::write(d.join(name), "").unwrap();
        }
        let runs = find_runs(d, 5).unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].stamp, "2026-11-27-01-10-00");
        assert_eq!(runs[0].frames, Some(d.join("frames-2026-11-27-01-10-00.csv")));
        assert_eq!(runs[0].telemetry, Some(d.join("telemetry-2026-11-27-01-10-00.csv")));
        // the older starter's frame file, renamed at the end of its run
        assert_eq!(runs[1].frames, Some(d.join("frames-2026-11-27-00-57-24.csv")));
        assert_eq!(runs[1].telemetry, None);
    }

    #[test]
    fn warnings_of_one_kind_count_together() {
        assert_eq!(
            shape("a texture changed slot=11644 address=0x54c400000 times=3"),
            shape("a texture changed slot=1 address=0x1 times=99")
        );
    }
}
