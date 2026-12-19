use std::{
    cell::Cell,
    cmp::Reverse,
    path::Path,
    sync::mpsc::{Sender, channel},
    thread::{JoinHandle, spawn},
    time::{Duration, Instant},
};

use jiff::Timestamp;
use rune::task::spawn_after;
use untitled_core::editor::{DocumentId, TextVersion, session::Session};
use untitled_host::runtime_log::failure;
use untitled_openai::{suggest, suggestion_request};
use untitled_store::suggestions::{Event, Event::Response, record};

use super::{K, Mode, Mods, Workspace};

type SuggestionLog = (Sender<(Timestamp, Event)>, JoinHandle<()>);

#[derive(Default)]
pub(super) struct Nes {
    recent: Vec<DocumentId>,
    before: Option<(DocumentId, TextVersion)>,
    blurred: bool,
    target: Option<Target>,
    due: Option<Instant>,
    timer: bool,
    suggestion: Option<String>,
    displayed: Cell<bool>,
    in_flight: bool,
    log: Option<SuggestionLog>,
}

struct Target {
    pane: usize,
    tab: usize,
    head: usize,
    versions: Vec<TextVersion>,
}

impl Target {
    fn capture(session: &Session) -> Self {
        let tab = session.panes.active();
        Self {
            pane: session.panes.focus(),
            tab,
            head: session.tabs[tab].buffer.head(),
            versions: session.tabs.iter().map(|e| e.buffer.text_version().clone()).collect(),
        }
    }

    fn matches(&self, session: &Session) -> bool {
        session.nes_enabled
            && self.pane == session.panes.focus()
            && self.tab == session.panes.active()
            && self
                .versions
                .iter()
                .eq(session.tabs.iter().map(|e| e.buffer.text_version()))
            && self.head == session.tabs[self.tab].buffer.head()
            && session.tabs[self.tab].can_suggest()
    }
}

struct Draft {
    context: Vec<String>,
    prefix: String,
    suffix: String,
}

impl Draft {
    fn capture(session: &Session, recent: &[DocumentId]) -> Self {
        let tab = session.panes.active();
        let buffer = &session.tabs[tab].buffer;
        let (before, after) = buffer.text().split_at(buffer.head());
        // Slide in blocks so appending one character doesn't invalidate the entire prefix.
        let start = before.len().saturating_sub(4096).next_multiple_of(1024);
        let mut budget = 8192;
        let mut context = Vec::new();
        let mut others: Vec<_> = session
            .tabs
            .iter()
            .filter(|e| {
                e.buffer.document_id() != buffer.document_id() && !e.buffer.text().is_empty()
            })
            .collect();
        others.sort_by_cached_key(|e| {
            Reverse(recent.iter().rposition(|id| id == e.buffer.document_id()))
        });
        for editor in others {
            let text = editor.buffer.text();
            let excerpt = &text[..text.floor_char_boundary(budget)];
            if excerpt.is_empty() {
                break;
            }
            context.push(excerpt.to_owned());
            budget = budget.saturating_sub(excerpt.len() + 3);
        }
        Self {
            context,
            prefix: before[before.ceil_char_boundary(start)..].to_owned(),
            suffix: after[..after.floor_char_boundary(1024)].to_owned(),
        }
    }
}

impl Nes {
    fn log(&self, event: Event) {
        if let Some((tx, _)) = &self.log {
            let _ = tx.send((Timestamp::now(), event));
        }
    }

