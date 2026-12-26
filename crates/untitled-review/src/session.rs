mod decisions;

use alloc::{
    borrow::ToOwned,
    rc::Rc,
    string::String,
    sync::{Arc, Weak},
    vec,
    vec::Vec,
};
use core::ops::Range;

pub use decisions::Decision;
use untitled_core::{Buffer, DocumentId, TrackedRanges};

use crate::model::{ChangeSet, Finding, Proposal};

struct Item {
    history_index: usize,
    reason: String,
    markers: Range<usize>,
    fixes: Vec<Fix>,
    accepted: Option<bool>,
}

pub struct Fix {
    range: usize,
    pub before: String,
    pub after: String,
}

pub enum Status {
    Running,
    Changed,
    Failed(String),
    Ready,
}

pub struct Preview<'a> {
    pub status: &'a Status,
    pub active: Option<usize>,
    pub total: usize,
    pub reason: Option<&'a str>,
    pub fixes: &'a [Fix],
}

pub struct Review<T = (), B = ()> {
    token: Arc<()>,
    pub context: Option<T>,
    pub batch: Option<B>,
    document: DocumentId,
    ranges: Rc<TrackedRanges>,
    pub visible: bool,
    items: Vec<Item>,
    active: Option<usize>,
    status: Status,
}

impl<T, B> Review<T, B> {
    pub fn start(buffer: &mut Buffer) -> Self {
        Self {
            token: Arc::new(()),
            context: None,
            batch: None,
            document: buffer.document_id().clone(),
            ranges: buffer.track_ranges(vec![Some(0..buffer.text().len())]),
            visible: true,
            items: Vec::new(),
            active: None,
            status: Status::Running,
        }
    }

    /// Match worker completions and cached findings without sending the document across threads.
    pub fn token(&self) -> Weak<()> {
        Arc::downgrade(&self.token)
    }

    pub fn finish(
        &mut self,
        buffer: &mut Buffer,
        text: &str,
        result: Result<Vec<Finding>, String>,
    ) {
        let scope = self.ranges.borrow_mut().pop().flatten();
        let findings = match result {
            Ok(findings) => findings,
            Err(message) => {
                self.status = Status::Failed(message);
                return;
            }
        };
        if scope.is_none() || buffer.text() != text {
            self.status = Status::Changed;
            return;
        }
        let changes = findings.into_iter().map(Proposal::from).enumerate().collect();
        let ready = Self::indexed_proposal(buffer, changes, None);
        self.items = ready.items;
        self.ranges = ready.ranges;
        self.status = Status::Ready;
    }

    pub fn owns(&self, buffer: &Buffer) -> bool {
        &self.document == buffer.document_id()
    }

    pub fn busy(&self) -> bool {
        // Before finish, even an invalidated scope still has a worker in flight.
        let ranges = self.ranges.borrow();
        matches!(self.status, Status::Running)
            || (0..self.items.len()).any(|i| self.pending(&ranges, i))
    }

    pub fn proposal(buffer: &mut Buffer, changes: Vec<ChangeSet>, context: T) -> Self {
        let mut review = Self::from_proposals(
            buffer,
            changes.into_iter().map(Proposal::from).enumerate(),
            Some(context),
        );
        review.select_pending();
        review
    }

    /// Keep the original indices when displaying proposals in document order.
    pub fn indexed_proposal(
        buffer: &mut Buffer,
        mut changes: Vec<(usize, Proposal)>,
        context: Option<T>,
    ) -> Self {
        changes.sort_by_key(|(_, proposal)| proposal.start());
        Self::from_proposals(buffer, changes, context)
    }

