use std::iter::{from_fn, once};

use startup::clock;
use untitled_core::theme::{Style, Theme};
#[cfg(test)]
use untitled_layout::RowIndex;
use untitled_layout::{Cell as LayoutCell, Layout};

use super::*;

pub(super) fn cursor_style(theme: &Theme, primary: bool, japanese: bool) -> Style {
    let scope = if japanese {
        "ui.menu.selected"
    } else if primary {
        "ui.cursor.primary"
    } else {
        "ui.cursor"
    };
    theme[scope]
}

#[derive(Default, PartialEq)]
struct CellStyle {
    background: Option<&'static str>,
    syntax: Option<usize>,
    cursor: Option<bool>,
    composing: bool,
    review: Option<bool>,
    origin: Option<InputOrigin>,
}

// Join only for painting, after recording each cell's hit target. A cursor or
// input-origin gradient needs its own cell even when its neighbors match.
fn paint_cells<'a>(
    text: &'a str,
    cells: impl Iterator<Item = (LayoutCell<'a>, CellStyle)>,
) -> impl Iterator<Item = (LayoutCell<'a>, CellStyle)> {
    let mut cells = cells.peekable();
    let punctuation =
        |c: &LayoutCell<'_>| c.glyph.len() == 1 && c.glyph.as_bytes()[0].is_ascii_punctuation();
    from_fn(move || {
        let (mut c, style) = cells.next()?;
        if punctuation(&c) && !style.composing && style.cursor.is_none() && style.origin.is_none() {
            while cells
                .next_if(|(next, other)| next.row == c.row && *other == style && punctuation(next))
                .is_some()
            {
                c.width += 1;
            }
            c.glyph = &text[c.at..c.at + c.width];
        }
        Some((c, style))
    })
}

#[core::prelude::v1::test]
fn ligatures_preserve_columns_and_stop_at_wraps_and_cell_styles() {
    let text = "猫!=a->b=>cd==";
    let layout = RowIndex::default().layout(text, 6);
    let cells = layout.cells_from_row(0).map(|c| {
        let mut style = CellStyle::default();
        match c.at {
            10 => style.cursor = Some(true),
            13 => style.background = Some("ui.selection"),
            _ => {}
        }
        (c, style)
    });
    let painted = paint_cells(text, cells)
        .map(|(c, _)| (c.glyph, c.col, c.width))
        .collect::<Vec<_>>();
    assert_eq!(
        painted,
        [
            ("猫", 0, 2),
            ("!=", 2, 2),
            ("a", 4, 1),
            ("-", 5, 1),
            (">", 0, 1),
            ("b", 1, 1),
            ("=", 2, 1),
            (">", 3, 1),
            ("c", 4, 1),
            ("d", 5, 1),
            ("=", 0, 1),
            ("=", 1, 1),
            (" ", 2, 1),
        ]
    );
}

fn operators(text: &str, cell_width: f32, line_height: f32) -> impl IntoElement + use<> {
    static FEATURES: LazyLock<FontFeatures> =
        LazyLock::new(|| FontFeatures(Arc::new(vec![("dlig".into(), 1)])));
    // cosmic-text shapes each possible line segment separately, including
    // after `!` and `-`. Keep the operator together only in the paint string.
    let columns = text.len();
    let separator = if cfg!(target_os = "linux") { "\u{2060}" } else { "" };
    let stride = 1 + separator.len();
    let mut joined = String::with_capacity(columns * stride);
    for ch in text.chars() {
        if !joined.is_empty() {
            joined.push_str(separator);
        }
        joined.push(ch);
    }
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let style = window.text_style();
            let size = style.font_size.to_pixels(window.rem_size());
            let mut run = style.to_run(joined.len());
            run.font.features = FEATURES.clone();
            let mut line = window.text_system().shape_line(joined.into(), size, &[run], None);
            // Warpnine advances by 0.6 em, but the editor grid is 9/16 em.
            let mut runs = line.runs.clone();
            for glyph in runs.iter_mut().flat_map(|run| &mut run.glyphs) {
                glyph.position.x = px((glyph.index / stride) as f32 * cell_width);
            }
            *line = Arc::new(LineLayout {
                font_size: size,
                width: px(columns as f32 * cell_width),
                ascent: line.ascent,
                descent: line.descent,
                runs,
                len: line.len(),
            });
            let _ = line.paint(bounds.origin, px(line_height), window, cx);
        },
    )
    .size_full()
}

#[derive(Default)]
pub(super) struct Pane {
    pub(super) presentation: MarkdownPresentation,
    pub(super) colors: PaneColors,
    pub(super) motion: Option<Motion>,
    wheel_rows: f32,
}

