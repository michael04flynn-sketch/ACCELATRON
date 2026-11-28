//! The device titles get from device creation, laid out as their inlined
//! code expects: the object header, then device fields. Its table starts
//! like the PC device interface (IUnknown, the object methods, then the
//! device methods in PC order); console additions follow. Methods we have
//! not written log their table offset and fail, so a run shows what to
//! write next.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;

use crate::object::{
    self, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, HRESULT, Iid, Object, S_FALSE, S_OK, Table, This,
    guid, guid_text,
};
use crate::{
    descriptor, dxgi, fence, frame, list, pipeline, query, queue, resource, root, signature,
};

/// What D3D returns when none of the requested feature levels is supported.
const UNSUPPORTED: HRESULT = 0x887A_0004_u32 as i32;

/// The device interface id (the same as on PC). Titles also import it as
/// data.
pub static IID: Iid = guid(
    0x189819f1,
    0x1db6,
    0x4b57,
    [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
);

/// The levels the device answers to, as on PC: `ID3D12Device1` to
/// `ID3D12Device8`, and `ID3D12Device11`, which the title creates
/// its device as. Each level's table is the one before plus its methods.
const LEVEL_IIDS: [Iid; 9] = [
    guid(
        0x77acce80,
        0x638e,
        0x4e65,
        [0x88, 0x95, 0xc1, 0xf2, 0x33, 0x86, 0x86, 0x3e],
    ),
    guid(
        0x30baa41e,
        0xb15b,
        0x475c,
        [0xa0, 0xbb, 0x1a, 0xf5, 0xc5, 0xb6, 0x43, 0x28],
    ),
    guid(
        0x81dadc15,
        0x2bad,
        0x4392,
        [0x93, 0xc5, 0x10, 0x13, 0x45, 0xc4, 0xaa, 0x98],
    ),
    guid(
        0xe865df17,
        0xa9ee,
        0x46f9,
        [0xa4, 0x63, 0x30, 0x98, 0x31, 0x5a, 0xa2, 0xe5],
    ),
    guid(
        0x8b4f173b,
        0x2fea,
        0x4b80,
        [0x8f, 0x58, 0x43, 0x07, 0x19, 0x1a, 0xb9, 0x5d],
    ),
    guid(
        0xc70b221b,
        0x40e4,
        0x4a17,
        [0x89, 0xaf, 0x02, 0x5a, 0x07, 0x27, 0xa6, 0xdc],
    ),
    guid(
        0x5c014b53,
        0x68a1,
        0x4b9b,
        [0x8b, 0xd1, 0xdd, 0x60, 0x46, 0xb9, 0x35, 0x8b],
    ),
    guid(
        0x728f1fa2,
        0xea11,
        0x4a9f,
        [0x9b, 0x52, 0x9b, 0x42, 0xa4, 0x84, 0xd5, 0xc9],
    ),
    guid(
        0x5405c344,
        0xd457,
        0x444e,
        [0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39],
    ),
];

/// Whether `iid` names the device: its first interface or a newer level.
pub(crate) fn is_device(iid: *const Iid) -> bool {
    object::is(iid, &[IID]) || object::is(iid, &LEVEL_IIDS)
}

/// The interface version these layouts were checked against (2.4). Both
/// Minecraft (March 2022) and the title (April 2026) pass it.
pub const CHECKED_VERSION: u32 = 0x0002_0004;

/// Feature level 12_2, what the console hardware supports.
const HIGHEST_FEATURE_LEVEL: u32 = 0xc200;

#[repr(C)]
pub struct Device {
    object: Object,
    /// GPU address of a null constant buffer; none yet.
    null_constant_buffer: u64,
    /// Byte 0 non-zero: calls the title would otherwise inline come to the
    /// table. The rest is reserved.
    out_of_line: [u32; 16],
}
const _: () = assert!(size_of::<Device>() == 0x58);

/// One device per process, as on the console.
pub(crate) static DEVICE: Device = Device {
    object: Object::new(&FUNCTIONS),
    null_constant_buffer: 0,
    out_of_line: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
};

pub(crate) fn device() -> This {
    (&raw const DEVICE).cast()
}

/// Device creation: `(adapter, parameters, iid, out)`. The parameters start
/// with the interface version; the rest (ring and scratch sizes, features
/// to leave out) does not matter to us yet.
pub extern "system" fn create(
    _adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if parameters.is_null() || iid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its parameters and an id.
    let (version, iid) = unsafe { (parameters.read(), &*iid) };
    tracing::info!(version = format_args!("{version:#x}"), "D3D12.X device");
    if version != CHECKED_VERSION {
        tracing::warn!(
            version = format_args!("{version:#x}"),
            "device layouts were checked against {CHECKED_VERSION:#x} only"
        );
    }
    if !is_device(iid) {
        tracing::warn!(iid = %guid_text(iid), "device created as an unknown interface");
        return E_NOINTERFACE;
    }
    if out.is_null() {
        return S_FALSE;
    }
    if *iid == LEVEL_IIDS[8] {
        NEWER.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    object::answer(object::DEVICE, iid, Some(device()), out)
}

/// Set when the title creates the device as `ID3D12Device11`. Its lists and
/// queues then have the newer layouts (two more methods each; see
/// `list` and `queue`), although the interface version stays 2.4.
/// shortcut: the creation interface is the only sign of the newer layouts
/// we have (the title, April 2026, versus Minecraft, March 2022);
/// look for a better one if a title breaks the rule.
static NEWER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn newer() -> bool {
    NEWER.load(std::sync::atomic::Ordering::Relaxed)
}

/// The device, or its DXGI side.
extern "system" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = if is_device(iid) {
        Some(this)
    } else if object::is(iid, &dxgi::DEVICE_IIDS) {
        Some(dxgi::device())
    } else {
        None
    };
    object::answer(object::DEVICE, iid, found, out)
}

/// What `D3D12ConfigureVirtualMemoryX` takes and fills in.
#[repr(C)]
pub struct VirtualMemory {
    flags: u32,
    /// GPU page table size in 4 MiB pages.
    page_table_pages: u32,
    /// Memory kept across title processes for the frame buffer.
    preserved_bytes: u32,
    /// Out: the range graphics addresses fall in.
    lowest: u64,
    highest: u64,
}
const _: () = assert!(size_of::<VirtualMemory>() == 0x20);

/// `d3d12_xs!D3D12ConfigureVirtualMemoryX`, called before any graphics
/// allocation. The inputs size console structures we do not have; the
/// range out is all of user space, since GPU addresses are CPU addresses.
pub extern "system" fn configure_virtual_memory(config: *mut VirtualMemory) -> HRESULT {
    // SAFETY: the title passes its configuration (null is tolerated).
    let Some(config) = (unsafe { config.as_mut() }) else {
        return E_INVALIDARG;
    };
    tracing::info!(
        flags = config.flags,
        page_table_pages = config.page_table_pages,
        preserved_bytes = config.preserved_bytes,
        "graphics virtual memory"
    );
    (config.lowest, config.highest) = user_space();
    S_OK
}

fn user_space() -> (u64, u64) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
        // SAFETY: plain data, filled in by the call.
        let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer.
        unsafe { GetSystemInfo(&mut info) };
        (
            info.lpMinimumApplicationAddress as u64,
            info.lpMaximumApplicationAddress as u64,
        )
    }
    #[cfg(not(windows))]
    (0x1_0000, 0x7fff_fffe_ffff)
}

