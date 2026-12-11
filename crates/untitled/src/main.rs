mod app;
mod checkpoint;
mod input;
mod render;
mod screen;

use std::{io::Result, path::PathBuf};

use app::run;
use clap::Parser;
use untitled_core::runtime_log::LogOptions;

#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(flatten)]
    log: LogOptions,
    #[arg(value_name = "PATH")]
    paths: Vec<PathBuf>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    args.log.run("untitled.started", || run(args.paths))
}
