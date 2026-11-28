//! The report's section from the log's "insight memory:" lines
//! (crates/victory-gpu/src/census.rs, `VICTORY_MEMORY_CENSUS`): the title's
//! memory block by block, who writes and who reads each, and where each could
//! live on a PC. Every 5 s the log has a window line and the blocks first by
//! traffic and those the probe of the CPU's reads looked at; here they are
//! added up over the run (a figure a frame times its window's frames), and
//! each block's class is told again from all the run saw of it.

use std::collections::HashMap;
use std::fmt::Write as _;

/// The per-frame figures of a block line, in this order.
const FIGURES: [&str; 14] = [
    "up_mb",
    "cpu_mb",
    "card_mb",
    "fetched_mb",
    "back_mb",
    "declared_mb",
    "reads",
    "read_mb",
    "writes",
    "write_mb",
    "faults",
    "fill_mb",
    "copy_from_mb",
    "copy_to_mb",
];
const UP: usize = 0;
const CPU: usize = 1;
const FETCHED: usize = 3;
const BACK: usize = 4;
const DECLARED: usize = 5;
const READS: usize = 6;
const WRITES: usize = 8;
const WRITE_MB: usize = 9;
const FAULTS: usize = 10;
const FILL: usize = 11;
const COPY_FROM: usize = 12;
const COPY_TO: usize = 13;

/// The probe's counts of a line (window or block), in this order.
const PROBE: [&str; 10] = [
    "probes",
    "armed_ms",
    "cpu_reads",
    "cpu_writes",
    "ours",
    "guards",
    "kernel",
    "mapping",
    "untouched",
    "lost",
];
const PROBES: usize = 0;
const ARMED_MS: usize = 1;
const CPU_READS: usize = 2;
const CPU_WRITES: usize = 3;
const OURS: usize = 4;
const UNTOUCHED: usize = 8;

/// How many blocks a table shows.
const SHOWN: usize = 15;

/// A line's `key=value` fields; a value in quotes is one field, without them.
fn fields(text: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].rsplit(' ').next().unwrap_or("");
        let after = &rest[eq + 1..];
        let (value, next) = match after.strip_prefix('"') {
            Some(quoted) => match quoted.find('"') {
                Some(end) => (&quoted[..end], &quoted[end + 1..]),
                None => (quoted, ""),
            },
            None => {
                let end = after.find(' ').unwrap_or(after.len());
                (&after[..end], &after[end..])
            }
        };
        out.push((key, value));
        rest = next;
    }
    out
}

fn hex(value: &str) -> Option<u64> {
    u64::from_str_radix(value.strip_prefix("0x")?, 16).ok()
}

/// What the run's lines say of one block.
#[derive(Default)]
struct Block {
    figures: [f64; FIGURES.len()],
    probe: [f64; PROBE.len()],
    touched: f64,
    frames: f64,
    path: String,
    name: String,
    asked: String,
    used: String,
    readers: String,
    writers: String,
    read_at: String,
    ours_at: String,
}

/// The classes, as the census names them, in the order shown.
const CLASSES: [(&str, &str, &str); 6] = [
    (
        "card_only",
        "card only",
        "the card's memory (a default heap): no host copy, no refresh, no copy-back",
    ),
    (
        "cpu_writes_card_reads",
        "CPU writes, card reads",
        "an upload heap in the card's memory that the CPU writes through ReBAR (write-combined): no refresh, no guard",
    ),
    (
        "card_writes_cpu_reads",
        "card writes, CPU reads",
        "read-back memory in the PC's memory that the card writes: no compare, fetch or landing",
    ),
    (
        "both",
        "both",
        "shared as today (host copy, guards, copy-back), or split by what each part is",
    ),
    ("cpu_only", "CPU only", "the PC's memory, no copy"),
    ("untouched", "untouched", "nothing to do"),
];

impl Block {
    fn f(&self, i: usize) -> f64 {
        self.figures[i]
    }

