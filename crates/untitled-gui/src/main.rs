#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod chat;
mod cli;
mod colors;
mod context;
mod ed;
mod font;
mod ghosttext;
mod git_marks;
mod history;
mod icons;
mod inline_images;
mod input;
mod ipc;
mod key_help;
#[cfg(all(target_os = "macos", feature = "ime"))]
mod macos_ime;
mod markdown;
mod nes;
mod palette;
mod pane;
mod panels;
#[cfg(untitled_pgo_train)]
mod pgo;
mod prediction;
mod presentation;
mod preview;
mod review;
mod search;
mod sidebar;
mod terminal;
#[cfg(test)]
mod tests;
#[cfg(feature = "textlint")]
mod textlint;
mod view;
mod workspace;

use std::io::{ErrorKind, Result};

use cli::startup;
use context::Menu;
use crossterm::event::{KeyCode as K, KeyModifiers as Mods};
use ipc::{Endpoint, forward};
use untitled_assistant::{ed::worker, remote::handle};
use untitled_backup::lock_editor;
use untitled_core::{
    editor::{
        DocumentId, Mode,
        named::GuiCommand,
        remote::register_assistant,
        session::{Session, WorkspaceId, session_path},
    },
    watch::sync,
};
use untitled_host::runtime_log::{debug, failure};
use workspace::{OS_IME, Panel, SidebarFocus, Workspace, app};

fn main() -> Result<()> {
    if worker()? {
        return Ok(());
    }
    register_assistant(handle);
    let Some((log, paths)) = startup()? else {
        return Ok(());
    };
    let (_guard, file, _lock) = match lock_editor()
        .and_then(|guard| Session::lock().map(|(file, lock)| (guard, file, lock)))
    {
        Err(e) if e.kind() == ErrorKind::WouldBlock && !paths.is_empty() => {
            return forward(&session_path()?.with_file_name("gui.endpoint"), &paths);
        }
        result => result?,
    };
    log.run("untitled.started", || {
        let (endpoint, requests) = Endpoint::create()?;
        let _registration = endpoint.publish(&file.with_file_name("gui.endpoint"))?;
        let session = Session::open_locked(&file, paths, debug)?;
        let app = app(session, file, Some(endpoint));
        Workspace::listen(app.handle(), requests);
        #[cfg(all(target_os = "macos", feature = "ime"))]
        let remove = Workspace::install_jis(app.handle());
        app.run();
        #[cfg(all(target_os = "macos", feature = "ime"))]
        remove();
        Ok(())
    })
}
