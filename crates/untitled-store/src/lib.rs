//! Session checkpoints and persistent revision history.

pub mod chat;
pub mod ime;
mod schema;
mod session;
pub mod suggestions;

#[cfg(feature = "inspection")]
pub use session::inspection;
pub use session::{
    Checkpoint, Document, Graph, bound_document, checkpoint, document, documents, has_binding,
    invalid_graph, load, move_binding, revisions, save,
};