extern "system" fn node_count(_: This) -> u32 {
    1
}

/// Feature query 2: the highest of the requested feature levels we support.
#[repr(C)]
struct FeatureLevels {
    count: u32,
    requested: *const u32,
    highest: u32,
}

/// Feature query 0, what an RDNA 2 GPU reports. The console's layout has
/// one field more than PC's (index 11).
const OPTIONS: [u32; 16] = [
    1,  // double-precision shader operations
    1,  // output-merger logic operations
    2,  // minimum precision: 16-bit
    3,  // tiled resources tier
    3,  // resource binding tier
    1,  // stencil reference from pixel shaders
    1,  // typed UAV loads of more formats
    1,  // rasterizer-ordered views
    3,  // conservative rasterization tier
    40, // GPU address bits per resource
    0,  // 64 KiB standard swizzle
    0,  // console-only field
    0,  // cross-node sharing tier
    0,  // cross-adapter row-major textures
    1,  // viewport and render target index from any stage
    2,  // resource heap tier
];

extern "system" fn check_feature_support(
    _: This,
    feature: u32,
    data: *mut c_void,
    size: u32,
) -> HRESULT {
    const OPTIONS_QUERY: u32 = 0;
    const ARCHITECTURE: u32 = 1;
    const FEATURE_LEVELS: u32 = 2;
    const FORMAT_SUPPORT: u32 = 3;
    const MULTISAMPLE: u32 = 4;
    let expected = match feature {
        OPTIONS_QUERY => size_of_val(&OPTIONS),
        ARCHITECTURE => 16,
        FEATURE_LEVELS => size_of::<FeatureLevels>(),
        FORMAT_SUPPORT => 12,
        MULTISAMPLE => 16,
        _ => {
            tracing::warn!(feature, size, "device feature query not implemented");
            return E_NOTIMPL;
        }
    };
    if data.is_null() || size as usize != expected {
        return E_INVALIDARG;
    }
    match feature {
        OPTIONS_QUERY => {
            // SAFETY: checked size and non-null.
            unsafe { data.cast::<[u32; 16]>().write_unaligned(OPTIONS) };
            S_OK
        }
        ARCHITECTURE => {
            // SAFETY: checked size and non-null.
            let a = unsafe { &mut *data.cast::<[u32; 4]>() };
            if a[0] != 0 {
                return E_INVALIDARG; // one node only
            }
            // Not tile-based; unified, cache-coherent memory.
            a[1..].copy_from_slice(&[0, 1, 1]);
            S_OK
        }
        FORMAT_SUPPORT => {
            // SAFETY: checked size and non-null.
            let q = unsafe { &mut *data.cast::<[u32; 3]>() };
            // shortcut: every use of every format; answer from the host
            // device once there is one.
            q[1] = 0x7fff_ffff;
            q[2] = 0xffff;
            S_OK
        }
        MULTISAMPLE => {
            // SAFETY: checked size and non-null.
            let q = unsafe { &mut *data.cast::<[u32; 4]>() };
            // Format, sample count, flags in; one quality level out for the
            // counts the hardware has.
            q[3] = u32::from(matches!(q[1], 1 | 2 | 4 | 8));
            S_OK
        }
        _ => feature_levels(data),
    }
}

