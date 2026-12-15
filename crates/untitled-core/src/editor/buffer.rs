use std::{cell::RefCell, ops, rc::Rc, sync::Arc};

use helix_core::{
    Assoc, Range, Rope, Selection, Transaction,
    graphemes::{ensure_grapheme_boundary_next, next_grapheme_boundary},
};

use super::{Buffer, HistoryDirection, InputOrigin, Revision, Spans};
use untitled_layout::ByteEdit;

pub type TrackedRanges = RefCell<Vec<Option<ops::Range<usize>>>>;

// Edits are expressed in the coordinates immediately before each replacement.
fn map_tracked_ranges(ranges: &mut [Option<ops::Range<usize>>], at: usize, old: usize, new: usize) {
    let end = at + old;
    for slot in ranges {
        let Some(range) = slot else { continue };
        if at == range.start && at == range.end {
            *slot = None;
        } else if end <= range.start {
            range.start = range.start - old + new;
            range.end = range.end - old + new;
        } else if at < range.end {
            *slot = None;
        }
    }
}

#[derive(Copy, Clone, PartialEq)]
pub(super) enum SelectionForm {
    Ranges,
    Carets,
}
pub(super) enum UndoStep {
    New(Option<Spans>),
    Continue,
}
#[derive(Copy, Clone, PartialEq)]
pub(super) enum Placement {
    Transaction,
    CellSelection,
    EndOfEdit,
}
impl Buffer {
    pub fn input_origin(&self, at: usize) -> Option<InputOrigin> {
        self.origins
            .get(self.origins.partition_point(|(r, _)| r.end <= at))
            .filter(|(r, _)| r.contains(&at))
            .map(|(_, origin)| *origin)
    }

    /// Share of non-whitespace characters whose origin is known in this session.
    pub fn typed_percent(&self) -> Option<usize> {
        let (mut typed, mut total) = (0, 0);
        for (range, origin) in self.origins.iter() {
            let count = self.text[range.clone()]
                .chars()
                .filter(|c| !c.is_whitespace())
                .count();
            total += count;
            if *origin == InputOrigin::Typed {
                typed += count;
            }
        }
        (total > 0).then(|| (typed * 100 + total / 2) / total)
    }

    fn edit_origins(&mut self, at: usize, old: usize, new: usize, origin: Option<InputOrigin>) {
        if self.origins.is_empty() && origin.is_none() {
            return;
        }
        let end = at + old;
        let mut updated: Vec<(ops::Range<usize>, InputOrigin)> = Vec::new();
        let mut push = |r: ops::Range<usize>, source| {
            if r.is_empty() {
                return;
            }
            if let Some((last, previous)) = updated.last_mut()
                && last.end == r.start
                && *previous == source
            {
                last.end = r.end;
            } else {
                updated.push((r, source));
            }
        };
        for (r, source) in self.origins.iter().take_while(|(r, _)| r.start < at) {
            push(r.start..r.end.min(at), *source);
        }
        if let Some(origin) = origin {
            push(at..at + new, origin);
        }
        for (r, source) in self.origins.iter().skip_while(|(r, _)| r.end <= end) {
            push(r.start.max(end) - old + new..r.end - old + new, *source);
        }
        if *self.origins != updated {
            self.origins = Arc::new(updated);
        }
    }
    /// Track a set of byte ranges until its owner drops the returned handle or replaces it.
    /// Edits outside a range shift it; edits inside it (or at an empty range) invalidate it
    /// permanently.
    pub fn track_ranges(&mut self, ranges: Vec<Option<ops::Range<usize>>>) -> Rc<TrackedRanges> {
        let ranges = Rc::new(RefCell::new(ranges));
        self.tracked_ranges = Rc::downgrade(&ranges);
        ranges
    }

