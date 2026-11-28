//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    container: Vec<u8>,
    /// A mesh program's compute twin (`crate::twin`): `stage` is "compute",
    /// the container the mesh program's; or the vertex shader that draws what
    /// the twin stored: `stage` is "vertex", made from the mesh program's
    /// translation.
    #[cfg(windows)]
    twin: Twin,
    /// Its part in the stand-in for the indirect light.
    #[cfg(windows)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    /// Its part in the light probe (`crate::lightprobe`).
    #[cfg(windows)]
    pub(crate) probe: Option<crate::lightprobe::Role>,
    #[cfg(windows)]
    translated: OnceLock<Option<Translated>>,
    /// Why its pipelines are left out on purpose, if they are
    /// (`make::shader_left_out`): asked at its first pipeline.
    #[cfg(windows)]
    left_out: OnceLock<Option<&'static str>>,
    /// The name the title gave it, read out of its container
    /// ([`crate::insight::shader_name`]), once asked.
    name: OnceLock<Option<String>>,
}

impl Shader {
    /// The name the title gave it, if its container has one
    /// ([`crate::insight::shader_name`]); read once.
    pub(crate) fn name(&self) -> Option<&str> {
        self.name.get_or_init(|| crate::insight::shader_name(&self.container)).as_deref()
    }

    /// Its name and hash, else its stage and hash: what the insight lines show.
    pub(crate) fn label(&self) -> String {
        match self.name() {
            Some(name) => format!("{name} ({})", self.hash),
            None => format!("{} {}", self.stage, self.hash),
        }
    }
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Microseconds spent getting shaders' translations: from the cache or
/// translated, and the look at their console programs (for the telemetry).
#[cfg(windows)]
pub(crate) static TRANSLATE_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. None of them is ever let go.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table and the pipeline library keep in memory:
/// containers and their bytes, translations and their bytes, the bytes of
/// the library's file (kept whole while the library lives) and what its
/// last save wrote.
#[cfg(windows)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
        library::BLOB.load(Relaxed),
        library::SAVED.load(Relaxed),
        library::TRIMMED_BYTES.load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                container: bytes.to_vec(),
                #[cfg(windows)]
                twin: Twin::No,
                #[cfg(windows)]
                ambient: (stage == "compute").then(|| crate::ambient::role(bytes)).flatten(),
                #[cfg(windows)]
                probe: crate::lightprobe::on().then(|| crate::lightprobe::role(bytes)).flatten(),
                #[cfg(windows)]
                translated: OnceLock::new(),
                #[cfg(windows)]
                left_out: OnceLock::new(),
                name: OnceLock::new(),
            })
        })
        .clone()
}

/// What a shader is a twin of (`crate::twin`).
#[cfg(windows)]
enum Twin {
    No,
    /// The mesh shader as compute.
    Compute,
    /// The vertex shader for what the compute twin of this mesh shader stored.
    Vertex(Arc<Shader>),
}

/// The compute twin of the mesh shader `ms` (`crate::twin`): the same
/// container, translated as compute with the exports stored into the arena.
#[cfg(windows)]
pub(crate) fn twin_of(ms: &Arc<Shader>) -> Arc<Shader> {
    static TWINS: Mutex<Option<HashMap<String, Arc<Shader>>>> = Mutex::new(None);
    let mut twins = TWINS.lock().unwrap_or_else(|e| e.into_inner());
    twins
        .get_or_insert_with(HashMap::new)
        .entry(ms.hash.clone())
        .or_insert_with(|| {
            Arc::new(Shader {
                stage: "compute",
                hash: ms.hash.clone(),
                container: ms.container.clone(),
                twin: Twin::Compute,
                ambient: None,
                probe: None,
                translated: OnceLock::new(),
                left_out: OnceLock::new(),
                name: OnceLock::new(),
            })
        })
        .clone()
}

