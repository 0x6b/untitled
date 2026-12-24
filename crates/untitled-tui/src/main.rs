mod app;
mod checkpoint;
mod input;
mod render;
mod screen;

use std::{io::Result, path::PathBuf};

use app::run;
use clap::Parser;
use untitled_backup::{Options, lock_editor};
use untitled_host::runtime_log::LogOptions;

#[derive(Parser)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
struct Args {
    #[command(flatten)]
    log: LogOptions,
    #[command(flatten)]
    backup: Options,
    #[arg(value_name = "PATH")]
    paths: Vec<PathBuf>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    if args.backup.requested() {
        return args.backup.run();
    }
    untitled_core::editor::remote::register_assistant(untitled_assistant::remote::handle);
    let _guard = lock_editor()?;
    args.log.run("ut.started", || run(args.paths))
}
