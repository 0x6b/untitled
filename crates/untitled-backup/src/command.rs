use std::{
    fs::{File, OpenOptions, create_dir_all},
    io::{Error, ErrorKind, Result},
    path::{Path, PathBuf},
};

use super::{restore, server};

pub(super) const LIMIT: usize = 512 * 1024 * 1024;
pub(super) const FILEKEY: &str = "1.13.1";

#[derive(clap::Args)]
pub struct Options {
    /// Encrypt the complete editor backup in the current directory. Close both editors first.
    #[arg(long, group = "utility", conflicts_with = "paths")]
    backup: bool,
    /// Restore an encrypted backup after confirmation. Close both editors first.
    #[arg(
        long,
        value_name = "FILE.zip.filekey",
        group = "utility",
        conflicts_with = "paths"
    )]
    restore: Option<PathBuf>,
}

pub(super) struct Roots {
    pub state: PathBuf,
    pub data: PathBuf,
    pub config: PathBuf,
}

impl Roots {
    fn current() -> Result<Self> {
        let root = |path: Option<PathBuf>| {
            path.map(|p| p.join("untitled"))
                .ok_or_else(|| Error::other("Missing user directory"))
        };
        Ok(Self {
            state: root(dirs::state_dir().or_else(dirs::data_local_dir))?,
            data: root(dirs::data_local_dir())?,
            config: root(dirs::config_dir())?,
        })
    }

    // session.lock moves with the retired directory. Keep this guard outside it until
    // the editor exits or the entire restore (including rollback) has finished.
    fn lock(&self) -> Result<File> {
        let parent = self.state.parent().unwrap();
        create_dir_all(parent)?;
        lock(&parent.join("untitled.lock"), true)
    }
}

fn lock(path: &Path, create: bool) -> Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(create)
        .truncate(false)
        .open(path)?;
    file.try_lock().map_err(|e| {
        Error::new(
            Error::from(e).kind(),
            "Close untitled and ut and finish any backup or restore before trying again.",
        )
    })?;
    Ok(file)
}

pub fn lock_editor() -> Result<File> {
    let roots = Roots::current()?;
    let guard = roots.lock()?;
    restore::recover(&roots)?;
    Ok(guard)
}

impl Options {
    pub fn requested(&self) -> bool {
        self.backup || self.restore.is_some()
    }

    pub fn run(self) -> Result<()> {
        let roots = Roots::current()?;
        let _guard = roots.lock()?;
        // Detect editors predating the outer lock, without creating a session on first restore.
        let legacy = match lock(&roots.state.join("session.lock"), false) {
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            result => Some(result?),
        };
        restore::recover(&roots)?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(server::run(roots, legacy, self.restore))
    }
}
