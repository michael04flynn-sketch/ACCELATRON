//! The report's section from the log's "insight textures:" lines
//! (crates/victory-gpu/src/insight/textures.rs): textures drawn before they
//! were there (stand-ins), by the passes that drew them, the title's bakes
//! that sampled one, the textures uploaded again and again (flicker), and
//! the queue of textures picked by index with what limited the pass over
//! it. Every 5 s the log has a window line, then the top passes, textures,
//! bakes and addresses of those 5 s, then the queue's line; here they are
//! summed over the run.

use std::collections::HashMap;
use std::fmt::Write as _;

/// The `key=value` fields of a line (values in quotes may hold spaces).
fn fields(text: &str) -> HashMap<&str, &str> {
    let mut out = HashMap::new();
    let mut rest = text.trim_start();
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim();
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
        // (A key is the last word before its `=`.)
        let key = key.rsplit(' ').next().unwrap_or(key);
        out.insert(key, value);
        rest = next.trim_start();
    }
    out
}

/// The insight textures lines of a log: their kind (window, pass, texture,
/// bake, reupload, queue) and fields.
fn lines(log: &str) -> Vec<(&str, HashMap<&str, &str>)> {
    const MARK: &str = "insight textures: ";
    log.lines()
        .filter_map(|line| {
            let text = &line[line.find(MARK)? + MARK.len()..];
            let (kind, rest) = text.split_once(' ').unwrap_or((text, ""));
            Some((kind, fields(rest)))
        })
        .collect()
}

fn num(f: &HashMap<&str, &str>, key: &str) -> f64 {
    f.get(key).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0)
}

fn text<'a>(f: &HashMap<&'a str, &'a str>, key: &str) -> &'a str {
    f.get(key).copied().unwrap_or("")
}

#[derive(Default)]
struct Pass {
    /// Frames of the windows it was listed in.
    frames: f64,
    /// Summed over its windows: estimated draws a frame times the window's
    /// frames (for the run's mean).
    draws: f64,
    missing: f64,
    textures: f64,
    null: f64,
    older: f64,
    past_heap: f64,
    tabled_missing: f64,
    bakes: f64,
}

#[derive(Default)]
struct Texture {
    slot: String,
    bytes: f64,
    shape: String,
    shown: String,
    /// Windows by the reason given, and the longest wait.
    why: HashMap<String, f64>,
    waited: f64,
    draws: f64,
    first_pass: String,
}

#[derive(Default)]
struct Reupload {
    bytes: f64,
    times: f64,
    frames: f64,
    gap_min: f64,
    /// Mean gap times the uploads, summed.
    gaps: f64,
    found_by: String,
    writer: String,
    drawn_by: String,
}

#[derive(Default)]
struct Queue {
    windows: f64,
    slots: f64,
    due: f64,
    memory: f64,
    backlog: f64,
    backlog_mb: f64,
    oldest: f64,
    held: f64,
    uploaded_mb: f64,
    /// Runs of the pass by what ended them.
    ended: HashMap<String, f64>,
    run_ms: f64,
    stage_ms: String,
    stage_mb: String,
    /// `VICTORY_TEXSPK_PASS_MS` as the line gave it (unset: 8; older
    /// lines: empty).
    frame_ms: String,
}

/// The view map's lines (`insight textures: viewmap`, one with each frame
/// line, crates/victory-gpu/src/descriptor/host.rs `view_map_line`): the
/// last one's counts since the start, and the per-frame ones' means.
#[derive(Default)]
struct ViewMap {
    lines: f64,
    on: bool,
    in_place: f64,
    title: f64,
    page: f64,
    pool_pages: f64,
    given: f64,
    /// Of them, by what asked: the title's writes, draws, the pass over
    /// textures picked by index.
    given_by: [f64; 3],
    refused_pages: f64,
    unmade: f64,
    made: f64,
    tables_in_place: f64,
    tables_afresh: f64,
    dynamic: f64,
    dynamic_most: f64,
    refused_tables: f64,
}

#[derive(Default)]
struct Run {
    view_map: ViewMap,
    windows: f64,
    frames: f64,
    looked: f64,
    scanned: f64,
    draws_missing: f64,
    shown: f64,
    null: f64,
    older: f64,
    past_heap: f64,
    tabled: f64,
    tabled_missing: f64,
    bakes: f64,
    bakes_missing: f64,
    sample_every: f64,
    passes: HashMap<String, Pass>,
    /// By address (and slot).
    textures: HashMap<String, Texture>,
    bakes_listed: Vec<String>,
    reuploads: HashMap<String, Reupload>,
    queue: Queue,
    /// The last writers line: counts since the start, and the slots waiting
    /// then.
    writers: Option<Writers>,
}

/// Textures the host renders to or writes shown through another at their
/// memory (`VICTORY_ALIAS_HOST_WRITTEN`), since the start, and the slots
/// waiting for a host copy at the time of the line.
#[derive(Default)]
struct Writers {
    shared: f64,
    slices_apart: f64,
    made_due: f64,
    slots_made: f64,
    unlike_made: f64,
    waiting_textures: f64,
    waiting_slots: f64,
}

