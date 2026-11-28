//! Intel XeSS super resolution as the host's FidelityFX provider (`VICTORY_XESS_DIR`).
//!
//! The title calls the FidelityFX API (`ffxCreateContext`, `ffxDispatch`, ...). The host answers those calls
//! (`fidelityfx.rs`: it turns the console's command list and resources into the host's) and hands them on
//! to a provider with the five functions of a FidelityFX DLL. Here the provider is made of Intel's XeSS
//! library (`libxess.dll` of the XeSS SDK, which is Intel's download and is not in this repository): a
//! create call makes and initialises a XeSS context for the sizes and flags of the title's upscaler, a
//! dispatch records XeSS's commands into the host list from the dispatch's colour, depth, motion vectors,
//! reactive mask, jitter and reset flag, and the output is the title's own output texture.
//!
//! The mapping of what the title says to what XeSS wants:
//! - sizes: the output is the context's largest output, the quality setting the nearest of XeSS's factors to
//!   the ratio of the context's largest sizes (1.5 quality, 1.7 balanced, 2 performance, 3 ultra performance);
//!   each dispatch gives its own input size;
//! - flags: motion vectors at display size, inverted depth and no HDR are the title's flags as they are;
//!   motion vectors that still hold the jitter are XeSS's "jittered" flag; exposure is XeSS's own
//!   (automatic) so that the title's exposure texture, a different thing, is not misread;
//! - jitter, the motion-vector scale and the history reset pass through (XeSS's jitter and velocity scales).
//!
//! Not measured against the title's own upscaler yet: see `docs/intel-arc.md`.

use std::ffi::{CStr, c_void};
use std::path::Path;
use std::ptr::null_mut;
use std::sync::OnceLock;

use super::{
    CREATE_UPSCALE, CreateUpscale, DispatchUpscale, GET_PROVIDER_VERSION, GET_RENDER_RESOLUTION, GET_VERSIONS, HOST_BACKEND,
    Header, Host, Library, MEMORY_USAGE_WITH_DEVICE, OK, PARAMETER, ProviderVersion, UNKNOWN_TYPE,
};

/// What the provider says its version is: the host's FidelityFX code checks for the name it asked for.
const NAME: &CStr = c"4.1.2 (Intel XeSS)";
/// The version id of this provider (any: the host asks for it by id).
const ID: u64 = 0x5845_5353;
/// The ratio query (FidelityFX SDK, upscale: a quality mode to a scale factor).
const GET_RATIO: u64 = 0x1_0002;
/// The jitter queries: how many phases a sequence has, and the offset of one (the title asks for both every
/// frame to jitter its projection; without the first it divides the frame index by zero: the first XeSS runs).
const GET_JITTER_PHASE_COUNT: u64 = 0x1_0004;
const GET_JITTER_OFFSET: u64 = 0x1_0005;

// XeSS flags (xess.h).
const HIGH_RES_MV: u32 = 1 << 0;
const INVERTED_DEPTH: u32 = 1 << 1;
const RESPONSIVE_PIXEL_MASK: u32 = 1 << 3;
const LDR_INPUT_COLOR: u32 = 1 << 6;
const JITTERED_MV: u32 = 1 << 7;
const ENABLE_AUTOEXPOSURE: u32 = 1 << 8;
// XeSS quality settings (xess.h).
const ULTRA_PERFORMANCE: u32 = 100;
const PERFORMANCE: u32 = 101;
const BALANCED: u32 = 102;
const QUALITY: u32 = 103;
const AA: u32 = 106;
// FidelityFX upscaler flags (the title's).
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTER_CANCELLATION: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;

#[repr(C)]
struct InitParams {
    output: [u32; 2],
    quality: u32,
    init_flags: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
}

#[repr(C)]
struct ExecuteParams {
    color: *mut c_void,
    velocity: *mut c_void,
    depth: *mut c_void,
    exposure_scale_texture: *mut c_void,
    responsive_mask: *mut c_void,
    output: *mut c_void,
    jitter: [f32; 2],
    exposure_scale: f32,
    reset_history: u32,
    input: [u32; 2],
    color_base: [u32; 2],
    velocity_base: [u32; 2],
    depth_base: [u32; 2],
    responsive_base: [u32; 2],
    reserved: [u32; 2],
    output_base: [u32; 2],
    descriptor_heap: *mut c_void,
    descriptor_heap_offset: u32,
}

const _: () = assert!(size_of::<InitParams>() == 64);
const _: () = assert!(size_of::<ExecuteParams>() == 136);

