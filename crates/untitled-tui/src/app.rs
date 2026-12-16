use std::{
    io::Result,
    path::PathBuf,
    sync::mpsc::channel,
    thread::{JoinHandle, spawn},
    time::{Duration, Instant},
};

use crossterm::{
    event::{Event, MouseEventKind, poll, read},
    execute,
    terminal::SetTitle,
};
use untitled_core::{
    watch::refresh,
    editor::{
        named::Outcome,
        session::{LastTab, Session},
    },
};
use untitled_host::{
    runtime_log,
    runtime_log::failure,
    startup::{Weather, fetch_weather},
    watch::DiskWatch,
};

use crate::{
    checkpoint::Checkpoint,
    input::{Action, Input},
    render::Renderer,
    screen::Screen,
};
use untitled_host::open_external;
use untitled_host::runtime_log::debug;


pub(crate) fn run(paths: Vec<PathBuf>) -> Result<()> {
    let (mut session, file, _lock) =
        Session::open(paths, debug).inspect_err(|err| failure("session.open_failed", err))?;
    let system_dark = matches!(
        terminal_colorsaurus::theme_mode(Default::default()),
        Ok(terminal_colorsaurus::ThemeMode::Dark)
    );
    let mut checkpoint = Checkpoint::new();
    let mut input = Input::default();
    let (_screen, mut out) = Screen::enter()?;
    let mut renderer = Renderer::default();
    let mut title_path = None;
    let mut weather: Weather<JoinHandle<Option<String>>> = Weather::Idle;
    let (tx, rx) = channel();
    let mut watch = DiskWatch::new(move |paths| {
        let _ = tx.send(paths);
    });
    runtime_log::event("ut.terminal_ready");
    'screen: loop {
        watch.track(session.tabs.iter().filter_map(|ed| ed.path.parent()));
        let paths = rx.try_iter().flatten().collect();
        if refresh(&mut session.tabs, &paths, failure) {
            checkpoint.schedule();
        }
        if let Some(title) = session.active().changed_window_title(&mut title_path) {
            execute!(out, SetTitle(title))?;
        }
        checkpoint.update(&mut session, &file);
        let frame = renderer.draw(&mut session, &mut out, system_dark, weather.line())?;
        let clock_deadline = frame.clock_deadline;
        if clock_deadline.is_some() && matches!(weather, Weather::Idle) {
            weather = Weather::Fetching(spawn(fetch_weather));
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
            if session.poll_project_search() {
                continue 'screen;
            }
            match weather {
                Weather::Fetching(task) if task.is_finished() => {
                    weather = task.join().ok().flatten().into();
                    if weather.line().is_some() && clock_deadline.is_some() {
                        continue 'screen;
                    }
                }
                _ => (),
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
        match input.handle(event, &mut session, frame, &mut out, &mut checkpoint) {
            Action::None | Action::Command(Outcome::Done) => (),
            Action::Command(Outcome::OpenExternal(target)) => {
                if let Err(err) = open_external(target) {
                    session.active().msg = err.to_string();
                }
            }
            Action::Command(Outcome::QuitAll) => {
                match session.persist(&file) {
                    Ok(()) => break,
                    Err(err) => {
                        failure("session.checkpoint_failed", &err);
                        session.active().msg = format!("Session not saved: {err}");
                    }
                }
            }
            Action::Command(Outcome::Close(last)) => {
                if let Err(err) = session.close_tab(&file, last) {
                    session.active().msg = format!("Close failed: {err}");
                    continue;
                }
                checkpoint.clear_deadline();
                if session.tabs.is_empty() {
                    break;
                }
                renderer.invalidate_layout();
            }
            Action::CloseTab(index) => {
                if let Err(err) = session.close_tab_at(index, &file, LastTab::NewScratch) {
                    session.active().msg = format!("Close failed: {err}");
                } else {
                    checkpoint.clear_deadline();
                    renderer.invalidate_layout();
                }
            }
        }
    }
    Ok(())
}
