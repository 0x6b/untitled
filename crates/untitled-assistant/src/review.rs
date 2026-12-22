use std::{
    ops::Range,
    rc::Rc,
    sync::{Arc, Weak},
};

use imara_diff::{Algorithm, Diff, InternedInput};
use unicode_segmentation::UnicodeSegmentation;
use untitled_core::editor::{Buffer, DocumentId, Editor, TrackedRanges};
use untitled_store::chat::{Decision, Edit, ReviewItem};
pub use untitled_tools::ChangeSet;

#[derive(Clone, Copy)]
pub enum Source {
    Ed,
    Textlint,
}

#[derive(Clone)]
pub struct GraphemeRange(Range<usize>);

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

/// Ed marks each edit. A diagnostic can mark a different range or have no edit.
pub struct Proposal {
    change: ChangeSet,
    marker: Option<GraphemeRange>,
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
    fn start(&self) -> usize {
        self.marker
            .as_ref()
            .map_or_else(|| self.change.edits[0].0.start, |r| r.0.start)
    }
}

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
    pub source: Source,
    pub status: &'a Status,
    pub active: Option<usize>,
    pub total: usize,
    pub reason: Option<&'a str>,
    pub fixes: &'a [Fix],
}

pub struct Review {
    token: Arc<()>,
    ed_message: Option<(i64, usize)>,
    document: DocumentId,
    ranges: Rc<TrackedRanges>,
    pub visible: bool,
    items: Vec<Item>,
    active: Option<usize>,
    status: Status,
}

