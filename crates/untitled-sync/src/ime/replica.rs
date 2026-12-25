use std::{
    collections::BTreeMap,
    io::{Error, ErrorKind, Result},
};

use blake3::{Hash, hash};
use serde_json::to_string;

use super::{Changes, Entries, Learned, Limits, Phrase, Replica, Rows, Snapshot, Stamp, WordKey};

impl Replica {
    pub fn new(id: String) -> Self {
        Self {
            id,
            state: Snapshot {
                version: 1,
                candidates: Entries::new(),
                boundaries: Entries::new(),
                phrases: Entries::new(),
                words: Entries::new(),
            },
        }
    }

    /// Observe committed local edits, then join an optional validated snapshot.
    /// Discard this replica on error, just as for a failed local transaction.
    pub fn exchange(
        &mut self,
        now_micros: i64,
        limits: Limits,
        pending: Rows,
        dictionary: &str,
        key: WordKey,
        remote: Option<Snapshot>,
    ) -> Result<Option<Changes>> {
        let state = &mut self.state;
        observe(state, &self.id, now_micros, limits, pending, dictionary, key)?;
        let Some(remote) = remote else { return Ok(None) };
        let (rows, words_changed) = merge_snapshot(state, remote, limits);
        if !words_changed && rows.is_empty() {
            return Ok(None);
        }
        let dictionary = if words_changed { render(dictionary, &state.words, key)? } else { None };
        Ok(Some(Changes { rows, dictionary }))
    }
}

fn clock(state: &Snapshot) -> i64 {
    state
        .candidates
        .values()
        .map(|(s, _)| s.0)
        .chain(state.boundaries.values().map(|(s, _)| s.0))
        .chain(state.phrases.values().map(|(s, _)| s.0))
        .chain(state.words.values().map(|(s, _)| s.0))
        .max()
        .unwrap_or(0)
}

