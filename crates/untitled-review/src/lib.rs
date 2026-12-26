//! Track proposed edits and diagnostic markers as a document changes.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod model;
mod session;
#[cfg(test)]
mod tests;

pub use model::{ChangeSet, Finding, GraphemeRange, Graphemes, Proposal, Utf16Endpoints, changes};
pub use session::{Decision, Fix, Preview, Review, Status};
