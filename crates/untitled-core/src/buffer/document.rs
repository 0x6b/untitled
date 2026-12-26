use alloc::{
    collections::VecDeque,
    rc::{Rc, Weak},
    string::String,
    sync::Arc,
    vec::Vec,
};
use core::{
    cell::{OnceCell, RefCell},
    hash::{Hash, Hasher},
    mem::take,
    ops::Range,
};

use helix_core::Rope;
use serde::{Deserialize, Serialize};
use unicode_segmentation::GraphemeCursor;
use untitled_history::{HistoryDirection, Origins, Revision, Spans};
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
    pub(super) rope: OnceCell<Rope>,
    #[serde(skip)]
    pub(super) has_crlf: OnceCell<bool>,
    #[serde(skip)]
    pub(super) markdown: Markdown,
    #[serde(skip)]
    pub(super) document_id: DocumentId,
    #[serde(skip)]
    pub(super) text_version: TextVersion,
    #[serde(skip)]
    pub(super) tracked_ranges: Vec<Weak<TrackedRanges>>,
    #[serde(skip)]
    pub(super) origins: Arc<Origins>,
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
    pub(super) text: Arc<String>,
    pub head: usize,
    pub dirty: bool,
}

impl Buffer {
    pub fn new(text: Arc<String>) -> Self {
        Self { text, ..Self::default() }
    }

    pub fn from_baseline(baseline: Option<Arc<String>>) -> Self {
        Self {
            text: baseline.clone().unwrap_or_default(),
            baseline,
            ..Self::default()
        }
    }

    pub fn with_revisions(revisions: Revisions) -> Self {
        Self { revisions: Some(revisions), ..Self::default() }
    }

    /// Restore omitted checkpoint text before materializing any derived state.
    pub fn restore_text(&mut self, text: Arc<String>) {
        assert!(self.rope.get().is_none() && self.tracked_ranges.is_empty());
        self.text = text;
        self.has_crlf.take();
        self.markdown = Markdown::default();
        self.index = RefCell::default();
        self.text_version = TextVersion::default();
    }

    pub fn has_document_cache(&self) -> bool {
        self.rope.get().is_some()
    }

    /// Only editing state crosses threads. Each copy builds its own syntax and layout caches.
    pub fn worker_copy(&self) -> impl FnOnce() -> Self + Send + 'static + use<> {
        let revisions = self.revisions.clone();
        let text = self.snapshot();
        let baseline = self.baseline.clone();
        let undo = self.undo.clone();
        let redo = self.redo.clone();
        let history_bytes = self.history_bytes;
        let origins = self.origins.clone();
        let spans = self.spans.clone();
        let head = self.head;
        let dirty = self.dirty;
        move || Self {
            revisions,
            text,
            baseline,
            undo,
            redo,
            history_bytes,
            origins,
            spans,
            head,
            dirty,
            ..Self::default()
        }
    }

    /// A finished worker can give up its branch, including the entire undo stack.
    pub fn into_worker_result(self) -> impl FnOnce() -> Self + Send + 'static {
        move || Self {
            revisions: self.revisions,
            text: self.text,
            baseline: self.baseline,
            undo: self.undo,
            redo: self.redo,
            history_bytes: self.history_bytes,
            origins: self.origins,
            spans: self.spans,
            head: self.head,
            dirty: self.dirty,
            ..Self::default()
        }
    }

    pub fn live_ranges(&self) -> impl Iterator<Item = Rc<TrackedRanges>> + '_ {
        self.tracked_ranges.iter().filter_map(Weak::upgrade)
    }

    pub fn discard_ranges(&mut self) {
        for ranges in self.live_ranges() {
            ranges.borrow_mut().fill(None);
        }
        self.tracked_ranges.clear();
    }

    pub fn adopt_worker_copy(&mut self, mut next: Self, mapped: Vec<Vec<Option<Range<usize>>>>) {
        next.document_id = self.document_id.clone();
        next.tracked_ranges = take(&mut self.tracked_ranges);
        for (handle, ranges) in next.live_ranges().zip(mapped) {
            *handle.borrow_mut() = ranges;
        }
        *self = next;
    }
}
impl Buffer {
    pub fn validate_history(&mut self) -> bool {
        let text = &self.text;
        let head = self.head;
        let valid = text.is_char_boundary(head)
            && GraphemeCursor::new(head, text.len(), true).is_boundary(text, 0) == Ok(true)
            && self.spans.valid(&self.text)
            && Revision::valid_stack(
                self.undo.make_contiguous(),
                &self.text,
                HistoryDirection::Undo,
            )
            && Revision::valid_stack(
                self.redo.make_contiguous(),
                &self.text,
                HistoryDirection::Redo,
            );
        if valid {
            // Deserialization does not preserve Arc sharing between clean snapshots.
            if !self.dirty && self.baseline.as_ref() == Some(self.shared_text()) {
                self.baseline = Some(self.snapshot());
            }
            self.history_bytes = self.undo.iter().chain(&self.redo).map(Revision::bytes).sum();
            self.trim_history();
        }
        valid
    }
}
