#[cfg(all(all(test, feature = "ime"), test))]
use std::io::sink;
use std::{
    collections::HashSet,
    fmt::Write as _,
    io::{Result, Write},
    mem::swap,
    ops::Range,
    time::Instant,
};

#[cfg(all(all(test, feature = "ime"), test))]
use crossterm::event::KeyCode;
#[cfg(all(all(test, feature = "ime"), test))]
use crossterm::event::KeyModifiers;
use crossterm::{
    cursor, execute, queue,
    style::{
        Attribute, Color, Color::Rgb, Colored, Print, SetAttribute, SetBackgroundColor as Bg,
        SetForegroundColor as Fg,
    },
    terminal,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
#[cfg(test)]
use untitled_core::editor::PickerStatus;
use untitled_core::{
    editor::{
        Editor, KeyHelp, MenuRow, Mode, Pending, PickerPage, PickerRow, is_json,
        named::{PrefixCommand, command_bindings},
        panes::Panes,
        presentation::TabOrder,
        session::Session,
    },
    theme::{HighlightCache, Theme},
};
use untitled_host::startup::clock;
use untitled_layout::{candidate_panel, whitespace_mark};
use untitled_presentation::{
    HighlightRequest, cursor_details, menu_label, mode_badge, picker_message, search_filter,
    search_status, startup_clock_row, tab_title,
};

#[derive(Default)]
struct Colors {
    cache: HighlightCache,
    requested: Option<HighlightRequest>,
    spans: Vec<(Range<usize>, usize)>,
}
#[derive(Default)]
struct PaneCache {
    previous: Vec<Vec<u8>>,
    current: Vec<Vec<u8>>,
    colors: Colors,
}
struct TabBar {
    bytes: Vec<u8>,
    hits: Vec<(Range<usize>, usize)>,
}
type PreeditHits = Vec<Vec<(usize, usize)>>;
pub(crate) struct TextRect {
    pub(crate) cols: Range<u16>,
    pub(crate) rows: Range<u16>,
    pub(crate) hits: Option<PreeditHits>,
    panel: Option<(Range<u16>, Range<u16>)>,
}

impl TextRect {
    pub(crate) fn contains(&self, col: u16, row: u16) -> bool {
        self.cols.contains(&col)
            && self.rows.contains(&row)
            && !self
                .panel
                .as_ref()
                .is_some_and(|(xs, ys)| xs.contains(&col) && ys.contains(&row))
    }
}

type Shape = (u16, u16, bool, Panes);

pub(crate) struct Frame {
    pub(crate) tab_hits: Vec<(Range<usize>, usize)>,
    pub(crate) text_rects: [Option<TextRect>; 2],
    pub(crate) clock_deadline: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct Renderer {
    panes: [PaneCache; 2],
    previous_bar: Vec<u8>,
    layout: Option<Shape>,
}

fn color(n: u32) -> Color {
    Rgb { r: (n >> 16) as u8, g: (n >> 8) as u8, b: n as u8 }
}
// Keep the active tab visible even when the whole strip won't fit.
fn tab_bar(session: &Session, order: &TabOrder, width: usize, theme: &Theme) -> Result<TabBar> {
    let workspace = format!(" {} │", session.workspace_name().replace(char::is_control, "�"));
    let prefix = if session.workspace_enabled() && workspace.width() <= width / 3 {
        workspace.as_str()
    } else {
        ""
    };
    let tabs = order.displayed(session);
    let active = tabs
        .iter()
        .position(|&i| i == session.panes.active())
        .unwrap_or_default();
    let labels: Vec<_> = tabs
        .iter()
        .map(|&i| {
            let ed = &session.tabs[i];
            let title = tab_title(
                &ed.title(),
                ed.buffer.is_dirty(),
                ed.disk_conflict,
                session.remote_status(ed),
            );
            format!(" {title} ")
        })
        .collect();
    let mut start = active;
    let mut spare =
        width.saturating_sub(labels.get(active).map_or(0, |s| s.width()) + prefix.width());
    while start > 0 && labels[start - 1].width() <= spare {
        spare -= labels[start - 1].width();
        start -= 1;
    }
    let mut bar = Vec::new();
    let mut hits = Vec::new();
    let inactive = theme["ui.statusline.inactive"];
    queue!(
        bar,
        cursor::MoveTo(0, 0),
        SetAttribute(Attribute::Reset),
        Bg(color(inactive.bg.unwrap())),
        terminal::Clear(terminal::ClearType::CurrentLine)
    )?;
    queue!(bar, Fg(color(inactive.fg.unwrap())), Print(prefix))?;
    let mut col = prefix.width();
    for (i, label) in labels.iter().enumerate().skip(start) {
        let from = col;
        if Colored::ansi_color_disabled_memoized() {
            queue!(
                bar,
                SetAttribute(if i == active { Attribute::Reverse } else { Attribute::Reset })
            )?;
        } else {
            let style = if i == active { theme["ui.bufferline.active"] } else { inactive };
            queue!(bar, Bg(color(style.bg.unwrap())), Fg(color(style.fg.unwrap())))?;
        }
        for g in label.graphemes(true) {
            if col + g.width() > width {
                break;
            }
            col += g.width();
            queue!(bar, Print(g))?;
        }
        hits.push((from..col, tabs[i]));
        if col == width || col - from < label.width() {
            break;
        }
    }
    queue!(bar, SetAttribute(Attribute::Reset))?;
    Ok(TabBar { bytes: bar, hits })
}

struct TerminalRow {
    label: String,
    selected: bool,
    binding: Option<Range<usize>>,
}

impl From<MenuRow> for TerminalRow {
    fn from(row: MenuRow) -> Self {
        let selected = row.selected();
        let label = match row {
            MenuRow::Candidate { digit, text, .. } => format!("{digit}. {text}"),
            _ => menu_label(row),
        };
        Self { label, selected, binding: None }
    }
}

fn picker_rows(page: PickerPage<'_>, height: usize) -> Vec<TerminalRow> {
    let mut lines: Vec<_> = page
        .preview
        .into_iter()
        .take(height.saturating_sub(8))
        .map(|label| TerminalRow { label, selected: false, binding: None })
        .collect();
    let len = page.rows.len();
    if len == 0 {
        lines.push(TerminalRow {
            label: picker_message(page.status).into(),
            selected: false,
            binding: None,
        });
    }
    for (i, row) in page.rows.into_iter().enumerate() {
        let index = page.start + i;
        let label = match row {
            PickerRow::File { path, preview: "" } => path.to_owned(),
            PickerRow::File { path, preview } => format!("{path}  ·  {preview}"),
            PickerRow::Heading { mut parents, title, .. } => {
                parents.push(title);
                let marker = match (i == 0 && index > 0, i + 1 == len && index + 1 < page.count) {
                    (true, true) => "↕ ",
                    (true, false) => "↑ ",
                    (false, true) => "↓ ",
                    (false, false) if page.count > len => "  ",
                    (false, false) => "",
                };
                format!("{marker}{}", parents.join(" › "))
            }
            PickerRow::Search { path, chat, line, column, snippet, .. } => {
                let path = path.to_string_lossy().replace(char::is_control, "�");
                if chat {
                    format!("{path}  ·  {snippet}")
                } else {
                    format!("{path}:{line}:{column}  ·  {snippet}")
                }
            }
        };
        lines.push(TerminalRow {
            label,
            selected: index == page.selected,
            binding: None,
        });
    }
    lines
}

#[test]
fn heading_markers_indicate_hidden_rows() {
    for (start, marker) in [(0, "↓"), (1, "↕"), (2, "↑")] {
        let page = PickerPage {
            rows: vec![PickerRow::Heading { parents: vec!["本"], title: "章", line: 2 }],
            preview: vec![],
            selected: start,
            start,
            count: 3,
            status: PickerStatus::NoHeadings,
        };
        let rows = picker_rows(page, 1);
        assert_eq!(rows[0].label, format!("{marker} 本 › 章"));
        assert!(rows[0].selected);
    }
}

fn align_shortcuts(rows: &mut [TerminalRow]) {
    let width = rows.iter().map(|row| row.label.len()).max().unwrap_or(0);
    for row in rows {
        let bindings =
            command_bindings(&row.label, |cmd| matches!(cmd, PrefixCommand::Workspace(_)));
        if !bindings.keys.is_empty() {
            let keys = bindings.keys.join(" / ");
            let start = width + 2;
            row.binding = Some(start..start + keys.len());
            row.label = format!("{:width$}  {keys}", row.label);
            if let Some(condition) = bindings.condition {
                write!(row.label, " ({condition})").unwrap();
            }
        }
    }
}

#[test]
fn command_shortcuts_align_and_leave_conditions_unstyled() {
    let mut rows = ["new", "toggle-task", "toggle-input-origins"].map(|name| TerminalRow {
        label: name.into(),
        selected: false,
        binding: None,
    });
    align_shortcuts(&mut rows);
    assert_eq!(rows[0].label, "new                   Space n");
    assert_eq!(rows[1].label, "toggle-task           Enter (inside task marker)");
    assert_eq!(&rows[1].label[rows[1].binding.clone().unwrap()], "Enter");
    assert_eq!(rows[2].binding, None);
}

fn hint_rows(help: KeyHelp, rows: usize) -> Vec<TerminalRow> {
    help.hints()
        .into_iter()
        .filter(|hint| !matches!(hint.command, Some(PrefixCommand::Gui(_))))
        .take(rows)
        .map(|hint| {
            let mut label = hint.keys.join(", ");
            let binding = (!label.is_empty()).then_some(0..label.len());
            if binding.is_some() {
                label.push_str("  ");
            }
            label.push_str(hint.description);
            TerminalRow { label, selected: false, binding }
        })
        .collect()
}

#[test]
fn key_help_filters_gui_commands_and_emphasizes_all_alternatives() {
    let space = hint_rows(Pending::Space.key_help().unwrap(), usize::MAX);
    assert!(space.iter().any(|row| row.label == "w  Window commands"));
    assert!(!space.iter().any(|row| row.label == "v  Preview"));
    let view = hint_rows(Pending::View.key_help().unwrap(), 1);
    assert_eq!(view[0].label, "z, c  Center cursor line");
    assert_eq!(view[0].binding, Some(0..4));
    assert!(hint_rows(Pending::Goto.key_help().unwrap(), 0).is_empty());
}

fn draw(
    ed: &mut Editor,
    terminal_out: &mut impl Write,
    PaneCache { previous, current, colors }: &mut PaneCache,
    theme: &Theme,
    focused: bool,
    (x, y, w, h): (u16, u16, u16, u16),
    weather: Option<&str>,
) -> Result<(TextRect, Option<Instant>)> {
    let at = |col, row| cursor::MoveTo(x + col, y + row);
    let erase = |width: usize| Print(format!("\x1b[{width}X"));
    let cols = x..x + w;
    let w = usize::from(w.max(1));
    let rows = usize::from(h.saturating_sub(1));
    ed.rows = rows;
    let lines = if !focused {
        Vec::new()
    } else if let Some(help) = ed.pending().key_help()
        && ed.japanese_active_clause().is_none()
    {
        hint_rows(help, rows)
    } else if let Some(page) = ed.picker_page() {
        let mut list = picker_rows(page, rows);
        if ed.global_search() {
            let expanded = ed.search_chat_expanded();
            if expanded {
                list.clear();
            }
            let mut context = vec![];
            if list.len() < rows {
                context.push(TerminalRow {
                    label: format!(
                        "{} (Tab) · {}{}",
                        search_filter(ed.search_filter()),
                        ed.search_progress().map_or_else(String::new, |p| {
                            search_status(p.matches, p.pending(), p.failed, p.status)
                        }),
                        if ed.search_results_focused() {
                            " · p preview · y link · Y permalink"
                        } else {
                            ""
                        }
                    ),
                    selected: false,
                    binding: None,
                });
            }
            let room = rows.saturating_sub(list.len() + context.len());
            if let Some((_, text, line)) = ed.search_preview() {
                let start = line.saturating_sub(1 + room / 2);
                for (i, l) in text.lines().enumerate().skip(start).take(room) {
                    context.push(TerminalRow {
                        label: l.replace(char::is_control, " "),
                        selected: i + 1 == line,
                        binding: None,
                    });
                }
            }
            context.extend(list);
            context
        } else {
            list
        }
    } else {
        let mut lines: Vec<_> = ed.menu_rows(rows).into_iter().map(TerminalRow::from).collect();
        if ed.completing_command() {
            align_shortcuts(&mut lines);
        }
        lines
    };
    let ime = focused && ed.mode() == Mode::Insert && ed.japanese_enabled();
    let menu_top = if ime { rows } else { rows.saturating_sub(lines.len()) };
    let margin = ed.buffer.gutter(w);
    ed.wrap_cols = w - margin;
    let original = ed.buffer.layout(ed.wrap_cols);
    let head = &original.at(ed.buffer.head());
    let cursorlines: HashSet<_> = ed.buffer.cursors(&original).map(|(c, _)| c.line).collect();
    let display = ime.then(|| ed.japanese_display(&original)).flatten();
    let primary = display
        .as_ref()
        .map_or(ed.buffer.head()..ed.buffer.head(), |d| d.primary.clone());
    let clause = display.as_ref().and_then(|d| d.clause.as_ref());
    let (layout, active) = match &display {
        Some(d) => (Some(d.layout()), d.primary_clause()),
        None => (None, None),
    };
    let cells = layout.as_ref().unwrap_or(&original);
    let panel_anchor = active.as_ref().map(|r| {
        let text = &cells.text[r.clone()];
        r.start + text.grapheme_indices(true).next_back().map_or(0, |(at, _)| at)
    });
    let start = cells.at(active.as_ref().map_or(primary.start, |r| r.start));
    let caret = cells.at(active.as_ref().map_or(primary.end, |r| r.end));
    let panel_row = panel_anchor.map_or(caret.row, |byte| cells.at(byte).row);
    ed.top = ed.top.min(head.row).max((head.row + 1).saturating_sub(rows.max(1)));
    let top = ed.top.max((caret.row + 1).saturating_sub(rows.max(1)));
    let source = |at| display.as_ref().map_or((at, None), |d| d.source(at));
    let visible = cells.visible_bytes(top, rows);
    let visible = source(visible.start).0..source(visible.end).0;
    let request = HighlightRequest::new(
        ed.buffer.document_id(),
        ed.buffer.text_version(),
        is_json(&ed.path),
        visible,
    );
    if colors.requested.as_ref() != Some(&request) {
        colors.spans =
            colors
                .cache
                .highlight(ed.buffer.text(), request.visible.clone(), request.json);
        colors.requested = Some(request);
    }
    let spans = &colors.spans;
    let background = theme["ui.background"].bg.unwrap();
    let foreground = theme["ui.text"].fg.unwrap();
    // Keep the gutter separate: vertical movement changes every relative
    // line number, but not every line of text.
    current.resize_with(rows + usize::from(h), Vec::new);
    for row in current.iter_mut() {
        row.clear();
    }
    let mut hits = display.as_ref().map(|_| vec![Vec::new(); rows]);
    let (gutters, body) = current.split_at_mut(rows);
    for (i, row) in body[..rows].iter_mut().enumerate() {
        queue!(
            gutters[i],
            at(0, i as u16),
            SetAttribute(Attribute::Reset),
            Bg(color(background)),
            Print(" ".repeat(margin))
        )?;
        queue!(
            row,
            at(margin as u16, i as u16),
            SetAttribute(Attribute::Reset),
            Bg(color(background)),
            erase(w - margin)
        )?;
    }
    if margin > 1
        && let Some(row) = gutters.get_mut(cells.last_row() + 1 - top)
    {
        queue!(
            row,
            at((margin - 2) as u16, (cells.last_row() + 1 - top) as u16),
            Fg(color(theme["ui.linenr"].fg.unwrap())),
            Print("~")
        )?;
    }
    for c in cells.cells_from_row(top).take_while(|c| c.row < top + rows) {
        let row = c.row - top;
        let (byte, composing) = source(c.at);
        if let Some(hits) = &mut hits {
            hits[row].push((c.col, byte));
        }
        let out = &mut body[row];
        let line_bg = if c.line == head.line {
            theme["ui.cursorline"].bg.unwrap()
        } else if cursorlines.contains(&c.line) {
            theme["ui.cursorline.secondary"].bg.unwrap()
        } else {
            background
        };
        if c.col == 0 && line_bg != background {
            out.clear();
            queue!(
                out,
                at(margin as u16, row as u16),
                SetAttribute(Attribute::Reset),
                Bg(color(line_bg)),
                erase(w - margin)
            )?;
        }
        if c.col == 0 && margin > 0 {
            let fg = theme[if c.line == head.line { "ui.linenr.selected" } else { "ui.linenr" }]
                .fg
                .unwrap();
            gutters[row].clear();
            queue!(
                gutters[row],
                at(0, row as u16),
                SetAttribute(Attribute::Reset),
                Bg(color(line_bg)),
                Fg(color(fg)),
                Print(if c.line_start && margin > 1 {
                    format!("{:>width$} ", c.number(head.line), width = margin - 1)
                } else {
                    " ".repeat(margin)
                })
            )?;
        }
        queue!(out, at((c.col + margin) as u16, row as u16))?;
        if let Some(local) = composing {
            let selected = clause.is_none_or(|r| r.contains(&local));
            let style = theme[if selected { "ui.menu.selected" } else { "ui.menu" }];
            queue!(
                out,
                SetAttribute(Attribute::Reset),
                Bg(color(style.bg.unwrap())),
                Fg(color(style.fg.unwrap())),
                SetAttribute(Attribute::Underlined)
            )?;
            if selected && Colored::ansi_color_disabled_memoized() {
                queue!(out, SetAttribute(Attribute::Reverse))?;
            }
            queue!(out, Print(c.glyph))?;
            continue;
        }
        let mark = whitespace_mark(&c, cells.text);
        let style = ed
            .buffer
            .highlight(byte)
            .filter(|primary| {
                !(ed.mode() == Mode::Insert && *primary && ed.buffer.primary_range().is_empty())
            })
            .map(|p| theme[if p { "ui.selection.primary" } else { "ui.selection" }])
            .or_else(|| mark.map(|_| theme["ui.virtual.indent-guide"]))
            .or_else(|| {
                spans
                    .get(spans.partition_point(|(r, _)| r.end <= byte))
                    .map(|(_, s)| theme.syntax[*s])
            })
            .unwrap_or_default();
        queue!(
            out,
            SetAttribute(Attribute::Reset),
            Bg(color(style.bg.unwrap_or(line_bg))),
            Fg(color(style.fg.unwrap_or(foreground)))
        )?;
        if style.bold {
            queue!(out, SetAttribute(Attribute::Bold))?;
        }
        if style.underline {
            queue!(out, SetAttribute(Attribute::Underlined))?;
        }
        queue!(out, Print(mark.unwrap_or(c.glyph)))?;
    }
    let mut clock_deadline = None;
    if display.is_none()
        && ed.show_startup()
        && let Some(row) = startup_clock_row(w - margin, menu_top)
    {
        let (clock, next) = clock();
        clock_deadline = Some(Instant::now() + next);
        for (row, line) in [(row, Some(clock.as_str())), (row + 1, weather)] {
            if let Some(line) = line.filter(|line| line.width() <= w - margin) {
                let col = margin + (w - margin - line.width()) / 2;
                queue!(
                    body[row],
                    at(col as u16, row as u16),
                    SetAttribute(Attribute::Reset),
                    Bg(color(background)),
                    Fg(color(foreground)),
                    Print(line)
                )?;
            }
        }
    }
    let mut panel = None;
    if ime {
        let clause = start.row.saturating_sub(top)..(panel_row + 1).saturating_sub(top);
        if w - margin >= 6
            && let Some((first, lines)) =
                candidate_panel(lines, clause, rows, 2, |row| row.selected)
        {
            let panel_height = lines.len() + 2;
            let width =
                (lines.iter().map(|row| row.label.width()).max().unwrap() + 4).min(w - margin);
            let col = (margin + start.col).min(w - width) as u16;
            let left = x + col;
            let top = y + first as u16;
            panel = Some((left..left + width as u16, top..top + panel_height as u16));
            let border = theme["ui.menu"];
            for i in 0..panel_height {
                let row = &mut body[first + i];
                queue!(
                    row,
                    at(col, (first + i) as u16),
                    SetAttribute(Attribute::Reset),
                    Bg(color(border.bg.unwrap())),
                    Fg(color(border.fg.unwrap()))
                )?;
                if i == 0 || i + 1 == panel_height {
                    let (left, right) = if i == 0 { ('╭', '╮') } else { ('╰', '╯') };
                    queue!(row, Print(format!("{left}{}{right}", "─".repeat(width - 2))))?;
                } else {
                    let TerminalRow { label, selected, .. } = &lines[i - 1];
                    let style = theme[if *selected { "ui.menu.selected" } else { "ui.menu" }];
                    queue!(
                        row,
                        Print('│'),
                        Bg(color(style.bg.unwrap())),
                        Fg(color(style.fg.unwrap()))
                    )?;
                    if *selected && Colored::ansi_color_disabled_memoized() {
                        queue!(row, SetAttribute(Attribute::Reverse))?;
                    }
                    queue!(row, Print(' '))?;
                    let mut left = width - 4;
                    for g in label.graphemes(true) {
                        let Some(remaining) = left.checked_sub(g.width()) else { break };
                        left = remaining;
                        queue!(row, Print(g))?;
                    }
                    queue!(
                        row,
                        Print(" ".repeat(left + 1)),
                        SetAttribute(Attribute::Reset),
                        Bg(color(border.bg.unwrap())),
                        Fg(color(border.fg.unwrap())),
                        Print('│')
                    )?;
                }
            }
        }
    } else {
        for (i, TerminalRow { label, selected, binding }) in
            lines.into_iter().take(rows).enumerate()
        {
            let y = menu_top + i;
            gutters[y].clear();
            let row = &mut body[y];
            row.clear();
            let style = theme[if selected { "ui.menu.selected" } else { "ui.menu" }];
            queue!(
                row,
                at(0, y as u16),
                SetAttribute(Attribute::Reset),
                Bg(color(style.bg.unwrap())),
                Fg(color(style.fg.unwrap())),
                erase(w)
            )?;
            let mut used = 0;
            for (offset, g) in label.grapheme_indices(true) {
                used += g.width();
                if used > w {
                    break;
                }
                if binding.as_ref().is_some_and(|keys| offset == keys.start) {
                    queue!(row, SetAttribute(Attribute::Bold))?;
                } else if binding.as_ref().is_some_and(|keys| offset == keys.end) {
                    queue!(row, SetAttribute(Attribute::NormalIntensity))?;
                }
                queue!(row, Print(g))?;
            }
            if binding.is_some() {
                queue!(row, SetAttribute(Attribute::NormalIntensity))?;
            }
        }
    }
    if let Some(out) = body.get_mut(rows) {
        let mut status = if ed.pending() == Pending::Reload {
            "Reload and discard edits? [y/N]".into()
        } else if !ed.mode().is_editing() {
            ed.command_line()
        } else {
            let marker = if ed.disk_conflict { " [disk!]" } else { "" };
            if ime {
                format!("{marker} [あ]  {}", ed.msg)
            } else {
                format!("{marker}  {}", ed.msg)
            }
        };
        queue!(
            out,
            at(0, rows as u16),
            SetAttribute(Attribute::Reset),
            Bg(color(theme["ui.statusline"].bg.unwrap())),
            Fg(color(theme["ui.statusline"].fg.unwrap())),
            erase(w)
        )?;
        let mut used = 0;
        let mut details_start = None;
        if let Some((label, style)) = mode_badge(ed.mode()) {
            let label = format!(" {label} ");
            let style = theme[style];
            used = label.len().min(w);
            if ed.msg.is_empty() && ed.pending() != Pending::Reload {
                let details =
                    cursor_details(&ed.cursor_status(head, &original), w, ed.buffer.has_crlf());
                if let Some(padding) = w.checked_sub(used + status.width() + details.width()) {
                    status.push_str(&" ".repeat(padding));
                    details_start = Some(status.len());
                    status.push_str(&details);
                }
            }
            queue!(
                out,
                Bg(color(style.bg.unwrap())),
                Fg(color(style.fg.unwrap())),
                Print(&label[..used]),
                Bg(color(theme["ui.statusline"].bg.unwrap())),
                Fg(color(theme["ui.statusline"].fg.unwrap()))
            )?;
        } else if ed.pending() != Pending::Reload
            && let Some(placeholder) = ed.regex_placeholder()
        {
            details_start = Some(status.len());
            status.push_str(placeholder);
        }
        for (offset, g) in status.grapheme_indices(true) {
            if Some(offset) == details_start {
                queue!(out, Fg(color(theme["ui.statusline.details"].fg.unwrap())))?;
            }
            let g = if g.chars().any(char::is_control) { "�" } else { g };
            used += g.width();
            if used > w {
                break;
            }
            queue!(out, Print(g))?;
        }
    }
    let mut update = Vec::new();
    queue!(update, terminal::BeginSynchronizedUpdate)?;
    for (i, row) in current.iter().enumerate() {
        if previous.get(i) != Some(row) {
            update.extend_from_slice(row);
        }
    }
    queue!(update, SetAttribute(Attribute::Reset))?;
    if caret.row - top < menu_top && ed.mode().is_editing() {
        queue!(
            update,
            at((caret.col + margin) as u16, (caret.row - top) as u16),
            match ed.mode() {
                Mode::Insert => cursor::SetCursorStyle::SteadyBar,
                Mode::Select => cursor::SetCursorStyle::SteadyUnderScore,
                _ => cursor::SetCursorStyle::SteadyBlock,
            },
            cursor::Show
        )?;
    } else {
        queue!(update, cursor::Hide)?;
    }
    queue!(update, terminal::EndSynchronizedUpdate)?;
    terminal_out.write_all(&update)?;
    terminal_out.flush()?;
    swap(previous, current);
    Ok((TextRect { cols, rows: y..y + menu_top as u16, hits, panel }, clock_deadline))
}

#[cfg(all(test, feature = "ime"))]
#[test]
fn opening_candidates_keeps_the_bottom_line_in_place() {
    let mut ed = Editor::from_text("line\n".repeat(20));
    ed.rows = 12;
    ed.wrap_cols = 60;
    ed.press_text(15, 0, 1);
    ed.japanese_key(KeyCode::F(2), KeyModifiers::NONE);
    for c in "kanji".chars() {
        ed.japanese_key(KeyCode::Char(c), KeyModifiers::NONE);
    }
    let theme = Session::<Editor>::default().appearance.theme(true);
    let mut cache = PaneCache::default();
    let mut paint = |ed: &mut Editor| {
        draw(ed, &mut sink(), &mut cache, theme, true, (8, 2, 64, 13), None)
            .unwrap()
            .0
    };
    let before = paint(&mut ed).hits.unwrap()[11][0];
    ed.japanese_key(KeyCode::Char(' '), KeyModifiers::NONE);
    assert!(ed.japanese_active_clause().is_some());
    let rect = paint(&mut ed);
    assert_eq!(rect.hits.as_ref().unwrap()[11][0], before);
    let left = 8 + ed.buffer.gutter(64) as u16;
    assert!(!rect.contains(left, 12));
    assert!(!rect.contains(left + 2, 11));
    assert!(rect.contains(left - 1, 11));
    assert!(rect.contains(left, 13));
    assert!(String::from_utf8_lossy(&cache.previous[12 + 10]).contains('╰'));
}

impl Renderer {
    pub(crate) fn invalidate_layout(&mut self) {
        self.layout = None;
    }

    pub(crate) fn draw(
        &mut self,
        session: &mut Session,
        order: &TabOrder,
        out: &mut impl Write,
        system_dark: bool,
        weather: Option<&str>,
    ) -> Result<Frame> {
        let (w, h) = terminal::size()?;
        let theme = session.appearance.theme(system_dark);
        let TabBar { bytes: bar, hits: tab_hits } = tab_bar(session, order, usize::from(w), theme)?;
        if self.previous_bar != bar {
            out.write_all(&bar)?;
            self.previous_bar = bar;
        }
        let h = h.saturating_sub(1);
        if h == 0 {
            execute!(out, cursor::Hide)?;
        }
        let split = session.panes.tabs().len() == 2
            && if session.panes.horizontal() { h >= 4 } else { w >= 8 };
        let shape = (w, h, split, session.panes);
        if self.layout != Some(shape) {
            for pane in &mut self.panes {
                pane.previous.clear();
                pane.current.clear();
            }
            self.layout = Some(shape);
        }
        let mut text_rects = [const { None }; 2];
        let mut clock_deadline = None;
        let first = if split {
            let (span, min) = if session.panes.horizontal() { (h, 2) } else { (w, 4) };
            ((f32::from(span) * session.panes.ratio()) as u16).clamp(min, span - min)
        } else {
            0
        };
        for p in [1 - session.panes.focus(), session.panes.focus()] {
            if h == 0 || (!split && p != session.panes.focus()) {
                continue;
            }
            let rect = match (split, session.panes.horizontal(), p) {
                (false, _, _) => (0, 0, w, h),
                (true, true, 0) => (0, 0, w, first),
                (true, true, _) => (0, first, w, h - first),
                (true, false, 0) => (0, 0, first, h),
                (true, false, _) => (first, 0, w - first, h),
            };
            let rect = (rect.0, rect.1 + 1, rect.2, rect.3);
            let focused = p == session.panes.focus();
            let editor =
                if focused { session.active() } else { &mut session.tabs[session.panes.tabs()[p]] };
            let (text, clock) =
                draw(editor, out, &mut self.panes[p], theme, focused, rect, weather)?;
            clock_deadline = clock.or(clock_deadline);
            text_rects[p] = Some(text);
        }
        Ok(Frame { tab_hits, text_rects, clock_deadline })
    }
}
