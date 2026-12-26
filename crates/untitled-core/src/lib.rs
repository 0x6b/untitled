//! In-memory document editing. Callers supply revision identities and timestamps.

mod buffer;

pub use buffer::{
    Buffer, DocumentId, Heading, Markdown, Placement, RevisionCommit, Revisions, SelectionForm,
    TextVersion, TrackedRanges, UndoStep,
};
pub use untitled_history::{HistoryDirection, InputOrigin, Spans};
