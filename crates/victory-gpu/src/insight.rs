//! Insight (`VICTORY_INSIGHT`, on unless `0`): what the title itself does,
//! read out every 5 s beside the frame meter's lines, by the names the title
//! gave its programs where it has them, so that a fault can be followed to
//! its cause instead of guessed at: which of the title's passes are missing
//! and why ([`drops`]), which of the title's buffers the submitting thread's
//! copies are for ([`copies`]), which textures were drawn before they were
//! there ([`textures`]), which path set each frame's length and what the
//! slowest frames spent their time on ([`frame`]), and what translating the
//! title's lists costs, by kind of call, by step inside its draws and by
//! lock waited at ([`lists`]): the console runs the same
//! title at 30 fps, so every millisecond past its own work is the layer's,
//! and these lines say whose.
//!
//! Each part keeps its own counts between flushes (atomics and small maps
//! behind locks no hot path waits on: a contended one is skipped and counted)
//! and writes lines starting with "insight <part>:" that `victory report`
//! reads (apps/victory/src/insight.rs). The lines carry title addresses,
//! sizes, shader hashes and names: the title's own data, which stays in the
//! log on this PC.

#[cfg(windows)]
pub(crate) mod copies;
#[cfg(windows)]
pub(crate) mod drops;
#[cfg(windows)]
pub(crate) mod frame;
#[cfg(windows)]
pub(crate) mod lists;
#[cfg(windows)]
pub(crate) mod textures;

/// Whether the insight lines are made (`VICTORY_INSIGHT`, on unless `0`).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INSIGHT").is_none_or(|v| v != "0"))
}

/// How long a window of the insight lines is.
#[cfg(windows)]
const WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// The frame meter's call, every second (`frames` frames since its last):
/// the parts' lines once a window of [`WINDOW`] has passed, with the frames
/// of that window. (The meter's own 5-s lines are timed apart from it.)
#[cfg(windows)]
pub(crate) fn flush(frames: f64) {
    if !on() {
        return;
    }
    static WINDOW_NOW: std::sync::Mutex<(Option<std::time::Instant>, f64)> = std::sync::Mutex::new((None, 0.0));
    let frames = {
        let mut window = WINDOW_NOW.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        let began = *window.0.get_or_insert(now);
        window.1 += frames;
        if now.duration_since(began) < WINDOW {
            return;
        }
        window.0 = Some(now);
        std::mem::take(&mut window.1)
    };
    frame::flush(frames);
    drops::flush(frames);
    copies::flush(frames);
    textures::flush(frames);
    lists::flush(frames);
    crate::pieces::flush();
}

/// The longest name kept.
const NAME_MAX: usize = 96;

/// The name the title gave a program, read out of its container: the
/// title's shaders carry their source name as text, as
/// `<file>:<stage>_<Entry>_<8 hex digits>`
/// (`alphaResolve:CS_AlphTransmissionPrefilterMip_610a2fad`) or
/// `<prefix>_<stage>_<Entry>_<hash>` (`ptfx_PS_Transmission_aba1527f`).
/// The first run of name characters with a stage token (`CS_`, `PS_`, `VS_`,
/// `MS_`, `AS_`, `GS_`, `HS_`, `DS_` at its start or after `:` or `_`) is it,
/// one with a `:` before one without. `None` if there is none.
pub(crate) fn shader_name(container: &[u8]) -> Option<String> {
    let name_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b':' || b == b'.';
    let has_stage = |run: &[u8]| {
        const STAGES: [&[u8]; 8] = [b"CS_", b"PS_", b"VS_", b"MS_", b"AS_", b"GS_", b"HS_", b"DS_"];
        (0..run.len()).any(|at| {
            (at == 0 || run[at - 1] == b':' || run[at - 1] == b'_') && STAGES.iter().any(|s| run[at..].starts_with(s))
        })
    };
    let mut best: Option<(u8, &[u8])> = None;
    let mut at = 0;
    while at < container.len() {
        if !name_byte(container[at]) {
            at += 1;
            continue;
        }
        let start = at;
        while at < container.len() && name_byte(container[at]) {
            at += 1;
        }
        let run = &container[start..at];
        if run.len() < 6 || !has_stage(run) {
            continue;
        }
        let score = if run.contains(&b':') { 2 } else { 1 };
        if best.is_none_or(|(s, _)| score > s) {
            best = Some((score, run));
            if score == 2 {
                break;
            }
        }
    }
    best.map(|(_, run)| String::from_utf8_lossy(&run[..run.len().min(NAME_MAX)]).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shader_name_is_read_out_of_its_container() {
        let mut c = b"DXBC\0\x01\x02junk_ab\0".to_vec();
        c.extend(b"ptfx_PS_Transmission_aba1527f\0\0");
        c.extend(b"alphaResolve:CS_AlphTransmissionPrefilterMip_610a2fad\0tail");
        assert_eq!(shader_name(&c).as_deref(), Some("alphaResolve:CS_AlphTransmissionPrefilterMip_610a2fad"));
        assert_eq!(shader_name(b"\0ptfx_PS_Transmission_aba1527f\0").as_deref(), Some("ptfx_PS_Transmission_aba1527f"));
        assert_eq!(shader_name(b"\0no stage here_PSX\0FOCUS_on\0"), None);
        assert_eq!(shader_name(b""), None);
        let long = [b"x:CS_".as_slice(), &[b'a'; 200]].concat();
        assert_eq!(shader_name(&long).map(|n| n.len()), Some(NAME_MAX));
    }
}