type CreateContext = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32;
type DestroyContext = unsafe extern "C" fn(*mut c_void) -> i32;
type BuildPipelines = unsafe extern "C" fn(*mut c_void, *mut c_void, bool, u32) -> i32;
type Init = unsafe extern "C" fn(*mut c_void, *const InitParams) -> i32;
type Execute = unsafe extern "C" fn(*mut c_void, *mut c_void, *const ExecuteParams) -> i32;
type SetScale = unsafe extern "C" fn(*mut c_void, f32, f32) -> i32;

struct Xess {
    create: CreateContext,
    destroy: DestroyContext,
    build: BuildPipelines,
    init: Init,
    execute: Execute,
    velocity_scale: SetScale,
}

static XESS: OnceLock<Xess> = OnceLock::new();

/// One XeSS context and what it was made for.
struct Instance {
    handle: *mut c_void,
    /// The title's depth runs from 1 at the near plane to 0 at the far one.
    inverted_depth: bool,
}

/// The quality setting whose scale factor is nearest to `ratio` (largest output over largest input).
fn quality_for(ratio: f32) -> u32 {
    // (factor, setting): XeSS 2's factors
    const FACTORS: [(f32, u32); 5] = [(1.0, AA), (1.5, QUALITY), (1.7, BALANCED), (2.0, PERFORMANCE), (3.0, ULTRA_PERFORMANCE)];
    FACTORS
        .iter()
        .min_by(|a, b| (a.0 - ratio).abs().total_cmp(&(b.0 - ratio).abs()))
        .map_or(QUALITY, |f| f.1)
}

/// XeSS's initialisation flags for the title's FidelityFX upscaler flags and whether it gives a reactive mask.
fn init_flags(ffx: u32, reactive: bool) -> u32 {
    let mut flags = ENABLE_AUTOEXPOSURE;
    if ffx & FFX_HDR == 0 {
        flags |= LDR_INPUT_COLOR;
    }
    if ffx & FFX_DISPLAY_RESOLUTION_MV != 0 {
        flags |= HIGH_RES_MV;
    }
    if ffx & FFX_DEPTH_INVERTED != 0 {
        flags |= INVERTED_DEPTH;
    }
    if ffx & FFX_MV_JITTER_CANCELLATION == 0 {
        flags |= JITTERED_MV;
    }
    if reactive {
        flags |= RESPONSIVE_PIXEL_MASK;
    }
    flags
}

/// The number of jitter phases for these sizes, as FidelityFX's `GetJitterPhaseCount` has it: 8 times the
/// squared ratio of the sizes, cut to a whole number.
fn jitter_phase_count(render_width: i32, display_width: i32) -> i32 {
    if render_width <= 0 || display_width <= 0 {
        return 8;
    }
    let ratio = display_width as f32 / render_width as f32;
    ((8.0 * ratio * ratio) as i32).max(1)
}

/// The Halton number of `index` in `base`.
fn halton(mut index: i32, base: i32) -> f32 {
    let (mut f, mut result) = (1.0_f32, 0.0_f32);
    while index > 0 {
        f /= base as f32;
        result += f * (index % base) as f32;
        index /= base;
    }
    result
}

/// The jitter offset of phase `index` of `phase_count` (Halton 2 and 3, centred on the pixel, as FidelityFX's).
fn jitter_offset(index: i32, phase_count: i32) -> (f32, f32) {
    let phase = index.rem_euclid(phase_count.max(1)) + 1;
    (halton(phase, 2) - 0.5, halton(phase, 3) - 0.5)
}

/// The scale factor of an upscaler quality mode of the FidelityFX API (0 native, 1 quality, 2 balanced,
/// 3 performance, 4 ultra performance).
fn ratio_of_mode(mode: u32) -> Option<f32> {
    Some(match mode {
        0 => 1.0,
        1 => 1.5,
        2 => 1.7,
        3 => 2.0,
        4 => 3.0,
        _ => return None,
    })
}

