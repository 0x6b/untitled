use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    io::Result,
    path::{Path, PathBuf},
};

use jiff::Timestamp;
#[cfg(test)]
use tempfile::tempdir;
use unicode_segmentation::UnicodeSegmentation;
use untitled_store::ime::{LIMIT, PHRASE_LIMIT, Phrase, Rows, Store};

thread_local! {
    static HISTORY: RefCell<Option<History>> = const { RefCell::new(None) };
}

#[derive(Default)]
pub(crate) struct History {
    pub(crate) session: PathBuf,
    pub(crate) generation: u64,
    store: Option<Store>,
    rows: Rows,
    pending: Rows,
}

/// Load the local learning store on the thread that handles composition.
pub fn load_history(session: &Path) {
    let mut history = History { session: session.into(), ..History::default() };
    if let Ok((store, rows)) = Store::open(session) {
        history.store = Some(store);
        history.rows = rows;
    }
    HISTORY.with_borrow_mut(|slot| *slot = Some(history));
}

pub(crate) fn refresh() -> Result<()> {
    HISTORY.with_borrow_mut(|slot| {
        if let Some(history) = slot
            && history.pending.candidates.is_empty()
            && history.pending.boundaries.is_empty()
            && history.pending.phrases.is_empty()
        {
            let (store, rows) = Store::open(&history.session)?;
            history.store = Some(store);
            history.rows = rows;
        }
        Ok(())
    })
}

pub fn predictions(prefix: &str) -> Vec<(String, String)> {
    read(|history| {
        history
            .rows
            .phrases
            .iter()
            .rev()
            .filter(|p| p.reading.starts_with(prefix) && p.reading != prefix)
            .take(8)
            .map(|p| (p.reading.clone(), p.text.clone()))
            .collect()
    })
}

pub fn remember_phrases(phrases: impl IntoIterator<Item = (String, String)>) {
    learn(|history| {
        let mut changed = false;
        let last_confirmed = Timestamp::now().as_second();
        for (reading, text) in phrases {
            if reading.chars().count() < 3 || text.chars().count() > 80 {
                continue;
            }
            let rows = &mut history.rows.phrases;
            let confirmations = rows
                .iter()
                .position(|p| p.text == text)
                .and_then(|i| rows.remove(i))
                .filter(|p| p.reading == reading)
                .map_or(1, |p| p.confirmations.saturating_add(1));
            let phrase = Phrase { reading, text, confirmations, last_confirmed };
            push_bounded(rows, phrase.clone(), PHRASE_LIMIT);
            push_bounded(&mut history.pending.phrases, phrase, PHRASE_LIMIT);
            changed = true;
        }
        changed
    });
}

pub(crate) fn read<T: Default>(f: impl FnOnce(&History) -> T) -> T {
    HISTORY.with_borrow(|slot| slot.as_ref().map_or_default(f))
}

pub(crate) fn learn(f: impl FnOnce(&mut History) -> bool) {
    HISTORY.with_borrow_mut(|slot| {
        let Some(history) = slot else { return };
        // Keep learning in memory on write failure and retry on the next commit.
        if f(history)
            && let Some(store) = &mut history.store
            && store.save(&history.pending).is_ok()
        {
            history.generation += 1;
            history.pending = Rows::default();
        }
    });
}

impl History {
    pub(crate) fn candidate(&self, reading: &str) -> Option<&str> {
        self.rows
            .candidates
            .iter()
            .rev()
            .find(|(key, _)| key == reading)
            .map(|(_, text)| text.as_str())
    }

    pub(crate) fn remember_candidate(&mut self, reading: &str, text: &str) {
        self.rows.candidates.retain(|(key, _)| key != reading);
        let row = (reading.into(), text.into());
        push_bounded(&mut self.rows.candidates, row.clone(), LIMIT);
        push_bounded(&mut self.pending.candidates, row, LIMIT);
    }

    pub(crate) fn remember_boundary(&mut self, reading: &str, at: usize, split: bool) {
        let (left, right) = reading.split_at(at);
        let start = left.grapheme_indices(true).rev().nth(2).map_or(0, |(i, _)| i);
        let end = right.grapheme_indices(true).nth(3).map_or(right.len(), |(i, _)| i);
        let (left, right) = (&left[start..], &right[..end]);
        self.rows.boundaries.retain(|(l, r, _)| l != left || r != right);
        let row = (left.into(), right.into(), split);
        push_bounded(&mut self.rows.boundaries, row.clone(), LIMIT);
        push_bounded(&mut self.pending.boundaries, row, LIMIT);
    }

    pub(crate) fn boundaries(&self, reading: &str) -> BTreeMap<usize, bool> {
        reading
            .grapheme_indices(true)
            .skip(1)
            .filter_map(|(at, _)| {
                let (prefix, suffix) = reading.split_at(at);
                self.rows
                    .boundaries
                    .iter()
                    .enumerate()
                    .filter(|(_, (left, right, _))| {
                        prefix.ends_with(left) && suffix.starts_with(right)
                    })
                    .max_by_key(|(index, (left, right, _))| (left.len() + right.len(), *index))
                    .map(|(_, (_, _, split))| (at, *split))
            })
            .collect()
    }
}

fn push_bounded<T>(records: &mut VecDeque<T>, record: T, limit: usize) {
    if records.len() == limit {
        records.pop_front();
    }
    records.push_back(record);
}

#[test]
fn predictions_survive_reload_without_replacing_explicit_preferences() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("session.sqlite");
    load_history(&path);
    learn(|history| {
        history.remember_candidate("へんかん", "返還");
        history.remember_boundary("きょうは", "きょう".len(), false);
        true
    });
    assert!(predictions("へ").is_empty());
    for _ in 0..2 {
        remember_phrases([("へんかん".into(), "変換".into())]);
    }
    load_history(&path);
    assert_eq!(predictions("へ"), [("へんかん".into(), "変換".into())]);
    read(|history| {
        assert_eq!(history.candidate("へんかん"), Some("返還"));
        assert_eq!(history.boundaries("きょうは").get(&"きょう".len()), Some(&false));
        assert_eq!(history.rows.phrases[0].confirmations, 2);
        assert!(history.rows.phrases[0].last_confirmed > 0);
    });
}
