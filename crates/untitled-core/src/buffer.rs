use alloc::{
    rc::{Rc, Weak},
    string::String,
    sync::Arc,
    vec::Vec,
};
use core::{cell::RefCell, ops};

use helix_core::{
    Assoc, Range, Rope, Selection, Transaction,
    graphemes::{ensure_grapheme_boundary_next, next_grapheme_boundary},
};
use smallvec::SmallVec;
use unicode_segmentation::UnicodeSegmentation;
use untitled_layout::{Cell, Layout};
use untitled_text::{ByteEdit, ResolvedRange, Utf16Range};
use uuid::Uuid;

mod document;
mod headings;
mod revisions;
mod selection;
mod syntax;
pub use document::{Buffer, DocumentId, TextVersion};
pub use headings::Heading;
pub use revisions::{RevisionCommit, Revisions};
pub use syntax::Markdown;
use untitled_history::{HistoryDirection, InputOrigin, Revision, Spans};

pub type TrackedRanges = RefCell<Vec<Option<ops::Range<usize>>>>;

// Edits are sorted in original coordinates; tracked ranges can overlap in any order.
fn map_tracked_ranges(ranges: &mut [Option<ops::Range<usize>>], edits: &[ByteEdit]) {
    for slot in ranges {
        let Some(range) = slot else { continue };
        let edit = if let [edit] = edits {
            edit
        } else {
            // The last relevant edit includes the cumulative shift from all earlier edits.
            let i =
                edits.partition_point(|e| e.old.start < range.end || e.old.start == range.start);
            let Some(edit) = edits[..i].last() else { continue };
            edit
        };
        if edit.old.start == range.start && edit.old.start == range.end {
            *slot = None;
        } else if edit.old.end <= range.start {
            range.start = range.start - edit.old.end + edit.new_end;
            range.end = range.end - edit.old.end + edit.new_end;
        } else if edit.old.start < range.end {
            *slot = None;
        }
    }
}

#[derive(Copy, Clone, PartialEq)]
pub enum SelectionForm {
    Ranges,
    Carets,
}
pub enum UndoStep {
    New(Uuid, Option<Spans>),
    Continue,
}
#[derive(Copy, Clone, PartialEq)]
pub enum Placement {
    Transaction,
    CellSelection,
    EndOfEdit,
}
impl Buffer {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn has_crlf(&self) -> bool {
        *self.has_crlf.get_or_init(|| self.text.contains("\r\n"))
    }

    pub fn shared_text(&self) -> &Arc<String> {
        &self.text
    }

    pub fn markdown(&mut self) -> (&str, &mut Markdown) {
        (&self.text, &mut self.markdown)
    }

    pub fn snapshot(&self) -> Arc<String> {
        self.text.clone()
    }

    pub fn document_id(&self) -> &DocumentId {
        &self.document_id
    }

    pub fn text_version(&self) -> &TextVersion {
        &self.text_version
    }

    pub fn head(&self) -> usize {
        self.head
    }

    pub fn utf16_range(&self, bytes: ops::Range<usize>) -> Utf16Range {
        let doc = self.document();
        let units = |at| doc.char_to_utf16_cu(doc.byte_to_char(at));
        let start = units(bytes.start);
        Utf16Range(start..if bytes.is_empty() { start } else { units(bytes.end) })
    }

    /// Platform input rounds a split surrogate pair up to the next character.
    pub fn resolve_utf16(&self, Utf16Range(range): Utf16Range) -> ResolvedRange {
        let doc = self.document();
        let boundary = |offset: usize| {
            let units = offset.min(doc.len_utf16_cu());
            let index = doc.utf16_cu_to_char(units);
            let split = usize::from(doc.char_to_utf16_cu(index) < units);
            (doc.char_to_byte(index + split), units + split)
        };
        let (start, a) = boundary(range.start);
        let (end, b) = if range.is_empty() { (start, a) } else { boundary(range.end) };
        ResolvedRange { bytes: start..end, actual: Utf16Range(a..b) }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn cursors<'a>(&self, layout: &Layout<'a>) -> impl Iterator<Item = (Cell<'a>, bool)> {
        let spans = &self.spans;
        let fallback = spans.ranges.is_empty().then_some(&(0, 0));
        spans
            .ranges
            .iter()
            .chain(fallback)
            .enumerate()
            .map(move |(index, &(anchor, head))| {
                let at = if anchor < head {
                    layout.text[..head].grapheme_indices(true).next_back().unwrap().0
                } else {
                    head
                };
                (layout.at(at), index == spans.primary)
            })
    }

