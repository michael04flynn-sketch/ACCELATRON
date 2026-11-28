//! Intel XeSS frame generation (XeSS-FG) through its proxy swap chain.
//!
//! With `VICTORY_XESS_DIR` naming the XeSS SDK's `bin` folder (`libxess_fg.dll`, `libxell.dll`; Intel's
//! download, not in this repository) the host's swap chain is made by XeSS-FG instead of by DXGI. It is an
//! `IDXGISwapChain4` of its own that the host presents on as before; on every present it may put
//! interpolated frames between the real ones, paced by the Intel graphics driver.
//!
//! Each frame XeSS-FG needs the depth buffer, the motion vectors and the camera's constants. They come from
//! the title's upscaler call, which the host answers with XeSS super resolution (`victory-hle`,
//! `fidelityfx/xess.rs`): right after its upscaling it tags its depth and motion-vector textures (copied by
//! XeSS-FG into the same command list: "only now") and the constants with [`tag_frame`], under the id the next
//! present will carry. With no upscaler call in a frame (a menu, a cut) the frame is presented as it is.
//!
//! `VICTORY_FRAMEGEN=0` keeps the plain swap chain. `VICTORY_FRAMEGEN_FRAMES=<n>` is the most interpolated
//! frames between two real ones (default 2: three times the frames; 3, the most this hardware supports: four times; 1: twice). The UI is interpolated with the
//! picture (no HUD texture is given).
//!
//! Frame generation shows more frames of the ones the title computes, with the delay of the computed rate: it
//! helps when that rate is high. See `docs/intel-arc.md`.

use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{GUID, Interface, PCSTR, PCWSTR};

type Handle = *mut c_void;

// XeSS-FG enums (xefg_swapchain.h).
const RES_DEPTH: u32 = 1;
const RES_MOTION_VECTOR: u32 = 2;
const ONLY_NOW: u32 = 1;
const FLAG_INVERTED_DEPTH: u32 = 1 << 0;
const FLAG_JITTERED_MV: u32 = 1 << 4;
const UI_MODE_NONE: u32 = 1;
// XeLL markers (xell.h): all six are required, with the frame id the present carries.
const SIMULATION_START: u32 = 0;
const SIMULATION_END: u32 = 1;
const RENDER_SUBMIT_START: u32 = 2;
const RENDER_SUBMIT_END: u32 = 3;
const PRESENT_START: u32 = 4;
const PRESENT_END: u32 = 5;

#[repr(C)]
struct InitParams {
    application_swap_chain: *mut c_void,
    init_flags: u32,
    max_interpolated_frames: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
    ui_mode: u32,
}

#[repr(C)]
struct ResourceData {
    kind: u32,
    validity: u32,
    base: [u32; 2],
    size: [u32; 2],
    resource: *mut c_void,
    incoming_state: u32,
}

/// What XeSS-FG wants to know of the camera each frame (`xefg_swapchain_frame_constant_data_t`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Constants {
    /// Row-major.
    pub view: [f32; 16],
    /// Row-major.
    pub projection: [f32; 16],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub reset_history: u32,
    pub frame_render_time: f32,
}

/// `xell_sleep_params_t`: the minimum interval and a bit field whose first bit is low-latency mode.
#[repr(C)]
struct SleepParams {
    minimum_interval_us: u32,
    flags: u32,
}

/// The low latency library's context and its two calls per frame.
struct Xell {
    context: *mut c_void,
    add_marker: unsafe extern "C" fn(*mut c_void, u32, u32) -> i32,
}

#[repr(C)]
#[derive(Default)]
struct PresentStatus {
    frames_presented: u32,
    result: i32,
    enabled: u32,
}

#[repr(C)]
#[derive(Default)]
struct Properties {
    descriptors: u32,
    temp_buffer_heap: u64,
    temp_texture_heap: u64,
    constant_buffer: u64,
    max_interpolations: u32,
}

const _: () = assert!(size_of::<InitParams>() == 72);
const _: () = assert!(size_of::<ResourceData>() == 40);
const _: () = assert!(size_of::<Constants>() == 152);

struct Api {
    destroy: unsafe extern "C" fn(Handle) -> i32,
    init_from_desc: unsafe extern "C" fn(Handle, *mut c_void, *const DXGI_SWAP_CHAIN_DESC1, *const c_void, *mut c_void, *mut c_void, *const InitParams) -> i32,
    swap_chain_ptr: unsafe extern "C" fn(Handle, *const GUID, *mut *mut c_void) -> i32,
    set_enabled: unsafe extern "C" fn(Handle, u32) -> i32,
    set_present_id: unsafe extern "C" fn(Handle, u32) -> i32,
    tag_resource: unsafe extern "C" fn(Handle, *mut c_void, u32, *const ResourceData) -> i32,
    tag_constants: unsafe extern "C" fn(Handle, u32, *const Constants) -> i32,
    last_status: unsafe extern "C" fn(Handle, *mut PresentStatus) -> i32,
}