fn feature_levels(data: *mut c_void) -> HRESULT {
    // SAFETY: the caller checked size and non-null.
    let query = unsafe { &mut *data.cast::<FeatureLevels>() };
    if query.requested.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes `count` levels.
    let requested = unsafe { std::slice::from_raw_parts(query.requested, query.count as usize) };
    match requested
        .iter()
        .copied()
        .filter(|&l| l <= HIGHEST_FEATURE_LEVEL)
        .max()
    {
        Some(level) => {
            query.highest = level;
            S_OK
        }
        None => UNSUPPORTED,
    }
}

/// `len` bytes of title memory at `at`; `None` if a page of them is not
/// there. Read with `host::read_into`, which fails instead of faulting: the
/// addresses come out of descriptions whose layout is not documented, and a
/// wrong one must fail the call, not the title's thread.
fn title_bytes(at: usize, len: usize) -> Option<Vec<u8>> {
    if at == 0 {
        return None;
    }
    let mut bytes = vec![0u8; len];
    #[cfg(windows)]
    let there = crate::host::read_into(at as *const u8, &mut bytes);
    #[cfg(not(windows))]
    let there = {
        // SAFETY: no title runs here; tests pass memory of their own.
        unsafe { std::ptr::copy_nonoverlapping(at as *const u8, bytes.as_mut_ptr(), len) };
        true
    };
    there.then_some(bytes)
}

/// A pipeline creation call of method `slot` fails: `out` is null, as the
/// title expects of a failure. Returns how many calls of that method have
/// failed so far.
fn no_pipeline(slot: usize, out: *mut This) -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static CALLS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    if !out.is_null() {
        // SAFETY: the title's out pointer (a local of its own).
        unsafe { *out = std::ptr::null() };
    }
    CALLS[usize::from(slot == 0x218)].fetch_add(1, Ordering::Relaxed) + 1
}

/// Whether a method's `calls`-th failure gets a line in the log: the first
/// four, then every power of two.
fn logged(calls: u32) -> bool {
    calls <= 4 || calls.is_power_of_two()
}

/// Sixteen 64-bit words of a pipeline description, and of what its first
/// word points at, for the log (neither pointer is known to be mapped).
fn description_words(desc: *const u8) -> (Option<Vec<u64>>, Option<Vec<u64>>) {
    let words = |at: usize| -> Option<Vec<u64>> {
        let bytes = title_bytes(at, 128)?;
        Some(
            bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|w| u64::from_le_bytes(*w))
                .collect(),
        )
    };
    let description = words(desc as usize);
    let first = description.as_ref().and_then(|w| words(w[0] as usize));
    (description, first)
}

/// Device method 0x1c8. The title calls it (title+0x2477578) as `(this,
/// description, interface id, out)`, asks for `ID3D12PipelineState`, and on
/// success keeps the object `out` names and draws with it; on failure it
/// goes without that pipeline, silently. What the description holds is not
/// known: the call fails as it always did, with `out` null, and the first
/// ones log the description's words and what its first word points at, so
/// that the method can be written (as 0x218 was from such lines:
/// [`create_compute_from_pieces`]).
/// shortcut: not implemented. Answering `S_OK` here without making the
/// pipeline would hand the title whatever its stack held as an object.
extern "system" fn unknown_pipeline<const SLOT: usize>(
    _: This,
    desc: *const u8,
    _iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let calls = no_pipeline(SLOT, out);
    // Which programs the title goes without, by name (`crate::insight`),
    // and what it asked for, in the pipeline catalog (`crate::pieces`).
    #[cfg(windows)]
    crate::insight::drops::unmade(SLOT, desc as usize);
    #[cfg(windows)]
    crate::pieces::refused(SLOT as u16, desc as usize, "refused");
    if logged(calls) {
        let (description, first) = description_words(desc);
        tracing::warn!(
            slot = format_args!("{:#x}", SLOT),
            calls,
            description = format_args!("{description:x?}"),
            first_points_at = format_args!("{first:x?}"),
            "a pipeline creation method that is not implemented: the title goes without this pipeline"
        );
    }
    E_NOTIMPL
}

/// The kinds of an `FSPX` blob's pieces, as
/// `victory_shader::native::fspx_program` reads them.
const FSPX_REGISTERS: u32 = 0;
const FSPX_PIPELINE: u32 = 1;
const FSPX_CODE: u32 = 6;
const FSPX_PROGRAM: u32 = 7;
/// What a compute program's pipeline registers take: thread-group size,
/// flags, `COMPUTE_PGM_RSRC1` and `COMPUTE_PGM_RSRC2` end there.
const COMPUTE_REGISTERS: usize = 0x1c;
/// The program metadata's header, and where in it the code's dwords are
/// counted.
const PROGRAM_HEADER: usize = 0x18;
const PROGRAM_CODE_DWORDS: usize = 8;
/// The most that is read of a piece: a size past these is taken for
/// something other than a size.
const MAX_METADATA: usize = 1 << 20;
const MAX_CODE: usize = 16 << 20;