/// The vertex shader that draws what the compute twin of the mesh shader `ms`
/// stored (`crate::twin`).
#[cfg(windows)]
pub(crate) fn twin_vertex_of(ms: &Arc<Shader>) -> Arc<Shader> {
    static TWINS: Mutex<Option<HashMap<String, Arc<Shader>>>> = Mutex::new(None);
    let mut twins = TWINS.lock().unwrap_or_else(|e| e.into_inner());
    twins
        .get_or_insert_with(HashMap::new)
        .entry(ms.hash.clone())
        .or_insert_with(|| {
            Arc::new(Shader {
                stage: "vertex",
                hash: ms.hash.clone(),
                container: Vec::new(),
                twin: Twin::Vertex(ms.clone()),
                ambient: None,
                probe: None,
                translated: OnceLock::new(),
                left_out: OnceLock::new(),
                name: OnceLock::new(),
            })
        })
        .clone()
}

/// The title's pipeline `this`: its shaders and graphics state, for the
/// twin's drawing pipeline (`crate::twin`).
#[cfg(windows)]
pub(crate) fn parts<'a>(this: This) -> Option<(&'a [Arc<Shader>], &'a host::GraphicsState)> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    Some((&p.shaders, p.host.graphics.as_deref()?))
}

/// A translated shader and the console resources its code reads.
#[cfg(windows)]
pub(crate) struct Translated {
    pub(crate) host: victory_shader::emit::HostShader,
    /// A compute program's threads in a group.
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<victory_shader::UsedResource>,
    pub(crate) tables: crate::draw::TablePlan,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]).
    pub(crate) stores_by_address: bool,
    /// Whether it stores through a view it picks from the heap by an index,
    /// once asked (`crate::picked`).
    pub(crate) picks: std::sync::atomic::AtomicU8,
}

#[cfg(windows)]
impl Shader {
    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                let done = {
                    let _translation = crate::timeline::span("pipeline: translate a shader");
                    let began = std::time::Instant::now();
                    let done = match &self.twin {
                        Twin::No => translate(&self.container, false),
                        Twin::Compute => translate(&self.container, true),
                        Twin::Vertex(ms) => translate_vertex_twin(ms),
                    };
                    TRANSLATE_US.fetch_add(began.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
                    done
                };
                // `VICTORY_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("VICTORY_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                if let Ok(t) = &done {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader translated"
                    ),
                    Err(e) => {
                        crate::insight::drops::untranslated(&self.hash, e);
                        catalog::untranslated(&self.hash, e);
                        tracing::warn!(
                            stage = self.stage,
                            hash = %self.hash,
                            name = self.name().unwrap_or(""),
                            error = %e,
                            "shader does not translate; its pipelines' draws are dropped"
                        )
                    }
                }
                done.ok()
            })
            .as_ref()
    }
}

#[cfg(windows)]
impl Shader {
    /// Why its pipelines are left out on purpose (`make::shader_left_out`),
    /// if they are: asked once a shader, not at every pipeline the title
    /// creates with it (some 60,000 in its first 20 seconds), and logged then.
    pub(crate) fn left_out(&self) -> Option<&'static str> {
        *self.left_out.get_or_init(|| {
            let why = make::shader_left_out(self.stage, &self.hash, &self.container);
            if let Some(why) = why {
                tracing::info!(
                    stage = self.stage,
                    hash = %self.hash,
                    name = self.name().unwrap_or(""),
                    why,
                    "shader left out on purpose: its pipelines are not made, their draws and dispatches are dropped"
                );
            }
            why
        })
    }

    /// The console programs of the container; `None` if they are not known.
    pub(crate) fn programs(&self) -> Option<Vec<victory_shader::NativeProgram>> {
        use victory_shader::{Container, FourCC};
        let c = Container::parse(&self.container).ok()?;
        let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
        victory_shader::native_programs(part.data).ok()
    }
}

/// The vertex shader for the compute twin of the mesh shader `ms`.
#[cfg(windows)]
fn translate_vertex_twin(ms: &Shader) -> Result<Translated, String> {
    let mesh = ms.translated().ok_or("the mesh program does not translate")?;
    let host = victory_shader::emit::host::twin_vs(&mesh.host)?;
    let tables = crate::draw::TablePlan::new(&[], &host.root_indexed_views);
    Ok(Translated {
        host,
        threads: None,
        used: Vec::new(),
        tables,
        stores: false,
        stores_by_address: false,
        picks: Default::default(),
    })
}

