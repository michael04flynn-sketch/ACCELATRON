//! A row a second of what the process, the system and the card do
//! (`VICTORY_TELEMETRY=<file>`; `{stamp}` in the name is the run log's date
//! and time), for `victory report` to read beside the run's log and frame
//! file. A thread of its own takes the samples; the present path only notes
//! the frame's time.
//!
//! The columns: frames and their times (median, 95th percentile, longest);
//! CPU time by group of threads, in cores (the title's own threads, ours by
//! their names, the driver's and the system's by the module they started
//! in); the process's memory, page faults and file reads; the system's free
//! memory and commit; the card's memory and what spilled into shared memory;
//! draws run and dropped, pipelines waiting, made and loaded, shaders
//! translated, and the thread milliseconds a second the pipeline work took
//! (getting translations, the library's loads, the driver's compiles, all
//! of it). Lines starting with `#` above the header say what machine and
//! which switches.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The file asked for, with `{stamp}` filled in.
fn path() -> Option<&'static PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        let asked = std::env::var("VICTORY_TELEMETRY").ok().filter(|p| !p.is_empty())?;
        Some(PathBuf::from(asked.replace("{stamp}", victory_core::logging::stamp())))
    })
    .as_ref()
}

/// The frame times of the second being sampled, in milliseconds.
static FRAMES: Mutex<(Option<Instant>, Vec<f32>)> = Mutex::new((None, Vec::new()));

/// A frame was presented (on the present path: a lock and a push).
pub(crate) fn frame() {
    if path().is_none() {
        return;
    }
    start();
    let now = Instant::now();
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(last) = frames.0.replace(now) {
        frames.1.push(now.duration_since(last).as_secs_f32() * 1e3);
    }
}

/// Starts the sampling thread once (when the host device is ready, or at the
/// first frame).
/// Whether this process measures: a run of the title says so ([`enable`]).
/// The tools that open the card without a title (`victory shaders`, `warm`
/// and its worker processes) do not: the host device opening there started
/// the telemetry too, and wrote a file a process (or tried to, where
/// `logs` was not there: "the system cannot find the path").
static ENABLED: AtomicBool = AtomicBool::new(false);

/// This process runs the title: the telemetry starts with the host device.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

pub(crate) fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let Some(path) = path() else { return };
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    // (`logs` beside the program may not be there yet.)
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(dir);
    }
    let file = std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(path);
    let mut out = match file {
        Ok(file) => std::io::BufWriter::new(file),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "telemetry: the file could not be made");
            return;
        }
    };
    let _ = std::thread::Builder::new().name("victory-telemetry".into()).spawn(move || {
        let _ = out.write_all(preamble().as_bytes());
        let _ = out.flush();
        tracing::info!(path = %path.display(), "telemetry: a row a second (VICTORY_TELEMETRY)");
        let mut sampler = Sampler::new();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let row = sampler.sample();
            let _ = out.write_all(row.as_bytes());
            let _ = out.flush();
        }
    });
}

/// The columns, in the order [`Sampler::sample`] writes them.
pub const HEADER: &str = "t_s,frames,fps,frame_ms_p50,frame_ms_p95,frame_ms_max,\
cpu_total,cpu_title,cpu_lists,cpu_submit,cpu_pipelines,cpu_dstorage,cpu_textures,cpu_copyback,cpu_ours_other,\
cpu_driver,cpu_system,threads,private_mb,working_set_mb,page_faults_k,commit_used_mb,commit_limit_mb,\
avail_phys_mb,read_mb_s,write_mb_s,vram_used_mb,vram_budget_mb,shared_used_mb,shared_budget_mb,\
draws_s,dropped_s,pipelines_waiting,pipelines_made,pipelines_loaded,shaders_translated,ms_translate,ms_load,ms_compile,ms_pipelines";

/// The machine and the switches, as `#` lines, then the header.
fn preamble() -> String {
    let mut switches: Vec<String> = std::env::vars()
        .filter(|(k, _)| k.starts_with("VICTORY_"))
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    switches.sort();
    format!(
        "# VIctory telemetry: a row a second; cpu_* in cores busy, memory in MB, *_s per second\n# system: {}\n# switches: {}\n{HEADER}\n",
        system::describe(),
        switches.join(" ")
    )
}

/// What a group of threads is, from its name and the module it started in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    Title,
    Lists,
    Submit,
    Pipelines,
    DStorage,
    Textures,
    CopyBack,
    OursOther,
    Driver,
    System,
}

