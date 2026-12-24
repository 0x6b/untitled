use std::{ops::Range, path::PathBuf, sync::Arc};

use imara_diff::{Algorithm, Diff, InternedInput};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug, PartialEq)]
pub struct ChangeSet {
    pub reason: String,
    pub edits: Vec<(Range<usize>, String)>,
}

#[derive(Clone)]
pub struct ProjectEdits<C = ChangeSet> {
    pub path: PathBuf,
    pub text: Arc<String>,
    pub changes: Vec<C>,
}

#[derive(Clone)]
pub struct GraphemeRange(pub(super) Range<usize>);

pub struct Graphemes(Vec<usize>);

impl Graphemes {
    pub fn new(text: &str) -> Self {
        Self(
            text.grapheme_indices(true)
                .map(|(at, _)| at)
                .chain([text.len()])
                .collect(),
        )
    }

    pub fn exact(&self, range: Range<usize>) -> Option<GraphemeRange> {
        let valid = range.start <= range.end
            && self.0.binary_search(&range.start).is_ok()
            && self.0.binary_search(&range.end).is_ok();
        valid.then_some(GraphemeRange(range))
    }

    // A point diagnostic, even at EOF, should mark a visible grapheme if possible.
    pub fn covering(&self, range: Range<usize>) -> GraphemeRange {
        let boundaries = &self.0;
        let start = boundaries
            .partition_point(|&at| at <= range.start)
            .saturating_sub(1)
            .min(boundaries.len().saturating_sub(2));
        let end = boundaries
            .partition_point(|&at| at < range.end)
            .max(start + 1)
            .min(boundaries.len() - 1);
        GraphemeRange(boundaries[start]..boundaries[end])
    }
}

pub struct Finding {
    pub range: GraphemeRange,
    pub reason: String,
    pub fix: Option<(GraphemeRange, String)>,
}

/// A change set marks each edit. A diagnostic can mark a different range or have no edit.
pub struct Proposal {
    pub(super) change: ChangeSet,
    pub(super) marker: Option<GraphemeRange>,
}

impl From<ChangeSet> for Proposal {
    fn from(change: ChangeSet) -> Self {
        Self { change, marker: None }
    }
}

impl From<Finding> for Proposal {
    fn from(finding: Finding) -> Self {
        let edits = finding
            .fix
            .into_iter()
            .map(|(range, after)| (range.0, after))
            .collect();
        Self {
            change: ChangeSet { reason: finding.reason, edits },
            marker: Some(finding.range),
        }
    }
}

impl Proposal {
    pub(super) fn start(&self) -> usize {
        self.marker
            .as_ref()
            .map_or_else(|| self.change.edits[0].0.start, |r| r.0.start)
    }
}

pub fn changes(before: &str, after: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let mut input = InternedInput::default();
    input.update_before(before.graphemes(true));
    input.update_after(after.graphemes(true));
    let diff = Diff::compute(Algorithm::Myers, &input);
    let spans = |text: &str, changed: &dyn Fn(u32) -> bool| {
        text.grapheme_indices(true)
            .enumerate()
            .filter_map(|(i, (at, g))| changed(i as u32).then_some(at..at + g.len()))
            .collect()
    };
    (spans(before, &|i| diff.is_removed(i)), spans(after, &|i| diff.is_added(i)))
}
