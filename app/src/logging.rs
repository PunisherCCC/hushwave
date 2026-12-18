//! Log file for the desktop app.
//!
//! `%LOCALAPPDATA%\Hushwave\logs\hushwave.log`, rotated at 1 MiB into
//! `hushwave.1.log` and `hushwave.2.log` (at most ~3 MiB on disk).
//!
//! Logging calls only format the line and hand it to a writer thread over a
//! bounded channel; they never block on the disk. Lines are dropped (and
//! counted) if the channel is full. Real-time audio threads never log at
//! all: the engine reports through atomics, and the controller thread turns
//! those into log lines.
//!
//! Panics are written synchronously (see `crash.rs`), so they reach the disk
//! even if the process dies right after.

use log::{Level, LevelFilter, Log, Metadata, Record};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Rotate when the file grows beyond this.
pub const MAX_LOG_BYTES: u64 = 1024 * 1024;
/// Rotated files kept besides the current one.
pub const KEEP_ROTATED: usize = 2;
const QUEUE_LINES: usize = 1024;
pub const LOG_FILE: &str = "hushwave.log";

enum Msg {
    Line(String),
    Flush(SyncSender<()>),
}

struct FileLogger {
    level: LevelFilter,
    tx: Mutex<SyncSender<Msg>>,
    dropped: AtomicU64,
    echo_stderr: bool,
}

static LOGGER: OnceLock<FileLogger> = OnceLock::new();
static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Local wall-clock time "YYYY-MM-DD HH:MM:SS.mmm".
pub fn timestamp() -> String {
    #[cfg(windows)]
    {
        // SAFETY: GetLocalTime only fills the returned struct.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
        )
    }
    #[cfg(not(windows))]
    {
        let d = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        format!("{}.{:03} UTC", d.as_secs(), d.subsec_millis())
    }
}

fn level_tag(l: Level) -> &'static str {
    match l {
        Level::Error => "ERROR",
        Level::Warn => "WARN ",
        Level::Info => "INFO ",
        Level::Debug => "DEBUG",
        Level::Trace => "TRACE",
    }
}

/// One log line (without the trailing newline).
pub fn format_line(
    time: &str,
    level: Level,
    target: &str,
    msg: &std::fmt::Arguments<'_>,
) -> String {
    // Our own modules are "hushwave::x"; keep only "x". Others keep their name.
    let target = target.strip_prefix("hushwave::").unwrap_or(target);
    format!("{time} [{}] {target}: {msg}", level_tag(level))
}

impl Log for FileLogger {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        m.level() <= self.level
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format_line(&timestamp(), record.level(), record.target(), record.args());
        if self.echo_stderr {
            let _ = writeln!(std::io::stderr(), "{line}");
        }
        let Ok(tx) = self.tx.lock() else { return };
        match tx.try_send(Msg::Line(line)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn flush(&self) {
        let (ack_tx, ack_rx) = sync_channel(1);
        let sent = self
            .tx
            .lock()
            .map(|tx| tx.send(Msg::Flush(ack_tx)).is_ok())
            .unwrap_or(false);
        if sent {
            let _ = ack_rx.recv_timeout(Duration::from_secs(2));
        }
    }
}

/// Size-based rotation: `name.log` → `name.1.log` → `name.2.log` → deleted.
pub fn rotate(dir: &Path, file: &str, keep: usize) {
    let stem = file.strip_suffix(".log").unwrap_or(file);
    let numbered = |i: usize| dir.join(format!("{stem}.{i}.log"));
    let _ = std::fs::remove_file(numbered(keep));
    for i in (1..keep).rev() {
        let _ = std::fs::rename(numbered(i), numbered(i + 1));
    }
    let _ = std::fs::rename(dir.join(file), numbered(1));
}

struct Writer {
    dir: PathBuf,
    file: Option<File>,
    size: u64,
}

impl Writer {
    fn open(&mut self) {
        let path = self.dir.join(LOG_FILE);
        self.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        self.size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    }

