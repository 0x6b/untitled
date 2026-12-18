use std::{
    cell::Cell,
    path::Path,
    sync::mpsc::{Sender, channel},
    thread::{JoinHandle, spawn},
    time::{Duration, Instant},
};

use jiff::Timestamp;
use rune::task::spawn_after;
use untitled_assistant::nes::{Input, Response, Suggestions, Update};
use untitled_core::editor::session::Session;
use untitled_host::runtime_log::failure;
use untitled_openai::suggest;
use untitled_store::suggestions::{Event, record};

use super::{K, Mods, Workspace};

type SuggestionLog = (Sender<(Timestamp, Event)>, JoinHandle<()>);

#[derive(Default)]
pub(super) struct Nes {
    suggestions: Suggestions,
    before: Option<Input>,
    blurred: bool,
    due: Option<Instant>,
    timer: bool,
    displayed: Cell<bool>,
    in_flight: bool,
    log: Option<SuggestionLog>,
}

impl Nes {
    fn log(&self, event: Event) {
        if let Some((tx, _)) = &self.log {
            let _ = tx.send((Timestamp::now(), event));
        }
    }

    fn start_log(&mut self, file: &Path) {
        if self
            .log
            .as_ref()
            .is_some_and(|(_, task)| !task.is_finished())
        {
            return;
        }
        let (tx, rx) = channel();
        let file = file.to_owned();
        let task = spawn(move || {
            if let Err(err) = record(&file, rx) {
                failure("nes.record_failed", &err);
            }
        });
        self.log = Some((tx, task));
    }

    pub(super) fn shutdown(&mut self) {
        self.clear();
        if self.in_flight {
            self.log(Event::Decided("stale"));
        }
        if let Some((tx, task)) = self.log.take() {
            drop(tx);
            let _ = task.join();
        }
    }

    pub(super) fn display(&self, session: &Session) -> Option<&str> {
        let text = self.suggestions.visible(session)?;
        if !self.displayed.replace(true) {
            self.log(Event::Displayed);
        }
        Some(text)
    }

    pub(super) fn clear(&mut self) {
        if self.suggestions.clear() {
            self.log(Event::Decided(if self.displayed.get() { "ignored" } else { "stale" }));
        }
        self.displayed.set(false);
        self.due = None;
    }
}

impl Drop for Nes {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Workspace {
    pub(super) fn suggestion_focus(&mut self, focused: bool) {
        self.nes.blurred = !focused;
        self.check_suggestions();
    }

    pub(super) fn suggestion_composing(&mut self, composing: bool) {
        if composing {
            self.nes.clear();
            self.nes.before = None;
            self.prediction.cancel_lookup();
        }
    }

    fn check_suggestions(&mut self) -> bool {
        let focused = !self.nes.blurred
            && self.preedit.is_empty()
            && !self.chat_focused
            && !self.browser_focused
            && !self.terminal.get_mut().focused()
            && !self.session.get_mut().tabs.is_empty();
        if !focused || self.nes.suggestions.stale(self.session.get_mut()) {
            self.nes.clear();
        }
        if !focused {
            self.prediction.cancel_lookup();
            self.nes.before = None;
        }
        focused
    }

    // Only editor input (including paste and IME commits) can start an automatic request.
    pub(super) fn before_suggestion_input(&mut self) {
        self.nes.before = Input::capture(self.session.get_mut().active());
    }

    pub(super) fn suggestion_key(&mut self, key: K, mods: Mods, repeat: bool) -> bool {
        if !self.check_suggestions() {
            return false;
        }
        self.before_suggestion_input();
        if !mods.is_empty() {
            return false;
        }
        if key == K::Tab && self.prediction.accept(self.session.get_mut().active()) {
            return true;
        }
        if !self.nes.displayed.get() || !matches!(key, K::Esc | K::Tab) {
            return false;
        }
        self.nes.before = None;
        if repeat && key == K::Tab {
            return true;
        }
        self.nes.displayed.set(false);
        self.nes.due = None;
        if key == K::Esc {
            self.nes.suggestions.clear();
            self.nes.log(Event::Decided("dismissed"));
        } else if self.nes.suggestions.accept(self.session.get_mut()) {
            self.nes.log(Event::Decided("accepted"));
            self.schedule_nes(Duration::ZERO);
        }
        true
    }