/// `pieces` (kind, bytes) as an `FSPX` blob: the name, version 1, the count
/// of pieces and the blob's size; an entry of 16 bytes for each (kind,
/// offset, size, 0); then the pieces, each from a multiple of four bytes.
pub(crate) fn fspx(pieces: &[(u32, &[u8])]) -> Vec<u8> {
    let mut at = 0x10 + 0x10 * pieces.len();
    let mut blob = b"FSPX".to_vec();
    blob.extend_from_slice(&1u32.to_le_bytes());
    blob.extend_from_slice(&(pieces.len() as u32).to_le_bytes());
    // The size, once it is known.
    blob.extend_from_slice(&[0; 4]);
    for &(kind, bytes) in pieces {
        for word in [kind, at as u32, bytes.len() as u32, 0] {
            blob.extend_from_slice(&word.to_le_bytes());
        }
        at += bytes.len().next_multiple_of(4);
    }
    for &(_, bytes) in pieces {
        blob.extend_from_slice(bytes);
        blob.resize(blob.len().next_multiple_of(4), 0);
    }
    let size = (blob.len() as u32).to_le_bytes();
    blob[12..16].copy_from_slice(&size);
    blob
}

/// A shader container with `fspx` as its one part, `ACCC`: the form in
/// which such a program reaches the other compute pipeline methods. The
/// digest stays zero: a container's is its compiler's, and the pieces carry
/// none.
fn accc_container(fspx: &[u8]) -> Vec<u8> {
    // The header, then one part offset; the part's name and size before it.
    let part = 0x20 + 4;
    let total = part + 8 + fspx.len();
    let mut container = Vec::with_capacity(total);
    container.extend_from_slice(b"DXBC");
    container.extend_from_slice(&[0; 16]);
    // Version 1.0.
    container.extend_from_slice(&[1, 0, 0, 0]);
    for word in [total as u32, 1, part as u32] {
        container.extend_from_slice(&word.to_le_bytes());
    }
    container.extend_from_slice(b"ACCC");
    container.extend_from_slice(&(fspx.len() as u32).to_le_bytes());
    container.extend_from_slice(fspx);
    container
}

/// What device method 0x218 is called with ([`create_compute_from_pieces`]
/// has the layout): its root signature, and its four pieces put together as
/// a shader container; or why they are not a compute program.
fn compute_pieces(desc: *const u8) -> Result<(This, Vec<u8>), String> {
    // The root signature, then an address and a size for each piece.
    let head = title_bytes(desc as usize, 8 * 9).ok_or("the description cannot be read")?;
    let words: Vec<usize> = head
        .as_chunks::<8>()
        .0
        .iter()
        .map(|w| u64::from_le_bytes(*w) as usize)
        .collect();
    let piece = |n: usize| (words[1 + 2 * n], words[2 + 2 * n]);
    let (registers, pipeline_meta, code, program_meta) = (piece(0), piece(1), piece(2), piece(3));
    if registers.1 != COMPUTE_REGISTERS {
        return Err(format!(
            "{:#x} bytes of pipeline registers, where a compute program has {COMPUTE_REGISTERS:#x}",
            registers.1
        ));
    }
    if !(PROGRAM_HEADER..=MAX_METADATA).contains(&program_meta.1) || pipeline_meta.1 > MAX_METADATA
    {
        return Err(format!(
            "metadata of {:#x} and {:#x} bytes",
            pipeline_meta.1, program_meta.1
        ));
    }
    let read = |(at, size): (usize, usize), what: &str| {
        title_bytes(at, size).ok_or_else(|| format!("the {what} cannot be read"))
    };
    let registers = read(registers, "pipeline registers")?;
    let program_meta = read(program_meta, "program metadata")?;
    // The metadata counts the code's dwords. What the description gives the
    // code beyond them is padding (its sizes are multiples of 64 bytes).
    let mut dwords = [0; 4];
    dwords.copy_from_slice(&program_meta[PROGRAM_CODE_DWORDS..PROGRAM_CODE_DWORDS + 4]);
    let dwords = u32::from_le_bytes(dwords) as usize;
    if dwords == 0 || 4 * dwords > code.1.min(MAX_CODE) {
        return Err(format!(
            "{dwords:#x} dwords of code by the program metadata, {:#x} bytes by the description",
            code.1
        ));
    }
    let code = read((code.0, 4 * dwords), "code")?;
    // The pipeline metadata is not read by the translator; a program
    // without one is as good.
    let pipeline_meta = match pipeline_meta.1 {
        0 => Vec::new(),
        _ => read(pipeline_meta, "pipeline metadata")?,
    };
    let pieces: Vec<(u32, &[u8])> = [
        (FSPX_REGISTERS, registers.as_slice()),
        (FSPX_PIPELINE, pipeline_meta.as_slice()),
        (FSPX_CODE, code.as_slice()),
        (FSPX_PROGRAM, program_meta.as_slice()),
    ]
    .into_iter()
    .filter(|(_, bytes)| !bytes.is_empty())
    .collect();
    let blob = fspx(&pieces);
    // Taken only if it reads as the program it is thought to be.
    let program = victory_shader::native::fspx_program(&blob)
        .map_err(|e| format!("the pieces are not a compute program ({e})"))?;
    tracing::debug!(
        code = program.code.len(),
        views = program.used.len(),
        wave64 = program.wave64,
        "a compute program from its pieces"
    );
    Ok((words[0] as This, accc_container(&blob)))
}