    pub(super) fn finish_undo_group(&mut self) {
        if let Some(revision) = self.undo.back_mut() {
            self.history_bytes -= revision.next.bytes();
            revision.next = self.spans.clone();
            self.history_bytes += revision.next.bytes();
            self.trim_history();
        }
    }
    pub(in crate::editor) fn trim_history(&mut self) {
        while self.history_bytes > 16 * 1024 * 1024 && self.undo.len() + self.redo.len() > 1 {
            // On restore both stacks may be populated: discard the farthest step.
            let stack =
                if self.undo.len() >= self.redo.len() { &mut self.undo } else { &mut self.redo };
            let entry = stack.pop_front().unwrap();
            self.history_bytes -= entry.bytes();
            if let Some(journal) = &mut self.journal {
                journal.retain(entry);
            }
        }
    }
    pub(super) fn document(&self) -> Rope {
        self.rope.get_or_init(|| Rope::from_str(&self.text)).clone()
    }
    pub(super) fn selection(&self, doc: &Rope) -> Selection {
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
    pub(super) fn set_selection(&mut self, doc: &Rope, sel: Selection) {
        self.store_selection(doc, &sel.ensure_invariants(doc.slice(..)));
    }
    pub(super) fn store_selection(&mut self, doc: &Rope, sel: &Selection) {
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
    pub(super) fn apply(
        &mut self,
        mut doc: Rope,
        sel: Selection,
        tx: &Transaction,
        placement: Placement,
        form: SelectionForm,
        (undo, origin): (UndoStep, Option<InputOrigin>),
    ) {
        let store: fn(&mut Self, &Rope, Selection) = match form {
            SelectionForm::Ranges => Self::set_selection,
            SelectionForm::Carets => |buf, doc, sel| buf.store_selection(doc, &sel),
        };
        if tx.changes().is_empty() {
            if let Some(after) = tx.selection() {
                store(self, &doc, after.clone());
            }
            return;
        }
        let now = self.journal.as_ref().map(|_| jiff::Timestamp::now().as_millisecond());
        match undo {
            UndoStep::New(before) => self.undo.push_back(Revision::new(
                self.journal.as_mut().map_or((0, 0), |journal| journal.advance()),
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
        store(self, &doc, after);
        let original = self.document();
        self.undo.back_mut().unwrap().next = self.spans.clone();
        let mut changes = tx.changes_iter().peekable();
        let mut rebuilt = None;
        let mut ranges = Vec::new();
        let tracked = self.tracked_ranges.upgrade();
        let mut tracked = tracked.as_ref().map(|ranges| ranges.borrow_mut());
        let (mut prev, mut out) = (0, 0);
        while let Some((start, end, insert)) = changes.next() {
            let (start, end) = (original.char_to_byte(start), original.char_to_byte(end));
            let inserted = insert.as_deref().unwrap_or("");
            let at = out + (start - prev);
            if let Some(ranges) = &mut tracked {
                map_tracked_ranges(ranges, at, end - start, inserted.len());
            }
            self.edit_origins(at, end - start, inserted.len(), origin);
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
        self.index.update(&self.text, &ranges);
        self.markdown.edit(&original, &doc, &ranges);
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
            if let Some(journal) = &mut self.journal {
                journal.retain(discarded);
            }
        }
        self.trim_history();
        self.dirty = self.text.as_str() != self.baseline.as_deref().map_or("", String::as_str);
    }
    pub(super) fn history(&mut self, direction: HistoryDirection) -> bool {
        let (source, destination) = match direction {
            HistoryDirection::Undo => (&mut self.undo, &mut self.redo),
            HistoryDirection::Redo => (&mut self.redo, &mut self.undo),
        };
        let Some(entry) = source.pop_back() else { return false };
        let (id, spans, origins) = match direction {
            HistoryDirection::Undo => (entry.ids.1, &entry.spans, &entry.origins),
            HistoryDirection::Redo => (entry.ids.0, &entry.next, &entry.next_origins),
        };
        if let Some(journal) = &mut self.journal {
            journal.current = id;
        }
        let text = Arc::make_mut(&mut self.text);
        let tracked = self.tracked_ranges.upgrade();
        let mut tracked = tracked.as_ref().map(|ranges| ranges.borrow_mut());
        for (at, old, new) in entry.ordered(direction) {
            let end = at + old.len();
            if let Some(ranges) = &mut tracked {
                map_tracked_ranges(ranges, at, old.len(), new.len());
            }
            text.replace_range(at..end, new);
            self.index.update(text, &[ByteEdit { old: at..end, new_end: at + new.len() }]);
        }
        self.rope.take();
        self.markdown = Default::default();
        self.text_version = Default::default();
        self.spans = spans.clone();
        self.origins = origins.clone();
        destination.push_back(entry);
        self.normalize();
        self.dirty = self.text.as_str() != self.baseline.as_deref().map_or("", String::as_str);
        true
    }
}