struct Fg {
    api: Api,
    handle: Handle,
    xell: Option<Xell>,
    /// The id the next present carries (tags for it use the same).
    next_id: AtomicU32,
    /// Presents whose status was logged.
    logged: AtomicU32,
}

// SAFETY: the library is free-threaded for the calls made here (one present thread, tags from the title's
// submitting threads under the host's own ordering); the handle is an opaque pointer.
unsafe impl Send for Fg {}
// SAFETY: as above.
unsafe impl Sync for Fg {}

static FG: OnceLock<Fg> = OnceLock::new();
static STARTED: Mutex<bool> = Mutex::new(false);

/// Whether frame generation is asked for: the XeSS folder is named and `VICTORY_FRAMEGEN` is not off.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_XESS_DIR").is_some()
            && !std::env::var("VICTORY_FRAMEGEN").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "no"))
    })
}

/// Whether the proxy swap chain is in use.
pub fn active() -> bool {
    FG.get().is_some()
}

unsafe fn load_function<T: Copy>(lib: HMODULE, name: &CStr) -> Option<T> {
    // SAFETY: by the caller; a name of the SDK's exports.
    let p = unsafe { windows::Win32::System::LibraryLoader::GetProcAddress(lib, PCSTR(name.as_ptr().cast())) }?;
    // SAFETY: the declared signature of that export.
    Some(unsafe { std::mem::transmute_copy::<_, T>(&p) })
}

