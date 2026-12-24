use std::{
    io::{Error, ErrorKind, Result, stdin},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    thread::sleep,
    time::{Duration, Instant},
};

use untitled_network::{Connection, Network};

use super::session::Session;

static STOP: AtomicBool = AtomicBool::new(false);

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
        let network = Network::terminal_login(&file);
        let start = Instant::now();
        loop {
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
        Network::resume(&file)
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
