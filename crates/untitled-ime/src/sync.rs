//! State-based IME replication. Only logical entries travel; row ids, cursors,
//! paths and dictionary comments are local. Run on a blocking thread.
use std::{
    collections::BTreeMap,
    fs::{create_dir_all, read_to_string},
    io::{Error, ErrorKind, Result, Write},
    path::{Path, PathBuf},
};

use blake3::{Hash, hash};
use dirs::{data_local_dir, state_dir};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{from_str, to_string};
use tempfile::NamedTempFile;
use untitled_store::ime::{LIMIT, PHRASE_LIMIT, Phrase, Rows, Store};
use uuid::Uuid;

use crate::{
    history,
    history::read,
    shizuku::{USER_DICTIONARY, user_dictionary::parse},
};

#[cfg(test)]
mod tests;

/// Only locally committed learning should trigger another notification.
pub fn generation() -> u64 {
    read(|h| h.generation)
}

pub fn dictionary_path() -> Option<PathBuf> {
    USER_DICTIONARY
        .with_borrow(|d| d.path.clone())
        .or_else(|| data_local_dir().map(|p| p.join("untitled/ime-dictionary.tsv")))
}

/// Capture the composition thread's paths before scheduling the blocking job.
fn paths() -> Result<(PathBuf, PathBuf)> {
    let session = read(|h| Some(h.session.clone()))
        .or_else(|| {
            state_dir()
                .or_else(data_local_dir)
                .map(|p| p.join("untitled/session.sqlite"))
        })
        .ok_or_else(|| Error::other("No user state directory"))?;
    let path = dictionary_path().ok_or_else(|| Error::other("No user data directory"))?;
    Ok((session, path))
}

pub fn prepare_snapshot() -> Result<impl FnOnce() -> Result<Snapshot> + Send + 'static> {
    let (session, path) = paths()?;
    Ok(move || exchange(&session, &path, None).map(|(state, _)| state))
}

pub fn prepare_merge(incoming: Snapshot) -> Result<impl FnOnce() -> Result<bool> + Send + 'static> {
    let (session, path) = paths()?;
    Ok(move || {
        incoming.validate()?;
        exchange(&session, &path, Some(incoming)).map(|(_, changed)| changed)
    })
}

pub fn refresh() -> Result<()> {
    USER_DICTIONARY.with_borrow_mut(|d| d.stamp = None);
    history::refresh()
}

