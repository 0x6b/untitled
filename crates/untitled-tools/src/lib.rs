//! Capture a turn on the editor thread, dispatch tools on its snapshot, and
//! return actions to the editor thread for validation against the live session.

mod history;
mod lines;
mod project;
mod tools;
mod turn;

pub use project::{ProjectEdits, project_markdown, valid_project_file};
pub use tools::{AgentItem, CloseAgent, SpawnAgent, Tool, WaitAgent, agent_tools, tools};
pub use turn::javascript::worker;
pub use turn::{Action, ChangeSet, Document, ProposedEdit, Receipt, Target, ToolResult};