/// The groups in the order of the columns.
pub const GROUPS: [Group; 10] = [
    Group::Title,
    Group::Lists,
    Group::Submit,
    Group::Pipelines,
    Group::DStorage,
    Group::Textures,
    Group::CopyBack,
    Group::OursOther,
    Group::Driver,
    Group::System,
];

/// The group of a thread named `name` (empty if none) that started in
/// `module` (the file name of its start address's module, empty if unknown).
pub fn group(name: &str, module: &str) -> Group {
    let name = name.to_ascii_lowercase();
    let module = module.to_ascii_lowercase();
    let named = |prefixes: &[&str]| prefixes.iter().any(|p| name.starts_with(p));
    if name.starts_with("title") || module.starts_with("victory-image-") {
        Group::Title
    } else if named(&["victory-list"]) {
        Group::Lists
    } else if named(&["victory-submit"]) {
        Group::Submit
    } else if named(&["victory-pipeline"]) {
        Group::Pipelines
    } else if named(&["dstorage"]) {
        Group::DStorage
    } else if named(&["uploads ahead", "texture store", "victory-picked", "mapping", "card accounting", "victory-memory-map"]) {
        Group::Textures
    } else if named(&["victory-relay", "victory-aside", "victory-late-wait", "victory-heap-sync", "victory-land", "victory-wide"]) {
        Group::CopyBack
    } else if name.starts_with("victory") || module == "victory.exe" {
        Group::OursOther
    } else if ["nv", "amd", "atio", "igd", "igx", "d3d12", "dxgi", "d3d10warp", "nvwgf", "nvgpucomp"]
        .iter()
        .any(|p| module.starts_with(p))
    {
        Group::Driver
    } else {
        Group::System
    }
}

/// The given percentile (0 to 100) of `times` (sorted here); 0 when empty.
pub fn percentile(times: &mut [f32], p: f32) -> f32 {
    if times.is_empty() {
        return 0.0;
    }
    times.sort_by(f32::total_cmp);
    let at = ((times.len() - 1) as f32 * p / 100.0).round() as usize;
    times[at.min(times.len() - 1)]
}

/// What a row needs from the last one.
struct Sampler {
    at: Instant,
    started: Instant,
    /// CPU time (100 ns) and group of each thread seen, by id.
    threads: HashMap<u32, (u64, Group)>,
    page_faults: u64,
    io: [u64; 2],
    drawn: u64,
    dropped: u64,
    /// Microseconds of the pipeline work so far (`crate::pipeline::work_us`).
    work: [u64; 4],
}

impl Sampler {
    fn new() -> Sampler {
        let now = Instant::now();
        let mut sampler = Sampler {
            at: now,
            started: now,
            threads: HashMap::new(),
            page_faults: 0,
            io: [0; 2],
            drawn: crate::draw::drawn(),
            dropped: crate::draw::dropped_total(),
            work: crate::pipeline::work_us(),
        };
        // (The first deltas count from here.)
        let _ = system::threads(&mut sampler.threads);
        sampler.page_faults = system::process_memory()[2];
        sampler.io = system::io();
        sampler
    }

