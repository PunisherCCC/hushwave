//! Crash recovery for the desktop app.
//!
//! Layers, from most to least common:
//!
//! 1. Audio engine failure (device error, real-time thread panic): handled
//!    by the controller, which restarts the engine with back-off.
//! 2. Controller thread panic: caught (`catch_unwind`) and the supervisor is
//!    started again after a pause.
//! 3. UI thread panic: the panic hook writes it to the log synchronously,
//!    relaunches the app with `--recovered` (unless it already crashed
//!    [`MAX_RESTARTS`] times within [`RESTART_WINDOW_SECS`]) and exits at
//!    once. It does not wait for the unwind: winit holds a panic caught in
//!    its window procedure until the next UI event, which may never come
//!    while the app sits in the tray.
//! 4. Hard crash (access violation, stack overflow, abort): the unhandled
//!    exception filter appends the exception code and address to
//!    `crash.log` (no allocation). A watchdog process (`hushwave.exe
//!    --watchdog <pid>`, no UI, ~2 MB) waits on the app's process handle
//!    and relaunches it when it ends with an exception code. A normal quit
//!    (0), an error exit (1), "End task" (1) or a panic restart (2) are left
//!    alone. (Windows Error Reporting's own restart is not used: current
//!    Windows only offers it through a dialog that is hidden by default.)
//!
//! Whatever happens to the process, "Hushwave Mic" never plays garbage: the
//! driver outputs silence as soon as the ring stops being fed.
//!
//! A session marker file is created at start and removed on a clean exit;
//! finding it at start means the previous session ended abnormally.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set once the app is running: a panic on the UI thread then restarts the
/// process (see [`fatal_restart`]).
static RESTART_ON_UI_PANIC: AtomicBool = AtomicBool::new(false);

/// Arm [`fatal_restart`] for panics on the UI ("main") thread.
pub fn arm_ui_panic_restart() {
    RESTART_ON_UI_PANIC.store(true, Ordering::SeqCst);
}

/// The process cannot continue: record the crash, start a new instance
/// unless crashes repeat too often, flush the log and exit.
pub fn fatal_restart() -> ! {
    let restart = crate::logging::dir().is_some_and(record_crash);
    if restart && relaunch() {
        log::error!("the app crashed; started a new instance");
    } else {
        log::error!(
            "the app crashed {MAX_RESTARTS} times within {} minutes; not restarting",
            RESTART_WINDOW_SECS / 60
        );
    }
    crate::logging::flush();
    std::process::exit(2)
}

/// Restarts allowed within [`RESTART_WINDOW_SECS`] before giving up.
pub const MAX_RESTARTS: usize = 3;
pub const RESTART_WINDOW_SECS: u64 = 600;
/// Command-line flag of a process started by crash recovery.
pub const RECOVERED_FLAG: &str = "--recovered";
/// `--watchdog <pid>`: watch that process, restart it if it crashes.
pub const WATCHDOG_FLAG: &str = "--watchdog";

/// Exit codes of a process killed by an unhandled exception are NTSTATUS
/// error / custom exception codes (0xC0000005 access violation, 0xC00000FD
/// stack overflow, 0xC0000409 fail-fast/abort, 0xE…… software exceptions).
pub fn is_crash_exit(code: u32) -> bool {
    code >= 0x8000_0000
}

const HISTORY_FILE: &str = "crashes.txt";
const MARKER_FILE: &str = "session.lock";
pub const CRASH_LOG: &str = "crash.log";

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Crash times (Unix seconds) recorded in `text`, one per line.
pub fn parse_history(text: &str) -> Vec<u64> {
    text.lines().filter_map(|l| l.trim().parse().ok()).collect()
}

/// Should a crash at `now` lead to a restart, given earlier crash times?
/// Returns the history to store (old entries pruned, `now` added).
pub fn restart_decision(history: &[u64], now: u64) -> (bool, Vec<u64>) {
    let mut recent: Vec<u64> = history
        .iter()
        .copied()
        .filter(|&t| t <= now && now - t < RESTART_WINDOW_SECS)
        .collect();
    let allow = recent.len() < MAX_RESTARTS;
    recent.push(now);
    (allow, recent)
}

