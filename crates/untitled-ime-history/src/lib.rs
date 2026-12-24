//! Logical learning shared by conversion, storage and replication.
#![forbid(unsafe_code)]

mod rows;

pub use rows::{LIMIT, PHRASE_LIMIT, Phrase, Rows};