    fn from_proposals(
        buffer: &mut Buffer,
        changes: impl IntoIterator<Item = (usize, Proposal)>,
        context: Option<T>,
    ) -> Self {
        let mut ranges = Vec::new();
        let items = changes
            .into_iter()
            .map(|(history_index, Proposal { change, marker })| {
                let start = ranges.len();
                let diagnostic = marker.is_some();
                if let Some(marker) = marker {
                    ranges.push(Some(marker.0));
                }
                let fixes = change
                    .edits
                    .into_iter()
                    .filter_map(|(range, after)| {
                        let before = &buffer.text()[range.clone()];
                        if diagnostic && before == after {
                            return None;
                        }
                        ranges.push(Some(range));
                        Some(Fix {
                            range: ranges.len() - 1,
                            before: before.to_owned(),
                            after,
                        })
                    })
                    .collect();
                Item {
                    history_index,
                    reason: change.reason,
                    markers: start..if diagnostic { start + 1 } else { ranges.len() },
                    fixes,
                    accepted: None,
                }
            })
            .collect();
        Self {
            token: Arc::new(()),
            document: buffer.document_id().clone(),
            ranges: buffer.track_ranges(ranges),
            visible: true,
            active: None,
            items,
            context,
            batch: None,
            status: Status::Ready,
        }
    }

    pub fn items(&self) -> impl Iterator<Item = (&[Fix], Option<bool>)> {
        self.items.iter().map(|item| (item.fixes.as_slice(), item.accepted))
    }

    /// Original IDs survive sorting, linked edits and changes in document offsets.
    pub fn pending_items(&self) -> impl Iterator<Item = (usize, bool)> + '_ {
        let ranges = self.ranges.borrow();
        self.items.iter().enumerate().filter_map(move |(i, item)| {
            self.pending(&ranges, i)
                .then_some((item.history_index, !item.fixes.is_empty()))
        })
    }

    pub fn active_id(&self) -> Option<usize> {
        self.active_marker()?;
        Some(self.items[self.active?].history_index)
    }

    fn pending(&self, ranges: &[Option<Range<usize>>], i: usize) -> bool {
        let item = &self.items[i];
        item.accepted.is_none()
            && ranges[item.markers.clone()].iter().all(Option::is_some)
            && item.fixes.iter().all(|fix| ranges[fix.range].is_some())
    }

    pub fn marks(&self) -> Vec<(Range<usize>, bool)> {
        let ranges = self.ranges.borrow();
        let mut marks = Vec::new();
        for (i, item) in self.items.iter().enumerate() {
            if self.pending(&ranges, i) {
                marks.extend(
                    ranges[item.markers.clone()]
                        .iter()
                        .flatten()
                        .map(|r| (r.clone(), self.active == Some(i))),
                );
            }
        }
        // A set can straddle another set's markers.
        marks.sort_by_key(|(r, _)| r.start);
        marks
    }

    /// Query source bytes in nondecreasing order, including repeated IME positions.
    pub fn mark_at(&self) -> impl FnMut(usize) -> Option<bool> {
        let mut marks = self.marks().into_iter().peekable();
        let mut end = 0;
        let mut active_end = 0;
        move |byte| {
            // Starts are sorted, but nested findings can end in either order.
            while let Some((range, active)) = marks.next_if(|(r, _)| r.start <= byte) {
                let mark_end = range.end + usize::from(range.is_empty());
                end = end.max(mark_end);
                if active {
                    active_end = mark_end;
                }
            }
            (byte < end).then_some(byte < active_end)
        }
    }

    pub fn pending_count(&self) -> usize {
        let ranges = self.ranges.borrow();
        (0..self.items.len()).filter(|&i| self.pending(&ranges, i)).count()
    }

    pub fn preview(&self) -> Preview<'_> {
        let ranges = self.ranges.borrow();
        let item = self
            .active
            .filter(|&i| self.pending(&ranges, i))
            .map(|i| &self.items[i]);
        Preview {
            status: &self.status,
            active: self.active,
            total: self.items.len(),
            reason: item.map(|item| item.reason.as_str()),
            fixes: item.map_or(&[], |item| &item.fixes),
        }
    }
}
