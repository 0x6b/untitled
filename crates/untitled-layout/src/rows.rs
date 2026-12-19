use std::{
    iter::{from_fn, once},
    ops::Range,
    ptr::eq,
    rc::Rc,
};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Fit a page around the entire clause without renumbering the visible candidates.
pub fn candidate_panel<T>(
    mut page: Vec<T>,
    clause: Range<usize>,
    rows: usize,
    border: usize,
    selected: impl Fn(&T) -> bool,
) -> Option<(usize, Vec<T>)> {
    let above = clause.start;
    let below = rows.saturating_sub(clause.end);
    let upwards = page.len() + border > below && above > below;
    let space = if upwards { above } else { below };
    let len = page.len().min(space.saturating_sub(border));
    if len == 0 {
        return None;
    }
    let selected = page.iter().position(selected).unwrap_or(0);
    let start = (selected + 1).saturating_sub(len);
    page.truncate(start + len);
    page.drain(..start);
    let top = if upwards { above - len - border } else { clause.end };
    Some((top, page))
}

#[test]
fn candidate_panel_fits_around_the_whole_clause_and_keeps_selection_visible() {
    let page = || vec![1, 2, 3, 4];
    let panel = |clause, rows, border| candidate_panel(page(), clause, rows, border, |&i| i == 4);
    assert_eq!(panel(6..8, 12, 0), Some((8, page())));
    assert_eq!(panel(6..8, 11, 0), Some((2, page())));
    assert_eq!(panel(6..8, 13, 2), Some((0, page())));
    assert_eq!(panel(11..12, 12, 2), Some((5, page())));
    assert_eq!(panel(4..5, 8, 2), Some((0, vec![3, 4])));
    assert_eq!(panel(2..3, 5, 2), None);
}

/// Ranges refer to the original text; ends include all earlier edits in the batch.
pub struct ByteEdit {
    pub old: Range<usize>,
    pub new_end: usize,
}