fn load_library(dir: &std::path::Path, name: &str) -> Option<HMODULE> {
    use std::os::windows::ffi::OsStrExt;
    let path = std::path::absolute(dir.join(name)).ok()?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-terminated path to Intel's signed library in the folder the user named; its own folder and
    // System32 only are searched for what it loads.
    unsafe {
        windows::Win32::System::LibraryLoader::LoadLibraryExW(
            PCWSTR(wide.as_ptr()),
            None,
            windows::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | windows::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
        .ok()
    }
}

/// The swap chain for the window, made by XeSS-FG: `None` (the caller makes its own) when it is not asked for or
/// cannot be made; the reason is logged.
pub(crate) fn proxy(
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
    factory: &IDXGIFactory2,
) -> Option<IDXGISwapChain3> {
    if !wanted() {
        return None;
    }
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    if *started {
        return None;
    }
    *started = true;
    let dir = std::path::PathBuf::from(std::env::var_os("VICTORY_XESS_DIR")?);
    let (Some(lib), xell) = (load_library(&dir, "libxess_fg.dll"), load_library(&dir, "libxell.dll")) else {
        tracing::warn!(folder = %dir.display(), "frame generation: libxess_fg.dll did not load; the plain swap chain is used");
        return None;
    };
    // SAFETY: the signatures are those of xefg_swapchain.h and xefg_swapchain_d3d12.h (XeSS SDK 3.0).
    unsafe {
        let create = load_function::<unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32>(lib, c"xefgSwapChainD3D12CreateContext")?;
        let latency = load_function::<unsafe extern "C" fn(Handle, *mut c_void) -> i32>(lib, c"xefgSwapChainSetLatencyReduction");
        let interpolated = load_function::<unsafe extern "C" fn(Handle, u32) -> i32>(lib, c"xefgSwapChainSetNumInterpolatedFrames");
        let properties = load_function::<unsafe extern "C" fn(Handle, *const InitParams, u32, u32, u32, *mut Properties) -> i32>(
            lib,
            c"xefgSwapChainD3D12GetProperties",
        );
        let api = Api {
            destroy: load_function(lib, c"xefgSwapChainDestroy")?,
            init_from_desc: load_function(lib, c"xefgSwapChainD3D12InitFromSwapChainDesc")?,
            swap_chain_ptr: load_function(lib, c"xefgSwapChainD3D12GetSwapChainPtr")?,
            set_enabled: load_function(lib, c"xefgSwapChainSetEnabled")?,
            set_present_id: load_function(lib, c"xefgSwapChainSetPresentId")?,
            tag_resource: load_function(lib, c"xefgSwapChainD3D12TagFrameResource")?,
            tag_constants: load_function(lib, c"xefgSwapChainTagFrameConstants")?,
            last_status: load_function(lib, c"xefgSwapChainGetLastPresentStatus")?,
        };
        let mut handle: Handle = std::ptr::null_mut();
        let code = create(device.as_raw(), &mut handle);
        if code < 0 || handle.is_null() {
            tracing::warn!(code, "frame generation: XeSS-FG could not make a context; the plain swap chain is used");
            return None;
        }
        // XeLL, which XeSS-FG requires: its context with low-latency mode ON (without it the swap chain
        // refuses to enable frame generation: result -15), then given to XeSS-FG. The frames are marked at
        // the present only (`before_present`, `after_present`): the title's own frame is not delimited, so
        // XeLL sleeps nothing and reduces nothing yet.
        let mut xell_state = None;
        if let (Some(xell), Some(latency)) = (xell, latency)
            && let Some(create_xell) = load_function::<unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32>(xell, c"xellD3D12CreateContext")
            && let Some(set_sleep) = load_function::<unsafe extern "C" fn(*mut c_void, *const SleepParams) -> i32>(xell, c"xellSetSleepMode")
            && let Some(add_marker) = load_function::<unsafe extern "C" fn(*mut c_void, u32, u32) -> i32>(xell, c"xellAddMarkerData")
        {
            let mut context: *mut c_void = std::ptr::null_mut();
            if create_xell(device.as_raw(), &mut context) == 0 && !context.is_null() {
                let mode = set_sleep(context, &SleepParams { minimum_interval_us: 0, flags: 1 });
                let code = latency(handle, context);
                tracing::info!(mode, code, "frame generation: XeLL in low-latency mode, given to XeSS-FG");
                xell_state = Some(Xell { context, add_marker });
            }
        }
        let frames = std::env::var("VICTORY_FRAMEGEN_FRAMES").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|n| (1..=3).contains(n)).unwrap_or(2);
        let params = InitParams {
            application_swap_chain: std::ptr::null_mut(),
            // (the title's upscaler call has inverted depth and vectors that still hold the jitter: `xess.rs`)
            init_flags: FLAG_INVERTED_DEPTH | FLAG_JITTERED_MV,
            max_interpolated_frames: frames,
            creation_node_mask: 0,
            visible_node_mask: 0,
            temp_buffer_heap: std::ptr::null_mut(),
            buffer_heap_offset: 0,
            temp_texture_heap: std::ptr::null_mut(),
            texture_heap_offset: 0,
            pipeline_library: std::ptr::null_mut(),
            ui_mode: UI_MODE_NONE,
        };
        if let Some(properties) = properties {
            let mut p = Properties::default();
            let code = properties(handle, &params, desc.Width, desc.Height, desc.Format.0 as u32, &mut p);
            tracing::info!(code, temp_buffers_mb = p.temp_buffer_heap >> 20, temp_textures_mb = p.temp_texture_heap >> 20, max_interpolations = p.max_interpolations, "frame generation: what XeSS-FG needs");
        }
        let code = (api.init_from_desc)(handle, hwnd.0, desc, std::ptr::null(), queue.as_raw(), factory.as_raw(), &params);
        if code < 0 {
            tracing::warn!(code, "frame generation: the proxy swap chain could not be initialised; the plain swap chain is used");
            (api.destroy)(handle);
            return None;
        }
        let mut raw: *mut c_void = std::ptr::null_mut();
        let code = (api.swap_chain_ptr)(handle, &IDXGISwapChain4::IID, &mut raw);
        if code < 0 || raw.is_null() {
            tracing::warn!(code, "frame generation: no swap chain pointer; the plain swap chain is used");
            (api.destroy)(handle);
            return None;
        }
        let proxy = IDXGISwapChain4::from_raw(raw);
        if let Some(interpolated) = interpolated {
            let _ = interpolated(handle, frames);
        }
        let enabled = (api.set_enabled)(handle, 1);
        tracing::info!(enabled, frames, width = desc.Width, height = desc.Height, "frame generation: XeSS-FG's swap chain is in use");
        let swap_chain = proxy.cast::<IDXGISwapChain3>().ok()?;
        let _ = FG.set(Fg { api, handle, xell: xell_state, next_id: AtomicU32::new(1), logged: AtomicU32::new(0) });
        Some(swap_chain)
    }
}

/// Before the host's `Present`: the id this present carries.
pub(crate) fn before_present() {
    if let Some(fg) = FG.get() {
        let id = fg.next_id.load(Ordering::Relaxed);
        if let Some(x) = &fg.xell {
            for marker in [SIMULATION_START, SIMULATION_END, RENDER_SUBMIT_START, RENDER_SUBMIT_END, PRESENT_START] {
                // SAFETY: the live XeLL context.
                unsafe { (x.add_marker)(x.context, id, marker) };
            }
        }
        // SAFETY: the handle of the live context.
        unsafe { (fg.api.set_present_id)(fg.handle, id) };
    }
}