#[cfg(windows)]
fn translate(container: &[u8], twin: bool) -> Result<Translated, String> {
    use victory_shader::{Container, FourCC, HwStage};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => victory_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    // (A twin is translated on its own, not through the cache: a handful of
    // programs, behind a setting.)
    let host = if twin {
        victory_shader::emit::translate_twin(container).map_err(|e| e.to_string())?
    } else {
        crate::shader_cache::host_shader(container)?
    };
    let stores = programs.is_empty() || programs.iter().any(stores);
    let threads = programs.iter().find_map(|p| match &p.io {
        victory_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        victory_shader::native::StageIo::Ms(ms) if twin => Some([ms.threads, 1, 1]),
        _ => None,
    });
    let stores_by_address = programs.is_empty() || programs.iter().any(stores_by_address);
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    let tables = crate::draw::TablePlan::new(&used, &host.root_indexed_views);
    Ok(Translated {
        host,
        threads,
        used,
        tables,
        stores,
        stores_by_address,
        picks: Default::default(),
    })
}

/// The compute pipelines of the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`; its programs are the ones with a spilled
/// user-data table) run **all or none**. Its stages feed each other
/// through memory: a stage that runs on what a dropped stage never wrote
/// computes its store offsets from garbage. The structures lie in plain
/// title memory, between the title's own objects, and a root view has no
/// size, so those stores land on the neighbours (run 98, with 14 of 35
/// stages translated: the title died within a second of the first builder
/// submission, on pointers that had become bounding-box bit patterns).
///
/// So a builder dispatch runs only while every builder pipeline the title
/// has created has a host pipeline; the first builder dispatch makes them
/// all on the spot instead of over the next frames (a stage "still being
/// made" would be a dropped stage). While one cannot be made the builder
/// is off; it is looked at again when the title creates another. A stage
/// that could not be bound stops the stages after it for the rest of that
/// frame and the next ([`builder_rests`]); it turned the builder off for the
/// rest of the run at first.
///
/// shortcut: and only with `VICTORY_BVH_BUILDER=1`, until a run has shown
/// the whole builder and the host side of title memory by address
/// (`memory.rs`) working on a card; nothing reads the structures before
/// the programs that walk them translate.
#[cfg(windows)]
struct Builder {
    pipelines: Vec<Arc<make::Pending>>,
    /// Every one of `pipelines` has a host pipeline.
    whole: bool,
    /// One could not be made, of so many (0: none).
    off: usize,
    /// No stage runs before this frame.
    rests: u64,
}

#[cfg(windows)]
static BUILDER: Mutex<Builder> = Mutex::new(Builder {
    pipelines: Vec::new(),
    whole: false,
    off: 0,
    rests: 0,
});

/// The title's ray-tracing and light-probe compute passes that cost most on
/// the Arc, by the hash the log names a shader by: in the per-command timing
/// run of 2026-11-28 (`xess-gputiming-full`) these six took 66 of the 158 ms of
/// noted card time a frame, each less than once a frame with single runs of 46
/// to 705 ms. The names are the title's shader archive's (version 1.0.2.1;
/// `victory.exe translate --list shaders.rpf`). `VICTORY_RT_TRACE` is the
/// switch that drops them on some or all frames.
#[cfg(windows)]
const TRACE_PASSES: [&str; 6] = [
    // indirect_light_probes:CS_Primary_GatherVBuffer_WithFar
    "3592426e3e9142d8",
    // indirect_diffuse_lighting:CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar
    "f22a76fcb967ee59",
    // indirect_light_probes:CS_IrradianceCache_GatherVBuffer_WithFar
    "b58eb3ca6ee46427",
    // sr_tracing:CS_RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar
    "6d7fe7745ab9c6d8",
    // indirect_light_probes:CS_IrradianceCache_ShadowTrace_WithFar
    "f607780aa8e502d0",
    // indirect_light_probes:CS_GatherAlphaVBuffer_WithFar
    "36f04a4ed0ad1d9b",
];

