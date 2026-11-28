//! One tracing setup for every binary.
//!
//! Filter with `VICTORY_LOG` (falls back to `RUST_LOG`), e.g.
//! `VICTORY_LOG=victory_loader=trace,info`. Debug and trace output exist
//! only in builds with the `diagnostics` feature; a plain release build
//! logs info and above whatever the filter asks for.
//!
//! A run also writes what the filter lets through to a log file
//! ([`to_file`]); the console then shows warnings and errors only. From
//! then on no thread waits for either: a line goes into a queue that a
//! thread of its own writes out, and a line that finds the queue full is
//! dropped and counted. A console window stops every thread that writes to
//! it while text in it is selected (its QuickEdit mode, which [`to_file`]
//! switches off for our window), and it is slow when many lines come at
//! once; the threads that log include the title's and the one that submits
//! its GPU work.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::{Duration, Instant};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{LevelFilter, filter_fn};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

/// Lines a queue holds before it drops them.
const FILE_LINES: usize = 16_384;
const CONSOLE_LINES: usize = 1_024;
/// Log files kept in the default folder, the newest.
const KEEP_FILES: usize = 10;

/// Set once the log file is open: the console then shows warnings and
/// errors only.
static FILE_ON: AtomicBool = AtomicBool::new(false);
static FILE: OnceLock<Sink> = OnceLock::new();
static CONSOLE: OnceLock<Sink> = OnceLock::new();
static FILE_DROPPED: AtomicU64 = AtomicU64::new(0);
/// The log file's path, once [`to_file`] opened it.
static PATH: OnceLock<PathBuf> = OnceLock::new();
static CONSOLE_DROPPED: AtomicU64 = AtomicU64::new(0);

pub fn init(default_level: &str) {
    let filter = std::env::var("VICTORY_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(default_level));
    let console = tracing_subscriber::fmt::layer()
        .with_target(true)
        .with_writer(Writer { to: &CONSOLE, else_stderr: true })
        .with_filter(filter_fn(|meta| !FILE_ON.load(Ordering::Relaxed) || *meta.level() <= LevelFilter::WARN));
    let file = tracing_subscriber::fmt::layer()
        .with_target(true)
        .with_ansi(false)
        .with_writer(Writer { to: &FILE, else_stderr: false })
        .with_filter(filter_fn(|_| FILE_ON.load(Ordering::Relaxed)));
    let _ = tracing_subscriber::registry()
        .with(CAP)
        .with(filter)
        .with(console)
        .with(file)
        .try_init();
}

/// Starts the log file and puts the console behind a queue as well; the
/// file's path, or `None` if there is none (the console then shows
/// everything, as before). `VICTORY_LOG_FILE=<file>` names the file,
/// `VICTORY_LOG_FILE=0` keeps to the console. Otherwise it is
/// `logs\victory-<date>-<time>.log` beside the executable, or under
/// `%LOCALAPPDATA%\VIctory\logs` if that folder cannot be written; the
/// newest ten are kept there.
pub fn to_file() -> Option<PathBuf> {
    let asked = std::env::var_os("VICTORY_LOG_FILE").filter(|v| !v.is_empty());
    if asked.as_deref().is_some_and(|v| v == "0") {
        return None;
    }
    let (path, file) = match asked {
        Some(path) => {
            let path = PathBuf::from(path);
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                let _ = std::fs::create_dir_all(parent);
            }
            match std::fs::File::create(&path) {
                Ok(file) => (path, file),
                Err(e) => {
                    eprintln!("VIctory: no log file at {}: {e}", path.display());
                    return None;
                }
            }
        }
        None => {
            let name = format!("victory-{}.log", stamp());
            let opened = default_dirs().into_iter().find_map(|dir| {
                std::fs::create_dir_all(&dir).ok()?;
                let path = dir.join(&name);
                let file = std::fs::File::create(&path).ok()?;
                prune(&dir, KEEP_FILES);
                Some((path, file))
            });
            let Some(opened) = opened else {
                eprintln!("VIctory: no folder for a log file could be written; logging to the console only");
                return None;
            };
            opened
        }
    };
    let _ = PATH.set(path.clone());
    let file = std::io::BufWriter::with_capacity(1 << 16, file);
    let sink = Sink::start("victory log file", FILE_LINES, file, &FILE_DROPPED)?;
    let _ = FILE.set(sink);
    if let Some(sink) = FILE.get() {
        for line in std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner())) {
            sink.send(line);
        }
    }
    if let Some(sink) = Sink::start("victory console", CONSOLE_LINES, std::io::stderr(), &CONSOLE_DROPPED) {
        let _ = CONSOLE.set(sink);
    }
    FILE_ON.store(true, Ordering::Relaxed);
    console::no_quick_edit();
    Some(path)
}

