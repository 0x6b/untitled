use std::{iter::once, ops::Range, ptr::eq, rc::Rc};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

mod utf16;
pub use utf16::{Surrogate, Utf16Range};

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
        RowIndex::default().layout(text, cols).cells_from_row(0)
            .map(|c| whitespace_mark(&c, text)).collect::<Vec<_>>()
    };
    assert_eq!(marks("\t\r\n    \n", 8), [Some("→   "), Some("↵"), None, None, Some("┆"), None, Some("↵"), None]);
    assert_eq!(marks("a\t", 3), [None, Some("→  "), None]);
    assert_eq!(marks("猫\t", 4), [None, Some("→ "), None]);
    assert_eq!(marks("\t", 1), [Some("→"), None]);
}

#[derive(Clone, Copy)]
struct RowStart {
    at: usize,
    col: usize,
    line: usize,
    line_start: bool,
    indent: Option<usize>,
}

fn scan<'a>(
    text: &'a str,
    cols: usize,
    wide: &'static [(char, char)],
    wrap_indent: usize,
    mut row: usize,
    start: RowStart,
) -> impl Iterator<Item = Cell<'a>> {
    let (mut col, mut line, mut line_start, mut indent) =
        (start.col, start.line, start.line_start, start.indent);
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
            if wrap_indent != 0 && !matches!(g, " " | "\t")
                && let Some(leading) = indent
                && leading + wrap_indent <= cols.saturating_sub(2)
            {
                continuation = leading + wrap_indent;
            }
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
                col,
                width,
                glyph,
                indent: indent.filter(|_| matches!(g, " " | "\t")),
            };
            indent = if newline { Some(0) } else { cell.indent.map(|n| n + width) };
            line_start = newline;
            if newline {
                line += 1;
                row += 1;
                col = 0;
                continuation = 0;
            } else {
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
        let line_at = |at| rows[rows.partition_point(|r| r.at <= at) - 1].line;
        let mut edits = edits.iter().peekable();
        let mut replacement = Vec::new();
        let mut first = None;
        let mut last = 0;
        let (mut bytes, mut lines) = (0isize, 0isize);
        while let Some(mut edit) = edits.next() {
            let line = line_at(edit.old.start);
            let from = rows.partition_point(|r| r.line < line);
            if first.is_some() {
                replacement.extend(rows[last..from].iter().map(|r| RowStart {
                    at: r.at.checked_add_signed(bytes).unwrap(),
                    line: r.line.checked_add_signed(lines).unwrap(),
                    ..*r
                }));
            }
            first.get_or_insert(from);
            loop {
                let end_line = line_at(edit.old.end);
                last = rows.partition_point(|r| r.line <= end_line);
                // Edits on the same logical line must be rewrapped together.
                let Some(next) = edits.next_if(|e| rows.get(last).is_none_or(|r| e.old.start < r.at))
                else { break };
                edit = next;
            }
            let at = rows[from].at.checked_add_signed(bytes).unwrap();
            let line = line.checked_add_signed(lines).unwrap();
            bytes = edit.new_end as isize - edit.old.end as isize;
            let stop = rows
                .get(last)
                .map_or(new.len(), |r| r.at.checked_add_signed(bytes).unwrap());
            let segment = &new[at..stop];
            replacement.extend(
                row_starts(segment, self.cols, self.wide, self.wrap_indent)
                    .take_while(|r| last == rows.len() || r.at < segment.len())
                    .map(|r| RowStart { at: at + r.at, line: line + r.line, ..r }),
            );
            if let Some(next) = rows.get(last) {
                lines = (replacement.last().unwrap().line + 1) as isize - next.line as isize;
            }
        }
        if bytes != 0 || lines != 0 {
            for r in &mut rows[last..] {
                r.at = r.at.checked_add_signed(bytes).unwrap();
                r.line = r.line.checked_add_signed(lines).unwrap();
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
            rows.extend(row_starts(text, cols, self.wide, self.wrap_indent));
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
) -> impl Iterator<Item = RowStart> {
    let first = RowStart { at: 0, col: 0, line: 0, line_start: true, indent: Some(0) };
    scan(text, cols, wide, wrap_indent, 0, first)
        .filter(|c| c.row_start)
        .map(|c| RowStart {
            at: c.at,
            col: c.col,
            line: c.line,
            line_start: c.line_start,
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