    fn start_log(&mut self, file: &Path) {
        if self.log.as_ref().is_some_and(|(_, task)| !task.is_finished()) {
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
        let text = self.suggestion.as_deref()?;
        if !self.target.as_ref()?.matches(session) {
            return None;
        }
        if !self.displayed.replace(true) {
            self.log(Event::Displayed);
        }
        Some(text)
    }

    pub(super) fn visit(&mut self, session: &Session) {
        let active = session.tabs[session.panes.active()].buffer.document_id();
        if self.recent.last() != Some(active) {
            self.recent.retain(|id| {
                id != active && session.tabs.iter().any(|e| e.buffer.document_id() == id)
            });
            self.recent.push(active.clone());
        }
    }

    pub(super) fn clear(&mut self) {
        if self.suggestion.is_some() {
            self.log(Event::Decided(if self.displayed.get() { "ignored" } else { "stale" }));
        }
        self.displayed.set(false);
        self.target = None;
        self.due = None;
        self.suggestion = None;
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
        if !focused
            || self
                .nes
                .target
                .as_ref()
                .is_some_and(|t| !t.matches(self.session.get_mut()))
        {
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
        let ed = self.session.get_mut().active();
        self.nes.before = (ed.mode() == Mode::Insert)
            .then(|| (ed.buffer.document_id().clone(), ed.buffer.text_version().clone()));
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
        let text = self.nes.suggestion.take().unwrap();
        self.nes.clear();
        if key == K::Esc {
            self.nes.log(Event::Decided("dismissed"));
        } else {
            self.nes.log(Event::Decided("accepted"));
            self.session.get_mut().active().accept_suggestion(&text);
            self.schedule_nes(Duration::ZERO);
        }
        true
    }

    pub(super) fn update_suggestions(&mut self) {
        if !self.check_suggestions() {
            return;
        }
        let session = self.session.get_mut();
        self.nes.visit(session);
        let Some((id, version)) = self.nes.before.take() else {
            return;
        };
        let e = &session.tabs[session.panes.active()];
        if e.buffer.document_id() != &id {
            self.prediction.cancel_lookup();
            return;
        }
        if session.nes_enabled && e.can_suggest() && e.buffer.text_version() != &version {
            self.schedule_nes(Duration::from_millis(200));
        }
        self.update_prediction();
    }

    fn schedule_nes(&mut self, delay: Duration) {
        self.nes.target = Some(Target::capture(self.session.get_mut()));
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
        let draft = Draft::capture(self.session.get_mut(), &self.nes.recent);
        let context: Vec<_> = draft.context.iter().map(String::as_str).collect();
        let body = suggestion_request(&context, &draft.prefix, &draft.suffix);
        self.nes.start_log(&self.file);
        self.nes.log(Event::Request(body.clone()));
        self.nes.in_flight = true;
        spawn(move || {
            let result = suggest(&body, &draft.prefix, &draft.suffix);
            handle.update(move |v, _| {
                v.nes.in_flight = false;
                v.nes.log(Response {
                    body: result.response,
                    latency_ms: result.latency_ms,
                    error: result.insertion.as_ref().err().cloned(),
                });
                v.check_suggestions();
                if v.nes.target.is_none() || v.nes.due.is_some() {
                    v.nes.log(Event::Decided("stale"));
                    v.drive_nes();
                    return;
                }
                match result.insertion {
                    Ok(Some(text)) => v.nes.suggestion = Some(text),
                    Ok(None) => {
                        v.nes.log(Event::Decided("empty"));
                        v.nes.clear();
                    }
                    Err(error) => {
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
    #[cfg(test)]
    use rune::Key;
    #[cfg(test)]
    use rune::KeyEvent;
    #[cfg(test)]
    use rune::Mods;
    #[cfg(test)]
    use rune::PhysicalKeyCode;
    use untitled_core::editor::Mode;

    use super::{Draft, Session, Target};
    #[cfg(test)]
    use crate::tests;
    #[cfg(test)]
    use crate::tests::repeat_key;

    #[test]
    fn held_tab_does_not_accept_a_new_suggestion() {
        let mut rt = tests::editor("draft");
        let session = rt.state.session.get_mut();
        session.nes_enabled = true;
        session.active().set_external_selection(5..5);
        rt.state.nes.target = Some(Target::capture(session));
        rt.state.nes.suggestion = Some(" text".into());
        assert_eq!(rt.state.nes.display(session), Some(" text"));
        repeat_key(&mut rt, PhysicalKeyCode::Tab, Key::Tab);
        assert_eq!(rt.state.session.get_mut().active().buffer.text(), "draft");
        assert_eq!(rt.state.nes.suggestion.as_deref(), Some(" text"));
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

    #[test]
    fn unsaved_tabs_are_bounded_and_edits_invalidate_the_target() {
        let mut session = Session::default();
        session.nes_enabled = true;
        session.add(None).unwrap();
        session.active().replace(0, 0, "メモ");
        session.add(None).unwrap();
        session.active().ghosttext_connected = true;
        session.active().replace(0, 0, &"魚".repeat(3000));
        session.add(None).unwrap();
        let editor = session.active();
        editor.set_mode(Mode::Insert);
        editor.replace(0, 0, &"猫".repeat(2500));
        editor.set_external_selection(6000..6000);
        let target = Target::capture(&session);
        assert!(target.matches(&session));
        let draft = Draft::capture(&session, &[]);
        assert_eq!(draft.context, ["メモ".to_owned(), "魚".repeat((8192 - 9) / 3)]);
        let recent = [session.tabs[1].buffer.document_id().clone()];
        assert_eq!(Draft::capture(&session, &recent).context, ["魚".repeat(8192 / 3)]);
        assert_eq!(draft.prefix, "猫".repeat((6000 - 2048) / 3));
        assert_eq!(draft.suffix, "猫".repeat(1024 / 3));
        session.active().set_external_selection(3..3);
        assert!(!target.matches(&session));
        let target = Target::capture(&session);
        session.tabs[1].replace(0, 3, "犬");
        assert!(!target.matches(&session));
    }

    #[cfg(feature = "ime")]
    #[test]
    fn preedit_cancels_a_suggestion_until_commit_even_with_ime_still_on() {
        use crossterm::event::{KeyCode, KeyModifiers};
        let mut session = Session::default();
        session.nes_enabled = true;
        session.add(None).unwrap();
        session.active().set_mode(Mode::Insert);
        session.active().replace(0, 0, "今日は");
        let target = Target::capture(&session);
        assert!(target.matches(&session));
        for key in [KeyCode::F(2), KeyCode::Char('y'), KeyCode::Char('o')] {
            assert!(session.japanese_key(key, KeyModifiers::NONE));
        }
        assert!(!target.matches(&session));
        assert!(!session.active().can_suggest());
        assert!(session.japanese_key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(session.active().japanese_enabled());
        assert!(session.active().can_suggest());
        assert!(!target.matches(&session));
    }
}
