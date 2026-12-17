use untitled_openai::choose_phrase;

use super::{Context, DocumentId, Editor, KeyCode, KeyModifiers, Task, TextVersion, Workspace};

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
    request: Option<Task<()>>,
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

    fn accept(&mut self, e: &mut Editor) -> bool {
        let Some(phrase) = self.visible(e).cloned() else { return false };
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
        if self
            .lookup
            .as_ref()
            .is_some_and(|l| l.anchor == anchor && reading.starts_with(&l.prefix))
        {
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
            request: None,
        });
        decisions.then_some(candidates)
    }
}

impl Workspace {
    pub(super) fn ime_key(
        &mut self,
        code: KeyCode,
        mods: KeyModifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        let prediction = &mut self.prediction;
        let decisions = self.session.ime_decisions;
        let e = self.session.active();
        if code == KeyCode::Tab && mods.is_empty() && prediction.accept(e) {
            return true;
        }
        let handled = self.session.japanese_key(code, mods);
        let e = self.session.active();
        if let Some(candidates) = prediction.update(e, decisions) {
            let lookup = prediction.lookup.as_mut().unwrap();
            let line = context(e);
            let prefix = lookup.prefix.clone();
            lookup.request = Some(cx.spawn(async move |view, cx| {
                let choice = cx
                    .background_executor()
                    .spawn(async move {
                        let texts = candidates.iter().map(|p| p.text.clone()).collect::<Vec<_>>();
                        choose_phrase(&line, &prefix, &texts)
                            .unwrap_or(Some(0))
                            .map(|i| candidates[i].clone())
                    })
                    .await;
                let _ = view.update(cx, |v, cx| {
                    // Dropping a lookup cancels its UI task, including delayed replies.
                    if let Some(lookup) = &mut v.prediction.lookup {
                        lookup.choice = choice;
                        cx.notify();
                    }
                });
            }));
        }
        handled
    }
}

#[cfg(all(test, feature = "ime"))]
mod tests {
    use tempfile::{TempDir, tempdir};
    use untitled_core::editor::{InputOrigin, session::Session};

    use super::*;

    fn type_keys(e: &mut Editor, keys: &str) {
        for c in keys.chars() {
            assert!(e.japanese_key(KeyCode::Char(c), KeyModifiers::NONE));
        }
    }

    fn japanese_session(dir: &TempDir) -> Session {
        let mut session =
            Session::open_locked(&dir.path().join("session.sqlite"), vec![], |_| {}).unwrap();
        session.japanese_key(KeyCode::F(2), KeyModifiers::NONE);
        session
    }

