//! Immutable history transfer and revision graph reconciliation, independent
//! of the editor, storage backend and authenticated transport.
mod history;
pub mod ime;
mod replica;
pub mod settings;
mod wire;

pub use history::{
    HistoryPage, PAGE_BYTES, Page, PageOperation, PageReply, Pages, Snapshot, Transfer, Upload,
};
pub use replica::{History, Joined, path_to};
pub use wire::{Document, Drafts, HistoryAck, ScratchReply};
