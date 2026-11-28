//! The report's sections from the pipeline catalog's file of the run
//! (`pipelines-<stamp>.txt` beside the log, crates/victory-gpu/src/pipeline/catalog.rs)
//! and the log's "insight pso:" lines (crates/victory-gpu/src/pieces.rs,
//! `VICTORY_PSO_PIECES=1`): every pipeline the title asked for and what came
//! of it, and what device method 0x1c8, which we refuse, is handed.

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// The `key=value` fields of a text; a value in `"` runs to the next `"`.
fn fields(text: &str) -> BTreeMap<&str, &str> {
    super::drops::fields(text)
}

fn number(f: &BTreeMap<&str, &str>, key: &str) -> u64 {
    f.get(key).and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// The run file's `# <part>: key=value ...` lines, by part (each part's
/// lines in order).
fn totals(file: &str) -> BTreeMap<&str, Vec<&str>> {
    let mut out: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for line in file.lines().take_while(|l| l.starts_with('#') || l.is_empty()) {
        if let Some((part, rest)) = line.trim_start_matches("# ").split_once(": ") {
            out.entry(part).or_default().push(rest);
        }
    }
    out
}

/// The blocks of the programs that do not translate, from the run file.
fn failing(file: &str, most: usize) -> Vec<String> {
    let mut out = Vec::new();
    for block in file.split("\n\n") {
        let block = block.trim_start_matches('\n');
        if block.starts_with("program ") && block.contains("\n  translation: fails") && out.len() < most && !out.iter().any(|b: &String| b == block) {
            out.push(block.to_owned());
        }
    }
    out
}

/// The last `insight pso: line=pieces` of the log.
fn pso_line(log: &str) -> Option<&str> {
    log.lines().rev().find_map(|l| l.split_once("insight pso: line=pieces ").map(|(_, rest)| rest))
}

/// The sections; empty when the run has neither the file nor the lines.
pub fn section(log: &str, file: Option<&str>) -> String {
    let mut page = String::new();
    let t = file.map(totals).unwrap_or_default();
    let first = |part: &str| t.get(part).and_then(|l| l.first()).map(|l| fields(l)).unwrap_or_default();
    if file.is_some() {
        let now = first("this_run");
        let all = first("catalog");
        let _ = writeln!(page, "## The title's pipelines (catalog)\n");
        let _ = writeln!(
            page,
            "Every pipeline the title asked for (`VICTORY_PIPELINE_CATALOG`, on by default), from `pipelines-<stamp>.txt` beside the log; the whole list is `pipeline-manifest.txt` in the cache folder.\n"
        );
        let _ = writeln!(page, "| | asked | made | refused | failed | not drawn | new |");
        let _ = writeln!(page, "|---|---|---|---|---|---|---|");
        let row = |f: &BTreeMap<&str, &str>, key: &str| {
            format!(
                "| {} | {} | {} | {} | {} | {} |",
                number(f, key),
                number(f, "made"),
                number(f, "refused"),
                number(f, "failed"),
                number(f, "not_drawn"),
                f.get("new").copied().unwrap_or("-")
            )
        };
        let _ = writeln!(page, "| this run {}", row(&now, "asked"));
        let _ = writeln!(page, "| all {} runs {}\n", number(&all, "runs"), row(&all, "pipelines"));
        let _ = writeln!(
            page,
            "This run: {} creations, {} draws and dispatches counted, {} programs met for the first time; {} programs known in all.\n",
            number(&now, "creations"),
            number(&now, "draws"),
            number(&now, "new_programs"),
            number(&all, "programs")
        );
        if let Some(m) = t.get("methods").and_then(|l| l.first()) {
            let _ = writeln!(page, "By device method (asked/new this run): {}\n", m.trim_end_matches(" (asked/new this run)"));
        }
        let used = t.get("most_drawn").cloned().unwrap_or_default();
        if !used.is_empty() {
            let _ = writeln!(page, "| most drawn | draws | method |\n|---|---|---|");
            for l in used {
                let f = fields(l);
                let _ = writeln!(page, "| {} | {} | {} |", f.get("programs").copied().unwrap_or("?"), number(&f, "draws"), f.get("method").copied().unwrap_or("?"));
            }
            page.push('\n');
        }
        let blocks = failing(file.unwrap_or(""), 12);
        let untranslated = number(&first("untranslated"), "programs");
        if untranslated > 0 {
            let _ = writeln!(
                page,
                "**Programs that do not translate** ({untranslated}): what each wants, from the catalog (the replacements to write).\n"
            );
            if !blocks.is_empty() {
                let _ = writeln!(page, "```text\n{}\n```\n", blocks.join("\n\n"));
            }
        }
    }
    let pieces = first("pieces");
    let shapes = t.get("shape").cloned().unwrap_or_default();
    let pso = pso_line(log).map(fields);
    if pieces.is_empty() && pso.is_none() {
        return page;
    }
    let _ = writeln!(page, "## Pipelines from precompiled pieces (device method 0x1c8)\n");
    let _ = writeln!(
        page,
        "Each description is our root signature and eight pairs of an address and a size: registers, pipeline metadata, then code and metadata of up to three stages (`a`, `b`, `c`; the code at 256-byte aligned addresses). We refuse them all: the title goes without those pipelines.\n"
    );
    if !pieces.is_empty() {
        let _ = writeln!(
            page,
            "- This run: {} refused descriptions, {} code pieces; by the code's hash, {} descriptions have every code piece among the programs we know ({} programs by code), {} some, {} none.",
            number(&pieces, "refused"),
            number(&pieces, "code_pieces"),
            number(&pieces, "matched_all"),
            number(&pieces, "programs_by_code"),
            number(&pieces, "matched_some"),
            number(&pieces, "matched_none")
        );
    }
    if !shapes.is_empty() {
        let _ = writeln!(page, "\n| kind (method:stages/registers) | descriptions | calls | with known code |\n|---|---|---|---|");
        for l in &shapes {
            let f = fields(l);
            let _ = writeln!(
                page,
                "| {} | {} | {} | {} |",
                f.get("kind").copied().unwrap_or("?"),
                number(&f, "descriptions"),
                number(&f, "calls"),
                number(&f, "with_known_code")
            );
        }
        page.push('\n');
    }
    if let Some(p) = &pso {
        let _ = writeln!(
            page,
            "- Measured (`VICTORY_PSO_PIECES=1`): {} calls, {} distinct, {} code pieces; found among {} programs of {} containers by their whole code {}, by the code their metadata counts {}, by the first 64 bytes {}.",
            number(p, "calls"),
            number(p, "distinct"),
            number(p, "code_pieces"),
            number(p, "programs_known"),
            number(p, "containers_looked_at"),
            number(p, "matched_whole"),
            number(p, "matched_counted"),
            number(p, "matched_head")
        );
        let _ = writeln!(
            page,
            "- After a refusal, the same thread's next pipeline call: another refusal {} times, a creation {} (by method: {}; within 1/10/100 ms/later: {}). Creations by other methods while refusals came: {}, after: {}. Draws without a pipeline: {}.",
            number(p, "next_refusal"),
            p.get("next_creation").copied().unwrap_or("-").split(',').filter_map(|m| m.split_once('=')).map(|(_, n)| n.parse::<u64>().unwrap_or(0)).sum::<u64>(),
            p.get("next_creation").copied().unwrap_or("-"),
            p.get("next_within").copied().unwrap_or("-"),
            number(p, "beside"),
            number(p, "after"),
            number(p, "without_pipeline")
        );
        let _ = writeln!(
            page,
            "- What the pieces are: metadata heads {}; record tags {}; as `FSPX` programs: {}; words past the pairs non-zero: {}; {} descriptions written to `pso-pieces` in the cache folder.\n",
            p.get("meta_heads").copied().unwrap_or("-"),
            p.get("record_tags").copied().unwrap_or("-"),
            p.get("fspx").copied().unwrap_or("-"),
            p.get("words_past_pairs").copied().unwrap_or("-"),
            number(p, "dumped")
        );
    }
    let _ = writeln!(page, "**Finding:** {}\n", finding(&pieces, pso.as_ref()));
    page
}

/// Whether implementing 0x1c8 by the programs we know would give the title
/// pipelines it now goes without.
fn finding(pieces: &BTreeMap<&str, &str>, pso: Option<&BTreeMap<&str, &str>>) -> String {
    let all = number(pieces, "matched_all");
    let some = number(pieces, "matched_some");
    let refused = number(pieces, "refused");
    let matched = pso.map_or(0, |p| number(p, "matched_whole") + number(p, "matched_counted") + number(p, "matched_head"));
    if all > 0 {
        format!(
            "{all} of {refused} refused descriptions have all their code among programs the title also gave us in containers: those could be made from the containers (`VICTORY_PSO_PIECES_MAKE`), with the state read from their registers piece, which is not decoded yet. Build that mapping next, for these first."
        )
    } else if some > 0 || matched > 0 {
        format!(
            "Some code pieces ({some} descriptions in part) are programs we know, none whole: a mapping would make no complete pipeline yet; decode the registers and metadata pieces (the `pso-pieces` files) before building one."
        )
    } else if refused > 0 || pso.is_some() {
        "None of the pieces' code is a program the title gave us in a container: they are compiled apart, so implementing 0x1c8 means translating the pieces themselves (code and metadata of each stage, the state from the hardware registers), not mapping them to pipelines we make. Worth it only if passes the title runs are missing for want of them: look for draws of pipelines we never had (the drops section) before building it.".to_owned()
    } else {
        "No refused descriptions this run.".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# VIctory pipelines of run 2026-11-28-10-00-00: run 2 of the catalog in C:\\cache\n\
# this_run: asked=30 creations=40 draws=900 made=3 refused=25 failed=1 not_drawn=1 new=20 new_programs=4\n\
# catalog: pipelines=50 programs=9 runs=2 made=5 refused=40 failed=1 not_drawn=4\n\
# methods: 0x1c8=25/20 0x2b0=5/0 (asked/new this run)\n\
# pieces: refused=25 code_pieces=50 matched_all=0 matched_some=0 matched_none=25 programs_by_code=7\n\
# shape: kind=0x1c8:shape=ab/184 descriptions=20 calls=21 with_known_code=0\n\
# untranslated: programs=1\n\
# most_drawn: id=01 draws=800 method=0x2b0 programs=\"VS_A (1) | PS_B (2)\"\n\
\n\
## Pipelines first asked for in this run (20)\n\
\n\
program 369cbe906ea72764  compute  CS_Visibility_7226f52c\n  translation: fails: unknown instruction\n  native Cs wave32\n\n";

    #[test]
    fn the_sections_read_the_run_file_and_the_lines() {
        let log = "2026-11-28T00:00:05Z INFO victory_gpu::pieces: insight pso: line=pieces calls=25 distinct=25 unreadable=0 code_pieces=50 matched_whole=0 matched_counted=0 matched_head=0 programs_known=900 containers_looked_at=400 next_refusal=24 next_creation=0x2b0=1 next_within=[1,0,0,0] beside=3 after=9 without_pipeline=0 dumped=25 meta_heads=0x403=50 record_tags=0x41=90 words_past_pairs=[0,0,0,0,0,0,0] fspx=\"not FSPX: x=50\" shapes=\"0x1c8:ab/184=25\" named=\"\"\n";
        let page = section(log, Some(FILE));
        assert!(page.contains("## The title's pipelines (catalog)"), "{page}");
        assert!(page.contains("| this run | 30 | 3 | 25 | 1 | 1 | 20 |"), "{page}");
        assert!(page.contains("| VS_A (1) | PS_B (2) | 800 | 0x2b0 |"), "{page}");
        assert!(page.contains("CS_Visibility_7226f52c"), "{page}");
        assert!(page.contains("## Pipelines from precompiled pieces (device method 0x1c8)"), "{page}");
        assert!(page.contains("| 0x1c8:shape=ab/184 | 20 | 21 | 0 |"), "{page}");
        assert!(page.contains("another refusal 24 times, a creation 1"), "{page}");
        assert!(page.contains("None of the pieces' code is a program"), "{page}");
        assert!(section("no such lines", None).is_empty());
    }

    #[test]
    fn a_whole_match_says_what_to_build() {
        let p = fields("refused=10 matched_all=4 matched_some=1");
        assert!(finding(&p, None).starts_with("4 of 10 refused descriptions"));
    }
}
