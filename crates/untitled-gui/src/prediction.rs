use std::{sync::Arc, thread::spawn};

use untitled_core::editor::{DocumentId, Editor, TextVersion};
use untitled_openai::choose_phrase;

use super::Workspace;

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
pub(super) struct Prediction {
    lookup: Option<Lookup>,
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
    pub(super) fn cancel_lookup(&mut self) {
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

    pub(super) fn suffix(&self, e: &Editor) -> Option<String> {
        let phrase = self.visible(e)?;
        let preedit = e.japanese_preedit()?;
        let stem = preedit.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        Some(match phrase.text.strip_prefix(stem).filter(|_| !stem.is_empty()) {
            Some(rest) => rest.to_owned(),
            None => format!(" → {}", phrase.text),
        })
    }

    pub(super) fn accept(&mut self, e: &mut Editor) -> bool {
        let Some(phrase) = self.visible(e).cloned() else {
            return false;
        };
        e.commit_prediction(phrase.reading, phrase.text);
        self.cancel_lookup();
        true
    }

    fn update(&mut self, e: &Editor, decisions: bool) -> Option<Vec<Phrase>> {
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
        let candidates: Vec<_> = e
            .japanese_predictions()
            .into_iter()
            .map(|(reading, text)| Phrase { reading, text })
            .collect();
        let first = candidates.first()?;
        let choice = (!decisions).then(|| first.clone());
        self.lookup = Some(Lookup {
            anchor,
            prefix: reading.into(),
            choice,
            request: Arc::new(()),
            decisions,
        });
        decisions.then_some(candidates)
    }
}

impl Workspace {
    pub(super) fn update_prediction(&mut self) {
        let session = self.session.get_mut();
        let e = &session.tabs[session.panes.active()];
        let Some(candidates) = self.prediction.update(e, session.ime_decisions) else {
            return;
        };
        let lookup = self.prediction.lookup.as_ref().unwrap();
        let line = context(e);
        let prefix = lookup.prefix.clone();
        // Backspacing and retyping can recreate the very same document/reading anchor.
        let request = Arc::downgrade(&lookup.request);
        let handle = self.handle.clone();
        spawn(move || {
            if request.strong_count() == 0 {
                return;
            }
            let texts = candidates.iter().map(|p| p.text.clone()).collect::<Vec<_>>();
            let choice = choose_phrase(&line, &prefix, &texts)
                .unwrap_or(Some(0))
                .and_then(|i| candidates.get(i).cloned());
            handle.update_if(move |v, _| {
                if request.strong_count() == 0 || !v.session.get_mut().ime_decisions {
                    return false;
                }
                if let Some(lookup) = &mut v.prediction.lookup {
                    lookup.choice = choice;
                }
                true
            });
        });
    }
}

#[cfg(all(test, feature = "ime"))]
mod tests {
    use tempfile::tempdir;
    use untitled_core::editor::session::Session;

    use super::{Prediction, context};
    use crate::{K, Mods};

    #[test]
    fn local_prediction_survives_romaji_but_never_suggests_in_a_browser_field() {
        let dir = tempdir().unwrap();
        let mut session =
            Session::open_locked(&dir.path().join("session.sqlite"), vec![], |_| {}).unwrap();
        session.japanese_key(K::F(2), Mods::NONE);
        let e = session.active();
        e.commit_prediction("よろしく".into(), "よろしく".into());
        let mut p = Prediction::default();
        for c in "yorosi".chars() {
            e.japanese_key(K::Char(c), Mods::NONE);
        }
        assert_eq!(context(e), "よろしく");
        e.ghosttext_connected = true;
        assert!(p.update(e, true).is_none());
        assert!(p.lookup.is_none());
        e.ghosttext_connected = false;
        assert!(p.update(e, false).is_none());
        e.japanese_key(K::Char('s'), Mods::NONE);
        assert!(p.update(e, false).is_none());
        assert_eq!(p.suffix(e).as_deref(), Some("く"));
        assert!(p.accept(e));
        assert_eq!(e.buffer.text(), "よろしくよろしく");
    }
}
