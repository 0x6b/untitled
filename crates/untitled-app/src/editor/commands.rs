use action::{Action, Action::*, Binding};
use buffer::{Placement, SelectionForm, UndoStep};

use super::*;
pub(super) mod image;
mod matching;
pub(super) mod newline;
mod tables;
mod tasks;
pub(super) use matching::MatchKey;
mod search;
mod shell;
use std::{
    borrow::Cow, collections::BTreeSet, io::Result, iter::repeat, mem, mem::take, ops,
    sync::LazyLock,
};

use helix_core::{
    Assoc, Change, Range, Rope, Selection, SmallVec, Tendril, Transaction,
    auto_pairs::AutoPairs,
    diff::compare_ropes,
    doc_formatter::TextFormat,
    graphemes::{
        ensure_grapheme_boundary_prev, next_grapheme_boundary, nth_next_grapheme_boundary,
        prev_grapheme_boundary,
    },
    increment::{date_time, integer},
    line_ending::{auto_detect_line_ending, line_end_char_index},
    movement::{
        Direction, Movement, move_horizontally, move_next_long_word_end, move_next_long_word_start,
        move_next_paragraph, move_next_word_end, move_next_word_start, move_prev_long_word_start,
        move_prev_paragraph, move_prev_word_start, move_vertically,
    },
    selection::{keep_or_remove_matches, select_on_matches, split_on_newline},
    text_annotations::TextAnnotations,
    textobject::{TextObject, textobject_word},
};
use jiff::Timestamp;
use link::paste_destination;
use named::ClipboardRequest;
use regex_cursor::{engines::meta::Regex, regex_automata::util::syntax::Config};
use session::user_dictionary_path;

// Helix's Markdown language config uses two-column tabs and a two-space indent.
const MARKDOWN_TAB_WIDTH: usize = 2;

impl Navigation {
    fn normal_binding(&self, key: K) -> Binding {
        // A count targets a relative line number, just like counted gj/gk.
        if self.count > 0 && matches!(key, K::Char('j' | 'k')) {
            Binding::Goto(key)
        } else {
            Binding::Normal(key)
        }
    }
}

fn visual_target(
    cells: &Layout<'_>,
    at: usize,
    range: Range,
    down: bool,
    n: usize,
) -> (usize, u32) {
    let here = cells.at(at);
    let col = range.old_visual_position.map_or(here.col as u32, |(_, col)| col);
    let row = if down { (here.row + n).min(cells.last_row()) } else { here.row.saturating_sub(n) };
    (cells.at_col(row, col as usize).at, col)
}

#[derive(Clone, Copy)]
enum PasteAt {
    Before,
    After,
    Cursor,
}
#[derive(Clone, Copy)]
enum PasteResult {
    Select,
    Map,
    Advance,
}

fn paste_values<'a>(
    doc: &Rope,
    values: &'a [String],
    count: usize,
) -> Option<impl Iterator<Item = String> + use<'a>> {
    let last = values.last()?;
    let newline = auto_detect_line_ending(doc).map_or("\n", |e| e.as_str());
    Some(values.iter().chain(repeat(last)).map(move |value| {
        let mut text = Cow::Borrowed(value.as_str());
        if value.contains('\r') {
            text = Cow::Owned(value.replace("\r\n", "\n").replace('\r', "\n"));
        }
        if newline != "\n" && text.contains('\n') {
            text = Cow::Owned(text.replace('\n', newline));
        }
        if count == 1 { text.into_owned() } else { text.repeat(count) }
    }))
}

#[derive(Default)]
struct SelectionEdits {
    changes: Vec<Change>,
    ranges: SmallVec<[Range; 1]>,
    offset: isize,
}

impl SelectionEdits {
    fn push(&mut self, range: Range, end: usize, value: Option<String>) {
        let start = range.from().saturating_add_signed(self.offset);
        let mut len = range.len();
        if let Some(value) = value {
            len = value.chars().count();
            self.offset += len as isize - (end - range.from()) as isize;
            self.changes.push((range.from(), end, Some(value.into())));
        }
        self.ranges
            .push(Range::new(start, start + len).with_direction(range.direction()));
    }

    fn transaction(self, doc: &Rope, sel: &Selection) -> Transaction {
        Transaction::change(doc, self.changes.into_iter())
            .with_selection(Selection::new(self.ranges, sel.primary_index()))
    }
}

static PAIRS: LazyLock<AutoPairs> =
    LazyLock::new(|| AutoPairs::new(&[('(', ')'), ('[', ']'), ('{', '}'), ('"', '"'), ('<', '>')]));

