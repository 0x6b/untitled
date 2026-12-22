//! Read-only markers and explicit confirmation for a Git file or a jj change.
//! The editor supplies paths, never the model.

mod git;
mod jj;
mod jj_commit;
mod manuscript;
mod markers;
mod provider;

pub use jj_commit::JjProposal;
pub use manuscript::{
    Error, Identity, Proposal, Requirement, Review, Revision, history, inspect, review,
};
pub use markers::{Baseline, Status, markers};
