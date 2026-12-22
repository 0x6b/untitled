use std::fmt::Write as _;

use rune::{Color, El, Icon, Tx, col, icon, text};
use rune_kit::{
    Kit, SidebarHeader, Tree, TreeItem, TreeStyle,
    glyphs::{EYE, STAR_FILLED},
    shell::{Sidebar, SplitPane},
};

use super::{History, Preview, Version, stats::Counts};
use crate::{
    K, Menu, Mods, Panel, SidebarFocus, Workspace,
    review::change_colors,
    sidebar::FilePreview,
    view::{Metrics, solid_background},
};

static FILTER: Icon = Icon {
    name: "filter-history",
    view: 16.,
    body: r#"<path d="M1 3H15M3.5 8H12.5M6 13H10" stroke="currentColor" stroke-linecap="round" stroke-width="1.5"/>"#,
};

static COMMIT: Icon = Icon {
    name: "commit",
    view: 16.,
    body: r#"<path d="M1 8h3.5M11.5 8H15" stroke="currentColor" stroke-width="1.5"/><circle cx="8" cy="8" r="3.5" stroke="currentColor" stroke-width="1.5" fill="none"/>"#,
};

impl History {
    pub(crate) fn panel(&self, state: &Workspace, upper: Option<El>, m: Metrics, kit: &Kit) -> El {
        let kit = &m.panel_kit(kit);
        let eye = m
            .panel_button(kit, &EYE)
            .label("Preview (p)")
            .help("Preview (p) · Compare with Parent (d) or Current (Shift+D)")
            .pressed(self.preview.is_some())
            .on_press(|s: &mut Workspace, tx: &mut Tx| {
                if s.composing() {
                    return;
                }
                s.focus_history(tx);
                s.history_key(K::Char('p'), Mods::NONE, tx);
                s.changed(tx);
            })
            .build(kit);
        let header = SidebarHeader::new(if self.filtered { "History · File" } else { "History" });
        let mut actions = rune::row().items_center();
        if self.document.is_some() {
            let filter = m
                .panel_button(kit, &FILTER)
                .label("Filter by current file (f)")
                .help(if self.filtered {
                    "Show project history (f)"
                } else {
                    "Show current file only (f)"
                })
                .pressed(self.filtered)
                .on_press(|s: &mut Workspace, tx: &mut Tx| {
                    if s.composing() {
                        return;
                    }
                    s.focus_history(tx);
                    s.history_key(K::Char('f'), Mods::NONE, tx);
                    s.changed(tx);
                })
                .build(kit);
            actions = actions.child(filter);
        }
        let header = m.panel_header(kit, Panel::History, header.action(actions.child(eye)));
        let mut style =
            TreeStyle::from_kit(kit).label(m.compact().mono(), kit.c.text_base, kit.c.text_base);
        style.row_height = m.line;
        style.selected = Color::TRANSPARENT;
        let size = kit.text_size(16.);
        let ink = kit.c.icon_muted;
        let (removed, added) = change_colors(kit);
        let font = m.compact().mono();
        let highlight = Color::srgb(m.theme["ui.cursorline"].bg.unwrap());
        let border = kit.c.border_focus;
        let pinned = self.pinned.clone();
        let excerpts = self.stats.excerpts.clone();
        let tree = Tree::new(
            |s: &Workspace| &s.history.tree,
            |s: &mut Workspace| &mut s.history.tree,
            |node| &node.label,
        )
        .name("History")
        .style(style)
        .scroll_bar(true)
        .row(move |entry, info| {
            let mut label = entry.row_label();
            if entry.commit.is_none()
                && let Some(text) = excerpts.borrow().get(info.id)
            {
                label.push(' ');
                label.push_str(text);
            }
            let mut item = TreeItem::new(label);
            if info.depth > 0 {
                // Keep the icon slot on history rows, but not on day headings or Current.
                let color = if entry.commit.is_some() { ink } else { Color::TRANSPARENT };
                item = item.icon(&COMMIT).icon_color(color);
            }
            if pinned.as_deref() == Some(info.id) {
                item.trailing(icon(&STAR_FILLED, size).color(ink))
            } else {
                item
            }
        })
        .row_el(move |s, entry, info, mut row| {
            row = row.radius(0.);
            if info.id == "current" {
                row = solid_background(row, highlight).hover(highlight);
            }
            if info.selected && s.sidebar_focus == Some(SidebarFocus::History) {
                row = row.border(1., border);
            }
            let Some(version) = &entry.version else { return row.help(entry.label.clone()) };
            let commit = s.history.commit(entry);
            let id = info.id.to_owned();
            let mut help = entry.label.clone();
            if let Version::Local(revision) = version {
                if commit.is_none()
                    && let Some(text) = s.history.stats.excerpts.borrow().get(&id)
                {
                    help.push(' ');
                    help.push_str(text);
                }
                let _ = write!(help, "\nr{revision} · Parent r{}", entry.parent);
            }
            if let Some(v) = commit {
                let _ = write!(help, "\n{} · Copy commit hash (y)", v.label);
            }
            if !matches!(version, Version::Current) {
                let source = commit.map(|v| Version::Commit(v.clone()));
                let counts = s.history.stats.get(
                    &id,
                    &entry.file,
                    source.as_ref().unwrap_or(version),
                    entry.parent,
                );
                let stat = |value: String, color| text(value).font(font).color(color);
                row = match counts {
                    Counts::Ready(a, d) => row
                        .child(stat(format!("+{a}"), added))
                        .child(stat(format!("−{d}"), removed)),
                    Counts::Pending => row.child(stat("…".into(), ink)),
                    Counts::Unavailable => row.child(stat("—".into(), ink)),
                };
            }
            row.help(help)
                .on_secondary_press(move |s: &mut Workspace, point, tx| {
                    if s.composing() {
                        return;
                    }
                    s.focus_history(tx);
                    s.history.tree.select(&id);
                    s.history_content(false);
                    s.editor_menu = Some(Menu::History(
                        point,
                        s.history.pinned.as_ref() == Some(&id),
                        s.history.commit_hash(&id).map(str::to_owned),
                    ));
                    s.changed(tx);
                })
        })
        .on_select(|s, id, tx| {
            if s.composing() {
                return;
            }
            s.focus_history(tx);
            if s.history.tree.is_branch(id) {
                // Rune already toggled this branch on pointer press.
                s.history.populate_group(id);
                s.history.compact_times();
                s.history_content(false);
            } else if s.history.preview.is_none() || id == "more" {
                s.activate_history(tx);
            } else {
                s.history_content(false);
            }
            s.changed(tx);
        })
        .build(state, kit)
        .grow(1.)
        .min_h(0.);
        let mut panel = col().key("history-panel").clip_soft(0.).child(tree);
        let note = |msg: String| {
            text(msg.clone())
                .font(kit.ty.ui)
                .color(kit.c.text_muted)
                .pl(8.)
                .truncate()
                .help(msg)
        };
        if self.tree.visible_len() == 0 && !self.scanning {
            panel = panel.child(note("No history".into()));
        }
        if self.scanning && self.next.is_none() {
            panel = panel.child(note("Loading history…".into()));
        }
        for err in [&self.local_error, &self.vcs_error].into_iter().flatten() {
            panel = panel.child(note(err.clone()));
        }
        let panel = Sidebar::new()
            .inset(0.)
            .header_padding(0., 0.)
            .header(header)
            .body(panel)
            .build(kit);
        let Some(upper) = upper else { return panel };
        SplitPane::vertical(self.split.unwrap_or(0.55), upper, panel)
            .key("history-split")
            .handle_key("history-resize")
            .label("Resize history")
            .min_sizes(m.line * 2., m.line * 2.)
            .on_change_tx(|s: &mut Workspace, ratio, tx| {
                s.history.split = Some(ratio);
                tx.instant();
            })
            .build(kit)
    }

