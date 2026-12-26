#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod origins;
mod revision;

pub use origins::{InputOrigin, Origins};
pub use revision::{HistoryDirection, Revision, Spans};