    /// One row, with the second's deltas.
    fn sample(&mut self) -> String {
        let now = Instant::now();
        let secs = now.duration_since(self.at).as_secs_f64().max(1e-3);
        self.at = now;
        let mut times = std::mem::take(&mut FRAMES.lock().unwrap_or_else(|e| e.into_inner()).1);
        let frames = times.len();
        let [p50, p95] = [50.0, 95.0].map(|p| percentile(&mut times, p));
        let max = times.last().copied().unwrap_or(0.0);
        let busy = system::threads(&mut self.threads);
        let cores = |g: Group| busy.get(&g).copied().unwrap_or(0) as f64 / 1e7 / secs;
        let total: f64 = GROUPS.iter().map(|&g| cores(g)).sum();
        let [private, working, faults] = system::process_memory();
        let page_faults = faults.saturating_sub(std::mem::replace(&mut self.page_faults, faults));
        let [commit_used, commit_limit, avail] = system::memory();
        let io = system::io();
        let [read, write] = [0, 1].map(|i| io[i].saturating_sub(self.io[i]) as f64 / 1e6 / secs);
        self.io = io;
        let [budget, used, shared_budget, shared_used] =
            crate::host::host().and_then(|h| h.video_memory()).unwrap_or([0; 4]);
        let drawn = crate::draw::drawn();
        let dropped = crate::draw::dropped_total();
        let [draws, drops] = [drawn.saturating_sub(self.drawn), dropped.saturating_sub(self.dropped)];
        (self.drawn, self.dropped) = (drawn, dropped);
        let (made, loaded) = crate::pipeline::made_and_loaded();
        let mb = |b: u64| b >> 20;
        let mut row = format!(
            "{:.0},{frames},{:.1},{p50:.1},{p95:.1},{max:.1},{total:.2}",
            now.duration_since(self.started).as_secs_f64(),
            frames as f64 / secs
        );
        for g in GROUPS {
            row.push_str(&format!(",{:.2}", cores(g)));
        }
        row.push_str(&format!(
            ",{},{},{},{:.1},{},{},{},{read:.1},{write:.1},{},{},{},{},{:.0},{:.0},{},{made},{loaded},{}\n",
            self.threads.len(),
            mb(private),
            mb(working),
            page_faults as f64 / 1e3 / secs,
            mb(commit_used),
            mb(commit_limit),
            mb(avail),
            mb(used),
            mb(budget),
            mb(shared_used),
            mb(shared_budget),
            draws as f64 / secs,
            drops as f64 / secs,
            crate::pipeline::making(),
            crate::pipeline::kept()[2],
        ));
        // Thread milliseconds of pipeline work in the second (on all threads):
        // getting translations, library loads, driver compiles, all of it.
        let work = crate::pipeline::work_us();
        let spent = [0, 1, 2, 3].map(|i| work[i].saturating_sub(self.work[i]) as f64 / 1e3 / secs);
        self.work = work;
        row.pop();
        row.push_str(&format!(",{:.0},{:.0},{:.0},{:.0}
", spent[0], spent[1], spent[2], spent[3]));
        row
    }
}

/// The system calls behind the samples.
mod system {
    use super::{Group, group};
    use std::collections::HashMap;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HMODULE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
        GetModuleHandleExW, GetModuleHandleW, GetProcAddress,
    };
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetProcessIoCounters, GetThreadDescription, GetThreadTimes, IO_COUNTERS,
        OpenThread, THREAD_QUERY_INFORMATION, THREAD_QUERY_LIMITED_INFORMATION,
    };

