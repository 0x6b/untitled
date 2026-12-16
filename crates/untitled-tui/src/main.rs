mod app;
mod checkpoint;
mod input;
mod render;
mod screen;

use std::{io::Result, path::PathBuf};

use app::run;
use clap::Parser;
use untitled_host::runtime_log::LogOptions;

#[derive(Parser)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
struct Args {
    #[command(flatten)]
    log: LogOptions,
    #[arg(value_name = "PATH")]
    paths: Vec<PathBuf>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    args.log.run("ut.started", || run(args.paths))
}
