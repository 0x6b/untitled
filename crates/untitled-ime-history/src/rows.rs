use alloc::{collections::VecDeque, string::String};

pub const LIMIT: usize = 512;
pub const PHRASE_LIMIT: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Phrase {
    pub reading: String,
    pub text: String,
    pub confirmations: i64,
    pub last_confirmed: i64,
}

/// Oldest first, so a batch can be replayed in insertion order.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Rows {
    pub candidates: VecDeque<(String, String)>,
    pub boundaries: VecDeque<(String, String, bool)>,
    pub phrases: VecDeque<Phrase>,
}

impl Rows {
    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty() && self.boundaries.is_empty() && self.phrases.is_empty()
    }
}