/// Whether `shaders` are one of the [`TRACE_PASSES`].
#[cfg(windows)]
fn of_trace(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|s| TRACE_PASSES.contains(&s.hash.as_str()))
}

/// `VICTORY_RT_TRACE`: how many frames pass between two runs of the
/// [`TRACE_PASSES`]. Unset or 1: none, every frame runs them, as the title
/// asks. 2 or more: every nth frame only, and the frames between show what the
/// last one made (the title's light probes and screen probes are kept from
/// frame to frame). `0` or `off`: never. The passes trace rays through the
/// structures the console's builder makes (`VICTORY_RT_LEVEL`,
/// `VICTORY_BVH_BUILDER`), which here are missing or old on most frames, so
/// most of their time is spent walking what is not there: 4 runs of 245 s with
/// them dropped on every frame took the world from 5.94 to 6.94 frames a
/// second (docs/intel-arc.md). What the picture loses in play is not known:
/// the runs never left the title's opening sequence.
#[cfg(windows)]
fn trace_every() -> u32 {
    static EVERY: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let every = parse_trace_every(std::env::var("VICTORY_RT_TRACE").ok().as_deref());
        if every != 1 {
            tracing::info!(
                every,
                passes = TRACE_PASSES.len(),
                "ray-tracing and light-probe passes run on every nth frame only (VICTORY_RT_TRACE; 0: never)"
            );
        }
        every
    })
}

/// [`trace_every`] of the switch's text.
#[cfg(windows)]
fn parse_trace_every(value: Option<&str>) -> u32 {
    match value.map(str::trim) {
        None | Some("") => 1,
        Some(v) if v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("never") => 0,
        Some(v) => v.parse().unwrap_or(1),
    }
}

/// Whether frame `frame` is one that does not run the passes when they run
/// every `every` frames.
#[cfg(windows)]
fn trace_rests(every: u32, frame: u64) -> bool {
    every == 0 || (every > 1 && !frame.is_multiple_of(u64::from(every)))
}

/// Whether the title's pipeline `this` is a trace pass that does not run in
/// this frame (`VICTORY_RT_TRACE`).
#[cfg(windows)]
pub(crate) fn trace_skipped(this: This) -> bool {
    let every = trace_every();
    every != 1 && !this.is_null() && pipeline(this).trace && trace_rests(every, crate::frame::current())
}

#[cfg(all(windows, test))]
mod trace_tests {
    use super::{parse_trace_every, trace_rests};

    #[test]
    fn the_switch_reads_as_documented() {
        assert_eq!(parse_trace_every(None), 1);
        assert_eq!(parse_trace_every(Some("")), 1);
        assert_eq!(parse_trace_every(Some("1")), 1);
        assert_eq!(parse_trace_every(Some("4")), 4);
        assert_eq!(parse_trace_every(Some(" 2 ")), 2);
        assert_eq!(parse_trace_every(Some("0")), 0);
        assert_eq!(parse_trace_every(Some("off")), 0);
        assert_eq!(parse_trace_every(Some("OFF")), 0);
        assert_eq!(parse_trace_every(Some("never")), 0);
        // What is not a number leaves the title's frames as they are.
        assert_eq!(parse_trace_every(Some("often")), 1);
    }

    #[test]
    fn the_passes_run_on_every_nth_frame_only() {
        // Every frame: never rests.
        assert!((0..8).all(|f| !trace_rests(1, f)));
        // Every 4th: runs on 0, 4, 8.
        let runs: Vec<u64> = (0..9).filter(|&f| !trace_rests(4, f)).collect();
        assert_eq!(runs, vec![0, 4, 8]);
        // Never.
        assert!((0..8).all(|f| trace_rests(0, f)));
    }
}

/// Whether `shaders` are a pipeline of the structure builder.
#[cfg(windows)]
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use victory_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| victory_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(victory_shader::spill::is_spilled))
}

