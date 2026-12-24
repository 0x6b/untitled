//! Logical IME entries shared by the transport and the input engine.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use untitled_ime_history::{Phrase, Rows};

mod replica;
#[cfg(test)]
mod tests;

use std::io::Result;

pub use replica::{validate, word_key};

/// Persist locally; only the snapshot travels between peers.
#[derive(Serialize, Deserialize)]
pub struct Replica {
    id: String,
    pub state: Snapshot,
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub preferences: usize,
    pub phrases: usize,
}

pub struct Changes {
    pub rows: Rows,
    pub dictionary: Option<String>,
}

/// Return a normalized word key, None for a comment or blank, or a parse error.
pub type WordKey = fn(&str) -> Result<Option<String>>;

// A hybrid clock keeps local edits newer than everything already observed.
// Concurrent edits use capture time, then replica id, not delivery order.
pub type Stamp = (i64, String);
pub type Entries<T> = BTreeMap<String, (Stamp, T)>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Snapshot {
    pub version: u8,
    pub candidates: Entries<String>,
    pub boundaries: Entries<bool>,
    pub phrases: Entries<Learned>,
    pub words: Entries<Option<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Learned {
    pub reading: String,
    pub last_confirmed: i64,
    // A corrected reading starts a new set of counters, even if later reverted.
    pub reset: Option<Stamp>,
    pub counts: BTreeMap<String, i64>,
}

impl Learned {
    pub fn total(&self) -> i64 {
        self.counts.values().copied().fold(0, i64::saturating_add)
    }
}
