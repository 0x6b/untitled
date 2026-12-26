use alloc::vec::Vec;
use core::ops::Range;

use untitled_core::DocumentId;

use super::Review;

pub struct Decision {
    pub item: usize,
    pub accepted: bool,
}

impl<T, B> Review<T, B> {
    pub fn follow_cursor(&mut self, byte: usize) -> Option<usize> {
        let ranges = self.ranges.borrow();
        let contains = |i| {
            self.pending(&ranges, i)
                && ranges[self.items[i].markers.clone()]
                    .iter()
                    .flatten()
                    .any(|r| r.contains(&byte) || (r.is_empty() && r.start == byte))
        };
        // Keep the current finding when multiple markers cover this byte.
        let i = self
            .active
            .filter(|&i| contains(i))
            .or_else(|| (0..self.items.len()).find(|&i| contains(i)))?;
        self.active = Some(i);
        Some(i)
    }

    pub fn step(&mut self, forward: bool, mut select: impl FnMut(Range<usize>)) {
        self.visible = true;
        if !self.step_within(forward, false, &mut select)
            && !self.step_within(forward, true, select)
        {
            self.active = None;
        }
    }

    /// Stop at the document boundary so a project review can try the next file before wrapping.
    pub fn step_within(
        &mut self,
        forward: bool,
        from_edge: bool,
        select: impl FnOnce(Range<usize>),
    ) -> bool {
        let ranges = self.ranges.borrow();
        let len = self.items.len();
        let active = self.active.filter(|_| !from_edge);
        let next = if forward {
            (active.map_or(0, |i| i + 1)..len).find(|&i| self.pending(&ranges, i))
        } else {
            (0..active.unwrap_or(len)).rfind(|&i| self.pending(&ranges, i))
        };
        let Some(i) = next else { return false };
        self.visible = true;
        self.active = Some(i);
        let at = ranges[self.items[i].markers.start].as_ref().unwrap().start;
        drop(ranges);
        select(at..at);
        true
    }

    /// An edit can invalidate the selected finding without moving the caret to another one.
    pub fn select_pending(&mut self) {
        let ranges = self.ranges.borrow();
        if self.active.is_none_or(|i| !self.pending(&ranges, i)) {
            self.active = (0..self.items.len()).find(|&i| self.pending(&ranges, i));
        }
    }

    /// Lint can mark a smaller range than its fix, or have no fix at all.
    pub fn active_marker(&self) -> Option<Range<usize>> {
        let ranges = self.ranges.borrow();
        let i = self.active.filter(|&i| self.visible && self.pending(&ranges, i))?;
        ranges[self.items[i].markers.start].clone()
    }

    pub fn proposed_edits(&self) -> Option<Vec<(Range<usize>, &str)>> {
        self.active_marker()?;
        let ranges = self.ranges.borrow();
        self.items[self.active?]
            .fixes
            .iter()
            .map(|fix| Some((ranges[fix.range].clone()?, fix.after.as_str())))
            .collect()
    }

    /// Record acceptance only if the caller validates and applies all replacements together.
    pub fn decide(
        &mut self,
        document: &DocumentId,
        head: usize,
        accept: bool,
        apply: impl FnOnce(&[(Range<usize>, &str, &str)]) -> bool,
    ) -> Option<Decision> {
        if !self.visible || &self.document != document {
            return None;
        }
        let i = self.follow_cursor(head)?;
        if accept {
            if self.items[i].fixes.is_empty() {
                return None;
            }
            let ranges = self.ranges.borrow();
            let edits: Vec<_> = self.items[i]
                .fixes
                .iter()
                .map(|fix| {
                    (ranges[fix.range].clone().unwrap(), fix.before.as_str(), fix.after.as_str())
                })
                .collect();
            drop(ranges);
            if !apply(&edits) {
                return None;
            }
        }
        self.items[i].accepted = Some(accept);
        Some(Decision {
            item: self.items[i].history_index,
            accepted: accept,
        })
    }
}