impl Editor {
    fn apply(&mut self, doc: Rope, sel: Selection, tx: &Transaction, placement: Placement) {
        self.apply_sourced(doc, sel, tx, placement, None);
    }
    fn apply_sourced(
        &mut self,
        doc: Rope,
        sel: Selection,
        tx: &Transaction,
        placement: Placement,
        origin: Option<InputOrigin>,
    ) {
        let form =
            if self.mode() == Mode::Insert { SelectionForm::Carets } else { SelectionForm::Ranges };
        if tx.changes().is_empty() {
            if let Some(after) = tx.selection() {
                self.buffer.place_selection(&doc, after.clone(), form);
            }
            return;
        }
        let step = if let InputState::Insert(state) = &mut self.interaction.input {
            match mem::replace(state, InsertState::Grouped) {
                InsertState::Before(spans) => UndoStep::New(Uuid::now_v7(), Some(spans)),
                InsertState::Grouped if !self.buffer.published() => UndoStep::Continue,
                _ => UndoStep::New(Uuid::now_v7(), None),
            }
        } else {
            UndoStep::New(Uuid::now_v7(), None)
        };
        self.buffer.apply(
            doc,
            sel,
            tx,
            placement,
            form,
            (step, origin, Timestamp::now().as_millisecond()),
        );
    }
    pub fn editing_modifiers(&self, key: K, mods: KeyModifiers) -> KeyModifiers {
        if mods == KeyModifiers::SHIFT && !(key == K::Enter && self.mode() == Mode::Insert) {
            KeyModifiers::NONE
        } else {
            mods
        }
    }
    pub fn modified_key(&mut self, k: K, mods: KeyModifiers) -> bool {
        use KeyModifiers as M;
        let grouped = match &self.interaction.input {
            InputState::Insert(state) => matches!(state, InsertState::Grouped),
            InputState::Normal(_) | InputState::Select(_) if mods == M::ALT => {
                let binding = match k {
                    K::Char(c) => Binding::Alt(c),
                    _ => Binding::AltArrow(k),
                };
                let Some(action) = Action::bound(binding) else { return false };
                self.alt_action(action);
                return true;
            }
            InputState::Normal(_) | InputState::Select(_) => return false,
            InputState::Picker(_)
                if mods == M::CONTROL && matches!(k, K::Char('u' | 'd' | 't')) =>
            {
                if k == K::Char('t') {
                    self.toggle_preview();
                    return true;
                }
                return self.picker_nav(match k {
                    K::Char('u') => K::PageUp,
                    _ => K::PageDown,
                });
            }
            _ => return !mods.is_empty() && self.prompt_key(k, mods),
        };
        let binding = match mods {
            M::SHIFT if k == K::Enter => {
                self.msg.clear();
                if !self.finish_image_label(true) {
                    self.insert_markdown_newline(true);
                }
                return true;
            }
            M::CONTROL => Binding::InsertControl(k),
            M::ALT => Binding::InsertAlt(k),
            _ => return false,
        };
        let Some(action) = Action::bound(binding) else { return false };
        self.insert_action(action, grouped);
        true
    }
    pub fn control(&mut self, c: char) -> bool {
        let Some(action) = Action::bound(Binding::Control(c)) else { return false };
        if self.navigation().is_none() {
            return false;
        }
        self.run_action(action, &mut Vec::new());
        true
    }
    /// Move Normal mode cursors through visible cells in a compact layout.
    pub fn move_on_display(
        &mut self,
        key: K,
        cells: &Layout<'_>,
        display_at: impl Fn(usize) -> usize,
        source_at: impl Fn(usize) -> usize,
    ) -> bool {
        let InputState::Normal(nav) = &mut self.interaction.input else { return false };
        if nav.pending != Pending::None {
            return false;
        }
        let Some(action @ (MoveCharLeft | MoveCharRight | MoveVisualLineUp | MoveVisualLineDown)) =
            Action::bound(nav.normal_binding(key))
        else {
            return false;
        };
        let n = take(&mut nav.count).max(1);
        self.msg.clear();
        let doc = self.buffer.document();
        let text = doc.slice(..);
        let sel = self.buffer.selection(&doc).transform(|r| {
            let at = display_at(doc.char_to_byte(r.cursor(text)));
            let mut visual = None;
            let to = match action {
                MoveCharLeft => cells.text[..at]
                    .grapheme_indices(true)
                    .nth_back(n - 1)
                    .map_or(0, |(i, _)| i),
                MoveCharRight => cells.text[at..]
                    .grapheme_indices(true)
                    .nth(n)
                    .map_or(cells.text.len(), |(i, _)| at + i),
                _ => {
                    let (to, col) = visual_target(cells, at, r, action == MoveVisualLineDown, n);
                    visual = Some((0, col));
                    to
                }
            };
            let mut range = Range::point(doc.byte_to_char(source_at(to)));
            range.old_visual_position = visual;
            range
        });
        self.buffer.set_selection(&doc, sel);
        true
    }
    fn page(&mut self, down: bool, half: bool, extend: bool) {
        let doc = self.buffer.document();
        let text = doc.slice(..);
        let mut sel = self.buffer.selection(&doc);
        let cells = self.buffer.layout(self.wrap_cols);
        let last = cells.last_row();
        let height = self.rows.max(1);
        let distance = if half { (height / 2).max(1) } else { height };
        let shift = |row: usize| {
            if down { (row + distance).min(last) } else { row.saturating_sub(distance) }
        };
        self.top = shift(self.top);
        let pad = 3.min((height - 1) / 2);
        let move_range = |r: Range| {
            let pos = doc.char_to_byte(r.cursor(text));
            let cell = cells.at(pos);
            let row = if half {
                shift(cell.row)
            } else if down {
                cell.row.max((self.top + pad).min(last))
            } else {
                cell.row.min(self.top + height - 1 - pad)
            };
            if row == cell.row {
                return r;
            }
            let col =
                if half { r.old_visual_position.map_or(cell.col, |(_, c)| c as usize) } else { 0 };
            let mut result =
                r.put_cursor(text, doc.byte_to_char(cells.at_col(row, col).at), extend);
            if half {
                result.old_visual_position = Some((0, col as u32));
            }
            result
        };
        sel = if half {
            sel.transform(move_range)
        } else {
            let i = sel.primary_index();
            let r = move_range(sel.primary());
            sel.replace(i, r)
        };
        self.buffer.set_selection(&doc, sel);
    }
    fn mouse_position(&mut self, row: usize, col: usize) -> usize {
        let cells = self.buffer.layout(self.wrap_cols);
        cells.at_col((self.top + row).min(cells.last_row()), col).at
    }
    pub fn press_text(&mut self, row: usize, col: usize, clicks: usize) {
        self.cancel_japanese();
        self.interaction.mouse_anchor = None;
        if !self.mode().is_editing() {
            return;
        }
        let doc = self.buffer.document();
        let at = self.mouse_position(row, col);
        let pos = doc.byte_to_char(at);
        let range = match clicks {
            2 => textobject_word(doc.slice(..), Range::point(pos), TextObject::Inside, 1, false),
            3.. => {
                let line = doc.char_to_line(pos);
                Range::new(doc.line_to_char(line), doc.line_to_char(line + 1))
            }
            _ => Range::point(pos),
        };
        let sel = Selection::single(range.anchor, range.head);
        if clicks == 1 && self.mode() == Mode::Insert {
            self.buffer.store_selection(&doc, &sel);
        } else {
            self.set_mode(Mode::Normal);
            self.buffer.set_selection(&doc, sel);
        }
        self.interaction.mouse_anchor = (clicks == 1).then_some((at, false));
    }
    pub fn drag_text(&mut self, row: usize, col: usize) -> bool {
        let Some((anchor, dragged)) = self.interaction.mouse_anchor else { return false };
        let at = self.mouse_position(row, col);
        if !dragged && at == anchor {
            return false;
        }
        self.interaction.mouse_anchor = Some((anchor, true));
        let doc = self.buffer.document();
        let pos = doc.byte_to_char(at);
        let range = Range::point(doc.byte_to_char(anchor.min(doc.len_bytes()))).put_cursor(
            doc.slice(..),
            pos,
            true,
        );
        self.set_mode(Mode::Normal);
        self.buffer
            .set_selection(&doc, Selection::single(range.anchor, range.head));
        true
    }
    pub fn release_text(&mut self, inside: bool) {
        if let Some((at, false)) = self.interaction.mouse_anchor.take()
            && inside
            && at == self.buffer.head
        {
            self.toggle_tasks(true);
        }
    }
    pub fn scroll_rows(&mut self, delta: isize, eof_padding: usize) {
        if !self.mode().is_editing() || delta == 0 {
            return;
        }
        let doc = self.buffer.document();
        let cells = self.buffer.layout(self.wrap_cols);
        let height = self.rows.max(1);
        let padding = eof_padding.min(height - 1);
        self.top = self
            .top
            .saturating_add_signed(delta)
            .min((cells.last_row() + 1 + padding).saturating_sub(height));
        let head = cells.at(self.buffer.head);
        // Scrolling up one row must move the EOF caret too, or follow will undo the scroll.
        let height = if head.row == cells.last_row() { height - padding } else { height };
        let row = head.row.clamp(self.top, self.top + height - 1);
        if row != head.row {
            let pos = doc.byte_to_char(cells.at_col(row, head.col).at);
            let sel = self.buffer.selection(&doc);
            let range = if self.mode() == Mode::Insert {
                Range::point(pos)
            } else {
                sel.primary()
                    .put_cursor(doc.slice(..), pos, self.mode() == Mode::Select)
            };
            let index = sel.primary_index();
            self.buffer.store_selection(&doc, &sel.replace(index, range));
        }
    }
    pub fn format_buffer(&mut self) {
        self.format_buffer_with(Format::Markdown);
    }
    pub(super) fn format_buffer_with(&mut self, markdown: Format) {
        let json = json_format(&self.path);
        match self.formatted(json.unwrap_or(markdown)) {
            Ok(Some(output)) => {
                self.apply_format(&output);
                self.msg =
                    if json.is_some() { "Formatted JSON" } else { "Formatted Markdown" }.into();
            }
            Ok(None) => self.msg = "Already formatted".into(),
            Err(e) => self.msg = e,
        }
    }
    pub(super) fn formatted_for_save(&self) -> Result<Option<String>> {
        self.formatted(Format::Markdown).map_err(io::Error::other)
    }
    fn formatted(&self, format: Format) -> std::result::Result<Option<String>, String> {
        if matches!(format, Format::Markdown | Format::MarkdownWithTables)
            && user_dictionary_path().is_ok_and(|path| path == self.path)
        {
            return Ok(None);
        }
        format.apply(self.buffer.text())
    }
    pub fn apply_format(&mut self, output: &str) {
        let doc = self.buffer.document();
        let sel = self.buffer.selection(&doc);
        let tx = compare_ropes(&doc, &Rope::from_str(output));
        self.apply(doc, sel, &tx, Placement::Transaction);
    }
    /// Validated byte ranges in document order, all relative to the same draft.
    pub fn apply_manuscript_edits(&mut self, edits: &[(ops::Range<usize>, String)]) {
        let doc = self.buffer.document();
        let sel = self.buffer.selection(&doc);
        let mut changes = SmallVec::<[Change; 1]>::new();
        for (range, after) in edits {
            if self.buffer.text()[range.clone()] == *after {
                continue;
            }
            let start = doc.byte_to_char(range.start);
            let end = doc.byte_to_char(range.end);
            if range.is_empty() || after.is_empty() {
                changes.push((start, end, (!after.is_empty()).then(|| after.as_str().into())));
            } else {
                // Preserve selections and input origins inside unchanged parts of a
                // replacement. Only compare the proposed span, not the whole draft.
                let before = doc.slice(start..end).into();
                let diff = compare_ropes(&before, &Rope::from_str(after));
                changes
                    .extend(diff.changes_iter().map(|(a, b, text)| (start + a, start + b, text)));
            }
        }
        let tx = Transaction::change(&doc, changes.into_iter());
        self.apply(doc, sel, &tx, Placement::Transaction);
    }
    pub fn accept_disk_text(&mut self, text: &str) {
        self.cancel_japanese();
        if self.mode() == Mode::Search {
            self.finish_search(false);
        }
        let doc = self.buffer.document();
        let sel = self.buffer.selection(&doc);
        let tx = compare_ropes(&doc, &Rope::from_str(text));
        let form = match &mut self.interaction.input {
            InputState::Insert(state) => {
                *state = InsertState::Fresh;
                SelectionForm::Carets
            }
            InputState::Normal(nav) | InputState::Select(nav) => {
                nav.count = 0;
                if matches!(
                    nav.pending,
                    Pending::Goto | Pending::View | Pending::Match(_) | Pending::Replace
                ) {
                    nav.pending = Pending::None;
                }
                SelectionForm::Ranges
            }
            _ => SelectionForm::Ranges,
        };
        self.buffer.apply(
            doc,
            sel,
            &tx,
            Placement::Transaction,
            form,
            (UndoStep::New(Uuid::now_v7(), None), None, Timestamp::now().as_millisecond()),
        );
        self.buffer.baseline = Some(self.buffer.snapshot());
        self.template = false;
        self.mark_disk_revision();
        self.buffer.dirty = false;
        self.disk_conflict = false;
        self.msg = "Reloaded from disk".into();
    }
    /// The Normal-mode block cursor is not a one-character external selection.
    pub fn external_selection(&self) -> ops::Range<usize> {
        let range = self.buffer.primary_range();
        if self.mode() == Mode::Normal
            && self.buffer.text()[range.clone()].graphemes(true).count() == 1
        {
            self.buffer.head..self.buffer.head
        } else {
            range
        }
    }
    /// Selecting matches returns to Normal mode, even for multiple one-character matches.
    pub fn external_selections(&self) -> impl Iterator<Item = ops::Range<usize>> + '_ {
        let ranges = &self.buffer.spans.ranges;
        let multiple = ranges.len() > 1;
        ranges.iter().filter_map(move |&(a, h)| {
            let range = if multiple { a.min(h)..a.max(h) } else { self.external_selection() };
            (!range.is_empty()).then_some(range)
        })
    }
    /// Apply a selection expressed as UTF-8 character boundaries.
    pub fn set_external_selection(&mut self, range: ops::Range<usize>) {
        if self.external_selection() == range {
            return;
        }
        if self.mode() == Mode::Normal && !range.is_empty() {
            self.set_mode(Mode::Select);
        } else if self.mode() == Mode::Select && range.is_empty() {
            self.set_mode(Mode::Normal);
        }
        let doc = self.buffer.document();
        let start = doc.byte_to_char(range.start);
        if range.is_empty() {
            let at = ensure_grapheme_boundary_prev(doc.slice(..), start);
            self.buffer.store_selection(&doc, &Selection::point(at));
        } else {
            self.buffer
                .set_selection(&doc, Selection::single(start, doc.byte_to_char(range.end)));
        }
    }
    pub fn select_matches(&mut self, mode: Mode) {
        let doc = self.buffer.document();
        let pattern = if self.cmd.is_empty() { &self.interaction.last_search } else { &self.cmd };
        match Regex::builder().syntax(Config::new().multi_line(true)).build(pattern) {
            Ok(re) => {
                let sel = self.buffer.selection(&doc);
                let result = if mode == Mode::Pattern {
                    select_on_matches(doc.slice(..), &sel, &re)
                } else {
                    keep_or_remove_matches(doc.slice(..), &sel, &re, mode == Mode::Remove)
                };
                if let Some(sel) = result {
                    self.buffer.set_selection(&doc, sel);
                } else {
                    self.msg = "No matches".into();
                }
            }
            Err(e) => self.msg = e.to_string(),
        }
    }
    pub fn alt(&mut self, c: char) {
        if !matches!(self.mode(), Mode::Select | Mode::Normal) {
            return;
        }
        if let Some(action) = Action::bound(Binding::Alt(c)) {
            self.alt_action(action);
        }
    }
    fn alt_action(&mut self, action: Action) {
        let doc = self.buffer.document();
        let sel = self.buffer.selection(&doc);
        let i = sel.primary_index();
        let sel = match action {
            ExpandSelection | ShrinkSelection => {
                self.buffer.syntax_selection(&doc, sel, action == ExpandSelection)
            }
            SearchSelection => {
                self.search_selection(&doc, &sel, false);
                return;
            }
            RemoveSelections => {
                self.cmd.clear();
                self.set_mode(Mode::Remove);
                return;
            }
            SplitSelectionOnNewline => split_on_newline(doc.slice(..), &sel),
            FlipSelections => sel.transform(|r| r.flip()),
            RemovePrimarySelection if sel.len() > 1 => sel.remove(i),
            _ => return,
        };
        self.buffer.set_selection(&doc, sel);
    }
    pub fn replace(&mut self, from: usize, to: usize, s: &str) -> ops::Range<usize> {
        self.replace_with_origin(from, to, s, Some(InputOrigin::Typed))
    }
    pub fn replace_with_origin(
        &mut self,
        from: usize,
        to: usize,
        s: &str,
        origin: Option<InputOrigin>,
    ) -> ops::Range<usize> {
        let doc = self.buffer.document();
        let primary = doc.byte_to_char(self.buffer.head);
        let a = doc.byte_to_char(from) as isize - primary as isize;
        let h = doc.byte_to_char(to) as isize - primary as isize;
        let replace_selection =
            self.mode() == Mode::Insert && (from..to) == self.buffer.primary_range();
        let targets = self.buffer.selection(&doc).transform(|r| {
            if replace_selection {
                return r;
            }
            Range::new(
                r.head.saturating_add_signed(a).min(doc.len_chars()),
                r.head.saturating_add_signed(h).min(doc.len_chars()),
            )
        });
        let tx = Transaction::change_by_selection(&doc, &targets, |r| {
            (r.from(), r.to(), (!s.is_empty()).then(|| s.into()))
        });
        let start = tx.changes().map_pos(targets.primary().from(), Assoc::Before);
        self.apply_sourced(doc, targets, &tx, Placement::EndOfEdit, origin);
        let start = self.buffer.document().char_to_byte(start);
        start..start + s.len()
    }
    fn type_at(&mut self, doc: Rope, targets: Selection, s: &str) {
        let tx = Transaction::change_by_selection(&doc, &targets, |r| {
            (r.from(), r.to(), (!s.is_empty()).then(|| s.into()))
        });
        self.apply_sourced(doc, targets, &tx, Placement::EndOfEdit, Some(InputOrigin::Typed));
    }
    /// Gutter hunks count LF-delimited lines, even when the file uses CRLF.
    pub fn revert_lines(&mut self, lines: ops::Range<usize>, before: &str) {
        if !self.mode().is_editing() || self.has_japanese_preedit() || self.reading {
            return;
        }
        self.set_mode(Mode::Normal);
        let doc = self.buffer.document();
        let mut lengths = self.buffer.text().split_inclusive('\n').map(str::len);
        let start = lengths.by_ref().take(lines.start).sum::<usize>();
        let end = start + lengths.take(lines.len()).sum::<usize>();
        let from = doc.byte_to_char(start);
        let to = doc.byte_to_char(end);
        let newline = auto_detect_line_ending(&doc).map_or("\n", |e| e.as_str());
        let value = (!before.is_empty()).then(|| before.replace('\n', newline).into());
        let tx = Transaction::change(&doc, [(from, to, value)].into_iter());
        self.apply(doc, Selection::single(from, to), &tx, Placement::EndOfEdit);
    }

    /// Apply all fixes in document order as a single undo step.
    pub fn apply_review_edits(&mut self, edits: &[(ops::Range<usize>, &str, &str)]) -> bool {
        let Some((first, _, _)) = edits.first() else { return false };
        if self.mode() != Mode::Normal
            || edits
                .iter()
                .any(|(r, before, _)| self.buffer.text().get(r.clone()) != Some(*before))
            || edits.array_windows().any(|[a, b]| a.0.end > b.0.start)
        {
            return false;
        }
        let doc = self.buffer.document();
        let target = Selection::single(doc.byte_to_char(first.start), doc.byte_to_char(first.end));
        let mut changes = Vec::new();
        for (range, before, after) in edits {
            let start = doc.byte_to_char(range.start);
            let diff = compare_ropes(&Rope::from_str(before), &Rope::from_str(after));
            changes.extend(diff.changes_iter().map(|(a, b, text)| (start + a, start + b, text)));
        }
        let tx = Transaction::change(&doc, changes.into_iter());
        self.apply_sourced(doc, target, &tx, Placement::EndOfEdit, Some(InputOrigin::Review));
        true
    }
    pub fn can_suggest(&self) -> bool {
        self.mode() == Mode::Insert
            && self.context.pasted_image.is_none()
            && !self.has_japanese_preedit()
            && self.buffer.spans.ranges.len() <= 1
            && !self.buffer.has_selected_text()
            && self.buffer.head > 0
    }
    pub fn accept_suggestion(&mut self, text: &str) {
        debug_assert!(self.can_suggest());
        self.interaction.input = InputState::Insert(InsertState::Fresh);
        let at = self.buffer.head;
        self.replace_with_origin(at, at, text, Some(InputOrigin::Review));
        self.interaction.input = InputState::Insert(InsertState::Fresh);
    }
    pub(super) fn insert_committed_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.japanese_prompt() {
            let at = self.prompt_pos();
            self.prompt_replace(at..at, text);
            return;
        }
        // Keep image labels in the paste undo group, including IME commits.
        if self.context.pasted_image.is_none() {
            self.interaction.finish_group();
        }
        let doc = self.buffer.document();
        let targets = self.buffer.selection(&doc);
        self.type_at(doc, targets, text);
        if self.context.pasted_image.is_none() {
            self.interaction.input = InputState::Insert(InsertState::Fresh);
        }
    }
    pub fn clipboard_paste(&mut self, value: String) {
        if value.is_empty() {
            return;
        }
        if let Some(accepted) = self
            .interaction
            .japanese
            .as_mut()
            .and_then(|ime| ime.paste_registration(&value))
        {
            self.msg = if accepted { String::new() } else { "Paste a single-line spelling".into() };
            return;
        }
        self.cancel_japanese();
        let selection = matches!(self.mode(), Mode::Normal | Mode::Select)
            && !self.external_selection().is_empty();
        let (at, after, count) = match &mut self.interaction.input {
            InputState::Normal(nav) => {
                (PasteAt::Before, PasteResult::Select, take(&mut nav.count).max(1))
            }
            InputState::Select(nav) => {
                let count = nav.count.max(1);
                self.set_mode(Mode::Normal);
                (PasteAt::Cursor, PasteResult::Map, count)
            }
            InputState::Insert(_) => (PasteAt::Cursor, PasteResult::Advance, 1),
            _ => {
                let at = self.prompt_pos();
                self.prompt_replace(at..at, &value);
                return;
            }
        };
        let doc = self.buffer.document();
        let sel = self.buffer.selection(&doc);
        if selection
            && count == 1
            && (self.path.as_os_str().is_empty() || is_markdown(&self.path))
            && let Some(url) = paste_destination(self.buffer.text(), &doc, &sel, &value)
        {
            // Insert around the label so it keeps its original input provenance.
            let tx = Transaction::change(
                &doc,
                sel.iter().flat_map(|r| {
                    [
                        (r.from(), r.from(), Some("[".into())),
                        (r.to(), r.to(), Some(format!("]({url})").into())),
                    ]
                }),
            );
            self.apply_sourced(doc, sel, &tx, Placement::EndOfEdit, Some(InputOrigin::Paste));
            return;
        }
        self.paste(doc, sel, &[value], at, count, after);
    }
    pub fn replace_clipboard(&mut self, value: Result<String>) {
        if let Some(nav) = self.navigation() {
            nav.pending = Pending::None;
        }
        match value {
            Ok(text) if !text.is_empty() => {
                self.msg.clear();
                self.run_action(ReplaceWithYanked, &mut vec![text]);
            }
            Ok(_) => self.msg = "Clipboard is empty".into(),
            Err(e) => self.msg = format!("Clipboard: {e}"),
        }
    }
    pub fn space_key(
        &mut self,
        k: K,
        clipboard: impl FnMut(ClipboardRequest) -> Result<String>,
    ) -> bool {
        let Some(nav) = self.navigation() else { return false };
        if nav.pending == Pending::Reload {
            nav.pending = Pending::None;
            if k == K::Char('y') {
                self.reload_from_disk();
            } else {
                self.msg = "Reload cancelled".into();
            }
            return true;
        }
        if nav.pending == Pending::Space {
            nav.pending = Pending::None;
            self.msg.clear();
            match PrefixCommand::bound(Pending::Space, k) {
                Some(PrefixCommand::Editor(command)) => self.run_space(command, clipboard),
                Some(PrefixCommand::Builtin(Builtin::Format)) => self.format_buffer(),
                _ => (),
            }
            return true;
        }
        if nav.pending == Pending::None && k == K::Char(' ') {
            nav.pending = Pending::Space;
            nav.count = 0;
            self.msg.clear();
            return true;
        }
        false
    }
    fn open_lines(&mut self, doc: Rope, sel: Selection, above: bool, count: usize) {
        use helix_core::{
            indent::{IndentStyle, auto_detect_indent_style, indent_level_for_line},
            line_ending::{auto_detect_line_ending, line_end_char_index},
        };

        let text = doc.slice(..);
        let newline = auto_detect_line_ending(&doc).map_or("\n", |e| e.as_str());
        let style = auto_detect_indent_style(&doc).unwrap_or(IndentStyle::Spaces(2));
        let mut offset = 0;
        let mut ranges = SmallVec::new();
        let tx = Transaction::change_by_selection(&doc, &sel, |r| {
            let line = text.char_to_line(if above {
                r.from()
            } else {
                prev_grapheme_boundary(text, r.to())
            });
            let target = line + usize::from(!above);
            let level = indent_level_for_line(
                text.line(line),
                MARKDOWN_TAB_WIDTH,
                style.indent_width(MARKDOWN_TAB_WIDTH),
            );
            let indent = style.as_str().repeat(level);
            let width = newline.chars().count() + indent.len();
            let (pos, unit, first) = if target == 0 {
                (0, format!("{indent}{newline}"), indent.len())
            } else {
                let pos = line_end_char_index(&text, target - 1);
                (pos, format!("{newline}{indent}"), width)
            };
            for i in 0..count {
                ranges.push(Range::point(pos + offset + first + i * width));
            }
            offset += count * width;
            (pos, pos, Some(unit.repeat(count).into()))
        })
        .with_selection(Selection::new(ranges, sel.primary_index()));
        self.interaction.input =
            InputState::Insert(InsertState::Before(Spans::capture(&doc, &sel)));
        self.apply(doc, sel, &tx, Placement::Transaction);
    }
    // Helix C uses unwrapped visual columns, not screen rows or inline decorations.
    #[allow(deprecated)]
    fn copy_selections_below(doc: &Rope, sel: &Selection, count: usize) -> Selection {
        use helix_core::{Position, pos_at_visual_coords, visual_coords_at_pos};

        let text = doc.slice(..);
        let position_below = |pos: Position, offset| {
            let row = pos.row + offset;
            let index = pos_at_visual_coords(text, Position::new(row, pos.col), MARKDOWN_TAB_WIDTH);
            // A column inside a wide grapheme maps to its start. Only reject a column
            // past the end of the line, which maps to the line end instead.
            (index < line_end_char_index(&text, row)
                || visual_coords_at_pos(text, index, MARKDOWN_TAB_WIDTH).col == pos.col)
                .then_some(index)
        };
        let mut ranges = SmallVec::new();
        let mut primary = 0;
        for (i, r) in sel.iter().enumerate() {
            if i == sel.primary_index() {
                primary = ranges.len();
            }
            ranges.push(*r);
            // Convert the exclusive end to the inclusive visual column to copy.
            let (a, h) = if r.anchor < r.head {
                (r.anchor, r.head - 1)
            } else {
                (r.anchor.saturating_sub(1), r.head)
            };
            let a = visual_coords_at_pos(text, a, MARKDOWN_TAB_WIDTH);
            let h = visual_coords_at_pos(text, h, MARKDOWN_TAB_WIDTH);
            let height = a.row.abs_diff(h.row) + 1;
            let mut copied = 0;
            for offset in (height..text.len_lines() - a.row.max(h.row)).step_by(height) {
                let (Some(anchor), Some(head)) =
                    (position_below(a, offset), position_below(h, offset))
                else {
                    continue;
                };
                if i == sel.primary_index() {
                    primary = ranges.len();
                }
                ranges.push(Range::point(anchor).put_cursor(text, head, true));
                copied += 1;
                if copied == count {
                    break;
                }
            }
        }
        Selection::new(ranges, primary)
    }
    fn join_lines(&mut self, doc: Rope, sel: Selection) {
        let text = doc.slice(..);
        let mut lines = BTreeSet::new();
        for r in &sel {
            let (first, last) = r.line_range(text);
            lines.extend(first..last.max(first + 1).min(text.len_lines() - 1));
        }
        if lines.is_empty() {
            return;
        }
        let mut spaces = SmallVec::new();
        let mut removed = 0;
        let mut tx = Transaction::change(
            &doc,
            lines.into_iter().map(|line| {
                let from = line_end_char_index(&text, line);
                let next = text.line(line + 1);
                let to = text.line_to_char(line + 1)
                    + next.chars().take_while(|c| matches!(c, ' ' | '\t')).count();
                let separator = (to < line_end_char_index(&text, line + 1)).then(|| {
                    spaces.push(Range::point(from - removed));
                    " ".into()
                });
                removed += to - from - usize::from(separator.is_some());
                (from, to, separator)
            }),
        );
        if !spaces.is_empty() {
            tx = tx.with_selection(Selection::new(spaces, 0));
        }
        self.apply(doc, sel, &tx, Placement::Transaction);
    }
    fn paste(
        &mut self,
        doc: Rope,
        sel: Selection,
        values: &[String],
        at: PasteAt,
        count: usize,
        after: PasteResult,
    ) {
        use helix_core::line_ending::get_line_ending_of_str;
        let Some(mut pasted) = paste_values(&doc, values, count) else { return };
        let linewise = values.iter().any(|v| get_line_ending_of_str(v).is_some());
        let mut ranges = SmallVec::new();
        let mut offset = 0;
        let mut tx = Transaction::change_by_selection(&doc, &sel, |r| {
            let pos = match (linewise, at) {
                (_, PasteAt::Cursor) => r.cursor(doc.slice(..)),
                (true, PasteAt::Before) => doc.line_to_char(doc.char_to_line(r.from())),
                (true, PasteAt::After) => {
                    doc.line_to_char((r.line_range(doc.slice(..)).1 + 1).min(doc.len_lines()))
                }
                (false, PasteAt::Before) => r.from(),
                (false, PasteAt::After) => r.to(),
            };
            let value = pasted.next().unwrap();
            let start = pos + offset;
            offset += value.chars().count();
            ranges.push(Range::new(start, pos + offset).with_direction(r.direction()));
            if matches!(after, PasteResult::Advance) {
                (r.from(), r.to(), Some(value.into()))
            } else {
                (pos, pos, Some(value.into()))
            }
        });
        if matches!(after, PasteResult::Select) {
            tx = tx.with_selection(Selection::new(ranges, sel.primary_index()));
        }
        let placement = if matches!(after, PasteResult::Advance) {
            Placement::EndOfEdit
        } else {
            Placement::Transaction
        };
        self.apply_sourced(doc, sel, &tx, placement, Some(InputOrigin::Paste));
    }
    fn transform_text(
        &mut self,
        doc: Rope,
        sel: Selection,
        origin: Option<InputOrigin>,
        mut change: impl FnMut(&str) -> Option<String>,
    ) {
        let mut edits = SelectionEdits::default();
        for r in &sel {
            edits.push(*r, r.to(), change(&r.fragment(doc.slice(..))));
        }
        if edits.changes.is_empty() {
            return;
        }
        let tx = edits.transaction(&doc, &sel);
        self.set_mode(Mode::Normal);
        self.apply_sourced(doc, sel, &tx, Placement::Transaction, origin);
    }
    fn insert_action(&mut self, action: Action, grouped: bool) {
        if action == InsertNewline {
            return self.insert_markdown_newline(false);
        }
        if matches!(action, NormalMode) {
            self.finish_image_label(false);
        }
        let doc = self.buffer.document();
        let t = doc.slice(..);
        let mut sel = self.buffer.selection(&doc);
        match action {
            MoveCharLeft | MoveCharRight | MoveLineDown | MoveLineUp => {
                sel = sel.transform(|r| match action {
                    MoveCharLeft if !r.is_empty() => Range::point(r.from()),
                    MoveCharRight if !r.is_empty() => Range::point(r.to()),
                    MoveCharLeft => Range::point(prev_grapheme_boundary(t, r.head)),
                    MoveCharRight => Range::point(next_grapheme_boundary(t, r.head)),
                    _ => {
                        let dir = if action == MoveLineDown {
                            Direction::Forward
                        } else {
                            Direction::Backward
                        };
                        let dest = move_vertically(
                            t,
                            r,
                            dir,
                            1,
                            Movement::Move,
                            &TextFormat::default(),
                            &mut TextAnnotations::default(),
                        );
                        let mut caret = Range::point(dest.cursor(t));
                        caret.old_visual_position = dest.old_visual_position;
                        caret
                    }
                });
                self.buffer.store_selection(&doc, &sel);
            }
            DeleteWordBackward | DeleteWordForward | KillToLineStart | KillToLineEnd => {
                let targets = sel.transform(|r| {
                    if !r.is_empty() {
                        return r;
                    }
                    let pos = r.head;
                    let line = t.char_to_line(pos);
                    let start = t.line_to_char(line);
                    let dest = match action {
                        KillToLineStart if start == pos && line > 0 => {
                            line_end_char_index(&t, line - 1)
                        }
                        KillToLineStart => t
                            .line(line)
                            .chars()
                            .position(|c| !c.is_whitespace())
                            .map(|i| start + i)
                            .filter(|i| *i < pos)
                            .unwrap_or(start),
                        KillToLineEnd => {
                            let end = line_end_char_index(&t, line);
                            if end == pos { next_grapheme_boundary(t, pos) } else { end }
                        }
                        DeleteWordBackward => move_prev_word_start(t, r, 1).from(),
                        _ => move_next_word_end(t, r, 1).to(),
                    };
                    Range::new(pos, dest)
                });
                self.type_at(doc, targets, "");
            }
            NormalMode => {
                self.set_mode(Mode::Normal);
                sel = sel.transform(|r| {
                    let start = t.line_to_char(t.char_to_line(r.head));
                    Range::point(prev_grapheme_boundary(t, r.head).max(start))
                });
                self.buffer.set_selection(&doc, sel);
                if grouped {
                    self.buffer.finish_undo_group();
                }
            }
            DeleteCharBackward | DeleteCharForward => {
                let targets = sel.transform(|r| {
                    if !r.is_empty() {
                        return r;
                    }
                    if action == DeleteCharForward {
                        Range::new(r.head, next_grapheme_boundary(t, r.head))
                    } else {
                        let prev = prev_grapheme_boundary(t, r.head);
                        let empty_pair = prev + 1 == r.head
                            && doc.get_char(prev).is_some_and(|c| {
                                PAIRS.get(c).is_some_and(|p| {
                                    p.open == c && doc.get_char(r.head) == Some(p.close)
                                })
                            })
                            && next_grapheme_boundary(t, r.head) == r.head + 1;
                        Range::new(prev, r.head + usize::from(empty_pair))
                    }
                });
                self.type_at(doc, targets, "");
            }
            _ => unreachable!("not an insert action"),
        }
    }
    pub(super) fn insert_key(&mut self, k: K, grouped: bool) {
        if matches!(k, K::Tab | K::Enter) && self.finish_image_label(true) {
            return;
        }
        if let Some(action) = Action::bound(Binding::Insert(k)) {
            self.insert_action(action, grouped);
            return;
        }
        let doc = self.buffer.document();
        let t = doc.slice(..);
        let sel = self.buffer.selection(&doc);
        match k {
            K::Char(c)
                if sel.iter().all(Range::is_empty)
                    && let Some(pair) = PAIRS.get(c) =>
            {
                let mut ranges = SmallVec::new();
                let mut offset = 0;
                let tx = Transaction::change_by_selection(&doc, &sel, |r| {
                    let pos = r.head;
                    if c == pair.close && doc.get_char(pos) == Some(c) {
                        ranges.push(Range::point(next_grapheme_boundary(t, pos) + offset));
                        return (pos, pos, None);
                    }
                    let mut insert = Tendril::from_iter([c]);
                    let close = c == pair.open && pair.should_close(&doc, r);
                    if close {
                        insert.push(pair.close);
                    }
                    ranges.push(Range::point(pos + offset + 1));
                    offset += 1 + usize::from(close);
                    (pos, pos, Some(insert))
                })
                .with_selection(Selection::new(ranges, sel.primary_index()));
                self.apply_sourced(doc, sel, &tx, Placement::Transaction, Some(InputOrigin::Typed));
            }
            K::Char(c) => self.type_at(doc, sel, &c.to_string()),
            K::Tab | K::BackTab => self.insert_tab(doc, sel, k == K::BackTab),
            _ => {}
        }
    }
    pub(super) fn navigation_key(
        &mut self,
        k: K,
        register: &mut Vec<String>,
        nav: Navigation,
        extend: bool,
    ) {
        let wait = |e: &mut Editor, pending, count| {
            let n = Navigation { pending, count };
            e.interaction.input =
                if extend { InputState::Select(n) } else { InputState::Normal(n) };
        };
        if let Pending::Match(MatchState(pending)) = nav.pending
            && !matches!(pending, MatchKey::Menu | MatchKey::Paragraph(_))
        {
            let doc = self.buffer.document();
            let sel = self.buffer.selection(&doc);
            if let Some(next) = self.match_key(doc, sel, pending, k, nav.count.max(1), extend) {
                wait(self, Pending::Match(MatchState(next)), nav.count);
            }
            return;
        }
        if nav.pending == Pending::Replace {
            let doc = self.buffer.document();
            let mut buf = [0; 4];
            let replacement: &str = match k {
                K::Char(c) => c.encode_utf8(&mut buf),
                K::Enter => auto_detect_line_ending(&doc).map_or("\n", |e| e.as_str()),
                K::Tab | K::BackTab => "\t",
                _ => return,
            };
            let t = doc.slice(..);
            let sel = self.buffer.selection(&doc);
            let tx = Transaction::change_by_selection(&doc, &sel, |r| {
                if r.is_empty() {
                    return (r.from(), r.to(), None);
                }
                let count = r.fragment(t).graphemes(true).count();
                (r.from(), r.to(), Some(replacement.repeat(count).into()))
            });
            self.set_mode(Mode::Normal);
            self.apply_sourced(doc, sel, &tx, Placement::Transaction, Some(InputOrigin::Typed));
            return;
        }
        let plain = nav.pending == Pending::None;
        if plain && k == K::Enter {
            self.toggle_tasks(true);
            return;
        }
        if plain && matches!(k, K::Char('[' | ']')) {
            let pending = if k == K::Char(']') {
                Pending::NEXT_PARAGRAPH
            } else {
                Pending::PREV_PARAGRAPH
            };
            wait(self, pending, nav.count);
            return;
        }
        if plain && k == K::Char('m') {
            wait(self, Pending::MATCH_MENU, nav.count);
            return;
        }
        if plain && k == K::Char('g') {
            wait(self, Pending::Goto, nav.count);
            return;
        }
        if plain && k == K::Char('z') {
            wait(self, Pending::View, nav.count);
            return;
        }
        if plain
            && let K::Char(c) = k
            && let Some(d) = c.to_digit(10)
        {
            wait(
                self,
                Pending::None,
                nav.count.saturating_mul(10).saturating_add(d as usize).min(100000),
            );
            return;
        }
        let binding = match nav.pending {
            Pending::Goto => Binding::Goto(k),
            Pending::View => Binding::View(k),
            Pending::MATCH_MENU => Binding::Match(k),
            Pending::NEXT_PARAGRAPH => Binding::Next(k),
            Pending::PREV_PARAGRAPH => Binding::Prev(k),
            Pending::None if k != K::Char('G') || nav.count > 0 => nav.normal_binding(k),
            _ => return,
        };
        if let Some(action) = Action::bound(binding) {
            self.navigation_action(action, register, nav.count, extend);
        }
    }
    /// Execute a named or bound action. The colon caller dismisses its prompt first.
    pub fn run_action(&mut self, action: Action, register: &mut Vec<String>) {
        if let InputState::Insert(state) = &self.interaction.input {
            if matches!(
                action,
                NormalMode
                    | MoveCharLeft
                    | MoveCharRight
                    | MoveLineUp
                    | MoveLineDown
                    | DeleteWordBackward
                    | DeleteWordForward
                    | KillToLineStart
                    | KillToLineEnd
                    | DeleteCharForward
                    | DeleteCharBackward
                    | InsertNewline
            ) {
                self.insert_action(action, matches!(state, InsertState::Grouped));
            }
            return;
        }
        let extend = self.mode() == Mode::Select;
        let Some(nav) = self.navigation() else { return };
        let count = take(&mut nav.count);
        self.navigation_action(action, register, count, extend);
    }
    pub(super) fn navigation_action(
        &mut self,
        action: Action,
        register: &mut Vec<String>,
        count: usize,
        extend: bool,
    ) {
        let n = count.max(1);
        let doc = self.buffer.document();
        let t = doc.slice(..);
        let mut sel = self.buffer.selection(&doc);
        match action {
            GotoLastModification => {
                let Some(pos) = self.buffer.undo.back().and_then(|rev| rev.last_edit_pos(&doc))
                else {
                    return;
                };
                sel = sel.transform(|r| r.put_cursor(t, pos, extend));
            }
            AlignViewCenter => {
                let layout = self.buffer.layout(self.wrap_cols);
                let row = layout.at(doc.char_to_byte(sel.primary().cursor(t))).row;
                self.top = row.saturating_sub(self.rows.saturating_sub(1) / 2);
                return;
            }
            GotoFileStart
            | GotoLine
            | GotoLastLine
            | GotoLineStart
            | GotoLineEnd
            | GotoFirstNonwhitespace
            | GotoColumn
            | GotoWindowTop
            | GotoWindowCenter
            | GotoWindowBottom => {
                let last = t.len_lines() - 1;
                let last_content = last.saturating_sub(usize::from(t.line(last).len_chars() == 0));
                let screen = matches!(action, GotoWindowTop | GotoWindowCenter | GotoWindowBottom)
                    .then(|| self.buffer.layout(self.wrap_cols));
                sel = sel.transform(|r| {
                    let line = r.cursor_line(t);
                    let start = t.line_to_char(line);
                    let end = line_end_char_index(&t, line);
                    let pos = match action {
                        GotoFileStart | GotoLine => t.line_to_char((n - 1).min(last_content)),
                        GotoLastLine => t.line_to_char(last_content),
                        GotoLineStart => start,
                        GotoLineEnd => prev_grapheme_boundary(t, end).max(start),
                        GotoColumn => nth_next_grapheme_boundary(t, start, n - 1).min(end),
                        GotoFirstNonwhitespace => {
                            match t.line(line).chars().position(|c| !c.is_whitespace()) {
                                Some(i) => start + i,
                                None => return r,
                            }
                        }
                        _ => {
                            let height = self.rows.saturating_sub(1);
                            let cells = screen.as_ref().unwrap();
                            let last = cells.last_row();
                            let bottom = height.min(last.saturating_sub(self.top));
                            let pad = 3.min(height / 2);
                            let row = match action {
                                GotoWindowTop => pad + n - 1,
                                GotoWindowBottom => bottom.saturating_sub(pad + n - 1),
                                _ => bottom / 2,
                            };
                            let row =
                                (self.top + row.max(pad).min(bottom.saturating_sub(pad))).min(last);
                            doc.byte_to_char(cells.row_start(row))
                        }
                    };
                    r.put_cursor(t, pos, extend)
                });
            }
            PageUp | PageDown | PageCursorHalfUp | PageCursorHalfDown => {
                self.page(
                    matches!(action, PageDown | PageCursorHalfDown),
                    matches!(action, PageCursorHalfUp | PageCursorHalfDown),
                    extend,
                );
                return;
            }
            Increment | Decrement => {
                let amount = n as i64 * if action == Decrement { -1 } else { 1 };
                self.transform_text(doc, sel, None, |s| {
                    integer(s, amount).or_else(|| date_time(s, amount))
                });
                return;
            }
            CopySelectionOnNextLine => sel = Self::copy_selections_below(&doc, &sel, n),
            AlignSelections => {
                use helix_core::visual_offset_from_block;
                let format = TextFormat {
                    tab_width: MARKDOWN_TAB_WIDTH as u16,
                    ..TextFormat::default()
                };
                let annotations = TextAnnotations::default();
                let mut columns: Vec<Vec<_>> = Vec::new();
                let mut rows = Vec::new();
                let mut previous = None;
                let mut column = 0;
                for r in &sel {
                    let row = t.char_to_line(r.head);
                    if row != t.char_to_line(r.anchor) {
                        self.msg = "Cannot align multiline selections".into();
                        return;
                    }
                    if previous == Some(row) {
                        column += 1;
                    } else {
                        previous = Some(row);
                        rows.push(0);
                        column = 0;
                    }
                    if column == columns.len() {
                        columns.push(Vec::new());
                    }
                    let (head, _) = visual_offset_from_block(
                        t,
                        t.line_to_char(row),
                        r.head,
                        &format,
                        &annotations,
                    );
                    columns[column].push((rows.len() - 1, r.from(), head.col));
                }
                let mut changes = Vec::new();
                for column in columns {
                    let target = column.iter().map(|&(row, _, x)| x + rows[row]).max().unwrap();
                    for (row, pos, x) in column {
                        let spaces = target - x - rows[row];
                        if spaces > 0 {
                            rows[row] += spaces;
                            changes.push((pos, pos, Some(" ".repeat(spaces).into())));
                        }
                    }
                }
                changes.sort_unstable_by_key(|change| change.0);
                let tx = Transaction::change(&doc, changes.into_iter());
                self.set_mode(Mode::Normal);
                self.apply(doc, sel, &tx, Placement::Transaction);
                return;
            }
            ExtendLineBelow => {
                sel = sel.transform(|r| {
                    let (first, last) = r.line_range(t);
                    let start = t.line_to_char(first);
                    let full = r.from() == start && r.to() == t.line_to_char(last + 1);
                    Range::new(
                        start,
                        t.line_to_char((last + n + usize::from(full)).min(t.len_lines())),
                    )
                });
            }
            OpenBelow | OpenAbove => {
                self.open_lines(doc, sel, action == OpenAbove, n);
                return;
            }
            InsertAtLineStart | InsertAtLineEnd => {
                self.interaction.input =
                    InputState::Insert(InsertState::Before(Spans::capture(&doc, &sel)));
                sel = sel.transform(|r| {
                    let line = r.cursor_line(t);
                    let pos = if action == InsertAtLineStart {
                        t.line_to_char(line)
                            + t.line(line).chars().position(|c| !c.is_whitespace()).unwrap_or(0)
                    } else {
                        line_end_char_index(&t, line)
                    };
                    Range::point(pos)
                });
                self.buffer.store_selection(&doc, &sel);
                return;
            }
            Search | Rsearch => {
                self.cmd.clear();
                self.set_input(InputState::Search(SearchPreview {
                    origin: self.buffer.spans.clone(),
                    mode: self.mode(),
                    reverse: action == Rsearch,
                    ..Default::default()
                }));
                return;
            }
            SearchNext | SearchPrev => {
                self.search_matches(action == SearchPrev, extend, n);
                return;
            }
            SearchSelectionDetectWordBoundaries => self.search_selection(&doc, &sel, true),
            JoinSelections => {
                self.join_lines(doc, sel);
                return;
            }
            Yank => {
                *register = sel.fragments(t).map(Cow::into_owned).collect();
                self.set_mode(Mode::Normal);
            }
            Indent | Unindent => {
                use helix_core::indent::{IndentStyle, auto_detect_indent_style};
                let style = auto_detect_indent_style(&doc).unwrap_or(IndentStyle::Spaces(2));
                let lines: BTreeSet<_> = sel
                    .iter()
                    .flat_map(|r| {
                        let (a, b) = r.line_range(t);
                        a..=b
                    })
                    .collect();
                let tx = Transaction::change(
                    &doc,
                    lines.into_iter().filter_map(|line| {
                        let start = t.line_to_char(line);
                        let chars = t.line(line);
                        if action == Unindent {
                            let mut width = 0;
                            let len = chars
                                .chars()
                                .take_while(|&c| {
                                    if width >= n * style.indent_width(MARKDOWN_TAB_WIDTH) {
                                        return false;
                                    }
                                    match c {
                                        ' ' => width += 1,
                                        '\t' => {
                                            width +=
                                                MARKDOWN_TAB_WIDTH - width % MARKDOWN_TAB_WIDTH;
                                        }
                                        _ => return false,
                                    };
                                    true
                                })
                                .count();
                            return (len > 0).then_some((start, start + len, None));
                        }
                        (!chars.chars().all(char::is_whitespace))
                            .then(|| (start, start, Some(style.as_str().repeat(n).into())))
                    }),
                );
                self.set_mode(Mode::Normal);
                self.apply(doc, sel, &tx, Placement::Transaction);
                return;
            }
            SwitchCase => {
                self.transform_text(doc, sel, None, |s| {
                    let mut out = String::new();
                    for c in s.chars() {
                        if c.is_lowercase() {
                            out.extend(c.to_uppercase());
                        } else if c.is_uppercase() {
                            out.extend(c.to_lowercase());
                        } else {
                            out.push(c);
                        }
                    }
                    (out != s).then_some(out)
                });
                return;
            }
            ReplaceWithYanked => {
                let Some(mut values) = paste_values(&doc, register, n) else { return };
                self.transform_text(doc, sel, Some(InputOrigin::Paste), |s| {
                    if s.is_empty() { None } else { values.next() }
                });
                return;
            }
            PasteAfter | PasteBefore => {
                let at = if action == PasteBefore { PasteAt::Before } else { PasteAt::After };
                if register.is_empty() {
                    return;
                }
                let after = if extend {
                    self.set_mode(Mode::Normal);
                    PasteResult::Map
                } else {
                    PasteResult::Select
                };
                self.paste(doc, sel, register, at, n, after);
                return;
            }
            MoveCharLeft | MoveCharRight | MoveVisualLineDown | MoveVisualLineUp | MoveLineDown
            | MoveLineUp => {
                let dir = if matches!(action, MoveCharRight | MoveVisualLineDown | MoveLineDown) {
                    Direction::Forward
                } else {
                    Direction::Backward
                };
                let horizontal = matches!(action, MoveCharLeft | MoveCharRight);
                let visual = (matches!(action, MoveVisualLineDown | MoveVisualLineUp)
                    && self.wrap_cols > 0)
                    .then(|| self.buffer.layout(self.wrap_cols));
                let f = if horizontal { move_horizontally } else { move_vertically };
                sel = sel.transform(|r| {
                    if let Some(cells) = &visual
                        && cells.last_row() > cells.last_line()
                    {
                        let at = doc.char_to_byte(r.cursor(t));
                        let (to, col) = visual_target(cells, at, r, dir == Direction::Forward, n);
                        let mut range = r.put_cursor(t, doc.byte_to_char(to), extend);
                        range.old_visual_position = Some((0, col));
                        return range;
                    }
                    f(
                        t,
                        r,
                        dir,
                        n,
                        if extend { Movement::Extend } else { Movement::Move },
                        &TextFormat::default(),
                        &mut TextAnnotations::default(),
                    )
                });
            }
            MoveNextWordStart
            | MoveNextWordEnd
            | MovePrevWordStart
            | MoveNextLongWordStart
            | MoveNextLongWordEnd
            | MovePrevLongWordStart => {
                let f = match action {
                    MoveNextWordStart => move_next_word_start,
                    MoveNextWordEnd => move_next_word_end,
                    MovePrevWordStart => move_prev_word_start,
                    MoveNextLongWordStart => move_next_long_word_start,
                    MoveNextLongWordEnd => move_next_long_word_end,
                    _ => move_prev_long_word_start,
                };
                sel = sel.transform(|r| {
                    let w = f(t, r, n);
                    if extend { r.put_cursor(t, w.cursor(t), true) } else { w }
                });
            }
            SelectAll => sel = Selection::single(0, t.len_chars()),
            CollapseSelection => sel = sel.transform(|r| Range::point(r.cursor(t))),
            TrimSelections => {
                let mut ranges = SmallVec::new();
                let mut primary = None;
                for (i, r) in sel.iter().enumerate() {
                    let fragment = r.fragment(t);
                    let trimmed = fragment.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let start =
                        r.from() + fragment.chars().take_while(|c| c.is_whitespace()).count();
                    if i == sel.primary_index() {
                        primary = Some(ranges.len());
                    }
                    ranges.push(
                        Range::new(start, start + trimmed.chars().count())
                            .with_direction(r.direction()),
                    );
                }
                sel = if ranges.is_empty() {
                    let pos = sel.primary().cursor(t);
                    Selection::single(pos, pos)
                } else {
                    let i = primary.unwrap_or(ranges.len() - 1);
                    Selection::new(ranges, i)
                };
            }
            RotateSelectionsBackward | RotateSelectionsForward => {
                let step = n % sel.len();
                let offset =
                    if action == RotateSelectionsBackward { sel.len() - step } else { step };
                sel.set_primary_index((sel.primary_index() + offset) % sel.len());
            }
            KeepPrimarySelection => {
                let r = sel.primary();
                sel = Selection::single(r.anchor, r.head);
            }
            SelectMode => {
                self.set_mode(if extend { Mode::Normal } else { Mode::Select });
                if !extend {
                    sel = sel.transform(|r| {
                        if r.is_empty() && r.head == t.len_chars() {
                            Range::new(prev_grapheme_boundary(t, r.head), r.head)
                        } else {
                            r
                        }
                    });
                }
            }
            NormalMode => self.set_mode(Mode::Normal),
            InsertMode | AppendMode => {
                self.interaction.input =
                    InputState::Insert(InsertState::Before(Spans::capture(&doc, &sel)));
                sel = sel.transform(|r| {
                    Range::point(if action == InsertMode { r.from() } else { r.to() })
                });
                self.buffer.store_selection(&doc, &sel);
                return;
            }
            DeleteSelection | ChangeSelection => {
                *register = sel.fragments(t).map(Cow::into_owned).collect();
                let tx = Transaction::delete_by_selection(&doc, &sel, |r| (r.from(), r.to()));
                let change = action == ChangeSelection;
                self.set_mode(if change { Mode::Insert } else { Mode::Normal });
                self.apply(
                    doc,
                    sel,
                    &tx,
                    if change { Placement::EndOfEdit } else { Placement::Transaction },
                );
                return;
            }
            Replace => self.navigation().unwrap().pending = Pending::Replace,
            FindNextChar
            | FindPrevChar
            | FindTillChar
            | TillPrevChar
            | SurroundAdd
            | SurroundReplace
            | SurroundDelete
            | SelectTextobjectAround
            | SelectTextobjectInner => {
                use helix_core::textobject::TextObject;
                let pending = match action {
                    SurroundAdd => MatchKey::Add,
                    SurroundReplace => MatchKey::Replace,
                    SurroundDelete => MatchKey::Delete,
                    SelectTextobjectAround => MatchKey::Object(TextObject::Around),
                    SelectTextobjectInner => MatchKey::Object(TextObject::Inside),
                    _ => MatchKey::Find(
                        if matches!(action, FindNextChar | FindTillChar) {
                            Direction::Forward
                        } else {
                            Direction::Backward
                        },
                        matches!(action, FindNextChar | FindPrevChar),
                    ),
                };
                *self.navigation().unwrap() =
                    Navigation { pending: Pending::Match(MatchState(pending)), count };
                return;
            }
            GotoNextParagraph | GotoPrevParagraph => {
                let motion = if action == GotoNextParagraph {
                    move_next_paragraph
                } else {
                    move_prev_paragraph
                };
                sel = sel.transform(|r| {
                    motion(t, r, n, if extend { Movement::Extend } else { Movement::Move })
                });
            }
            ShellPipe | ShellInsertOutput => {
                self.cmd.clear();
                self.set_mode(Mode::Shell(action == ShellInsertOutput));
            }
            SelectRegex | CommandMode | KeepSelections => {
                self.cmd.clear();
                self.set_mode(if action == SelectRegex {
                    Mode::Pattern
                } else if action == KeepSelections {
                    Mode::Keep
                } else {
                    Mode::Command
                });
            }
            Undo | Redo => {
                let direction =
                    if action == Undo { HistoryDirection::Undo } else { HistoryDirection::Redo };
                for _ in 0..n {
                    if !self.buffer.history(direction) {
                        break;
                    }
                    self.set_mode(Mode::Normal);
                }
                return;
            }
            SearchSelection
            | ExpandSelection
            | ShrinkSelection
            | RemoveSelections
            | SplitSelectionOnNewline
            | FlipSelections
            | RemovePrimarySelection => {
                self.alt_action(action);
                return;
            }
            DeleteWordBackward | DeleteWordForward | KillToLineStart | KillToLineEnd
            | DeleteCharForward | DeleteCharBackward | InsertNewline => {
                // A colon-invoked insert edit is a single edit, not an insert session.
                self.set_mode(Mode::Insert);
                self.insert_action(action, false);
                self.set_mode(Mode::Normal);
                return;
            }
        }
        self.buffer.set_selection(&doc, sel);
    }
}