    /// The class from all the run saw: as `crate::census::classify` (victory-gpu).
    fn class(&self) -> &'static str {
        let cpu_writes = self.f(CPU) > 0.0 || self.f(FAULTS) > 0.0 || self.probe[CPU_WRITES] > 0.0;
        let cpu_reads = self.probe[CPU_READS] > 0.0;
        let card_writes = self.f(WRITES) > 0.0
            || self.f(DECLARED) > 0.0
            || self.f(BACK) > 0.0
            || self.f(COPY_TO) > 0.0;
        let card_reads = self.f(READS) > 0.0
            || self.f(UP) > 0.0
            || self.f(FILL) > 0.0
            || self.f(COPY_FROM) > 0.0;
        match (cpu_writes, cpu_reads, card_writes, card_reads) {
            (false, false, false, false) => "untouched",
            (_, _, false, false) => "cpu_only",
            (false, false, _, _) => "card_only",
            (true, false, false, true) => "cpu_writes_card_reads",
            (false, true, true, _) => "card_writes_cpu_reads",
            _ => "both",
        }
    }

    /// Bytes moved for it: up, fetched back, declared written, constants and
    /// copies by address.
    fn traffic(&self) -> f64 {
        self.f(UP) + self.f(FETCHED) + self.f(WRITE_MB) + self.f(FILL) + self.f(COPY_TO)
    }

    /// Probes that said something of the CPU: a read, a write, or none for a
    /// whole round.
    fn telling(&self) -> f64 {
        self.probe[CPU_READS] + self.probe[CPU_WRITES] + self.probe[UNTOUCHED]
    }
}

/// The run's window lines, added up.
#[derive(Default)]
struct Run {
    windows: usize,
    frames: f64,
    probe: [f64; PROBE.len()],
    rounds: u64,
    refused: u64,
    skipped: u64,
    allocations: u64,
    allocated_mb: u64,
    resources: u64,
}

/// Bytes as the tables say them.
fn size(bytes: u64) -> String {
    let mb = bytes as f64 / (1u64 << 20) as f64;
    if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else if bytes >= 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{bytes} B")
    }
}

