use std::{
    fs::{File, TryLockError, read_to_string},
    io::{Error, ErrorKind, Result, Write, stdin},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread::sleep,
    time::{Duration, Instant},
};

use tempfile::NamedTempFile;
#[cfg(test)]
use tempfile::tempdir;
use untitled_network::{Connection, Network};

use super::{
    remote::SessionIdentity,
    revision_sqlite,
    session::{Session, session_path},
};

static STOP: AtomicBool = AtomicBool::new(false);

// The editor holds this separate lock only while a complete snapshot is available.
// A query never competes for session.lock, even during startup or after a crash.
pub(super) struct LiveStatus {
    path: PathBuf,
    lock: Option<File>,
    last: Option<(Connection, usize, usize, usize, usize)>,
}

impl LiveStatus {
    pub(super) fn new(db: &Path) -> Self {
        Self {
            path: db.with_extension("status"),
            lock: None,
            last: None,
        }
    }

    pub(super) fn update(
        &mut self,
        network: &Network,
        projects: usize,
        writes: usize,
        reviews: usize,
    ) {
        let (connection, peers) = network.connection_summary();
        let summary = (connection, peers, projects, writes, reviews);
        if self.last == Some(summary) {
            return;
        }
        self.last = Some(summary);
        let label = match connection {
            Connection::Off => "Off",
            Connection::Connecting => "Connecting",
            Connection::LookingForPeers => "Looking for peers",
            Connection::Connected => "Connected",
        };
        let text = format!(
            "Network: {label}\nPeers: {peers}\nRemote projects: {projects}\n\
             Pending writes: {writes}\nPending reviews: {reviews}\n"
        );
        if self.publish(&text).is_err() {
            // Don't keep advertising the old state if the update failed.
            self.lock = None;
        }
    }

    fn publish(&mut self, text: &str) -> Result<()> {
        let dir = self.path.parent().unwrap();
        let mut temp = NamedTempFile::new_in(dir)?;
        temp.write_all(text.as_bytes())?;
        temp.persist(&self.path)?;
        if self.lock.is_none() {
            let lock = NamedTempFile::new_in(dir)?;
            lock.as_file().try_lock()?;
            self.lock = Some(lock.persist(self.path.with_extension("status.lock"))?);
        }
        Ok(())
    }
}

fn read_status(db: &Path) -> Result<Option<String>> {
    let lock = match File::open(db.with_extension("status.lock")) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match lock.try_lock_shared() {
        Ok(()) => Ok(None),
        Err(TryLockError::WouldBlock) => read_to_string(db.with_extension("status")).map(Some),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

pub fn status() -> Result<()> {
    match read_status(&session_path()?)? {
        Some(text) => print!("{text}"),
        None => println!("No live editor status available"),
    }
    Ok(())
}

/// The caller holds the editor/backup lock, just as for --login.
pub fn logout() -> Result<()> {
    let (file, _lock) = Session::lock()?;
    revision_sqlite::logout(&file)?;
    println!("Network off. Remove the device separately in Tailscale.");
    Ok(())
}

#[test]
fn status_only_reports_the_live_session() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    assert_eq!(read_status(&db)?, None);
    let mut session = Session::open_locked(&db, vec![], |_| {})?;
    let (mut network, _peer) = Network::pair();
    session.poll_network(&mut network);
    assert!(
        read_status(&db)?
            .unwrap()
            .starts_with("Network: Connected\nPeers: 1\n")
    );
    session.logout_network(&mut network, &db);
    session.poll_network(&mut network);
    assert!(read_status(&db)?.unwrap().starts_with("Network: Off\nPeers: 0\n"));
    drop(session);
    assert_eq!(read_status(&db)?, None);
    Ok(())
}

/// Run instead of the UI, with the caller holding the editor/backup lock.
pub fn run(headless: Option<Option<PathBuf>>, login: bool, debug: fn(&'static str)) -> Result<()> {
    let serve = headless.is_some();
    let folder = headless.flatten();
    if let Some(path) = &folder
        && !path.metadata()?.is_dir()
    {
        return Err(Error::new(ErrorKind::NotADirectory, "--headless expects a folder"));
    }
    let (mut session, file, _lock) = Session::open(folder.into_iter().collect(), debug)?;
    if !session.sharing_enabled() {
        if !login {
            return Err(Error::other("Run --login or :login-network before using --headless"));
        }
        eprint!("Share {} with your other editors on Tailscale? [y/N] ", Session::SHARING_SCOPE);
        let mut answer = String::new();
        stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Err(Error::other("Login cancelled"));
        }
    }
    install_shutdown_handler()?;
    let mut network = if login {
        let network = Network::terminal_login(&SessionIdentity(&file));
        let start = Instant::now();
        loop {
            session.publish_status(&network);
            if STOP.load(Ordering::Relaxed) {
                return Err(Error::new(ErrorKind::Interrupted, "Login cancelled"));
            }
            match network.connection() {
                Connection::Connected | Connection::LookingForPeers => break,
                Connection::Off => return Err(Error::other(network.status())),
                Connection::Connecting => {}
            }
            if start.elapsed() >= Duration::from_secs(360) {
                return Err(Error::new(ErrorKind::TimedOut, "Login timed out. Retry with --login"));
            }
            sleep(Duration::from_millis(50));
        }
        session.enable_sharing();
        if session.sharing.is_none() {
            return Err(Error::other("Cannot read the Tailscale identity"));
        }
        session.persist(&file)?;
        eprintln!("Signed in to Tailscale. Sharing enabled.");
        if !serve {
            return Ok(());
        }
        network
    } else {
        Network::resume(&SessionIdentity(&file))
    };
    while !STOP.load(Ordering::Relaxed) {
        if network.connection() == Connection::Off {
            return Err(Error::other(format!("{} Retry with --login", network.status())));
        }
        if session.poll_network(&mut network) {
            session.persist(&file)?;
        }
        sleep(Duration::from_millis(50));
    }
    drop(network);
    session.persist(&file)
}

#[cfg(unix)]
fn install_shutdown_handler() -> Result<()> {
    unsafe extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    extern "C" fn stop(_: i32) {
        STOP.store(true, Ordering::Relaxed);
    }
    for sig in [2, 15] {
        // SIGINT, SIGTERM
        // SAFETY: The process-lifetime handler only performs an atomic store.
        if unsafe { signal(sig, stop) } == usize::MAX {
            return Err(Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn install_shutdown_handler() -> Result<()> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(handler: extern "system" fn(u32) -> i32, add: i32) -> i32;
    }
    extern "system" fn stop(event: u32) -> i32 {
        if event > 1 {
            // Only Ctrl+C and Ctrl+Break can defer termination.
            return 0;
        }
        STOP.store(true, Ordering::Relaxed);
        1
    }
    // SAFETY: The callback and its atomic flag live for the whole process.
    if unsafe { SetConsoleCtrlHandler(stop, 1) } == 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}