    fn write(&mut self, line: &str) {
        if self.file.is_none() {
            self.open();
        }
        if self.size > MAX_LOG_BYTES {
            self.file = None;
            rotate(&self.dir, LOG_FILE, KEEP_ROTATED);
            self.open();
        }
        if let Some(f) = self.file.as_mut() {
            if writeln!(f, "{line}").is_ok() {
                self.size += line.len() as u64 + 1;
            }
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        while let Ok(msg) = rx.recv() {
            let mut acks = Vec::new();
            let mut handle = |m: Msg, w: &mut Writer| match m {
                Msg::Line(l) => w.write(&l),
                Msg::Flush(ack) => acks.push(ack),
            };
            handle(msg, &mut self);
            // Drain what queued up meanwhile, then flush once.
            while let Ok(m) = rx.try_recv() {
                handle(m, &mut self);
            }
            if let Some(f) = self.file.as_mut() {
                let _ = f.flush();
            }
            for a in acks {
                let _ = a.send(());
            }
        }
    }
}

/// Folder holding the logs: `%LOCALAPPDATA%\Hushwave\logs` (or the
/// `HUSHWAVE_LOG_DIR` override).
pub fn default_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("HUSHWAVE_LOG_DIR") {
        return Some(PathBuf::from(d));
    }
    if let Some(data) = crate::paths::portable() {
        return Some(data.join("logs"));
    }
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Hushwave").join("logs"))
}

/// Parse a level name ("error" … "trace", "off").
pub fn parse_level(s: &str) -> Option<LevelFilter> {
    Some(match s.trim().to_ascii_lowercase().as_str() {
        "off" => LevelFilter::Off,
        "error" => LevelFilter::Error,
        "warn" | "warning" => LevelFilter::Warn,
        "info" => LevelFilter::Info,
        "debug" => LevelFilter::Debug,
        "trace" => LevelFilter::Trace,
        _ => return None,
    })
}

/// Install the file logger. Returns the log folder (if one could be
/// created). Safe to call once; later calls do nothing.
pub fn init(dir: Option<PathBuf>, level: LevelFilter, echo_stderr: bool) -> Option<PathBuf> {
    let dir = dir.filter(|d| std::fs::create_dir_all(d).is_ok());
    let (tx, rx) = sync_channel(QUEUE_LINES);
    if let Some(d) = &dir {
        let writer = Writer {
            dir: d.clone(),
            file: None,
            size: 0,
        };
        let spawned = std::thread::Builder::new()
            .name("hushwave-log".into())
            .spawn(move || writer.run(rx));
        if spawned.is_err() {
            return None;
        }
        let _ = LOG_DIR.set(d.clone());
    }
    let logger = LOGGER.get_or_init(|| FileLogger {
        level,
        tx: Mutex::new(tx),
        dropped: AtomicU64::new(0),
        echo_stderr,
    });
    if log::set_logger(logger).is_ok() {
        log::set_max_level(level);
    }
    dir
}

/// The folder `init` set up, if any.
pub fn dir() -> Option<&'static Path> {
    LOG_DIR.get().map(PathBuf::as_path)
}

/// Lines lost because the queue was full.
pub fn dropped_lines() -> u64 {
    LOGGER
        .get()
        .map(|l| l.dropped.load(Ordering::Relaxed))
        .unwrap_or(0)
}

/// Write everything queued so far to disk (waits up to 2 s).
pub fn flush() {
    if let Some(l) = LOGGER.get() {
        l.flush();
    }
}

/// Append `line` to the log file right now, bypassing the queue (used for
/// panics, when the process may be about to die).
pub fn write_now(line: &str) {
    if let Some(d) = dir() {
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(d.join(LOG_FILE))
        {
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hushwave-log-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("mkdir");
        d
    }

    #[test]
    fn line_format() {
        let l = format_line(
            "2026-12-13 10:00:00.000",
            Level::Warn,
            "hushwave::controller",
            &format_args!("engine failed: {}", 3),
        );
        assert_eq!(
            l,
            "2026-12-13 10:00:00.000 [WARN ] controller: engine failed: 3"
        );
        let l = format_line("t", Level::Info, "winit", &format_args!("x"));
        assert_eq!(l, "t [INFO ] winit: x");
    }

    #[test]
    fn timestamp_shape() {
        let t = timestamp();
        #[cfg(windows)]
        {
            assert_eq!(t.len(), 23, "{t}");
            assert_eq!(&t[4..5], "-");
            assert_eq!(&t[19..20], ".");
        }
        assert!(!t.is_empty());
    }

    #[test]
    fn rotation_keeps_a_bounded_history() {
        let d = temp_dir("rot");
        for round in 0..5 {
            std::fs::write(d.join(LOG_FILE), format!("round {round}")).expect("write");
            rotate(&d, LOG_FILE, 2);
        }
        assert!(!d.join(LOG_FILE).exists());
        assert_eq!(
            std::fs::read_to_string(d.join("hushwave.1.log")).expect("1"),
            "round 4"
        );
        assert_eq!(
            std::fs::read_to_string(d.join("hushwave.2.log")).expect("2"),
            "round 3"
        );
        assert!(!d.join("hushwave.3.log").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn writer_rotates_by_size() {
        let d = temp_dir("size");
        let (tx, rx) = sync_channel(QUEUE_LINES);
        let w = Writer {
            dir: d.clone(),
            file: None,
            size: 0,
        };
        let t = std::thread::spawn(move || w.run(rx));
        let line = "x".repeat(1000);
        for _ in 0..2200 {
            tx.send(Msg::Line(line.clone())).expect("send");
        }
        drop(tx);
        t.join().expect("writer");
        let cur = std::fs::metadata(d.join(LOG_FILE)).expect("current").len();
        let old = std::fs::metadata(d.join("hushwave.1.log"))
            .expect("rotated")
            .len();
        assert!(cur <= MAX_LOG_BYTES + 1001, "{cur}");
        assert!(old > MAX_LOG_BYTES, "{old}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn levels_parse() {
        assert_eq!(parse_level("Debug"), Some(LevelFilter::Debug));
        assert_eq!(parse_level("warning"), Some(LevelFilter::Warn));
        assert_eq!(parse_level("loud"), None);
    }
}
