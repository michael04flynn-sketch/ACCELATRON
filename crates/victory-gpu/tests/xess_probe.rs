//! Whether Intel's XeSS libraries load and make their contexts on this PC's GPU and driver: super
//! resolution (`libxess.dll`), frame generation (`libxess_fg.dll`) and low latency (`libxell.dll`),
//! from the XeSS SDK (https://github.com/intel/xess, kept outside this repository: Intel's license,
//! 100 MB of binaries). Nothing is drawn; it says what the driver answers, which is what decides
//! whether the host can offer XeSS at all.
//!
//! ```text
//! XESS_DIR=C:\path\to\XeSS_SDK\bin cargo test -p victory-gpu --test xess_probe -- --ignored --nocapture
//! ```
//!
//! The DLLs are Intel's and signed: check `Get-AuthenticodeSignature` before running this.
#![cfg(windows)]

use std::ffi::c_void;

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{Interface, PCSTR, PCWSTR};

/// `xess_version_t`, `xefg_swapchain_version_t` and `xell_version_t` all begin with three u16 and one reserved.
#[repr(C)]
#[derive(Default, Debug)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

fn load(dir: &str, name: &str) -> Option<windows::Win32::Foundation::HMODULE> {
    let path: Vec<u16> = format!("{dir}\\{name}\0").encode_utf16().collect();
    // SAFETY: a library path of ours; Intel's signed DLL, checked by the caller.
    match unsafe { LoadLibraryW(PCWSTR(path.as_ptr())) } {
        Ok(h) => Some(h),
        Err(e) => {
            println!("{name}: did not load: {e}");
            None
        }
    }
}

/// A function of the library by name (the headers' `extern "C"` ones).
unsafe fn function<T: Copy>(lib: windows::Win32::Foundation::HMODULE, name: &str) -> Option<T> {
    let c = format!("{name}\0");
    // SAFETY: by the caller; the type is the header's signature.
    let p = unsafe { GetProcAddress(lib, PCSTR(c.as_ptr())) }?;
    // SAFETY: a function pointer as the caller's signature.
    Some(unsafe { std::mem::transmute_copy::<_, T>(&p) })
}

fn intel_adapter() -> IDXGIAdapter1 {
    // SAFETY: plain DXGI enumeration.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory1().unwrap();
        let mut i = 0;
        let mut first = None;
        while let Ok(a) = factory.EnumAdapters1(i) {
            i += 1;
            let d = a.GetDesc1().unwrap();
            let name = String::from_utf16_lossy(&d.Description).trim_end_matches('\0').to_owned();
            println!("adapter {i}: {name} vendor={:#x} driver-flags={}", d.VendorId, d.Flags);
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 && (d.VendorId == 0x8086 || first.is_none()) {
                if d.VendorId == 0x8086 {
                    return a;
                }
                first = Some(a);
            }
        }
        first.expect("no hardware adapter")
    }
}