/// `VICTORY_BVH_QUARANTINE=1`: what the structure builder's stages store
/// stays in the host's copies and is not copied back into title memory. A
/// check for a first run of the whole builder: a stage that stores where
/// it should not can then not reach the title's own objects (run 98), and
/// the programs that walk the structures read the host's copies anyway.
/// shortcut: not a way to run: the title also reads results back (sizes,
/// counters) and gets none, and a copy's pages are overwritten from title
/// memory when the title writes them.
#[cfg(windows)]
pub(crate) fn builder_quarantined(this: This) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    is_builder(this) && *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_QUARANTINE").is_some_and(|v| v == "1"))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
#[cfg(windows)]
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// A stage of the builder was dropped after all: none runs for the rest of
/// this frame and the next (what it fed is not there).
#[cfg(windows)]
pub(crate) fn builder_rests(why: &'static str) {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    b.rests = crate::frame::current() + 2;
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        tracing::warn!(why, "the ray-tracing structure builder rests for this frame and the next: its stages run all or none");
    }
}

/// Whether the structure builder may run: `VICTORY_BVH_BUILDER=1` yes, any other value no; unset, yes on an
/// Intel adapter (an Arc B390 ran all 53 of its programs and the title's frames lost the stale-light noise the
/// missing rays leave, `docs/intel-arc.md`) and no elsewhere, until a run has shown it there.
#[cfg(any(windows, test))]
fn builder_allowed(value: Option<&str>, intel: bool) -> bool {
    match value.map(str::trim) {
        Some(v) => v == "1",
        None => intel,
    }
}

/// How often the builder runs, as one frame in this many (`VICTORY_RT_LEVEL`): `high` every frame, `medium` one in 2,
/// `low` (the default) one in 4, a number the same. The frames between keep the structures of the last one: the title's
/// ray queries read slightly old geometry (moving things lag) for a quarter of the builder's cost and memory traffic.
#[cfg(any(windows, test))]
fn builder_every(value: Option<&str>) -> u64 {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("high" | "max") => 1,
        Some("medium" | "mid") => 2,
        Some("low") | None => 4,
        Some(n) => n.parse::<u64>().ok().filter(|&n| n >= 1).unwrap_or(4),
    }
}

/// At a dispatch of a builder pipeline: whether the builder runs (see
/// [`Builder`]).
#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    if !*ALLOWED.get_or_init(|| {
        let value = std::env::var("VICTORY_BVH_BUILDER").ok();
        builder_allowed(value.as_deref(), crate::host::intel())
    }) {
        return false;
    }
    // Free RAM under the floor: the builder rests (its stages all or none, as when one cannot be bound). A run
    // of 300 s of world with it on ran the PC out of memory 296 s in (`0x8007000E` in a state prelude, the frame
    // 1.6 s, the process gone); free RAM had been 0.0 to 1 GB for minutes. `VICTORY_BVH_MIN_FREE_MB` sets the
    // floor (default 512; 0: none). A floor of 1 to 1.5 GB made the builder rest nearly all the time: free RAM is 0.2 to 1 GB in the world.
    static MIN_FREE: OnceLock<u64> = OnceLock::new();
    let floor = *MIN_FREE.get_or_init(|| {
        std::env::var("VICTORY_BVH_MIN_FREE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(512) << 20
    });
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static CALLS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
    // (what it did, said every 30 s: calls that ran, calls that rested for memory, calls skipped by the level)
    let say = || {
        let now = crate::host::now_ms();
        if now >= SAID.load(std::sync::atomic::Ordering::Relaxed) {
            SAID.store(now + 30_000, std::sync::atomic::Ordering::Relaxed);
            let [ran, rested, skipped] = [0, 1, 2].map(|i| CALLS[i].load(std::sync::atomic::Ordering::Relaxed));
            let free_mb = crate::host::available_physical_ram().map_or(0, |f| f >> 20);
            tracing::info!(ran, rested, skipped, free_mb, floor_mb = floor >> 20, "the ray-tracing structure builder so far: calls that ran, rested for lack of free RAM, skipped by the level");
        }
    };
    if floor > 0 && let Some(free) = crate::host::available_physical_ram() && free < floor {
        CALLS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        say();
        return false;
    }
    // The level: one frame in so many (all of a frame's stages, or none).
    static EVERY: OnceLock<u64> = OnceLock::new();
    let every = *EVERY.get_or_init(|| builder_every(std::env::var("VICTORY_RT_LEVEL").ok().as_deref()));
    if every > 1 && !crate::frame::current().is_multiple_of(every) {
        CALLS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return false;
    }
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    if b.off == b.pipelines.len() || crate::frame::current() < b.rests {
        return false;
    }
    if b.whole {
        CALLS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        say();
        return true;
    }
    let missing: Vec<String> = b.pipelines.iter().filter(|p| !make::now(p)).map(|p| make::hashes(p)).collect();
    if !missing.is_empty() {
        b.off = b.pipelines.len();
        tracing::warn!(
            missing = missing.len(),
            of = b.pipelines.len(),
            which = ?missing,
            "the ray-tracing structure builder stays off: not all of its programs have a host pipeline, and its stages run all or none"
        );
        return false;
    }
    b.off = 0;
    tracing::info!(
        pipelines = b.pipelines.len(),
        "the ray-tracing structure builder runs: all of its programs have host pipelines"
    );
    b.whole = true;
    true
}