/// After the host's `Present`: the next frame's id, and now and then what the last present did.
pub(crate) fn after_present() {
    let Some(fg) = FG.get() else { return };
    let id = fg.next_id.fetch_add(1, Ordering::Relaxed);
    if let Some(x) = &fg.xell {
        // SAFETY: the live XeLL context.
        unsafe { (x.add_marker)(x.context, id, PRESENT_END) };
    }
    if id.is_power_of_two() && fg.logged.fetch_add(1, Ordering::Relaxed) < 14 {
        let mut s = PresentStatus::default();
        // SAFETY: the live context and our structure.
        let code = unsafe { (fg.api.last_status)(fg.handle, &mut s) };
        tracing::info!(id, code, frames_presented = s.frames_presented, result = s.result, enabled = s.enabled, "frame generation: the last present");
    }
}

/// Tags the frame about to be presented: its depth and motion-vector textures (host textures in the compute-read
/// state, in the command list `list` they were just read in) and its constants. Called by the upscaler's
/// dispatch (`victory-hle`).
#[allow(clippy::not_unsafe_ptr_arg_deref)] // host objects the caller holds for the call
pub fn tag_frame(list: *mut c_void, depth: *mut c_void, motion: *mut c_void, constants: &Constants) {
    let Some(fg) = FG.get() else { return };
    if list.is_null() || depth.is_null() || motion.is_null() {
        return;
    }
    let id = fg.next_id.load(Ordering::Relaxed);
    let extent = |r: *mut c_void| -> [u32; 2] {
        // SAFETY: a live host texture the caller holds.
        let d = unsafe { ID3D12Resource::from_raw_borrowed(&r) }.map(|r| unsafe { r.GetDesc() });
        d.map_or([0, 0], |d| [d.Width as u32, d.Height])
    };
    for (kind, resource) in [(RES_DEPTH, depth), (RES_MOTION_VECTOR, motion)] {
        let data = ResourceData {
            kind,
            validity: ONLY_NOW,
            base: [0, 0],
            size: extent(resource),
            resource,
            incoming_state: D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 as u32,
        };
        // SAFETY: the live context, an open host list and a texture in the state said.
        let code = unsafe { (fg.api.tag_resource)(fg.handle, list, id, &data) };
        if code < 0 {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(code, kind, "frame generation: a resource was refused"));
        }
    }
    // SAFETY: the live context and constants of the layout the header gives.
    let code = unsafe { (fg.api.tag_constants)(fg.handle, id, constants) };
    if code < 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(code, "frame generation: the constants were refused"));
    }
}

/// A perspective projection, row-major as XeSS-FG wants it, for the vertical field of view, the aspect and the
/// planes of a camera, with the depth mapped the way the title's upscaler call says (`inverted`: 1 at the near plane).
/// A far plane that is not finite or not past the near one is an infinite one.
pub fn projection(fov_y: f32, aspect: f32, near: f32, far: f32, inverted: bool) -> [f32; 16] {
    let near = if near > 0.0 && near.is_finite() { near } else { 0.1 };
    let far = if far.is_finite() && far > near { far } else { near * 1.0e6 };
    let fov = if fov_y > 0.0 && fov_y < std::f32::consts::PI { fov_y } else { 1.0 };
    let y = 1.0 / (fov * 0.5).tan();
    let x = y / aspect.max(1.0e-3);
    // left-handed: depth in z, w = z
    let (a, b) = if inverted { (near / (near - far), -far * near / (near - far)) } else { (far / (far - near), -near * far / (far - near)) };
    [x, 0.0, 0.0, 0.0, 0.0, y, 0.0, 0.0, 0.0, 0.0, a, 1.0, 0.0, 0.0, b, 0.0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_projection_maps_the_planes_to_the_ends_of_the_depth_range() {
        // row vector times matrix: z' = z*a + b, w' = z
        let near = 0.1;
        let far = 1000.0;
        for (inverted, at_near, at_far) in [(false, 0.0, 1.0), (true, 1.0, 0.0)] {
            let m = projection(1.0, 16.0 / 9.0, near, far, inverted);
            let depth = |z: f32| (z * m[10] + m[14]) / z;
            assert!((depth(near) - at_near).abs() < 1e-4, "inverted {inverted}: near {}", depth(near));
            assert!((depth(far) - at_far).abs() < 1e-3, "inverted {inverted}: far {}", depth(far));
        }
    }

    #[test]
    fn a_missing_camera_gives_a_usable_projection() {
        let m = projection(0.0, 0.0, 0.0, f32::INFINITY, true);
        assert!(m.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn the_layouts_are_the_headers() {
        assert_eq!(size_of::<Constants>(), 152);
        assert_eq!(size_of::<ResourceData>(), 40);
        assert_eq!(size_of::<InitParams>(), 72);
    }
}