#[test]
#[ignore = "needs the XeSS SDK's DLLs (XESS_DIR) and an Intel GPU"]
fn the_xess_libraries_make_contexts_here() {
    let dir = std::env::var("XESS_DIR").expect("XESS_DIR=<the SDK's bin folder>");
    let adapter = intel_adapter();
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain device creation on the adapter.
    unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap() };
    let device = device.unwrap();
    let raw = device.as_raw();
    let mut report: Vec<String> = Vec::new();

    // --- super resolution -------------------------------------------------------------------
    if let Some(lib) = load(&dir, "libxess.dll") {
        // SAFETY: the signatures are those of xess.h and xess_d3d12.h.
        unsafe {
            if let Some(version) = function::<extern "C" fn(*mut Version) -> i32>(lib, "xessGetVersion") {
                let mut v = Version::default();
                let r = version(&mut v);
                report.push(format!("XeSS SR version {}.{}.{} (result {r})", v.major, v.minor, v.patch));
            }
            let create = function::<extern "C" fn(*mut c_void, *mut *mut c_void) -> i32>(lib, "xessD3D12CreateContext");
            let destroy = function::<extern "C" fn(*mut c_void) -> i32>(lib, "xessDestroyContext");
            let optimal = function::<extern "C" fn(*mut c_void) -> i32>(lib, "xessIsOptimalDriver");
            if let (Some(create), Some(destroy)) = (create, destroy) {
                let mut ctx: *mut c_void = std::ptr::null_mut();
                let r = create(raw, &mut ctx);
                report.push(format!("xessD3D12CreateContext: result {r} (0 = success, negative = error: see xess.h)"));
                if r == 0 && !ctx.is_null() {
                    if let Some(optimal) = optimal {
                        report.push(format!("xessIsOptimalDriver: result {} (0 = the driver is the one XeSS wants)", optimal(ctx)));
                    }
                    let _ = destroy(ctx);
                }
            }
        }
    }

    // --- low latency ------------------------------------------------------------------------
    let mut xell_context: *mut c_void = std::ptr::null_mut();
    let mut xell_destroy = None;
    if let Some(lib) = load(&dir, "libxell.dll") {
        // SAFETY: the signatures are those of xell.h and xell_d3d12.h.
        unsafe {
            if let Some(version) = function::<extern "C" fn(*mut Version) -> i32>(lib, "xellGetVersion") {
                let mut v = Version::default();
                let r = version(&mut v);
                report.push(format!("XeLL version {}.{}.{} (result {r})", v.major, v.minor, v.patch));
            }
            if let Some(create) = function::<extern "C" fn(*mut c_void, *mut *mut c_void) -> i32>(lib, "xellD3D12CreateContext") {
                let r = create(raw, &mut xell_context);
                report.push(format!("xellD3D12CreateContext: result {r} (0 = success)"));
            }
            xell_destroy = function::<extern "C" fn(*mut c_void) -> i32>(lib, "xellDestroyContext");
        }
    }

    // --- frame generation -------------------------------------------------------------------
    if let Some(lib) = load(&dir, "libxess_fg.dll") {
        // SAFETY: the signatures are those of xefg_swapchain.h and xefg_swapchain_d3d12.h.
        unsafe {
            if let Some(version) = function::<extern "C" fn(*mut Version) -> i32>(lib, "xefgSwapChainGetVersion") {
                let mut v = Version::default();
                let r = version(&mut v);
                report.push(format!("XeSS-FG version {}.{}.{} (result {r})", v.major, v.minor, v.patch));
            }
            let create = function::<extern "C" fn(*mut c_void, *mut *mut c_void) -> i32>(lib, "xefgSwapChainD3D12CreateContext");
            let destroy = function::<extern "C" fn(*mut c_void) -> i32>(lib, "xefgSwapChainDestroy");
            let latency = function::<extern "C" fn(*mut c_void, *mut c_void) -> i32>(lib, "xefgSwapChainSetLatencyReduction");
            if let (Some(create), Some(destroy)) = (create, destroy) {
                let mut handle: *mut c_void = std::ptr::null_mut();
                let r = create(raw, &mut handle);
                report.push(format!(
                    "xefgSwapChainD3D12CreateContext: result {r} (0 = success, 2 = works but the driver is old, -1 = unsupported device, -2 = unsupported driver)"
                ));
                if (r == 0 || r == 2) && !handle.is_null() {
                    if let (Some(latency), false) = (latency, xell_context.is_null()) {
                        report.push(format!("xefgSwapChainSetLatencyReduction: result {}", latency(handle, xell_context)));
                    }
                    let _ = destroy(handle);
                }
            }
        }
    }
    if let (Some(destroy), false) = (xell_destroy, xell_context.is_null()) {
        let _ = destroy(xell_context);
    }

    println!("\n==== XeSS on this GPU ====");
    for line in &report {
        println!("{line}");
    }
}