// A frame is a layout of the buffer. The last cell is the virtual EOF cursor.
pub struct Cell<'a> {
    pub at: usize,
    pub row: usize,
    pub row_start: bool,
    pub line: usize,
    pub line_start: bool,
    /// Zero-based grapheme offset in the logical line, across soft wraps.
    pub grapheme: usize,
    pub col: usize,
    pub width: usize,
    pub glyph: &'a str,
    // Column in the logical line's leading whitespace, across soft wraps.
    indent: Option<usize>,
}
impl Cell<'_> {
    pub fn number(&self, current: usize) -> usize {
        if self.line == current { current + 1 } else { self.line.abs_diff(current) }
    }
}
pub fn whitespace_mark(c: &Cell<'_>, text: &str) -> Option<&'static str> {
    let byte = text.as_bytes().get(c.at)?;
    if *byte == b'\n' || (*byte == b'\r' && text.as_bytes().get(c.at + 1) == Some(&b'\n')) {
        return Some("↵");
    }
    if *byte == b'\t' {
        return Some(["→", "→ ", "→  ", "→   "][c.width - 1]);
    }
    let col = c.indent?;
    (col >= 2
        && col.is_multiple_of(2)
        && matches!(text.as_bytes().get(c.at + 1), Some(b' ' | b'\t')))
    .then_some("┆")
}

#[test]
fn whitespace_tracks_tab_stops_wraps_and_line_endings() {
    let marks = |text: &str, cols| {
        RowIndex::default()
            .layout(text, cols)
            .cells_from_row(0)
            .map(|c| whitespace_mark(&c, text))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        marks("\t\r\n    \n", 8),
        [Some("→   "), Some("↵"), None, None, Some("┆"), None, Some("↵"), None]
    );
    assert_eq!(marks("a\t", 3), [None, Some("→  "), None]);
    assert_eq!(marks("猫\t", 4), [None, Some("→ "), None]);
    assert_eq!(marks("\t", 1), [Some("→"), None]);
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
struct RowStart {
    at: usize,
    col: usize,
    line: usize,
    grapheme: usize,
    indent: Option<usize>,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct RowDelta {
    bytes: isize,
    lines: isize,
}

impl RowDelta {
    fn apply(self, row: &mut RowStart) {
        row.at = row.at.checked_add_signed(self.bytes).unwrap();
        row.line = row.line.checked_add_signed(self.lines).unwrap();
    }
}

// Rewrap edits sharing a logical line together. Only the last edit's cumulative
// byte offset matters for the rows following each group.
fn edit_groups<'a>(
    rows: &'a [RowStart],
    edits: &'a [ByteEdit],
) -> impl Iterator<Item = (Range<usize>, &'a ByteEdit)> + 'a {
    let line_at = |at| rows[rows.partition_point(|r| r.at <= at) - 1].line;
    let mut edits = edits.iter().peekable();
    from_fn(move || {
        let mut edit = edits.next()?;
        // An edit can change the previous grapheme and move it across a wrap.
        // Restart one row before that grapheme, but never cross a hard newline.
        let line = line_at(edit.old.start);
        let from = rows
            .partition_point(|r| r.line < line)
            .max(rows.partition_point(|r| r.at < edit.old.start).saturating_sub(2));
        loop {
            let end_line = line_at(edit.old.end);
            let last = rows.partition_point(|r| r.line <= end_line);
            let Some(next) = edits.next_if(|e| rows.get(last).is_none_or(|r| e.old.start < r.at))
            else {
                return Some((from..last, edit));
            };
            edit = next;
        }
    })
}

#[test]
fn incremental_rows_match_full_layout_after_batched_edits() {
    let old =
        "  猫abcdef\tg\r\n短い\n\t👩‍💻xyz\n\n  long wrapped line with 猫と犬 and e\u{301} at the end";
    let offsets: Vec<_> = old.char_indices().map(|(i, _)| i).chain(once(old.len())).collect();
    let inserts = ["", "\n", "猫", "\r\n", "\t", "a\nb", "e\u{301}", "\u{301}", "\u{200d}"];
    let mut seed = 42u32;
    let mut pick = |limit| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 8) as usize % limit
    };
    for (cols, indent) in [(1, 0), (5, 2), (8, 2), (12, 0)] {
        let mut base = RowIndex::default();
        base.set_wrap_indent(indent);
        base.layout(old, cols);
        for _ in 0..256 {
            let mut new = String::new();
            let mut edits = Vec::new();
            let mut cursor = 0;
            let mut i = pick(offsets.len());
            while i < offsets.len() {
                let start = offsets[i];
                i += pick((offsets.len() - i).min(4));
                new.push_str(&old[cursor..start]);
                new.push_str(inserts[pick(inserts.len())]);
                cursor = offsets[i];
                edits.push(ByteEdit { old: start..cursor, new_end: new.len() });
                i += 1 + pick(7);
            }
            new.push_str(&old[cursor..]);
            let mut index = base.clone();
            index.update(&new, &edits);
            let mut fresh = RowIndex::default();
            fresh.set_wrap_indent(indent);
            assert_eq!(index.layout(&new, cols).rows, fresh.layout(&new, cols).rows, "{new:?}");
        }
    }
}

fn scan<'a>(
    text: &'a str,
    cols: usize,
    wide: &'static [(char, char)],
    wrap_indent: usize,
    mut row: usize,
    start: RowStart,
) -> impl Iterator<Item = Cell<'a>> {
    let (mut col, mut line, mut grapheme) = (start.col, start.line, start.grapheme);
    let mut indent = if grapheme == 0 { Some(0) } else { start.indent };
    let mut continuation = start.col;
    text[start.at..]
        .grapheme_indices(true)
        .chain(once((text.len() - start.at, "")))
        .map(move |(offset, g)| {
            let newline = matches!(g, "\n" | "\r\n");
            let natural = g.width();
            let (mut glyph, mut width) = match g {
                "\t" => ("    ", 4 - col % 4),
                _ if newline || g.is_empty() => (" ", 1),
                _ if g.chars().any(char::is_control) || natural == 0 => ("�", 1),
                _ if natural == 1 && !wide.is_empty() && !g.is_ascii() => {
                    let base = g.chars().next().unwrap();
                    let i = wide.partition_point(|&(_, end)| end < base);
                    (g, if wide.get(i).is_some_and(|&(start, _)| start <= base) { 2 } else { 1 })
                }
                _ => (g, natural),
            };
            // A continuation must still fit a full-width character.
            if wrap_indent != 0
                && !matches!(g, " " | "\t")
                && let Some(leading) = indent
                && leading + wrap_indent <= cols.saturating_sub(2)
            {
                continuation = leading + wrap_indent;
            }
            let line_start = grapheme == 0;
            let wrapped = offset != 0 && !line_start && col + width > cols;
            if wrapped {
                row += 1;
                col = continuation;
                if g == "\t" {
                    width = 4 - col % 4;
                }
            }
            if width > cols - col {
                width = cols - col;
                if g != "\t" {
                    glyph = "�";
                }
            }
            let cell = Cell {
                at: start.at + offset,
                row,
                row_start: offset == 0 || line_start || wrapped,
                line,
                line_start,
                grapheme,
                col,
                width,
                glyph,
                indent: indent.filter(|_| matches!(g, " " | "\t")),
            };
            indent = if newline { Some(0) } else { cell.indent.map(|n| n + width) };
            if newline {
                grapheme = 0;
                line += 1;
                row += 1;
                col = 0;
                continuation = 0;
            } else {
                grapheme += 1;
                col += width;
            }
            cell
        })
}

