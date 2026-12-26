use alloc::{sync::Arc, vec::Vec};
use core::ops::Range;

use once_cell::sync::OnceCell;
use untitled_text::ByteEdit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOrigin {
    Typed,
    Paste,
    Review,
}

/// One immutable snapshot per text version, shared with Undo and Redo.
#[derive(Default)]
pub struct Origins {
    ranges: Vec<(Range<usize>, InputOrigin)>,
    percent: OnceCell<Option<usize>>,
}

impl Origins {
    pub(super) fn bytes(&self) -> usize {
        size_of_val(self.ranges.as_slice())
    }

    pub fn at(&self, at: usize) -> Option<InputOrigin> {
        self.ranges
            .get(self.ranges.partition_point(|(r, _)| r.end <= at))
            .filter(|(r, _)| r.contains(&at))
            .map(|(_, origin)| *origin)
    }

    pub fn typed_percent(&self, text: &str) -> Option<usize> {
        *self.percent.get_or_init(|| {
            let (mut typed, mut total) = (0, 0);
            for (range, origin) in &self.ranges {
                let count = text[range.clone()].chars().filter(|c| !c.is_whitespace()).count();
                total += count;
                if *origin == InputOrigin::Typed {
                    typed += count;
                }
            }
            (total > 0).then(|| (typed * 100 + total / 2) / total)
        })
    }

    fn push(&mut self, range: Range<usize>, origin: InputOrigin) {
        if range.is_empty() {
            return;
        }
        if let Some((last, previous)) = self.ranges.last_mut()
            && last.end == range.start
            && *previous == origin
        {
            last.end = range.end;
        } else {
            self.ranges.push((range, origin));
        }
    }

    /// Walk the unchanged portions of the old text and the ordered edits together.
    pub fn edited(
        self: &Arc<Self>,
        edits: &[ByteEdit],
        old_len: usize,
        origin: Option<InputOrigin>,
    ) -> Arc<Self> {
        if self.ranges.is_empty() && origin.is_none() {
            return self.clone();
        }
        let mut ranges = self.ranges.iter().peekable();
        let mut copy = |out: &mut Self, old: Range<usize>, dest: usize| {
            while let Some((range, source)) = ranges.peek() {
                if range.start >= old.end {
                    break;
                }
                if range.end > old.start {
                    let start = range.start.max(old.start) - old.start;
                    let end = range.end.min(old.end) - old.start;
                    out.push(dest + start..dest + end, *source);
                }
                if range.end > old.end {
                    break;
                }
                ranges.next();
            }
        };
        let mut updated = Self::default();
        let (mut old, mut new) = (0, 0);
        for edit in edits {
            copy(&mut updated, old..edit.old.start, new);
            if let Some(source) = origin {
                let start = new + (edit.old.start - old);
                updated.push(start..edit.new_end, source);
            }
            old = edit.old.end;
            new = edit.new_end;
        }
        copy(&mut updated, old..old_len, new);
        Arc::new(updated)
    }
}

#[test]
fn batch_offsets_and_whitespace_counts_belong_to_each_snapshot() {
    use InputOrigin::{Paste, Typed};

    let initial =
        Arc::new(Origins::default()).edited(&[ByteEdit { old: 0..0, new_end: 4 }], 0, Some(Paste));
    let edits = [ByteEdit { old: 0..1, new_end: 3 }, ByteEdit { old: 2..3, new_end: 8 }];
    let mixed = initial.edited(&edits, 4, Some(Typed));
    let text = "猫b 犬d";
    assert_eq!(
        text.char_indices()
            .map(|(i, _)| mixed.at(i).unwrap())
            .collect::<Vec<_>>(),
        [Typed, Paste, Typed, Typed, Paste]
    );
    assert_eq!(mixed.typed_percent(text), Some(50));

    // Replacing 猫 with a full-width space preserves the intervals, but changes the ratio.
    let blank = mixed.edited(&[ByteEdit { old: 0..3, new_end: 3 }], text.len(), Some(Typed));
    assert_eq!(blank.typed_percent("　b 犬d"), Some(33));
    assert_eq!(mixed.typed_percent(text), Some(50));
    let deleted = mixed.edited(&[ByteEdit { old: 3..5, new_end: 3 }], text.len(), None);
    assert_eq!(deleted.at(3), Some(Typed));
    assert_eq!(deleted.at(6), Some(Paste));
    assert_eq!(deleted.typed_percent("猫犬d"), Some(67));
}
