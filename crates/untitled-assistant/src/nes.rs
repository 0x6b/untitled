use std::cmp::Reverse;

use serde_json::value::RawValue;
use untitled_core::editor::{DocumentId, Editor, Mode, TextVersion, session::Session};
use untitled_openai::{Suggestion, suggestion_request};

pub struct Input(DocumentId, TextVersion);

pub enum Update {
    ChangedDocument,
    Predict,
    PredictAndSuggest,
}

impl Input {
    pub fn capture(e: &Editor) -> Option<Self> {
        (e.mode() == Mode::Insert)
            .then(|| Self(e.buffer.document_id().clone(), e.buffer.text_version().clone()))
    }

    pub fn update(self, session: &Session) -> Update {
        let e = &session.tabs[session.panes.active()];
        if e.buffer.document_id() != &self.0 {
            Update::ChangedDocument
        } else if session.nes_enabled && e.can_suggest() && e.buffer.text_version() != &self.1 {
            Update::PredictAndSuggest
        } else {
            Update::Predict
        }
    }
}

#[derive(Default)]
pub struct Suggestions {
    recent: Vec<DocumentId>,
    target: Option<Target>,
    suggestion: Option<String>,
}

impl Suggestions {
    pub fn visit(&mut self, session: &Session) {
        let active = session.tabs[session.panes.active()].buffer.document_id();
        if self.recent.last() != Some(active) {
            self.recent.retain(|id| {
                id != active && session.tabs.iter().any(|e| e.buffer.document_id() == id)
            });
            self.recent.push(active.clone());
        }
    }

    pub fn schedule(&mut self, session: &Session) {
        self.target = Some(Target::capture(session));
    }

    pub fn draft(&self, session: &Session) -> Draft {
        Draft::capture(session, &self.recent)
    }

    pub fn stale(&self, session: &Session) -> bool {
        self.target.as_ref().is_some_and(|t| !t.matches(session))
    }

    pub fn receive(
        &mut self,
        superseded: bool,
        result: Result<Option<String>, String>,
    ) -> Response {
        if self.target.is_none() || superseded {
            return Response::Stale;
        }
        match result {
            Ok(Some(text)) => {
                self.suggestion = Some(text);
                Response::Ready
            }
            Ok(None) => Response::Empty,
            Err(error) => Response::Error(error),
        }
    }

    pub fn visible(&self, session: &Session) -> Option<&str> {
        let text = self.suggestion.as_deref()?;
        self.target.as_ref()?.matches(session).then_some(text)
    }

    pub fn accept(&mut self, session: &mut Session) -> bool {
        let Some(text) = self.visible(session) else { return false };
        session.active().accept_suggestion(text);
        self.clear();
        true
    }

    pub fn clear(&mut self) -> bool {
        self.target = None;
        self.suggestion.take().is_some()
    }
}

pub enum Response {
    Stale,
    Ready,
    Empty,
    Error(String),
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

pub struct Draft {
    context: Vec<String>,
    prefix: String,
    suffix: String,
}

impl Draft {
    pub fn suggest(&self, body: &RawValue) -> Suggestion {
        untitled_openai::suggest(body, &self.prefix, &self.suffix)
    }

    pub fn body(&self) -> Box<RawValue> {
        let context: Vec<_> = self.context.iter().map(String::as_str).collect();
        suggestion_request(&context, &self.prefix, &self.suffix)
    }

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
                (!session.workspace_enabled() || session.project_root().is_some())
                    && e.buffer.document_id() != buffer.document_id()
                    && !e.buffer.text().is_empty()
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

#[cfg(test)]
mod tests {
    use untitled_core::editor::Mode;

    use super::{Draft, Response, Session, Suggestions, Target};

    #[test]
    fn only_current_suggestions_can_be_accepted() {
        let mut session = Session::default();
        session.nes_enabled = true;
        session.add(None).unwrap();
        session.active().set_mode(Mode::Insert);
        session.active().replace(0, 0, "draft");
        let mut suggestions = Suggestions::default();
        suggestions.schedule(&session);
        assert!(matches!(suggestions.receive(true, Ok(Some("old".into()))), Response::Stale));
        assert!(!suggestions.accept(&mut session));
        suggestions.receive(false, Ok(Some(" text".into())));
        session.active().set_external_selection(1..1);
        assert!(!suggestions.accept(&mut session));
        session.active().set_external_selection(5..5);
        assert!(suggestions.accept(&mut session));
        assert_eq!(session.active().buffer.text(), "draft text");
        assert!(!suggestions.accept(&mut session));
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
