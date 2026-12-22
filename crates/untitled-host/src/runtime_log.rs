//! Best-effort diagnostics shared by the terminal and desktop editors.

use std::{
    backtrace::Backtrace,
    fmt::Write as _,
    fs::{OpenOptions, create_dir_all},
    io::{self, Seek, SeekFrom, Write},
    panic::{PanicHookInfo, set_hook, take_hook},
    path::{Path, PathBuf},
    process::id,
    sync::OnceLock,
};

#[cfg(not(target_os = "macos"))]
use dirs::data_local_dir;
#[cfg(target_os = "macos")]
use dirs::home_dir;
#[cfg(not(target_os = "macos"))]
use dirs::state_dir;
use jiff::Timestamp;

const MAX_BYTES: u64 = 5_000_000;
static LEVEL: OnceLock<Level> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
enum Level {
    Off,
    Error,
    Info,
    Debug,
}

#[derive(clap::Args)]
pub struct LogOptions {
    /// Minimum level for the local diagnostics file.
    #[arg(long, env = "UNTITLED_LOG_LEVEL", value_enum, default_value = "info")]
    log_level: Level,
}

fn path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let dir = home_dir()?.join("Library/Logs/untitled");
    #[cfg(not(target_os = "macos"))]
    let dir = state_dir().or_else(data_local_dir)?.join("untitled/logs");
    Some(dir.join("runtime.log"))
}

fn append(path: &Path, line: &[u8]) -> io::Result<()> {
    if line.len() as u64 > MAX_BYTES {
        return Ok(());
    }
    create_dir_all(path.parent().unwrap())?;
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    // Check and write on the same locked handle. A second process (including a
    // file-open helper) must never append based on an obsolete file size.
    file.try_lock()?;
    let size = file.metadata()?.len();
    if size > MAX_BYTES - line.len() as u64 {
        file.set_len(0)?;
    } else {
        file.seek(SeekFrom::End(0))?;
    }
    file.write_all(line)
}

fn record(event: &'static str, level: Level, details: impl FnOnce(&mut String)) {
    if level > LEVEL.get().copied().unwrap_or(Level::Off) {
        return;
    }
    if let Some(path) = path() {
        let now = Timestamp::now();
        let pid = id();
        let level = match level {
            Level::Off => return,
            Level::Error => "ERROR",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        };
        let mut line = format!("{now} pid={pid} {level} {event}");
        details(&mut line);
        line.push('\n');
        let _ = append(&path, line.as_bytes());
    }
}

fn panic_details(line: &mut String, info: &PanicHookInfo<'_>) {
    if let Some(location) = info.location() {
        let file = source_name(location.file());
        let _ = write!(line, " location={file}:{}:{}", location.line(), location.column());
    }
    if let Some(message) = info.payload_as_str() {
        // Leave room for the stack even if a panic formats a whole buffer.
        let end = message.floor_char_boundary(4096);
        let _ = write!(line, " message={:?}", &message[..end]);
        if end < message.len() {
            line.push_str(" [truncated]");
        }
    }
    // Full formatting retains addresses even when the distribution has no symbols.
    line.push_str("\nstack backtrace:");
    const TRUNCATED: &str = "\n    [truncated]";
    for frame in format!("{:#}", Backtrace::force_capture()).lines() {
        let before = line.len();
        line.push('\n');
        if let Some(source) = frame.trim_start().strip_prefix("at ") {
            line.push_str("       at ");
            line.push_str(source_name(source));
        } else {
            line.push_str(frame);
        }
        if line.len() + TRUNCATED.len() + 1 > MAX_BYTES as usize {
            line.truncate(before);
            line.push_str(TRUNCATED);
            break;
        }
    }
}

fn source_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Record a fixed event name. Never include user-controlled data.
pub fn event(name: &'static str) {
    record(name, Level::Info, |_| {});
}

/// Record a fixed event name only when verbose diagnostics are enabled.
pub fn debug(name: &'static str) {
    record(name, Level::Debug, |_| {});
}

/// Record the category and OS code without formatting the message or cause chain.
pub fn failure(name: &'static str, error: &io::Error) {
    record(name, Level::Error, |line| {
        let _ = write!(line, " kind={:?}", error.kind());
        if let Some(code) = error.raw_os_error() {
            let _ = write!(line, " os_error={code}");
        }
    });
}

