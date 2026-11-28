//! The report's section from the log's "insight copies:" lines
//! (crates/victory-gpu/src/insight/copies.rs): which of the title's buffers
//! the submitting thread's copies are for. Refreshed up from title memory,
//! sent on to copies in the card's memory, copied back, and whether the
//! title's CPU wrote what came back before the card wrote it again (its
//! reads are not seen). Every 5 s the log has a summary line and the ranges
//! of three top lists; here they are added up over the run, each line's
//! per-frame figures weighed by its window's frames.

use std::collections::HashMap;
use std::fmt::Write as _;

/// The per-frame figures both kinds of line carry, in this order.
const FIGURES: [&str; 17] = [
    "up_mb",
    "up_ms",
    "refreshes",
    "empty",
    "known",
    "card_mb",
    "card_ranges",
    "fetched_mb",
    "back_mb",
    "land_ms",
    "pieces",
    "noted_mb",
    "again_mb",
    "same_mb",
    "changed_mb",
    "declared_mb",
    "declarations",
];
const UP: usize = 0;
const UP_MS: usize = 1;
const REFRESHES: usize = 2;
const EMPTY: usize = 3;
const KNOWN: usize = 4;
const CARD: usize = 5;
const FETCHED: usize = 7;
const BACK: usize = 8;
const LAND_MS: usize = 9;
const AGAIN: usize = 12;
const SAME: usize = 13;
const CHANGED: usize = 14;
const DECLARED: usize = 15;

/// The summary lines' figures of no range.
const EXTRA: [&str; 4] = ["fills", "fill_mb", "title_copies", "title_copy_mb"];

/// How many ranges a table shows.
const SHOWN: usize = 10;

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

/// What the run's lines say of one range, its figures added up (a figure a
/// frame times its window's frames).
#[derive(Default)]
struct Range {
    kind: String,
    figures: [f64; FIGURES.len()],
    /// Frames it was touched in, of the frames of the windows that name it.
    touched: f64,
    frames: f64,
    writer: Option<String>,
}

/// The run's summary lines, added up the same way.
#[derive(Default)]
struct Run {
    windows: usize,
    frames: f64,
    figures: [f64; FIGURES.len()],
    extra: [f64; EXTRA.len()],
    /// The window with the most MB up and back a frame: those two.
    busiest: Option<(f64, f64)>,
}