impl Review {
    pub fn start_lint(buffer: &mut Buffer) -> Self {
        Self {
            token: Arc::new(()),
            ed_message: None,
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

    pub fn message(&self) -> Option<(i64, usize)> {
        self.ed_message
    }

    pub fn belongs_to(&self, thread: i64) -> bool {
        self.ed_message.is_some_and(|(owner, _)| owner == thread)
    }

    pub(crate) fn pending_for(&self, thread: i64) -> bool {
        self.belongs_to(thread) && self.busy()
    }

    pub fn busy(&self) -> bool {
        // Before finish, even an invalidated scope still has a worker in flight.
        let ranges = self.ranges.borrow();
        matches!(self.status, Status::Running)
            || (0..self.items.len()).any(|i| self.pending(&ranges, i))
    }

    pub fn proposal(buffer: &mut Buffer, changes: Vec<ChangeSet>, message: (i64, usize)) -> Self {
        Self::from_proposals(
            buffer,
            changes.into_iter().map(Proposal::from).enumerate(),
            Some(message),
        )
    }

    /// Project proposals are displayed in document order, not message history order.
    pub fn indexed_proposal(
        buffer: &mut Buffer,
        mut changes: Vec<(usize, Proposal)>,
        message: Option<(i64, usize)>,
    ) -> Self {
        changes.sort_by_key(|(_, proposal)| proposal.start());
        Self::from_proposals(buffer, changes, message)
    }

    fn from_proposals(
        buffer: &mut Buffer,
        changes: impl IntoIterator<Item = (usize, Proposal)>,
        message: Option<(i64, usize)>,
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
            ed_message: message,
            document: buffer.document_id().clone(),
            ranges: buffer.track_ranges(ranges),
            visible: true,
            items,
            active: message.map(|_| 0),
            status: Status::Ready,
        }
    }

    pub fn snapshot(&self) -> Vec<ReviewItem> {
        self.items
            .iter()
            .map(|item| ReviewItem {
                path: None,
                edits: item
                    .fixes
                    .iter()
                    .map(|fix| Edit {
                        original: fix.before.clone(),
                        replacement: fix.after.clone(),
                    })
                    .collect(),
                accepted: item.accepted,
            })
            .collect()
    }

    fn pending(&self, ranges: &[Option<Range<usize>>], i: usize) -> bool {
        let item = &self.items[i];
        item.accepted.is_none()
            && ranges[item.markers.clone()].iter().all(Option::is_some)
            && item.fixes.iter().all(|fix| ranges[fix.range].is_some())
    }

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

    pub fn step(&mut self, editor: &mut Editor, forward: bool) {
        self.visible = true;
        if !self.step_within(editor, forward, false) && !self.step_within(editor, forward, true) {
            self.active = None;
        }
    }

    /// Stop at the document boundary so a project review can try the next file before wrapping.
    pub fn step_within(&mut self, editor: &mut Editor, forward: bool, from_edge: bool) -> bool {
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
        editor.set_external_selection(at..at);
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

    pub fn decide(&mut self, editor: &mut Editor, accept: bool) -> Option<Decision> {
        if !self.visible || !self.owns(&editor.buffer) {
            return None;
        }
        let i = self.follow_cursor(editor.buffer.head())?;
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
            if !editor.apply_review_edits(&edits) {
                return None;
            }
        }
        self.items[i].accepted = Some(accept);
        let (thread, position) = self.ed_message?;
        Some(Decision {
            thread,
            position,
            item: self.items[i].history_index,
            accepted: accept,
        })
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
            source: if self.ed_message.is_some() { Source::Ed } else { Source::Textlint },
            status: &self.status,
            active: self.active,
            total: self.items.len(),
            reason: item.map(|item| item.reason.as_str()),
            fixes: item.map_or(&[], |item| &item.fixes),
        }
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

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;
    use untitled_core::editor::Editor;

    use super::{Finding, Graphemes, Review, changes};

    fn lint(editor: &mut Editor, text: &str, fixes: &[(&str, Option<&str>)]) -> Review {
        let mut review = Review::start_lint(&mut editor.buffer);
        let boundaries = Graphemes::new(text);
        let findings = fixes
            .iter()
            .map(|&(quote, replacement)| {
                let at = text.rfind(quote).unwrap();
                let range = boundaries.exact(at..at + quote.len()).unwrap();
                Finding {
                    fix: replacement.map(|s| (range.clone(), s.to_owned())),
                    range,
                    reason: "指摘".into(),
                }
            })
            .collect();
        review.finish(&mut editor.buffer, text, Ok(findings));
        review
    }

    #[test]
    fn only_changed_graphemes_are_colored() {
        let before = "**旧👨‍👩‍👧案**を見る";
        let after = "**新👨‍👩‍👧案**を観る";
        let (removed, added) = changes(before, after);
        assert_eq!(removed.into_iter().map(|r| &before[r]).collect::<Vec<_>>(), ["旧", "見"]);
        assert_eq!(added.into_iter().map(|r| &after[r]).collect::<Vec<_>>(), ["新", "観"]);
        let (removed, _) = changes("aか\u{3099}b", "aきb");
        assert_eq!(&"aか\u{3099}b"[removed[0].clone()], "か\u{3099}");
    }

    #[test]
    fn overlapping_marks_keep_the_active_style_only_inside_the_active_range() {
        let text = "abcdefghijk";
        let mut editor = Editor::default();
        editor.replace(0, 0, text);
        let mut review =
            lint(&mut editor, text, &[("def", None), ("bcdefgh", None), ("fghi", None)]);
        review.follow_cursor(8);
        review.step(&mut editor, false);
        let mut mark = review.mark_at();
        assert_eq!(
            [0, 2, 3, 3, 5, 6, 8, 9].map(&mut mark),
            [None, Some(false), Some(true), Some(true), Some(true), Some(false), Some(false), None],
        );
    }

    #[test]
    fn decisions_target_the_marker_under_the_cursor_not_the_last_preview() {
        let text = "前 abc xyz 後";
        let mut editor = Editor::default();
        editor.replace(0, 0, text);
        let mut review = lint(&mut editor, text, &[("abc", Some("ABC")), ("xyz", Some("XYZ"))]);
        let first = text.find("abc").unwrap();
        let second = text.find("xyz").unwrap();
        editor.set_external_selection(first + 1..first + 1);
        review.follow_cursor(editor.buffer.head());
        assert_eq!(review.marks(), [(first..first + 3, true), (second..second + 3, false)]);
        editor.set_external_selection(first + 3..first + 3);
        review.decide(&mut editor, true);
        assert_eq!(editor.buffer.text(), text);
        assert_eq!(review.marks().len(), 2);
        editor.set_external_selection(second..second);
        review.visible = false;
        review.decide(&mut editor, false);
        assert_eq!(review.marks().len(), 2);
        review.visible = true;
        review.decide(&mut editor, false);
        assert_eq!(review.marks(), [(first..first + 3, false)]);
        editor.set_external_selection(first + 2..first + 2);
        review.decide(&mut editor, true);
        assert_eq!(editor.buffer.text(), "前 ABC xyz 後");
    }

    #[test]
    fn review_skips_declined_and_accepted_findings_even_after_undo() {
        let text = "**試験公開**\n事前にあらかじめ\n事前にあらかじめ\n\n事前にあらかじめ\n\n参加者を絞ります。";
        let mut editor = Editor::default();
        editor.apply_review_edits(&[(0..0, "", text)]);
        let mut review = lint(
            &mut editor,
            text,
            &[("事前にあらかじめ", Some("事前に")), ("参加者を絞ります。", None)],
        );
        assert_eq!(review.marks().len(), 2);
        review.step(&mut editor, false);
        review.decide(&mut editor, false);
        assert_eq!(editor.buffer.text(), text);
        review.step(&mut editor, true);
        review.decide(&mut editor, true);
        assert_eq!(
            editor.buffer.text(),
            text.replace("\n\n事前にあらかじめ\n\n", "\n\n事前に\n\n")
        );
        assert!(review.marks().is_empty());
        editor.key_with_register(KeyCode::Char('u'), &mut Vec::new());
        assert_eq!(editor.buffer.text(), text);
        assert!(review.marks().is_empty());
    }

    #[test]
    fn review_follows_untouched_quotes_through_edits_and_undo() {
        let text = "**試験公開**\n参加者を絞ります。\n事前にあらかじめ";
        let mut editor = Editor::default();
        editor.replace(0, 0, text);
        let mut review = lint(
            &mut editor,
            text,
            &[
                ("**試験公開**", Some("**先行公開**")),
                ("参加者を絞ります。", None),
                ("事前にあらかじめ", Some("事前に")),
            ],
        );
        let keys = |editor: &mut Editor, chars: &str| {
            let mut register = Vec::new();
            for c in chars.chars() {
                editor.key_with_register(KeyCode::Char(c), &mut register);
            }
        };
        review.step(&mut editor, true);
        keys(&mut editor, "rX");
        let at = editor.buffer.text().find("事前に").unwrap();
        editor.set_external_selection(at..at);
        editor.replace(at, at, "前置き："); // Insert right at the start of a finding.
        let quotes = |review: &Review, editor: &Editor| {
            review
                .marks()
                .into_iter()
                .map(|(r, _)| editor.buffer.text()[r].to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(quotes(&review, &editor), ["参加者を絞ります。", "事前にあらかじめ"]);
        keys(&mut editor, "uu");
        assert_eq!(editor.buffer.text(), text);
        assert_eq!(quotes(&review, &editor), ["参加者を絞ります。", "事前にあらかじめ"]);
        review.step(&mut editor, true);
        assert_eq!(editor.buffer.head(), text.find("参加者").unwrap());
        review.step(&mut editor, true);
        review.decide(&mut editor, true);
        assert_eq!(editor.buffer.text(), "**試験公開**\n参加者を絞ります。\n事前に");
    }

    #[test]
    fn pending_lint_rejects_a_changed_buffer() {
        let mut editor = Editor::default();
        let text = "前\nabc xyz";
        editor.replace(0, 0, text);
        let mut review = Review::start_lint(&mut editor.buffer);
        assert!(review.marks().is_empty());
        editor.replace(0, 0, "新");
        review.finish(&mut editor.buffer, text, Ok(vec![]));
        assert!(review.marks().is_empty());
        assert!(matches!(review.status, super::Status::Changed));
    }
}
