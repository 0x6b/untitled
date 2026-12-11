//! Best-effort diagnostics shared by the terminal and desktop editors.

use std::{
    fmt::Write as _,
    fs::{OpenOptions, create_dir_all},
    io::{self, Seek, SeekFrom, Write},
    panic::{set_hook, take_hook},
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

fn record(event: &'static str, level: Level, kind: Option<io::ErrorKind>) {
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
        if let Some(kind) = kind {
            let _ = write!(line, " kind={kind:?}");
        }
        line.push('\n');
        let _ = append(&path, line.as_bytes());
    }
}

/// Record a fixed event name. Never include user-controlled data.
pub fn event(name: &'static str) {
    record(name, Level::Info, None);
}

/// Record a fixed event name only when verbose diagnostics are enabled.
pub fn debug(name: &'static str) {
    record(name, Level::Debug, None);
}

/// Record an I/O error category without formatting its message or cause chain.
pub fn failure(name: &'static str, error: &io::Error) {
    record(name, Level::Error, Some(error.kind()));
}

impl LogOptions {
    /// Run an editor invocation without logging arguments or panic payloads.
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
                record("runtime.panic", Level::Error, None);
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
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn reaching_the_limit_keeps_history_until_the_next_record() -> io::Result<()> {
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
