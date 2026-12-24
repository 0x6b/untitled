//! Logical IME entries shared by the transport and the input engine.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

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
