//! Git inspection and explicit confirmation for a single saved manuscript.
//! The caller supplies the tab's path, never a path selected by the model.

mod manuscript;

pub use manuscript::{Error, Identity, Proposal, Requirement, Revision, history, inspect};