/// Sums the lines over the run.
fn read(log: &str) -> Run {
    let mut run = Run::default();
    let mut frames = 1.0;
    for (kind, f) in lines(log) {
        match kind {
            "window" => {
                frames = num(&f, "frames").max(1.0);
                run.windows += 1.0;
                run.frames += frames;
                run.sample_every = num(&f, "sample_every");
                for (sum, key) in [
                    (&mut run.looked, "looked"),
                    (&mut run.scanned, "scanned"),
                    (&mut run.draws_missing, "draws_missing"),
                    (&mut run.null, "null"),
                    (&mut run.older, "older"),
                    (&mut run.past_heap, "past_heap"),
                    (&mut run.tabled, "tabled"),
                    (&mut run.tabled_missing, "tabled_missing"),
                    (&mut run.bakes, "bakes"),
                    (&mut run.bakes_missing, "bakes_missing"),
                ] {
                    *sum += num(&f, key);
                }
                run.shown += num(&f, "shown") + num(&f, "shown_queued");
            }
            "pass" => {
                let p = run.passes.entry(text(&f, "pass").to_owned()).or_default();
                p.frames += frames;
                p.draws += num(&f, "draws_per_frame") * frames;
                p.missing += num(&f, "missing_per_frame") * frames;
                p.textures = p.textures.max(num(&f, "textures_missing"));
                p.null += num(&f, "null");
                p.older += num(&f, "older");
                p.past_heap += num(&f, "past_heap");
                p.tabled_missing += num(&f, "tabled_missing");
                p.bakes += num(&f, "bakes");
            }
            "texture" => {
                let key = format!("{} {}", text(&f, "address"), text(&f, "slot"));
                let t = run.textures.entry(key).or_default();
                t.slot = text(&f, "slot").to_owned();
                t.bytes = num(&f, "bytes");
                let layers = num(&f, "layers");
                t.shape = format!(
                    "{}x{}{} {}, {} levels, {}",
                    text(&f, "width"),
                    text(&f, "height"),
                    if layers > 1.0 { format!("x{layers}") } else { String::new() },
                    format_name(num(&f, "format") as u32),
                    text(&f, "levels"),
                    text(&f, "kind")
                );
                t.shown = text(&f, "shown").to_owned();
                *t.why.entry(text(&f, "why").to_owned()).or_default() += 1.0;
                t.waited = t.waited.max(num(&f, "waited_frames"));
                t.draws += num(&f, "draws");
                if t.first_pass.is_empty() {
                    t.first_pass = text(&f, "first_pass").to_owned();
                }
            }
            "bake" => {
                if run.bakes_listed.len() < 15 {
                    run.bakes_listed.push(format!(
                        "| {} | {} | {} | {} / {} / {} | {} |",
                        text(&f, "frame"),
                        text(&f, "pass"),
                        text(&f, "shown"),
                        text(&f, "null"),
                        text(&f, "older"),
                        text(&f, "past_heap"),
                        f.get("first_missing_address").map_or("-".to_owned(), |a| {
                            format!("{a} ({:.2} MB)", num(&f, "first_missing_bytes") / 1048576.0)
                        })
                    ));
                }
            }
            "reupload" => {
                let r = run.reuploads.entry(text(&f, "address").to_owned()).or_insert_with(|| Reupload {
                    gap_min: f64::MAX,
                    ..Default::default()
                });
                let times = num(&f, "times");
                r.bytes = r.bytes.max(num(&f, "bytes"));
                r.times += times;
                r.frames += frames;
                if num(&f, "gap_mean") > 0.0 {
                    r.gap_min = r.gap_min.min(num(&f, "gap_min"));
                    r.gaps += num(&f, "gap_mean") * times;
                }
                r.found_by = text(&f, "found_by").to_owned();
                let writer = text(&f, "writer");
                if r.writer.is_empty() || !writer.starts_with("unknown") {
                    r.writer = writer.to_owned();
                }
                if text(&f, "drawn_by") != "-" && !text(&f, "drawn_by").is_empty() {
                    r.drawn_by = text(&f, "drawn_by").to_owned();
                }
            }
            "queue" => {
                let q = &mut run.queue;
                q.windows += 1.0;
                q.slots = q.slots.max(num(&f, "slots"));
                q.due = q.due.max(num(&f, "due"));
                q.memory = q.memory.max(num(&f, "waiting_memory"));
                q.backlog = q.backlog.max(num(&f, "backlog"));
                q.backlog_mb = q.backlog_mb.max(num(&f, "backlog_mb"));
                q.oldest = q.oldest.max(num(&f, "oldest_backlog_frames")).max(num(&f, "oldest_due_frames"));
                q.held = q.held.max(num(&f, "held"));
                q.uploaded_mb += num(&f, "uploaded_mb_per_frame") * frames;
                q.run_ms += num(&f, "run_ms_per_frame") * frames;
                for (key, value) in &f {
                    if let Some(end) = key.strip_prefix("ended_") {
                        *q.ended.entry(end.to_owned()).or_default() += value.parse::<f64>().unwrap_or(0.0);
                    }
                }
                q.stage_ms = text(&f, "stage_ms").to_owned();
                q.stage_mb = text(&f, "stage_mb").to_owned();
                q.frame_ms = text(&f, "frame_ms").to_owned();
            }
            "viewmap" => {
                let m = &mut run.view_map;
                m.lines += 1.0;
                m.on = text(&f, "map") == "1";
                (m.in_place, m.title, m.page, m.pool_pages) =
                    (num(&f, "in_place"), num(&f, "title"), num(&f, "page"), num(&f, "pool_pages"));
                (m.given, m.refused_pages, m.dynamic) = (num(&f, "given"), num(&f, "refused_pages"), num(&f, "dynamic"));
                m.given_by = ["given_written", "given_draws", "given_textures"].map(|key| num(&f, key));
                m.unmade += num(&f, "unmade");
                m.made += num(&f, "made_per_frame");
                m.tables_in_place += num(&f, "tables_in_place");
                m.tables_afresh += num(&f, "tables_afresh");
                m.refused_tables += num(&f, "refused_tables");
                m.dynamic_most = m.dynamic_most.max(num(&f, "dynamic_most_ever")).max(num(&f, "dynamic_most"));
            }
            "writers" => {
                run.writers = Some(Writers {
                    shared: num(&f, "shared"),
                    slices_apart: num(&f, "slices_apart"),
                    made_due: num(&f, "made_due"),
                    slots_made: num(&f, "slots_made"),
                    unlike_made: num(&f, "unlike_made"),
                    waiting_textures: num(&f, "waiting_textures"),
                    waiting_slots: num(&f, "waiting_slots"),
                });
            }
            _ => {}
        }
    }
    run
}

