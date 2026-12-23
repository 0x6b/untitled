//! Session checkpoints and persistent revision history.

pub mod chat;
pub mod ime;
mod schema;
mod session;
pub mod suggestions;

#[cfg(feature = "inspection")]
pub use session::inspection;
pub use session::{
    Checkpoint, Document, Graph, HistoryRow, SavedBlob, bound_document, checkpoint, document,
    device_identity, documents, has_binding, history_rows, invalid_graph, load, move_binding,
    revision_id, revision_uuid, revisions, save, save_device_identity,
};