    pub(crate) fn overlay(&self, width: f32, height: f32, m: Metrics, kit: &Kit) -> Option<El> {
        let mode = self.preview?;
        let id = self.tree.cursor()?;
        let selected = self.tree.get(id)?;
        selected.version.as_ref()?;
        let close = |s: &mut Workspace| s.history.close_preview();
        let key = format!("history-preview-{id}");
        let mut body = col().w_full();
        let title = match mode {
            Preview::Text => format!("Snapshot · {}", selected.label),
            Preview::Parent => {
                let base = self.base(selected).map_or(
                    if self.tree.is_branch(id) { "Session start" } else { "Parent" },
                    |e| &e.label,
                );
                format!("{base} → {}", selected.label)
            }
            Preview::Current => format!("{} → Current", selected.label),
        };
        match &self.content {
            None => body = body.child(text("Loading…").font(kit.ty.ui).color(kit.c.text_muted)),
            Some(Err(e)) => {
                body = body.child(text(e.clone()).font(kit.ty.ui).color(kit.c.text_base).wrap());
            }
            Some(Ok(value)) if mode == Preview::Text => {
                let mut preview = FilePreview::new(selected.file.path.clone(), value);
                preview.title = Some(title);
                return Some(FilePreview::overlay(
                    Some(&preview),
                    key,
                    width,
                    height,
                    m,
                    kit,
                    close,
                ));
            }
            Some(Ok(value)) => {
                let (removed, added) = change_colors(kit);
                for line in value.lines() {
                    let ink = match line.as_bytes().first() {
                        Some(b'-') => removed,
                        Some(b'+') => added,
                        _ => kit.c.text_muted,
                    };
                    body =
                        body.child(text(line.to_owned()).font(m.mono()).color(ink).w_full().wrap());
                }
            }
        }
        Some(FilePreview::frame(title, body, key, (width, height), m, kit, close))
    }
}
