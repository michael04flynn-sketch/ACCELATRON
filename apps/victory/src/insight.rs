//! The report's sections from the log's insight lines ("insight <part>:",
//! crates/victory-gpu/src/insight.rs): what the title itself did, by name,
//! where each frame's time went, and what translating its lists costs.

mod copies;
mod drops;
mod frame;
mod lists;
mod memory;
mod pipelines;
mod textures;

/// The insight sections of a run's page; empty where the log has no lines.
/// The sections of the pipeline catalog's file of the run
/// (`pipelines-<stamp>.txt`) and of the log's "insight pso:" lines; empty
/// where neither is there.
pub fn pipelines(log: &str, file: Option<&str>) -> String {
    pipelines::section(log, file)
}

pub fn sections(log: &str) -> String {
    [frame::section(log), lists::section(log), drops::section(log), copies::section(log), memory::section(log), textures::section(log)].concat()
}
