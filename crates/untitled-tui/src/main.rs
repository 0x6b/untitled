mod app;
mod checkpoint;
mod input;
mod render;
mod screen;

use std::{io::Result, path::PathBuf};

use app::run;
use clap::Parser;
use untitled_app::editor::{headless, remote::register_assistant};
use untitled_assistant::remote::handle;
use untitled_backup::{Options, lock_editor};
use untitled_host::runtime_log::{LogOptions, debug};

#[derive(Parser)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
struct Args {
    #[command(flatten)]
    log: LogOptions,
    #[command(flatten)]
    backup: Options,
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

fn main() -> Result<()> {
    let args = Args::parse();
    if args.status {
        return headless::status();
    }
    if args.backup.requested() {
        return args.backup.run();
    }
    register_assistant(handle);
    untitled_app::editor::remote::register_ed_sync(untitled_assistant::definitions::sync::exchange);
    let _guard = lock_editor()?;
    let _runtimes = untitled_runtime::Runtimes::start()?;
    if args.logout {
        return headless::logout();
    }
    if args.login || args.headless.is_some() {
        return args
            .log
            .run("ut.headless", || headless::run(args.headless, args.login, debug));
    }
    args.log.run("ut.started", || run(args.paths))
}

#[test]
fn status_and_logout_are_standalone_commands() {
    assert!(Args::try_parse_from(["ut", "--status"]).unwrap().status);
    assert!(Args::try_parse_from(["ut", "--logout"]).unwrap().logout);
    assert!(Args::try_parse_from(["ut", "--logout", "--status"]).is_err());
    for other in ["--login", "--headless", "--backup", "draft.md"] {
        assert!(Args::try_parse_from(["ut", "--status", other]).is_err());
        assert!(Args::try_parse_from(["ut", "--logout", other]).is_err());
    }
}

#[test]
fn login_can_run_alone_or_before_serving_a_folder() {
    let login = Args::try_parse_from(["ut", "--login"]).unwrap();
    assert!(login.login && login.headless.is_none());
    let serve = Args::try_parse_from(["ut", "--login", "--headless", "Book"]).unwrap();
    assert!(serve.login);
    assert_eq!(serve.headless, Some(Some(PathBuf::from("Book"))));
    for other in ["--backup", "draft.md"] {
        assert!(Args::try_parse_from(["ut", "--login", other]).is_err());
    }
}
