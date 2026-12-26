//! Track proposed edits and diagnostic markers as a document changes.
mod model;
mod session;
#[cfg(test)]
mod tests;

pub use model::{
    ChangeSet, Finding, GraphemeRange, Graphemes, ProjectEdits, Proposal, Utf16Endpoints, changes,
};
pub use session::{Decision, Fix, Preview, Review, Status};
