use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write,
    iter::once,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

use rune::{
    Cursor, Cx, El, KeyEvent, Mods, Phase, ScrollSpec, SpanStyle, TextStyle, col, color::Color, el,
    memo, row, text,
};
use rune_kit::{
    Badge, IconButton, IconButtonVariant, Keybind, Kit, PopupItem, PopupList, PopupRowMetrics,
    ScrollBar, popover::raised,
};
use timing::{caret_remaining, scroll_remaining};
use unicode_width::UnicodeWidthStr;
use untitled_app::editor::{Editor, InputOrigin, MenuRow, Pending, TextVersion};
use untitled_assistant::prediction::Suggestion;
use untitled_host::{
    open_external,
    startup::{Weather, clock, fetch_weather},
};
use untitled_layout::{candidate_panel, whitespace_mark};
use untitled_presentation::{cursor_details, menu_label, mode_badge, startup_clock_row};

use crate::{
    Mode, Session, SidebarFocus, Workspace,
    context::Menu,
    inline_images::{HEIGHT, ImageRows, InlineImage},
    key_help,
    review::{DIFF_BORDER, DIFF_PADDING, Review, ReviewCard, SourceDiff, change_colors},
    view::{Metrics, TITLE_HEIGHT, caret_color, preedit_run, solid_background, wheel_steps},
};

mod git_preview;
mod timing;

const SCROLL_WIDTH: f32 = 12.;

#[derive(Default)]
pub struct Caret {
    painted: Option<Position>,
    moving: Option<(Position, Instant, bool)>,
}

struct Position {
    pane: usize,
    version: TextVersion,
    head: usize,
    mode: Mode,
    row: usize,
    x: f32,
    y: f32,
}

impl Workspace {
    pub fn keyboard_motion(&mut self, key: &rune::Key, repeat: bool) {
        let pane = self.session.get_mut().panes.focus();
        self.wheel[pane].motion = None;
        let caret = self.caret.get_mut();
        let horizontal = matches!(key, rune::Key::Left | rune::Key::Right)
            || matches!(key, rune::Key::Text(s) if s=="h" || s=="l");
        caret.moving = caret
            .painted
            .take()
            .filter(|_| !repeat)
            .map(|pos| (pos, Instant::now(), horizontal));
    }
}

static WIDE: &[(char, char)] = include!(concat!(env!("OUT_DIR"), "/wide.rs"));

#[derive(Hash)]
struct PaintedCell<'a> {
    col: usize,
    width: usize,
    value: &'a str,
    bold: bool,
    color: Color,
    background: Option<Color>,
    bar: Option<(Color, bool)>,
    underline: bool,
    strike: Option<Color>,
}

impl PaintedCell<'_> {
    fn batchable(&self) -> bool {
        self.bar.is_none()
            && !self.underline
            && self.strike.is_none()
            && grid_glyph(self.value, self.width)
    }
}

