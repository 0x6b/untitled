use std::{
    collections::HashMap,
    io::Result,
    mem::take,
    path::PathBuf,
    sync::mpsc::{Receiver, TryRecvError, channel},
    time::{Duration, Instant},
};

use crossterm::{
    event::{Event, MouseEventKind, poll, read},
    execute,
    terminal::SetTitle,
};
use untitled_app::{
    editor::{
        named::Outcome,
        remote::SessionIdentity,
        session::{LastTab, Session},
    },
    watch::{refresh, save_on_leave, sync},
};
use untitled_host::{
    open_external, runtime_log,
    runtime_log::{debug, failure},
    startup::{Weather, fetch_weather},
    watch::DiskWatch,
};
use untitled_network::Network;

use crate::{
    checkpoint::Checkpoint,
    input::{Action, Input},
    render::Renderer,
    screen::Screen,
};

pub(crate) fn run(paths: Vec<PathBuf>) -> Result<()> {
    let (mut session, file, _lock) =
        Session::open(paths, debug).inspect_err(|err| failure("session.open_failed", err))?;
    session.terminal = true;
    let mut network = Network::resume(&SessionIdentity(&file));
    let system_dark = matches!(
        terminal_colorsaurus::theme_mode(Default::default()),
        Ok(terminal_colorsaurus::ThemeMode::Dark)
    );
    let mut checkpoint = Checkpoint::new();
    let mut input = Input::default();
    let mut workspace = session.workspace_id().clone();
    let mut inactive_orders = HashMap::new();
    let (_screen, mut out) = Screen::enter()?;
    let mut renderer = Renderer::default();
    let mut title_path = None;
    let mut weather: Weather<Receiver<Option<String>>> = Weather::Idle;
    let (tx, rx) = channel();
    let mut watch = DiskWatch::new(move |paths| {
        let _ = tx.send(paths);
    });
    runtime_log::event("ut.terminal_ready");
    let mut previous = session.active().buffer.document_id().clone();
    'screen: loop {
        if session.poll_network(&mut network) {
            checkpoint.schedule();
        }
        while let Some(index) = session.take_saved_tab() {
            let id = session.tabs[index].buffer.document_id().clone();
            if let Err(err) = session.close_tab_at(index, &file, LastTab::Exit) {
                session.active().msg = format!("Close failed: {err}");
                continue;
            }
            input.tab_order.forget(&id);
            checkpoint.clear_deadline();
            if session.tabs.is_empty() {
                break 'screen;
            }
            renderer.invalidate_layout();
        }
        // A remote read can select a tab after the input event has returned.
        if session.active().buffer.document_id() != &previous {
            save_on_leave(&mut session, &previous, failure);
            previous = session.active().buffer.document_id().clone();
        }
        if &workspace != session.workspace_id() {
            inactive_orders.insert(workspace, take(&mut input.tab_order));
            workspace = session.workspace_id().clone();
            input.tab_order = inactive_orders.remove(&workspace).unwrap_or_default();
            sync(&mut session.tabs, false, failure);
            renderer.invalidate_layout();
        }
        watch.track(session.tabs.iter().filter_map(|ed| ed.path.parent()));
        let paths = rx.try_iter().flatten().collect();
        if refresh(&mut session.tabs, &paths, failure) {
            checkpoint.schedule();
        }
        if let Some(title) = session.active().changed_window_title(&mut title_path) {
            execute!(out, SetTitle(title))?;
        }
        checkpoint.update(&mut session, &file);
        let frame =
            renderer.draw(&mut session, &input.tab_order, &mut out, system_dark, weather.line())?;
        let clock_deadline = frame.clock_deadline;
        if clock_deadline.is_some() && matches!(weather, Weather::Idle) {
            if let Ok(runtime) = untitled_runtime::network() {
                let (send, receive) = channel();
                runtime.spawn(async move {
                    let _ = send.send(fetch_weather().await);
                });
                weather = Weather::Fetching(receive);
            } else {
                weather = Weather::Unavailable;
            }
        }
        let timeout = checkpoint.timeout();
        let until = timeout
            .map(|t| Instant::now() + t)
            .into_iter()
            .chain(clock_deadline)
            .min();
        let event = loop {
            let tick =
                Duration::from_millis(if session.project_search_running() { 25 } else { 100 });
            if poll(until.map_or(tick, |t| tick.min(t.saturating_duration_since(Instant::now()))))?
            {
                let event = read()?;
                if !matches!(event, Event::Mouse(m) if m.kind == MouseEventKind::Moved) {
                    break event;
                }
            }
            if session.poll_network(&mut network) {
                checkpoint.schedule();
                continue 'screen;
            }
            if session.poll_project_search() {
                continue 'screen;
            }
            if let Weather::Fetching(receive) = &weather {
                match receive.try_recv() {
                    Ok(line) => {
                        weather = line.into();
                        if weather.line().is_some() && clock_deadline.is_some() {
                            continue 'screen;
                        }
                    }
                    Err(TryRecvError::Disconnected) => weather = Weather::Unavailable,
                    Err(TryRecvError::Empty) => (),
                }
            }
            let paths = rx.try_iter().flatten().collect();
            if refresh(&mut session.tabs, &paths, failure) {
                checkpoint.schedule();
                continue 'screen;
            }
            if until.is_some_and(|t| Instant::now() >= t) {
                continue 'screen;
            }
        };
        let action = input.handle(event, &mut session, frame, &mut out, &mut checkpoint);
        match action {
            Action::None | Action::Command(Outcome::Done | Outcome::Gui(_)) => (),
            Action::Command(Outcome::Tab(..) | Outcome::CycleTab { .. }) => {
                unreachable!("tab commands handled by input")
            }
            Action::Command(Outcome::OpenChat(id, position)) => {
                if let Err(err) = session.show_chat_context(id, position) {
                    session.active().msg = err.to_string();
                }
            }
            Action::Command(Outcome::OpenExternal(target)) => {
                if let Err(err) = open_external(target) {
                    session.active().msg = err.to_string();
                }
            }
            Action::Command(Outcome::ShowNetwork) => session.show_network(&network),
            Action::Command(Outcome::LoginNetwork) => session.login_network(&mut network, &file),
            Action::Command(Outcome::LogoutNetwork) => session.logout_network(&mut network, &file),
            Action::Command(Outcome::CloseFolder) => {
                if let Err(err) = session.close_folder() {
                    session.active().msg = format!("Close failed: {err}");
                } else {
                    input.tab_order = Default::default();
                    checkpoint.clear_deadline();
                }
            }
            Action::Command(Outcome::QuitAll) => match session.persist(&file) {
                Ok(()) => break,
                Err(err) => session.checkpoint_failed(&err, failure),
            },
            Action::Command(Outcome::Close(last)) => {
                let id = session.active().buffer.document_id().clone();
                if let Err(err) = session.close_tab(&file, last) {
                    session.active().msg = format!("Close failed: {err}");
                    continue;
                }
                input.tab_order.forget(&id);
                checkpoint.clear_deadline();
                if session.tabs.is_empty() {
                    break;
                }
                renderer.invalidate_layout();
            }
            Action::CloseTabs(ids) => {
                for index in (0..session.tabs.len()).rev() {
                    let id = session.tabs[index].buffer.document_id();
                    let Some(id) = ids.get(id) else { continue };
                    if let Err(err) = session.close_tab_at(index, &file, LastTab::NewScratch) {
                        session.active().msg = format!("Close failed: {err}");
                        break;
                    }
                    input.tab_order.forget(id);
                    checkpoint.clear_deadline();
                    renderer.invalidate_layout();
                }
            }
        }
    }
    Ok(())
}