impl LogOptions {
    /// Run an editor invocation with local diagnostics, including panic messages.
    pub fn run(
        self,
        start: &'static str,
        editor: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        if matches!(self.log_level, Level::Off) {
            return editor();
        }
        if LEVEL.set(self.log_level).is_ok() {
            let previous = take_hook();
            set_hook(Box::new(move |info| {
                record("runtime.panic", Level::Error, |line| {
                    panic_details(line, info);
                });
                previous(info);
            }));
        }
        event(start);
        editor()
            .inspect(|()| event("runtime.exited"))
            .inspect_err(|err| failure("runtime.failed", err))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(all(target_os = "linux", test))]
    use std::env::current_exe;
    #[cfg(all(target_os = "linux", test))]
    use std::env::var;
    #[cfg(all(target_os = "linux", test))]
    use std::fs::read_to_string;
    #[cfg(all(target_os = "linux", test))]
    use std::process::Command;
    use std::sync::Mutex;

    use tempfile::tempdir;

    use super::*;

    // Spawning the panic test child can briefly keep another test's file lock alive.
    static LOG_TEST_LOCK: Mutex<()> = Mutex::new(());

    // Isolate the process-wide hook and redirect the real log into a temporary directory.
    #[cfg(target_os = "linux")]
    #[test]
    fn panic_log_includes_message_and_stack() -> io::Result<()> {
        if let Ok(message) = var("UNTITLED_TEST_PANIC") {
            return LogOptions { log_level: Level::Error }.run("test.started", || {
                panic!("invalid cursor: {message}");
            });
        }
        let _guard = LOG_TEST_LOCK.lock().unwrap();
        let dir = tempdir()?;
        let path = dir.path().join("untitled/logs/runtime.log");
        append(&path, b"old\n")?;
        OpenOptions::new().write(true).open(&path)?.set_len(MAX_BYTES - 128)?;
        let output = Command::new(current_exe()?)
            .args(["--exact", "runtime_log::tests::panic_log_includes_message_and_stack"])
            .env("UNTITLED_TEST_PANIC", "42\n次の行")
            .env("XDG_STATE_HOME", dir.path())
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .output()?;
        assert!(!output.status.success());
        let log = read_to_string(path)?;
        assert!(log.len() as u64 <= MAX_BYTES);
        assert!(!log.starts_with("old"));
        assert!(log.contains("ERROR runtime.panic location=runtime_log.rs:"));
        assert!(log.contains(" message=\"invalid cursor: 42\\n次の行\"\nstack backtrace:\n"));
        assert!(log.contains("0x"));
        assert!(!log.contains(env!("CARGO_MANIFEST_DIR")));
        Ok(())
    }

    #[test]
    fn reaching_the_limit_keeps_history_until_the_next_record() -> io::Result<()> {
        let _guard = LOG_TEST_LOCK.lock().unwrap();
        let dir = tempdir()?;
        let path = dir.path().join("logs/runtime.log");
        let line = b"last before reset\n";
        append(&path, b"first\n")?;
        OpenOptions::new()
            .write(true)
            .open(&path)?
            .set_len(MAX_BYTES - line.len() as u64)?;
        append(&path, line)?;
        let data = std::fs::read(&path)?;
        assert_eq!(data.len() as u64, MAX_BYTES);
        assert!(data.starts_with(b"first\n"));
        assert!(data.ends_with(line));

        append(&path, b"first after reset\n")?;
        assert_eq!(std::fs::read(&path)?, b"first after reset\n");
        assert_eq!(path.parent().unwrap().read_dir()?.count(), 1);
        Ok(())
    }

    #[test]
    fn a_contending_writer_cannot_reset_the_log() -> io::Result<()> {
        let _guard = LOG_TEST_LOCK.lock().unwrap();
        let dir = tempdir()?;
        let path = dir.path().join("runtime.log");
        append(&path, b"old\n")?;
        let file = OpenOptions::new().write(true).open(&path)?;
        file.set_len(MAX_BYTES)?;
        file.lock()?;

        let result = append(&path, b"new\n");
        drop(file);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(path.metadata()?.len(), MAX_BYTES);
        append(&path, b"new\n")?;
        assert_eq!(std::fs::read(&path)?, b"new\n");
        Ok(())
    }
}
