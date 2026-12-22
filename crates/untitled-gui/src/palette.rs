use std::path::MAIN_SEPARATOR;

use rune::{Color, El, Key, KeyEvent, Mods, TextEdit, TextStyle, col, el, row, text};
use rune_kit::{
    ControlSize, FindBar, Keybind, Kit, Placement, Popover, PopupItem, PopupList, TextInput,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use untitled_core::{
    editor::{
        Editor, PickerRow,
        named::{Builtin, command_bindings},
    },
    theme::Theme,
};
use untitled_presentation::picker_message;

use crate::{
    GuiCommand, K, Mode, OS_IME, Workspace,
    pane::candidates,
    view::{Metrics, TITLE_HEIGHT, caret_color},
};

// The editor owns input, including Japanese conversion. Rune only renders the snapshot.
fn prompt_edit(
    ed: &Editor,
    preedit: &str,
    width: f32,
    style: TextStyle,
    theme: &Theme,
) -> (TextEdit, El) {
    let (prompt, end) = ed.prompt_display(preedit);
    let mut cells = ((width - 24.) / (style.size * 0.6)).max(1.) as usize;
    let mut start = end;
    for (i, g) in prompt[..end].grapheme_indices(true).rev() {
        let Some(left) = cells.checked_sub(g.width()) else {
            break;
        };
        cells = left;
        start = i;
    }
    let mut edit = TextEdit::new(&prompt[start..]);
    edit.set_caret(end - start);
    let mut cursor = el()
        .key("field-caret")
        .size(2., style.line_px())
        .fill(caret_color(theme, ed.japanese_enabled()));
    if OS_IME {
        cursor = cursor.ime_cursor();
    }
    let caret = row()
        .a11y_hidden()
        .child(
            text(prompt[start..end].to_owned())
                .font(style)
                .color(Color::TRANSPARENT),
        )
        .child(cursor);
    (edit, caret)
}

pub fn prompt_field(
    ed: &Editor,
    preedit: &str,
    width: f32,
    kit: &Kit,
    m: Metrics,
    focused: bool,
) -> El {
    let height = m.line + 8.;
    let style = kit.ty.ui.mono();
    let (edit, mut caret) = prompt_edit(ed, preedit, width, style, m.theme);
    if preedit.is_empty()
        && let Some(pattern) = ed.regex_placeholder()
    {
        caret = caret.max_w((width - 16.).max(0.)).child(
            text(pattern.replace(char::is_control, "◆"))
                .font(style)
                .color(kit.c.text_muted)
                .shrink()
                .truncate(),
        );
    }
    let field = TextInput::new(&edit)
        .plain()
        .text_style(style)
        .width(None)
        .height(height)
        .build(kit);
    if focused { field.child(caret.absolute(8., (height - style.line_px()) / 2.)) } else { field }
}

pub fn build(
    ed: &mut Editor,
    preedit: &str,
    kit: &Kit,
    m: Metrics,
    window: f32,
    height: f32,
    layer: &mut Vec<El>,
) {
    let search = ed.mode() == Mode::Search;
    let kit = &m.panel_kit(kit);
    let width = (window - 24.).clamp(1., kit.text_size(if search { 320. } else { 520. }));
    let close = |s: &mut Workspace| {
        if s.preedit.is_empty() {
            s.session
                .get_mut()
                .active()
                .key_with_register(K::Esc, &mut s.register);
        }
    };
    let header = if search {
        let mut find_kit = kit.clone();
        find_kit.ty.ui_compact = kit.ty.ui.mono();
        let field = width - kit.text_size(180.);
        let (edit, caret) = prompt_edit(ed, preedit, field, find_kit.ty.ui_compact, m.theme);
        let count = match ed.search_count() {
            Some(0) => "No matches".into(),
            Some(1) => "1 match".into(),
            Some(1001..) => "1,000+ matches".into(),
            Some(n) => format!("{n} matches"),
            None if ed.cmd.is_empty() => "Find".into(),
            None => "Invalid regex".into(),
        };
        FindBar::new(&edit)
            .width(None)
            .control_size(ControlSize::Small)
            .show_search_icon(false)
            .matches(None, ed.search_count().unwrap_or(0))
            .status_text(count)
            .on_step(|s: &mut Workspace, forward, tx| {
                let ed = s.session.get_mut().active();
                if s.preedit.is_empty() && !ed.has_japanese_preedit() {
                    ed.step_search(forward);
                    s.changed(tx);
                }
            })
            .on_close(move |s: &mut Workspace, tx| {
                close(s);
                s.changed(tx);
            })
            .build(&find_kit)
            .child(caret.absolute(12., 8.))
    } else {
        prompt_field(ed, preedit, width, kit, m, true)
    };
    let x = if search { window - 8. } else { window / 2. };
    let placement = if search { Placement::BottomEnd } else { Placement::Bottom };
    let converting = ed.japanese_active_clause().is_some();
    let mut list = if converting {
        candidates(ed.conversion_rows(ed.rows), kit, m).0
    } else if ed.mode() == Mode::Files {
        PopupList::<Workspace>::new("picker", "").label("Picker")
    } else if ed.mode() == Mode::Command {
        PopupList::<Workspace>::new("command-palette", "").label("Command palette")
    } else {
        let popup = if search {
            Popover::new("find").content_key("find-bar").label("Find")
        } else {
            Popover::new("prompt")
                .content_key("input-palette")
                .label("Editor input")
        };
        popup
            .open(true)
            .at(x, TITLE_HEIGHT + 8.)
            .placement(placement)
            .gutter(0.)
            .padding(0.)
            .width(width)
            .focus_return(false)
            .close_on_escape(false)
            .on_close(close)
            .child(header)
            .build_overlay(kit, layer);
        return;
    }
    .open(true)
    .anchor_rect([x, TITLE_HEIGHT, 0., 0.])
    .placement(placement)
    .gutter(8.)
    .width(width)
    .header(header)
    .padding(4.)
    .max_height((height - m.line - 32.).clamp(m.line, 9. * m.line))
    .on_close(close);
    let filtering = !ed.cmd.is_empty();
    if converting {
        list.build(kit, layer);
        return;
    }
    if let Some(page) = ed.picker_page() {
        let mut available = height - m.line - 32.;
        let preview_line = kit.ty.ui_compact.line_px();
        let minimum = m.line + preview_line + 12.;
        if !page.preview.is_empty() && available >= minimum {
            let mut footer = col().w_full().px(8.).py(4.);
            for line in page.preview {
                if available < minimum {
                    break;
                }
                footer = footer.child(
                    text(line)
                        .h(preview_line)
                        .font(kit.ty.ui_compact.mono())
                        .color(kit.c.text_muted)
                        .truncate(),
                );
                available -= preview_line;
            }
            list = list
                .footer(footer)
                .max_height((available - 12.).clamp(m.line, 8. * m.line));
        }
        list = list
            .empty_message(picker_message(page.status))
            .active((!page.rows.is_empty()).then_some(page.selected - page.start))
            .items(page.rows.into_iter().enumerate().map(|(i, entry)| {
                let id = (page.start + i).to_string();
                match entry {
                    PickerRow::File { path, preview } => {
                        let (dir, name) = path.rsplit_once(MAIN_SEPARATOR).unwrap_or(("", path));
                        let mut body = row().items_center().gap(8.).child(
                            text(name.to_owned())
                                .font(kit.ty.ui.mono())
                                .color(kit.c.text_base)
                                .truncate()
                                .max_w(width * 0.6),
                        );
                        for detail in [dir, preview].into_iter().filter(|s| !s.is_empty()) {
                            body = body.child(
                                text(detail.to_owned())
                                    .font(kit.ty.ui_compact.mono())
                                    .color(kit.c.text_muted)
                                    .truncate()
                                    .shrink(),
                            );
                        }
                        PopupItem::new(id, path).label_with(body)
                    }
                    PickerRow::Heading { mut parents, title, line } => {
                        let depth = parents.len();
                        parents.push(title);
                        let path = parents.join(" › ");
                        let label = if filtering { path.clone() } else { title.to_owned() };
                        PopupItem::new(id, path.as_str())
                            .label_with(
                                text(label)
                                    .font(kit.ty.ui)
                                    .color(kit.c.text_base)
                                    .pl(if filtering { 0. } else { depth as f32 * 14. })
                                    .truncate(),
                            )
                            .trailing(
                                text(line.to_string())
                                    .font(kit.ty.ui_compact)
                                    .color(kit.c.text_muted),
                            )
                    }
                    PickerRow::Search { .. } => unreachable!("global search uses the sidebar"),
                }
                .height(m.line)
            }))
            .on_choose(|s, id, tx| {
                if s.preedit.is_empty()
                    && s.session.get_mut().active().select_picker_row(id.parse().unwrap())
                {
                    s.key(&KeyEvent { key: Key::Enter, mods: Mods::NONE }, tx);
                }
            });
    } else {
        let (names, selected) = ed.palette_candidates(GuiCommand::NAMES);
        let args = ed.cmd.contains(' ');
        let empty = match ed.cmd.split_once(' ') {
            Some((verb, _))
                if Builtin::lookup(verb).and_then(Builtin::file_command_name).is_some() =>
            {
                "Tab to complete Project-relative path"
            }
            Some(("open" | "open-folder" | "w" | "wq", _)) => "Tab to complete path",
            Some(_) => "Enter to run",
            None if Builtin::parse(&ed.cmd).is_some() => "Enter to run",
            None => "No matching commands",
        };
        if selected.is_none() {
            // Filtering must start at the best match, not the previous scroll anchor.
            list = list.viewport_key(format!("palette-results-{}", ed.cmd));
        }
        list = list
            .active(selected)
            .empty_message(empty)
            .items(names.into_iter().map(|name| {
                let style = if args { kit.ty.ui.mono() } else { kit.ty.ui };
                let mut item = PopupItem::new(name.to_string(), name.to_string())
                    .label_with(
                        text(name.to_string()).font(style).color(kit.c.text_base).truncate(),
                    )
                    .height(m.line);
                if !args && width > 280. {
                    let mut caps = row().gap(4.).items_center();
                    let bindings = command_bindings(&name, |_| true);
                    for key in bindings.keys.iter().take(if width < 420. { 1 } else { 3 }) {
                        caps = caps.child(Keybind::new(&[key]).keep_case().build(kit));
                    }
                    if let Some(condition) = bindings.condition {
                        caps = caps
                            .child(text(condition).font(kit.ty.ui_compact).color(kit.c.text_muted));
                    }
                    item = item.trailing(caps);
                }
                item
            }))
            .on_choose(|s, name, tx| {
                if s.preedit.is_empty() {
                    s.session.get_mut().active().choose_completion(name);
                    s.changed(tx);
                }
            });
    }
    list.build(kit, layer);
}