#[cfg(test)]
mod line_command_tests {
    #[cfg(all(test, windows))]
    use std::fs::write;

    #[cfg(all(test, windows))]
    use tempfile::Builder;

    use super::*;

    fn editor(text: &str, ranges: &[(usize, usize)], primary: usize) -> Editor {
        let mut buffer = Buffer::new(text.to_owned().into());
        buffer.spans = Spans {
            ranges: ranges.into(),
            primary,
            ..Default::default()
        };
        Editor { buffer, ..Default::default() }
    }

    fn keys(e: &mut Editor, sequence: &str) {
        for c in sequence.chars() {
            e.key(K::Char(c));
        }
    }

    #[test]
    fn external_selections_skip_points_and_preserve_reversed_matches() {
        let e = editor("雨abc", &[(3, 0), (4, 4), (6, 4)], 1);
        assert_eq!(e.external_selections().collect::<Vec<_>>(), [0..3, 4..6]);
        let e = editor("雨", &[(0, 3)], 0);
        assert!(e.external_selections().next().is_none());
    }

    #[test]
    fn tracked_quotes_and_points_follow_a_multi_selection_edit_and_undo() {
        let mut e = editor("a  b  c", &[(0, 1), (3, 4), (6, 7)], 1);
        let tracked =
            e.buffer
                .track_ranges(vec![Some(4..6), Some(2..5), Some(1..3), Some(3..3), Some(4..4)]);
        e.run_action(ReplaceWithYanked, &mut vec!["猫".into()]);
        assert_eq!(e.buffer.text(), "猫  猫  猫");
        assert_eq!(*tracked.borrow(), [Some(8..10), None, Some(3..5), None, Some(8..8)]);
        keys(&mut e, "u");
        assert_eq!(*tracked.borrow(), [Some(4..6), None, Some(1..3), None, Some(4..4)]);
    }

