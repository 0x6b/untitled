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

struct Endpoint {
    offset: usize,
    floor: usize,
    ceil: usize,
    point: Range<usize>,
}

pub struct Utf16Endpoints(Vec<Endpoint>);

impl Utf16Endpoints {
    fn get(&self, offset: usize) -> Option<&Endpoint> {
        let index = self.0.binary_search_by_key(&offset, |p| p.offset).ok()?;
        Some(&self.0[index])
    }

    pub fn exact(&self, [start, end]: [usize; 2]) -> Option<GraphemeRange> {
        let start = self.get(start)?;
        let end = self.get(end)?;
        (start.offset <= end.offset && start.floor == start.ceil && end.floor == end.ceil)
            .then_some(GraphemeRange(start.floor..end.ceil))
    }

    pub fn covering(&self, [start, end]: [usize; 2]) -> Option<GraphemeRange> {
        if start > end {
            return None;
        }
        let first = self.get(start)?;
        if start == end {
            return Some(GraphemeRange(first.point.clone()));
        }
        Some(GraphemeRange(first.floor..self.get(end)?.ceil))
    }
}

impl Graphemes {
    /// Resolve only requested UTF-16 offsets. Inside a grapheme (including inside a
    /// surrogate pair), the two neighboring boundaries differ, so edits are rejected.
    pub fn utf16(text: &str, mut offsets: Vec<usize>) -> Utf16Endpoints {
        offsets.sort_unstable();
        offsets.dedup();
        let mut points = Vec::with_capacity(offsets.len());
        let mut offsets = offsets.into_iter().peekable();
        let mut units = 0;
        let mut last = 0;
        for (byte, g) in text.grapheme_indices(true) {
            if offsets.peek().is_none() {
                break;
            }
            let next = units + g.encode_utf16().count();
            let end = byte + g.len();
            while let Some(offset) = offsets.next_if(|&offset| offset < next) {
                points.push(Endpoint {
                    offset,
                    floor: byte,
                    ceil: if offset == units { byte } else { end },
                    point: byte..end,
                });
            }
            last = byte;
            units = next;
        }
        if offsets.peek() == Some(&units) {
            let end = text.len();
            points.push(Endpoint {
                offset: units,
                floor: end,
                ceil: end,
                point: last..end,
            });
        }
        Utf16Endpoints(points)
    }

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