/// A figure a frame, to two digits or so.
fn num(v: f64) -> String {
    if v >= 100.0 {
        format!("{v:.0}")
    } else if v >= 1.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

/// What a guard fault of the title's cost its thread in this run, in
/// microseconds (the frame lines' `guard_fault_ms` and `guard_faults`).
fn fault_us(log: &str) -> Option<f64> {
    let (mut ms, mut faults) = (0.0, 0.0);
    for line in log.lines() {
        let Some((_, text)) = line.split_once("insight frame: frames=") else {
            continue;
        };
        let fields = fields(&text[text.find(' ').unwrap_or(text.len())..]);
        let frames = text
            .split(' ')
            .next()
            .and_then(|f| f.parse::<f64>().ok())
            .unwrap_or(0.0);
        let get = |key: &str| {
            fields
                .iter()
                .find(|f| f.0 == key)
                .and_then(|f| f.1.parse::<f64>().ok())
                .unwrap_or(0.0)
        };
        ms += get("guard_fault_ms") * frames;
        faults += get("guard_faults") * frames;
    }
    (faults > 0.0).then(|| 1000.0 * ms / faults)
}

/// A markdown section ending in a blank line, or nothing when the log has no such lines.
pub fn section(log: &str) -> String {
    let mut run = Run::default();
    let mut blocks: HashMap<(u64, u64), Block> = HashMap::new();
    for line in log.lines() {
        let Some((_, text)) = line.split_once("insight memory: ") else {
            continue;
        };
        let fields = fields(text);
        let get = |key: &str| fields.iter().find(|f| f.0 == key).map(|f| f.1);
        let number = |key: &str| get(key).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        if text.starts_with("window ") {
            run.windows += 1;
            run.frames += number("frames");
            for (i, key) in PROBE.iter().enumerate() {
                run.probe[i] += number(key);
            }
            // (Since the start: the last line's.)
            run.rounds = number("rounds") as u64;
            run.refused = number("refused") as u64;
            run.skipped = number("skipped") as u64;
            run.allocations = number("allocations") as u64;
            run.allocated_mb = number("allocated_mb") as u64;
            run.resources = number("resources") as u64;
        } else if text.starts_with("block ") {
            let (Some(at), Some(len)) = (get("at").and_then(hex), get("len").and_then(hex)) else {
                continue;
            };
            let (touched, frames) = get("frames")
                .and_then(|f| f.split_once('/'))
                .map(|(t, f)| {
                    (
                        t.parse::<f64>().unwrap_or(0.0),
                        f.parse::<f64>().unwrap_or(0.0),
                    )
                })
                .unwrap_or_default();
            let block = blocks.entry((at, len)).or_default();
            for (i, key) in FIGURES.iter().enumerate() {
                block.figures[i] += number(key) * frames;
            }
            for (i, key) in PROBE.iter().enumerate() {
                block.probe[i] += number(key);
            }
            block.touched += touched;
            block.frames += frames;
            for (to, key) in [
                (&mut block.path, "path"),
                (&mut block.name, "name"),
                (&mut block.asked, "in"),
                (&mut block.used, "used"),
                (&mut block.readers, "readers"),
                (&mut block.writers, "writers"),
                (&mut block.read_at, "read_at"),
                (&mut block.ours_at, "ours_at"),
            ] {
                if let Some(v) = get(key).filter(|v| !v.is_empty() && *v != "-") {
                    *to = v.to_owned();
                }
            }
        }
    }
    if run.windows == 0 && blocks.is_empty() {
        return String::new();
    }
    let frames = run.frames.max(1.0);
    let per = |v: f64| v / frames;
    let fault_us = fault_us(log);
    let name = |b: &Block| {
        let mut name = if b.name.is_empty() {
            "-".to_owned()
        } else {
            b.name.clone()
        };
        if !b.used.is_empty() {
            let _ = write!(name, "; {}", b.used.replace(',', ", "));
        }
        name
    };
    let probed = |b: &Block| {
        if b.probe[PROBES] == 0.0 {
            "not probed".to_owned()
        } else {
            format!(
                "{:.0} read, {:.0} untouched, {:.0} ours of {:.0} ({:.1} s armed)",
                b.probe[CPU_READS],
                b.probe[UNTOUCHED],
                b.probe[OURS],
                b.probe[PROBES],
                b.probe[ARMED_MS] / 1000.0
            )
        }
    };
    let short = |s: &str| {
        let parts: Vec<&str> = s.split('|').take(2).collect();
        if parts.is_empty() || parts[0].is_empty() {
            "-".to_owned()
        } else {
            format!("`{}`", parts.join("`, `"))
        }
    };

    let mut page = String::new();
    let _ = writeln!(page, "## The title's memory, block by block\n");
    let p = &run.probe;
    let _ = writeln!(
        page,
        "The memory census (VICTORY_MEMORY_CENSUS) over {} windows of 5 s ({:.0} frames): {} blocks of title memory the card reads or \
         writes, or the CPU writes beside them, named by what the title placed there ({} resources made, {} allocations of {} MB asked \
         for). Who reads and writes each: the card by the ranges its lists were declared to read and write, the CPU by its write \
         faults on guarded memory and what refreshes found written, and the CPU's reads by a probe that left a few pages of the \
         blocks the card writes no-access at a time: {:.0} probes ({:.1} s armed in all, {} rounds), of which the title's code \
         read {:.0} and wrote {:.0}, {:.0} were untouched for their round, {:.0} were ended by our own accesses (refreshes, landings, \
         the driver) and {:.0} by the guards, the kernel or a change of mapping; {} pages were left out as the kernel's (file reads, \
         DirectStorage) and {} refused.\n",
        run.windows,
        run.frames,
        blocks.len(),
        run.resources,
        run.allocations,
        run.allocated_mb,
        p[PROBES],
        p[ARMED_MS] / 1000.0,
        run.rounds,
        p[CPU_READS],
        p[CPU_WRITES],
        p[UNTOUCHED],
        p[OURS],
        p[5] + p[6] + p[7],
        run.skipped,
        run.refused,
    );

    // The classes.
    let mut by_class: HashMap<&str, Vec<(&(u64, u64), &Block)>> = HashMap::new();
    for (key, b) in &blocks {
        by_class.entry(b.class()).or_default().push((key, b));
    }
    for list in by_class.values_mut() {
        list.sort_by(|a, b| b.1.traffic().total_cmp(&a.1.traffic()).then(a.0.cmp(b.0)));
    }
    let sum = |list: &[(&(u64, u64), &Block)], f: &dyn Fn(&Block) -> f64| {
        list.iter().map(|(_, b)| f(b)).sum::<f64>()
    };
    let _ = writeln!(page, "### The classes\n");
    let _ = writeln!(
        page,
        "| class | blocks | MB | up MB | fetched back MB | declared written MB | guard faults | probed, telling | where on a PC |"
    );
    let _ = writeln!(page, "|---|---|---|---|---|---|---|---|---|");
    for (class, text, place) in CLASSES {
        let Some(list) = by_class.get(class) else {
            continue;
        };
        let bytes: u64 = list.iter().map(|(key, _)| key.1).sum();
        let probed_n = list.iter().filter(|(_, b)| b.telling() > 0.0).count();
        let _ = writeln!(
            page,
            "| {text} | {} | {} | {} | {} | {} | {} | {probed_n} | {place} |",
            list.len(),
            size(bytes),
            num(per(sum(list, &|b| b.f(UP)))),
            num(per(sum(list, &|b| b.f(FETCHED)))),
            num(per(sum(list, &|b| b.f(DECLARED)))),
            num(per(sum(list, &|b| b.f(FAULTS)))),
        );
    }
    let _ = writeln!(
        page,
        "\nFigures a frame. A block's class is what the whole run saw of it: \"CPU reads\" only where the probe saw one, so a block \
         not probed (or probed with few untouched rounds) may yet be read by the CPU.\n"
    );

    // The blocks first by traffic.
    let mut all: Vec<(&(u64, u64), &Block)> = blocks.iter().collect();
    all.sort_by(|a, b| b.1.traffic().total_cmp(&a.1.traffic()).then(a.0.cmp(b.0)));
    let _ = writeln!(page, "### The blocks first by traffic\n");
    let _ = writeln!(
        page,
        "| block | size | class | what it is | today | up MB | CPU-written MB | fetched back MB | declared written MB | guard faults | CPU reads (probe) | read by | written by |"
    );
    let _ = writeln!(
        page,
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|"
    );
    for (key, b) in all.iter().take(SHOWN) {
        let _ = writeln!(
            page,
            "| {:#x} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            key.0,
            size(key.1),
            b.class(),
            name(b),
            if b.path.is_empty() { "-" } else { &b.path },
            num(per(b.f(UP))),
            num(per(b.f(CPU))),
            num(per(b.f(FETCHED))),
            num(per(b.f(DECLARED))),
            num(per(b.f(FAULTS))),
            probed(b),
            short(&b.readers),
            short(&b.writers),
        );
    }

    // What the probe saw the CPU read.
    let mut read: Vec<(&(u64, u64), &Block)> = blocks
        .iter()
        .filter(|(_, b)| b.probe[CPU_READS] + b.probe[CPU_WRITES] > 0.0)
        .collect();
    read.sort_by(|a, b| {
        (b.1.probe[CPU_READS])
            .total_cmp(&a.1.probe[CPU_READS])
            .then(a.0.cmp(b.0))
    });
    if !read.is_empty() {
        let _ = writeln!(page, "\n### What the probe saw the CPU touch\n");
        let _ = writeln!(
            page,
            "| block | size | class | what it is | today | CPU reads | CPU writes | last read at | probes | written by |"
        );
        let _ = writeln!(page, "|---|---|---|---|---|---|---|---|---|---|");
        for (key, b) in read.iter().take(SHOWN) {
            let _ = writeln!(
                page,
                "| {:#x} | {} | {} | {} | {} | {:.0} | {:.0} | {} | {:.0} | {} |",
                key.0,
                size(key.1),
                b.class(),
                name(b),
                if b.path.is_empty() { "-" } else { &b.path },
                b.probe[CPU_READS],
                b.probe[CPU_WRITES],
                if b.read_at.is_empty() {
                    "-"
                } else {
                    &b.read_at
                },
                b.probe[PROBES],
                short(&b.writers),
            );
        }
    }

    // Findings: which blocks could move where, and what it would save.
    let mut findings: Vec<String> = Vec::new();
    let named = |list: &[(&(u64, u64), &Block)]| {
        list.iter()
            .take(3)
            .map(|(key, b)| format!("{:#x} ({}, {})", key.0, size(key.1), name(b)))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let faults_text = |faults: f64| match fault_us {
        Some(us) if faults > 0.0 => format!(
            "{} guard faults a frame (about {} ms of the title's threads at this run's {:.0} us a fault)",
            num(faults),
            num(faults * us / 1000.0),
            us
        ),
        _ => format!("{} guard faults a frame", num(faults)),
    };
    if let Some(list) = by_class.get("card_only") {
        let probed: Vec<&(&(u64, u64), &Block)> = list
            .iter()
            .filter(|(_, b)| b.probe[UNTOUCHED] > 0.0)
            .collect();
        findings.push(format!(
            "**Card only, {} blocks ({}):** the CPU was not seen to write or read them; in the card's memory they would save {} MB a \
             frame refreshed up, {} MB fetched back and {}. {} of them probed untouched ({} not probed: their CPU reads are not known). \
             First: {}.",
            list.len(),
            size(list.iter().map(|(k, _)| k.1).sum()),
            num(per(sum(list, &|b| b.f(UP)))),
            num(per(sum(list, &|b| b.f(FETCHED)))),
            faults_text(per(sum(list, &|b| b.f(FAULTS)))),
            probed.len(),
            list.len() - probed.len(),
            named(list),
        ));
    }
    if let Some(list) = by_class.get("cpu_writes_card_reads") {
        findings.push(format!(
            "**CPU writes, card reads, {} blocks ({}):** an upload heap in the card's memory the title writes straight into (ReBAR) \
             would save {} MB a frame refreshed up and {}. First: {}.",
            list.len(),
            size(list.iter().map(|(k, _)| k.1).sum()),
            num(per(sum(list, &|b| b.f(UP)))),
            faults_text(per(sum(list, &|b| b.f(FAULTS)))),
            named(list),
        ));
    }
    if let Some(list) = by_class.get("card_writes_cpu_reads") {
        findings.push(format!(
            "**Card writes, CPU reads, {} blocks ({}):** the title's CPU reads what the card wrote there; read-back memory the card \
             writes would save the compare, fetch and landing of {} MB a frame fetched back ({} MB put into title memory). First: {}.",
            list.len(),
            size(list.iter().map(|(k, _)| k.1).sum()),
            num(per(sum(list, &|b| b.f(FETCHED)))),
            num(per(sum(list, &|b| b.f(BACK)))),
            named(list),
        ));
    }
    if let Some(list) = by_class.get("both") {
        findings.push(format!(
            "**Both, {} blocks ({}):** the CPU and the card both write them (or both read them): they stay shared as today, {} MB \
             a frame up, {} MB fetched back, {}; worth splitting by part where one part is the card's. First: {}.",
            list.len(),
            size(list.iter().map(|(k, _)| k.1).sum()),
            num(per(sum(list, &|b| b.f(UP)))),
            num(per(sum(list, &|b| b.f(FETCHED)))),
            faults_text(per(sum(list, &|b| b.f(FAULTS)))),
            named(list),
        ));
    }
    if p[PROBES] > 0.0 {
        let written: Vec<&Block> = blocks
            .values()
            .filter(|b| b.f(WRITES) + b.f(DECLARED) > 0.0)
            .collect();
        let probed_written = written.iter().filter(|b| b.telling() > 0.0).count();
        findings.push(format!(
            "**The probe's reach:** {probed_written} of {} blocks the card writes were probed with an answer; {:.0} % of the probes \
             were ended by our own accesses before the title could read (each such page is probed again at the next frame), so a \
             read between our refresh or landing and the next is what it can see.",
            written.len(),
            100.0 * p[OURS] / p[PROBES].max(1.0),
        ));
    }
    if !findings.is_empty() {
        let _ = writeln!(page, "\n### Findings\n");
        for f in findings {
            let _ = writeln!(page, "- {f}");
        }
    }
    page.push('\n');
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
2026-11-28T00:27:00.000001Z  INFO victory_gpu::insight::frame: insight frame: frames=50 secs=5.0 guard_faults=100.0 guard_fault_ms=6.50
2026-11-28T00:27:00.000002Z  INFO victory_gpu::census: insight memory: window frames=50 blocks=3 classes=card_only=1/1/0.500 faults=1.0 fill_mb=0.000 probes=10 armed_ms=2000 cpu_reads=1 cpu_writes=0 ours=4 guards=1 kernel=0 mapping=0 untouched=4 lost=0 rounds=6 refused=1 skipped=2 allocations=12 allocated_mb=9000 resources=4000 resources_dropped=0 held=0 dropped=0
2026-11-28T00:27:00.000003Z  INFO victory_gpu::census: insight memory: block at=0x12140000 len=0xae00000 class=cpu_writes_card_reads path=host-copy,guards frames=50/50 up_mb=8.000 cpu_mb=8.000 card_mb=0.000 fetched_mb=0.000 back_mb=0.000 declared_mb=0.000 reads=11.0 read_mb=8.000 writes=0.0 write_mb=0.000 faults=290.0 fill_mb=0.000 copy_from_mb=0.000 copy_to_mb=0.000 probes=2 armed_ms=400 cpu_reads=0 cpu_writes=0 ours=2 guards=0 kernel=0 mapping=0 untouched=0 lost=0 fault_at=0x1403c0000 name=\"buffer (committed)\" readers=\"CS_A (aa) x40|no program x3\"
2026-11-28T00:27:00.000004Z  INFO victory_gpu::census: insight memory: block at=0xae88b0000 len=0xf0000 class=card_writes_cpu_reads path=card-copy,write-combined,guards frames=50/50 up_mb=0.000 cpu_mb=0.000 card_mb=0.000 fetched_mb=0.430 back_mb=0.020 declared_mb=0.540 reads=2.0 read_mb=0.100 writes=2.0 write_mb=0.540 faults=0.0 fill_mb=0.000 copy_from_mb=0.000 copy_to_mb=0.000 probes=4 armed_ms=800 cpu_reads=1 cpu_writes=0 ours=2 guards=0 kernel=0 mapping=0 untouched=1 lost=0 read_at=game.exe+0x313fc0 name=\"buffer, unordered access (placed in a heap)\" writers=\"CS_GenerateRayBins (dd) x100\"
2026-11-28T00:27:00.000005Z  INFO victory_gpu::census: insight memory: block at=0x28803f80000 len=0x1400000 class=card_only path=card-copy,unwatched frames=50/50 up_mb=0.310 cpu_mb=0.000 card_mb=0.160 fetched_mb=0.160 back_mb=0.160 declared_mb=0.160 reads=1.0 read_mb=0.310 writes=1.0 write_mb=0.160 faults=0.0 fill_mb=0.000 copy_from_mb=0.000 copy_to_mb=0.000 probes=4 armed_ms=800 cpu_reads=0 cpu_writes=0 ours=0 guards=1 kernel=0 mapping=0 untouched=3 lost=0 used=indirect-arguments name=\"buffer, unordered access (committed)\"
2026-11-28T00:27:05.000002Z  INFO victory_gpu::census: insight memory: window frames=50 blocks=1 classes=card_only=1/1/0.500 faults=0.0 fill_mb=0.000 probes=2 armed_ms=100 cpu_reads=0 cpu_writes=0 ours=0 guards=0 kernel=0 mapping=0 untouched=2 lost=0 rounds=12 refused=1 skipped=3 allocations=12 allocated_mb=9000 resources=4100 resources_dropped=0 held=0 dropped=0
2026-11-28T00:27:05.000003Z  INFO victory_gpu::census: insight memory: block at=0x28803f80000 len=0x1400000 class=card_only path=card-copy,unwatched frames=50/50 up_mb=0.310 cpu_mb=0.000 card_mb=0.160 fetched_mb=0.160 back_mb=0.160 declared_mb=0.160 reads=1.0 read_mb=0.310 writes=1.0 write_mb=0.160 faults=0.0 fill_mb=0.000 copy_from_mb=0.000 copy_to_mb=0.000 probes=2 armed_ms=100 cpu_reads=0 cpu_writes=0 ours=0 guards=0 kernel=0 mapping=0 untouched=2 lost=0
";

    #[test]
    fn the_section_adds_the_run_up_and_tells_each_block_s_class_again() {
        let page = section(LOG);
        assert!(
            page.starts_with("## The title's memory, block by block\n"),
            "{page}"
        );
        assert!(
            page.contains("over 2 windows of 5 s (100 frames): 3 blocks"),
            "{page}"
        );
        assert!(
            page.contains("(4100 resources made, 12 allocations of 9000 MB asked"),
            "{page}"
        );
        assert!(
            page.contains("12 probes (2.1 s armed in all, 12 rounds)"),
            "{page}"
        );
        assert!(
            page.contains("3 pages were left out as the kernel's"),
            "{page}"
        );
        // Classes: the ring the CPU writes, the bins the CPU reads, the arguments the card alone uses.
        assert!(
            page.contains("| CPU writes, card reads | 1 | 174 MB | 4.0 | 0.00 | 0.00 | 145 | 0 |"),
            "{page}"
        );
        assert!(
            page.contains("| card writes, CPU reads | 1 | 960 KB |"),
            "{page}"
        );
        assert!(
            page.contains("| card only | 1 | 20 MB | 0.31 | 0.16 | 0.16 | 0.00 | 1 |"),
            "{page}"
        );
        // The blocks: first by traffic, named, with who reads and writes them.
        assert!(page.contains("| 0x12140000 | 174 MB | cpu_writes_card_reads | buffer (committed) | host-copy,guards | 4.0 |"), "{page}");
        assert!(page.contains("`CS_A (aa) x40`, `no program x3`"), "{page}");
        assert!(
            page.contains("buffer, unordered access (committed); indirect-arguments"),
            "{page}"
        );
        assert!(
            page.contains("0 read, 5 untouched, 0 ours of 6 (0.9 s armed)"),
            "{page}"
        );
        // What the probe saw read, and where.
        assert!(
            page.contains("### What the probe saw the CPU touch"),
            "{page}"
        );
        assert!(
            page.contains("| 0xae88b0000 | 960 KB | card_writes_cpu_reads |"),
            "{page}"
        );
        assert!(page.contains("| game.exe+0x313fc0 |"), "{page}");
        // Findings with what moving would save, at the run's own cost of a fault (65 us).
        assert!(page.contains("**Card only, 1 blocks (20 MB):**"), "{page}");
        assert!(
            page.contains("1 of them probed untouched (0 not probed"),
            "{page}"
        );
        assert!(page.contains("would save 4.0 MB a frame refreshed up and 145 guard faults a frame (about 9.4 ms of the title's threads at this run's 65 us a fault)"), "{page}");
        assert!(
            page.contains("**Card writes, CPU reads, 1 blocks (960 KB):**"),
            "{page}"
        );
        assert!(page.contains("**The probe's reach:** 2 of 2 blocks the card writes were probed with an answer; 33 %"), "{page}");
    }

    #[test]
    fn no_lines_no_section() {
        assert_eq!(
            section("2026-11-28 INFO insight copies: window frames=1\n"),
            ""
        );
    }
}