    #[test]
    fn replace_enter_splits_at_the_cursor_and_undo_restores_the_character() {
        let mut e = editor("a猫b", &[(1, 4)], 0);
        keys(&mut e, "r");
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), "a\nb");
        assert!(e.mode() == Mode::Normal);
        keys(&mut e, "u");
        assert_eq!(e.buffer.text(), "a猫b");
    }

    #[test]
    fn replace_enter_uses_one_crlf_per_selected_grapheme() {
        let mut e = editor("ae\u{301}x b\r\n", &[(1, 5), (6, 7)], 0);
        keys(&mut e, "r");
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), "a\r\n\r\n \r\n\r\n");
    }

    #[test]
    fn replace_tab_is_literal_and_leaves_select_mode() {
        for key in [K::Tab, K::BackTab] {
            let mut e = editor("a猫b", &[(4, 0)], 0);
            keys(&mut e, "vr");
            e.key(key);
            assert_eq!(e.buffer.text(), "\t\tb");
            assert!(e.mode() == Mode::Normal);
        }
    }

    #[test]
    fn replace_ignores_empty_ranges_and_cancels_on_other_special_keys() {
        let mut e = editor("abc", &[(0, 1), (3, 3)], 0);
        for key in [K::Esc, K::Right] {
            keys(&mut e, "r");
            e.key(key);
            assert!(e.pending() == Pending::None);
            assert_eq!(e.buffer.spans.ranges.as_slice(), [(0, 1), (3, 3)]);
        }
        keys(&mut e, "r猫");
        assert_eq!(e.buffer.text(), "猫bc");
    }

    #[test]
    fn replace_repeats_the_last_register_and_uses_document_line_endings() {
        let mut e = editor("a b c\r\n", &[(0, 1), (2, 3), (4, 5)], 1);
        keys(&mut e, "2");
        e.run_action(ReplaceWithYanked, &mut vec!["猫\r".into(), "x\r\ny\n".into()]);
        assert_eq!(e.buffer.text(), "猫\r\n猫\r\n x\r\ny\r\nx\r\ny\r\n x\r\ny\r\nx\r\ny\r\n\r\n");
    }

    #[test]
    #[cfg_attr(windows, ignore = "requires a working default WSL distribution")]
    fn shell_insert_preserves_reversed_selections_and_rolls_back_failed_pipes() {
        let mut e = editor("a b", &[(0, 1), (3, 2)], 1);
        keys(&mut e, "|grep a && printf changed");
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), "a b");
        keys(&mut e, "!printf 猫");
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), "猫a 猫b");
        assert_eq!(e.buffer.spans.ranges.as_slice(), [(0, 3), (8, 5)]);
        assert_eq!(e.buffer.spans.primary, 1);
    }

    #[test]
    #[cfg_attr(windows, ignore = "requires a working default WSL distribution")]
    fn shell_prompt_preserves_quotes_and_routes_standard_streams() {
        let text = "test\nitest\ntest\n猫\n";
        let mut e = editor(text, &[(0, text.len())], 0);
        #[cfg(windows)]
        let dir = Builder::new().prefix("shell & dir ").tempdir().unwrap();
        #[cfg(windows)]
        {
            write(dir.path().join("cwd marker"), "").unwrap();
            e.path = dir.path().join("notes.md");
        }
        keys(&mut e, "|");
        #[cfg(windows)]
        keys(&mut e, r#"test -f "cwd marker" && "#);
        keys(&mut e, r#"printf '%s\n' "a & b" 'literal $HOME' && LC_ALL=C sort -u"#);
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), "a & b\nliteral $HOME\nitest\ntest\n猫\n", "{}", e.msg);

        let mut e = editor("keep", &[(0, 4)], 0);
        keys(
            &mut e,
            r#"!if read -r line || [ -n "$line" ]; then exit 8; fi; printf '%s' "two words: \"quoted\" ""#,
        );
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), "two words: \"quoted\" keep", "{}", e.msg);

        keys(&mut e, r"|printf 'discard this'; printf '%s' '失敗: bad argument' >&2; exit 7");
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), "two words: \"quoted\" keep");
        assert!(e.msg.contains("exit status: 7") || e.msg.contains("exit code: 7"), "{}", e.msg);
        assert!(e.msg.ends_with("失敗: bad argument"), "{}", e.msg);

        #[cfg(windows)]
        {
            e.msg.clear();
            e.path = r"\\wsl.localhost\Untitled Test Missing Distribution\notes.md".into();
            keys(&mut e, "|echo unexpected");
            e.key(K::Enter);
            assert!(e.msg.starts_with("Shell:") && e.msg.contains("WSL"), "{}", e.msg);
            assert_eq!(e.buffer.text(), "two words: \"quoted\" keep");
        }
    }

    #[test]
    fn select_regex_matches_digits_at_each_line_start() {
        let mut e = editor("1a\nx2\r\n3b\n 4", &[(0, 1)], 0);
        keys(&mut e, r"%s^\d");
        e.key(K::Enter);
        assert_eq!(e.buffer.spans.ranges.as_slice(), [(0, 1), (7, 8)]);
    }

    #[test]
    fn empty_select_regex_reuses_the_last_search_pattern() {
        let mut e = editor("foo foobar foo qux", &[(0, 3)], 0);
        keys(&mut e, "s");
        assert_eq!(e.regex_placeholder(), None);
        e.key(K::Esc);
        keys(&mut e, "*%s");
        assert_eq!(e.regex_placeholder(), Some(r"\bfoo\b"));
        assert_eq!(e.command_line(), "select: ▏");
        keys(&mut e, "q");
        assert_eq!(e.regex_placeholder(), None);
        e.key(K::Backspace);
        assert_eq!(e.regex_placeholder(), Some(r"\bfoo\b"));
        e.key(K::Enter);
        assert_eq!(e.buffer.spans.ranges.as_slice(), [(0, 3), (11, 14)]);
    }

    #[test]
    fn empty_selection_filters_reuse_the_last_search_pattern() {
        for (remove, expected) in [(false, &[(0, 9), (23, 31)][..]), (true, &[(10, 22)][..])] {
            let mut e = editor("foo stays\nfoobar stays\nalso foo", &[(0, 3)], 0);
            keys(&mut e, "*%");
            e.alt('s');
            if remove {
                e.alt('K');
            } else {
                e.key(K::Char('K'));
            }
            assert_eq!(e.regex_placeholder(), Some(r"\bfoo\b"));
            e.key(K::Enter);
            assert_eq!(e.buffer.spans.ranges.as_slice(), expected);
        }
    }

    #[test]
    fn tab_moves_a_list_item_and_its_children_by_the_parent_marker_width() {
        let text = "10. 親\r\n11. 子\r\n    - 孫\r\n12. 隣\r\n";
        let start = text.find("11.").unwrap();
        let mut e = editor(text, &[(start + 1, start + 2)], 0);
        keys(&mut e, "i");
        e.key(K::Tab);
        assert_eq!(e.buffer.text(), "10. 親\r\n\r\n    11. 子\r\n        - 孫\r\n12. 隣\r\n");
        assert_eq!(e.buffer.head, start + 7);
        e.key(K::BackTab);
        assert_eq!(e.buffer.text(), text.replacen("\r\n", "\r\n\r\n", 1));
        assert_eq!(e.buffer.head, start + 3);
        e.key(K::Esc);
        keys(&mut e, "u");
        assert_eq!(e.buffer.text(), text);
    }

    #[test]
    fn list_tab_requires_a_real_marker_and_a_previous_item() {
        for (text, at, expected) in [
            ("- A\n- B", 4, "- A\n  - B"),
            ("- A\n- B", 6, "- A\n  - B"),
            ("- A\n- B", 7, "- A\n- B\t"),
            ("- A\n- B", 0, "- A\n- B"),
            ("```\n- A\n```", 4, "```\n\t- A\n```"),
            ("> - A\n> - B", 9, "> - A\n>   - B"),
        ] {
            let mut e = editor(text, &[(at, at)], 0);
            keys(&mut e, "i");
            e.key(K::Tab);
            assert_eq!(e.buffer.text(), expected, "{text:?} at {at}");
        }
    }

    #[test]
    fn tab_through_table_cells_and_append_a_row() {
        let text = "| 猫\\|犬 | 色 |\r\n| :- | -: |\r\n";
        let mut e = editor(text, &[(2, 5)], 0);
        keys(&mut e, "i");
        e.key(K::Tab);
        assert_eq!(e.buffer.head, text.find('色').unwrap());
        for marker in [":-", "-:"] {
            e.key(K::Tab);
            assert_eq!(e.buffer.head, text.find(marker).unwrap());
            assert_eq!(&text[e.buffer.primary_range()], marker);
            assert_eq!(e.buffer.text(), text);
        }
        e.key(K::Tab);
        keys(&mut e, "白");
        e.key(K::Tab);
        keys(&mut e, "黒");
        e.key(K::BackTab);
        assert_eq!(&e.buffer.text()[e.buffer.head..], "白 | 黒 |\r\n");
        for marker in ["-:", ":-"] {
            e.key(K::BackTab);
            assert_eq!(e.buffer.head, text.find(marker).unwrap());
        }
        e.key(K::BackTab);
        assert_eq!(e.buffer.head, text.find('色').unwrap());
    }

    #[test]
    fn tab_selects_only_cell_contents_for_replacement_or_edge_editing() {
        let text = "| A | B |\n| - | - |\n| 1 |  下書き  |\n| 2 |  草稿 |";
        let pos = text.find('1').unwrap();
        let second = text.find('2').unwrap();
        let mut e = editor(text, &[(pos, pos + 1), (second, second + 1)], 1);
        keys(&mut e, "i");
        e.key(K::Tab);
        let primary = e.buffer.primary_range();
        assert_eq!(&text[primary.clone()], "草稿");
        e.replace(primary.start, primary.end, "完了");
        assert!(e.buffer.text().ends_with("| 1 |  完了  |\n| 2 |  完了 |"));
        e.key(K::BackTab);
        e.key(K::Right);
        keys(&mut e, "a");
        e.key(K::Tab);
        e.key(K::Left);
        keys(&mut e, "b");
        assert!(e.buffer.text().ends_with("| 1a |  b完了  |\n| 2a |  b完了 |"));
    }

    #[test]
    fn task_toggle_uses_real_markers_and_keeps_the_cursor_for_repeat_enter() {
        let text = "- [ ] 猫\n> - [X] 犬\n```\n- [ ] code\n```\n[ ] link";
        let mut e = editor(text, &[(0, text.len())], 0);
        e.buffer_builtin(Builtin::ToggleTask, "");
        assert_eq!(e.buffer.text(), "- [x] 猫\n> - [ ] 犬\n```\n- [ ] code\n```\n[ ] link");
        keys(&mut e, "u");
        assert_eq!(e.buffer.text(), text);
        e.wrap_cols = 80;
        e.press_text(0, 2, 1); // Bracket, not the checkbox interior.
        e.release_text(true);
        assert_eq!(e.buffer.text(), text);
        e.press_text(0, 3, 1);
        e.release_text(true);
        assert!(e.buffer.text().starts_with("- [x]"));
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), text);
        keys(&mut e, "i");
        e.key(K::Enter);
        assert!(e.buffer.text().starts_with("- [x]"));
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), text);
    }

    #[test]
    fn markdown_expansion_retraces_merged_selections_and_includes_line_endings() {
        let text = "# A\r\n- 詳しくは [設定方法](a.md)\r\n- next\r\n# B";
        let at = text.find('設').unwrap();
        let ranges = [(at + 3, at), (at + 6, at + 9)];
        let mut e = editor(text, &ranges, 1);
        let levels = [
            "設定方法",
            "[設定方法](a.md)",
            "- 詳しくは [設定方法](a.md)\r\n",
            "- 詳しくは [設定方法](a.md)\r\n- next\r\n",
            "# A\r\n- 詳しくは [設定方法](a.md)\r\n- next\r\n",
            text,
        ];
        for expected in levels {
            assert!(e.modified_key(K::Char('o'), KeyModifiers::ALT));
            let &[(a, b)] = &e.buffer.spans.ranges[..] else { panic!("expected merged selection") };
            assert_eq!(&text[a.min(b)..a.max(b)], expected);
        }
        e.alt('o'); // No extra step beyond the root.
        for _ in levels {
            assert!(e.modified_key(K::Down, KeyModifiers::ALT));
        }
        assert_eq!(e.buffer.spans.ranges.as_slice(), ranges);
        assert_eq!(e.buffer.spans.primary, 1);
    }

    #[test]
    fn last_modification_uses_the_primary_change_of_the_current_revision() {
        let mut e = editor("a猫b犬c", &[(1, 4), (5, 8)], 1);
        keys(&mut e, "dghg.");
        assert_eq!(e.buffer.head, 2); // abc, at the former 犬 after both deletions.
        keys(&mut e, "ug.");
        assert_eq!(e.buffer.spans.ranges.as_slice(), [(1, 4), (5, 8)]); // No older revision.
        keys(&mut e, "Ughvg.");
        assert_eq!(e.buffer.spans.ranges.as_slice(), [(0, 3)]);
    }

    #[test]
    fn zz_centers_the_primary_visual_row_without_touching_selections() {
        let ranges = [(0, 1), (16, 12)];
        let mut e = editor("abcdefghijklmnopq", &ranges, 1);
        e.wrap_cols = 2;
        e.rows = 4;
        keys(&mut e, "vzz");
        assert_eq!(e.top, 5); // Cursor at column 12: visual row 6, upper middle row 1.
        assert_eq!(e.buffer.spans.ranges.as_slice(), ranges);
        assert_eq!(e.buffer.spans.primary, 1);
        assert!(e.mode() == Mode::Select);
    }

    #[test]
    fn named_find_keeps_the_count_and_waits_for_a_real_argument() {
        let mut e = editor("a猫b猫c", &[(0, 1)], 0);
        let mut register = Vec::new();
        keys(&mut e, "2");
        e.run_action(Action::parse("find-next-char").unwrap(), &mut register);
        e.key(K::Char('猫'));
        e.run_action(Yank, &mut register);
        assert_eq!(register, ["a猫b猫"]);
    }

    #[test]
    fn newline_continues_markdown_at_each_caret_and_undoes_together() {
        let text = "9. 猫\r\n\r\n> - [X] 犬\r\n\r\n```md\r\n- [x] literal\r\n```";
        let ends: Vec<_> = ["猫", "犬", "literal"]
            .iter()
            .map(|s| {
                let at = text.find(s).unwrap() + s.len();
                (at, at)
            })
            .collect();
        let mut e = editor(text, &ends, 1);
        e.set_mode(Mode::Insert);
        e.key(K::Enter);
        let first =
            "9. 猫\r\n10. \r\n\r\n> - [X] 犬\r\n> - [ ] \r\n\r\n```md\r\n- [x] literal\r\n\r\n```";
        assert_eq!(e.buffer.text(), first);
        assert!(e.modified_key(K::Char('j'), KeyModifiers::CONTROL));
        assert_eq!(
            e.buffer.text(),
            first
                .replace("10. ", "")
                .replace("> - [ ] ", "> ")
                .replace("literal\r\n", "literal\r\n\r\n")
        );
        e.key(K::Esc);
        keys(&mut e, "u");
        assert_eq!(e.buffer.text(), text);
    }

    #[test]
    fn enter_outdents_each_blank_line_once_and_splits_before_text() {
        let text = "    \r\n  本文";
        let mut e = editor(text, &[(3, 3), (4, 4), (8, 8)], 0);
        e.set_mode(Mode::Insert);
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), "  \r\n  \r\n  本文");
        e.key(K::Esc);
        keys(&mut e, "u");
        assert_eq!(e.buffer.text(), text);
    }

    #[test]
    fn newline_preserves_indent_and_recognizes_block_markers() {
        for (text, expected) in [
            (" ", ""),
            ("- bullet 1\n  - bullet 2\n  - ", "- bullet 1\n  - bullet 2\n  "),
            ("- bullet 1\n  - bullet 2\n  ", "- bullet 1\n  - bullet 2\n"),
            ("\t  本文", "\t  本文\n\t  "),
            ("  + nested", "  + nested\n  + "),
            ("2) ordered", "2) ordered\n3) "),
            ("* [ ] todo", "* [ ] todo\n* [ ] "),
            ("> one\n> two", "> one\n> two\n> "),
            ("> > ", "> "),
            ("---", "---\n"),
            ("    - code", "    - code\n    "),
            ("```\n> example", "```\n> example\n"),
            ("- [ ]", ""),
        ] {
            let mut e = editor(text, &[(text.len(), text.len())], 0);
            e.set_mode(Mode::Insert);
            e.key(K::Enter);
            assert_eq!(e.buffer.text(), expected, "{text:?}");
        }
    }

    #[test]
    fn named_insert_edit_is_one_undoable_edit_outside_insert_mode() {
        let mut e = editor("ab\r\nc", &[(1, 1)], 0);
        let mut register = Vec::new();
        e.run_action(InsertNewline, &mut register);
        assert_eq!(e.buffer.text(), "a\r\nb\r\nc");
        assert!(e.mode() == Mode::Normal);
        e.run_action(Undo, &mut register);
        assert_eq!(e.buffer.text(), "ab\r\nc");
    }

    #[test]
    fn align_uses_unwrapped_columns_with_tabs_and_wide_text() {
        let mut e = editor("\t猫:x\na:y", &[(4, 5), (8, 9)], 0);
        keys(&mut e, "&");
        assert_eq!(e.buffer.text(), "\t猫:x\na   :y");
    }

    #[test]
    fn extend_lines_counts_partial_and_full_selections_separately() {
        let mut e = editor("aa\nb\nc\ndd\ne\n", &[(2, 1), (7, 10)], 1);
        keys(&mut e, "2x");
        assert_eq!(e.buffer.spans.ranges.as_slice(), [(0, 5), (7, 12)]);
        keys(&mut e, "x");
        assert_eq!(e.buffer.spans.ranges.as_slice(), [(0, 7), (7, 12)]);
        assert_eq!(e.buffer.spans.primary, 1);
    }

    #[test]
    fn mouse_selection_uses_graphemes_words_and_logical_lines() {
        let text = "猫かな犬\r\ne\u{301}nd";
        let mut e = editor(text, &[(0, 0)], 0);
        e.wrap_cols = 4;
        let selected = |e: &Editor| e.buffer.text()[e.buffer.primary_range()].to_owned();
        e.press_text(1, 0, 2);
        assert_eq!(selected(&e), "かな");
        e.press_text(1, 0, 3);
        assert_eq!(selected(&e), "猫かな犬\r\n");
        e.wrap_cols = 40;
        e.press_text(1, 0, 1);
        e.drag_text(0, 7);
        e.release_text(true);
        assert_eq!(selected(&e), "犬\r\ne\u{301}");
    }

    #[test]
    fn insert_arrows_and_clicks_keep_a_grapheme_aligned_caret() {
        let mut e = editor("猫e\u{301}犬\n犬abc", &[(0, 3)], 0);
        e.wrap_cols = 20;
        keys(&mut e, "i");
        e.press_text(0, 1, 1); // Second display column of the first wide character.
        for key in [K::Right, K::Right, K::Left, K::Down, K::Right, K::Up] {
            e.key(key);
        }
        keys(&mut e, "!");
        assert_eq!(e.buffer.text(), "猫e\u{301}!犬\n犬abc");
    }

    #[test]
    fn escape_after_open_below_stays_on_the_new_line() {
        for (text, head) in [("猫\r\n犬", "猫\r\n".len()), ("猫", "猫\n".len())] {
            let mut e = editor(text, &[(0, 3)], 0);
            keys(&mut e, "o");
            e.key(K::Esc);
            assert_eq!(e.buffer.head, head);
        }
    }

    #[test]
    fn open_each_counted_line_with_an_indented_caret_and_one_undo() {
        let original = "  猫\r\n犬";
        for (cmd, expected) in [
            ("2o!", "  猫\r\n  !\r\n  !\r\n犬\r\n!\r\n!"),
            ("2O!", "  !\r\n  !\r\n  猫\r\n!\r\n!\r\n犬"),
        ] {
            let ranges = [(2, 5), (7, 10)];
            let mut e = editor(original, &ranges, 1);
            keys(&mut e, cmd);
            assert!(e.mode() == Mode::Insert);
            assert_eq!(e.buffer.text(), expected);
            assert_eq!(e.buffer.spans.primary, 1);
            e.key(K::Esc);
            keys(&mut e, "u");
            assert_eq!(e.buffer.text(), original);
            assert_eq!(e.buffer.spans.ranges.as_slice(), ranges);
            assert_eq!(e.buffer.spans.primary, 1);
        }
    }

    #[test]
    fn insert_at_cursor_lines_ignores_count_and_distinguishes_blank_from_indented() {
        for (cmd, expected) in [("3I!", "  !ab\r\n!  \r\n\t!猫"), ("3A!", "  ab!\r\n  !\r\n\t猫!")]
        {
            let mut e = editor("  ab\r\n  \r\n\t猫", &[(0, 4), (7, 6), (11, 14)], 2);
            keys(&mut e, cmd);
            assert_eq!(e.buffer.text(), expected);
            assert_eq!(e.buffer.spans.primary, 2);
        }
    }

    #[test]
    fn copy_selections_skips_short_rows_and_preserves_visual_columns_and_direction() {
        let mut e = editor("\tab\nx\n猫cd\n  ef", &[(0, 1), (3, 1)], 1);
        keys(&mut e, "2C");
        assert_eq!(
            e.buffer.spans.ranges.as_slice(),
            [(0, 1), (3, 1), (4, 5), (6, 9), (11, 9), (16, 14)]
        );
        assert_eq!(e.buffer.spans.primary, 5);
    }

    #[test]
    fn copy_selection_uses_the_grapheme_covering_the_visual_column() {
        for (text, sequence, expected) in [
            ("abcX日本\nx\n日本YZ", "lllCi!", "abc!X日本\nx\n日!本YZ"),
            ("abcX日本\n日本YZ", "Ci!", "!abcX日本\n!日本YZ"),
            ("日Xabc\n日本YZ", "lCi!", "日!Xabc\n日!本YZ"),
        ] {
            let mut e = editor(text, &[(0, 1)], 0);
            keys(&mut e, sequence);
            assert_eq!(e.buffer.text(), expected, "{sequence}");
        }
    }

    #[test]
    fn copy_multiline_selection_steps_by_its_height() {
        let mut e = editor("ab\ncd\nef\ngh\nij", &[(1, 4)], 0);
        keys(&mut e, "9C");
        assert_eq!(e.buffer.spans.ranges.as_slice(), [(1, 4), (7, 10)]);
        assert_eq!(e.buffer.spans.primary, 1);
    }
}
