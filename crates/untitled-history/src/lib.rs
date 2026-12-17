use std::{mem::swap, sync::Arc};

use helix_core::{Assoc, ChangeSet, Range, Rope, Selection};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;
use untitled_layout::{Cell, Layout};

mod origins;
use std::iter::from_fn;

pub use origins::{InputOrigin, Origins};

// The UI, IME and persisted drafts use UTF-8 byte offsets. Convert only at the core boundary.
#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spans {
    pub ranges: Vec<(usize, usize)>,
    pub primary: usize,
    #[serde(skip)]
    pub visual: Vec<Option<(u32, u32)>>,
}
impl Spans {
    pub fn bytes(&self) -> usize {
        size_of_val(self.ranges.as_slice()) + size_of_val(self.visual.as_slice())
    }
    pub fn cursors<'a>(&self, layout: &Layout<'a>) -> impl Iterator<Item = (Cell<'a>, bool)> {
        let fallback = self.ranges.is_empty().then_some(&(0, 0));
        self.ranges
            .iter()
            .chain(fallback)
            .enumerate()
            .map(move |(index, &(anchor, head))| {
                let at = if anchor < head {
                    layout.text[..head].grapheme_indices(true).next_back().unwrap().0
                } else {
                    head
                };
                (layout.at(at), index == self.primary)
            })
    }
    pub fn capture(doc: &Rope, sel: &Selection) -> Self {
        Self {
            ranges: sel
                .iter()
                .map(|r| (doc.char_to_byte(r.anchor), doc.char_to_byte(r.head)))
                .collect(),
            primary: sel.primary_index(),
            visual: sel.iter().map(|r| r.old_visual_position).collect(),
        }
    }
    pub fn valid(&self, text: &str) -> bool {
        (self.ranges.is_empty() || self.primary < self.ranges.len())
            && self
                .ranges
                .iter()
                .all(|&(a, h)| text.is_char_boundary(a) && text.is_char_boundary(h))
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Edit {
    at: usize,
    removed: String,
    inserted: String,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HistoryDirection {
    Undo,
    Redo,
}

impl Edit {
    // Older journals stored the entire destination text for each step.
    fn between(old: &str, new: &str) -> Self {
        let at = old
            .chars()
            .zip(new.chars())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum();
        let suffix: usize = old[at..]
            .chars()
            .rev()
            .zip(new[at..].chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum();
        Self {
            at,
            removed: old[at..old.len() - suffix].into(),
            inserted: new[at..new.len() - suffix].into(),
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Revision {
    #[serde(skip)]
    pub ids: (i64, i64), // (this revision, parent), with 0 for the root
    #[serde(skip)]
    pub timestamps: (i64, i64), // first and last content edits, in Unix milliseconds
    #[serde(skip)]
    edit_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>, // read only during legacy migration
    #[serde(default)]
    edits: Arc<Vec<Edit>>,
    pub spans: Spans,
    pub next: Spans,
    #[serde(skip)]
    pub origins: Arc<Origins>,
    #[serde(skip)]
    pub next_origins: Arc<Origins>,
}
impl Revision {
    pub fn new(ids: (i64, i64), now: i64, spans: Spans, origins: Arc<Origins>) -> Self {
        Self {
            ids,
            timestamps: (now, now),
            edit_bytes: 0,
            text: None,
            edits: Default::default(),
            spans,
            next: Default::default(),
            origins,
            next_origins: Default::default(),
        }
    }

    pub fn record(&mut self, at: usize, removed: &str, inserted: &str) {
        let edits = Arc::make_mut(&mut self.edits);
        self.edit_bytes += removed.len() + inserted.len();
        if removed.is_empty()
            && let Some(last) = edits.last_mut()
            && last.at + last.inserted.len() == at
        {
            last.inserted.push_str(inserted);
        } else {
            self.edit_bytes += size_of::<Edit>();
            edits.push(Edit {
                at,
                removed: removed.into(),
                inserted: inserted.into(),
            });
        }
    }

    pub fn last_edit_pos(&self, doc: &Rope) -> Option<usize> {
        if let [edit] = self.edits.as_slice() {
            return Some(doc.byte_to_char(edit.at + edit.inserted.len()));
        }
        // Journal offsets refer to successive texts. Compose the group's changes
        // before comparing them with the primary selection in the pre-edit text.
        let mut before = doc.clone();
        let mut undo = ChangeSet::new(doc.slice(..));
        for (at, old, new) in self.ordered(HistoryDirection::Undo) {
            let from = before.byte_to_char(at);
            let to = before.byte_to_char(at + old.len());
            let removed = (!new.is_empty()).then(|| new.into());
            let step = ChangeSet::from_change(&before, (from, to, removed));
            step.apply(&mut before);
            undo = undo.compose(step);
        }
        let changes = undo.invert(doc);
        let (a, h) = self.spans.ranges.get(self.spans.primary).copied().unwrap_or_default();
        let primary = Range::new(before.byte_to_char(a), before.byte_to_char(h));
        let (_, to, _) = changes
            .changes_iter()
            .find(|&(from, to, _)| Range::new(from, to).overlaps(&primary))
            .or_else(|| changes.changes_iter().next())?;
        Some(changes.map_pos(to, Assoc::After))
    }

    pub fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.edit_bytes
            + self.spans.bytes()
            + self.next.bytes()
            + self.origins.bytes()
            + self.next_origins.bytes()
    }
    pub fn ordered(
        &self,
        direction: HistoryDirection,
    ) -> impl Iterator<Item = (usize, &str, &str)> {
        let mut edits = self.edits.iter();
        from_fn(move || match direction {
            HistoryDirection::Undo => edits
                .next_back()
                .map(|e| (e.at, e.inserted.as_str(), e.removed.as_str())),
            HistoryDirection::Redo => {
                edits.next().map(|e| (e.at, e.removed.as_str(), e.inserted.as_str()))
            }
        })
    }
    pub fn valid_stack(stack: &mut [Self], current: &str, direction: HistoryDirection) -> bool {
        stack.is_empty() || Self::replay(stack, current.to_owned(), direction).is_some()
    }

    /// Validate and upgrade each revision, returning the text at the other end of the stack.
    pub fn replay(
        stack: &mut [Self],
        mut text: String,
        direction: HistoryDirection,
    ) -> Option<String> {
        for revision in stack.iter_mut().rev() {
            if let Some(target) = revision.text.take() {
                let edit = if direction == HistoryDirection::Undo {
                    Edit::between(&target, &text)
                } else {
                    swap(&mut revision.spans, &mut revision.next);
                    Edit::between(&text, &target)
                };
                revision.edits = Arc::new(vec![edit]);
            }
            let (from, to) = if direction == HistoryDirection::Undo {
                (&revision.next, &revision.spans)
            } else {
                (&revision.spans, &revision.next)
            };
            if !from.valid(&text) {
                return None;
            }
            for (at, old, new) in revision.ordered(direction) {
                text.get(at..)?.strip_prefix(old)?;
                text.replace_range(at..at + old.len(), new);
            }
            if !to.valid(&text) {
                return None;
            }
            revision.edit_bytes = revision
                .edits
                .iter()
                .map(|e| size_of::<Edit>() + e.removed.len() + e.inserted.len())
                .sum();
        }
        Some(text)
    }
}