/// Loads `libxess.dll` from `dir` (its own folder and System32 only) and makes it the provider.
pub(super) fn load(dir: &Path) -> Result<Host, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    let path = std::path::absolute(dir.join("libxess.dll")).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no libxess.dll in {}", dir.display()));
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-terminated path to Intel's XeSS library, chosen by the user.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(format!("libxess.dll did not load ({})", std::io::Error::last_os_error()));
    }
    let library = Library(module);
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("libxess.dll has no {}", name.to_string_lossy()))
    };
    // SAFETY: the signatures are those of xess.h and xess_d3d12.h (XeSS SDK 3.0).
    let xess = unsafe {
        Xess {
            create: std::mem::transmute::<*const c_void, CreateContext>(find(c"xessD3D12CreateContext")?),
            destroy: std::mem::transmute::<*const c_void, DestroyContext>(find(c"xessDestroyContext")?),
            build: std::mem::transmute::<*const c_void, BuildPipelines>(find(c"xessD3D12BuildPipelines")?),
            init: std::mem::transmute::<*const c_void, Init>(find(c"xessD3D12Init")?),
            execute: std::mem::transmute::<*const c_void, Execute>(find(c"xessD3D12Execute")?),
            velocity_scale: std::mem::transmute::<*const c_void, SetScale>(find(c"xessSetVelocityScale")?),
        }
    };
    XESS.set(xess).map_err(|_| String::from("XeSS is already loaded"))?;
    let device = victory_gpu::external::host_device().ok_or("there is no host GPU")?;
    Ok(Host {
        _library: library,
        create,
        destroy,
        configure,
        query,
        dispatch,
        device,
        provider_id: ID,
        provider_name: NAME.to_string_lossy().into_owned(),
    })
}

unsafe extern "C" fn create(context: *mut *mut c_void, desc: *mut Header, _memory: *const c_void) -> u32 {
    let Some(x) = XESS.get() else { return PARAMETER };
    // SAFETY: the host passes the title's creation chain with its own backend description in it.
    let (upscale, device) = unsafe {
        let head = &*desc;
        if head.kind != CREATE_UPSCALE {
            return UNKNOWN_TYPE;
        }
        let upscale = desc.cast::<CreateUpscale>().read();
        let mut device = null_mut();
        let mut next = head.next;
        while !next.is_null() {
            if (*next).kind == HOST_BACKEND {
                device = (*next.cast::<super::Backend>()).device;
                break;
            }
            next = (*next).next;
        }
        (upscale, device)
    };
    if device.is_null() || upscale.max_render[0] == 0 || upscale.max_output[0] == 0 {
        tracing::error!("XeSS: the creation chain names no device or no sizes");
        return PARAMETER;
    }
    let mut handle = null_mut();
    // SAFETY: a host device and an out pointer.
    let code = unsafe { (x.create)(device, &mut handle) };
    if code < 0 || handle.is_null() {
        tracing::error!(code, "XeSS: could not make a context");
        return PARAMETER;
    }
    // No responsive pixel mask: XeSS fails a dispatch that has the flag and no mask (code -4, the first run),
    // and the title gives none (its dispatch has the reactive mask empty).
    let flags = init_flags(upscale.flags, false);
    let ratio = upscale.max_output[0] as f32 / upscale.max_render[0] as f32;
    let params = InitParams {
        output: upscale.max_output,
        quality: quality_for(ratio),
        init_flags: flags,
        creation_node_mask: 0,
        visible_node_mask: 0,
        temp_buffer_heap: null_mut(),
        buffer_heap_offset: 0,
        temp_texture_heap: null_mut(),
        texture_heap_offset: 0,
        pipeline_library: null_mut(),
    };
    // SAFETY: the context just made; the flags are the same in both calls, as the header asks.
    let (built, inited) = unsafe { ((x.build)(handle, null_mut(), true, flags), (x.init)(handle, &params)) };
    if inited < 0 {
        tracing::error!(built, inited, "XeSS: initialisation failed");
        // SAFETY: the context made above.
        unsafe { (x.destroy)(handle) };
        return PARAMETER;
    }
    tracing::info!(
        output = ?upscale.max_output,
        render = ?upscale.max_render,
        quality = params.quality,
        flags = format_args!("{flags:#x}"),
        ffx_flags = format_args!("{:#x}", upscale.flags),
        "XeSS: upscaler context on the host"
    );
    // SAFETY: the title's context slot.
    unsafe { *context = Box::into_raw(Box::new(Instance { handle, inverted_depth: upscale.flags & FFX_DEPTH_INVERTED != 0 })).cast() };
    OK
}

unsafe extern "C" fn destroy(context: *mut *mut c_void, _memory: *const c_void) -> u32 {
    let Some(x) = XESS.get() else { return PARAMETER };
    // SAFETY: the slot create filled.
    unsafe {
        let ptr = (*context).cast::<Instance>();
        if ptr.is_null() {
            return PARAMETER;
        }
        let instance = Box::from_raw(ptr);
        (x.destroy)(instance.handle);
        *context = null_mut();
    }
    OK
}

/// Settings (key-value pairs, debug messages) change nothing here.
unsafe extern "C" fn configure(_context: *mut *mut c_void, _desc: *mut Header) -> u32 {
    OK
}