/// A name for the common formats (the console's are DXGI's numbers).
fn format_name(format: u32) -> String {
    let name = match format {
        2 => "RGBA32F",
        10 => "RGBA16F",
        11 => "RGBA16",
        16 => "RG32F",
        24 => "RGB10A2",
        26 => "R11G11B10F",
        28 => "RGBA8",
        29 => "RGBA8 sRGB",
        34 => "RG16F",
        41 => "R32F",
        49 => "RG8",
        54 => "R16F",
        56 => "R16",
        61 => "R8",
        67 => "R9G9B9E5",
        71 => "BC1",
        72 => "BC1 sRGB",
        74 => "BC2",
        77 => "BC3",
        78 => "BC3 sRGB",
        80 => "BC4",
        83 => "BC5",
        87 => "BGRA8",
        95 => "BC6H",
        98 => "BC7",
        99 => "BC7 sRGB",
        _ => return format!("f{format}"),
    };
    name.to_owned()
}

/// What the player sees of a pass, by the name the title gave its program.
fn group(pass: &str) -> Option<&'static str> {
    const GROUPS: [(&str, &str); 10] = [
        ("Ped", "people"),
        ("Water", "water"),
        ("water", "water"),
        ("River", "water"),
        ("Terrain", "ground"),
        ("Vehicle", "vehicles"),
        ("Tree", "plants"),
        ("Foliage", "plants"),
        ("Grass", "plants"),
        ("Decal", "decals"),
    ];
    GROUPS.iter().find(|(token, _)| pass.contains(token)).map(|&(_, name)| name)
}

/// What to do about textures not there for reason `why`, with the queue's
/// runs `q` (what ended them, the time and bytes in effect).
fn advice(why: &str, q: &Queue) -> String {
    let runs: f64 = q.ended.values().sum::<f64>().max(1.0);
    let share = |end: &str| q.ended.get(end).copied().unwrap_or(0.0) / runs;
    // (Unset, a run takes 250 ms at most: `crate::draw` `heap_textures`.)
    let ms = q.stage_ms.parse::<u64>().unwrap_or(250);
    // (Unset, a frame's runs take 8 ms together: `crate::draw` `frame_pass_ms`.)
    let frame_ms = q.frame_ms.parse::<u64>().unwrap_or(8);
    match why {
        "due" | "in_part" if share("frame") >= share("time") && share("frame") >= share("bytes") && share("frame") > 0.2 => format!(
            "waiting in the queue: the frame's share of the pass is the limit, {:.0} % of its runs ended at it; try VICTORY_TEXSPK_PASS_MS={} (0: each run its own time)",
            share("frame") * 100.0,
            (frame_ms * 2).max(16)
        ),
        "due" | "in_part" if share("time") >= share("bytes") && share("time") > 0.2 => format!(
            "waiting in the queue: the pass is the limit, {:.0} % of its runs ended at their time; try VICTORY_TEXTURE_STAGE_MS={}",
            share("time") * 100.0,
            (ms * 3).max(48)
        ),
        "due" | "in_part" if share("bytes") > 0.2 => format!(
            "waiting in the queue: {:.0} % of the pass's runs ended at their bytes; try VICTORY_TEXTURE_STAGE_MB={}",
            share("bytes") * 100.0,
            q.stage_mb.parse::<u64>().map_or(512, |mb| mb * 2)
        ),
        "due" | "due_later" | "in_part" => "waiting in the queue, though the pass served what it was handed: the runs come too seldom (VICTORY_EARLY_TEXTURES_MS) or the slots are due only later".to_owned(),
        "no_room_held" => "held back: the card had no room for their host copies (VICTORY_CARD_ROOM_FOR_TARGETS_MB, the card's budget)".to_owned(),
        "memory_not_mapped" => "their memory was not mapped: the title had not streamed them in yet (its streaming and DirectStorage, not the upload)".to_owned(),
        "past_host_heap" => "their slots lie past the host heap (capped at 1,000,000 on NVIDIA): such slots read null (VICTORY_VIEW_MAP gives them host slots where its pool has room; with it on, these are slots of pages refused)".to_owned(),
        "staging_left_out" => "their uploads were left out for want of a staging buffer (memory, VICTORY_RESIDENCY)".to_owned(),
        "no_host_copy" => "they had no host copy (the card had no room, or it could not be made)".to_owned(),
        "looked_at_again" | "not_queued" => "out of the queue, but the slot still shows a stand-in: shown once an upload has run (VICTORY_SHOW_AFTER), or its upload was never recorded".to_owned(),
        "host_writes" => "textures the host renders to or writes (targets, depth, unordered access): nothing to upload, they hold what was rendered into them on the host (VICTORY_QUEUE_HOST_TEXTURES=0 leaves them out of the queue)".to_owned(),
        "host_writes_no_copy" => "textures the host renders to or writes that were never used on the host (no host copy, the slot stays null): never rendered to, cleared or copied into here, and no other texture the host writes lies at their memory".to_owned(),
        "host_writes_inside" => "textures the host renders to or writes that were never used on the host, lying inside a larger one the host writes (no host copy, the slot stays null): the title renders into the larger one".to_owned(),
        "host_writes_unlike" => "textures the host renders to or writes that were never used on the host; others the host writes lie at their memory, of another shape or format (no host copy, the slot stays null)".to_owned(),
        "host_writes_slices" => "textures the host renders to or writes, never used on the host, that are the first slices of a larger one the host writes at their memory: not shown through it (its whole-texture copies and views would reach past them); the slot stays null".to_owned(),
        "host_writes_writer_unused" => "textures the host renders to or writes that were never used on the host; one like them lies at their memory, never used on the host either (the slot stays null)".to_owned(),
        "host_writes_apart" => "textures the host renders to or writes, never used on the host, at the memory of one like them that the host rendered to: shown through it with VICTORY_ALIAS_HOST_WRITTEN on (it is 0 here, or they are shown from the next submission)".to_owned(),
        "stale" => "placed views that a view written later at their memory made stale (VICTORY_STALE_TEXTURES, VICTORY_STALE_APART)".to_owned(),
        "tabled" => "slots of draws' tables, left to those draws: they make them when they run (a draw dropped for want of its pipeline does not)".to_owned(),
        _ => format!("reason {why}"),
    }
}