// Keep a restart point for each display row rather than a Cell for each grapheme.
pub struct Layout<'a> {
    pub text: &'a str,
    cols: usize,
    wrap_indent: usize,
    wide: &'static [(char, char)],
    rows: Rc<Vec<RowStart>>,
}
#[derive(Clone, Default)]
pub struct RowIndex {
    cols: usize,
    wrap_indent: usize,
    wide: &'static [(char, char)],
    rows: Rc<Vec<RowStart>>,
}
impl RowIndex {
    /// Extra columns beyond the logical line's indentation. Zero disables hanging indents.
    pub fn set_wrap_indent(&mut self, columns: usize) {
        if self.wrap_indent != columns {
            self.wrap_indent = columns;
            self.cols = 0;
        }
    }

    /// Sorted, disjoint ranges of normally narrow characters drawn wide by the frontend.
    pub fn set_wide_glyphs(&mut self, wide: &'static [(char, char)]) {
        if !eq(self.wide, wide) {
            self.wide = wide;
            self.cols = 0;
            self.rows = Rc::default();
        }
    }

    pub fn gutter(&self, text: &str, cols: usize) -> usize {
        // Before the first layout we don't yet have a last display row.
        let last_line = self
            .rows
            .last()
            .map_or_else(|| text.bytes().filter(|&b| b == b'\n').count(), |row| row.line);
        ((last_line + 1).ilog10() as usize + 2)
            .max(4)
            .min(cols.saturating_sub(2))
    }