/// Record a crash in `dir` and decide whether to restart.
pub fn record_crash(dir: &Path) -> bool {
    let path = dir.join(HISTORY_FILE);
    let history = std::fs::read_to_string(&path)
        .map(|t| parse_history(&t))
        .unwrap_or_default();
    let (allow, keep) = restart_decision(&history, unix_now());
    let text: String = keep.iter().map(|t| format!("{t}\n")).collect();
    let _ = std::fs::write(&path, text);
    allow
}

/// Marks a running session; dropped (or `end`ed) on a clean exit.
pub struct SessionMarker {
    path: PathBuf,
}

impl SessionMarker {
    /// Create the marker. Returns it and whether a previous session's marker
    /// was still there (that session did not exit cleanly).
    pub fn begin(dir: &Path) -> (SessionMarker, bool) {
        let path = dir.join(MARKER_FILE);
        let unclean = path.exists();
        let _ = std::fs::write(&path, format!("{}\n", std::process::id()));
        (SessionMarker { path }, unclean)
    }

    /// Clean exit: remove the marker.
    pub fn end(self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Text of a panic payload.
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "(non-text panic payload)".to_string()
    }
}

/// Log every panic synchronously, with thread name, location and backtrace.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let msg = panic_message(info.payload());
        let at = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown location".into());
        let bt = std::backtrace::Backtrace::force_capture();
        let line = format!(
            "{} [PANIC] thread '{name}' panicked at {at}: {msg}\n{bt}",
            crate::logging::timestamp()
        );
        crate::logging::write_now(&line);
        if cfg!(debug_assertions) {
            eprintln!("{line}");
        }
        if thread.name() == Some("main") && RESTART_ON_UI_PANIC.load(Ordering::SeqCst) {
            fatal_restart();
        }
    }));
}

/// Start a new copy of this program with `--recovered`.
pub fn relaunch() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    // Keep the original flags except a previous --recovered.
    let args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| a != RECOVERED_FLAG)
        .collect();
    std::process::Command::new(exe)
        .args(args)
        .arg(RECOVERED_FLAG)
        .spawn()
        .is_ok()
}

/// Crash drill, from `HUSHWAVE_CRASH_TEST`: `ui`, `controller` or `native`,
/// optionally followed by `:<seconds>` (default 5). Used to verify the
/// recovery paths on a real machine; never set in normal use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drill {
    /// Panic on the UI thread → logged, app relaunched.
    UiPanic,
    /// Panic in the engine controller → controller restarted in place.
    ControllerPanic,
    /// Unhandled Windows exception → `crash.log`, the watchdog restarts the
    /// app.
    Native,
}

pub fn parse_drill(text: &str) -> Option<(Drill, u64)> {
    let (kind, secs) = match text.split_once(':') {
        Some((k, s)) => (k, s.trim().parse().ok()?),
        None => (text, 5),
    };
    let d = match kind.trim().to_ascii_lowercase().as_str() {
        "ui" => Drill::UiPanic,
        "controller" => Drill::ControllerPanic,
        "native" => Drill::Native,
        _ => return None,
    };
    Some((d, secs))
}

#[cfg(windows)]
pub use native::{
    install_native_handler, raise_native_exception, run_watchdog, spawn_watchdog, WATCHDOG_MUTEX,
};

