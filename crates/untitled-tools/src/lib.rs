//! Capture a turn on the editor thread, dispatch tools on its snapshot, and
//! return actions to the editor thread for validation against the live session.

mod history;
mod lines;
mod tools;
mod turn;

pub use tools::Tool;
pub use turn::{Action, ChangeSet, Document, ProposedEdit, Receipt, Target, ToolResult};