/// `VICTORY_PRECOMPILED_COMPUTE=1`: device method 0x218 makes pipelines of
/// the pieces it is given ([`make_from_pieces`]). Off by default. The
/// callers other forks found are the AMD upscaler's (project-flamingo,
/// victory-leafy, which decline them too), and the upscaler's translated
/// console passes were measured slow on NVIDIA cards (ProjectReCity: 254 ms
/// of card time a frame on an RTX 3060 Ti), while the title's own fallback
/// was faster (flamingo: 2 fps more). Declined, the title takes that
/// fallback.
fn compute_pieces_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PRECOMPILED_COMPUTE").is_some_and(|v| v == "1"))
}

/// The first bytes of piece `n` of a description, as hex, for the log;
/// empty if they cannot be read.
fn piece_head(words: Option<&[u64]>, n: usize) -> String {
    let Some(words) = words else {
        return String::new();
    };
    let (at, size) = (words[1 + 2 * n] as usize, words[2 + 2 * n] as usize);
    title_bytes(at, size.clamp(1, 64))
        .unwrap_or_default()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A compute description as far as [`pipeline::create_compute`] reads it
/// (PC's): the root signature, then the shader container.
#[repr(C)]
struct ComputeDesc {
    root: This,
    container: *const u8,
    size: usize,
}
const _: () = assert!(size_of::<ComputeDesc>() == size_of::<pipeline::ComputeHead>());

/// Device method 0x218. The title calls it (title+0x24800d5) as `(this,
/// description, interface id, out)`, asks for `ID3D12PipelineState`, and on
/// success keeps the object `out` names and draws with it; on failure it
/// goes without that pipeline, silently.
///
/// The description is not PC's. After the root signature it has four
/// pieces of one compute program, each an address and a size, where PC's
/// has a shader container (read off the words the first failing calls
/// logged: four descriptions, a run of 2026-11-26):
///
/// ```text
/// +0x00 the root signature
/// +0x08 pipeline registers: 0x1c B
/// +0x18 pipeline metadata: 0x14 B
/// +0x28 code: 0x180 to 0x2c0 B, in memory of its own aligned to 256 B
/// +0x38 program metadata: 0x18 B and 8 to 14 records of 32 B
/// +0x48 two addresses and a 64-bit word, other ones for each pipeline
/// ```
///
/// Those are the pieces of an `ACCC` part's `FSPX` blob, its kinds 0, 1, 6
/// and 7 in that order (`victory_shader::native::fspx_program`): a program
/// another compiler made, which reaches the other compute methods whole, in
/// a container. So the pieces are put together as such a container, and the
/// pipeline is made of it as of any other ([`pipeline::create_compute`]):
/// shared by content, translated on first use.
///
/// Other forks read the same layout: project-flamingo names the method
/// `DeserializeComputePipelineStateX`, victory-leafy builds the pipelines
/// behind `VICTORY_LOOSE_PIPELINES=1`.
///
/// By default the call is declined, as before it was written: the title
/// then takes its own fallback ([`compute_pieces_on`] says why). Once, the
/// log says so at info level, where it used to warn at every call.
extern "system" fn create_compute_from_pieces(
    this: This,
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if compute_pieces_on() {
        return make_from_pieces(this, desc, iid, out);
    }
    no_pipeline(0x218, out);
    #[cfg(windows)]
    crate::pieces::refused(0x218, desc as usize, "declined");
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::info!(
            "device method 0x218 (precompiled compute programs, the AMD upscaler's): declined, so the title takes its own fallback; VICTORY_PRECOMPILED_COMPUTE=1 builds them"
        );
    }
    E_NOTIMPL
}

/// Device method 0x218 with `VICTORY_PRECOMPILED_COMPUTE=1`: a compute
/// pipeline made of the pieces ([`create_compute_from_pieces`] has the
/// layout).
///
/// shortcut: only the sizes of the pieces were seen, not what they hold.
/// They are taken if they read as such a program (`fspx_program` parses
/// them: the code's size by the metadata, records of known kinds); what
/// does not fails as the method always did, and the first such calls log
/// why, with the first bytes of each piece. The words from +0x48 on are
/// not read.
fn make_from_pieces(this: This, desc: *const u8, iid: *const Iid, out: *mut This) -> HRESULT {
    let (root, container) = match compute_pieces(desc) {
        Ok(found) => found,
        Err(why) => {
            let calls = no_pipeline(0x218, out);
            #[cfg(windows)]
            crate::pieces::refused(0x218, desc as usize, "pieces-not-understood");
            if logged(calls) {
                let (description, first) = description_words(desc);
                let head = |n: usize| piece_head(description.as_deref(), n);
                tracing::warn!(
                    slot = format_args!("0x218"),
                    calls,
                    why = %why,
                    description = format_args!("{description:x?}"),
                    first_points_at = format_args!("{first:x?}"),
                    registers = %head(0),
                    pipeline = %head(1),
                    code = %head(2),
                    program = %head(3),
                    "the pieces of a compute program that are not understood: the title goes without this pipeline"
                );
            }
            return E_NOTIMPL;
        }
    };
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::info!("compute pipelines from the pieces of programs (device method 0x218)");
    }
    let whole = ComputeDesc {
        root,
        container: container.as_ptr(),
        size: container.len(),
    };
    pipeline::create_compute_from_pieces(this, (&raw const whole).cast(), iid, out)
}