/// The folder of the run's log file, where the run's other files go
/// (`pipelines-<stamp>.txt`); `None` before [`to_file`] or without a file.
pub fn folder() -> Option<&'static Path> {
    PATH.get().and_then(|p| p.parent()).filter(|p| !p.as_os_str().is_empty())
}

/// The run's date and time (`2026-11-27-14-05-09`), as its log file's name has
/// it: the run's other files name themselves with it (`{stamp}` in
/// `VICTORY_FRAMES_CSV` and `VICTORY_TELEMETRY`).
pub fn stamp() -> &'static str {
    static STAMP: OnceLock<String> = OnceLock::new();
    STAMP.get_or_init(local_stamp)
}

/// Writes `text` (one or more lines) into the log file whatever the filter
/// says; before the file is open, once it is (the first [`PENDING_LINES`]),
/// and never in a process that opens none.
pub fn note(text: &str) {
    let mut line = text.as_bytes().to_vec();
    if !line.ends_with(b"\n") {
        line.push(b'\n');
    }
    match FILE.get() {
        Some(sink) => sink.send(line),
        None => {
            let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
            if pending.len() < PENDING_LINES {
                pending.push(line);
            }
        }
    }
}

/// Lines [`note`] was given before the log file was open, written first
/// once it is: the start of a run the console showed.
static PENDING: std::sync::Mutex<Vec<Vec<u8>>> = std::sync::Mutex::new(Vec::new());
const PENDING_LINES: usize = 512;

/// A line of what the console shows of a run (the [`say!`](crate::say) and
/// [`say_err!`](crate::say_err) macros): printed as before, to standard output or
/// standard error, and written into the log file as well, with the time and
/// the target `console` as the log's own lines have them, so that the log
/// holds everything the console window did (the WARN lines are there already).
/// Empty lines are printed only.
pub fn say(text: &str, to_stderr: bool) {
    if to_stderr {
        eprintln!("{text}");
    } else {
        println!("{text}");
    }
    note_console(text);
}

/// The log's side of [`say`] alone: `text` written into the log file as a
/// console line, for what the console shows in another way (a bar redrawn in
/// place).
pub fn note_console(text: &str) {
    let stamp = utc_stamp();
    let lines: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| format!("{stamp}  INFO console: {l}"))
        .collect();
    if !lines.is_empty() {
        note(&lines.join("\n"));
    }
}

/// `println!` that also writes the line into the run's log ([`logging::say`](crate::logging::say)).
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {
        $crate::logging::say(&format!($($arg)*), false)
    };
}

/// `eprintln!` that also writes the line into the run's log ([`logging::say`](crate::logging::say)).
#[macro_export]
macro_rules! say_err {
    ($($arg:tt)*) => {
        $crate::logging::say(&format!($($arg)*), true)
    };
}

/// The time now in coordinated universal time, as the log's lines start
/// (`2026-11-28T04:07:14.093467Z`).
fn utc_stamp() -> String {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = since.as_secs();
    let (year, month, day) = civil(secs / 86_400);
    let rest = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60,
        since.subsec_micros()
    )
}

/// The date of `days` since 1970-01-01 (Howard Hinnant's days-to-civil).
fn civil(days: u64) -> (u16, u16, u16) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year as u16, month as u16, day as u16)
}

/// A line for the console and the log file whatever the filter says (the
/// settings' warnings, which come before the filter's own setting matters).
pub fn warn_line(text: &str) {
    note(text);
    let mut line = text.as_bytes().to_vec();
    if !line.ends_with(b"\n") {
        line.push(b'\n');
    }
    match CONSOLE.get() {
        Some(sink) => sink.send(line),
        None => {
            let _ = std::io::stderr().write_all(&line);
        }
    }
}

