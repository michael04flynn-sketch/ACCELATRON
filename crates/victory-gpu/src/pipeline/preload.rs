//! The pipelines earlier runs drew with, made before the title starts
//! (`VICTORY_PRELOAD=1`): the loading bar of the play starter.
//!
//! A run on a PC with six cores (RTX 5060, run 2026-11-27-02-21-16 of the
//! tester) had the pipeline workers on about 5 of its 12 logical processors
//! for the whole run: 2,159 pipelines loaded from the library and 279
//! compiled while the title played, up to 1,600 waiting at once, and up to
//! a third of the draws dropped for want of them (dark passes, figures
//! drawn without their light). Made here, before the title's first
//! instruction, a title pipeline of the same key is handed the one made
//! (`super::hand_out`), and the processors are the title's from its start.
//!
//! What is made is the early list (`library`, the pipelines earlier runs
//! drew or dispatched with), from the book of known pipelines (`known`,
//! `VICTORY_PIPELINE_BOOK=1`), by the run's own workers (`make`): with the
//! guard on the driver's compiler and the list of pipelines it crashed on,
//! as in the title. Asked to stop (the starter's Enter), the rest stay
//! queued and are made beside the title, as before.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::make::Pending;

/// Whether the pipelines are made before the title starts
/// (`VICTORY_PRELOAD=1`).
pub fn on() -> bool {
    std::env::var_os("VICTORY_PRELOAD").is_some_and(|v| v == "1")
}

/// How far the making is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Progress {
    /// Pipelines to make.
    pub total: usize,
    /// Of them, made or refused so far.
    pub done: usize,
    /// Of those, refused (by the translator or the driver).
    pub refused: usize,
    /// Host pipelines loaded from the library and compiled by the driver
    /// since the start (with those of passes over the screen and the like).
    pub loaded: u64,
    pub compiled: u64,
    /// Seconds since the start.
    pub seconds: f64,
    /// Pipelines of the early list whose key the book's entry did not give
    /// back (left to the title).
    pub other: usize,
    /// Pipelines of the early list left out on purpose (`super::make`'s
    /// rules): not made, here or beside the title.
    pub left_out: usize,
}

impl Progress {
    /// Seconds still to go at the rate so far, once there is one.
    pub fn seconds_left(&self) -> Option<f64> {
        (self.done > 0 && self.done < self.total && self.seconds > 0.0)
            .then(|| (self.total - self.done) as f64 * self.seconds / self.done as f64)
    }
}

/// The pipelines made before the title started, by key.
static MADE: OnceLock<HashMap<String, Arc<Pending>>> = OnceLock::new();

/// The pipeline with `key` made before the title started, if it was.
pub(super) fn made(key: &str) -> Option<Arc<Pending>> {
    MADE.get()?.get(key).cloned()
}

/// How often `show` is called at most.
const SHOW_EVERY: Duration = Duration::from_millis(200);