/// The host device's state: the console's device is removed when the host's is
/// (VIctory 13185f5: the default answer, E_NOTIMPL, reads as a lost device).
extern "system" fn removed_reason(_: This) -> HRESULT {
    #[cfg(windows)]
    if let Some(host) = crate::host::host() {
        // SAFETY: a plain query.
        if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
            return e.code().0;
        }
    }
    S_OK
}

/// IUnknown 3, object methods 4, device methods 76 (0x18-0x290), then the
/// methods `ID3D12Device1` to `ID3D12Device8` add, in order: 3, 1, 3, 6, 9,
/// 1, 2, 9 (0x298-0x3a0, the console's own among them), then those of
/// `ID3D12Device9` to `ID3D12Device11`, whose console layout is unknown.
/// Every slot exists so that a call to one we have not written logs it.
static FUNCTIONS: Table<160> = {
    let mut f = object::d3d12_object(object::missing_table::<{ object::DEVICE }, 160>());
    f[0] = query_interface as *const (); // 0x00
    f[7] = node_count as *const (); // 0x38
    f[8] = queue::create as *const (); // 0x40
    f[9] = list::create_allocator as *const (); // 0x48
    f[12] = list::create_list as *const (); // 0x60
    f[10] = pipeline::create_graphics as *const (); // 0x50
    f[11] = pipeline::create_compute as *const (); // 0x58
    f[13] = check_feature_support as *const (); // 0x68
    f[14] = descriptor::create_heap as *const (); // 0x70
    f[15] = descriptor::increment_size as *const (); // 0x78
    f[16] = root::create as *const (); // 0x80
    f[17] = descriptor::create_cbv as *const (); // 0x88
    f[18] = descriptor::create_srv as *const (); // 0x90
    f[19] = descriptor::create_uav as *const (); // 0x98
    f[20] = descriptor::create_rtv as *const (); // 0xa0
    f[21] = descriptor::create_dsv as *const (); // 0xa8
    f[22] = descriptor::create_sampler as *const (); // 0xb0
    f[23] = descriptor::copy as *const (); // 0xb8
    f[24] = descriptor::copy_simple as *const (); // 0xc0
    f[25] = resource::allocation_info as *const (); // 0xc8
    f[26] = resource::custom_heap_properties as *const (); // 0xd0
    f[27] = resource::create_committed as *const (); // 0xd8
    f[28] = resource::create_heap as *const (); // 0xe0
    f[29] = resource::create_placed as *const (); // 0xe8
    f[36] = fence::create as *const (); // 0x120
    f[37] = removed_reason as *const (); // 0x128
    f[38] = resource::copyable_footprints as *const (); // 0x130
    f[39] = query::create as *const (); // 0x138
    f[41] = signature::create as *const (); // 0x148
    f[48] = queue::create_x as *const (); // 0x180
    f[57] = unknown_pipeline::<0x1c8> as *const (); // 0x1c8
    f[61] = descriptor::create_sampler_x as *const (); // 0x1e8
    f[62] = pipeline::create_compute_x as *const (); // 0x1f0
    f[67] = create_compute_from_pieces as *const (); // 0x218
    f[69] = object::ignore as *const (); // 0x228 debug error filter
    f[70] = descriptor::create_placed_srv as *const (); // 0x230
    f[71] = descriptor::create_placed_uav as *const (); // 0x238
    f[73] = list::create_list_x as *const (); // 0x248
    f[74] = resource::register_page_pool as *const (); // 0x250
    f[75] = resource::unregister_page_pool as *const (); // 0x258
    // CreateCommittedResourceX: its description is PC's plus DCC options,
    // which we have no use for (the AMD upscaler's, on Series S).
    f[76] = resource::create_committed as *const (); // 0x260
    f[78] = frame::set_interval as *const (); // 0x270
    f[79] = frame::schedule as *const (); // 0x278
    f[80] = frame::wait as *const (); // 0x280
    f[81] = frame::statistics as *const (); // 0x288
    f[86] = pipeline::create_stream as *const (); // 0x2b0
    f[108] = resource::allocation_info2 as *const (); // 0x360
    f[127] = resource::create_committed3 as *const (); // 0x3f8
    f[133] = resource::create_at_address as *const (); // 0x428
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;

    fn create_as(iid: &Iid) -> (HRESULT, This) {
        let version = CHECKED_VERSION;
        let mut device = std::ptr::null();
        let hr = create(std::ptr::null(), &version, iid, &mut device);
        (hr, device)
    }

    #[test]
    fn creation_hands_out_the_device() {
        let (hr, device) = create_as(&IID);
        assert_eq!(hr, S_OK);
        assert_eq!(device, super::device());
        // The title tests byte 0x18 before inlining a device call.
        // SAFETY: the device is 0x58 bytes.
        assert_ne!(unsafe { device.cast::<u8>().add(0x18).read() }, 0);
        assert_eq!(create_as(&[0; 16]).0, E_NOINTERFACE);
        assert_eq!(
            slot::<extern "system" fn(This) -> u32>(device, 0x38)(device),
            1
        );
        let missing = slot::<extern "system" fn() -> HRESULT>(device, 0xf0);
        assert_eq!(missing(), E_NOTIMPL);
    }

    #[test]
    fn newer_device_levels_are_the_same_device() {
        // ID3D12Device11, as the title asks for it.
        let (hr, device) = create_as(&LEVEL_IIDS[8]);
        assert_eq!((hr, device), (S_OK, super::device()));
        let mut same = std::ptr::null();
        assert_eq!(query_interface(device, &LEVEL_IIDS[4], &mut same), S_OK);
        assert_eq!(same, device);
        // A Device8 method we have not written fails without crashing.
        let missing = slot::<extern "system" fn() -> HRESULT>(device, 0x3a0);
        assert_eq!(missing(), E_NOTIMPL);
    }

    /// A device child, and the DXGI device, hand out the device as any
    /// interface the device itself answers to.
    #[test]
    fn the_device_is_found_at_every_level_through_others() {
        type Get = extern "system" fn(This, *const Iid, *mut This) -> HRESULT;
        let fence_iid = &crate::fence::FENCE_IIDS[0];
        let mut fence = std::ptr::null();
        assert_eq!(
            crate::fence::create(std::ptr::null(), 0, 0, fence_iid, &mut fence),
            S_OK
        );
        let get_device = slot::<Get>(fence, 0x38);
        let dxgi = dxgi::device();
        let query = slot::<Get>(dxgi, 0);
        for iid in std::iter::once(&IID).chain(&LEVEL_IIDS) {
            let mut found = std::ptr::null();
            assert_eq!(get_device(fence, iid, &mut found), S_OK, "{iid:02x?}");
            assert_eq!(found, device());
            let mut found = std::ptr::null();
            assert_eq!(query(dxgi, iid, &mut found), S_OK, "{iid:02x?}");
            assert_eq!(found, device());
        }
        // What the device is not, it is not through them either.
        let mut found = device();
        assert_eq!(get_device(fence, fence_iid, &mut found), E_NOINTERFACE);
        assert!(found.is_null());
        slot::<extern "system" fn(This) -> u32>(fence, 0x10)(fence);
    }

    /// The host's: a fence's `GetDevice` for `ID3D12Device5`.
    #[cfg(windows)]
    #[test]
    fn the_hosts_children_hand_out_newer_device_levels() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_FENCE_FLAG_NONE, ID3D12Device5, ID3D12Fence,
        };
        let Some(host) = crate::host::host() else {
            return; // no host GPU here
        };
        // SAFETY: plain calls on the host device and its fence.
        unsafe {
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mut device: Option<ID3D12Device5> = None;
            assert!(fence.GetDevice(&mut device).is_ok());
            assert!(device.is_some());
        }
    }

    #[test]
    fn virtual_memory_configuration_reports_user_space() {
        let mut config = VirtualMemory {
            flags: 0,
            page_table_pages: 7,
            preserved_bytes: 0,
            lowest: 0,
            highest: 0,
        };
        assert_eq!(configure_virtual_memory(&mut config), S_OK);
        assert!(0 < config.lowest && config.lowest < config.highest);
        let heap = Box::new(0u8);
        assert!((config.lowest..=config.highest).contains(&(&raw const *heap as u64)));
        assert_eq!(configure_virtual_memory(std::ptr::null_mut()), E_INVALIDARG);
    }

    #[test]
    fn feature_levels_pick_the_highest_supported() {
        type Check = extern "system" fn(This, u32, *mut c_void, u32) -> HRESULT;
        let device = device();
        let check = slot::<Check>(device, 0x68);
        let query = |levels: &[u32], size| {
            let mut query = FeatureLevels {
                count: levels.len() as u32,
                requested: levels.as_ptr(),
                highest: 0,
            };
            let hr = check(device, 2, (&raw mut query).cast(), size);
            (hr, query.highest)
        };
        let levels = [0xb000, 0xb100, 0xc000, 0xc100, 0xd000];
        assert_eq!(query(&levels, 0x18), (S_OK, 0xc100));
        assert_eq!(query(&levels, 0x10).0, E_INVALIDARG);
        assert_eq!(query(&levels[4..], 0x18).0, UNSUPPORTED);
    }

    /// The four pieces of a compute program as method 0x218 gets them:
    /// pipeline registers (8x8x1 threads, waves of 32 lanes, 5 user SGPRs),
    /// pipeline metadata, three instructions padded to 64 bytes, and program
    /// metadata that counts them and has two records: a view the code reads
    /// (a shader resource in a table, root parameter 1) and the closing hash.
    fn program_pieces() -> [Vec<u8>; 4] {
        let mut registers = vec![0u8; 0x1c];
        for (at, half) in [(0x0c, 8u16), (0x0e, 8), (0x10, 1), (0x12, 1 << 4)] {
            registers[at..at + 2].copy_from_slice(&half.to_le_bytes());
        }
        registers[0x18..].copy_from_slice(&(5u32 << 1).to_le_bytes());
        // s_nop, s_nop, s_endpgm.
        let mut code: Vec<u8> = [0xbf80_0000u32, 0xbf80_0000, 0xbf81_0000]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        code.resize(0x40, 0);
        let mut program = vec![0u8; 0x18 + 2 * 32];
        let size = program.len() as u32;
        let mut put =
            |at: usize, bytes: &[u8]| program[at..at + bytes.len()].copy_from_slice(bytes);
        put(0, &0x403u32.to_le_bytes());
        put(4, &(size - 0x14).to_le_bytes());
        put(8, &3u32.to_le_bytes());
        put(20, &[0x40, 2, 1, 0]);
        // The view: tag, type and root type, table offset, register t4, a
        // 2D view; 8 dwords, user-data dword 2, root parameter 1.
        put(0x18, &0x41u32.to_le_bytes());
        put(0x1c, &[0, 3, 0, 0]);
        put(0x24, &4u32.to_le_bytes());
        put(0x28, &4u32.to_le_bytes());
        put(0x2c, &[8, 2, 1, 0]);
        put(0x30, &u32::MAX.to_le_bytes());
        put(0x38, &0x43u32.to_le_bytes());
        [registers, vec![7u8; 0x14], code, program]
    }

    /// What the title passes method 0x218 for `pieces`: no root signature
    /// (none is read), each piece's address and size, and words of its own.
    fn pieces_description(pieces: &[Vec<u8>; 4]) -> [usize; 16] {
        let mut words = [0usize; 16];
        for (n, piece) in pieces.iter().enumerate() {
            words[1 + 2 * n] = piece.as_ptr() as usize;
            words[2 + 2 * n] = piece.len();
        }
        words
    }

    #[test]
    fn pieces_of_a_compute_program_become_a_container() {
        use victory_shader::native::{ComputeIo, StageIo};
        use victory_shader::{Container, FourCC, HwStage};
        let mut pieces = program_pieces();
        let description = pieces_description(&pieces);
        let (root, container) = compute_pieces(description.as_ptr().cast()).unwrap();
        assert!(root.is_null());
        let c = Container::parse(&container).unwrap();
        let part = c.part(FourCC::ACCC).unwrap();
        let programs = victory_shader::native_programs(part.data).unwrap();
        assert_eq!(programs.len(), 1);
        let p = &programs[0];
        assert_eq!((p.stage, p.wave64, p.vgprs), (HwStage::Cs, false, 8));
        // The code as the metadata counts it, without the padding.
        assert_eq!(p.code, pieces[2][..12]);
        assert_eq!(
            p.io,
            StageIo::Cs(ComputeIo {
                rsrc2: 10,
                threads: [8, 8, 1]
            })
        );
        assert_eq!((p.used.len(), p.layout.len()), (1, 1));
        assert_eq!((p.used[0].lower_bound, p.used[0].slot), (4, 1));

        // More code by the metadata than the description has, and registers
        // that are not a compute program's: no container.
        pieces[3][8] = 0x11;
        let description = pieces_description(&pieces);
        assert!(compute_pieces(description.as_ptr().cast()).is_err());
        pieces[3][8] = 3;
        pieces[0].push(0);
        let description = pieces_description(&pieces);
        assert!(compute_pieces(description.as_ptr().cast()).is_err());
        assert!(compute_pieces(std::ptr::null()).is_err());
    }

    /// ID3D12PipelineState, as the title asks.
    const PIPELINE_STATE: Iid = guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    );

    #[test]
    fn method_0x218_declines_by_default() {
        type Create = extern "system" fn(This, *const u8, *const Iid, *mut This) -> HRESULT;
        if compute_pieces_on() {
            return; // turned on here (VICTORY_PRECOMPILED_COMPUTE=1)
        }
        let device = device();
        let pieces = program_pieces();
        let description = pieces_description(&pieces);
        let mut none = device;
        let create = slot::<Create>(device, 0x218);
        assert_eq!(
            create(
                device,
                description.as_ptr().cast(),
                &PIPELINE_STATE,
                &mut none
            ),
            E_NOTIMPL
        );
        assert!(none.is_null());
    }

    #[test]
    fn method_0x218_makes_a_pipeline_of_the_pieces_of_a_compute_program() {
        let pipeline_state = PIPELINE_STATE;
        let device = device();
        let create = make_from_pieces;
        let mut pieces = program_pieces();
        let description = pieces_description(&pieces);
        let mut made = std::ptr::null();
        assert_eq!(
            create(
                device,
                description.as_ptr().cast(),
                &pipeline_state,
                &mut made
            ),
            S_OK
        );
        assert!(!made.is_null());
        assert_eq!(slot::<extern "system" fn(This) -> u32>(made, 0x10)(made), 0);

        // A record of a kind that is not known: the call fails as the method
        // always did, with no object.
        pieces[3][0x38] = 0x7f;
        let description = pieces_description(&pieces);
        let mut none = device;
        assert_eq!(
            create(
                device,
                description.as_ptr().cast(),
                &pipeline_state,
                &mut none
            ),
            E_NOTIMPL
        );
        assert!(none.is_null());
    }
}