/// The reason given most for the textures `run` lists of `pass` (all of
/// them if `pass` is empty).
fn main_reason(run: &Run, pass: &str) -> Option<String> {
    let mut by: HashMap<&str, f64> = HashMap::new();
    for t in run.textures.values().filter(|t| pass.is_empty() || t.first_pass == pass) {
        for (why, n) in &t.why {
            *by.entry(why.as_str()).or_default() += n * t.draws.max(1.0);
        }
    }
    by.into_iter().max_by(|a, b| a.1.total_cmp(&b.1)).map(|(why, _)| why.to_owned())
}

/// The bullet of the view map's lines: what the host heap gave the title's
/// slots past those it keeps in place, and the dynamic slots' high-water
/// mark; `None` without such lines.
fn view_map_bullet(m: &ViewMap) -> Option<String> {
    if m.lines == 0.0 {
        return None;
    }
    let mean = |sum: f64| sum / m.lines;
    let tables = format!(
        "tables past the slots in place a frame: {:.1} bound where they are, {:.1} made afresh in dynamic slots",
        mean(m.tables_in_place),
        mean(m.tables_afresh)
    );
    let dynamic = format!(
        "dynamic slots {:.0}, at most {:.0} taken at once (their high-water mark), {:.1} tables a frame refused for want of them",
        m.dynamic,
        m.dynamic_most,
        mean(m.refused_tables)
    );
    Some(if m.on {
        format!(
            "- the view map (VICTORY_VIEW_MAP): title slots from {:.0} of {:.0} by pages of {:.0} from a pool of {:.0} pages: {:.0} given ({:.0} for the title's writes, {:.0} for draws, {:.0} for the pass over textures picked by index), {:.0} refused for want of room ({:.0} views not made for it), {:.1} views a frame made past the slots in place; {tables}; {dynamic}",
            m.in_place,
            m.title,
            m.page,
            m.pool_pages,
            m.given,
            m.given_by[0],
            m.given_by[1],
            m.given_by[2],
            m.refused_pages,
            m.unmade,
            mean(m.made)
        )
    } else {
        format!("- no view map (VICTORY_VIEW_MAP=0): title slots from {:.0} on have no host slots; {tables}; {dynamic}", m.in_place)
    })
}