pub(super) struct PaneFrame {
    pub(super) theme: &'static Theme,
    pub(super) cell_width: f32,
    pub(super) line_height: f32,
    pub(super) cols: usize,
    pub(super) rows: usize,
    pub(super) image_assets: HashMap<ThumbnailSource, ThumbnailState>,
    pub(super) clock_refresh: Option<Duration>,
    pub(super) keyboard_caret: Option<(usize, Point<Pixels>, TextVersion, usize, Mode, usize)>,
}

impl Workspace {
    pub(super) fn render_pane(
        &mut self,
        p: usize,
        frame: &mut PaneFrame,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let PaneFrame { theme, cell_width, line_height, cols, rows, .. } = *frame;
        let s = &mut self.session;
        let stacked = s.panes.horizontal();
        let pane = &mut self.panes[p];
        let tab = s.panes.tabs()[p];
        let e = &mut s.tabs[tab];
        static WIDE_GLYPHS: &[(char, char)] = include!(concat!(env!("OUT_DIR"), "/wide.rs"));
        e.buffer.configure_layout(WIDE_GLYPHS, WRAP_INDENT);
        e.rows = rows;
        let menu_rows = if p == s.panes.focus() && self.terminal.focused().is_none() {
            e.menu_rows(rows, true)
        } else {
            Vec::new()
        };
        let margin = e.buffer.gutter(cols);
        e.wrap_cols = cols - margin;
        let original = e.buffer.layout(e.wrap_cols);
        let head = &original.at(e.buffer.head());
        let cursorlines: HashSet<_> =
            e.buffer.spans().cursors(&original).map(|(c, _)| c.line).collect();
        e.top = e.top.min(head.row).max((head.row + 1).saturating_sub(rows));
        let focused = p == s.panes.focus() && self.terminal.focused().is_none();
        let chat = self
            .sidebar
            .chat
            .as_ref()
            .filter(|c| focused && c.visible && self.sidebar.focus.is_focused(w));
        let labels = &mut pane.presentation;
        labels.prepare(e, &original, focused);
        let compact = !labels.is_empty();
        let label_layout = compact.then(|| {
            labels.index.set_wide_glyphs(WIDE_GLYPHS);
            labels.index.set_wrap_indent(WRAP_INDENT);
            labels.index.layout(&labels.text, e.wrap_cols)
        });
        let display_at = |at| labels.display_at(at);
        let ime = focused && e.japanese_enabled();
        let suggestion = if focused { self.nes.display() } else { None };
        let mut display = if let Some(text) = suggestion {
            Some(if compact {
                e.inline_display(&original, &labels.text, &labels.index, display_at, text)
            } else {
                e.suggestion_display(&original, text)
            })
        } else if !ime {
            None
        } else if compact {
            e.japanese_display_on(&original, &labels.text, &labels.index, display_at)
        } else {
            e.japanese_display(&original)
        };
        let prediction = if let Some(display) = &mut display
            && let Some(suffix) = self.prediction.suffix(e)
        {
            display.append_prediction(&suffix);
            display.primary.end..display.primary.end + suffix.len()
        } else {
            0..0
        };
        let cursors: HashMap<_, _> = e
            .buffer
            .spans()
            .cursors(&original)
            .map(|(c, p)| (display_at(c.at), p))
            .collect();
        let primary = display.as_ref().map_or_else(
            || display_at(e.buffer.head())..display_at(e.buffer.head()),
            |d| d.primary.clone(),
        );
        let clause = display.as_ref().and_then(|d| d.clause.as_ref());
        let active_clause = clause.map(|r| primary.start + r.start..primary.start + r.end);
        let layout = display.as_ref().map(|d| d.layout());
        let cells = layout.as_ref().or(label_layout.as_ref()).unwrap_or(&original);
        let caret = cells.at(if suggestion.is_some() {
            primary.start
        } else {
            active_clause.as_ref().map_or(primary.end, |r| r.end)
        });
        let anchor = active_clause.as_ref().map(|r| cells.at(r.start));
        let panel_line = active_clause.as_ref().map_or(caret.row, |r| {
            let last = cells.text[r.clone()]
                .char_indices()
                .next_back()
                .map_or(0, |(at, _)| at);
            cells.at(r.start + last).row.min(caret.row)
        });
        let padding = if suggestion.is_some() {
            cells.at(primary.end).row.saturating_sub(caret.row)
        } else if panel_line == cells.last_row() {
            EOF_PADDING
        } else {
            0
        };
        let reserved = padding.min(rows - 1);
        let first_row =
            if compact { cells.at(display_at(original.row_start(e.top))).row } else { e.top };
        let mut top = first_row.max((panel_line + 1).saturating_sub(rows - reserved));
        let base = |at| display.as_ref().map_or((at, None), |d| d.source(at));
        let boundary = |at| labels.source_boundary(base(at).0);
        let links = &labels.images;
        let motion = &mut pane.motion;
        let remaining = motion.as_ref().map_or(0., |m| m.from.remaining(m.start.elapsed()));
        if remaining == 0.
            || display.is_some()
            || self.composition.is_active()
            || motion.as_ref().is_some_and(|m| &m.version != e.buffer.text_version())
        {
            *motion = None;
        }
        let scroll = match motion.as_ref().map(|m| &m.from) {
            Some(MotionOrigin::Scroll { row, clipped }) => {
                // Limit image lookups when many wheel events arrive between frames.
                let from =
                    (*row).clamp(top.saturating_sub(rows), (top + rows).min(cells.last_row()));
                Some((from, if from == *row { *clipped } else { 0. }))
            }
            _ => None,
        };
        let previous = scroll.map_or(top, |(row, _)| row);
        let mut image_rows = ImageRows::default();
        if rows > IMAGE_HEIGHT && !links.is_empty() {
            // Keeping the caret visible can expose more rows below it.
            let end = panel_line.max(top).max(previous) + rows + 1;
            for row in top.min(previous)..end.min(cells.last_row() + 1) {
                if row == panel_line && rows - reserved <= IMAGE_HEIGHT {
                    continue;
                }
                let mut glyphs = cells.cells_from_row(row).take_while(|c| c.row == row);
                let first = glyphs.next().unwrap();
                if !first.line_start {
                    continue;
                }
                let end = if row == cells.last_row() {
                    cells.text.len()
                } else {
                    cells.row_start(row + 1)
                };
                let Some((start, target)) = links.at_row(boundary(first.at), boundary(end)) else {
                    continue;
                };
                let Some(cell) = once(first)
                    .chain(glyphs)
                    .find(|c| base(c.at) == (display_at(start), None))
                else {
                    continue;
                };
                let left = cell.col as f32 * cell_width;
                let available = e.wrap_cols as f32 * cell_width - left;
                if available < cell_width {
                    continue;
                }
                let state = frame
                    .image_assets
                    .entry(target.clone())
                    .or_insert_with(|| match w.use_asset::<Thumbnail>(target, cx) {
                        None => ThumbnailState::Loading,
                        Some(Err(error)) => ThumbnailState::Failed(error),
                        Some(Ok(image)) => ThumbnailState::Ready(image),
                    })
                    .clone();
                let width = match &state {
                    ThumbnailState::Ready(image) => {
                        let size = image.size(0);
                        IMAGE_HEIGHT as f32 * line_height * size.width.0 as f32
                            / size.height.0 as f32
                    }
                    ThumbnailState::Failed(_) => 11. * cell_width,
                    ThumbnailState::Loading => 21. * cell_width,
                };
                image_rows
                    .0
                    .push(InlineImage { row, left, width: width.min(available), state });
            }
        }
        let heading_at = |row| {
            if rows - reserved <= IMAGE_HEIGHT + 1 {
                return None;
            }
            labels.sticky_heading(boundary(cells.row_start(row)))
        };
        let height = |row| rows - usize::from(heading_at(row).is_some());
        while top < panel_line
            && image_rows.row_top(panel_line + 1) - image_rows.row_top(top) > height(top) - reserved
        {
            top += 1;
        }
        let top_y = image_rows.row_top(top);
        let target_rows = image_rows.row_at(top_y + height(top) - 1) + 1 - top;
        if compact {
            e.top = original.at(boundary(cells.row_start(top))).row;
            e.rows = height(top);
        } else if display.is_none() {
            e.top = top;
            e.rows = target_rows;
        }
        let (top, clipped) = if let Some((from, clip)) = scroll {
            w.request_animation_frame();
            image_rows.scroll_frame(from, clip, top, remaining)
        } else {
            (top, 0.)
        };
        let sticky = heading_at(top);
        let sticky_rows = usize::from(sticky.is_some());
        let rows = rows - sticky_rows;
        let top_y = image_rows.row_top(top);
        let (menu_top, menu_rows) = if let Some(anchor) = &anchor {
            let start = image_rows.text_top(anchor.row).saturating_sub(top_y);
            let end = image_rows.row_top(panel_line + 1) - top_y;
            MenuRow::candidate_panel(menu_rows, start..end, rows, 0).unwrap_or_default()
        } else {
            (0, menu_rows)
        };
        let rows = image_rows.row_at(top_y + rows + clipped.ceil() as usize - 1) + 1 - top;
        let painted_top =
            if compact { original.at(boundary(cells.row_start(top))).row } else { top };
        let image_rows = Rc::new(image_rows);
        let visible = cells.visible_bytes(top, rows);
        let visible = boundary(visible.start)..boundary(visible.end);
        let mut hits = (display.is_some() || compact).then(|| vec![Vec::new(); rows]);
        let spans = pane.colors.visible_spans(p, e, visible, cx);
        let mut mark_at = self
            .reviews
            .get(e.buffer.document_id())
            .filter(|r| r.visible && !self.terminal.visible())
            .map(Review::mark_at);
        let divider = !stacked && p == 1;
        let inset = if divider { px(12.) } else { px(13.) };
        let new_row = || div().flex().flex_none().pl(inset).h(px(line_height));
        let finish_row = |line: Div, row| {
            if let Some(image) = image_rows.image(row) {
                let height = px(line_height * IMAGE_HEIGHT as f32);
                let width = px(image.width);
                let preview = match &image.state {
                    ThumbnailState::Ready(image) => img(image.clone())
                        .grayscale(true)
                        .w(width)
                        .h(height)
                        .into_any_element(),
                    state => div()
                        .w(width)
                        .h(height)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(rgb(theme["ui.menu"].bg.unwrap()))
                        .text_color(rgb(theme["ui.menu"].fg.unwrap()))
                        .child(div().truncate().child(match state {
                            ThumbnailState::Failed(error) => error.to_string(),
                            _ => "Loading image…".into(),
                        }))
                        .into_any_element(),
                };
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .child(
                        div()
                            .flex_none()
                            .h(height)
                            .pl(inset + px(margin as f32 * cell_width + image.left))
                            .child(preview),
                    )
                    .child(line)
            } else {
                line
            }
        };
        let mut body = div().absolute().left_0().right_0().top(px(-clipped * line_height));
        let gutter = |label: String, selected: bool| {
            div()
                .flex_none()
                .w(px(cell_width * margin as f32))
                .pr(px(cell_width))
                .text_right()
                .whitespace_nowrap()
                .text_color(rgb(theme[if selected { "ui.linenr.selected" } else { "ui.linenr" }]
                    .fg
                    .unwrap()))
                .child(label)
        };
        let mut line = new_row();
        let mut row = top;
        let mut cursor_position = None;
        let mut moving_cursor = None;
        // The normal-mode block also owns a one-character selection. Don't flash
        // a second block at the destination while the cursor is moving.
        let moving_block = matches!(motion, Some(Motion { from: MotionOrigin::Caret { .. }, .. }))
            && e.mode() == Mode::Normal
            && e.external_selection().is_empty();
        let mut run: Option<(&str, Div)> = None;
        let origin_colors = s.show_input_origins.then(|| {
            [
                ("input.origin.paste", "input.origin.paste.end"),
                ("input.origin.review", "input.origin.review.end"),
            ]
            .map(|(start, end)| (rgb(theme[start].fg.unwrap()), rgb(theme[end].fg.unwrap())))
        });
        let styled = cells.cells_from_row(top).take_while(|c| c.row < top + rows).map(|c| {
            let (at, local) = base(c.at);
            let byte = labels.source_at(at);
            let composing = local.is_some();
            if let Some(hits) = &mut hits {
                hits[c.row - top].push((c.col, byte));
            }
            let run_style = if prediction.contains(&c.at) || (composing && suggestion.is_some()) {
                None
            } else if let Some(local) = local {
                let active = clause.is_none_or(|r| r.contains(&local));
                Some(if active { "ui.menu.selected" } else { "ui.menu" })
            } else if p == s.panes.focus() && !(moving_block && c.at == primary.start) {
                e.buffer
                    .highlight_with_carets(byte, e.mode() != Mode::Insert)
                    .map(|primary| if primary { "ui.selection.primary" } else { "ui.selection" })
            } else {
                None
            };
            let run_style = run_style
                .or_else(|| (!composing && compact && labels.contains(at)).then_some("ui.menu"));
            let cursor = if p != s.panes.focus() {
                None
            } else if display.is_some() && c.at == caret.at {
                Some(true)
            } else if !composing {
                cursors
                    .get(&at)
                    .copied()
                    .filter(|primary| !primary || display.is_none())
            } else {
                None
            };
            let syntax = spans
                .get(spans.partition_point(|(r, _)| r.end <= byte))
                .filter(|(range, _)| range.contains(&byte))
                .map(|(_, style)| *style);
            let mut style = CellStyle {
                background: run_style,
                syntax,
                cursor,
                composing,
                ..Default::default()
            };
            if run_style.is_none() && !composing {
                style.review = mark_at.as_mut().and_then(|mark| mark(byte));
                if origin_colors.is_some() {
                    style.origin = e.buffer.input_origin(byte).filter(|o| *o != InputOrigin::Typed);
                }
            }
            (c, style)
        });
        for (c, paint) in paint_cells(cells.text, styled) {
            let run_style = paint.background;
            let composing = paint.composing;
            if run
                .as_ref()
                .is_some_and(|(style, _)| c.row != row || Some(*style) != run_style)
                && let Some((_, background)) = run.take()
            {
                line = line.child(background);
            }
            if c.row != row {
                body = body.child(finish_row(line, row));
                line = new_row();
                row = c.row;
            }
            if p == s.panes.focus() && c.row_start && cursorlines.contains(&c.line) {
                line = line.bg(rgb(theme[if c.line == head.line {
                    "ui.cursorline"
                } else {
                    "ui.cursorline.secondary"
                }]
                .bg
                .unwrap()));
            }
            if c.row_start && margin > 0 {
                let selected = c.line == head.line;
                let label =
                    if c.line_start { c.number(head.line).to_string() } else { String::new() };
                line = line.child(gutter(label, selected));
            }
            if c.row_start && c.col > 0 {
                line = line.child(div().flex_none().w(px(cell_width * c.col as f32)));
            }
            let mark = whitespace_mark(&c, cells.text);
            let mut glyph = div().flex_none().w(px(cell_width * c.width as f32));
            glyph = if c.glyph.len() > 1 && c.glyph.is_ascii() && mark.is_none() {
                glyph.child(operators(c.glyph, cell_width, line_height))
            } else {
                glyph.child(
                    mark.map_or_else(|| SharedString::from(c.glyph.to_owned()), SharedString::from),
                )
            };
            if composing && suggestion.is_some() {
                glyph = glyph.text_color(rgb(theme["ui.text"].fg.unwrap())).opacity(0.5);
            } else if composing && run_style.is_none() {
                glyph = glyph.opacity(0.45);
            } else if !composing && mark.is_some() {
                glyph = glyph.text_color(rgb(theme["ui.virtual.indent-guide"].fg.unwrap()));
            } else if !composing && let Some(style) = paint.syntax {
                let style = theme.syntax[style];
                if let Some(fg) = style.fg {
                    glyph = glyph.text_color(rgb(fg));
                }
                if style.bold {
                    glyph = glyph.font_weight(FontWeight::BOLD);
                }
                if style.underline {
                    glyph = glyph.underline();
                }
                if style.strikethrough {
                    glyph = glyph.line_through();
                }
            }
            if run_style.is_none() && !composing {
                if mark.is_none()
                    && let Some(colors) = origin_colors
                    && let Some((start, end)) = (match paint.origin {
                        Some(InputOrigin::Paste) => Some(colors[0]),
                        Some(InputOrigin::Review) => Some(colors[1]),
                        _ => None,
                    })
                {
                    // Anchor the gradient to visual columns, not to the length of an edit.
                    let t =
                        (c.col as f32 / (cols - margin).saturating_sub(1).max(1) as f32).min(1.);
                    glyph = glyph.text_color(Rgba {
                        r: start.r + (end.r - start.r) * t,
                        g: start.g + (end.g - start.g) * t,
                        b: start.b + (end.b - start.b) * t,
                        a: 1.,
                    });
                }
                if let Some(active) = paint.review {
                    let style = theme[if active { "review.active" } else { "review.mark" }];
                    if let Some(bg) = style.bg {
                        glyph = glyph.bg(rgb(bg));
                    } else if let Some(fg) = style.fg {
                        glyph = glyph.relative().child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom(px(2.))
                                .h(px(1.))
                                .bg(rgb(fg)),
                        );
                    }
                }
            }
            if let Some(key) = run_style {
                let style = theme[key];
                let ink = rgb(if compact && key == "ui.menu" {
                    theme["markup.link.text"].fg.unwrap_or_else(|| style.fg.unwrap())
                } else {
                    style.fg.unwrap()
                });
                run.get_or_insert_with(|| {
                    let background = div().flex().flex_none().bg(rgb(style.bg.unwrap()));
                    // Paint one line across the run, not one text decoration per glyph.
                    let background = background.when(composing, |run| {
                        run.relative().child(
                            div().absolute().left_0().right_0().bottom(px(2.)).h(px(1.)).bg(ink),
                        )
                    });
                    (key, background)
                });
                glyph = glyph.text_color(ink);
            }
            if let Some(primary) = paint.cursor {
                let japanese = chat.is_none() && ime && e.mode() == Mode::Insert;
                let style = cursor_style(theme, primary, japanese);
                let ink = rgb(style.bg.unwrap());
                if primary
                    && scroll.is_none()
                    && display.is_none()
                    && !self.composition.is_active()
                    && e.mode().status_label().is_some()
                {
                    let target = point(
                        inset + px((margin + c.col) as f32 * cell_width),
                        px((image_rows.text_top(row) - top_y) as f32 * line_height),
                    );
                    cursor_position = Some(target);
                    if let Some(pos) = motion
                        .as_ref()
                        .and_then(|m| m.from.caret_frame(target, row, remaining))
                    {
                        cursor_position = Some(pos);
                        let width = cell_width * c.width as f32;
                        let (width, height) = match e.mode() {
                            Mode::Insert => (2., line_height),
                            Mode::Select => (width, 3.),
                            _ => (width, line_height),
                        };
                        moving_cursor = Some(
                            div()
                                .absolute()
                                .left(pos.x)
                                .top(pos.y + px(line_height - height))
                                .w(px(width))
                                .h(px(height))
                                .bg(ink)
                                .opacity(0.8),
                        );
                        w.request_animation_frame();
                    }
                }
                glyph = match e.mode() {
                    _ if primary && moving_cursor.is_some() => glyph,
                    Mode::Insert => glyph
                        .relative()
                        .child(div().absolute().top_0().bottom_0().left_0().w(px(2.)).bg(ink)),
                    Mode::Select => glyph.relative().child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .w(px(cell_width * c.width as f32))
                            .h(px(3.))
                            .bg(ink),
                    ),
                    Mode::Normal => glyph.bg(ink).text_color(rgb(style.fg.unwrap())),
                    _ => glyph,
                };
            }
            if let Some((_, background)) = &mut run {
                background.extend([glyph.into_any_element()]);
            } else {
                line = line.child(glyph);
            }
        }
        if let Some((_, background)) = run {
            line = line.child(background);
        }
        body = body.child(finish_row(line, row));
        body = body.children(moving_cursor);
        if let Some(pos) = cursor_position {
            frame.keyboard_caret = Some((
                p,
                pos,
                e.buffer.text_version().clone(),
                e.buffer.head(),
                e.mode(),
                caret.row,
            ));
        }
        if margin > 1 && cells.last_row() + 1 < top + rows {
            body = body.child(new_row().child(gutter("~".into(), false)));
        }
        if !self.composition.is_active()
            && display.is_none()
            && let Some(row) = e.startup_clock_row(cols - margin, rows)
        {
            let (clock, next) = clock();
            frame.clock_refresh = Some(next);
            body = body.child(
                div()
                    .absolute()
                    .top(px(row as f32 * line_height))
                    .left(inset + px(margin as f32 * cell_width))
                    .right_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .overflow_hidden()
                    .text_color(rgb(theme["ui.text"].fg.unwrap()))
                    .child(clock)
                    .children(
                        self.startup_weather
                            .line()
                            .map(|line| div().max_w_full().truncate().child(line.to_owned())),
                    ),
            );
        }
        let origin = Rc::new(Cell::new(Point::<Pixels>::default()));
        let painted = origin.clone();
        let geometry = image_rows.clone();
        let cell_at = move |position: Point<Pixels>| {
            let relative = position - origin.get();
            let x = f32::from(relative.x) - margin as f32 * cell_width;
            let y = top_y + (f32::from(relative.y) / line_height) as usize;
            let row = geometry.row_at(y);
            let on_image = y < geometry.text_top(row);
            (row - top, (x / cell_width) as usize, on_image)
        };
        let press_at = cell_at.clone();
        let hits = Rc::new(hits);
        let text_at = move |editor: &mut Editor, row: usize, col: usize| {
            // Mouse commands use coordinates relative to the visible frame, not the wheel target.
            if scroll.is_some() {
                editor.top = painted_top;
            }
            if let Some(hits) = hits.as_ref() {
                let byte = hits
                    .get(row)
                    .and_then(|line| {
                        line.iter().take_while(|(x, _)| *x <= col).last().or(line.first())
                    })
                    .map_or(editor.buffer.text().len(), |&(_, byte)| byte);
                let layout = editor.buffer.layout(editor.wrap_cols);
                let cell = layout.at(byte);
                (cell.row.saturating_sub(editor.top), cell.col)
            } else {
                (row, col)
            }
        };
        let press_text_at = text_at.clone();
        let ime_caret = (p == s.panes.focus()).then(|| self.ime_caret.clone());
        let caret_offset = point(
            px((margin + caret.col) as f32 * cell_width),
            px((image_rows.text_top(caret.row) as isize - top_y as isize) as f32 * line_height),
        );
        let body = div()
            .relative()
            .flex_1()
            .overflow_hidden()
            .child(body)
            .on_children_prepainted(move |lines, _, _| {
                if let Some(first) = lines.first() {
                    painted.set(point(first.origin.x + inset, first.origin.y));
                    if let Some(ime_caret) = &ime_caret {
                        ime_caret.set(Some(Bounds::new(
                            painted.get() + caret_offset,
                            size(px(cell_width), px(line_height)),
                        )));
                    }
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, ev: &MouseDownEvent, w, cx| {
                    if v.composition.is_active() {
                        cx.stop_propagation();
                        return;
                    }
                    let (row, col, on_image) = press_at(ev.position);
                    if on_image {
                        cx.stop_propagation();
                        return;
                    }
                    if v.session.panes.focus() != p {
                        v.session.active().cancel_japanese();
                    }
                    v.session.panes.focus_on(p);
                    v.terminal.blur();
                    v.handle.focus(w);
                    let editor = v.session.active();
                    let (row, col) = press_text_at(editor, row, col);
                    editor.press_text(row, col, ev.click_count);
                    v.panes[p].motion = cursor_position
                        .filter(|_| ev.click_count == 1)
                        .map(|pos| Motion::caret(pos, editor.buffer.text_version().clone(), None));
                    v.changed(cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(move |v, ev: &MouseMoveEvent, _, cx| {
                if ev.pressed_button == Some(MouseButton::Left) && v.session.panes.focus() == p {
                    let (row, col, _) = cell_at(ev.position);
                    let editor = v.session.active();
                    let (row, col) = text_at(editor, row, col);
                    if editor.drag_text(row, col) {
                        v.panes[p].motion = None;
                        v.changed(cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |v, _, _, cx| {
                    if v.session.panes.focus() == p {
                        v.session.active().release_text(true);
                        v.changed(cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |v, _, _, _| {
                    if v.session.panes.focus() == p {
                        v.session.active().release_text(false);
                    }
                }),
            );
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .when_some(sticky, |pane, (at, title)| {
                pane.child(
                    div()
                        .flex_none()
                        .h(px(line_height))
                        .truncate()
                        .pl(inset + px(margin as f32 * cell_width))
                        .pr_3()
                        .bg(rgb(theme["ui.statusline"].bg.unwrap()))
                        .text_color(rgb(theme["ui.statusline.details"].fg.unwrap()))
                        .cursor_pointer()
                        .hover(move |style| style.bg(rgb(theme["ui.cursorline"].bg.unwrap())))
                        .child(title.to_owned())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, _, w, cx| {
                                cx.stop_propagation();
                                if v.composition.is_active()
                                    || v.session.tabs[tab].mode().status_label().is_none()
                                {
                                    return;
                                }
                                v.session.active().cancel_japanese();
                                v.session.panes.focus_on(p);
                                v.terminal.blur();
                                v.handle.focus(w);
                                let editor = v.session.active();
                                editor.set_external_selection(at..at);
                                editor.top = editor.buffer.layout(editor.wrap_cols).at(at).row;
                                v.panes[p].motion = None;
                                v.changed(cx);
                            }),
                        ),
                )
            })
            .child(body)
            .on_scroll_wheel(cx.listener(move |v, ev: &ScrollWheelEvent, _, cx| {
                if ev.modifiers.control || v.composition.is_active() {
                    return;
                }
                v.panes[p].wheel_rows -=
                    f32::from(ev.delta.pixel_delta(px(line_height)).y) / line_height;
                let rows = v.panes[p].wheel_rows as isize;
                if rows != 0 {
                    v.panes[p].wheel_rows -= rows as f32;
                    let Some(&tab) = v.session.panes.tabs().get(p) else { return };
                    let editor = &mut v.session.tabs[tab];
                    let old = editor.top;
                    editor.scroll_rows(rows, EOF_PADDING);
                    if old != editor.top {
                        v.panes[p].motion = Some(Motion {
                            version: editor.buffer.text_version().clone(),
                            start: Instant::now(),
                            from: MotionOrigin::Scroll { row: top, clipped },
                        });
                    }
                    v.changed(cx);
                }
            }));
        div()
            .flex_col()
            .flex()
            .flex_1()
            .relative()
            .min_w_0()
            .overflow_hidden()
            .when(divider, Styled::border_l_1)
            .border_color(rgb(theme["ui.window"].fg.unwrap()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _, w, cx| {
                    v.composition = Composition::Idle;
                    v.terminal.blur();
                    v.session.active().cancel_japanese();
                    v.session.panes.focus_on(p);
                    v.handle.focus(w);
                    v.changed(cx);
                }),
            )
            .child(body)
            .when(!menu_rows.is_empty(), |pane| {
                let mut menu = div()
                    .absolute()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .occlude()
                    .bg(rgb(theme["ui.menu"].bg.unwrap()));
                let candidate_panel = anchor.is_some();
                if let Some(anchor) = anchor {
                    let width = menu_rows
                        .iter()
                        .map(|row| row.label.chars().count() * 2 + 4)
                        .max()
                        .unwrap()
                        .min(cols);
                    let col = (anchor.col + margin).min(cols - width);
                    menu = menu
                        .left(inset + px(cell_width * col as f32))
                        .top(px(line_height * (sticky_rows + menu_top) as f32))
                        .h(px(line_height * menu_rows.len() as f32))
                        .w(px(cell_width * width as f32))
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(theme["ui.window"].fg.unwrap()));
                } else {
                    menu = menu.left_0().right_0().bottom(px(line_height));
                }
                for MenuRow { label, selected, binding } in menu_rows {
                    let style = theme[if selected { "ui.menu.selected" } else { "ui.menu" }];
                    menu = menu.child(
                        div()
                            .px_3()
                            .truncate()
                            .when(candidate_panel, |row| row.h(px(line_height)))
                            .when(selected, |row| row.bg(rgb(style.bg.unwrap())))
                            .text_color(rgb(style.fg.unwrap()))
                            .child(StyledText::new(label).with_highlights(binding.map(|keys| {
                                (
                                    keys,
                                    HighlightStyle {
                                        font_weight: Some(FontWeight::BOLD),
                                        ..Default::default()
                                    },
                                )
                            }))),
                    );
                }
                pane.child(menu)
            })
            .child(
                StatusLine {
                    focused: p == s.panes.focus(),
                    tab,
                    ime: chat.map_or(ime, |c| c.composing() && c.prompt.japanese_enabled()),
                    chat_focused: chat.is_some(),
                    composition: &self.composition,
                    nes_enabled: s.nes_enabled,
                    show_input_origins: s.show_input_origins,
                    previews: &self.previews,
                    ghosttext: &self.ghosttext,
                }
                .render(e, head, &original, frame, cx),
            )
    }
}

struct StatusLine<'a> {
    focused: bool,
    tab: usize,
    ime: bool,
    chat_focused: bool,
    composition: &'a Composition,
    nes_enabled: bool,
    show_input_origins: bool,
    previews: &'a Previews,
    ghosttext: &'a GhostText,
}

impl StatusLine<'_> {
    fn render(
        self,
        e: &Editor,
        head: &LayoutCell<'_>,
        original: &Layout<'_>,
        frame: &PaneFrame,
        cx: &mut Context<Workspace>,
    ) -> Div {
        let PaneFrame { theme, cols, .. } = *frame;
        let tab = self.tab;
        let status = if !self.chat_focused && e.mode().status_label().is_none() {
            e.command_line()
        } else if self.focused
            && let Composition::Overlay(preedit) = self.composition
        {
            preedit.clone()
        } else {
            format!("{}{}", if self.ime { "[あ]   " } else { "" }, e.msg)
        };
        let (mut status, placeholder) = if e.pending() == Pending::Reload {
            ("Reload and discard edits? [y/N]".into(), None)
        } else {
            let status = if e.disk_conflict {
                format!("Disk changed · draft kept | {status}")
            } else {
                status
            };
            (status, if self.chat_focused { None } else { e.regex_placeholder() })
        };
        let placeholder_style = placeholder.map(|placeholder| {
            let start = status.len();
            status.push_str(&placeholder.replace(char::is_control, "�"));
            (
                start..status.len(),
                HighlightStyle {
                    color: Some(rgb(theme["ui.statusline.details"].fg.unwrap()).into()),
                    ..Default::default()
                },
            )
        });
        let bar_style =
            if self.focused { theme["ui.statusline"] } else { theme["ui.statusline.inactive"] };
        div()
            .flex()
            .when(cfg!(windows), |bar| bar.on_mouse_down(MouseButton::Left, drag_window))
            .bg(rgb(bar_style.bg.unwrap()))
            .text_color(rgb(bar_style.fg.unwrap()))
            .when_some(e.mode().status_label(), |bar, (label, style)| {
                let style = theme[style];
                bar.child(if self.focused {
                    div()
                        .flex_none()
                        .bg(rgb(style.bg.unwrap()))
                        .text_color(rgb(style.fg.unwrap()))
                        .child(label)
                } else {
                    div().flex_none().invisible().child(label)
                })
            })
            .child(
                div()
                    .pr_3()
                    .when(e.mode().status_label().is_some(), Styled::pl_3)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .map(|line| match placeholder_style {
                        Some(style) => line.child(StyledText::new(status).with_highlights([style])),
                        None => line.child(status),
                    }),
            )
            .when(self.nes_enabled && self.focused, |bar| {
                bar.child(div().flex_none().pr_2().child("NES"))
            })
            .when_some(
                (self.show_input_origins && e.mode().status_label().is_some())
                    .then(|| e.buffer.typed_percent())
                    .flatten(),
                |bar, percent| {
                    bar.child(
                        div()
                            .flex_none()
                            .pr_2()
                            .text_color(rgb(theme["ui.statusline.details"].fg.unwrap()))
                            .child(format!("T{percent}%")),
                    )
                },
            )
            .when(
                e.mode().status_label().is_some()
                    && e.msg.is_empty()
                    && e.pending() != Pending::Reload
                    && !e.disk_conflict
                    && cols >= 30,
                |bar| {
                    bar.child(
                        div()
                            .flex_none()
                            .pr_2()
                            .text_color(rgb(theme["ui.statusline.details"].fg.unwrap()))
                            .child(e.status_details(head, original, cols >= 52)),
                    )
                },
            )
            .when_some(self.previews.url(e), |bar, url| {
                bar.child(
                    div()
                        .flex_none()
                        .pr_2()
                        .cursor_pointer()
                        .child("Preview ↗")
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.open_url(&url);
                            cx.stop_propagation();
                        }),
                )
            })
            .when(self.ghosttext.can_focus(e), |bar| {
                bar.child(
                    div()
                        .flex_none()
                        .pr_2()
                        .cursor_pointer()
                        .child("Browser ↗")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, _, _, cx| {
                                v.return_to_browser(tab, cx);
                                cx.stop_propagation();
                            }),
                        ),
                )
            })
            .when(self.ghosttext.reconnecting(e), |bar| {
                bar.child(div().flex_none().pr_2().child("Reconnecting…"))
            })
    }
}