/// The title's memory regions the log names as asked for write-combined
/// (`title memory asked for as protection 0x2404, ... last 0x948a00000+0x4fd00000`:
/// the console's 0x400 bit). The log names the 1st, 2nd, 4th.. of each kind.
fn write_combined(log: &str) -> Vec<(u64, u64)> {
    log.lines()
        .filter_map(|line| {
            let rest = &line[line.find("title memory asked for as protection ")? + 37..];
            let protect = hex(rest.split(',').next()?.trim())?;
            let last = &rest[rest.rfind(" last ")? + 6..];
            let (at, len) = last.trim().split_once('+')?;
            let (at, len) = (hex(at)?, hex(len)?);
            (protect & 0x400 != 0).then_some((at, at + len))
        })
        .collect()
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

/// The share of what came back that no CPU write was seen in (landed in
/// again before any refresh took it, or taken with the title's bytes as
/// landed), against the share the title's CPU changed; `None` when neither
/// was seen.
fn untouched(f: &[f64; FIGURES.len()]) -> Option<(f64, f64)> {
    let all = f[AGAIN] + f[SAME] + f[CHANGED];
    (all > 0.0).then(|| ((f[AGAIN] + f[SAME]) / all, f[CHANGED] / all))
}

/// A markdown section ending in a blank line, or nothing when the log has no such lines.
pub fn section(log: &str) -> String {
    let mut run = Run::default();
    let mut ranges: HashMap<(u64, u64), Range> = HashMap::new();
    for line in log.lines() {
        let Some((_, text)) = line.split_once("insight copies: ") else {
            continue;
        };
        let fields = fields(text);
        let get = |key: &str| fields.iter().find(|f| f.0 == key).map(|f| f.1);
        let number = |key: &str| get(key).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        if text.starts_with("window ") {
            let frames = number("frames");
            run.windows += 1;
            run.frames += frames;
            for (i, key) in FIGURES.iter().enumerate() {
                run.figures[i] += number(key) * frames;
            }
            for (i, key) in EXTRA.iter().enumerate() {
                run.extra[i] += number(key) * frames;
            }
            let (up, back) = (number("up_mb"), number("fetched_mb"));
            if run.busiest.is_none_or(|(u, b)| up + back > u + b) {
                run.busiest = Some((up, back));
            }
        } else if text.starts_with("range ") {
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
            let range = ranges.entry((at, len)).or_default();
            for (i, key) in FIGURES.iter().enumerate() {
                range.figures[i] += number(key) * frames;
            }
            range.touched += touched;
            range.frames += frames;
            if let Some(kind) = get("kind")
                && !range.kind.contains(kind)
            {
                range.kind = kind.to_owned();
            }
            if let Some(writer) = get("writer") {
                range.writer = Some(writer.to_owned());
            }
        }
    }
    if run.windows == 0 && ranges.is_empty() {
        return String::new();
    }
    let wc = write_combined(log);
    let frames = run.frames.max(1.0);
    let per = |v: f64| v / frames;
    let all = |i: usize| run.figures[i].max(1e-9);
    let kind = |&(at, len): &(u64, u64), range: &Range| {
        let mut kind = range.kind.clone();
        if wc.iter().any(|&(from, to)| from <= at && at + len <= to) {
            kind.push_str(", write-combined");
        }
        kind
    };
    let by = |i: usize| {
        let mut list: Vec<(&(u64, u64), &Range)> =
            ranges.iter().filter(|(_, r)| r.figures[i] > 0.0).collect();
        list.sort_by(|a, b| b.1.figures[i].total_cmp(&a.1.figures[i]).then(a.0.cmp(b.0)));
        list
    };
    let up = by(UP);
    let back = by(FETCHED);
    let mut noop: Vec<(&(u64, u64), &Range)> = ranges
        .iter()
        .filter(|(_, r)| r.figures[KNOWN] + r.figures[EMPTY] > 0.0)
        .collect();
    noop.sort_by(|a, b| {
        (b.1.figures[KNOWN] + b.1.figures[EMPTY])
            .total_cmp(&(a.1.figures[KNOWN] + a.1.figures[EMPTY]))
            .then(a.0.cmp(b.0))
    });
    let held = |list: &[(&(u64, u64), &Range)], i: usize| {
        list.iter().take(SHOWN).map(|r| r.1.figures[i]).sum::<f64>() / all(i)
    };
    let touched = |r: &Range| {
        if r.frames > 0.0 {
            format!("{:.0} %", 100.0 * r.touched / r.frames)
        } else {
            "-".to_owned()
        }
    };
    let writer = |r: &Range| {
        r.writer
            .as_deref()
            .map_or("-".to_owned(), |w| format!("`{w}`"))
    };
    let f = &run.figures;

    let mut page = String::new();
    let _ = writeln!(page, "## Where the copies go\n");
    let _ = writeln!(
        page,
        "Per frame, over {} windows of 5 s ({:.0} frames): **{} MB refreshed up** from title memory into host copies in {} refreshes \
         ({} ms on all threads; {} of them known to copy nothing, {} asked and copied nothing), {} MB sent on to copies in the card's \
         memory, **{} MB copied back** ({} MB fetched from the card or compared, {} ms on the landing threads), and {} MB of fills \
         of the lists' upload memory in {} fills (constants and other small reads, not by range) and {} MB of the title's own buffer \
         copies.{} The {SHOWN} ranges first by MB up hold {:.0} % of it, the {SHOWN} first by MB back {:.0} % of that.\n",
        run.windows,
        run.frames,
        num(per(f[UP])),
        num(per(f[REFRESHES])),
        num(per(f[UP_MS])),
        num(per(f[KNOWN])),
        num(per(f[EMPTY])),
        num(per(f[CARD])),
        num(per(f[BACK])),
        num(per(f[FETCHED])),
        num(per(f[LAND_MS])),
        num(per(run.extra[1])),
        num(per(run.extra[0])),
        num(per(run.extra[3])),
        run.busiest.map_or(String::new(), |(u, b)| format!(
            " In the busiest window {} MB up and {} MB fetched back a frame.",
            num(u),
            num(b)
        )),
        100.0 * held(&up, UP),
        100.0 * held(&back, FETCHED),
    );
    if let Some((none, cpu)) = untouched(f) {
        let _ = writeln!(
            page,
            "Of what came back, as far as the title's CPU writes are seen (its reads are not): {:.0} % was written again by the card \
             with no CPU write in between ({} MB a frame landed in again before any refresh took it, {} MB taken by a refresh as \
             landed), {:.0} % ({} MB a frame) the title's CPU had changed.\n",
            100.0 * none,
            num(per(f[AGAIN])),
            num(per(f[SAME])),
            100.0 * cpu,
            num(per(f[CHANGED])),
        );
    }

    let _ = writeln!(page, "### By MB refreshed up\n");
    let _ = writeln!(
        page,
        "| range | size | kind | frames | up MB | refresh ms | refreshes | no-op | to the card MB | back MB |"
    );
    let _ = writeln!(page, "|---|---|---|---|---|---|---|---|---|---|");
    for (key, r) in up.iter().take(SHOWN) {
        let g = &r.figures;
        let _ = writeln!(
            page,
            "| {:#x} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            key.0,
            size(key.1),
            kind(key, r),
            touched(r),
            num(per(g[UP])),
            num(per(g[UP_MS])),
            num(per(g[REFRESHES])),
            num(per(g[KNOWN] + g[EMPTY])),
            num(per(g[CARD])),
            num(per(g[BACK])),
        );
    }
    let _ = writeln!(page, "\n### By MB copied back\n");
    let _ = writeln!(
        page,
        "| range | size | kind | frames | fetched MB | back MB | landing ms | no CPU write seen | CPU wrote | declared written MB | last writer |"
    );
    let _ = writeln!(page, "|---|---|---|---|---|---|---|---|---|---|---|");
    for (key, r) in back.iter().take(SHOWN) {
        let g = &r.figures;
        let (none, cpu) = untouched(g).map_or(("-".to_owned(), "-".to_owned()), |(n, c)| {
            (format!("{:.0} %", 100.0 * n), format!("{:.0} %", 100.0 * c))
        });
        let _ = writeln!(
            page,
            "| {:#x} | {} | {} | {} | {} | {} | {} | {none} | {cpu} | {} | {} |",
            key.0,
            size(key.1),
            kind(key, r),
            touched(r),
            num(per(g[FETCHED])),
            num(per(g[BACK])),
            num(per(g[LAND_MS])),
            num(per(g[DECLARED])),
            writer(r),
        );
    }
    let _ = writeln!(page, "\n### By refreshes that copied nothing\n");
    let _ = writeln!(
        page,
        "| range | size | kind | known to copy nothing | asked, copied nothing | refreshes | up MB |"
    );
    let _ = writeln!(page, "|---|---|---|---|---|---|---|");
    for (key, r) in noop.iter().take(SHOWN) {
        let g = &r.figures;
        let _ = writeln!(
            page,
            "| {:#x} | {} | {} | {} | {} | {} | {} |",
            key.0,
            size(key.1),
            kind(key, r),
            num(per(g[KNOWN])),
            num(per(g[EMPTY])),
            num(per(g[REFRESHES])),
            num(per(g[UP])),
        );
    }
    let _ = writeln!(
        page,
        "\nAll figures are a frame of the run's windows; \"frames\": of the frames of the windows that name the range, those it was touched in.\n"
    );

    let mut findings: Vec<String> = Vec::new();
    // Where the copy-back is, and whether the CPU wrote any of it.
    let mut most = Vec::new();
    let mut sum = 0.0;
    for (key, r) in back.iter().take(5) {
        most.push((*key, *r));
        sum += r.figures[FETCHED];
        if sum >= 0.6 * all(FETCHED) {
            break;
        }
    }
    if !most.is_empty() && f[FETCHED] > 0.0 {
        let named: Vec<String> = most
            .iter()
            .map(|(key, r)| format!("{:#x} ({}, {})", key.0, size(key.1), kind(key, r)))
            .collect();
        let quiet: Vec<(&(u64, u64), &Range)> = most
            .iter()
            .copied()
            .filter(|(_, r)| untouched(&r.figures).is_some_and(|(_, cpu)| cpu < 0.02))
            .collect();
        let mut text = format!(
            "**The copy-back is in {} range{}:** {} {} {:.0} % of what came back ({} of {} MB a frame fetched or compared).",
            most.len(),
            if most.len() == 1 { "" } else { "s" },
            named.join(", "),
            if most.len() == 1 { "holds" } else { "hold" },
            100.0 * sum / all(FETCHED),
            num(per(sum)),
            num(per(f[FETCHED])),
        );
        if quiet.is_empty() {
            text.push_str(" The title's CPU wrote into them between the card's writes (or no refresh took their landed pages): look at what it writes there before leaving any on the card.");
        } else {
            let wc_quiet = quiet
                .iter()
                .filter(|&&(key, r)| kind(key, r).contains("write-combined"))
                .count();
            let _ = write!(
                text,
                " Of {} the card wrote again what came back with no CPU write seen in between (reads are not seen): candidate{} for leaving \
                 what shaders write on the card{}.",
                quiet.iter().map(|(key, _)| format!("{:#x}", key.0)).collect::<Vec<_>>().join(", "),
                if quiet.len() == 1 { "" } else { "s" },
                match (wc_quiet, quiet.len()) {
                    (0, _) => String::new(),
                    (1, 1) => " (write-combined, which the title's CPU does not read on the console: VICTORY_WC_NO_BACK covers it)".to_owned(),
                    (n, _) => format!(
                        " ({n} of them write-combined, which the title's CPU does not read on the console: VICTORY_WC_NO_BACK covers those)"
                    ),
                }
            );
        }
        findings.push(text);
    }
    // Refreshes that copy nothing, by range.
    let noops = f[KNOWN] + f[EMPTY];
    if let Some((key, r)) = noop.first()
        && noops > 0.0
    {
        let three: f64 = noop
            .iter()
            .take(3)
            .map(|(_, r)| r.figures[KNOWN] + r.figures[EMPTY])
            .sum();
        findings.push(format!(
            "**Refreshes that copy nothing:** {} a frame of {} refreshes; {:.0} % of them are of the 3 ranges first in their table, \
             {:#x} ({}, {}) alone {} a frame. Each is a look on the submitting thread (the split line's refreshes): these are \
             the ranges to ask for once a submission.",
            num(per(noops)),
            num(per(f[REFRESHES] + f[KNOWN])),
            100.0 * three / noops,
            key.0,
            size(key.1),
            kind(key, r),
            num(per(r.figures[KNOWN] + r.figures[EMPTY])),
        ));
    }
    // What goes up most, and whether it comes back too.
    if let Some((key, r)) = up.first()
        && f[UP] > 0.0
    {
        let g = &r.figures;
        let mut text = format!(
            "**Refreshed up most:** {:#x} ({}, {}) with {} MB a frame, {:.0} % of all that went up, in {} ms a frame on all threads.",
            key.0,
            size(key.1),
            kind(key, r),
            num(per(g[UP])),
            100.0 * g[UP] / all(UP),
            num(per(g[UP_MS])),
        );
        if g[FETCHED] > 0.0 {
            let _ = write!(
                text,
                " Shaders write it too ({} MB a frame came back{}): what goes up may be what came back, which the card holds already.",
                num(per(g[BACK])),
                r.writer
                    .as_deref()
                    .map_or(String::new(), |w| format!(", last written by `{w}`")),
            );
        }
        findings.push(text);
    }
    let _ = writeln!(page, "Findings:\n");
    for finding in findings.iter().take(3) {
        let _ = writeln!(page, "- {finding}");
    }
    page.push('\n');
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = r#"2026-11-28T00:25:10.000000Z  INFO victory_hle::modules::xmem: title memory asked for as protection 0x2404, kind 0x203000, flags 0x283: 1 times, 1277 MB, last 0x948a00000+0x4fd00000
2026-11-28T00:25:10.000000Z  INFO victory_hle::modules::xmem: title memory asked for as protection 0x22004, kind 0x203000, flags 0x183: 1 times, 1162 MB, last 0x900000000+0x48a00000
2026-11-28T00:28:30.000000Z  INFO victory_gpu::insight::copies: insight copies: window frames=50 ranges=300 up_mb=100.000 up_ms=40.000 refreshes=1000.0 empty=100.0 known=5000.0 card_mb=60.000 card_ranges=12000.0 fetched_mb=70.000 back_mb=50.000 land_ms=55.000 pieces=1200.0 noted_mb=60.000 again_mb=20.000 same_mb=30.000 changed_mb=1.000 declared_mb=500.000 declarations=4000.0 fills=10000.0 fill_mb=5.000 title_copies=8.0 title_copy_mb=0.300 top10_up=0.800 top10_back=0.950 events=40000 held=0 dropped=0
2026-11-28T00:28:30.000100Z  INFO victory_gpu::insight::copies: insight copies: range at=0x950000000 len=0x4000000 kind=buffer,card top=up:1,back:1 frames=50/50 up_mb=40.000 up_ms=10.000 refreshes=50.0 empty=1.0 known=10.0 card_mb=30.000 card_ranges=900.0 fetched_mb=30.000 back_mb=35.000 land_ms=30.000 pieces=700.0 noted_mb=40.000 again_mb=15.000 same_mb=25.000 changed_mb=0.100 declared_mb=300.000 declarations=900.0 writer="alphaResolve:CS_AlphTransmissionPrefilterMip_610a2fad (0123456789abcdef)"
2026-11-28T00:28:30.000200Z  INFO victory_gpu::insight::copies: insight copies: range at=0x910000000 len=0x1000000 kind=buffer,card top=up:2,back:2 frames=40/50 up_mb=20.000 up_ms=5.000 refreshes=20.0 empty=0.0 known=0.0 card_mb=10.000 card_ranges=90.0 fetched_mb=20.000 back_mb=10.000 land_ms=20.000 pieces=300.0 noted_mb=10.000 again_mb=1.000 same_mb=1.000 changed_mb=8.000 declared_mb=100.000 declarations=90.0
2026-11-28T00:28:30.000300Z  INFO victory_gpu::insight::copies: insight copies: range at=0x200000000 len=0x10000 kind=window top=noop:1 frames=50/50 up_mb=0.000 up_ms=0.500 refreshes=0.0 empty=0.0 known=4000.0 card_mb=0.000 card_ranges=0.0 fetched_mb=0.000 back_mb=0.000 land_ms=0.000 pieces=0.0 noted_mb=0.000 again_mb=0.000 same_mb=0.000 changed_mb=0.000 declared_mb=0.000 declarations=0.0
2026-11-28T00:28:35.000000Z  INFO victory_gpu::insight::copies: insight copies: window frames=50 ranges=300 up_mb=100.000 up_ms=40.000 refreshes=1000.0 empty=100.0 known=5000.0 card_mb=60.000 card_ranges=12000.0 fetched_mb=70.000 back_mb=50.000 land_ms=55.000 pieces=1200.0 noted_mb=60.000 again_mb=20.000 same_mb=30.000 changed_mb=1.000 declared_mb=500.000 declarations=4000.0 fills=10000.0 fill_mb=5.000 title_copies=8.0 title_copy_mb=0.300 top10_up=0.800 top10_back=0.950 events=40000 held=0 dropped=0
2026-11-28T00:28:35.000100Z  INFO victory_gpu::insight::copies: insight copies: range at=0x950000000 len=0x4000000 kind=buffer,card top=up:1,back:1 frames=50/50 up_mb=40.000 up_ms=10.000 refreshes=50.0 empty=1.0 known=10.0 card_mb=30.000 card_ranges=900.0 fetched_mb=30.000 back_mb=35.000 land_ms=30.000 pieces=700.0 noted_mb=40.000 again_mb=15.000 same_mb=25.000 changed_mb=0.100 declared_mb=300.000 declarations=900.0
"#;

    #[test]
    fn fields_are_read_with_quoted_values() {
        let f = fields(r#"range at=0x10 kind=buffer,card writer="a:CS_b_1 (00ff)" frames=3/4"#);
        assert_eq!(
            f,
            [
                ("at", "0x10"),
                ("kind", "buffer,card"),
                ("writer", "a:CS_b_1 (00ff)"),
                ("frames", "3/4")
            ]
        );
        assert_eq!(write_combined(LOG), [(0x9_48a0_0000, 0x9_9870_0000)]);
    }

    #[test]
    fn the_section_adds_the_windows_up_and_names_the_ranges() {
        let page = section(LOG);
        assert!(page.starts_with("## Where the copies go\n"), "{page}");
        // Two windows of 50 frames: the run's figures a frame are the windows'.
        assert!(
            page.contains("over 2 windows of 5 s (100 frames): **100 MB refreshed up**"),
            "{page}"
        );
        assert!(
            page.contains("**50.0 MB copied back** (70.0 MB fetched"),
            "{page}"
        );
        // Of the 10 GB up the two ranges named hold 5, of the 7 GB back 4.
        assert!(
            page.contains("first by MB up hold 50 % of it, the 10 first by MB back 57 % of that"),
            "{page}"
        );
        // 0x950000000 lies in the write-combined region, 0x910000000 not.
        assert!(
            page.contains("| 0x950000000 | 64 MB | buffer,card, write-combined | 100 % | 40.0 | 10.0 | 50.0 | 11.0 | 30.0 | 35.0 |"),
            "{page}"
        );
        assert!(
            page.contains("| 0x910000000 | 16 MB | buffer,card | 80 % | 10.0 |"),
            "{page}"
        );
        // No CPU write was seen in what came back of the first; the second's
        // CPU wrote 80 % of its landed pages.
        let writer = "`alphaResolve:CS_AlphTransmissionPrefilterMip_610a2fad (0123456789abcdef)`";
        assert!(
            page.contains(&format!(
                "| 30.0 | 35.0 | 30.0 | 100 % | 0 % | 300 | {writer} |"
            )),
            "{page}"
        );
        assert!(page.contains("| 20 % | 80 % | 50.0 | - |"), "{page}");
        assert!(
            page.contains("| 0x200000000 | 64 KB | window | 2000 | 0.00 | 0.00 | 0.00 |"),
            "{page}"
        );
        // The findings: the copy-back's ranges and the candidate among them,
        // the no-op refreshes, the range refreshed up most.
        assert!(
            page.contains(
                "**The copy-back is in 2 ranges:** 0x950000000 (64 MB, buffer,card, write-combined), 0x910000000 (16 MB, buffer,card) \
                 hold 57 %"
            ),
            "{page}"
        );
        assert!(
            page.contains("Of 0x950000000 the card wrote again"),
            "{page}"
        );
        assert!(page.contains("(write-combined, which the title's CPU does not read on the console: VICTORY_WC_NO_BACK covers it)"), "{page}");
        assert!(
            page.contains("**Refreshes that copy nothing:** 5100 a frame of 6000 refreshes; 39 %"),
            "{page}"
        );
        assert!(
            page.contains("**Refreshed up most:** 0x950000000 (64 MB, buffer,card, write-combined) with 40.0 MB a frame, 40 %"),
            "{page}"
        );
        assert!(page.ends_with("\n\n"), "{page}");
    }

    #[test]
    fn an_old_log_has_no_section() {
        assert_eq!(
            section("2026-11-28T00:28:30.000000Z  INFO victory_gpu::host: 12.4 fps, 80.6 ms/frame"),
            ""
        );
    }
}