/// A markdown section ending in a blank line, or nothing when the log has no such lines.
pub fn section(log: &str) -> String {
    let run = read(log);
    let map = view_map_bullet(&run.view_map);
    if run.windows == 0.0 {
        return map.map_or(String::new(), |map| format!("## Textures drawn before they were there\n\n{map}\n\n"));
    }
    let mut page = String::new();
    let _ = writeln!(page, "## Textures drawn before they were there\n");
    let every = run.sample_every.max(1.0);
    let frames = run.frames.max(1.0);
    let _ = writeln!(
        page,
        "- {:.0} draws looked at (one in {every:.0} of each thread) in {:.0} frames; {:.0} of them had the words they pick slots by read: {:.0} found a texture not there, {:.1} a frame by estimate",
        run.looked,
        run.frames,
        run.scanned,
        run.draws_missing,
        run.passes.values().map(|p| p.missing).sum::<f64>() / frames
    );
    let _ = writeln!(
        page,
        "- slots they picked: {:.0} shown, stand-ins {:.0} (nothing: null or the neutral texture {:.0}, the view shown before {:.0}, past the host heap {:.0}); through tables {:.0} textures read, {:.0} not there",
        run.shown,
        run.null + run.older + run.past_heap,
        run.null,
        run.older,
        run.past_heap,
        run.tabled,
        run.tabled_missing
    );
    if let Some(map) = &map {
        let _ = writeln!(page, "{map}");
    }
    if run.bakes > 0.0 {
        let _ = writeln!(page, "- the title's bake: {:.0} draws, {:.0} of them picked a texture not there (and keep it for the run)", run.bakes, run.bakes_missing);
    }
    let q = &run.queue;
    if q.windows > 0.0 {
        let runs: f64 = q.ended.values().sum();
        let mut ended: Vec<(&String, &f64)> = q.ended.iter().filter(|(_, n)| **n > 0.0).collect();
        ended.sort_by(|a, b| b.1.total_cmp(a.1).then(a.0.cmp(b.0)));
        let ended: Vec<String> = ended.iter().map(|(end, n)| format!("{end} {:.0} %", **n * 100.0 / runs.max(1.0))).collect();
        let _ = writeln!(
            page,
            "- the queue of textures picked by index: up to {:.0} slots ({:.0} due, {:.0} waiting for their memory, {:.0} held back), a backlog of up to {:.0} slots / {:.0} MB, the oldest waited {:.0} frames; {:.1} MB uploaded a frame, the pass {:.1} ms a frame (VICTORY_TEXTURE_STAGE_MS={}, _MB={}, VICTORY_TEXSPK_PASS_MS={}); its {:.0} runs ended: {}",
            q.slots,
            q.due,
            q.memory,
            q.held,
            q.backlog,
            q.backlog_mb,
            q.oldest,
            q.uploaded_mb / frames,
            q.run_ms / frames,
            q.stage_ms,
            q.stage_mb,
            if q.frame_ms.is_empty() { "-" } else { q.frame_ms.as_str() },
            runs,
            if ended.is_empty() { "-".to_owned() } else { ended.join(", ") }
        );
    }
    if let Some(w) = &run.writers {
        let _ = writeln!(
            page,
            "- textures the host renders to or writes, shown through another at their memory that the host renders to (VICTORY_ALIAS_HOST_WRITTEN): {:.0}, {:.0} slots made through one after they waited, {:.0} made due when the other was used; {:.0} kept apart as the first slices of a larger one; {:.0} made where others the host writes lie, none like them; at the end {:.0} slots of {:.0} textures still waited for a host copy",
            w.shared,
            w.slots_made,
            w.made_due,
            w.slices_apart,
            w.unlike_made,
            w.waiting_slots,
            w.waiting_textures
        );
    }
    let _ = writeln!(
        page,
        "- (Slots are read from each looked-at draw's constants and the title's material records; a pass that picks its slots elsewhere is not listed. A word that names a slot by chance counts too.)\n"
    );

    let mut passes: Vec<(&String, &Pass)> = run.passes.iter().collect();
    passes.sort_by(|a, b| b.1.missing.total_cmp(&a.1.missing).then(a.0.cmp(b.0)));
    if !passes.is_empty() {
        let _ = writeln!(page, "### Passes that drew textures not there (whole run)\n");
        let _ = writeln!(page, "| pass | draws a frame | of them with one not there | textures | null | older | past heap | tables: not there | bakes |");
        let _ = writeln!(page, "|---|---|---|---|---|---|---|---|---|");
        for (label, p) in passes.iter().take(15) {
            let _ = writeln!(
                page,
                "| {}`{label}` | {:.1} | {:.1} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} |",
                group(label).map_or(String::new(), |g| format!("{g}: ")),
                p.draws / p.frames.max(1.0),
                p.missing / p.frames.max(1.0),
                p.textures,
                p.null,
                p.older,
                p.past_heap,
                p.tabled_missing,
                p.bakes
            );
        }
        page.push('\n');
    }
    let mut textures: Vec<(&String, &Texture)> = run.textures.iter().collect();
    textures.sort_by(|a, b| b.1.draws.total_cmp(&a.1.draws).then(b.1.waited.total_cmp(&a.1.waited)).then(a.0.cmp(b.0)));
    if !textures.is_empty() {
        let _ = writeln!(page, "### Textures not there (by the draws that found them so)\n");
        let _ = writeln!(page, "| address | slot | MB | texture | shown | why | waited (frames) | draws | first pass |");
        let _ = writeln!(page, "|---|---|---|---|---|---|---|---|---|");
        for (key, t) in textures.iter().take(15) {
            let why = t.why.iter().max_by(|a, b| a.1.total_cmp(b.1).then(b.0.cmp(a.0))).map_or("", |(w, _)| w.as_str());
            let _ = writeln!(
                page,
                "| {} | {} | {:.2} | {} | {} | {why} | {:.0} | {:.0} | `{}` |",
                key.split(' ').next().unwrap_or(""),
                if t.slot.is_empty() { "table" } else { &t.slot },
                t.bytes / 1048576.0,
                t.shape,
                t.shown,
                t.waited,
                t.draws,
                t.first_pass
            );
        }
        page.push('\n');
    }
    if !run.bakes_listed.is_empty() {
        let _ = writeln!(page, "### Bakes that sampled a stand-in (they bake it in)\n");
        let _ = writeln!(page, "| frame | pass | slots shown | not there (null / older / past heap) | first not there |");
        let _ = writeln!(page, "|---|---|---|---|---|");
        for row in &run.bakes_listed {
            let _ = writeln!(page, "{row}");
        }
        page.push('\n');
    }
    let mut reuploads: Vec<(&String, &Reupload)> = run.reuploads.iter().collect();
    reuploads.sort_by(|a, b| b.1.times.total_cmp(&a.1.times).then(a.0.cmp(b.0)));
    if !reuploads.is_empty() {
        let _ = writeln!(page, "### Textures uploaded again and again (their bytes changed after the upload)\n");
        let _ = writeln!(page, "| address | MB | times | a frame | frames between (fewest / mean) | found by | what may write it | drawn by |");
        let _ = writeln!(page, "|---|---|---|---|---|---|---|---|");
        for (address, r) in reuploads.iter().take(15) {
            let _ = writeln!(
                page,
                "| {address} | {:.2} | {:.0} | {:.2} | {} / {:.1} | {} | {} | {} |",
                r.bytes / 1048576.0,
                r.times,
                r.times / r.frames.max(1.0),
                if r.gap_min == f64::MAX { "-".to_owned() } else { format!("{:.0}", r.gap_min) },
                r.gaps / r.times.max(1.0),
                r.found_by,
                r.writer,
                if r.drawn_by.is_empty() { "-".to_owned() } else { format!("`{}`", r.drawn_by) }
            );
        }
        page.push('\n');
    }

    let _ = writeln!(page, "### Findings\n");
    let mut findings = Vec::new();
    if let Some((label, p)) = passes.first()
        && p.missing > 0.0
    {
        let why = main_reason(&run, label).or_else(|| main_reason(&run, ""));
        findings.push(format!(
            "**{}`{label}` drew {:.1} draws a frame with a texture not there yet** ({:.0} textures, {:.0} null, {:.0} older views){}.",
            group(label).map_or(String::new(), |g| format!("{g}: ")),
            p.missing / p.frames.max(1.0),
            p.textures,
            p.null,
            p.older,
            why.map_or(String::new(), |why| format!(": most {}", advice(&why, q)))
        ));
    }
    if run.bakes_missing > 0.0 {
        findings.push(format!(
            "**{:.0} of {:.0} draws of the title's bake picked a texture not there:** a character baked so keeps that stand-in for the run (untextured, \"play-doh\"). The bake's own pass (VICTORY_BAKE_TEXTURES_MS, VICTORY_BAKE_WHEN_FULL_MB) did not bring those slots up to date in time.",
            run.bakes_missing, run.bakes
        ));
    }
    if let Some((address, r)) = reuploads.first()
        && r.times >= 10.0
    {
        let mean = r.gaps / r.times.max(1.0);
        let by = if r.drawn_by.is_empty() { String::new() } else { format!(", drawn by `{}`", r.drawn_by) };
        let what = if r.writer.starts_with("target") {
            format!(
                "the host draws it as {}{by}, and the texture picked by index is a copy of title memory, made again each time: a view of that target would show it with no copy and no delay",
                r.writer
            )
        } else {
            format!("what writes it: {}", r.writer)
        };
        findings.push(format!(
            "**{address} ({:.1} MB) was uploaded again {:.0} times, every {:.0} frames** (found by {}): each time it shows the frame before (flicker); {what}.",
            r.bytes / 1048576.0,
            r.times,
            mean,
            r.found_by
        ));
    }
    if findings.is_empty() {
        let _ = writeln!(page, "- nothing stands out");
    }
    for f in findings.iter().take(3) {
        let _ = writeln!(page, "- {f}");
    }
    page.push('\n');
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = r#"2026-11-28T00:26:09.341300Z  INFO victory_gpu::host: 30.0 fps, 33.3 ms/frame
2026-11-28T00:27:00.000000Z  INFO victory_gpu::insight::textures: insight textures: window frames=100 sample_every=32 looked=400 scanned=200 unscanned=10 unknown=5 draws_missing=60 shown=900 shown_queued=10 null=50 older=20 past_heap=4 tabled=300 tabled_missing=2 bakes=8 bakes_missing=3 busy=0 dropped=0
2026-11-28T00:27:00.000001Z  INFO victory_gpu::insight::textures: insight textures: pass rank=1 pass="ped:PS_DeferredPedTexturedNC_1234abcd (0123456789abcdef)" kind=draw looked=40 scanned=40 unscanned=0 draws_missing=30 draws_per_frame=12.8 missing_per_frame=9.6 textures_missing=12 shown=80 null=40 older=10 past_heap=0 tabled=0 tabled_missing=0 bakes=0
2026-11-28T00:27:00.000002Z  INFO victory_gpu::insight::textures: insight textures: texture rank=1 slot=4242 address=0x50000000 bytes=1048576 width=1024 height=1024 format=71 levels=11 kind=placed shown=null why=due waited_frames=420 waited_ms=30000 draws=20 passes=1 first_pass="ped:PS_DeferredPedTexturedNC_1234abcd (0123456789abcdef)"
2026-11-28T00:27:00.000003Z  INFO victory_gpu::insight::textures: insight textures: bake frame=1324 pass="pixel c0a7fe77b1862e10" shown=4 null=2 older=0 past_heap=0 first_missing_address=0x51000000 first_missing_bytes=65536
2026-11-28T00:27:00.000004Z  INFO victory_gpu::insight::textures: insight textures: reupload rank=1 address=0x54c400000 bytes=2211840 times=25 per_frame=0.25 gap_min=4 gap_mean=4.0 found_by=picked writer="target 0x154c400000 960x576 f28 (the same pages at another address)" drawn_by="PS_Reflection_aa (bbbb)" blocks_elsewhere=34
2026-11-28T00:27:00.000005Z  INFO victory_gpu::insight::textures: insight textures: queue slots=13558 due=141 waiting_memory=12192 in_part=2 oldest_due_frames=8 uploads_per_frame=40.0 uploaded_mb_per_frame=19.6 changed_after_upload=25 no_room_runs=0 held=0 due_later=3 looked_again=50 backlog=143 backlog_mb=90 oldest_backlog_frames=420 oldest_backlog_ms=30000 runs=100 early_runs=100 bake_runs=8 run_ms_per_frame=15.0 held_back=0 ended_served=40 ended_count=0 ended_time=150 ended_bytes=10 ended_room=0 ended_staging=0 stage_ms=16 stage_mb=256
2026-11-28T00:27:05.000000Z  INFO victory_gpu::insight::textures: insight textures: window frames=100 sample_every=32 looked=400 scanned=200 unscanned=0 unknown=0 draws_missing=20 shown=900 shown_queued=0 null=10 older=0 past_heap=0 tabled=300 tabled_missing=0 bakes=0 bakes_missing=0 busy=0 dropped=0
2026-11-28T00:27:05.000001Z  INFO victory_gpu::insight::textures: insight textures: pass rank=1 pass="ped:PS_DeferredPedTexturedNC_1234abcd (0123456789abcdef)" kind=draw looked=40 scanned=40 unscanned=0 draws_missing=10 draws_per_frame=12.8 missing_per_frame=3.2 textures_missing=4 shown=80 null=10 older=0 past_heap=0 tabled=0 tabled_missing=0 bakes=0
2026-11-28T00:27:05.000002Z  INFO victory_gpu::insight::textures: insight textures: texture rank=1 slot=2047 address=0x986dc0000 bytes=393216 width=128 height=128 format=53 levels=1 layers=6 kind=object shown=null why=host_writes_unlike waited_frames=100 waited_ms=- draws=3 passes=1 first_pass="pixel shadows (1234)"
2026-11-28T00:27:05.000004Z  INFO victory_gpu::insight::textures: insight textures: reupload rank=1 address=0x54c400000 bytes=2211840 times=25 per_frame=0.25 gap_min=3 gap_mean=4.0 found_by=picked writer="unknown: no target, copy or other mapping of its memory found" drawn_by="-" blocks_elsewhere=34
2026-11-28T00:27:05.000003Z  INFO victory_gpu::insight::textures: insight textures: queue slots=100 due=10 waiting_memory=0 in_part=0 oldest_due_frames=2 uploads_per_frame=1.0 uploaded_mb_per_frame=0.4 changed_after_upload=0 no_room_runs=0 held=0 due_later=0 looked_again=0 backlog=10 backlog_mb=1 oldest_backlog_frames=2 oldest_backlog_ms=100 runs=20 early_runs=20 bake_runs=0 run_ms_per_frame=8.0 held_back=0 ended_served=0 ended_count=0 ended_time=0 ended_frame=30 ended_bytes=0 ended_room=0 ended_staging=0 stage_ms=16 stage_mb=256 frame_ms=-
2026-11-28T00:27:05.000005Z  INFO victory_gpu::insight::textures: insight textures: writers shared=7 slices_apart=1 made_due=6 slots_made=40 unlike_made=2 waiting_textures=3 waiting_slots=9
"#;

    #[test]
    fn fields_with_quotes_and_spaces_are_read() {
        let f = fields(r#"rank=1 pass="a b:PS_X (12)" kind=draw writer="target 0x1 2x2 f28" n=3"#);
        assert_eq!(f["pass"], "a b:PS_X (12)");
        assert_eq!(f["writer"], "target 0x1 2x2 f28");
        assert_eq!(f["kind"], "draw");
        assert_eq!(f["n"], "3");
        assert_eq!(f["rank"], "1");
    }

    #[test]
    fn the_windows_are_summed_over_the_run() {
        let run = read(LOG);
        assert_eq!((run.windows, run.frames, run.looked, run.draws_missing), (2.0, 200.0, 800.0, 80.0));
        let ped = &run.passes["ped:PS_DeferredPedTexturedNC_1234abcd (0123456789abcdef)"];
        // 9.6 and 3.2 a frame over two windows of 100 frames.
        assert!((ped.missing / ped.frames - 6.4).abs() < 1e-9);
        assert_eq!((ped.null, ped.textures), (50.0, 12.0));
        let r = &run.reuploads["0x54c400000"];
        assert_eq!((r.times, r.gap_min), (50.0, 3.0));
        // The writer found in one window stays over an unknown one.
        assert!(r.writer.starts_with("target 0x154c400000"));
        assert_eq!(r.drawn_by, "PS_Reflection_aa (bbbb)");
        assert_eq!(run.queue.ended["time"], 150.0);
        assert_eq!(run.queue.ended["frame"], 30.0);
        assert_eq!(run.queue.stage_ms, "16");
        assert_eq!(run.queue.frame_ms, "-");
    }

    #[test]
    fn the_section_names_the_pass_the_textures_and_what_to_try() {
        let page = section(LOG);
        assert!(page.starts_with("## Textures drawn before they were there\n"), "{page}");
        assert!(page.contains("| people: `ped:PS_DeferredPedTexturedNC_1234abcd (0123456789abcdef)` | 12.8 | 6.4 | 12 | 50 | 10 | 0 | 0 | 0 |"), "{page}");
        assert!(page.contains("| 0x50000000 | 4242 | 1.00 | 1024x1024 BC1, 11 levels, placed | null | due | 420 | 20 |"), "{page}");
        // Slices in the shape; why a texture the host writes has no host copy.
        assert!(page.contains("| 0x986dc0000 | 2047 | 0.38 | 128x128x6 f53, 1 levels, object | null | host_writes_unlike | 100 | 3 |"), "{page}");
        // The textures shown through another at their memory, from the last line.
        assert!(page.contains("(VICTORY_ALIAS_HOST_WRITTEN): 7, 40 slots made through one after they waited, 6 made due when the other was used; 1 kept apart as the first slices of a larger one; 2 made where others the host writes lie, none like them; at the end 9 slots of 3 textures still waited for a host copy"), "{page}");
        assert!(page.contains("| 1324 | pixel c0a7fe77b1862e10 | 4 | 2 / 0 / 0 | 0x51000000 (0.06 MB) |"), "{page}");
        assert!(page.contains("| 0x54c400000 | 2.11 | 50 | 0.25 | 3 / 4.0 | picked |"), "{page}");
        // Findings: the pass is the limit (75 % of the runs ended at their
        // time), the bakes, the address uploaded again.
        assert!(page.contains("drew 6.4 draws a frame with a texture not there yet"), "{page}");
        assert!(page.contains("try VICTORY_TEXTURE_STAGE_MS=48"), "{page}");
        assert!(page.contains("**3 of 8 draws of the title's bake picked a texture not there:**"), "{page}");
        assert!(page.contains("**0x54c400000 (2.1 MB) was uploaded again 50 times, every 4 frames**"), "{page}");
        assert!(page.contains("drawn by `PS_Reflection_aa (bbbb)`"), "{page}");
        assert!(page.ends_with("\n\n"), "{page}");
    }

    #[test]
    fn a_log_without_the_lines_gives_nothing() {
        assert_eq!(section("2026-11-28T00:26:09Z  INFO victory_gpu::host: 30.0 fps\n"), "");
    }

    /// The view map's lines (one a frame line) give one bullet: its counts
    /// since the start from the last, per-frame means, the dynamic slots'
    /// high-water mark; with or without the textures' windows.
    #[test]
    fn the_view_map_lines_give_a_bullet() {
        const MAP: &str = "2026-11-28T00:27:01.000000Z  INFO victory_gpu::descriptor::host: insight textures: viewmap map=1 in_place=738304 title=1245184 page=1024 pool_pages=64 given=10 refused_pages=0 unmade=0 made_per_frame=4.0 tables_in_place=2.0 tables_afresh=300.0 dynamic=196159 dynamic_most=41000 dynamic_most_ever=41000 refused_tables=0.0
2026-11-28T00:27:02.000000Z  INFO victory_gpu::descriptor::host: insight textures: viewmap map=1 in_place=738304 title=1245184 page=1024 pool_pages=64 given=64 given_written=40 given_draws=4 given_textures=20 refused_pages=12 unmade=30 made_per_frame=2.0 tables_in_place=4.0 tables_afresh=100.0 dynamic=196159 dynamic_most=39000 dynamic_most_ever=52000 refused_tables=1.0
";
        let page = section(&format!("{LOG}{MAP}"));
        let want = "- the view map (VICTORY_VIEW_MAP): title slots from 738304 of 1245184 by pages of 1024 from a pool of 64 pages: 64 given (40 for the title's writes, 4 for draws, 20 for the pass over textures picked by index), 12 refused for want of room (30 views not made for it), 3.0 views a frame made past the slots in place; tables past the slots in place a frame: 3.0 bound where they are, 200.0 made afresh in dynamic slots; dynamic slots 196159, at most 52000 taken at once (their high-water mark), 0.5 tables a frame refused for want of them\n";
        assert!(page.contains(want), "{page}");
        // Alone, and with the map off.
        let alone = section(MAP);
        assert!(alone.starts_with("## Textures drawn before they were there\n\n- the view map"), "{alone}");
        let off = section(
            "2026-11-28T00:27:01Z  INFO victory_gpu::descriptor::host: insight textures: viewmap map=0 in_place=737854 title=737854 page=1024 pool_pages=0 given=0 refused_pages=0 unmade=0 made_per_frame=0.0 tables_in_place=0.0 tables_afresh=320.0 dynamic=262145 dynamic_most=60000 dynamic_most_ever=60000 refused_tables=0.0\n",
        );
        assert!(off.contains("- no view map (VICTORY_VIEW_MAP=0): title slots from 737854 on have no host slots; tables past the slots in place a frame: 0.0 bound where they are, 320.0 made afresh"), "{off}");
    }
}
