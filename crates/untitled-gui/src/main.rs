#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod inline_images;
mod ipc;
#[cfg(all(target_os = "macos", feature = "ime"))]
mod macos_ime;
mod presentation;
mod preview;
mod review;
mod terminal;
#[cfg(feature = "textlint")]
mod textlint;
mod window;
#[cfg(windows)]
mod windows_ime;
use std::{io::Result, path::PathBuf};

use clap::Parser;
use ipc::open;
use untitled_host::runtime_log::LogOptions;
use window::run;

#[derive(Parser)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
struct Args {
    #[command(flatten)]
    log: LogOptions,
    #[cfg(windows)]
    /// Write the Windows file association script to the current directory.
    #[arg(long, group = "utility", conflicts_with = "paths")]
    write_file_association_script: bool,
    /// Open a tab from the integrated terminal.
    #[arg(long, value_name = "PATH", group = "utility", conflicts_with = "paths")]
    open_tab: Option<PathBuf>,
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
fn main() -> Result<()> {
    let args = Args::try_parse().unwrap_or_else(|err| {
        #[cfg(windows)]
        attach_console();
        err.exit()
    });
    #[cfg(windows)]
    if args.write_file_association_script {
        use std::{env::current_dir, fs::File, io::Write};

        attach_console();
        let path = current_dir()?.join("register-file-association.cmd");
        File::create_new(&path)?
            .write_all(include_bytes!("../../../scripts/register-file-association.cmd"))?;
        println!("Created {}", path.display());
        return Ok(());
    }
    if let Some(path) = args.open_tab {
        #[cfg(windows)]
        attach_console();
        return args.log.run("untitled.open_tab", || open(&path));
    }
    args.log.run("untitled.started", || run(args.paths))
}
