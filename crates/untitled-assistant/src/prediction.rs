use std::sync::{Arc, Weak};

use untitled_app::editor::{DocumentId, Editor, TextVersion, session::Session};
use untitled_openai::choose_phrase;

#[derive(Clone)]
struct Phrase {
    reading: String,
    text: String,
}

#[derive(PartialEq)]
struct Anchor(DocumentId, TextVersion, usize);

impl Anchor {
    fn at(e: &Editor) -> Self {
        Self(e.buffer.document_id().clone(), e.buffer.text_version().clone(), e.buffer.head())
    }
}

struct Lookup {
    anchor: Anchor,
    prefix: String,
    choice: Option<Phrase>,
    request: Arc<()>,
    decisions: bool,
}

#[derive(Default)]
pub struct Prediction {
    lookup: Option<Lookup>,
}

#[derive(Debug, PartialEq)]
pub enum Suggestion<'a> {
    Append(&'a str),
    Replace(&'a str),
}

pub struct Request {
    token: Weak<()>,
    line: String,
    prefix: String,
    candidates: Vec<Phrase>,
}

impl Request {
    pub fn cancelled(&self) -> bool {
        self.token.strong_count() == 0
    }

    pub fn choose(&self) -> Result<Option<usize>, String> {
        let texts: Vec<_> = self.candidates.iter().map(|p| p.text.clone()).collect();
        choose_phrase(&self.line, &self.prefix, &texts)
    }
}

fn context(e: &Editor) -> String {
    let before = &e.buffer.text()[..e.buffer.head()];
    let line = before
        .strip_suffix('\n')
        .unwrap_or(before)
        .rsplit('\n')
        .next()
        .unwrap();
    let start = line.char_indices().rev().nth(159).map_or(0, |(i, _)| i);
    line[start..].to_owned()
}

impl Prediction {
    pub fn cancel_lookup(&mut self) {
        self.lookup = None;
    }

    fn visible(&self, e: &Editor) -> Option<&Phrase> {
        let lookup = self.lookup.as_ref()?;
        let phrase = lookup.choice.as_ref()?;
        let reading = e.japanese_prediction_prefix()?;
        (e.can_predict_japanese()
            && e.japanese_active_clause().is_none()
            && lookup.anchor == Anchor::at(e)
            && phrase.reading.starts_with(reading)
            && phrase.reading != reading)
            .then_some(phrase)
    }

    pub fn suggestion(&self, e: &Editor) -> Option<Suggestion<'_>> {
        let phrase = self.visible(e)?;
        let preedit = e.japanese_preedit()?;
        let stem = preedit.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        Some(match phrase.text.strip_prefix(stem).filter(|_| !stem.is_empty()) {
            Some(rest) => Suggestion::Append(rest),
            None => Suggestion::Replace(&phrase.text),
        })
    }

    pub fn accept(&mut self, session: &mut Session) -> bool {
        let Some(phrase) = self.visible(session.active()).cloned() else {
            return false;
        };
        session.commit_prediction(phrase.reading, phrase.text);
        self.cancel_lookup();
        true
    }

    pub fn update(&mut self, session: &Session) -> Option<Request> {
        let decisions = session.ime_decisions;
        let Some(e) = session.tabs.get(session.panes.active()) else {
            self.cancel_lookup();
            return None;
        };
        let Some(reading) = e
            .japanese_prediction_prefix()
            .filter(|_| e.can_predict_japanese() && e.japanese_active_clause().is_none())
        else {
            self.cancel_lookup();
            return None;
        };
        let anchor = Anchor::at(e);
        // Keep the same request across incomplete romaji (yo → yor → yoro).
        if self.lookup.as_ref().is_some_and(|l| {
            l.decisions == decisions && l.anchor == anchor && reading.starts_with(&l.prefix)
        }) {
            return None;
        }
        self.cancel_lookup();
        if Some(reading) != e.japanese_reading()
            || !reading.chars().all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー'))
        {
            return None;
        }
        let candidates: Vec<_> = session
            .japanese_predictions(reading)
            .into_iter()
            .map(|(reading, text)| Phrase { reading, text })
            .collect();
        let first = candidates.first()?;
        let choice = (!decisions).then(|| first.clone());
        let lookup = self.lookup.insert(Lookup {
            anchor,
            prefix: reading.into(),
            choice,
            request: Arc::new(()),
            decisions,
        });
        decisions.then(|| Request {
            token: Arc::downgrade(&lookup.request),
            line: context(e),
            prefix: lookup.prefix.clone(),
            candidates,
        })
    }

    pub fn apply(
        &mut self,
        request: &Request,
        result: Result<Option<usize>, String>,
        decisions: bool,
    ) -> bool {
        let Some(lookup) = &mut self.lookup else {
            return false;
        };
        // Backspacing and retyping can recreate the very same document/reading anchor.
        if !decisions || !request.token.ptr_eq(&Arc::downgrade(&lookup.request)) {
            return false;
        }
        lookup.choice = result
            .unwrap_or(Some(0))
            .and_then(|i| request.candidates.get(i).cloned());
        true
    }
}

#[cfg(test)]
mod tests {

    #[cfg(test)]
    use crossterm::event::KeyCode;
    #[cfg(test)]
    use crossterm::event::KeyModifiers;
    use tempfile::tempdir;
    use untitled_app::editor::session::Session;

    use super::{Prediction, Suggestion, context};

    #[test]
    fn local_prediction_survives_romaji_but_never_suggests_in_a_browser_field() {
        let dir = tempdir().unwrap();
        let mut session =
            Session::open_locked(&dir.path().join("session.sqlite"), vec![], |_| {}).unwrap();
        session.japanese_key(KeyCode::F(2), KeyModifiers::NONE);
        session.commit_prediction("よろしく".into(), "よろしく".into());
        let mut p = Prediction::default();
        for c in "yorosi".chars() {
            session.japanese_key(KeyCode::Char(c), KeyModifiers::NONE);
        }
        assert_eq!(context(session.active()), "よろしく");
        session.ime_decisions = true;
        session.active().ghosttext_connected = true;
        assert!(p.update(&session).is_none());
        assert!(p.lookup.is_none());
        session.active().ghosttext_connected = false;
        let stale = p.update(&session).unwrap();
        p.cancel_lookup();
        let current = p.update(&session).unwrap();
        assert!(stale.cancelled());
        assert!(!p.apply(&stale, Ok(Some(0)), true));
        assert!(p.suggestion(session.active()).is_none());
        assert!(p.apply(&current, Err("offline".into()), true));
        assert_eq!(p.suggestion(session.active()), Some(Suggestion::Append("く")));
        session.ime_decisions = false;
        assert!(p.update(&session).is_none());
        session.japanese_key(KeyCode::Char('s'), KeyModifiers::NONE);
        assert!(p.update(&session).is_none());
        assert_eq!(p.suggestion(session.active()), Some(Suggestion::Append("く")));
        assert!(p.accept(&mut session));
        assert_eq!(session.active().buffer.text(), "よろしくよろしく");
    }
}
