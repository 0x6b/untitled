#[cfg(all(windows, target_arch = "aarch64"))]
use std::env::set_var;
#[cfg(all(windows, target_arch = "aarch64"))]
use std::env::var_os;
use std::{io::Result, path::PathBuf};

use clap::Parser;
use untitled_app::editor::headless::{logout, run, status};
use untitled_backup::{Options, lock_editor};
use untitled_host::runtime_log::{LogOptions, debug};

use crate::ipc::open;
#[cfg(untitled_pgo_train)]
use crate::pgo::train;

#[derive(Parser)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
struct Args {
    #[command(flatten)]
    log: LogOptions,
    #[command(flatten)]
    backup: Options,
    #[cfg(untitled_pgo_train)]
    #[arg(long, group = "utility", conflicts_with = "paths")]
    pgo_train: bool,
    #[cfg(windows)]
    /// Write the Windows file association script to the current directory.
    #[arg(long, group = "utility", conflicts_with = "paths")]
    write_file_association_script: bool,
    /// Open a tab from the integrated terminal.
    #[arg(long, value_name = "PATH", group = "utility", conflicts_with = "paths")]
    open_tab: Option<PathBuf>,
    /// Print the running editor's network status and exit.
    #[arg(long, group = "utility", conflicts_with = "paths")]
    status: bool,
    /// Remove the local Tailscale identity while the editor is stopped.
    #[arg(long, group = "utility", conflicts_with = "paths")]
    logout: bool,
    /// Sign in to Tailscale from the terminal and exit unless --headless is set.
    #[arg(long, conflicts_with_all = ["utility", "paths"])]
    login: bool,
    /// Serve the session without a UI. Use --login for initial setup.
    #[arg(long, value_name = "FOLDER", conflicts_with_all = ["utility", "paths"])]
    headless: Option<Option<PathBuf>>,
    #[arg(value_name = "PATH")]
    paths: Vec<PathBuf>,
}

#[cfg(windows)]
fn attach_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(pid: u32) -> i32;
    }
    // Best effort: redirected stdout also works without a parent console.
    unsafe {
        AttachConsole(u32::MAX);
    }
}

pub(super) fn startup() -> Result<Option<(LogOptions, Vec<PathBuf>)>> {
    // Partial presents can leave stale panel fills and gaps behind live conversion text.
    #[cfg(all(windows, target_arch = "aarch64"))]
    if var_os("RUNE_WHOLE_FRAMES").is_none() {
        // SAFETY: Windows supports process environment updates even with other threads.
        unsafe { set_var("RUNE_WHOLE_FRAMES", "1") };
    }
    let args = Args::try_parse().unwrap_or_else(|err| {
        #[cfg(windows)]
        attach_console();
        err.exit()
    });
    if args.status {
        #[cfg(windows)]
        attach_console();
        status()?;
        return Ok(None);
    }
    if args.logout {
        #[cfg(windows)]
        attach_console();
        let _guard = lock_editor()?;
        let _runtimes = untitled_runtime::Runtimes::start()?;
        logout()?;
        return Ok(None);
    }
    if args.backup.requested() {
        #[cfg(windows)]
        attach_console();
        args.backup.run()?;
        return Ok(None);
    }
    #[cfg(untitled_pgo_train)]
    if args.pgo_train {
        #[cfg(windows)]
        attach_console();
        let _runtimes = untitled_runtime::Runtimes::start()?;
        train()?;
        return Ok(None);
    }
    #[cfg(windows)]
    if args.write_file_association_script {
        use std::{env::current_dir, fs::File, io::Write};

        attach_console();
        let path = current_dir()?.join("register-file-association.cmd");
        File::create_new(&path)?
            .write_all(include_bytes!("../../../scripts/register-file-association.cmd"))?;
        println!("Created {}", path.display());
        return Ok(None);
    }
    if let Some(path) = args.open_tab {
        #[cfg(windows)]
        attach_console();
        args.log.run("untitled.open_tab", || open(&path))?;
        return Ok(None);
    }
    if args.login || args.headless.is_some() {
        #[cfg(windows)]
        attach_console();
        let _guard = lock_editor()?;
        let _runtimes = untitled_runtime::Runtimes::start()?;
        args.log
            .run("untitled.headless", || run(args.headless, args.login, debug))?;
        return Ok(None);
    }
    Ok(Some((args.log, args.paths)))
}