/// The queries of the FidelityFX upscaler the title may ask: the versions, the render size and the ratio of a
/// quality mode, the memory it needs.
unsafe extern "C" fn query(_context: *mut *mut c_void, desc: *mut Header) -> u32 {
    // SAFETY: a description, by its type.
    unsafe {
        match (*desc).kind {
            GET_VERSIONS => {
                let q = &*desc.cast::<super::GetVersions>();
                if !q.count.is_null() {
                    let room = *q.count;
                    *q.count = 1;
                    if room >= 1 && !q.ids.is_null() && !q.names.is_null() {
                        *q.ids = ID;
                        *q.names = NAME.as_ptr();
                    }
                }
                OK
            }
            GET_PROVIDER_VERSION => {
                let q = &mut *desc.cast::<ProviderVersion>();
                q.id = ID;
                q.name = NAME.as_ptr();
                OK
            }
            GET_RATIO => {
                // header, quality mode, then a pointer to the float
                #[repr(C)]
                struct Ratio {
                    header: Header,
                    mode: u32,
                    out: *mut f32,
                }
                let q = &*desc.cast::<Ratio>();
                match (ratio_of_mode(q.mode), q.out.is_null()) {
                    (Some(r), false) => {
                        *q.out = r;
                        OK
                    }
                    _ => PARAMETER,
                }
            }
            GET_JITTER_PHASE_COUNT => {
                // header, render width, display width, then a pointer to the count
                #[repr(C)]
                struct Phases {
                    header: Header,
                    render_width: i32,
                    display_width: i32,
                    out: *mut i32,
                }
                let q = &*desc.cast::<Phases>();
                if q.out.is_null() {
                    return PARAMETER;
                }
                *q.out = jitter_phase_count(q.render_width, q.display_width);
                OK
            }
            GET_JITTER_OFFSET => {
                // header, index, phase count, then pointers to x and y
                #[repr(C)]
                struct Offset {
                    header: Header,
                    index: i32,
                    phase_count: i32,
                    out_x: *mut f32,
                    out_y: *mut f32,
                }
                let q = &*desc.cast::<Offset>();
                if q.out_x.is_null() || q.out_y.is_null() {
                    return PARAMETER;
                }
                let (x, y) = jitter_offset(q.index, q.phase_count);
                *q.out_x = x;
                *q.out_y = y;
                OK
            }
            GET_RENDER_RESOLUTION => {
                // header, display width and height, quality mode, then pointers to the render width and height
                #[repr(C)]
                struct Render {
                    header: Header,
                    width: u32,
                    height: u32,
                    mode: u32,
                    out_width: *mut u32,
                    out_height: *mut u32,
                }
                let q = &*desc.cast::<Render>();
                match (ratio_of_mode(q.mode), q.out_width.is_null() || q.out_height.is_null()) {
                    (Some(r), false) => {
                        *q.out_width = ((q.width as f32 / r).round() as u32).max(1);
                        *q.out_height = ((q.height as f32 / r).round() as u32).max(1);
                        OK
                    }
                    _ => PARAMETER,
                }
            }
            MEMORY_USAGE_WITH_DEVICE => {
                // XeSS allocates its own: say nothing is needed from the title
                let q = &*desc.cast::<super::MemoryUsageWithDevice>();
                if !q.usage.is_null() {
                    q.usage.cast::<u64>().write(0);
                    q.usage.cast::<u64>().add(1).write(0);
                }
                OK
            }
            kind => {
                // (the first few, so that a query the title makes and this does not answer shows)
                static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
                    tracing::warn!(kind = format_args!("{kind:#x}"), "XeSS provider: a query it does not answer");
                }
                UNKNOWN_TYPE
            }
        }
    }
}

