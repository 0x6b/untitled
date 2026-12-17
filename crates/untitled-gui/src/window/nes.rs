use std::{
    sync::mpsc::{Sender, channel},
    thread::{JoinHandle, spawn},
};

use jiff::Timestamp;
use untitled_openai::{suggest, suggestion_request};
use untitled_store::suggestions::{Event, Event::Response, record};

use super::*;

type SuggestionLog = (Sender<(Timestamp, Event)>, JoinHandle<()>);

#[derive(Default)]
pub(super) struct Nes {
    recent: Vec<DocumentId>,
    target: Option<Target>,
    due: Option<Instant>,
    running: bool,
    suggestion: Option<String>,
    displayed: bool,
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

    pub(super) fn display(&mut self) -> Option<&str> {
        let text = self.suggestion.as_deref()?;
        if !self.displayed {
            self.log(Event::Displayed);
            self.displayed = true;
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
            self.log(Event::Decided(if self.displayed { "ignored" } else { "stale" }));
        }
        self.displayed = false;
        self.target = None;
        self.due = None;
        self.suggestion = None;
    }
}

impl Workspace {
    fn nes_focused(&self, w: &Window) -> bool {
        w.is_window_active()
            && self.handle.is_focused(w)
            && self.terminal.focused().is_none()
            && !self.composition.is_active()
    }

    pub(super) fn check_nes(&mut self, w: &Window) {
        if let Some(target) = &self.nes.target
            && (!self.nes_focused(w) || !target.matches(&self.session))
        {
            self.nes.clear();
        }
    }

    pub(super) fn nes_key(
        &mut self,
        ev: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.check_nes(w);
        if !self.nes.displayed || ev.keystroke.modifiers != Modifiers::default() {
            return false;
        }
        match ev.keystroke.key.as_str() {
            "escape" => {
                self.nes.log(Event::Decided("dismissed"));
                self.nes.suggestion = None;
                self.nes.clear();
                cx.notify();
            }
            "tab" => {
                if !ev.is_held {
                    let text = self.nes.suggestion.take().unwrap();
                    self.nes.log(Event::Decided("accepted"));
                    self.nes.clear();
                    self.session.active().accept_suggestion(&text);
                    self.changed(cx);
                    self.schedule_nes(Duration::ZERO, w, cx);
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn nes_after_input(
        &mut self,
        before: &TextVersion,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.check_nes(w);
        if self.session.nes_enabled && self.session.active().buffer.text_version() != before {
            self.schedule_nes(Duration::from_millis(200), w, cx);
        }
    }

    fn schedule_nes(&mut self, delay: Duration, w: &mut Window, cx: &mut Context<Self>) {
        if !self.nes_focused(w) || !self.session.active().can_suggest() {
            return;
        }
        self.nes.target = Some(Target::capture(&self.session));
        self.nes.due = Some(Instant::now() + delay);
        if self.nes.running {
            return;
        }
        // One worker per window. While a request is in flight only the latest edit survives.
        self.nes.running = true;
        cx.spawn_in(w, async move |view, cx| {
            loop {
                let Ok(Some(due)) = view.update_in(cx, |v, w, _| {
                    v.check_nes(w);
                    if v.nes.due.is_none() {
                        v.nes.running = false;
                    }
                    v.nes.due
                }) else {
                    break;
                };
                cx.background_executor()
                    .timer(due.saturating_duration_since(Instant::now()))
                    .await;
                let Ok(Some((draft, body))) = view.update_in(cx, |v, w, _| {
                    v.check_nes(w);
                    if v.nes.due != Some(due) {
                        return None;
                    }
                    v.nes.due = None;
                    let draft = Draft::capture(&v.session, &v.nes.recent);
                    let context: Vec<_> = draft.context.iter().map(String::as_str).collect();
                    let body = suggestion_request(&context, &draft.prefix, &draft.suffix);
                    v.nes.start_log(&v.file);
                    v.nes.log(Event::Request(body.clone()));
                    v.nes.in_flight = true;
                    Some((draft, body))
                }) else {
                    continue;
                };
                let result = cx
                    .background_executor()
                    .spawn(async move { suggest(&body, &draft.prefix, &draft.suffix) })
                    .await;
                if view
                    .update_in(cx, |v, w, cx| {
                        v.nes.in_flight = false;
                        v.nes.log(Response {
                            body: result.response,
                            latency_ms: result.latency_ms,
                            error: result.insertion.as_ref().err().cloned(),
                        });
                        v.check_nes(w);
                        if v.nes.target.is_none() || v.nes.due.is_some() {
                            v.nes.log(Event::Decided("stale"));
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
                                v.session.active().msg = format!("NES: {error}");
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{Draft, Mode, Session, Target};
    #[cfg(feature = "ime")]
    use super::{KeyCode, KeyModifiers};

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