#[cfg(windows)]
mod native {
    use std::path::Path;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::core::{w, HSTRING};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, WriteFile, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_ALWAYS,
    };
    use windows::Win32::System::Diagnostics::Debug::{
        RaiseException, SetUnhandledExceptionFilter, EXCEPTION_POINTERS,
    };
    use windows::Win32::System::SystemInformation::GetLocalTime;
    use windows::Win32::System::Threading::{
        CreateMutexW, GetExitCodeProcess, OpenProcess, WaitForSingleObject, INFINITE,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };

    /// Held by the watchdog while it runs (`--quit` waits for it too).
    pub const WATCHDOG_MUTEX: windows::core::PCWSTR = w!("Local\\HushwaveWatchdog");

    /// `crash.log`, opened at start so the filter does not have to.
    static CRASH_FILE: AtomicIsize = AtomicIsize::new(0);
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

    /// Fixed-size line builder: no heap allocation inside the filter.
    struct Line {
        buf: [u8; 160],
        len: usize,
    }

    impl Line {
        fn push(&mut self, s: &[u8]) {
            for &b in s {
                if self.len < self.buf.len() {
                    self.buf[self.len] = b;
                    self.len += 1;
                }
            }
        }
        fn dec(&mut self, v: u32, width: usize) {
            let mut d = [b'0'; 10];
            let mut x = v;
            for slot in d.iter_mut().rev() {
                *slot = b'0' + (x % 10) as u8;
                x /= 10;
            }
            self.push(&d[10 - width.min(10)..]);
        }
        fn hex(&mut self, v: u64, digits: usize) {
            const H: &[u8; 16] = b"0123456789ABCDEF";
            self.push(b"0x");
            for i in (0..digits).rev() {
                self.push(&[H[((v >> (i * 4)) & 0xF) as usize]]);
            }
        }
    }

    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        let raw = CRASH_FILE.load(Ordering::Relaxed);
        if raw == 0 || info.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // SAFETY: Windows passes valid exception pointers to the filter.
        let record = unsafe { (*info).ExceptionRecord };
        if record.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // SAFETY: checked non-null above.
        let (code, addr) = unsafe {
            (
                (*record).ExceptionCode.0 as u32,
                (*record).ExceptionAddress as u64,
            )
        };
        // SAFETY: GetLocalTime only fills the struct.
        let t = unsafe { GetLocalTime() };
        let mut l = Line {
            buf: [0; 160],
            len: 0,
        };
        l.dec(t.wYear as u32, 4);
        l.push(b"-");
        l.dec(t.wMonth as u32, 2);
        l.push(b"-");
        l.dec(t.wDay as u32, 2);
        l.push(b" ");
        l.dec(t.wHour as u32, 2);
        l.push(b":");
        l.dec(t.wMinute as u32, 2);
        l.push(b":");
        l.dec(t.wSecond as u32, 2);
        l.push(b" [CRASH] unhandled exception ");
        l.hex(code as u64, 8);
        l.push(b" at ");
        l.hex(addr, 16);
        l.push(b" (the watchdog restarts Hushwave)\r\n");
        let mut written = 0u32;
        // SAFETY: valid handle opened in `install_native_handler`; the buffer
        // lives on this stack frame.
        let _ = unsafe {
            WriteFile(
                HANDLE(raw as _),
                Some(&l.buf[..l.len]),
                Some(&mut written),
                None,
            )
        };
        // Let Windows Error Reporting handle (and restart) the process.
        EXCEPTION_CONTINUE_SEARCH
    }

    /// Open `dir\crash.log` and install the unhandled-exception filter.
    pub fn install_native_handler(dir: &Path) {
        let path = HSTRING::from(dir.join(super::CRASH_LOG).as_os_str());
        // SAFETY: plain file creation; the handle stays open for the
        // lifetime of the process on purpose.
        let handle = unsafe {
            CreateFileW(
                &path,
                FILE_APPEND_DATA.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        if let Ok(h) = handle {
            CRASH_FILE.store(h.0 as isize, Ordering::Relaxed);
            // SAFETY: installs a process-wide filter function with the
            // required signature.
            unsafe {
                SetUnhandledExceptionFilter(Some(filter));
            }
        }
    }

    /// Crash drill: raise an unhandled, non-continuable Windows exception.
    pub fn raise_native_exception() {
        const DRILL_CODE: u32 = 0xE048_5744; // "HWD" custom exception code
        const EXCEPTION_NONCONTINUABLE: u32 = 1;
        // SAFETY: raising an exception is the intended effect; nothing handles it.
        unsafe { RaiseException(DRILL_CODE, EXCEPTION_NONCONTINUABLE, None) };
    }

    /// Start the watchdog for the current process.
    pub fn spawn_watchdog() {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let r = std::process::Command::new(exe)
            .arg(super::WATCHDOG_FLAG)
            .arg(std::process::id().to_string())
            .spawn();
        if let Err(e) = r {
            log::warn!("cannot start the watchdog: {e}");
        }
    }

    /// `--watchdog <pid>`: wait for that process to end; restart it if it
    /// crashed. Returns the exit code for this watchdog process.
    pub fn run_watchdog(pid: u32) -> i32 {
        // SAFETY: plain Win32 calls; handles are closed before returning
        // (the mutex is released when the process exits).
        unsafe {
            let _mutex = CreateMutexW(None, false, WATCHDOG_MUTEX);
            let Ok(process) = OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            ) else {
                return 1;
            };
            WaitForSingleObject(process, INFINITE);
            let mut code = 0u32;
            let got = GetExitCodeProcess(process, &mut code).is_ok();
            let _ = CloseHandle(process);
            if !got || !super::is_crash_exit(code) {
                return 0;
            }
            crate::logging::init(crate::logging::default_dir(), log::LevelFilter::Info, false);
            log::error!("Hushwave (pid {pid}) crashed with exception {code:#010X}");
            let restart = crate::logging::dir().is_some_and(super::record_crash);
            if restart {
                let ok = std::env::current_exe()
                    .and_then(|exe| {
                        std::process::Command::new(exe)
                            .arg(super::RECOVERED_FLAG)
                            .spawn()
                    })
                    .is_ok();
                if ok {
                    log::error!("watchdog started a new instance");
                } else {
                    log::error!("watchdog could not start a new instance");
                }
            } else {
                log::error!(
                    "the app crashed {} times within {} minutes; not restarting",
                    super::MAX_RESTARTS,
                    super::RESTART_WINDOW_SECS / 60
                );
            }
            crate::logging::flush();
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restarts_until_the_limit() {
        let mut h: Vec<u64> = Vec::new();
        let mut allowed = 0;
        for i in 0..5 {
            let (ok, keep) = restart_decision(&h, 1000 + i * 10);
            allowed += ok as usize;
            h = keep;
        }
        assert_eq!(allowed, MAX_RESTARTS);
    }

    #[test]
    fn old_crashes_are_forgotten() {
        let (ok, keep) = restart_decision(&[10, 20, 30], 30 + RESTART_WINDOW_SECS + 1);
        assert!(ok);
        assert_eq!(keep, vec![30 + RESTART_WINDOW_SECS + 1]);
        // Clock moved backwards: future entries are ignored, not trusted.
        let (ok, _) = restart_decision(&[5000, 5001, 5002], 100);
        assert!(ok);
    }

    #[test]
    fn history_parsing_ignores_junk() {
        assert_eq!(parse_history("1\n 2 \nx\n\n3"), vec![1, 2, 3]);
    }

    #[test]
    fn session_marker_detects_unclean_exit() {
        let d = std::env::temp_dir().join(format!("hushwave-crash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("mkdir");
        let (m, unclean) = SessionMarker::begin(&d);
        assert!(!unclean);
        drop(m); // simulated crash: marker left behind
        let (m, unclean) = SessionMarker::begin(&d);
        assert!(unclean);
        m.end();
        let (_m, unclean) = SessionMarker::begin(&d);
        assert!(!unclean);
        assert!(record_crash(&d));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn crash_exit_codes() {
        for c in [0xC000_0005u32, 0xC000_00FD, 0xC000_0409, 0xE048_5744] {
            assert!(is_crash_exit(c), "{c:#x}");
        }
        for c in [0u32, 1, 2, 101] {
            assert!(!is_crash_exit(c), "{c}");
        }
    }

    #[test]
    fn drill_parsing() {
        assert_eq!(parse_drill("ui"), Some((Drill::UiPanic, 5)));
        assert_eq!(parse_drill("Native:65"), Some((Drill::Native, 65)));
        assert_eq!(
            parse_drill("controller: 2"),
            Some((Drill::ControllerPanic, 2))
        );
        assert_eq!(parse_drill("disk"), None);
        assert_eq!(parse_drill("ui:soon"), None);
    }

    #[test]
    fn payload_text() {
        let p: Box<dyn std::any::Any + Send> = Box::new("boom");
        assert_eq!(panic_message(p.as_ref()), "boom");
        let p: Box<dyn std::any::Any + Send> = Box::new(String::from("bang"));
        assert_eq!(panic_message(p.as_ref()), "bang");
    }
}
