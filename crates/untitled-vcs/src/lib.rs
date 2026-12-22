//! Read-only worktree markers and explicit confirmation for a single saved manuscript.
//! The editor supplies paths, never the model.

mod git;
mod jj;
mod manuscript;
mod markers;
mod provider;

pub use manuscript::{Error, Identity, Proposal, Requirement, Revision, history, inspect};
pub use markers::{Baseline, Status, markers};
