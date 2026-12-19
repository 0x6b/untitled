use std::{
    ops::Range,
    rc::Rc,
    sync::{Arc, Weak},
};

use imara_diff::{Algorithm, Diff, InternedInput};
use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;
use untitled_core::editor::{Buffer, DocumentId, Editor, TrackedRanges};
use untitled_tools::ChangeSet;

#[derive(Clone, Copy)]
pub enum Source {
    OpenAi,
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

struct Item {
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
    source: Source,
    ed_message: Option<(i64, usize)>,
    document: DocumentId,
    ranges: Rc<TrackedRanges>,
    pub visible: bool,
    items: Vec<Item>,
    active: Option<usize>,
    status: Status,
}

impl Review {
    pub fn start(editor: &mut Editor, scope: Range<usize>, source: Source) -> Self {
        let start = scope.start;
        let ranges = editor.buffer.track_ranges(vec![Some(scope)]);
        if matches!(source, Source::OpenAi) {
            editor.set_external_selection(start..start);
        }
        Self {
            token: Arc::new(()),
            source,
            ed_message: None,
            document: editor.buffer.document_id().clone(),
            ranges,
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
        selected: &str,
        result: Result<Vec<Finding>, String>,
    ) {
        let scope = self.ranges.borrow_mut().pop().flatten();
        let mut findings = match result {
            Ok(findings) => findings,
            Err(message) => {
                self.status = Status::Failed(message);
                return;
            }
        };
        let Some(scope) = scope.filter(|scope| {
            (!matches!(self.source, Source::Textlint) || buffer.text().len() == selected.len())
                && buffer.text().get(scope.clone()) == Some(selected)
        }) else {
            self.status = Status::Changed;
            return;
        };
        findings.sort_by_key(|finding| finding.range.0.start);
        let mut ranges = Vec::with_capacity(findings.len() * 2);
        let offset = |range: Range<usize>| scope.start + range.start..scope.start + range.end;
        self.items = findings
            .into_iter()
            .map(|finding| {
                let start = ranges.len();
                ranges.push(Some(offset(finding.range.0)));
                let markers = start..ranges.len();
                // A lint fix may cover more text than its marker.
                let fixes = finding
                    .fix
                    .and_then(|(GraphemeRange(range), after)| {
                        let before = selected.get(range.clone())?;
                        (before != after).then(|| {
                            ranges.push(Some(offset(range)));
                            Fix {
                                range: ranges.len() - 1,
                                before: before.to_owned(),
                                after,
                            }
                        })
                    })
                    .into_iter()
                    .collect();
                Item {
                    reason: finding.reason,
                    markers,
                    fixes,
                    accepted: None,
                }
            })
            .collect();
        self.ranges = buffer.track_ranges(ranges);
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

    pub fn proposal(buffer: &mut Buffer, changes: Vec<ChangeSet>, message: (i64, usize)) -> Self {
        let mut ranges = Vec::new();
        let items = changes
            .into_iter()
            .map(|change| {
                let start = ranges.len();
                let fixes = change
                    .edits
                    .into_iter()
                    .map(|(range, after)| {
                        let before = buffer.text()[range.clone()].to_owned();
                        ranges.push(Some(range));
                        Fix { range: ranges.len() - 1, before, after }
                    })
                    .collect();
                Item {
                    reason: change.reason,
                    markers: start..ranges.len(),
                    fixes,
                    accepted: None,
                }
            })
            .collect();
        Self {
            token: Arc::new(()),
            source: Source::OpenAi,
            ed_message: Some(message),
            document: buffer.document_id().clone(),
            ranges: buffer.track_ranges(ranges),
            visible: true,
            items,
            active: Some(0),
            status: Status::Ready,
        }
    }

    // The active Review owns the receipt. Replacing it retires the previous proposal.
    pub fn feedback(&self, thread: i64) -> Option<(usize, String)> {
        let (owner, position) = self.ed_message?;
        if thread != owner || self.items.iter().any(|item| item.accepted.is_none()) {
            return None;
        }
        let accepted = self.items.iter().filter(|i| i.accepted == Some(true)).count();
        let declined = self.items.len() - accepted;
        Some((position, format!("Accepted: {accepted} · Declined: {declined}")))
    }

    pub fn feedback_context(&self, thread: i64) -> Option<(usize, String)> {
        let (position, summary) = self.feedback(thread)?;
        let changes = self
            .items
            .iter()
            .map(|item| {
                let edits: Vec<_> = item
                    .fixes
                    .iter()
                    .map(|fix| json!({"original":fix.before,"replacement":fix.after}))
                    .collect();
                Some(json!({
                    "edits": edits,
                    "decision": if item.accepted? { "accepted" } else { "declined" },
                }))
            })
            .collect::<Option<Vec<_>>>()?;
        Some((position, format!("{summary}\n{}", Value::Array(changes))))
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
        let ranges = self.ranges.borrow();
        let len = self.items.len();
        let start = self.active.unwrap_or(if forward { len.saturating_sub(1) } else { 0 });
        self.active = (1..=len)
            .map(|n| if forward { (start + n) % len } else { (start + len - n) % len })
            .find(|&i| self.pending(&ranges, i));
        if let Some(range) = self.active.and_then(|i| ranges[self.items[i].markers.start].as_ref())
        {
            let at = range.start;
            editor.set_external_selection(at..at);
        }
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

    pub fn decide(&mut self, editor: &mut Editor, accept: bool) {
        if !self.visible || !self.owns(&editor.buffer) {
            return;
        }
        let Some(i) = self.follow_cursor(editor.buffer.head()) else { return };
        if accept {
            if self.items[i].fixes.is_empty() {
                return;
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
                return;
            }
        }
        self.items[i].accepted = Some(accept);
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
            source: self.source,
            status: &self.status,
            active: self.active,
            total: self.items.len(),
            reason: item.map(|item| item.reason.as_str()),
            fixes: item.map_or(&[], |item| &item.fixes),
        }
    }
}

pub fn resolve_openai(selected: &str, findings: Vec<untitled_openai::Finding>) -> Vec<Finding> {
    let mut offset = 0;
    let mut blocks: Vec<_> = selected
        .split("\n\n")
        .map(|block| {
            let at = offset;
            offset += block.len() + 2;
            (at, block, None)
        })
        .collect();
    findings
        .into_iter()
        .filter_map(|finding| {
            let (start, block, boundaries) = blocks.get_mut(finding.block)?;
            let at = block.find(&finding.quote)?;
            // First and last also detect overlapping occurrences, e.g. "aa" in "aaa".
            if finding.quote.is_empty() || block.rfind(&finding.quote) != Some(at) {
                return None;
            }
            let boundaries = boundaries.get_or_insert_with(|| Graphemes::new(block));
            let GraphemeRange(local) = boundaries.exact(at..at + finding.quote.len())?;
            let range = GraphemeRange(*start + local.start..*start + local.end);
            Some(Finding {
                fix: finding.replacement.map(|text| (range.clone(), text)),
                range,
                reason: finding.reason,
            })
        })
        .collect()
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
    use untitled_openai::Finding;

    use super::{Review, Source, changes, resolve_openai};

    fn finish(review: &mut Review, editor: &mut Editor, text: &str, findings: Vec<Finding>) {
        review.finish(&mut editor.buffer, text, Ok(resolve_openai(text, findings)));
    }

    fn fixture(block: usize, quote: &str, replacement: Option<&str>) -> Finding {
        Finding {
            block,
            quote: quote.into(),
            reason: "指摘".into(),
            replacement: replacement.map(str::to_owned),
        }
    }

    #[test]
    fn review_requires_unique_whole_graphemes_in_the_requested_block() {
        let text = "猫\n\naaa e\u{301}👩‍💻猫";
        let findings =
            ["aa", "e", "💻", "", "e\u{301}", "猫"].map(|quote| fixture(1, quote, Some("変更")));
        let matches = resolve_openai(text, findings.into());
        let quotes: Vec<_> = matches.iter().map(|f| &text[f.range.0.clone()]).collect();
        assert_eq!(quotes, ["e\u{301}", "猫"]);
        assert_eq!(matches[1].range.0.end, text.len());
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
        let mut review = Review::start(&mut editor, 0..text.len(), Source::OpenAi);
        finish(
            &mut review,
            &mut editor,
            text,
            vec![fixture(0, "def", None), fixture(0, "bcdefgh", None), fixture(0, "fghi", None)],
        );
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
        let mut review = Review::start(&mut editor, 0..text.len(), Source::OpenAi);
        finish(
            &mut review,
            &mut editor,
            text,
            vec![fixture(0, "abc", Some("ABC")), fixture(0, "xyz", Some("XYZ"))],
        );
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
        // Exclude the first finding; reject the repeated quote in the first selected block.
        let start = text.find('\n').unwrap() + 1;
        let mut review = Review::start(&mut editor, start..text.len(), Source::OpenAi);
        finish(
            &mut review,
            &mut editor,
            &text[start..],
            vec![
                fixture(0, "事前にあらかじめ", Some("事前に")),
                fixture(1, "事前にあらかじめ", Some("事前に")),
                fixture(2, "参加者を絞ります。", None),
            ],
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
        let mut review = Review::start(&mut editor, 0..text.len(), Source::OpenAi);
        finish(
            &mut review,
            &mut editor,
            text,
            vec![
                fixture(0, "**試験公開**", Some("**先行公開**")),
                fixture(0, "参加者を絞ります。", None),
                fixture(0, "事前にあらかじめ", Some("事前に")),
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
    fn pending_review_rebases_outside_edits_but_rejects_edited_selection() {
        let mut editor = Editor::default();
        editor.replace(0, 0, "前\nabc xyz");
        let scope = "前\n".len()..editor.buffer.text().len();
        let mut review = Review::start(&mut editor, scope.clone(), Source::OpenAi);
        assert!(review.marks().is_empty());
        editor.replace(0, 0, "新");
        finish(&mut review, &mut editor, "abc xyz", vec![fixture(0, "xyz", Some("XYZ"))]);
        let start = scope.start + "新abc ".len();
        assert_eq!(review.marks(), vec![(start..start + 3, false)]);

        let mut review =
            Review::start(&mut editor, scope.start + "新".len()..start + 3, Source::OpenAi);
        editor.replace(start - 2, start - 1, "Q");
        finish(&mut review, &mut editor, "abc xyz", vec![fixture(0, "xyz", Some("XYZ"))]);
        assert!(review.marks().is_empty());
        assert!(matches!(review.status, super::Status::Changed));
    }
}