// A hybrid clock keeps local edits newer than everything already observed.
// Concurrent edits use capture time, then replica id, not delivery order.
type Stamp = (i64, String);
type Entries<T> = BTreeMap<String, (Stamp, T)>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Snapshot {
    version: u8,
    candidates: Entries<String>,
    boundaries: Entries<bool>,
    phrases: Entries<Learned>,
    words: Entries<Option<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Learned {
    reading: String,
    last_confirmed: i64,
    // A corrected reading starts a new set of counters, even if later reverted.
    reset: Option<Stamp>,
    counts: BTreeMap<String, i64>,
}

impl Learned {
    fn total(&self) -> i64 {
        self.counts.values().copied().fold(0, i64::saturating_add)
    }
}

#[derive(Serialize, Deserialize)]
struct Replica {
    id: String,
    state: Snapshot,
}

fn exchange(session: &Path, path: &Path, remote: Option<Snapshot>) -> Result<(Snapshot, bool)> {
    create_dir_all(session.parent().unwrap())?;
    Store::replicate(session, |previous, pending| {
        let mut replica: Replica = match previous {
            Some(json) => from_str(json)?,
            None => Replica {
                id: Uuid::new_v4().to_string(),
                state: Snapshot {
                    version: 1,
                    candidates: Entries::new(),
                    boundaries: Entries::new(),
                    phrases: Entries::new(),
                    words: Entries::new(),
                },
            },
        };
        let dictionary = read_dictionary(path)?;
        let state = &mut replica.state;
        state.observe(&replica.id, pending, &dictionary)?;
        let mut changes = None;
        if let Some(remote) = remote {
            let before = state.clone();
            state.join(remote);
            if before.words != state.words {
                write_dictionary(path, &dictionary, &state.words)?;
            }
            if before != *state {
                changes = Some(state.changes(&before));
            }
        }
        let changed = changes.is_some();
        Ok((to_string(&replica)?, changes, (replica.state, changed)))
    })
}

impl Snapshot {
    fn clock(&self) -> i64 {
        self.candidates
            .values()
            .map(|(s, _)| s.0)
            .chain(self.boundaries.values().map(|(s, _)| s.0))
            .chain(self.phrases.values().map(|(s, _)| s.0))
            .chain(self.words.values().map(|(s, _)| s.0))
            .max()
            .unwrap_or(0)
    }

    fn validate(&self) -> Result<()> {
        let invalid = || Error::new(ErrorKind::InvalidData, "Invalid IME snapshot");
        let bad_text = |s: &str| s.is_empty() || s.chars().any(char::is_control);
        if self.version != 1
            || self.clock() > i64::MAX / 2
            || self.candidates.len() > LIMIT
            || self.boundaries.len() > LIMIT
            || self.phrases.len() > PHRASE_LIMIT
            || self.candidates.iter().any(|(r, (_, t))| bad_text(r) || bad_text(t))
            || self
                .boundaries
                .keys()
                .any(|k| k.split_once('\t').is_none_or(|(l, r)| bad_text(l) || bad_text(r)))
            || self.phrases.iter().any(|(text, (_, p))| {
                bad_text(text)
                    || bad_text(&p.reading)
                    || text.chars().count() > 80
                    || p.reading.chars().count() < 3
                    || p.counts.is_empty()
                    || p.counts.values().any(|n| *n <= 0)
            })
        {
            return Err(invalid());
        }
        for (key, (_, line)) in &self.words {
            if Hash::from_hex(key).is_err() {
                return Err(invalid());
            }
            if let Some(line) = line
                && (line.contains(['\r', '\n']) || word_key(line)?.as_ref() != Some(key))
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn observe(&mut self, id: &str, pending: Rows, dictionary: &str) -> Result<()> {
        let mut clock = self.clock().max(Timestamp::now().as_microsecond());
        let mut tick = || {
            clock += 1;
            (clock, id.to_owned())
        };
        for (reading, spelling) in pending.candidates {
            self.candidates.insert(reading, (tick(), spelling));
        }
        for (left, right, split) in pending.boundaries {
            self.boundaries.insert(format!("{left}\t{right}"), (tick(), split));
        }
        for p in pending.phrases {
            let stamp = tick();
            let previous = self.phrases.remove(&p.text);
            let mut learned = Learned {
                reading: p.reading,
                last_confirmed: p.last_confirmed,
                reset: None,
                counts: BTreeMap::new(),
            };
            if let Some((_, old)) = previous {
                if old.reading == learned.reading && old.total() <= p.confirmations {
                    learned.reset = old.reset;
                    learned.counts = old.counts;
                } else {
                    learned.reset = Some(stamp.clone());
                }
            }
            let delta = p.confirmations - learned.total();
            if delta > 0 {
                *learned.counts.entry(id.into()).or_default() += delta;
            }
            self.phrases.insert(p.text, (stamp, learned));
        }
        trim(&mut self.candidates, LIMIT);
        trim(&mut self.boundaries, LIMIT);
        trim(&mut self.phrases, PHRASE_LIMIT);

        let mut present = BTreeMap::new();
        for line in dictionary.trim_start_matches('\u{feff}').lines() {
            if let Some(key) = word_key(line)? {
                present.insert(key, line);
            }
        }
        for (key, entry) in &mut self.words {
            if entry.1.is_some() && !present.contains_key(key) {
                *entry = (tick(), None);
            }
        }
        for (key, line) in present {
            if !matches!(self.words.get(&key), Some((_, Some(_)))) {
                self.words.insert(key, (tick(), Some(line.into())));
            }
        }
        Ok(())
    }

    fn join(&mut self, mut remote: Self) {
        // Merge each origin by maximum, never by adding a peer's aggregate.
        for (key, (stamp, incoming)) in &mut remote.phrases {
            if let Some((local_stamp, local)) = self.phrases.get_mut(key)
                && local.reading == incoming.reading
                && local.reset == incoming.reset
            {
                let (winner, other) =
                    if *stamp > *local_stamp { (incoming, local) } else { (local, incoming) };
                for (id, count) in &other.counts {
                    let n = winner.counts.entry(id.clone()).or_default();
                    *n = (*n).max(*count);
                }
                winner.last_confirmed = winner.last_confirmed.max(other.last_confirmed);
            }
        }
        join(&mut self.candidates, remote.candidates);
        join(&mut self.boundaries, remote.boundaries);
        join(&mut self.phrases, remote.phrases);
        join(&mut self.words, remote.words);
        trim(&mut self.candidates, LIMIT);
        trim(&mut self.boundaries, LIMIT);
        trim(&mut self.phrases, PHRASE_LIMIT);
    }

    fn changes(&self, before: &Self) -> Rows {
        let mut changes = Rows::default();
        for (key, (_, text)) in suffix(&self.candidates, &before.candidates) {
            changes.candidates.push_back((key.clone(), text.clone()));
        }
        for (key, (_, split)) in suffix(&self.boundaries, &before.boundaries) {
            let (left, right) = key.split_once('\t').unwrap();
            changes.boundaries.push_back((left.into(), right.into(), *split));
        }
        for (text, (_, p)) in suffix(&self.phrases, &before.phrases) {
            changes.phrases.push_back(Phrase {
                reading: p.reading.clone(),
                text: text.clone(),
                confirmations: p.total(),
                last_confirmed: p.last_confirmed,
            });
        }
        changes
    }
}

// REPLACE promotes a row to newest. Replay only from the earliest change to
// leave unaffected preferences in place and keep prediction ordering identical.
fn suffix<'a, T: PartialEq>(
    entries: &'a Entries<T>,
    before: &'a Entries<T>,
) -> impl Iterator<Item = (&'a String, &'a (Stamp, T))> {
    ordered(entries)
        .into_iter()
        .skip_while(|(k, v)| before.get(*k) == Some(*v))
}

fn join<T>(local: &mut Entries<T>, remote: Entries<T>) {
    for (key, entry) in remote {
        if local.get(&key).is_none_or(|old| old.0 < entry.0) {
            local.insert(key, entry);
        }
    }
}

fn ordered<T>(entries: &Entries<T>) -> Vec<(&String, &(Stamp, T))> {
    let mut rows: Vec<_> = entries.iter().collect();
    rows.sort_by_key(|(_, (stamp, _))| stamp);
    rows
}

fn trim<T>(entries: &mut Entries<T>, limit: usize) {
    if entries.len() > limit {
        let keys: Vec<_> = ordered(entries)
            .into_iter()
            .take(entries.len() - limit)
            .map(|(k, _)| k.clone())
            .collect();
        for k in keys {
            entries.remove(&k);
        }
    }
}

// Use the parser's identity (including POS and kana normalization). A tombstone
// need not retain or redistribute the spelling of a deleted personal word.
fn word_key(line: &str) -> Result<Option<String>> {
    let Some((ruby, group)) = parse(line)?.into_iter().next() else {
        return Ok(None);
    };
    let identity = to_string(&(ruby, &group[0].word, group[0].lcid))?;
    Ok(Some(hash(identity.as_bytes()).to_hex().to_string()))
}

fn read_dictionary(path: &Path) -> Result<String> {
    match read_to_string(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

fn write_dictionary(path: &Path, original: &str, words: &Entries<Option<String>>) -> Result<()> {
    let mut output = String::new();
    let mut missing: BTreeMap<_, _> = words
        .iter()
        .filter_map(|(k, (_, line))| Some((k, line.as_ref()?)))
        .collect();
    let body = original.trim_start_matches('\u{feff}');
    output.push_str(&original[..original.len() - body.len()]);
    for line in body.split_inclusive('\n') {
        if let Some(k) = word_key(line.trim_end_matches(['\r', '\n']))? {
            if !matches!(words.get(&k), Some((_, Some(_)))) {
                continue;
            }
            missing.remove(&k);
        }
        output.push_str(line);
    }
    let newline = if body.contains("\r\n") { "\r\n" } else { "\n" };
    for line in missing.into_values() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push_str(newline);
        }
        output.push_str(line);
        output.push_str(newline);
    }
    if output != original {
        parse(&output)?;
        let parent = path.parent().unwrap();
        create_dir_all(parent)?;
        let mut temp = NamedTempFile::new_in(parent)?;
        temp.write_all(output.as_bytes())?;
        temp.as_file().sync_all()?;
        if read_dictionary(path)? != original {
            return Err(Error::other("IME dictionary changed during merge"));
        }
        temp.persist(path)?;
    }
    Ok(())
}
