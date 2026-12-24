use std::{
    collections::{BTreeMap, VecDeque},
    mem::take,
};

use unicode_segmentation::UnicodeSegmentation;
use untitled_ime_history::{LIMIT, PHRASE_LIMIT, Phrase, Rows};

#[derive(Default)]
pub struct History {
    rows: Rows,
    pending: Rows,
}

impl History {
    pub fn new(rows: Rows) -> Self {
        Self { rows, pending: Rows::default() }
    }

    pub fn take_changes(&mut self) -> Rows {
        take(&mut self.pending)
    }

    pub fn predictions(&self, prefix: &str) -> Vec<(String, String)> {
        self.rows
            .phrases
            .iter()
            .rev()
            .filter(|p| p.reading.starts_with(prefix) && p.reading != prefix)
            .take(8)
            .map(|p| (p.reading.clone(), p.text.clone()))
            .collect()
    }

    pub fn remember_phrases(
        &mut self,
        phrases: impl IntoIterator<Item = (String, String)>,
        last_confirmed: i64,
    ) {
        for (reading, text) in phrases {
            if reading.chars().count() < 3 || text.chars().count() > 80 {
                continue;
            }
            let rows = &mut self.rows.phrases;
            let confirmations = rows
                .iter()
                .position(|p| p.text == text)
                .and_then(|i| rows.remove(i))
                .filter(|p| p.reading == reading)
                .map_or(1, |p| p.confirmations.saturating_add(1));
            let phrase = Phrase { reading, text, confirmations, last_confirmed };
            push_bounded(rows, phrase.clone(), PHRASE_LIMIT);
            push_bounded(&mut self.pending.phrases, phrase, PHRASE_LIMIT);
        }
    }

    pub fn candidate(&self, reading: &str) -> Option<&str> {
        self.rows
            .candidates
            .iter()
            .rev()
            .find(|(key, _)| key == reading)
            .map(|(_, text)| text.as_str())
    }

    pub fn remember_candidate(&mut self, reading: &str, text: &str) {
        self.rows.candidates.retain(|(key, _)| key != reading);
        let row = (reading.into(), text.into());
        push_bounded(&mut self.rows.candidates, row.clone(), LIMIT);
        push_bounded(&mut self.pending.candidates, row, LIMIT);
    }

    pub fn remember_boundary(&mut self, reading: &str, at: usize, split: bool) {
        let (left, right) = reading.split_at(at);
        let start = left.grapheme_indices(true).rev().nth(2).map_or(0, |(i, _)| i);
        let end = right.grapheme_indices(true).nth(3).map_or(right.len(), |(i, _)| i);
        let (left, right) = (&left[start..], &right[..end]);
        self.rows.boundaries.retain(|(l, r, _)| l != left || r != right);
        let row = (left.into(), right.into(), split);
        push_bounded(&mut self.rows.boundaries, row.clone(), LIMIT);
        push_bounded(&mut self.pending.boundaries, row, LIMIT);
    }

    pub fn boundaries(&self, reading: &str) -> BTreeMap<usize, bool> {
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
    let mut history = History::default();
    history.remember_candidate("へんかん", "返還");
    history.remember_boundary("きょうは", "きょう".len(), false);
    assert!(history.predictions("へ").is_empty());
    for now in 1..=2 {
        history.remember_phrases([("へんかん".into(), "変換".into())], now);
    }
    assert_eq!(history.take_changes().phrases.len(), 2);
    assert!(history.take_changes().is_empty());
    let history = History::new(history.rows);
    assert_eq!(history.predictions("へ"), [("へんかん".into(), "変換".into())]);
    assert_eq!(history.candidate("へんかん"), Some("返還"));
    assert_eq!(history.boundaries("きょうは").get(&"きょう".len()), Some(&false));
    assert_eq!(history.rows.phrases[0].confirmations, 2);
    assert_eq!(history.rows.phrases[0].last_confirmed, 2);
}