pub fn validate(state: &Snapshot, limits: Limits, word_key: WordKey) -> Result<()> {
    let invalid = || Error::new(ErrorKind::InvalidData, "Invalid IME snapshot");
    let bad_text = |s: &str| s.is_empty() || s.chars().any(char::is_control);
    if state.version != 1
        || clock(state) > i64::MAX / 2
        || state.candidates.len() > limits.preferences
        || state.boundaries.len() > limits.preferences
        || state.phrases.len() > limits.phrases
        || state.candidates.iter().any(|(r, (_, t))| bad_text(r) || bad_text(t))
        || state
            .boundaries
            .keys()
            .any(|k| k.split_once('\t').is_none_or(|(l, r)| bad_text(l) || bad_text(r)))
        || state.phrases.iter().any(|(text, (_, p))| {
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
    for (key, (_, line)) in &state.words {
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

fn observe(
    state: &mut Snapshot,
    id: &str,
    now_micros: i64,
    limits: Limits,
    pending: Rows,
    dictionary: &str,
    word_key: WordKey,
) -> Result<()> {
    let mut clock = clock(state).max(now_micros);
    let mut tick = || {
        clock += 1;
        (clock, id.to_owned())
    };
    for (reading, spelling) in pending.candidates {
        state.candidates.insert(reading, (tick(), spelling));
    }
    for (left, right, split) in pending.boundaries {
        state.boundaries.insert(format!("{left}\t{right}"), (tick(), split));
    }
    for p in pending.phrases {
        let stamp = tick();
        let previous = state.phrases.remove(&p.text);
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
        state.phrases.insert(p.text, (stamp, learned));
    }
    trim_learning(state, limits);

    let mut present = BTreeMap::new();
    for line in dictionary.trim_start_matches('\u{feff}').lines() {
        if let Some(key) = word_key(line)? {
            present.insert(key, line);
        }
    }
    for (key, entry) in &mut state.words {
        if entry.1.is_some() && !present.contains_key(key) {
            *entry = (tick(), None);
        }
    }
    for (key, line) in present {
        if !matches!(state.words.get(&key), Some((_, Some(_)))) {
            state.words.insert(key, (tick(), Some(line.into())));
        }
    }
    Ok(())
}

fn trim_learning(state: &mut Snapshot, limits: Limits) {
    trim(&mut state.candidates, limits.preferences);
    trim(&mut state.boundaries, limits.preferences);
    trim(&mut state.phrases, limits.phrases);
}

fn merge_snapshot(state: &mut Snapshot, remote: Snapshot, limits: Limits) -> (Rows, bool) {
    let Snapshot { candidates, boundaries, phrases, words, .. } = remote;
    let mut changes = Rows::default();
    for (key, (_, text)) in suffix(&mut state.candidates, candidates, limits.preferences, newer) {
        changes.candidates.push_back((key.clone(), text.clone()));
    }
    for (key, (_, split)) in suffix(&mut state.boundaries, boundaries, limits.preferences, newer) {
        let (left, right) = key.split_once('\t').unwrap();
        changes.boundaries.push_back((left.into(), right.into(), *split));
    }
    for (text, (_, p)) in suffix(&mut state.phrases, phrases, limits.phrases, merge_phrase) {
        changes.phrases.push_back(Phrase {
            reading: p.reading.clone(),
            text: text.clone(),
            confirmations: p.total(),
            last_confirmed: p.last_confirmed,
        });
    }
    let mut words_changed = false;
    for (word, entry) in words {
        if state.words.get(&word).is_none_or(|old| old.0 < entry.0) {
            state.words.insert(word, entry);
            words_changed = true;
        }
    }
    (changes, words_changed)
}

fn newer<T>(local: &mut (Stamp, T), incoming: (Stamp, T)) -> bool {
    if incoming.0 <= local.0 {
        return false;
    }
    *local = incoming;
    true
}

fn merge_phrase(local: &mut (Stamp, Learned), mut incoming: (Stamp, Learned)) -> bool {
    let mut changed = incoming.0 > local.0;
    if changed {
        std::mem::swap(local, &mut incoming);
    }
    let winner = &mut local.1;
    let other = incoming.1;
    if winner.reading == other.reading && winner.reset == other.reset {
        // Even an older stamp can contribute confirmations from another origin.
        for (id, count) in other.counts {
            let n = winner.counts.entry(id).or_default();
            changed |= count > *n;
            *n = (*n).max(count);
        }
        changed |= other.last_confirmed > winner.last_confirmed;
        winner.last_confirmed = winner.last_confirmed.max(other.last_confirmed);
    }
    changed
}

// REPLACE promotes a row to newest. Replay from the earliest change that
// survived trimming, in stamp order with the map key as the tie breaker.
fn suffix<T>(
    local: &mut Entries<T>,
    remote: Entries<T>,
    limit: usize,
    merge: impl Fn(&mut (Stamp, T), (Stamp, T)) -> bool,
) -> Vec<(&String, &(Stamp, T))> {
    let mut changed = Vec::new();
    for (key, entry) in remote {
        if let Some(old) = local.get_mut(&key) {
            if !merge(old, entry) {
                continue;
            }
        } else {
            local.insert(key.clone(), entry);
        }
        changed.push(key);
    }
    trim(local, limit);
    let first = changed
        .iter()
        .filter_map(|k| local.get(k).map(|(stamp, _)| (stamp, k)))
        .min();
    let Some(first) = first else { return Vec::new() };
    let mut rows: Vec<_> = local.iter().filter(|(k, (stamp, _))| (stamp, *k) >= first).collect();
    rows.sort_by_key(|(_, (stamp, _))| stamp);
    rows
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
pub fn word_key(ruby: &str, word: &str, lcid: usize) -> Result<String> {
    let identity = to_string(&(ruby, word, lcid))?;
    Ok(hash(identity.as_bytes()).to_hex().to_string())
}

fn render(
    original: &str,
    words: &Entries<Option<String>>,
    word_key: WordKey,
) -> Result<Option<String>> {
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
    Ok((output != original).then_some(output))
}