    #[test]
    fn live_clauses_are_candidates_after_enter_and_automatic_commit() {
        for (suffix, key) in [("", KeyCode::Enter), (",", KeyCode::Char('n'))] {
            let mut p = Prediction::default();
            let dir = tempdir().unwrap();
            let mut session = japanese_session(&dir);
            for c in "kyouhaiitenkidesu".chars().chain(suffix.chars()) {
                session.japanese_key(KeyCode::Char(c), KeyModifiers::NONE);
            }
            assert!(session.japanese_key(key, KeyModifiers::NONE));
            let whole = session.active().buffer.text().to_owned();
            if key != KeyCode::Enter {
                type_keys(session.active(), "ihongo.");
                session.japanese_key(KeyCode::Enter, KeyModifiers::NONE);
            }
            drop(session);
            assert!(dir.path().join("ime.sqlite").is_file());
            assert!(!dir.path().join("ime-history-v1.json").exists());
            let mut reopened = japanese_session(&dir);
            type_keys(reopened.active(), "kyo");
            let saved = reopened.active().japanese_predictions();
            assert!(saved.iter().any(|(_, text)| text == &whole));
            if key != KeyCode::Enter {
                assert_eq!(saved[0].1, format!("{whole}日本語。"));
                assert_eq!(saved[0].0, "きょうはいいてんきです、にほんご。");
            }
            let mut e = Editor::from_text(String::new());
            e.japanese_key(KeyCode::F(2), KeyModifiers::NONE);
            type_keys(&mut e, "te");
            let candidates = p.update(&e, true).unwrap();
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].reading, "てんきです");
            assert_eq!(candidates[0].text, "天気です");
            p.cancel_lookup();
            p.update(&e, false);
            assert!(p.accept(&mut e));
            assert_eq!(e.buffer.text(), "天気です");
        }
    }

    #[test]
    fn ghosttext_and_standalone_prompts_do_not_seed_predictions() {
        let dir = tempdir().unwrap();
        let mut session = japanese_session(&dir);
        session.active().ghosttext_connected = true;
        type_keys(session.active(), "nihongo");
        session.japanese_key(KeyCode::Enter, KeyModifiers::NONE);
        session.active().ghosttext_connected = false;
        type_keys(session.active(), "nihongo");
        session.active().japanese_key(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(session.active().buffer.text(), "日本語日本語");
        let mut reopened = japanese_session(&dir);
        type_keys(reopened.active(), "ni");
        assert!(reopened.active().japanese_predictions().is_empty());
    }

    #[test]
    fn joined_commits_preview_without_editing_and_accept_in_one_undo() {
        let mut p = Prediction::default();
        let dir = tempdir().unwrap();
        let mut session = japanese_session(&dir);
        for word in ["yorosiku", "onegaisimasu."] {
            type_keys(session.active(), word);
            session.japanese_key(KeyCode::Enter, KeyModifiers::NONE);
        }
        let phrase = session.active().buffer.text().to_owned();
        assert!(phrase.ends_with('。'));
        let mut e = Editor::from_text("後".into());
        e.wrap_cols = 8;
        e.japanese_key(KeyCode::F(2), KeyModifiers::NONE);
        type_keys(&mut e, "yo");
        assert!(p.update(&e, false).is_none());
        let mut display = e.japanese_display(&e.buffer.layout(8)).unwrap();
        let end = display.primary.end;
        display.append_prediction(&p.suffix(&e).unwrap());
        assert_eq!(display.primary.end, end);
        assert_eq!(display.source(display.layout().text.find('後').unwrap()), (0, None));
        assert_eq!(e.buffer.text(), "後");
        assert!(p.accept(&mut e));
        assert!(!e.has_japanese_preedit());
        assert_eq!(e.buffer.text(), format!("{phrase}後"));
        for (at, _) in phrase.char_indices() {
            assert_eq!(e.buffer.input_origin(at), Some(InputOrigin::Typed));
        }
        e.key_with_register(KeyCode::Esc, &mut vec![]);
        e.key_with_register(KeyCode::Char('u'), &mut vec![]);
        assert_eq!(e.buffer.text(), "後");
    }

    #[test]
    fn delayed_choice_requires_matching_live_reading_and_document() {
        let mut p = Prediction::default();
        let dir = tempdir().unwrap();
        let mut session = japanese_session(&dir);
        session
            .active()
            .commit_prediction("よろしく".into(), "よろしく".into());
        session.active().commit_prediction("あした".into(), "明日".into());
        let mut e = Editor::from_text("古い行\nそれでは、\n続き".into());
        let at = e.buffer.text().find('続').unwrap();
        e.set_external_selection(at..at);
        e.japanese_key(KeyCode::F(2), KeyModifiers::NONE);
        assert!(p.update(&e, true).is_none());
        assert_eq!(context(&e), "それでは、");
        type_keys(&mut e, "y");
        assert!(p.update(&e, true).is_none());
        type_keys(&mut e, "o");
        e.ghosttext_connected = true;
        assert!(p.update(&e, true).is_none());
        e.ghosttext_connected = false;
        let candidates = p.update(&e, true).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(p.lookup.as_ref().unwrap().prefix, "よ");
        type_keys(&mut e, "r");
        assert!(p.update(&e, true).is_none());
        p.lookup.as_mut().unwrap().choice = candidates.into_iter().next();
        assert!(p.suffix(&e).is_some());
        type_keys(&mut e, "o");
        assert!(p.update(&e, true).is_none());
        assert!(p.suffix(&e).is_some());
        let mut other = Editor::from_text(String::new());
        other.japanese_key(KeyCode::F(2), KeyModifiers::NONE);
        type_keys(&mut other, "yo");
        assert!(!p.accept(&mut other));
        type_keys(&mut e, "k");
        assert!(p.suffix(&e).is_some());
        type_keys(&mut e, "u");
        assert!(!p.accept(&mut e));
        e.japanese_key(KeyCode::Esc, KeyModifiers::NONE);
        p.update(&e, true);
        assert!(p.lookup.is_none());
        assert!(e.japanese_enabled());
    }

    #[test]
    fn a_single_n_does_not_send_a_provisional_reading() {
        let mut p = Prediction::default();
        let dir = tempdir().unwrap();
        japanese_session(&dir)
            .active()
            .commit_prediction("んです".into(), "んです".into());
        let mut e = Editor::from_text(String::new());
        e.japanese_key(KeyCode::F(2), KeyModifiers::NONE);
        type_keys(&mut e, "n");
        assert!(p.update(&e, true).is_none());
        type_keys(&mut e, "n");
        assert!(p.update(&e, true).is_some());
    }

    #[test]
    fn local_prediction_keeps_the_suffix_until_the_next_kana() {
        let mut p = Prediction::default();
        let dir = tempdir().unwrap();
        japanese_session(&dir)
            .active()
            .commit_prediction("よろしく".into(), "よろしく".into());
        let mut e = Editor::from_text(String::new());
        e.japanese_key(KeyCode::F(2), KeyModifiers::NONE);
        type_keys(&mut e, "yorosi");
        p.update(&e, false);
        assert_eq!(p.suffix(&e).as_deref(), Some("く"));
        for key in ["s", "h"] {
            type_keys(&mut e, key);
            p.update(&e, false);
            assert_eq!(p.suffix(&e).as_deref(), Some("く"));
        }
        type_keys(&mut e, "i");
        p.update(&e, false);
        assert!(p.suffix(&e).is_none());
    }
}