unsafe extern "C" fn dispatch(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(x) = XESS.get() else { return PARAMETER };
    // SAFETY: the host passes the dispatch it made of the title's, with host textures and the host list.
    unsafe {
        let ptr = (*context).cast::<Instance>();
        if ptr.is_null() {
            return PARAMETER;
        }
        let d = desc.cast::<DispatchUpscale>().read();
        let [color, depth, velocity, _exposure, _reactive, _transparency, output] = d.resources.map(|r| r.resource);
        let params = ExecuteParams {
            color,
            velocity,
            depth,
            exposure_scale_texture: null_mut(),
            responsive_mask: null_mut(),
            output,
            jitter: d.jitter,
            exposure_scale: 1.0,
            reset_history: u32::from(d.settings[4] != 0),
            input: d.render_size,
            color_base: [0; 2],
            velocity_base: [0; 2],
            depth_base: [0; 2],
            responsive_base: [0; 2],
            reserved: [0; 2],
            output_base: [0; 2],
            descriptor_heap: null_mut(),
            descriptor_heap_offset: 0,
        };
        let _ = (x.velocity_scale)((*ptr).handle, d.motion_scale[0], d.motion_scale[1]);
        let code = (x.execute)((*ptr).handle, d.list, &params);
        if code >= 0 {
            // Frame generation (`victory_gpu::fg`) gets the frame's depth, motion vectors and camera from the same
            // call. The camera: the field of view, near and far planes the dispatch carries (settings 5 to 7, as
            // floats); the view matrix is not in it (identity: the vectors hold the camera's own motion).
            let [near, far, fov] = [5, 6, 7].map(|i| f32::from_bits(d.settings[i]));
            let aspect = d.render_size[0] as f32 / d.render_size[1].max(1) as f32;
            let mut view = [0.0_f32; 16];
            for i in 0..4 {
                view[i * 5] = 1.0;
            }
            victory_gpu::fg::tag_frame(
                d.list,
                depth,
                velocity,
                &victory_gpu::fg::Constants {
                    view,
                    projection: victory_gpu::fg::projection(fov, aspect, near, far, (*ptr).inverted_depth),
                    jitter: d.jitter,
                    motion_scale: d.motion_scale,
                    reset_history: u32::from(d.settings[4] != 0),
                    frame_render_time: 0.0,
                },
            );
        }
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            tracing::info!(code, render = ?d.render_size, upscale = ?d.upscale_size, jitter = ?d.jitter, motion_scale = ?d.motion_scale,
                reset = d.settings[4], near = f32::from_bits(d.settings[5]), far = f32::from_bits(d.settings[6]), fov = f32::from_bits(d.settings[7]),
                "XeSS: first upscaling recorded");
        });
        if code < 0 {
            static FAILED: std::sync::Once = std::sync::Once::new();
            FAILED.call_once(|| tracing::error!(code, "XeSS: the upscaling was refused"));
            return PARAMETER;
        }
        OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quality_setting_follows_the_ratio_of_the_sizes() {
        assert_eq!(quality_for(1.0), AA);
        assert_eq!(quality_for(1920.0 / 1280.0), QUALITY);
        assert_eq!(quality_for(1.7), BALANCED);
        assert_eq!(quality_for(2.0), PERFORMANCE);
        assert_eq!(quality_for(3840.0 / 1280.0), ULTRA_PERFORMANCE);
    }

    #[test]
    fn the_titles_flags_become_xess_flags() {
        // no HDR, jitter still in the motion vectors, nothing else: low dynamic range input, jittered vectors
        let f = init_flags(0, false);
        assert_ne!(f & LDR_INPUT_COLOR, 0);
        assert_ne!(f & JITTERED_MV, 0);
        assert_eq!(f & (HIGH_RES_MV | INVERTED_DEPTH | RESPONSIVE_PIXEL_MASK), 0);
        // HDR, display-size vectors without jitter, inverted depth, a reactive mask
        let f = init_flags(FFX_HDR | FFX_DISPLAY_RESOLUTION_MV | FFX_MV_JITTER_CANCELLATION | FFX_DEPTH_INVERTED, true);
        assert_eq!(f & (LDR_INPUT_COLOR | JITTERED_MV), 0);
        assert_ne!(f & (HIGH_RES_MV | INVERTED_DEPTH | RESPONSIVE_PIXEL_MASK | ENABLE_AUTOEXPOSURE), 0);
    }

    #[test]
    fn the_jitter_sequence_matches_fidelityfxs() {
        // 1280 to 1920: 8 * 2.25 = 18 phases; the first offsets of Halton 2 and 3 centred on the pixel
        assert_eq!(jitter_phase_count(1280, 1920), 18);
        assert_eq!(jitter_phase_count(1920, 1920), 8);
        assert_eq!(jitter_phase_count(0, 1920), 8);
        let (x, y) = jitter_offset(0, 18);
        assert!((x - 0.0).abs() < 1e-6 && (y - (1.0 / 3.0 - 0.5)).abs() < 1e-6);
        let (x, y) = jitter_offset(1, 18);
        assert!((x - (0.25 - 0.5)).abs() < 1e-6 && (y - (2.0 / 3.0 - 0.5)).abs() < 1e-6);
        // a phase past the count wraps
        assert_eq!(jitter_offset(18, 18), jitter_offset(0, 18));
    }

    #[test]
    fn a_quality_mode_gives_a_render_size() {
        assert_eq!(ratio_of_mode(1), Some(1.5));
        assert_eq!(ratio_of_mode(9), None);
        let _: *const std::ffi::c_char = NAME.as_ptr();
    }
}