fn render_row(cells: &[PaintedCell<'_>], m: Metrics, ligatures: bool) -> El {
    let end = cells.last().unwrap();
    let mut row = el().size((end.col + end.width.max(1)) as f32 * m.cell, m.line);
    for run in cells.chunk_by(|a, b| {
        a.col + a.width == b.col
            && a.bold == b.bold
            && a.color == b.color
            && a.background == b.background
            && a.batchable()
            && b.batchable()
    }) {
        let first = &run[0];
        let last = run.last().unwrap();
        let width = m.cell * (last.col + last.width.max(1) - first.col) as f32;
        let mut glyph = el()
            .size(width, m.line)
            .center()
            .absolute(first.col as f32 * m.cell, 0.);
        if let Some(bg) = first.background {
            glyph = solid_background(glyph, bg);
        }
        if let Some((bg, insert)) = first.bar {
            let (w, h) = if insert { (2., m.line) } else { (width, 3.) };
            glyph = glyph.child(el().size(w, h).fill(bg).absolute(0., m.line - h));
        }
        let face = if first.bold { TextStyle::new(m.font, 700.).mono() } else { m.mono() };
        if first.batchable() {
            let face = m.grid_font(face);
            let value: String = run.iter().map(|c| c.value).collect();
            let len = value.len();
            let mut label = text(value).nowrap().font(face).color(first.color);
            if ligatures {
                // Rune disables calt on mono styles. Override it without losing the cell grid.
                label = label.span_style(SpanStyle::new(0, len).feature(*b"calt", 1));
            }
            glyph = glyph.child(label);
        } else if !first.value.trim().is_empty() {
            let mut label = text(first.value.to_owned()).font(face).color(first.color);
            if let Some(color) = first.strike {
                label = label.strike(0, first.value.len(), Some(color));
            }
            if first.underline {
                glyph =
                    glyph.child(el().size(width, 1.).absolute(0., m.line - 2.).fill(first.color));
            }
            glyph = glyph.child(label);
        }
        row = row.child(glyph);
    }
    row
}

fn grid_glyph(value: &str, columns: usize) -> bool {
    let mut chars = value.chars();
    matches!((columns, chars.next(), chars.next()),
        (1, Some(' '..='~'), None) |
        (2, Some('、'..='〟' | 'ぁ'..='ゖ' | 'ァ'..='ヿ' | '一'..='龯' | '！'..='～'), None))
}

#[derive(Default)]
pub struct Wheel {
    rows: f32,
    motion: Option<Scroll>,
}

struct Scroll {
    version: TextVersion,
    start: Instant,
    from: usize,
    clipped: f32,
}

pub fn candidates(items: Vec<MenuRow>, kit: &Kit, m: Metrics) -> (PopupList<Workspace>, f32) {
    let mut width = 0_f32;
    let list = PopupList::new("ime", "")
        .label("Conversion candidates")
        .viewport_key("ime-candidates")
        .active(items.iter().position(MenuRow::selected))
        .max_height(items.len() as f32 * m.line)
        .items(items.into_iter().enumerate().map(|(i, item)| {
            // Clipped pages retain their original digit shortcuts. Hints have no digit.
            let MenuRow::Candidate { digit, text: word, selected } = item else {
                let label = menu_label(item);
                width = width.max(label.width() as f32 * m.font * 0.6 + 20.);
                return PopupItem::section_header(format!("hint-{i}"), label).height(m.line);
            };
            let digit = digit.to_string();
            width = width.max(word.width() as f32 * m.font * 0.6 + 44.);
            PopupItem::new(digit.as_str(), word.as_str())
                .height(m.line)
                .leading(Keybind::new(&[&digit]).build(kit))
                .label_with(
                    text(word)
                        .font(if selected { TextStyle::new(m.font, 700.).mono() } else { m.mono() })
                        .color(kit.c.text_base)
                        .truncate(),
                )
        }))
        .on_choose(|s: &mut Workspace, digit, tx| {
            s.key(
                &KeyEvent {
                    key: rune::Key::Text(digit.into()),
                    mods: Mods::NONE,
                },
                tx,
            );
        });
    (list, width.ceil())
}

impl Workspace {
    pub fn pane(
        &self,
        session: &mut Session,
        cx: &Cx<Self>,
        kit: &Kit,
        p: usize,
        m: Metrics,
        (origin_x, origin_y, width, height): (f32, f32, f32, f32),
    ) -> (El, Option<El>) {
        let Metrics { font, cell: cw, line, theme, status_width } = m;
        let focused = session.panes.focus() == p;
        let editing = focused
            && !self.chat_focused
            && self.sidebar_focus.is_none()
            && !self.terminal.borrow().focused();
        let suggestion = if editing { self.nes.display(session) } else { None };
        let tab = session.panes.tabs()[p];
        let git = self.git_rows(p, session);
        let ed = &mut session.tabs[tab];
        let diagrams = self.diagram_offsets(p, ed);
        let cols = ((width - 13. - SCROLL_WIDTH) / cw).max(1.) as usize;
        let rows = (height / line).max(1.) as usize;
        ed.buffer.configure_layout(WIDE, 2);
        let margin = ed.buffer.gutter(cols);
        let left = 13. + margin as f32 * cw;
        let rewrap = ed.wrap_cols != cols - margin;
        let resized = rewrap || rows > ed.rows;
        let anchor = (rewrap && ed.top > 0).then(|| {
            let previous = ed.buffer.layout(ed.wrap_cols);
            previous.row_start(ed.top.min(previous.last_row()))
        });
        ed.wrap_cols = cols - margin;
        ed.rows = rows;
        let prefix = ed
            .pending()
            .key_help()
            .filter(|_| editing && ed.japanese_active_clause().is_none());
        let mut show_help = None;
        if let Some(prefix) = prefix {
            let now = cx.wall_time();
            let due = self.help_due.get().unwrap_or(now + Duration::from_millis(170));
            self.help_due.set(Some(due));
            if now < due {
                cx.wake_at_wall_time(due);
            } else {
                show_help = Some(prefix);
            }
        } else if focused {
            self.help_due.set(None);
        }
        let palette = !ed.mode().is_editing();
        let menu = if editing
            && prefix.is_none()
            && !palette
            && (ed.mode() == Mode::Insert || ed.japanese_active_clause().is_none())
        {
            ed.menu_rows(rows)
        } else {
            Vec::new()
        };
        let original = ed.buffer.layout(ed.wrap_cols);
        let mut presentation = self.panes[p].borrow_mut();
        let presentation = &mut *presentation;
        presentation.prepare(ed, &original, editing);
        let labels = &mut presentation.map;
        let compact = !labels.is_empty();
        let compact_layout = compact.then(|| {
            labels.index.set_wide_glyphs(WIDE);
            labels.index.set_wrap_indent(2);
            labels.index.layout(&labels.text, ed.wrap_cols)
        });
        let to_display = |at| labels.display_at(at);
        let mut display = if let Some(s) = suggestion {
            Some(if compact {
                ed.inline_display(&original, &labels.text, &labels.index, to_display, s)
            } else {
                ed.suggestion_display(&original, s)
            })
        } else if !editing {
            None
        } else if compact {
            ed.japanese_display_on(&original, &labels.text, &labels.index, to_display)
        } else {
            ed.japanese_display(&original)
        };
        let mut prediction = 0..0;
        if let Some(d) = &mut display
            && let Some(suggestion) = self.prediction.suggestion(ed)
        {
            let suffix = match suggestion {
                Suggestion::Append(rest) => rest,
                Suggestion::Replace(phrase) => &format!(" → {phrase}"),
            };
            d.append_prediction(suffix);
            prediction = d.primary.end..d.primary.end + suffix.len();
        }
        let (overlay, clause) = match &display {
            Some(d) => (Some(d.layout()), d.primary_clause()),
            None => (None, None),
        };
        let cells = overlay.as_ref().or(compact_layout.as_ref()).unwrap_or(&original);
        let source = |at| display.as_ref().map_or((at, None), |d| d.source(at));
        let boundary = |at| labels.source_boundary(source(at).0);
        let head = original.at(ed.buffer.head());
        let caret = cells.at(display.as_ref().map_or_else(
            || to_display(head.at),
            |d| {
                if suggestion.is_some() {
                    d.primary.start
                } else {
                    clause.as_ref().map_or(d.primary.end, |r| r.end)
                }
            },
        ));
        let reserved = if suggestion.is_some() {
            cells
                .at(display.as_ref().unwrap().primary.end)
                .row
                .saturating_sub(caret.row)
        } else {
            usize::from(caret.row == cells.last_row())
        }
        .min(rows - 1);
        let start = anchor.unwrap_or_else(|| original.row_start(ed.top.min(original.last_row())));
        let mut top = cells.at(to_display(start)).row.min(caret.row);
        let center_heading = focused && self.browser.center_heading.take();
        if center_heading {
            top = caret.row.saturating_sub((rows - 1) / 2);
        }
        if resized || center_heading {
            top = top.min((cells.last_row() + 2).saturating_sub(rows));
        }
        top = top.max((caret.row + 1).saturating_sub(rows - reserved));
        let mut images = ImageRows::default();
        let motion = self.wheel[p].motion.as_ref().filter(|scroll| {
            !cx.is_reduced_motion()
                && display.is_none()
                && scroll.version == *ed.buffer.text_version()
                && scroll.from.abs_diff(top) < rows
                && scroll.from <= cells.last_row()
                && scroll.start.elapsed() < Duration::from_millis(125)
        });
        if !presentation.images.is_empty() && rows > HEIGHT {
            let from = motion.map_or(top, |s| s.from);
            for r in top.min(from)..(top.max(from) + rows + 1).min(cells.last_row() + 1) {
                if r == caret.row && rows - reserved <= HEIGHT {
                    continue;
                }
                let start = cells.row_start(r);
                let end =
                    if r == cells.last_row() { cells.text.len() } else { cells.row_start(r + 1) };
                if let Some((at, target)) =
                    presentation.images.at_row(boundary(start), boundary(end))
                {
                    let x = cells.at(to_display(at)).col as f32 * cw;
                    let state = self.images.borrow_mut().thumbnail(target, &self.handle);
                    let width =
                        state.width(line * HEIGHT as f32, cw).min((width - left - x).max(1.));
                    images.images.push(InlineImage { row: r, left: x, width, state });
                }
            }
        }
        let reviews = self.reviews.borrow();
        let review = reviews
            .get(ed.buffer.document_id())
            .filter(|r| r.visible && !self.terminal.borrow().visible());
        let frame_left = left - DIFF_PADDING;
        let w = (width - frame_left - 10.).max(1.);
        let mut diffs = Vec::new();
        let mut caret_diff = None;
        let mut originals = Vec::new();
        let mut original_rows = Vec::new();
        let mut removed_bytes = Vec::new();
        let (red, _) = change_colors(kit);
        let mut card = None;
        if focused
            && display.is_none()
            && rows >= 6
            && let Some(review) = review
        {
            let mut edits: Vec<_> = review
                .proposed_edits()
                .unwrap_or_default()
                .into_iter()
                .zip(review.preview().fixes)
                .map(|((range, _), fix)| (range, fix))
                .collect();
            edits.sort_by_key(|(range, _)| range.start);
            let range = edits
                .first()
                .map(|(range, _)| range.clone())
                .or_else(|| review.active_marker())
                .unwrap_or(head.at..head.at);
            // A replacement follows the whole wrapped line, including when the fix consumes LF.
            let end_row = |range: &Range<usize>| {
                let end = to_display(range.end);
                if !range.is_empty() && cells.text[..end].ends_with('\n') {
                    cells.at(end).row - 1
                } else {
                    let line_end =
                        cells.text[end..].find('\n').map_or(cells.text.len(), |n| end + n);
                    cells.at(line_end).row
                }
            };
            let begin = to_display(range.start);
            let start = cells.at(begin).row;
            let line_start = cells.text[..begin].rfind('\n').map_or(0, |n| n + 1);
            let first = cells.at(line_start).row;
            let end = end_row(&range);
            let mut groups = BTreeMap::<usize, SourceDiff>::new();
            for (range, fix) in edits {
                let row = cells.at(to_display(range.start)).row;
                let at = end_row(&range);
                if (row..=at).contains(&caret.row) {
                    caret_diff = Some(at);
                }
                let group = groups.entry(at).or_default();
                removed_bytes.extend(group.prepare(fix, kit, Some(range.start)));
                if !range.is_empty() {
                    let limit = to_display(range.end);
                    let last = cells.at(limit).row;
                    original_rows.push(row..last + usize::from(cells.row_start(last) < limit));
                    originals.push(range);
                }
            }
            // Reserve whole rows independently so neither panel covers editable text.
            for (at, group) in groups {
                let count = group.editor_rows(m, w);
                if count > 0 {
                    diffs.push((at, count, group));
                }
            }
            let diff_rows = diffs.first().filter(|d| d.0 == end).map_or(0, |d| d.1);
            let available = (rows - 2).saturating_sub(end - first).max(4);
            // Keep the first two replacement lines visible on short screens when possible.
            let max_card_rows = (available - diff_rows.min(2)).max(3);
            let limit = max_card_rows as f32 * line - 12.;
            let (element, pixels) = review.card(kit, m, (w, limit), ed);
            let card_rows = (((pixels + 12.) / line).ceil() as usize).min(max_card_rows);
            let at = if start - first + card_rows + 2 <= rows { first } else { start };
            images.card = Some((at, card_rows));
            card = Some((element, pixels));
            for (row, count, _) in &mut diffs {
                let limit = if *row == end { available - card_rows } else { rows - 2 };
                *count = (*count).min(limit);
                images.add_diff(*row, *count);
            }
            if caret.row == start {
                top = top.min(at);
            }
        }
        let heading = |r| {
            if rows - reserved <= HEIGHT + 1 {
                return None;
            }
            labels.heading_before(boundary(cells.row_start(r)))
        };
        let mut bottom = images.text_top(caret.row);
        if let Some(&(at, height, _)) = diffs.iter().find(|d| Some(d.0) == caret_diff)
            && at - caret.row + height + 2 <= rows
        {
            bottom = images.text_top(at) + height;
        }
        while top < caret.row
            && bottom - images.row_top(top) + usize::from(heading(top).is_some()) >= rows - reserved
        {
            top += 1;
        }
        ed.top = original.at(boundary(cells.row_start(top))).row;
        let available = rows - usize::from(heading(top).is_some());
        ed.rows = images.row_at(images.row_top(top) + available - 1) + 1 - top;
        let (top, clipped) = if let Some(scroll) = motion {
            let remaining = scroll_remaining(scroll.start.elapsed());
            cx.wake_at_wall_time(SystemTime::now() + Duration::from_millis(12));
            images.scroll_frame(scroll.from, scroll.clipped, top, remaining)
        } else {
            (top, 0.)
        };
        let sticky = heading(top);
        let offset = usize::from(sticky.is_some());
        let y0 = images.row_top(top);
        let painted = rows + clipped.ceil() as usize;
        let end = (images.row_at(y0 + painted - offset - 1) + 1).min(cells.last_row() + 1);
        let last = if end > cells.last_row() {
            original.text.len()
        } else {
            boundary(cells.row_start(end))
        };
        let mut colors = self.colors[p].borrow_mut();
        let spans = colors.visible(self, p, ed, boundary(cells.row_start(top))..last);
        let mut secondary_lines = HashSet::new();
        let cursors: HashMap<_, _> = ed
            .buffer
            .cursors(&original)
            .map(|(c, primary)| {
                if !primary {
                    secondary_lines.insert(c.line);
                }
                (to_display(c.at), primary)
            })
            .collect();
        let mut mark = review.map(Review::mark_at);
        let ink = Color::srgb(theme["ui.text"].fg.unwrap());
        let mut page = col().size(width, height).key(format!("pane-{p}")).clip_soft(0.);
        let mut hits = vec![Vec::new(); painted];
        let mut thumbnails = Vec::new();
        let mut ime_pos = (left, 0.);
        let mut moving = None;
        if focused {
            let mut state = self.caret.borrow_mut();
            state.painted = None;
            if editing
                && motion.is_none()
                && display.is_none()
                && ed.mode().is_editing()
                && !cx.is_reduced_motion()
            {
                let mut pos = Position {
                    pane: p,
                    version: ed.buffer.text_version().clone(),
                    head: ed.buffer.head(),
                    mode: ed.mode(),
                    row: caret.row,
                    x: left + cw * caret.col as f32,
                    y: (images.text_top(caret.row) - y0 + offset) as f32 * line,
                };
                if let Some((old, start, horizontal)) = &state.moving
                    && old.pane == p
                    && old.version == pos.version
                    && old.mode == pos.mode
                    && old.head != pos.head
                    && (!horizontal || old.row == pos.row)
                    && (old.x, old.y) != (pos.x, pos.y)
                    && let t = caret_remaining(start.elapsed())
                    && t > 0.
                {
                    pos.x += (old.x - pos.x) * t;
                    pos.y += (old.y - pos.y) * t;
                    moving = Some((pos.x, pos.y));
                    cx.wake_at_wall_time(SystemTime::now() + Duration::from_millis(10));
                }
                state.painted = Some(pos);
            }
            if moving.is_none() {
                state.moving = None;
            }
        }
        let moving_block =
            moving.is_some() && ed.mode() == Mode::Normal && ed.external_selection().is_empty();
        let mut overlay_cursor = None;
        let mut git_preview = None;
        let ligatures = self.font.jetbrains && self.font.ligatures;
        let mut painted_row = Vec::new();
        let mut visible = cells.cells_from_row(top).take_while(|c| c.row < end).peekable();
        while let Some(c) = visible.next() {
            let y = images.text_top(c.row) - y0 + offset;
            if c.row_start
                && let Some(image) = images.image(c.row)
            {
                let h = HEIGHT as f32 * line;
                let at = cells.at_col(c.row, (image.left / cw).round() as usize).at;
                thumbnails.push((
                    y,
                    image.left..image.left + image.width,
                    labels.source_at(source(at).0),
                ));
                page = page.child(
                    image
                        .state
                        .render(image.width, h, theme)
                        .absolute(left + image.left, (y as f32 - clipped) * line - h),
                );
            }
            if y >= painted {
                break;
            }
            let x = left + cw * c.col as f32;
            let (at, local) = source(c.at);
            let byte = labels.source_at(at);
            hits[y].push((c.col, byte));
            let y = (y as f32 - clipped) * line;
            if focused && c.row_start && (c.line == caret.line || secondary_lines.contains(&c.line))
            {
                let style =
                    if c.line == caret.line { "ui.cursorline" } else { "ui.cursorline.secondary" };
                page = page.child(
                    solid_background(el(), Color::srgb(theme[style].bg.unwrap()))
                        .size(width, line)
                        .absolute(0., y),
                );
            }
            if c.line_start && margin > 0 {
                let right = left - cw;
                // Both gutter glyphs have about 14 px of visible ink in a 16 px box.
                let icon_center = right - 7.;
                if let Some(rows) = &git {
                    let source = original.at(byte);
                    if source.line_start
                        && let Some(row) = rows.get(source.line)
                    {
                        page = page.child(row.marker(kit, p, source.line, y, line));
                        if self.git.hovered(p) == Some(source.line)
                            && (sticky.is_none() || y >= line)
                        {
                            git_preview = git_preview::card(
                                rows.clone(),
                                p,
                                source.line,
                                kit,
                                m,
                                ligatures,
                                (width - SCROLL_WIDTH, height, icon_center, y),
                            );
                        }
                    }
                }
                let style =
                    theme[if c.line == caret.line { "ui.linenr.selected" } else { "ui.linenr" }];
                let color = Color::srgb(style.fg.unwrap());
                if diagrams.as_ref().is_some_and(|offsets| offsets.binary_search(&byte).is_ok()) {
                    let side = 16.;
                    let version = ed.buffer.text_version().clone();
                    page = page.child(
                        IconButton::new(&crate::icons::WORKFLOW)
                            .variant(IconButtonVariant::Ghost)
                            .skin_with(move |skin| skin.icon(color))
                            .label("Edit diagram")
                            .help("Edit diagram")
                            .size_px(side, line)
                            .on_press(move |s: &mut Workspace, tx: &mut rune::Tx| {
                                let session = s.session.get_mut();
                                if session.panes.tabs().get(p) != Some(&tab)
                                    || session.tabs[tab].buffer.text_version() != &version
                                {
                                    return;
                                }
                                session.panes.focus_on(p);
                                session.active().set_external_selection(byte..byte);
                                s.open_diagram(tx);
                            })
                            .build(kit)
                            .key(format!("diagram-mark-{p}-{byte}"))
                            .absolute(icon_center - side / 2., y),
                    );
                } else {
                    let number = c.number(caret.line).to_string();
                    let number_x = right - cw * number.len() as f32;
                    page = page.child(
                        el().h(line)
                            .center()
                            .absolute(number_x, y)
                            .child(text(number).font(m.mono()).color(color)),
                    );
                }
            }
            if c.row_start && original_rows.iter().any(|r| r.contains(&c.row)) {
                page = page.child(el().size(DIFF_BORDER, line).fill(red).absolute(frame_left, y));
            }
            let cursor = if !focused {
                None
            } else if c.at == caret.at {
                Some(true)
            } else {
                cursors
                    .get(&at)
                    .copied()
                    .filter(|primary| local.is_none() && (!primary || display.is_none()))
            };
            let i = spans.partition_point(|(range, _)| range.end <= byte);
            let style = spans
                .get(i)
                .filter(|(range, _)| range.contains(&byte))
                .map(|(_, i)| theme.syntax[*i]);
            let mut fg = style.and_then(|v| v.fg).map_or(ink, Color::srgb);
            let mut background = None;
            let mut bar = None;
            let i = originals.partition_point(|r| r.end <= byte);
            let marked = originals.get(i).is_some_and(|r| r.contains(&byte));
            let removed = marked && removed_bytes.binary_search(&byte).is_ok();
            let predicted = local.is_some() && (suggestion.is_some() || prediction.contains(&c.at));
            let scope = if predicted {
                None
            } else if let Some(local) = local {
                let clause = display.as_ref().and_then(|d| d.clause.as_ref());
                Some(preedit_run(clause, local).0)
            } else if focused
                && !(moving_block && c.at == caret.at)
                && let Some(primary) =
                    ed.buffer.highlight_with_carets(byte, ed.mode() != Mode::Insert)
            {
                Some(if primary { "ui.selection.primary" } else { "ui.selection" })
            } else if marked {
                background = Some(red.alpha(if removed { 0.26 } else { 0.10 }));
                None
            } else if let Some(active) = mark.as_mut().and_then(|f| f(byte)) {
                Some(if active { "review.active" } else { "review.mark" })
            } else if labels.contains(at) {
                Some("ui.menu")
            } else {
                None
            };
            if let Some(scope) = scope {
                if let Some(bg) = theme[scope].bg {
                    background = Some(Color::srgb(bg));
                }
                if let Some(color) = theme[scope].fg {
                    fg = Color::srgb(color);
                }
            } else if session.show_input_origins
                && let Some(origin) = ed.buffer.input_origin(byte)
            {
                let gradient = match origin {
                    InputOrigin::Paste => Some(("input.origin.paste", "input.origin.paste.end")),
                    InputOrigin::Review => Some(("input.origin.review", "input.origin.review.end")),
                    InputOrigin::Typed => None,
                };
                if let Some((start, end)) = gradient {
                    let t = (c.col as f32 / ed.wrap_cols.saturating_sub(1).max(1) as f32).min(1.);
                    fg = Color::srgb(theme[start].fg.unwrap())
                        .mix(Color::srgb(theme[end].fg.unwrap()), t);
                }
            }
            if c.at == caret.at {
                ime_pos = (x, y);
            }
            if predicted {
                fg = ink.alpha(0.5);
            }
            if let Some(primary) = cursor {
                let cursor = theme[if primary { "ui.cursor.primary" } else { "ui.cursor" }];
                let bg =
                    if editing && ed.mode() == Mode::Insert && (primary || ed.japanese_enabled()) {
                        caret_color(theme, ed.japanese_enabled())
                    } else {
                        Color::srgb(cursor.bg.unwrap())
                    };
                let w = if ed.mode() == Mode::Insert { 2. } else { cw * c.width.max(1) as f32 };
                let h = if ed.mode() == Mode::Select { 3. } else { line };
                if primary && let Some((x, y)) = moving {
                    overlay_cursor =
                        Some(el().size(w, h).fill(bg.alpha(0.8)).absolute(x, y + line - h));
                } else if matches!(ed.mode(), Mode::Insert | Mode::Select) {
                    bar = Some((bg, ed.mode() == Mode::Insert));
                } else if ed.mode() == Mode::Normal {
                    background = Some(bg);
                    fg = Color::srgb(cursor.fg.unwrap());
                }
            }
            let whitespace = whitespace_mark(&c, cells.text);
            if whitespace.is_some() && cursor.is_none() {
                fg = Color::srgb(theme["ui.virtual.indent-guide"].fg.unwrap()).alpha(0.5);
            }
            painted_row.push(PaintedCell {
                col: c.col,
                width: c.width,
                value: whitespace.unwrap_or(c.glyph),
                bold: style.is_some_and(|v| v.bold),
                color: fg,
                background,
                bar,
                underline: style.is_some_and(|v| v.underline)
                    || clause.as_ref().is_some_and(|r| r.contains(&c.at)),
                strike: if removed {
                    Some(red)
                } else {
                    style.is_some_and(|v| v.strikethrough).then_some(fg)
                },
            });
            if visible.peek().is_none_or(|next| next.row != c.row) {
                // Keep viewport position, relative line numbers and hit testing outside the memo.
                let key = format!("text-{p}-{}", c.row);
                let version =
                    (&painted_row, font.to_bits(), cw.to_bits(), line.to_bits(), ligatures);
                let content = memo(key, version, || render_row(&painted_row, m, ligatures));
                page = page.child(content.absolute(left, y));
                painted_row.clear();
            }
        }
        if let Some(cursor) = overlay_cursor {
            page = page.child(cursor);
        }
        let reason = if let Some((at, count)) = images.card
            && (top..end).contains(&at)
        {
            let (element, pixels) = card.unwrap();
            let y = (images.row_top(at) - y0 + offset) as f32 - clipped;
            let margin = (count as f32 * line - pixels) / 2.;
            Some(element.w(w).items_start().absolute(frame_left, y * line + margin))
        } else {
            None
        };
        let mut proposals = Vec::new();
        for (i, (at, count, source_diff)) in diffs.into_iter().enumerate() {
            if !(top..end).contains(&at) {
                continue;
            }
            let review = review.unwrap();
            let y = (images.text_top(at) + 1 - y0 + offset) as f32 - clipped;
            let diff = col()
                .key(format!("ed-diff-{:?}-{i}", review.preview().active))
                .w_full()
                .grow(1.)
                .min_h(0.)
                .scroll(ScrollSpec::default())
                .child(source_diff.render(m, true))
                .scroll_bar(kit);
            proposals.push(
                col()
                    .key(format!("editor-proposal-{i}"))
                    .size(w, count as f32 * line)
                    .absolute(frame_left, y * line)
                    .child(diff),
            );
        }
        if display.is_none()
            && ed.show_startup()
            && let Some(row) = startup_clock_row(ed.wrap_cols, rows)
        {
            let (clock, next) = clock();
            cx.wake_at_wall_time(SystemTime::now() + next);
            let mut weather = self.weather.borrow_mut();
            if matches!(*weather, Weather::Idle) {
                if let Ok(runtime) = untitled_runtime::network() {
                    *weather = Weather::Fetching(());
                    let handle = self.handle.clone();
                    runtime.spawn(async move {
                        let line = fetch_weather().await;
                        handle.update(move |s, _| *s.weather.get_mut() = line.into());
                    });
                } else {
                    *weather = Weather::Unavailable;
                }
            }
            for (i, label) in once(clock.as_str()).chain(weather.line()).enumerate() {
                page = page.child(
                    el().size((width - left).max(0.), line)
                        .center()
                        .absolute(left, (row + i) as f32 * line)
                        .child(text(label.to_owned()).font(m.mono()).color(ink)),
                );
            }
        }
        if let Some((_, depth, title)) = sticky {
            page = page.child(
                row()
                    .size(width, line)
                    .absolute(0., 0.)
                    .pl(left)
                    .pr(12.)
                    .items_center()
                    .fill(Color::srgb(theme["ui.statusline"].bg.unwrap()))
                    .hover_fill(Color::srgb(theme["ui.cursorline"].bg.unwrap()))
                    .cursor(Cursor::Pointer)
                    .child(
                        text(format!("{} {title}", "#".repeat(depth)))
                            .font(m.mono())
                            .w_full()
                            .truncate()
                            .color(Color::srgb(theme["ui.statusline.details"].fg.unwrap())),
                    ),
            );
        }
        let top_byte = sticky.map(|(byte, ..)| byte);
        let last_hit = (images.text_top(cells.last_row()) - y0 + offset).min(hits.len() - 1);
        let painted_top = original.at(boundary(cells.row_start(top))).row;
        let scrolling = motion.is_some();
        let hits = Rc::new(hits);
        let menu_hits = hits.clone();
        page = page
            .on_secondary_press(move |s: &mut Workspace, point, tx| {
                if s.session.get_mut().active().has_japanese_preedit() {
                    return;
                }
                let session = s.session.get_mut();
                let ed = &session.tabs[tab];
                if !ed.mode().is_editing()
                    || ed.pending() != Pending::None
                    || ed.has_japanese_preedit()
                {
                    return;
                }
                let x = point.x - left - origin_x;
                let y = point.y - TITLE_HEIGHT - origin_y;
                let row = ((y / line + clipped) as usize).min(last_hit);
                let hit = &menu_hits[row];
                let col = (x / cw) as usize;
                let index = hit.partition_point(|(c, _)| *c <= col).saturating_sub(1);
                let at = top_byte
                    .filter(|_| y < line)
                    .or_else(|| {
                        thumbnails
                            .iter()
                            .find(|(bottom, span, _)| {
                                row < *bottom && row + HEIGHT >= *bottom && span.contains(&x)
                            })
                            .map(|(_, _, at)| *at)
                    })
                    .or_else(|| hit.get(index).map(|&(_, byte)| byte));
                let Some(at) = at else { return };
                session.panes.focus_on(p);
                let target = session.active().target_at(at);
                s.editor_menu = Some(Menu::Editor(point, target));
                s.focus_editor(tx);
                s.changed(tx);
            })
            .on_wheel(move |s: &mut Workspace, w, tx| {
                if w.mods.ctrl || w.dy == 0. {
                    return false;
                }
                let session = s.session.get_mut();
                let tab = session.panes.tabs()[p];
                let ed = &mut session.tabs[tab];
                let wheel = &mut s.wheel[p];
                let steps = -wheel_steps(&mut wheel.rows, &w, line, true);
                if steps == 0 {
                    return true;
                }
                let old = ed.top;
                ed.scroll_rows(steps, 1);
                if old != ed.top {
                    s.browser.wheel_anchor =
                        Some((ed.buffer.text_version().clone(), ed.buffer.head()));
                    wheel.motion = Some(Scroll {
                        version: ed.buffer.text_version().clone(),
                        start: Instant::now(),
                        from: top,
                        clipped,
                    });
                }
                s.changed(tx);
                true
            })
            .on_drag(move |s: &mut Workspace, d, tx| {
                let inside = (0.0..d.w).contains(&d.x) && (0.0..d.h).contains(&d.y);
                let y = ((d.y / line + clipped) as usize).min(last_hit);
                let hit = &hits[y];
                let heading = top_byte.filter(|_| d.y < line);
                if d.phase == Phase::Down {
                    if heading.is_none() && hit.is_empty() {
                        return;
                    }
                    let session = s.session.get_mut();
                    let resume =
                        session.panes.focus() != p && session.tabs[tab].has_japanese_preedit();
                    session.panes.focus_on(p);
                    s.wheel[p].motion = None;
                    let caret = s.caret.get_mut();
                    caret.moving = caret
                        .painted
                        .take()
                        .filter(|_| d.clicks == 1 && heading.is_none())
                        .map(|pos| (pos, Instant::now(), false));
                    s.focus_editor(tx);
                    if resume {
                        // The first click restores the conversion at its original insertion point.
                        s.changed(tx);
                        return;
                    }
                }
                let session = s.session.get_mut();
                if session.panes.focus() != p || session.panes.active() != tab {
                    return;
                }
                let ed = session.active();
                s.browser.wheel_anchor = None;
                if d.phase == Phase::Up {
                    ed.release_text(inside && !d.cancelled() && heading.is_none());
                } else if let Some(at) = heading {
                    if d.phase == Phase::Down && ed.mode().is_editing() {
                        ed.cancel_japanese();
                        ed.set_external_selection(at..at);
                        ed.top = ed.buffer.layout(ed.wrap_cols).at(at).row;
                    }
                } else if inside && !hit.is_empty() {
                    if scrolling {
                        ed.top = painted_top;
                    }
                    let x = ((d.x - left) / cw) as usize;
                    let i = hit.partition_point(|(col, _)| *col <= x).saturating_sub(1);
                    let c = ed.buffer.layout(ed.wrap_cols).at(hit[i].1);
                    let row = c.row.saturating_sub(ed.top);
                    if d.phase == Phase::Down {
                        ed.press_text(row, c.col, d.clicks as usize);
                    } else if ed.drag_text(row, c.col) {
                        s.caret.get_mut().moving = None;
                    }
                }
                s.changed(tx);
            });
        // The manuscript only mounts visible rows, so a Rune scroll viewport can't
        // measure its extent. Include the same EOF padding as wheel scrolling.
        let total = cells.last_row() + 1 + usize::from(ed.rows > 1);
        if total > ed.rows && height > 0. {
            let max_top = total - ed.rows;
            let minimum = 24_f32.min(height / 2.);
            let thumb = (height * ed.rows as f32 / total as f32).max(minimum);
            let travel = height - thumb;
            let y = travel * ((top as f32 + clipped) / max_top as f32).min(1.);
            let track = el()
                .key(format!("editor-scroll-{p}"))
                .size(SCROLL_WIDTH, height)
                .absolute(width - SCROLL_WIDTH, 0.)
                .child(
                    el().key(format!("editor-thumb-{p}"))
                        .size(8., thumb)
                        .absolute(2., y)
                        .radius(4.)
                        .fill(kit.c.border_strong)
                        .hover_fill(kit.c.text_muted),
                )
                .on_drag(move |s: &mut Workspace, d, tx| {
                    if d.cancelled() {
                        return;
                    }
                    let session = s.session.get_mut();
                    let ed = &mut session.tabs[tab];
                    if !ed.mode().is_editing() || ed.has_japanese_preedit() {
                        return;
                    }
                    if d.phase == Phase::Down {
                        session.panes.focus_on(p);
                        s.wheel[p] = Wheel::default();
                        s.caret.get_mut().moving = None;
                        d.data = if (y..=y + thumb).contains(&d.y) { d.y - y } else { thumb / 2. };
                    }
                    let fraction = ((d.y - d.data) / travel).clamp(0., 1.);
                    let mut target = (fraction * max_top as f32).round() as usize;
                    if compact {
                        let map = &mut s.panes[p].get_mut().map;
                        let layout = map.index.layout(&map.text, ed.wrap_cols);
                        let start = layout.row_start(target.min(layout.last_row()));
                        let at = map.source_boundary(start);
                        target = ed.buffer.layout(ed.wrap_cols).at(at).row;
                    }
                    ed.scroll_rows(target as isize - ed.top as isize, 1);
                    s.browser.wheel_anchor =
                        Some((ed.buffer.text_version().clone(), ed.buffer.head()));
                    if d.phase == Phase::Down {
                        s.focus_editor(tx);
                    }
                    s.changed(tx);
                });
            page = page.child(track);
        }
        if let Some(preview) = git_preview {
            page = page.child(preview);
        }
        if let Some(range) = clause
            && !menu.is_empty()
        {
            let anchor = cells.at(range.start);
            let start = images.text_top(anchor.row).saturating_sub(y0) + offset;
            let last = cells.text[range.clone()]
                .char_indices()
                .next_back()
                .map_or(0, |(at, _)| at);
            let end =
                images.text_top(cells.at(range.start + last).row).saturating_sub(y0) + offset + 1;
            if let Some((top, items)) =
                candidate_panel(menu, start..end, rows, 0, MenuRow::selected)
            {
                let h = items.len() as f32 * line;
                let mut kit = kit.clone();
                kit.metrics.popup_row =
                    Some(PopupRowMetrics { height: line, radius: 3., selected_fill: None });
                kit.ty.ui_compact = m.mono();
                let (list, w) = candidates(items, &kit, m);
                let list = list.build_list(&kit);
                let w = w.min(width);
                let x = (left + cw * anchor.col as f32).min(width - w);
                page = page.child(
                    raised(&kit, list.size(w, h), kit.radius.md).absolute(x, top as f32 * line),
                );
            }
        } else {
            let menu_top = rows.saturating_sub(menu.len());
            for (i, item) in menu.into_iter().enumerate() {
                let style = theme[if item.selected() { "ui.menu.selected" } else { "ui.menu" }];
                page = page.child(
                    solid_background(text(menu_label(item)), Color::srgb(style.bg.unwrap()))
                        .key(format!("menu-{p}-{i}"))
                        .font(m.mono())
                        .color(Color::srgb(style.fg.unwrap()))
                        .size(width, line)
                        .clip_soft(0.)
                        .px(12.)
                        .absolute(0., (menu_top + i) as f32 * line),
                );
            }
        }
        if !focused {
            return (page, None);
        }
        let mut help = Vec::new();
        if let Some(prefix) = show_help {
            let (x, y) = ime_pos;
            page = page.child(el().key("hint-caret").size(1., line).absolute(x, y));
            help = key_help::overlay(kit, prefix, width, y.max(height - y - line), p);
        }
        // The diff and reason must receive wheel events before the manuscript does.
        let proposal = (reason.is_some() || !proposals.is_empty()).then(|| {
            col()
                .size(width, height)
                .absolute(0., 0.)
                .clip_soft(0.)
                .children(reason)
                .children(proposals)
        });
        let page = col()
            .size(width, height)
            .child(page)
            .children(proposal)
            .children(help);
        let m = m.compact();
        let cols = (status_width / m.cell) as usize;
        let status_color = m.status_color();
        let mut bar = row()
            .key("status-bar")
            .size(status_width, line)
            .items_center()
            .clip_soft(0.);
        let overflow = m.overflow_message(ed);
        let chat_input = self.chat.prompt().filter(|_| self.chat_focused);
        let mode = chat_input
            .map(Editor::mode)
            .filter(|m| m.is_editing())
            .unwrap_or(ed.mode());
        let mut status = if let Some((label, scope)) = mode_badge(mode) {
            bar = bar.pl(8.).child(
                Badge::new(label)
                    .colors(
                        Color::srgb(theme[scope].bg.unwrap()),
                        Color::srgb(theme[scope].fg.unwrap()),
                        None,
                    )
                    .font(TextStyle { weight: 700., ..m.ui() })
                    .build(kit)
                    .h(line - 2.),
            );
            if overflow { String::new() } else { ed.msg.clone() }
        } else {
            String::new()
        };
        if ed.disk_conflict {
            status.insert_str(0, "Disk changed · draft kept | ");
        }
        let mut details = String::new();
        if session.nes_enabled {
            details.push_str("NES ");
        }
        if session.show_input_origins
            && let Some(n) = ed.buffer.typed_percent()
        {
            write!(details, "T{n}% ").unwrap();
        }
        if (ed.msg.is_empty() || overflow)
            && ed.pending() != Pending::Reload
            && !ed.disk_conflict
            && cols >= 30
        {
            details.push_str(&cursor_details(
                &ed.cursor_status(&head, &original),
                cols,
                ed.buffer.has_crlf(),
            ));
        }
        bar = bar.child(
            text(status)
                .grow(1.)
                .shrink()
                .clip_soft(0.)
                .pl(8.)
                .font(m.ui())
                .color(status_color),
        );
        let ime = if self.chat_focused {
            chat_input.map(Editor::japanese_enabled)
        } else if self.sidebar_focus == Some(SidebarFocus::Files) {
            self.browser.editing_filter.as_ref().map(|e| e.japanese_enabled())
        } else if editing && (ed.mode() == Mode::Insert || palette) {
            Some(ed.japanese_enabled())
        } else {
            None
        };
        if let Some(japanese) = ime {
            bar = bar.child(
                text(if japanese { "あ" } else { "A" })
                    .key("ime-mode")
                    .font(m.ui())
                    .pr(8.)
                    .color(status_color),
            );
        }
        bar = bar.child(
            text(details)
                .pr(8.)
                .font(m.ui().features("'tnum' 1"))
                .color(status_color),
        );
        if let Some(url) = self.previews.borrow().url(ed) {
            bar = bar.child(text("Preview ↗").font(m.ui()).color(status_color).on_press(
                move |_: &mut Workspace| {
                    let _ = open_external(&url);
                },
            ));
        }
        if self.ghosttext.can_focus(ed) {
            bar = bar.child(
                text("Browser ↗")
                    .font(m.ui())
                    .color(status_color)
                    .on_press(move |s: &mut Workspace| s.focus_browser_field(tab)),
            );
        }
        if self.ghosttext.reconnecting(ed) {
            bar = bar.child(text("Reconnecting…").font(m.ui()).color(status_color));
        }
        (page, Some(bar))
    }
}