    pub fn configure_layout(&mut self, wide: &'static [(char, char)], indent: usize) {
        let index = self.index.get_mut();
        index.set_wide_glyphs(wide);
        index.set_wrap_indent(indent);
    }

    pub fn gutter(&self, cols: usize) -> usize {
        self.index.borrow().gutter(&self.text, cols)
    }

    pub fn layout(&self, cols: usize) -> Layout<'_> {
        self.index.borrow_mut().layout(&self.text, cols)
    }

    pub fn input_origin(&self, at: usize) -> Option<InputOrigin> {
        self.origins.at(at)
    }

    /// Share of non-whitespace characters whose origin is known in this session.
    pub fn typed_percent(&self) -> Option<usize> {
        self.origins.typed_percent(&self.text)
    }
    /// Track a set of byte ranges until its owner drops the returned handle.
    /// Edits outside a range shift it; edits inside it (or at an empty range) invalidate it
    /// permanently.
    pub fn track_ranges(&mut self, ranges: Vec<Option<ops::Range<usize>>>) -> Rc<TrackedRanges> {
        let ranges = Rc::new(RefCell::new(ranges));
        self.tracked_ranges.retain(|r| r.strong_count() > 0);
        self.tracked_ranges.push(Rc::downgrade(&ranges));
        ranges
    }

    pub fn finish_undo_group(&mut self) {
        if let Some(revision) = self.undo.back_mut() {
            if let Some(journal) = &mut self.revisions {
                journal.invalidate_checkpoint();
            }
            self.history_bytes -= revision.next.bytes();
            revision.next = self.spans.clone();
            self.history_bytes += revision.next.bytes();
            self.trim_history();
        }
    }
    pub fn trim_history(&mut self) {
        while self.history_bytes > 16 * 1024 * 1024 && self.undo.len() + self.redo.len() > 1 {
            // On restore both stacks may be populated: discard the farthest step.
            let stack =
                if self.undo.len() >= self.redo.len() { &mut self.undo } else { &mut self.redo };
            let entry = stack.pop_front().unwrap();
            self.history_bytes -= entry.bytes();
            if let Some(journal) = &mut self.revisions {
                journal.retain(entry);
            }
        }
    }
    pub fn document(&self) -> Rope {
        self.rope.get_or_init(|| Rope::from_str(&self.text)).clone()
    }
    pub fn selection(&self, doc: &Rope) -> Selection {
        let t = doc.slice(..);
        if self.spans.ranges.is_empty() {
            return Selection::single(0, next_grapheme_boundary(t, 0));
        }
        Selection::new(
            self.spans
                .ranges
                .iter()
                .enumerate()
                .map(|(i, &(a, h))| {
                    let mut r = Range::new(doc.byte_to_char(a), doc.byte_to_char(h));
                    r.old_visual_position = self.spans.visual.get(i).copied().flatten();
                    r
                })
                .collect(),
            self.spans.primary,
        )
    }
    pub fn set_selection(&mut self, doc: &Rope, sel: Selection) {
        self.store_selection(doc, &sel.ensure_invariants(doc.slice(..)));
    }
    pub fn store_selection(&mut self, doc: &Rope, sel: &Selection) {
        if self.markdown.expansions.last().is_some_and(|last| last != sel) {
            self.markdown.expansions.clear();
        }
        let r = sel.primary();
        self.head = doc.char_to_byte(r.cursor(doc.slice(..)));
        self.spans = Spans::capture(doc, sel);
    }
    pub fn normalize(&mut self) {
        let doc = self.document();
        let sel = self.selection(&doc);
        self.set_selection(&doc, sel);
    }
    pub fn highlight(&self, at: usize) -> Option<bool> {
        self.highlight_with_carets(at, true)
    }
    pub fn primary_range(&self) -> ops::Range<usize> {
        let &(a, h) = self
            .spans
            .ranges
            .get(self.spans.primary)
            .unwrap_or(&(self.head, self.head));
        a.min(h)..a.max(h)
    }
    pub fn has_selected_text(&self) -> bool {
        self.spans.ranges.iter().any(|(anchor, head)| anchor != head)
    }
    pub fn highlight_with_carets(&self, at: usize, carets: bool) -> Option<bool> {
        if self.spans.ranges.is_empty() {
            return (carets && at == self.head).then_some(true);
        }
        let ranges = &self.spans.ranges;
        let i = ranges.partition_point(|&(a, h)| a.min(h) <= at).checked_sub(1)?;
        let (a, h) = ranges[i];
        (at < a.max(h) || carets && a == h && at == h).then_some(i == self.spans.primary)
    }
    pub fn published(&self) -> bool {
        self.revisions
            .as_ref()
            .is_some_and(|j| j.published.get() == j.current)
    }
    pub fn place_selection(&mut self, doc: &Rope, sel: Selection, form: SelectionForm) {
        match form {
            SelectionForm::Ranges => self.set_selection(doc, sel),
            SelectionForm::Carets => self.store_selection(doc, &sel),
        }
    }
    pub fn apply(
        &mut self,
        mut doc: Rope,
        sel: Selection,
        tx: &Transaction,
        placement: Placement,
        form: SelectionForm,
        (undo, origin, now): (UndoStep, Option<InputOrigin>, i64),
    ) {
        if tx.changes().is_empty() {
            if let Some(after) = tx.selection() {
                self.place_selection(&doc, after.clone(), form);
            }
            return;
        }
        let now = self.revisions.as_ref().map(|_| now);
        match undo {
            UndoStep::New(uuid, before) => self.undo.push_back(Revision::new(
                self.revisions.as_mut().map_or((0, 0), Revisions::advance),
                uuid,
                now.unwrap_or_default(),
                before.unwrap_or_else(|| Spans::capture(&doc, &self.selection(&doc))),
                self.origins.clone(),
            )),
            UndoStep::Continue => self.history_bytes -= self.undo.back().unwrap().bytes(),
        }
        assert!(tx.apply(&mut doc));
        let t = doc.slice(..);
        let after = if placement == Placement::EndOfEdit {
            sel.transform(|r| {
                Range::point(ensure_grapheme_boundary_next(
                    t,
                    tx.changes().map_pos(r.to(), Assoc::After),
                ))
            })
        } else if let Some(selection) = tx.selection() {
            if form == SelectionForm::Carets && placement != Placement::CellSelection {
                selection
                    .clone()
                    .transform(|r| Range::point(ensure_grapheme_boundary_next(t, r.head)))
            } else {
                selection.clone()
            }
        } else {
            sel.map(tx.changes())
        };
        self.place_selection(&doc, after, form);
        let original = self.document();
        self.undo.back_mut().unwrap().next = self.spans.clone();
        let mut changes = tx.changes_iter().peekable();
        let mut rebuilt = None;
        let mut ranges = SmallVec::<[ByteEdit; 1]>::new();
        let (mut prev, mut out) = (0, 0);
        while let Some((start, end, insert)) = changes.next() {
            let (start, end) = (original.char_to_byte(start), original.char_to_byte(end));
            let inserted = insert.as_deref().unwrap_or("");
            let at = out + (start - prev);
            let revision = self.undo.back_mut().unwrap();
            revision.record(at, &self.text[start..end], inserted);
            out = at + inserted.len();
            ranges.push(ByteEdit { old: start..end, new_end: out });
            if rebuilt.is_none()
                && changes.peek().is_none()
                && let Some(text) = Arc::get_mut(&mut self.text)
            {
                if doc.len_bytes() > text.capacity() {
                    text.reserve_exact(doc.len_bytes() - text.len() + 256);
                }
                text.replace_range(start..end, inserted);
            } else {
                let text = rebuilt.get_or_insert_with(|| String::with_capacity(doc.len_bytes()));
                text.push_str(&self.text[prev..start]);
                text.push_str(inserted);
            }
            prev = end;
        }
        if let Some(mut text) = rebuilt {
            text.push_str(&self.text[prev..]);
            self.text = text.into();
        }
        for tracked in self.tracked_ranges.iter().filter_map(Weak::upgrade) {
            map_tracked_ranges(&mut tracked.borrow_mut(), &ranges);
        }
        self.origins = self.origins.edited(&ranges, original.len_bytes(), origin);
        self.index.get_mut().update(&self.text, &ranges);
        self.markdown.edit(&original, &doc, &ranges);
        self.has_crlf.take();
        self.text_version = Default::default();
        self.rope = doc.into();
        let revision = self.undo.back_mut().unwrap();
        if let Some(now) = now {
            revision.timestamps.1 = now;
        }
        revision.next_origins = self.origins.clone();
        self.history_bytes += revision.bytes();
        for discarded in self.redo.drain(..) {
            self.history_bytes -= discarded.bytes();
            if let Some(journal) = &mut self.revisions {
                journal.retain(discarded);
            }
        }
        self.trim_history();
        self.refresh_dirty();
    }
    fn refresh_dirty(&mut self) {
        self.dirty = self.text.as_str() != self.baseline.as_deref().map_or("", String::as_str);
        if !self.dirty
            && let Some(baseline) = &self.baseline
        {
            self.text.clone_from(baseline);
        }
    }
    pub fn history(&mut self, direction: HistoryDirection) -> bool {
        let (source, destination) = match direction {
            HistoryDirection::Undo => (&mut self.undo, &mut self.redo),
            HistoryDirection::Redo => (&mut self.redo, &mut self.undo),
        };
        let Some(entry) = source.pop_back() else { return false };
        let (id, spans, origins) = match direction {
            HistoryDirection::Undo => (entry.ids.1, &entry.spans, &entry.origins),
            HistoryDirection::Redo => (entry.ids.0, &entry.next, &entry.next_origins),
        };
        if let Some(journal) = &mut self.revisions {
            journal.current = id;
        }
        let text = Arc::make_mut(&mut self.text);
        for (at, old, new) in entry.ordered(direction) {
            let end = at + old.len();
            let edits = [ByteEdit { old: at..end, new_end: at + new.len() }];
            for tracked in self.tracked_ranges.iter().filter_map(Weak::upgrade) {
                map_tracked_ranges(&mut tracked.borrow_mut(), &edits);
            }
            text.replace_range(at..end, new);
            self.index.get_mut().update(text, &edits);
        }
        self.rope.take();
        self.markdown = Default::default();
        self.has_crlf.take();
        self.text_version = Default::default();
        self.spans = spans.clone();
        self.origins = origins.clone();
        destination.push_back(entry);
        self.normalize();
        self.refresh_dirty();
        true
    }
}

#[test]
fn edits_use_supplied_revision_metadata_without_a_session() {
    let mut b = Buffer {
        revisions: Some(Revisions::default()),
        ..Default::default()
    };
    let id = Uuid::from_u128(0x01900000_0000_7000_8000_000000000001);
    let doc = b.document();
    let tx = Transaction::change(&doc, [(0, 0, Some("夏🍉".into()))].into_iter());
    b.apply(
        doc,
        Selection::point(0),
        &tx,
        Placement::EndOfEdit,
        SelectionForm::Carets,
        (UndoStep::New(id, None), Some(InputOrigin::Typed), 123),
    );
    assert_eq!(b.text(), "夏🍉");
    assert_eq!(b.head(), 7);
    assert_eq!(b.undo[0].uuid, id);
    assert_eq!(b.undo[0].timestamps, (123, 123));
    assert!(b.history(HistoryDirection::Undo));
    assert_eq!(b.text(), "");
    assert!(b.history(HistoryDirection::Redo));
    assert_eq!(b.text(), "夏🍉");
}
