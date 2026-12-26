//! Logical learning shared by conversion, storage and replication.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod rows;

pub use rows::{LIMIT, PHRASE_LIMIT, Phrase, Rows};