/// Waits, `within` at most, until what was logged so far is written out:
/// before the process ends (which stops the writing threads wherever they
/// are).
pub fn flush(within: Duration) {
    let deadline = Instant::now() + within;
    for sink in [FILE.get(), CONSOLE.get()].into_iter().flatten() {
        let (done, written) = sync_channel(1);
        let mut line = Line::Flush(done);
        loop {
            match sink.queue.try_send(line) {
                Ok(()) => break,
                Err(TrySendError::Full(back)) if Instant::now() < deadline => {
                    line = back;
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return,
            }
        }
        let _ = written.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
}

enum Line {
    Text(Vec<u8>),
    /// Says so on the channel once everything before it is written.
    Flush(SyncSender<()>),
}

/// A queue of lines and the thread that writes them.
struct Sink {
    queue: SyncSender<Line>,
    dropped: &'static AtomicU64,
}

impl Sink {
    fn start(name: &str, lines: usize, out: impl Write + Send + 'static, dropped: &'static AtomicU64) -> Option<Sink> {
        let (queue, waiting) = sync_channel(lines);
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || drain(waiting, out, dropped))
            .ok()?;
        Some(Sink { queue, dropped })
    }

    fn send(&self, line: Vec<u8>) {
        if let Err(TrySendError::Full(_)) = self.queue.try_send(Line::Text(line)) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Writes the lines as they come, and flushes whenever none is waiting.
fn drain(waiting: Receiver<Line>, mut out: impl Write, dropped: &AtomicU64) {
    while let Ok(first) = waiting.recv() {
        let mut next = Some(first);
        let mut asked = Vec::new();
        while let Some(line) = next {
            match line {
                Line::Text(text) => {
                    let _ = out.write_all(&text);
                }
                Line::Flush(done) => asked.push(done),
            }
            next = waiting.try_recv().ok();
        }
        let lost = dropped.swap(0, Ordering::Relaxed);
        if lost > 0 {
            let _ = writeln!(out, "VIctory: {lost} log lines dropped: they came faster than they could be written");
        }
        let _ = out.flush();
        for done in asked {
            let _ = done.try_send(());
        }
    }
}

/// Collects one event's text and hands it to its sink when dropped (the
/// formatter writes an event, then drops its writer).
struct Writer {
    to: &'static OnceLock<Sink>,
    /// Without a sink: written to stderr at once (the console before a run
    /// starts its log), or dropped (the file before there is one).
    else_stderr: bool,
}

struct EventText {
    text: Vec<u8>,
    to: &'static OnceLock<Sink>,
    else_stderr: bool,
}

impl<'a> MakeWriter<'a> for Writer {
    type Writer = EventText;

    fn make_writer(&'a self) -> EventText {
        EventText {
            text: Vec::with_capacity(256),
            to: self.to,
            else_stderr: self.else_stderr,
        }
    }
}

impl Write for EventText {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.text.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for EventText {
    fn drop(&mut self) {
        if self.text.is_empty() {
            return;
        }
        match self.to.get() {
            Some(sink) => sink.send(std::mem::take(&mut self.text)),
            None if self.else_stderr => {
                let _ = std::io::stderr().write_all(&self.text);
            }
            None => {}
        }
    }
}

/// Where log files go: `logs` beside the executable, then the user's local
/// application data.
fn default_dirs() -> Vec<PathBuf> {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("logs")));
    let local = std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("VIctory").join("logs"));
    beside.into_iter().chain(local).collect()
}

/// Removes all but the newest `keep` log files of `dir` (their names sort
/// by time).
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut logs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("victory-") && n.ends_with(".log"))
        })
        .collect();
    logs.sort();
    let old = logs.len().saturating_sub(keep);
    for path in &logs[..old] {
        let _ = std::fs::remove_file(path);
    }
}

/// The local date and time, `2026-11-27-14-05-09`.
fn local_stamp() -> String {
    let [year, month, day, hour, minute, second] = console::local_time();
    format!("{year:04}-{month:02}-{day:02}-{hour:02}-{minute:02}-{second:02}")
}

#[cfg(windows)]
mod console {
    use windows_sys::Win32::System::Console::{
        ENABLE_EXTENDED_FLAGS, ENABLE_QUICK_EDIT_MODE, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
    };
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;

