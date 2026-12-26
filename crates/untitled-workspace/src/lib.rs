//! Workspace MCP routing for local calls and authenticated peer streams.
//! Peer calls use one stream per call. Never replay writes on reconnect.

mod approval;
mod client;
mod ed;
mod local;
mod protocol;
mod requests;
mod responses;
mod review;
mod server;
#[cfg(test)]
mod tests;
mod transport;

pub use approval::CommitReview;
pub use client::{Outbound, Reply, arguments, client};
pub use ed::{
    AssistantReply, EdFileReview, EdPartialReview, EdReply, EdRow, EdSkill, EdSuggestion, EdUpdate,
};
pub use local::{TurnTools, local_assistant, local_document, local_ed, local_read};
pub use requests::{
    ClientOs, Commit, CommitDecision, CommitStatus, CreateFile, Draft as DraftBase, Ed, EdClient,
    EdRequest, EdSettings, File, Files, History, LocalHistory, LocalSave, MoveFile, PasteImage, Project,
    Read as ReadRequest, Request, Review, Revision, Save, Scratch, Search, Versions,
};
pub use responses::{
    CommitReceipt, ExplorerMetadata, ExplorerTree, Listing, Moved, ProjectText, RemoteHit,
    RemotePage, RepositoryReply, Text, VersionPage, VersionRow,
};
pub use review::ReviewBatch;
pub use rmcp::model::{ElicitationAction, JsonObject as Arguments};
pub use server::{Event, Output, Requests, request, server};
pub use untitled_sync::{HistoryPage, PageOperation};
