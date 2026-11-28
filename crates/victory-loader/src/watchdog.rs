//! The title's watchdog off (`VICTORY_NO_WATCHDOG=1`, off by default).
//!
//! The title's watchdog thread ends the process on purpose when its main
//! thread has not advanced for about 30 one-second ticks: a first start that
//! makes thousands of pipelines, or a slow card, can stall it that long.
//! Copied from codec-d/cool_fox's port of vitutu1/victory-perf
//! `crates/victory-loader/src/hooks.rs`, which ported it from
//! ZigZagBoi1/ScarlettPort (`runtime/victory`, GPL-3.0-or-later); the render
//! scale and upscaler levers of that file are left out here (this fork has
//! its own in `resolution`). Only offsets and short byte signatures of the
//! 1.0.2.1 executable live here; every patch checks the build's hash and the
//! exact bytes it replaces, and does nothing otherwise.

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// First 16 hex digits of the BLAKE3 of the 1.0.2.1 executable.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

/// The switch.
pub(crate) const NO_WATCHDOG_ENV: &str = "VICTORY_NO_WATCHDOG";

/// Whether the switch is on (set, and not `0`).
pub(crate) fn asked() -> bool {
    std::env::var_os(NO_WATCHDOG_ENV).is_some_and(|v| v != "0")
}

/// One code patch: `rva` must hold exactly `expect` before `new` is written.
struct Patch {
    what: &'static str,
    rva: usize,
    expect: &'static [u8],
    new: &'static [u8],
}

/// Two places end the process: the handler the watchdog calls (`mov dword
/// ptr [0], imm32`) and, when the handler returns or is unset, a fallback
/// right after the call (`mov dword ptr [0], 0; int3`). Jumping over the
/// whole block returns the loop to its normal path; the second patch makes
/// the handler harmless if something else calls it.
const WATCHDOG: &[Patch] = &[
    Patch {
        what: "watchdog: skip the call and the fallback fault",
        rva: 0x2215c27,
        // mov rax, [rip + disp32] (the handler pointer)
        expect: &[0x48, 0x8B, 0x05, 0x1A, 0x07, 0xFA, 0x04],
        // jmp +0x18 (to the loop's normal continuation), then NOPs
        new: &[0xEB, 0x18, 0x90, 0x90, 0x90, 0x90, 0x90],
    },
    Patch {
        what: "watchdog: handler's deliberate fault",
        rva: 0x23cf683,
        expect: &[0xC7, 0x04, 0x25, 0, 0, 0, 0, 0x21, 0xD4, 0x8B, 0x4D],
        // an eleven-byte NOP
        new: &[0x66, 0x66, 0x2E, 0x0F, 0x1F, 0x84, 0, 0, 0, 0, 0],
    },
];

/// Applies the patches whose bytes match. Returns how many applied.
///
/// # Safety
/// `base` is the mapped image whose original BLAKE3 is `hash`, and no title
/// code is running yet.
pub(crate) unsafe fn disarm(base: usize, hash: &blake3::Hash) -> usize {
    if !hash.to_hex().starts_with(BUILD_1_0_2_1) {
        tracing::info!("title watchdog: not the 1.0.2.1 executable; left as it is");
        return 0;
    }
    WATCHDOG
        .iter()
        // SAFETY: forwarded from this function's contract.
        .filter(|p| unsafe { apply(base, p) })
        .count()
}

/// Writes `p` if its bytes are the expected ones.
///
/// # Safety
/// As [`disarm`].
unsafe fn apply(base: usize, p: &Patch) -> bool {
    let at = (base + p.rva) as *mut u8;
    // SAFETY: the offset is inside the mapped .text of this exact build.
    let now = unsafe { std::slice::from_raw_parts(at, p.expect.len()) };
    if now != p.expect || p.new.len() != p.expect.len() {
        tracing::warn!(what = p.what, "title watchdog: skipped, the bytes are not the expected ones");
        return false;
    }
    let mut old = 0;
    // SAFETY: changing the protection of those bytes only, restored below.
    if unsafe { VirtualProtect(at as _, p.new.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return false;
    }
    // SAFETY: writable now; the bytes are the ones checked above.
    unsafe {
        std::ptr::copy_nonoverlapping(p.new.as_ptr(), at, p.new.len());
        VirtualProtect(at as _, p.new.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as _, p.new.len());
    }
    tracing::info!(what = p.what, "title watchdog: patched");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_patch_keeps_its_length() {
        for p in WATCHDOG {
            assert_eq!(p.expect.len(), p.new.len(), "{}", p.what);
        }
    }

    #[test]
    fn another_build_is_left_alone() {
        let hash = blake3::hash(b"not the title");
        // SAFETY: the hash does not match, so nothing at `base` is read.
        assert_eq!(unsafe { disarm(0, &hash) }, 0);
    }

    #[test]
    fn zero_turns_it_off() {
        // (Only the parsing: the switch itself is the process's.)
        let on = |v: &str| v != "0";
        assert!(on("1") && !on("0"));
    }
}
