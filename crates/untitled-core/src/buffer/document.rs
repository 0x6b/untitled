use std::{
    cell::{OnceCell, RefCell},
    collections::VecDeque,
    hash::{Hash, Hasher},
    rc::{Rc, Weak},
    sync::Arc,
};

use helix_core::Rope;
use serde::{Deserialize, Serialize};
use untitled_history::{Origins, Revision, Spans};
use untitled_layout::RowIndex;

use super::{Markdown, Revisions, TrackedRanges};

// Keep the allocation alive as long as any cache still holds its identity.
#[derive(Clone, Default, Eq)]
struct Identity(Rc<()>);

impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Hash for Identity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Rc::as_ptr(&self.0).hash(state);
    }
}

/// Identity of a live buffer, independent of its path and SQLite journal.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct DocumentId(Identity);

#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct TextVersion(Identity);

#[derive(Default, Serialize, Deserialize)]
pub struct Buffer {
    #[serde(skip)]
    pub rope: OnceCell<Rope>,
    #[serde(skip)]
    pub has_crlf: OnceCell<bool>,
    #[serde(skip)]
    pub markdown: Markdown,
    #[serde(skip)]
    pub document_id: DocumentId,
    #[serde(skip)]
    pub text_version: TextVersion,
    #[serde(skip)]
    pub tracked_ranges: Vec<Weak<TrackedRanges>>,
    #[serde(skip)]
    pub origins: Arc<Origins>,
    #[serde(skip)]
    pub index: RefCell<RowIndex>,
    pub baseline: Option<Arc<String>>,
    pub undo: VecDeque<Revision>,
    pub redo: VecDeque<Revision>,
    #[serde(skip)]
    pub revisions: Option<Revisions>,
    #[serde(skip)]
    pub history_bytes: usize,
    pub spans: Spans,
    pub text: Arc<String>,
    pub head: usize,
    pub dirty: bool,
}