    fn ticks(t: FILETIME) -> u64 {
        u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)
    }

    /// The process's threads now: each one's CPU time since the last call,
    /// added up by group. `seen` keeps each thread's time and group; threads
    /// that ended go.
    pub(super) fn threads(seen: &mut HashMap<u32, (u64, Group)>) -> HashMap<Group, u64> {
        let mut busy = HashMap::new();
        // SAFETY: a snapshot of this system's threads, closed below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot.is_null() || snapshot as isize == -1 {
            return busy;
        }
        // SAFETY: plain query.
        let me = unsafe { GetCurrentProcessId() };
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut alive = Vec::new();
        // SAFETY: the snapshot and a sized entry.
        let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == me {
                let id = entry.th32ThreadID;
                if let Some(thread) = open(id) {
                    alive.push(id);
                    let cpu = cpu_time(thread);
                    let known = seen.get(&id).map(|&(_, g)| g);
                    let g = match known {
                        // (Renamed threads keep their first group, but a name
                        // given later is looked at once more.)
                        Some(Group::System | Group::OursOther) | None => group(&name(thread), &start_module(thread)),
                        Some(g) => g,
                    };
                    let before = seen.insert(id, (cpu, g)).map_or(cpu, |(t, _)| t);
                    *busy.entry(g).or_insert(0) += cpu.saturating_sub(before);
                    // SAFETY: opened above.
                    unsafe { CloseHandle(thread) };
                }
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
        }
        // SAFETY: opened above.
        unsafe { CloseHandle(snapshot) };
        seen.retain(|id, _| alive.contains(id));
        busy
    }

    fn open(id: u32) -> Option<HANDLE> {
        // SAFETY: plain open of a thread of this process, for queries.
        let h = unsafe { OpenThread(THREAD_QUERY_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION, 0, id) };
        (!h.is_null()).then_some(h)
    }

    fn cpu_time(thread: HANDLE) -> u64 {
        let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
        // SAFETY: four FILETIMEs for an open thread.
        let ok = unsafe { GetThreadTimes(thread, &mut t[0], &mut t[1], &mut t[2], &mut t[3]) } != 0;
        if ok { ticks(t[2]) + ticks(t[3]) } else { 0 }
    }

    fn name(thread: HANDLE) -> String {
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: the system allocates the text, freed below.
        let hr = unsafe { GetThreadDescription(thread, &mut text) };
        if hr < 0 || text.is_null() {
            return String::new();
        }
        // SAFETY: a NUL-terminated string the call allocated.
        let name = unsafe {
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
        };
        // SAFETY: allocated by the call with LocalAlloc.
        unsafe { LocalFree(text.cast()) };
        name
    }

    /// The file name of the module the thread started in, if known.
    fn start_module(thread: HANDLE) -> String {
        type Query = unsafe extern "system" fn(HANDLE, u32, *mut core::ffi::c_void, u32, *mut u32) -> i32;
        static QUERY: std::sync::OnceLock<Option<Query>> = std::sync::OnceLock::new();
        let query = QUERY.get_or_init(|| {
            // SAFETY: ntdll is always loaded; the name is NUL-terminated.
            unsafe {
                let ntdll = GetModuleHandleW(windows_sys::w!("ntdll.dll"));
                GetProcAddress(ntdll, c"NtQueryInformationThread".as_ptr().cast())
                    .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, Query>(f))
            }
        });
        let Some(query) = query else { return String::new() };
        const THREAD_QUERY_SET_WIN32_START_ADDRESS: u32 = 9;
        let mut start = 0usize;
        // SAFETY: a pointer-sized output for an open thread.
        let status = unsafe {
            query(
                thread,
                THREAD_QUERY_SET_WIN32_START_ADDRESS,
                (&raw mut start).cast(),
                size_of::<usize>() as u32,
                std::ptr::null_mut(),
            )
        };
        if status < 0 || start == 0 {
            return String::new();
        }
        let mut module: HMODULE = std::ptr::null_mut();
        // SAFETY: looks the address up among the loaded modules, no reference taken.
        let found = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                start as *const u16,
                &mut module,
            )
        } != 0;
        if !found {
            return String::new();
        }
        let mut path = [0u16; 512];
        // SAFETY: a buffer of the given length.
        let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
        let path = String::from_utf16_lossy(&path[..len.min(path.len())]);
        path.rsplit(['\\', '/']).next().unwrap_or_default().to_owned()
    }

    /// The process's private bytes, working set and page faults so far.
    pub(super) fn process_memory() -> [u64; 3] {
        let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
        // SAFETY: our own process and a sized structure.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) } != 0;
        if !ok {
            return [0; 3];
        }
        [c.PrivateUsage as u64, c.WorkingSetSize as u64, u64::from(c.PageFaultCount)]
    }

    /// The system's commit in use and its limit, and the free physical
    /// memory, in bytes.
    pub(super) fn memory() -> [u64; 3] {
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: a sized structure.
        if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
            return [0; 3];
        }
        [m.ullTotalPageFile.saturating_sub(m.ullAvailPageFile), m.ullTotalPageFile, m.ullAvailPhys]
    }

    /// Bytes the process read and wrote so far.
    pub(super) fn io() -> [u64; 2] {
        let mut c = IO_COUNTERS::default();
        // SAFETY: our own process and a structure to fill.
        if unsafe { GetProcessIoCounters(GetCurrentProcess(), &mut c) } == 0 {
            return [0; 2];
        }
        [c.ReadTransferCount, c.WriteTransferCount]
    }

    /// The machine, in one line.
    pub(super) fn describe() -> String {
        let cores = std::thread::available_parallelism().map_or(0, |n| n.get());
        let [_, commit_limit, _] = memory();
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: a sized structure.
        unsafe { GlobalMemoryStatusEx(&mut m) };
        let mut parts = vec![
            format!("cpu={}", cpu_name()),
            format!("logical_cores={cores}"),
            format!("ram_mb={}", m.ullTotalPhys >> 20),
            format!("commit_limit_mb={}", commit_limit >> 20),
            format!("os={}", os()),
        ];
        parts.extend(crate::host::host().map(adapter));
        parts.join("; ")
    }

    /// The card: its name, memory, driver version and whether the CPU maps
    /// its memory (a resizable BAR).
    fn adapter(host: &crate::host::Host) -> String {
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIDevice, IDXGIFactory4,
        };
        use windows::core::Interface;
        // SAFETY: plain queries of the host's adapter.
        let described = unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()))
                .and_then(|a| {
                    let desc = a.GetDesc1()?;
                    let version = a.CheckInterfaceSupport(&IDXGIDevice::IID).unwrap_or(0) as u64;
                    Ok((desc, version))
                })
        };
        let Ok((desc, version)) = described else { return "gpu=?".to_owned() };
        let name = String::from_utf16_lossy(&desc.Description);
        let [a, b, c, d] = [48, 32, 16, 0].map(|s| version >> s & 0xFFFF);
        format!(
            "gpu={}; vram_mb={}; driver={a}.{b}.{c}.{d}; rebar={}",
            name.trim_end_matches('\0'),
            desc.DedicatedVideoMemory >> 20,
            if host.mapped_card_memory() { "yes" } else { "no" }
        )
    }

    fn cpu_name() -> String {
        let mut raw = [0u8; 48];
        for (i, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
            let r = std::arch::x86_64::__cpuid(leaf);
            for (k, v) in [r.eax, r.ebx, r.ecx, r.edx].into_iter().enumerate() {
                raw[i * 16 + k * 4..i * 16 + k * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        String::from_utf8_lossy(&raw).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_owned()
    }

    /// Windows' product name, version and build, from the registry.
    fn os() -> String {
        use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
        let read = |value: &str| -> String {
            let key: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\0".encode_utf16().collect();
            let name: Vec<u16> = value.encode_utf16().chain([0]).collect();
            let mut buffer = [0u16; 128];
            let mut size = (buffer.len() * 2) as u32;
            // SAFETY: NUL-terminated names and a buffer of the given size.
            let status = unsafe {
                RegGetValueW(
                    HKEY_LOCAL_MACHINE,
                    key.as_ptr(),
                    name.as_ptr(),
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    buffer.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            if status != 0 {
                return String::new();
            }
            let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
            String::from_utf16_lossy(&buffer[..len])
        };
        let build = read("CurrentBuild");
        // (Windows 11 still calls itself Windows 10 there; its builds start at 22000.)
        let mut product = read("ProductName");
        if build.parse::<u32>().is_ok_and(|b| b >= 22000) {
            product = product.replace("Windows 10", "Windows 11");
        }
        format!("{product} {} build {build}", read("DisplayVersion"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_are_grouped_by_name_and_module() {
        assert_eq!(group("title-main", "victory.exe"), Group::Title);
        assert_eq!(group("", "victory-image-b99f876b74d4a77f.dll"), Group::Title);
        assert_eq!(group("victory-list-3", "victory.exe"), Group::Lists);
        assert_eq!(group("victory-submit", "victory.exe"), Group::Submit);
        assert_eq!(group("victory-pipelines-0", "victory.exe"), Group::Pipelines);
        assert_eq!(group("dstorage 7", "victory.exe"), Group::DStorage);
        assert_eq!(group("uploads ahead 1", "victory.exe"), Group::Textures);
        assert_eq!(group("victory-relay", "victory.exe"), Group::CopyBack);
        assert_eq!(group("victory-meter", "victory.exe"), Group::OursOther);
        assert_eq!(group("", "victory.exe"), Group::OursOther);
        assert_eq!(group("", "nvwgf2umx.dll"), Group::Driver);
        assert_eq!(group("", "D3D12Core.dll"), Group::Driver);
        assert_eq!(group("", "ntdll.dll"), Group::System);
    }

    #[test]
    fn percentiles_of_a_second() {
        let mut times = [40.0, 30.0, 35.0, 33.0, 100.0];
        assert_eq!(percentile(&mut times, 50.0), 35.0);
        assert_eq!(percentile(&mut times, 95.0), 100.0);
        assert_eq!(percentile(&mut [], 95.0), 0.0);
    }

    #[test]
    fn the_header_has_a_column_per_value() {
        // 6 frame columns, the total and one per group, 19 more, then 4 of
        // pipeline work.
        assert_eq!(HEADER.split(',').count(), 6 + 1 + GROUPS.len() + 19 + 4);
    }

    #[test]
    fn a_sample_of_this_process_has_every_column() {
        let mut sampler = Sampler::new();
        std::thread::sleep(Duration::from_millis(50));
        let row = sampler.sample();
        assert_eq!(row.trim_end().split(',').count(), HEADER.split(',').count(), "{row}");
        let [private, _, _] = system::process_memory();
        assert!(private > 0);
        let machine = system::describe();
        assert!(machine.contains("cpu=") && machine.contains("ram_mb="), "{machine}");
        eprintln!("{machine}
{HEADER}
{row}");
    }
}