/// Whether a console program can store to buffer memory: it has a buffer,
/// typed-buffer, scalar-memory, flat or global store or atomic, or code
/// that is not all known (an instruction of those kinds outside our table,
/// an indirect jump, code that does not decode). Stores to textures
/// (image instructions) and to the program's own scratch memory do not
/// count: neither reaches a buffer's host copy. After upstream #413,
/// which leaves scalar-memory stores out and counts image stores.
#[cfg(windows)]
fn stores(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => name.is_none_or(|n| {
                (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether a console program can store to memory through raw addresses
/// (`crate::memory`): a flat or global store or atomic, or code that does
/// not decode. The programs that only walk ray-tracing structures do not,
/// whatever they store through views.
#[cfg(windows)]
fn stores_by_address(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        matches!(i.encoding, Encoding::Flat | Encoding::Global)
            && i.name()
                .is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    #[cfg(windows)]
    host: Arc<make::Pending>,
    /// One of the ray-tracing structure builder's ([`Builder`]).
    #[cfg(windows)]
    builder: bool,
    /// One of the passes of [`TRACE_PASSES`] (`VICTORY_RT_TRACE`).
    #[cfg(windows)]
    trace: bool,
    /// Its draws and dispatches, and its number in this run's pipeline
    /// catalog ([`catalog`]; `u32::MAX`: not in it).
    #[cfg(windows)]
    draws: Arc<std::sync::atomic::AtomicU64>,
    #[cfg(windows)]
    noted: u32,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// Pipelines first bound by a list since the start, for the card line
/// (`copystat`).
pub(crate) static FIRST_BINDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    // The pipeline bound before it on this thread (the title records each
    // list on one thread): its neighbour in the frame, for the catalog.
    #[cfg(windows)]
    let before = {
        thread_local!(static LAST: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) });
        LAST.with(|last| last.replace(p.noted))
    };
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    FIRST_BINDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(windows)]
    catalog::neighbours(before, p.noted);
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "first bind");
    }
}

/// A draw, mesh dispatch or dispatch asks for `this` (counted for the
/// pipeline catalog: one atomic add; a draw without a pipeline is counted
/// apart, for `crate::pieces`).
#[cfg(windows)]
pub(crate) fn drawn(this: This) {
    if this.is_null() {
        crate::pieces::without_pipeline();
        return;
    }
    pipeline(this).draws.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
#[cfg(windows)]
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// A title pipeline's shaders and where its host pipeline stands
/// (`make::standing`), for the insight lines; nothing is asked or started.
#[cfg(windows)]
pub(crate) fn standing<'a>(this: This) -> Option<(&'a [Arc<Shader>], crate::insight::drops::Standing)> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    Some((&p.shaders, make::standing(&p.host)))
}