/// Makes the pipelines of the early list and waits for them; `show` is told
/// how far it is every few tenths of a second and once at the end. Returns
/// when all are made, or once `stop` is set (the rest are made beside the
/// title then).
pub fn run(show: &mut dyn FnMut(&Progress), stop: &AtomicBool) -> Progress {
    let began = Instant::now();
    let mut progress = Progress::default();
    // The host device first: the translations depend on it (the width of
    // its waves, its 16-bit operations), and so does every pipeline.
    if crate::host::host().is_none() {
        return progress;
    }
    let Some(dir) = super::library::folder() else {
        return progress;
    };
    let keys = super::library::early_keys();
    if keys.is_empty() {
        return progress;
    }
    let mut all: HashMap<String, Arc<Pending>> = HashMap::new();
    for (key, shaders, graphics) in super::known::entries(&dir, &keys) {
        let p = Pending::new(shaders, graphics);
        if p.key() != key {
            progress.other += 1;
        } else if p.is_left_out() {
            // (Earlier runs drew with it before it was left out.)
            progress.left_out += 1;
        } else {
            all.insert(key, Arc::new(p));
        }
    }
    // Those known to take long first: they set how long the whole takes.
    let mut order: Vec<Arc<Pending>> = all.values().cloned().collect();
    order.sort_by_key(|p| (!super::library::slow(p.key()), p.key().to_owned()));
    for p in &order {
        super::make::start_before_title(p);
    }
    let _ = MADE.set(all);
    progress.total = order.len();
    let (compiled_before, loaded_before) = super::made_and_loaded();
    let mut shown: Option<Instant> = None;
    loop {
        let (compiled, loaded) = super::made_and_loaded();
        progress.compiled = compiled - compiled_before;
        progress.loaded = loaded - loaded_before;
        progress.done = order.iter().filter(|p| p.is_made()).count();
        progress.refused = order.iter().filter(|p| p.is_made() && !p.has_host()).count();
        progress.seconds = began.elapsed().as_secs_f64();
        let over = progress.done >= progress.total || stop.load(Ordering::Relaxed);
        if over || shown.is_none_or(|at| at.elapsed() >= SHOW_EVERY) {
            show(&progress);
            shown = Some(Instant::now());
        }
        if over {
            break;
        }
        super::make::wait_for_one(SHOW_EVERY);
    }
    tracing::info!(
        total = progress.total,
        done = progress.done,
        refused = progress.refused,
        loaded = progress.loaded,
        compiled = progress.compiled,
        other = progress.other,
        left_out = progress.left_out,
        // (Of `compiled`: nothing is made before the loading bar.)
        compiled_for_static_samplers = super::library::MADE_FOR_SAMPLERS.load(Ordering::Relaxed),
        seconds = format!("{:.1}", progress.seconds),
        stopped = progress.done < progress.total,
        "pipelines made before the title started (VICTORY_PRELOAD=1)"
    );
    progress
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_left_follows_the_rate_so_far() {
        let mut p = Progress { total: 100, done: 25, seconds: 10.0, ..Default::default() };
        assert_eq!(p.seconds_left(), Some(30.0));
        p.done = 0;
        assert_eq!(p.seconds_left(), None);
        p.done = 100;
        assert_eq!(p.seconds_left(), None);
    }

    #[test]
    fn nothing_is_handed_out_that_was_not_made_before() {
        assert!(made(&"0".repeat(32)).is_none());
    }

    /// The whole way on this PC's card: a pipeline of the early list read
    /// from the book, made by the workers before any title, and handed out
    /// by its key. (Its container is no console program: it is refused,
    /// as one the translator cannot take would be.) A second one, left out
    /// on purpose (`super::super::make`'s rules), is neither made nor counted.
    #[test]
    #[ignore = "needs a D3D12 device; sets the process's pipeline folder"]
    fn the_early_list_is_made_and_handed_out_by_key() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (mut shaders, mut pipelines, mut keys) = (Vec::new(), Vec::new(), Vec::new());
        for container in [&b"not a console program"[..], b"not a console program, left out"] {
            let shader = super::super::shader("compute", container);
            if keys.len() == 1 {
                let _ = shader.left_out.set(Some("left out in a test"));
            }
            let key = Pending::new(vec![shader], None).key().to_owned();
            let hash = *blake3::hash(container).as_bytes();
            shaders.push(5u8);
            shaders.extend(hash);
            shaders.extend((container.len() as u32).to_le_bytes());
            shaders.extend(container);
            let mut entry: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&key[2 * i..2 * i + 2], 16).unwrap()).collect();
            entry.extend([1, 5]);
            entry.extend(hash);
            entry.push(0);
            pipelines.extend((entry.len() as u32).to_le_bytes());
            pipelines.extend(entry);
            keys.push(key);
        }
        std::fs::write(dir.join("known-shaders.bin"), &shaders).unwrap();
        std::fs::write(dir.join("known-pipelines.bin"), &pipelines).unwrap();
        std::fs::write(dir.join("early-pipelines.txt"), keys.join("\n")).unwrap();
        super::super::library::use_pipeline_cache(dir.to_owned());
        let mut shown = 0;
        let p = run(&mut |_| shown += 1, &AtomicBool::new(false));
        assert_eq!((p.total, p.done, p.refused, p.other, p.left_out), (1, 1, 1, 0, 1), "{p:?}");
        assert!(shown >= 1);
        let handed = made(&keys[0]).expect("made before the title");
        assert!(handed.is_made() && !handed.has_host());
        assert!(made(&keys[1]).is_none());
    }
}
