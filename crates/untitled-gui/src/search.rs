use std::{
    thread::{sleep, spawn},
    time::Duration,
};

use rune::{El, Key, KeyEvent, Mods, TextHighlight, Tx, col, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Kit, SidebarHeader, TextInput,
    glyphs::{CLOSE, EYE},
};
use unicode_width::UnicodeWidthStr;
use untitled_core::editor::{Editor, PickerRow};
use untitled_presentation::{search_filter, search_status};

use crate::{
    Workspace,
    palette::prompt_edit,
    view::{Metrics, wheel_steps},
};

impl Workspace {
    pub(super) fn schedule_search_poll(&mut self) {
        if self.searching || !self.session.get_mut().project_search_running() {
            return;
        }
        self.searching = true;
        let handle = self.handle.clone();
        spawn(move || {
            sleep(Duration::from_millis(25));
            handle.update(|s, tx| {
                s.searching = false;
                s.session.get_mut().poll_project_search();
                s.changed(tx);
            });
        });
    }
}

fn dispatch(s: &mut Workspace, key: Key, mods: Mods, tx: &mut Tx) {
    if !s.composing() && !s.session.get_mut().active().has_japanese_preedit() {
        s.focus_editor(tx);
        s.key(&KeyEvent { key, mods }, tx);
    }
}

pub(super) struct SearchPanel {
    pub panel: El,
    pub selected: usize,
    pub matched: String,
}

pub(super) fn panel(
    ed: &mut Editor,
    preedit: &str,
    width: f32,
    height: f32,
    m: Metrics,
    kit: &Kit,
) -> SearchPanel {
    let action = |icon, label: &'static str, key: Key, mods| {
        m.panel_button(kit, icon)
            .label(label)
            .help(label)
            .on_press(move |s: &mut Workspace, tx: &mut Tx| dispatch(s, key.clone(), mods, tx))
            .build(kit)
    };
    let ctrl = Mods { ctrl: true, ..Mods::NONE };
    let header = SidebarHeader::new("Search")
        .action(
            row()
                .child(action(
                    &EYE,
                    "Toggle preview (p in results, Ctrl+T)",
                    Key::Command('t'),
                    ctrl,
                ))
                .child(action(&CLOSE, "Close search (Esc)", Key::Escape, Mods::NONE)),
        )
        .build(kit)
        .h(m.line)
        .pt(0.)
        .radius(0.)
        .fill(kit.c.layer_02);
    let (edit, caret) = prompt_edit(ed, preedit, width, kit, m.theme);
    let mut field = TextInput::new(&edit)
        .plain()
        .width(Some(width))
        .height(m.line + 8.)
        .build(kit)
        .key("search-input")
        .on_press(|s: &mut Workspace, tx: &mut Tx| {
            s.session.get_mut().active().focus_search_input();
            s.changed(tx);
        });
    if !ed.search_results_focused() {
        field = field.child(caret.absolute(8., (m.line + 8. - kit.ty.ui_compact.line_px()) / 2.));
    }
    let filter = Button::new(search_filter(ed))
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(|s: &mut Workspace, tx: &mut Tx| dispatch(s, Key::Tab, Mods::NONE, tx))
        .build(kit)
        .key("search-filter")
        .help("Change source (Tab / Shift+Tab)");
    let mut status = search_status(ed);
    if ed.search_results_focused() {
        status.push_str(" · q Ed · y/Y links");
    }
    let mut panel = col()
        .key("global-search")
        .clip_soft(0.)
        .child(header)
        .child(field)
        .child(
            row().h(28.).items_center().px(4.).gap(4.).child(filter).child(
                text(status.clone())
                    .help(format!("{status}\ny Copy Link · Y Copy Permalink · q Quote in Ed"))
                    .font(kit.ty.ui_compact)
                    .color(kit.c.text_muted)
                    .truncate()
                    .shrink(),
            ),
        );
    let mut matched = ed.cmd.clone();
    // Reserve the whole picker page so late rows cannot move a pointer target.
    let available = (height - 2. * m.line - 36.) / ed.rows.clamp(1, 8) as f32;
    let compact = available < 42.;
    let line = available.clamp(16., if compact { 32. } else { 52. });
    let Some(page) = ed.picker_page() else { return SearchPanel { panel, selected: 0, matched } };
    let selected = page.selected;
    let count = page.count;
    panel = panel.on_wheel(move |s: &mut Workspace, w, tx| {
        if s.composing() || w.mods.ctrl || w.dy == 0. || count == 0 {
            return false;
        }
        let steps = -wheel_steps(&mut s.search_wheel, &w, line, true);
        let index = selected.saturating_add_signed(steps).min(count - 1);
        if index != selected && s.session.get_mut().active().select_picker_row(index) {
            s.changed(tx);
        }
        true
    });
    for (offset, hit) in page.rows.into_iter().enumerate() {
        let PickerRow::Search { path, chat, line: number, snippet, highlight, .. } = hit else {
            continue;
        };
        let index = page.start + offset;
        let location =
            if chat { path.display().to_string() } else { format!("{}:{number}", path.display()) };
        let mut item = if compact { row().items_center().gap(4.) } else { col().py(3.) };
        if index == selected {
            // Smart-case search can match a different spelling than the input.
            if !highlight.is_empty() && highlight.len() == matched.len() {
                snippet[highlight.clone()].clone_into(&mut matched);
            }
            item = item.fill(kit.c.layer_02);
        }
        let mut label = text(location.clone())
            .font(kit.ty.ui_compact)
            .color(if index == selected { kit.c.text_accent } else { kit.c.text_muted })
            .truncate();
        if compact {
            label = label.max_w(width * 0.42);
        }
        // Keep some room for the match even when the excerpt starts mid-sentence.
        let before = &snippet[..highlight.start];
        let cells = ((width - 16.) * (if compact { 0.55 } else { 1. }) / m.cell) as usize;
        let start = if snippet[..highlight.end].width() + 2 > cells {
            before.char_indices().rev().nth(cells / 4).map_or(0, |(i, _)| i)
        } else {
            0
        };
        let (excerpt, highlight) = if start > 0 {
            let shift = |n| n - start + '…'.len_utf8();
            (format!("…{}", &snippet[start..]), shift(highlight.start)..shift(highlight.end))
        } else {
            (snippet.to_owned(), highlight)
        };
        let body = text(excerpt)
            .font(kit.ty.ui)
            .color(kit.c.text_base)
            .text_highlight(TextHighlight::new(highlight, kit.c.border_focus.alpha(0.35)))
            .shrink()
            .truncate();
        panel = panel.child(
            item.key(format!("search-hit-{index}"))
                .help(format!("{location}\n{snippet}\np Preview · y Copy Link · Y Copy Permalink · q Quote in Ed"))
                .size(width, line)
                .px(8.)
                .hover_fill(kit.c.layer_02)
                .child(label)
                .child(body)
                .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                    if !s.composing() && s.session.get_mut().active().select_picker_row(index) {
                        s.focus_editor(tx);
                        s.changed(tx);
                    }
                })
                .on_double_press(|s: &mut Workspace, tx: &mut Tx| {
                    dispatch(s, Key::Enter, Mods::NONE, tx);
                }),
        );
    }
    SearchPanel { panel, selected, matched }
}