/// Every container the title has handed us so far (the insight lines look
/// for the programs device method 0x1c8 is handed among them).
#[cfg(windows)]
pub(crate) fn every_shader() -> Vec<Arc<Shader>> {
    let shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders.iter().flat_map(|s| s.values().cloned()).collect()
}

/// Host pipelines queued and not made yet.
#[cfg(windows)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Draws and dispatches asked of pipelines left out on purpose since the
/// last call (`make::take_left_out`; they are counted as dropped too).
#[cfg(windows)]
pub(crate) fn take_left_out() -> u64 {
    make::take_left_out()
}

/// Host pipelines made by the driver and loaded from the library so far.
#[cfg(windows)]
pub(crate) fn made_and_loaded() -> (u64, u64) {
    use std::sync::atomic::Ordering;
    (library::MADE.load(Ordering::Relaxed), library::LOADED.load(Ordering::Relaxed))
}

/// Microseconds so far: getting shaders' translations, the library's loads,
/// the driver's compiles, and the workers' making of pipelines in all.
#[cfg(windows)]
pub(crate) fn work_us() -> [u64; 4] {
    use std::sync::atomic::Ordering;
    [
        TRANSLATE_US.load(Ordering::Relaxed),
        library::LOAD_US.load(Ordering::Relaxed),
        library::MAKE_US.load(Ordering::Relaxed),
        make::WORK_US.load(Ordering::Relaxed),
    ]
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
#[cfg(all(windows, feature = "diagnostics"))]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    make::parse_hashes(value, "VICTORY_SKIP_PIPELINES")
}

