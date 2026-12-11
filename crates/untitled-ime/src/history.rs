use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    fs::{File, create_dir_all},
    io::{BufReader, BufWriter, Read, Result, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{from_reader, to_writer};
use tempfile::NamedTempFile;
use unicode_segmentation::UnicodeSegmentation;

const LIMIT: usize = 512;
const FILE_LIMIT: u64 = 1024 * 1024;

thread_local! {
    static STORE: RefCell<Option<Store>> = const { RefCell::new(None) };
}

struct Store {
    path: PathBuf,
    history: History,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct History {
    candidates: VecDeque<(String, String)>,
    boundaries: VecDeque<(String, String, bool)>,
}

pub(crate) fn open(path: PathBuf) {
    let mut history: History = File::open(&path)
        .ok()
        .and_then(|file| from_reader(BufReader::new(file).take(FILE_LIMIT)).ok())
        .unwrap_or_default();
    while history.candidates.len() > LIMIT {
        history.candidates.pop_front();
    }
    while history.boundaries.len() > LIMIT {
        history.boundaries.pop_front();
    }
    STORE.with_borrow_mut(|store| *store = Some(Store { path, history }));
}

pub(crate) fn read<T: Default>(f: impl FnOnce(&History) -> T) -> T {
    STORE.with_borrow(|store| store.as_ref().map_or_default(|s| f(&s.history)))
}

pub(crate) fn learn(f: impl FnOnce(&mut History) -> bool) {
    STORE.with_borrow_mut(|store| {
        if let Some(store) = store
            && f(&mut store.history)
        {
            // A failed write must not block composition or discard the in-memory learning.
            let _ = store.save();
        }
    });
}

impl Store {
    fn save(&self) -> Result<()> {
        let dir = self.path.parent().unwrap_or_else(|| Path::new("."));
        create_dir_all(dir)?;
        let mut file = NamedTempFile::new_in(dir)?;
        let mut writer = BufWriter::new(file.as_file_mut());
        to_writer(&mut writer, &self.history)?;
        writer.flush()?;
        drop(writer);
        file.persist(&self.path)?;
        Ok(())
    }
}

impl History {
    pub(crate) fn candidate(&self, reading: &str) -> Option<&str> {
        self.candidates
            .iter()
            .rev()
            .find(|(key, _)| key == reading)
            .map(|(_, text)| text.as_str())
    }

    pub(crate) fn remember_candidate(&mut self, reading: &str, text: &str) {
        self.candidates.retain(|(key, _)| key != reading);
        push_bounded(&mut self.candidates, (reading.into(), text.into()));
    }

    pub(crate) fn remember_boundary(&mut self, reading: &str, at: usize, split: bool) {
        let (left, right) = reading.split_at(at);
        let start = left.grapheme_indices(true).rev().nth(2).map_or(0, |(i, _)| i);
        let end = right.grapheme_indices(true).nth(3).map_or(right.len(), |(i, _)| i);
        let (left, right) = (&left[start..], &right[..end]);
        self.boundaries.retain(|(l, r, _)| l != left || r != right);
        push_bounded(&mut self.boundaries, (left.into(), right.into(), split));
    }

    pub(crate) fn boundaries(&self, reading: &str) -> BTreeMap<usize, bool> {
        reading
            .grapheme_indices(true)
            .skip(1)
            .filter_map(|(at, _)| {
                let (prefix, suffix) = reading.split_at(at);
                self.boundaries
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

fn push_bounded<T>(records: &mut VecDeque<T>, record: T) {
    if records.len() == LIMIT {
        records.pop_front();
    }
    records.push_back(record);
}