    /// Switches off selecting text with the mouse in our console window:
    /// while a selection is up, the window lets no thread write to it.
    /// (Selecting through the window's menu still works; the queue then
    /// drops lines instead of stopping anyone.)
    pub(super) fn no_quick_edit() {
        // SAFETY: plain queries and settings of our own console's input.
        unsafe {
            let input = GetStdHandle(STD_INPUT_HANDLE);
            let mut mode = 0;
            if input.is_null() || GetConsoleMode(input, &mut mode) == 0 {
                return;
            }
            SetConsoleMode(input, (mode & !ENABLE_QUICK_EDIT_MODE) | ENABLE_EXTENDED_FLAGS);
        }
    }

    pub(super) fn local_time() -> [u16; 6] {
        // SAFETY: fills the structure it is given.
        let t = unsafe {
            let mut t = std::mem::zeroed();
            GetLocalTime(&mut t);
            t
        };
        [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond]
    }
}

#[cfg(not(windows))]
mod console {
    pub(super) fn no_quick_edit() {}

    /// Coordinated universal time: no local time zone without a library.
    pub(super) fn local_time() -> [u16; 6] {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let (days, rest) = (secs / 86_400, secs % 86_400);
        let (year, month, day) = super::civil(days);
        [year, month, day, (rest / 3600) as u16, (rest / 60 % 60) as u16, (rest % 60) as u16]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sink_writes_its_lines_in_order_and_flushes() {
        static DROPPED: AtomicU64 = AtomicU64::new(0);
        let (to, written) = std::sync::mpsc::channel::<Vec<u8>>();
        struct Out(std::sync::mpsc::Sender<Vec<u8>>, Vec<u8>);
        impl Write for Out {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.1.extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                let _ = self.0.send(std::mem::take(&mut self.1));
                Ok(())
            }
        }
        let sink = Sink::start("test sink", 8, Out(to, Vec::new()), &DROPPED).unwrap();
        for i in 0..5 {
            sink.send(format!("line {i}\n").into_bytes());
        }
        let (done, ack) = sync_channel(1);
        sink.queue.send(Line::Flush(done)).unwrap();
        ack.recv_timeout(Duration::from_secs(5)).unwrap();
        let all: Vec<u8> = written.try_iter().flatten().collect();
        assert_eq!(String::from_utf8(all).unwrap(), "line 0\nline 1\nline 2\nline 3\nline 4\n");
    }

    #[test]
    fn a_full_queue_drops_lines_instead_of_waiting() {
        static DROPPED: AtomicU64 = AtomicU64::new(0);
        // A writer that blocks, as a console with a selection up does.
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        struct Stuck(std::sync::mpsc::Receiver<()>);
        impl Write for Stuck {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                let _ = self.0.recv();
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let sink = Sink::start("stuck sink", 4, Stuck(blocked), &DROPPED).unwrap();
        let started = Instant::now();
        for _ in 0..100 {
            sink.send(b"x\n".to_vec());
        }
        assert!(started.elapsed() < Duration::from_secs(1), "the sender waited");
        assert!(DROPPED.load(Ordering::Relaxed) >= 90);
        drop(release);
    }

    #[test]
    fn only_the_newest_log_files_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..14 {
            std::fs::write(dir.path().join(format!("victory-2026-11-27-10-00-{i:02}.log")), "").unwrap();
        }
        std::fs::write(dir.path().join("crashes.log"), "").unwrap();
        prune(dir.path(), 10);
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left.len(), 11);
        assert_eq!(left[0], "crashes.log");
        assert_eq!(left[1], "victory-2026-11-27-10-00-04.log");
    }

    #[test]
    fn the_console_lines_are_stamped_as_the_log_lines_are() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_785), (2026, 11, 28));
        assert_eq!(civil(11_016), (2000, 2, 29));
        let stamp = utc_stamp();
        // 2026-11-28T04:07:14.093467Z
        assert_eq!(stamp.len(), 27, "{stamp}");
        assert!(stamp.ends_with('Z') && stamp.as_bytes()[10] == b'T', "{stamp}");
    }

    #[test]
    fn the_stamp_has_the_date_first() {
        let stamp = local_stamp();
        assert_eq!(stamp.len(), 19, "{stamp}");
        assert!(stamp.starts_with("20"), "{stamp}");
    }
}