#[cfg(all(windows, feature = "diagnostics"))]
fn skipped_shader(p: &Pipeline) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("VICTORY_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    p.shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(pipeline(this)).is_some()
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(p)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| make::missing(&p.host))
    };
    if let Some(why) = why {
        note_why(why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_why(why: String) {
    crate::capture::op(0, || format!("DROPPED {why}"));
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

/// A title pipeline of `shaders` (and `graphics`), created through device
/// method `method` with root signature `root`.
fn hand_out(
    method: u16,
    root: This,
    shaders: Vec<Arc<Shader>>,
    #[cfg(windows)] graphics: Option<Box<host::GraphicsState>>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    // (The same pipeline made before the title started, if it was:
    // `preload`.)
    #[cfg(windows)]
    let host = {
        let fresh = make::Pending::new(shaders.clone(), graphics);
        preload::made(fresh.key()).unwrap_or_else(|| Arc::new(fresh))
    };
    #[cfg(windows)]
    known::note(host.key(), &shaders, host.graphics.as_deref());
    #[cfg(windows)]
    make::early(&host);
    #[cfg(windows)]
    let (draws, noted) = catalog::note(method, root, &host, &shaders);
    #[cfg(windows)]
    crate::pieces::created(method);
    #[cfg(not(windows))]
    let _ = (method, root);
    #[cfg(windows)]
    let builder = of_builder(&shaders);
    #[cfg(windows)]
    let trace = of_trace(&shaders);
    #[cfg(windows)]
    if builder {
        // Another stage: the group is looked at again at its next dispatch.
        let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
        b.pipelines.push(host.clone());
        b.whole = false;
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(windows)]
        host,
        #[cfg(windows)]
        builder,
        #[cfg(windows)]
        trace,
        #[cfg(windows)]
        draws,
        #[cfg(windows)]
        noted,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(
        0x50,
        desc.root,
        shaders,
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    this: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute_by(0x58, this, desc, iid, out)
}

/// A compute pipeline the title asked for through device method `method`.
fn create_compute_by(method: u16, _: This, desc: *const ComputeHead, iid: *const Iid, out: *mut This) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        method,
        desc.root,
        copy("compute", &desc.stage).into_iter().collect(),
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute_by(0x1f0, this, desc, iid, out)
}

/// Device method 0x218's pipelines, made of their pieces put together as a
/// container (`crate::device`).
pub(crate) fn create_compute_from_pieces(this: This, desc: *const ComputeHead, iid: *const Iid, out: *mut This) -> HRESULT {
    create_compute_by(0x218, this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    #[cfg(windows)]
    let mut graphics = host::GraphicsState::default();
    let mut root: This = std::ptr::null();
    let mut at = 0;
    while at + 8 <= desc.size {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject of unknown size; the rest is ignored"
            );
            break;
        };
        if kind == 0 {
            // SAFETY: the root signature subobject has its pointer at +8.
            root = unsafe { desc.stream.add(at + 8).cast::<This>().read_unaligned() };
        }
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8.
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        #[cfg(windows)]
        // SAFETY: a whole subobject of this kind lies at `at`.
        unsafe {
            graphics.read(kind, desc.stream.add(at))
        };
        at += size;
    }
    hand_out(
        0x2b0,
        root,
        shaders,
        #[cfg(windows)]
        Some(Box::new(graphics)),
        iid,
        out,
    )
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(windows)]
pub(crate) mod catalog;
#[cfg(windows)]
pub(crate) mod host;
#[cfg(windows)]
pub mod known;
#[cfg(windows)]
mod library;
#[cfg(windows)]
mod make;
#[cfg(windows)]
pub(crate) mod samplers;
#[cfg(windows)]
pub mod preload;

/// The cache folder the pipeline library, book and catalog live in, once
/// known (`use_pipeline_cache`).
#[cfg(windows)]
pub(crate) fn cache_folder() -> Option<std::path::PathBuf> {
    library::folder()
}

/// Lets the pipeline library's mapped file go from memory when no pipeline
/// has loaded for a while (`library::trim`); called by the host's sweep.
#[cfg(windows)]
pub(crate) fn trim_library() {
    library::trim();
}

/// The pipeline library's part of the report when the host device is
/// removed (`library::removal_note`).
#[cfg(windows)]
pub(crate) fn library_removal_note() -> String {
    library::removal_note()
}

/// Keeps compiled host pipelines, and the list of title pipelines to start
/// early, in `dir` (a folder of the cache) across runs.
#[cfg(windows)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    library::use_pipeline_cache(dir);
}

/// Saves the pipeline cache now if anything was added (at the end of a run).
#[cfg(windows)]
pub fn save_pipeline_cache() {
    library::save(true);
    known::flush();
    catalog::flush(true);
}

#[cfg(test)]
mod tests {
    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    use super::*;
    use crate::object::{S_OK, slot};

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.clone()))
            .collect()
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        // A second pipeline with the same pixel shader shares its container.
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    /// The stream layout the title builds (title+0x86f090): root
    /// signature, five shader slots (the first a mesh shader), blend, sample
    /// mask, rasterizer, depth-stencil 1, sample description, input layout,
    /// topology, render target and depth formats: 0x2b0 bytes.
    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        // Topology type 3 (triangles), one render target of format 28.
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(windows)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }
}

#[cfg(test)]
mod builder_default_tests {
    use super::builder_allowed;

    #[test]
    fn the_ray_tracing_level_is_one_frame_in_so_many() {
        assert_eq!(super::builder_every(None), 4);
        assert_eq!(super::builder_every(Some("low")), 4);
        assert_eq!(super::builder_every(Some("Medium")), 2);
        assert_eq!(super::builder_every(Some("high")), 1);
        assert_eq!(super::builder_every(Some("3")), 3);
        assert_eq!(super::builder_every(Some("0")), 4);
        assert_eq!(super::builder_every(Some("nonsense")), 4);
    }

    #[test]
    fn the_structure_builder_runs_by_default_on_intel_only() {
        assert!(builder_allowed(None, true));
        assert!(!builder_allowed(None, false));
        assert!(builder_allowed(Some("1"), false));
        for off in ["0", "off", ""] {
            assert!(!builder_allowed(Some(off), true), "{off:?}");
        }
    }
}