    pub(super) fn update_suggestions(&mut self) {
        if !self.check_suggestions() {
            return;
        }
        let session = self.session.get_mut();
        self.nes.suggestions.visit(session);
        let Some(before) = self.nes.before.take() else {
            return;
        };
        match before.update(session) {
            Update::ChangedDocument => {
                self.prediction.cancel_lookup();
                return;
            }
            Update::PredictAndSuggest => self.schedule_nes(Duration::from_millis(200)),
            Update::Predict => {}
        }
        self.update_prediction();
    }

    fn schedule_nes(&mut self, delay: Duration) {
        self.nes.suggestions.schedule(self.session.get_mut());
        self.nes.due = Some(Instant::now() + delay);
        self.drive_nes();
    }

    // Coalesce edits behind one timer and at most one in-flight request per window.
    fn drive_nes(&mut self) {
        if self.nes.in_flight || self.nes.timer || !self.check_suggestions() {
            return;
        }
        let Some(due) = self.nes.due else { return };
        let handle = self.handle.clone();
        if let Some(delay) = due.checked_duration_since(Instant::now()) {
            self.nes.timer = spawn_after("nes", delay, move || {
                handle.update(|v, _| {
                    v.nes.timer = false;
                    v.drive_nes();
                });
            })
            .is_ok();
            return;
        }
        self.nes.due = None;
        let draft = self.nes.suggestions.draft(self.session.get_mut());
        let body = draft.body();
        self.nes.start_log(&self.file);
        self.nes.log(Event::Request(body.clone()));
        self.nes.in_flight = true;
        spawn(move || {
            let result = suggest(&body, &draft.prefix, &draft.suffix);
            handle.update(move |v, _| {
                v.nes.in_flight = false;
                v.nes.log(Event::Response {
                    body: result.response,
                    latency_ms: result.latency_ms,
                    error: result.insertion.as_ref().err().cloned(),
                });
                v.check_suggestions();
                match v
                    .nes
                    .suggestions
                    .receive(v.nes.due.is_some(), result.insertion)
                {
                    Response::Stale => {
                        v.nes.log(Event::Decided("stale"));
                        v.drive_nes();
                    }
                    Response::Ready => {}
                    Response::Empty => {
                        v.nes.log(Event::Decided("empty"));
                        v.nes.clear();
                    }
                    Response::Error(error) => {
                        v.nes.log(Event::Decided("error"));
                        v.nes.clear();
                        v.session.get_mut().active().msg = format!("NES: {error}");
                    }
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use rune::{Key, KeyEvent, Mods, PhysicalKeyCode};
    use untitled_core::editor::Mode;

    use crate::tests::{self, repeat_key};

    #[test]
    fn held_tab_does_not_accept_a_new_suggestion() {
        let mut rt = tests::editor("draft");
        let session = rt.state.session.get_mut();
        session.nes_enabled = true;
        session.active().set_external_selection(5..5);
        rt.state.nes.suggestions.schedule(session);
        rt.state
            .nes
            .suggestions
            .receive(false, Ok(Some(" text".into())));
        assert_eq!(rt.state.nes.display(session), Some(" text"));
        repeat_key(&mut rt, PhysicalKeyCode::Tab, Key::Tab);
        assert_eq!(rt.state.session.get_mut().active().buffer.text(), "draft");
        assert_eq!(rt.state.nes.display(rt.state.session.get_mut()), Some(" text"));
    }

    #[test]
    fn opening_a_line_does_not_request_a_suggestion_until_typing() {
        let mut rt = tests::editor("draft\nnext");
        rt.state.session.get_mut().nes_enabled = true;
        rt.state.session.get_mut().active().set_mode(Mode::Normal);
        let key = |c| KeyEvent { key: Key::Text(String::from(c)), mods: Mods::NONE };
        rt.key(key('o'));
        rt.frame(0.02);
        assert!(rt.state.session.get_mut().active().can_suggest());
        assert!(rt.state.nes.due.is_none());
        rt.key(key('a'));
        rt.frame(0.02);
        assert!(rt.state.nes.due.is_some());
    }
}
