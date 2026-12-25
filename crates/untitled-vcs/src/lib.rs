//! Read-only markers and explicit confirmation for a Git file or a jj change.
//! The editor supplies paths, never the model.

mod git;
mod history;
mod jj;
mod jj_commit;
mod manuscript;
mod markers;
mod provider;
#[cfg(feature = "test-support")]
pub mod test_support;

pub use history::{FileVersion, file_history, project_history, read_parent, read_version};
pub use jj_commit::JjProposal;
pub use manuscript::{
    Error, Identity, Proposal, Requirement, Review, Revision, history, inspect, review,
};
pub use markers::{Baseline, Status, markers};
