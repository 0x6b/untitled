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
    editor::{
        named::Outcome,
        session::{LastTab, Session, startup_weather},
    },
    runtime_log,
    runtime_log::failure,
    watch::{DiskWatch, refresh},
};

use crate::{
    checkpoint::Checkpoint,
    input::{Action, Input},
    render::Renderer,
    screen::Screen,
};

pub(crate) fn run(paths: Vec<PathBuf>) -> Result<()> {
    let (mut session, file, _lock) =
        Session::open(paths).inspect_err(|err| failure("session.open_failed", err))?;
    let system_dark = matches!(
        terminal_colorsaurus::theme_mode(Default::default()),
        Ok(terminal_colorsaurus::ThemeMode::Dark)
    );
    let mut checkpoint = Checkpoint::new();
    let mut input = Input::default();
    let (_screen, mut out) = Screen::enter()?;
    let mut renderer = Renderer::default();
    let mut title_path = None;
    let mut weather_requested = false;
    let mut weather_fetch: Option<JoinHandle<Option<String>>> = None;
    let mut weather = None;
    let (tx, rx) = channel();
    let mut watch = DiskWatch::new(move |paths| {
        let _ = tx.send(paths);
    });
    runtime_log::event("untitled.terminal_ready");
    'screen: loop {
        watch.track(&session.tabs);
        let paths = rx.try_iter().flatten().collect();
        if refresh(&mut session.tabs, &paths) {
            checkpoint.schedule();
        }
        if let Some(title) = session.active().changed_window_title(&mut title_path) {
            execute!(out, SetTitle(title))?;
        }
        checkpoint.update(&mut session, &file);
        let frame = renderer.draw(&mut session, &mut out, system_dark, weather.as_deref())?;
        let clock_deadline = frame.clock_deadline;
        if clock_deadline.is_some() && !weather_requested {
            weather_requested = true;
            weather_fetch = Some(spawn(startup_weather));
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
            if weather_fetch.as_ref().is_some_and(JoinHandle::is_finished) {
                weather = weather_fetch.take().unwrap().join().ok().flatten();
                if weather.is_some() && clock_deadline.is_some() {
                    continue 'screen;
                }
            }
            let paths = rx.try_iter().flatten().collect();
            if refresh(&mut session.tabs, &paths) {
                checkpoint.schedule();
                continue 'screen;
            }
            if until.is_some_and(|t| Instant::now() >= t) {
                continue 'screen;
            }
        };
        match input.handle(event, &mut session, frame, &mut out, &mut checkpoint) {
            Action::None | Action::Command(Outcome::Done) => (),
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
