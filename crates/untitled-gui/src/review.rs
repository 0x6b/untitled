use std::{borrow::Cow, fmt::Write as _, ops::Range, rc::Rc};

use gpui::{prelude::*, *};
use imara_diff::{Algorithm, Diff, InternedInput};
use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;
use untitled_core::{
    editor::{Buffer, DocumentId, Editor, TrackedRanges},
    theme::{Theme, highlight_scopes},
};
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
    #[cfg(feature = "textlint")]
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

struct Fix {
    range: usize,
    before: String,
    after: String,
}

pub struct Review {
    pub request: Option<Task<()>>,
    source: Source,
    ed_message: Option<(i64, usize)>,
    document: DocumentId,
    ranges: Rc<TrackedRanges>,
    pub visible: bool,
    items: Vec<Item>,
    active: Option<usize>,
    status: Option<String>,
}

impl Review {
    pub fn start(editor: &mut Editor, scope: Range<usize>, source: Source) -> Self {
        let start = scope.start;
        let ranges = editor.buffer.track_ranges(vec![Some(scope)]);
        if matches!(source, Source::OpenAi) {
            editor.set_external_selection(start..start);
        }
        Self {
            request: None,
            source,
            ed_message: None,
            document: editor.buffer.document_id().clone(),
            ranges,
            visible: true,
            items: Vec::new(),
            active: None,
            status: Some(
                match source {
                    Source::OpenAi => "Waiting for OpenAI…",
                    Source::Textlint => "Running textlint…",
                }
                .into(),
            ),
        }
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
                self.status = Some(message);
                return;
            }
        };
        let Some(scope) = scope.filter(|scope| {
            (!matches!(self.source, Source::Textlint) || buffer.text().len() == selected.len())
                && buffer.text().get(scope.clone()) == Some(selected)
        }) else {
            self.status = Some(
                match self.source {
                    Source::OpenAi => {
                        "Selection changed during review. Select text and run Review again."
                    }
                    Source::Textlint => "Buffer changed during linting. Run :lint again.",
                }
                .into(),
            );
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
        self.status = None;
    }

    pub fn owns(&self, buffer: &Buffer) -> bool {
        &self.document == buffer.document_id()
    }

    pub fn busy(&self) -> bool {
        // Before finish, even an invalidated scope still has a worker in flight.
        let ranges = self.ranges.borrow();
        (self.items.is_empty() && ranges.len() == 1)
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
            request: None,
            source: Source::OpenAi,
            ed_message: Some(message),
            document: buffer.document_id().clone(),
            ranges: buffer.track_ranges(ranges),
            visible: true,
            items,
            active: Some(0),
            status: None,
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

    pub fn decide(&mut self, editor: &mut Editor, accept: bool) {
        if !self.visible || !self.owns(&editor.buffer) {
            return;
        }
        let Some(i) = self.follow_cursor(editor.buffer.head()) else { return };
        if accept {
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

    fn pending_marks(&self) -> impl Iterator<Item = (Range<usize>, bool)> {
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
        marks.into_iter()
    }

    #[cfg(test)]
    pub fn marks(&self) -> Vec<(Range<usize>, bool)> {
        self.pending_marks().collect()
    }

    /// Query source bytes in nondecreasing order, including repeated IME positions.
    pub fn mark_at(&self) -> impl FnMut(usize) -> Option<bool> {
        let mut marks = self.pending_marks().peekable();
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

    pub fn panel(&self, height: f32, theme: &Theme) -> impl IntoElement {
        let ranges = self.ranges.borrow();
        let item = self
            .active
            .filter(|&i| self.pending(&ranges, i))
            .map(|i| &self.items[i]);
        let left = (0..self.items.len()).filter(|&i| self.pending(&ranges, i)).count();
        let mut title = match self.source {
            Source::OpenAi => "Review",
            Source::Textlint => "Lint",
        }
        .to_owned();
        if let Some(i) = self.active {
            let _ = write!(title, " · {}/{}", i + 1, self.items.len());
        }
        if let Some(item) = item.filter(|item| item.fixes.len() > 1) {
            let _ = write!(title, " · {} linked edits", item.fixes.len());
        }
        if self.status.is_none() {
            let _ = write!(title, " · {left} pending");
        }
        let mut body = div()
            .id(("review-body", self.active.unwrap_or_default()))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .py_1();
        if let Some(status) = &self.status {
            body = body.child(status.clone());
        } else if let Some(item) = item {
            body = body.child(item.reason.clone());
            for Fix { before, after, .. } in &item.fixes {
                let before = preview_text(before);
                let after = preview_text(after);
                let (removed, added) = changes(&before, &after);
                body = body
                    .child(diff_row(&before, &removed, true, theme))
                    .child(diff_row(&after, &added, false, theme));
            }
        } else {
            body = body.child(if self.items.is_empty() {
                match self.source {
                    Source::OpenAi => "No findings in this selection.",
                    Source::Textlint => "No lint findings in this buffer.",
                }
            } else if left == 0 {
                "All findings reviewed."
            } else if self.active.is_none() {
                "No finding selected."
            } else {
                "Finding resolved."
            });
        }
        let chrome = theme["ui.statusline.inactive"];
        div()
            .flex_none()
            .flex()
            .flex_col()
            .h(px(height))
            .bg(rgb(theme["review.panel"].bg.unwrap()))
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .truncate()
                    .bg(rgb(chrome.bg.unwrap()))
                    .text_color(rgb(chrome.fg.unwrap()))
                    .child(title),
            )
            .child(body)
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

// Make the paragraph breaks removed by a merge visible instead of showing blank rows.
fn preview_text(text: &str) -> Cow<'_, str> {
    let body = text.trim_end_matches(['\r', '\n']);
    if body.len() == text.len() {
        return text.into();
    }
    let breaks = text[body.len()..].graphemes(true).count();
    format!("{body}{}", "↵".repeat(breaks)).into()
}

fn changes(before: &str, after: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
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

fn diff_row(
    text: &str,
    changes: &[Range<usize>],
    removal: bool,
    theme: &Theme,
) -> impl IntoElement {
    let (prefix, scope) = if removal { ('−', "diff.minus") } else { ('+', "diff.plus") };
    let color: Hsla = rgb(theme[scope].bg.unwrap()).into();
    let syntax = highlight_scopes(text, 0..text.len());
    let highlights = text.grapheme_indices(true).map(|(at, g)| {
        let style = syntax
            .get(syntax.partition_point(|(r, _)| r.end <= at))
            .map_or(Default::default(), |(_, index)| theme.syntax[*index]);
        let changed = changes
            .get(changes.partition_point(|r| r.end <= at))
            .is_some_and(|r| r.contains(&at));
        (
            at..at + g.len(),
            HighlightStyle {
                color: style.fg.map(|c| rgb(c).into()),
                font_weight: (style.bold || changed).then_some(FontWeight::BOLD),
                background_color: changed.then_some(color),
                strikethrough: (removal && changed)
                    .then_some(StrikethroughStyle { thickness: px(1.), color: None }),
                ..Default::default()
            },
        )
    });
    div()
        .flex()
        .bg(color.opacity(0.45))
        .child(div().flex_none().w(px(20.)).child(prefix.to_string()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(StyledText::new(text.to_owned()).with_highlights(highlights)),
        )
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
        assert!(review.status.unwrap().starts_with("Selection changed"));
    }
}