    pub fn update(&mut self, new: &str, edits: &[ByteEdit]) {
        if self.cols == 0 || edits.is_empty() {
            return;
        }
        let rows = Rc::make_mut(&mut self.rows);
        let mut replacement = Vec::new();
        let mut first = None;
        let mut last = 0;
        let mut delta = RowDelta::default();
        for (group, edit) in edit_groups(rows, edits) {
            if first.is_some() {
                replacement.extend(rows[last..group.start].iter().copied().map(|mut row| {
                    delta.apply(&mut row);
                    row
                }));
            }
            first.get_or_insert(group.start);
            last = group.end;
            let mut start = rows[group.start];
            delta.apply(&mut start);
            delta.bytes = edit.new_end as isize - edit.old.end as isize;
            let stop = rows
                .get(last)
                .map_or(new.len(), |r| r.at.checked_add_signed(delta.bytes).unwrap());
            let mut tail = rows[group].iter().peekable();
            for row in row_starts(&new[..stop], self.cols, self.wide, self.wrap_indent, start) {
                if last != rows.len() && row.at == stop {
                    break;
                }
                replacement.push(row);
                if row.at <= edit.new_end {
                    continue;
                }
                // Once wrapping agrees beyond the final edit, the remaining rows
                // of this line only need new byte, line and grapheme offsets.
                let at = edit.old.end + (row.at - edit.new_end);
                while tail.next_if(|old| old.at < at).is_some() {}
                let Some(old) = tail.next_if(|old| old.at == at) else { continue };
                if old.col == row.col && old.indent == row.indent {
                    replacement.extend(tail.map(|r| RowStart {
                        at: row.at + (r.at - old.at),
                        line: row.line,
                        grapheme: row.grapheme + (r.grapheme - old.grapheme),
                        ..*r
                    }));
                    break;
                }
            }
            if let Some(next) = rows.get(last) {
                delta.lines = (replacement.last().unwrap().line + 1) as isize - next.line as isize;
            }
        }
        if delta != RowDelta::default() {
            for row in &mut rows[last..] {
                delta.apply(row);
            }
        }
        rows.splice(first.unwrap()..last, replacement);
    }

    pub fn layout<'a>(&mut self, text: &'a str, cols: usize) -> Layout<'a> {
        let cols = cols.max(1);
        if self.cols != cols {
            self.cols = cols;
            let rows = Rc::make_mut(&mut self.rows);
            rows.clear();
            let first = RowStart {
                at: 0,
                col: 0,
                line: 0,
                grapheme: 0,
                indent: Some(0),
            };
            rows.extend(row_starts(text, cols, self.wide, self.wrap_indent, first));
        }
        Layout {
            text,
            cols,
            wrap_indent: self.wrap_indent,
            wide: self.wide,
            rows: self.rows.clone(),
        }
    }
}
fn row_starts(
    text: &str,
    cols: usize,
    wide: &'static [(char, char)],
    wrap_indent: usize,
    first: RowStart,
) -> impl Iterator<Item = RowStart> {
    scan(text, cols, wide, wrap_indent, 0, first)
        .filter(|c| c.row_start)
        .map(|c| RowStart {
            at: c.at,
            col: c.col,
            line: c.line,
            grapheme: c.grapheme,
            indent: c.indent,
        })
}
impl<'a> Layout<'a> {
    pub fn last_row(&self) -> usize {
        self.rows.len() - 1
    }

    pub fn last_line(&self) -> usize {
        self.rows.last().unwrap().line
    }

    pub fn row_start(&self, row: usize) -> usize {
        self.rows[row].at
    }

    pub fn visible_bytes(&self, top: usize, height: usize) -> Range<usize> {
        let end = self.rows.get(top + height).map_or(self.text.len(), |r| r.at);
        self.rows[top].at..end
    }
    pub fn cells_from_row(&self, row: usize) -> impl Iterator<Item = Cell<'a>> + use<'a> {
        scan(self.text, self.cols, self.wide, self.wrap_indent, row, self.rows[row])
    }
    pub fn at(&self, byte: usize) -> Cell<'a> {
        let row = self.rows.partition_point(|s| s.at <= byte) - 1;
        self.cells_from_row(row).find(|c| c.at >= byte).unwrap()
    }
    pub fn at_col(&self, row: usize, col: usize) -> Cell<'a> {
        let mut cells = self.cells_from_row(row);
        let first = cells.next().unwrap();
        cells
            .take_while(|c| c.row == row && c.col <= col)
            .last()
            .unwrap_or(first)
    }
}
