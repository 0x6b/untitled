use rune::{Color, El, el};
use rune_kit::{Kit, popover::raised};
use unicode_segmentation::UnicodeSegmentation;
use untitled_layout::{RowIndex, whitespace_mark};

use super::{Metrics, PaintedCell, WIDE, render_row};
use crate::{git_marks::Change, review::change_colors};

fn cell(col: usize, width: usize, value: &str, color: Color) -> PaintedCell<'_> {
    PaintedCell {
        col,
        width,
        value,
        color,
        bold: false,
        background: None,
        bar: None,
        underline: false,
        strike: None,
    }
}

// Bound layout work even when the whole file is one changed paragraph.
fn wrapped<'a>(
    value: &'a str,
    cols: usize,
    limit: usize,
    ink: Color,
    sign: (&'static str, Color),
) -> Vec<Vec<PaintedCell<'a>>> {
    let mut index = RowIndex::default();
    index.set_wide_glyphs(WIDE);
    index.set_wrap_indent(2);
    let end = value
        .grapheme_indices(true)
        .nth(cols * limit)
        .map_or(value.len(), |(i, _)| i);
    let layout = index.layout(&value[..end], cols);
    let mut rows = Vec::new();
    for c in layout.cells_from_row(0).take_while(|c| c.at < end && c.row < limit) {
        if c.row_start {
            rows.push(Vec::new());
        }
        if c.line_start {
            rows[c.row].push(cell(0, 1, sign.0, sign.1));
        }
        let mark = whitespace_mark(&c, value);
        let color = if mark.is_some() { ink.alpha(0.45) } else { ink };
        rows[c.row].push(cell(c.col + 2, c.width, mark.unwrap_or(c.glyph), color));
    }
    rows
}

pub(super) fn card(
    change: &Change,
    at: usize,
    kit: &Kit,
    m: Metrics,
    ligatures: bool,
    (width, height, y): (f32, f32, f32),
) -> Option<El> {
    let (red, green) = change_colors(kit);
    let ink = Color::srgb(m.theme["ui.text"].fg.unwrap());
    let sides = [(&change.before, "-", red), (&change.after, "+", green)];
    let count = sides.iter().filter(|(s, _, _)| !s.is_empty()).count();
    let limit = (((height - 16.) / m.line) as usize).min(12) / count;
    let cols = ((width - 32.) / m.cell).min(76.) as usize;
    if limit == 0 || cols < 8 {
        return None;
    }
    let mut lines = Vec::new();
    let mut longest = 0;
    for (value, sign, color) in sides {
        if value.is_empty() {
            continue;
        }
        let mut rows = wrapped(value, cols - 3, limit + 1, ink, (sign, color));
        let offset = at - change.lines.start;
        let mut skipped = false;
        if rows.len() > limit && offset > 0 {
            let start = value
                .match_indices('\n')
                .take(offset)
                .map(|(i, _)| i + 1)
                .filter(|&i| i < value.len())
                .last()
                .unwrap_or(0);
            skipped = start > 0;
            rows = wrapped(&value[start..], cols - 3, limit + 1, ink, (sign, color));
        }
        let more = rows.len() > limit;
        for (i, mut row) in rows.into_iter().take(limit).enumerate() {
            if (i == 0 && skipped) || (i + 1 == limit && more) {
                row.push(cell(cols - 1, 1, "…", color));
            }
            let last = row.last().unwrap();
            longest = longest.max(last.col + last.width);
            lines.push((render_row(&row, m, ligatures), color));
        }
    }
    let w = longest as f32 * m.cell + 12.;
    let h = lines.len() as f32 * m.line + 8.;
    let mut card = el().key("git-preview").size(w, h);
    for (i, (line, color)) in lines.into_iter().enumerate() {
        card = card.child(
            el().size(w - 8., m.line)
                .fill(color.alpha(0.1))
                .absolute(4., 4. + i as f32 * m.line)
                .child(line.absolute(2., 0.)),
        );
    }
    Some(raised(kit, card, kit.radius.md).absolute(16., (y - 4.).min(height - h - 4.).max(4.)))
}

#[test]
fn only_logical_lines_get_signs_and_the_virtual_eof_is_hidden() {
    let ink = Color::srgb(0);
    let rows = wrapped("猫猫猫\n\n", 5, 4, ink, ("+", ink));
    let text: Vec<String> = rows.iter().map(|r| r.iter().map(|c| c.value).collect()).collect();
    assert_eq!(text, ["+猫猫", "猫¶", "+¶"]);
    assert_eq!(rows[1][0].col, 4);
}
