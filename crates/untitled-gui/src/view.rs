use std::{f32::consts::FRAC_PI_4, ops::Range};

use rune::{
    Cx, El, Family, Icon, SurfaceFit, TextStyle, Tx, WheelEvent, col, color::Color, el, icon, row,
    text,
};
use rune_kit::{
    Button, ControlSize, Dialog, IconButton, IconButtonMetrics, IconButtonVariant, KeybindMetrics,
    Kit, MenuItem, Placement, Popover, SidebarHeader, Toast, ToastRegion,
    popover::fit_scroll,
    shell::{
        SplitPane, SplitView, TabItem, TabItemStatus, TabOrientation, TabOverflow::Scroll, TabStrip,
        WindowTitlebar,
    },
};
use unicode_width::UnicodeWidthStr;
use untitled_app::{
    editor::{Editor, Pending, session::LastTab},
    theme::{Appearance, Theme},
};
use untitled_presentation::{RemoteStatus, tab_title};

#[cfg(target_os = "macos")]
use crate::macos_ime::CAPTURE_JIS;
use crate::{
    Panel, Session, SidebarFocus, Workspace,
    chat::search_preview,
    context::Menu,
    font::{MONO, SANS},
    icons::{
        ALERT_CIRCLE, CHEVRON_DOWN, CHEVRON_RIGHT, CLOCK, CLOSE, CLOUD_UPLOAD, EYE, FOLDER,
        NETWORK, NETWORK_CONNECTED, NETWORK_OFF, OUTLINE, PLUS, QUESTION_CIRCLE, SPARKLE, TERMINAL,
    },
    inline_images::paste_png,
    palette::build,
    pane::candidates,
    search::panel,
    sidebar::FilePreview,
};

const DIVIDER: f32 = 1.;
static APP_ICON: Icon = Icon::svg("untitled", include_str!("../../../assets/icon/untitled.svg"));
pub const PANEL_BUTTONS: f32 = 156.;
pub const TITLE_HEIGHT: f32 = if cfg!(target_os = "macos") { 34. } else { 28. };

const MIN_ZOOM: i8 = -5;
const MAX_ZOOM: i8 = 14;

// Keep panels and highlights on the same paint path at every size. Rune can
// promote plain fills to its opaque rectangle pipeline as their bounds change.
pub(super) fn solid_background(element: El, color: Color) -> El {
    element.gradient(color, color)
}

impl Workspace {
    pub(super) fn zoom(&mut self, steps: isize) {
        let zoom = &mut self.session.get_mut().zoom_steps;
        *zoom = isize::from(*zoom)
            .saturating_add(steps)
            .clamp(isize::from(MIN_ZOOM), isize::from(MAX_ZOOM)) as i8;
    }
}

// The editor paints individual cells; Ed paints whole runs up to the next clause boundary.
pub fn preedit_run(clause: Option<&Range<usize>>, at: usize) -> (&'static str, Option<usize>) {
    match clause {
        Some(r) if at < r.start => ("ui.menu", Some(r.start)),
        Some(r) if at >= r.end => ("ui.menu", None),
        _ => ("ui.menu.selected", clause.map(|r| r.end)),
    }
}

pub fn caret_color(theme: &Theme, japanese: bool) -> Color {
    Color::srgb(
        theme[if japanese { "ui.menu.selected" } else { "ui.cursor.primary" }]
            .bg
            .unwrap(),
    )
}

pub fn wheel_steps(remainder: &mut f32, event: &WheelEvent, line: f32, rows: bool) -> isize {
    *remainder += if event.precise {
        event.dy / line
    } else if rows {
        event.ticks.map_or(event.dy / line, |ticks| ticks * 3.)
    } else {
        event.dy.signum()
    };
    let steps = *remainder as isize;
    *remainder -= steps as f32;
    steps
}

#[derive(Clone, Copy)]
pub struct Metrics {
    pub font: f32,
    pub cell: f32,
    pub line: f32,
    pub theme: &'static Theme,
    pub status_width: f32,
}

impl Panel {
    fn icon(self) -> &'static Icon {
        match self {
            Self::Files => &FOLDER,
            Self::Outline => &OUTLINE,
            Self::History => &CLOCK,
            Self::Preview => &EYE,
            Self::Terminal => &TERMINAL,
            Self::Ed => &SPARKLE,
        }
    }
}

impl Metrics {
    pub fn status_color(self) -> Color {
        Color::srgb(self.theme["ui.statusline.details"].fg.unwrap())
    }

    pub fn mono(self) -> TextStyle {
        TextStyle::new(self.font, 400.).mono()
    }
    pub fn ui(self) -> TextStyle {
        TextStyle::new(self.compact().font, 400.).lh(self.font * 1.25)
    }
    pub fn grid_font(self, face: TextStyle) -> TextStyle {
        // Rune doubles the tracked monospace advance for wide glyphs.
        // Warpnine Mono's natural advance is 0.6 em, our grid uses 9/16 em.
        face.tracking(self.cell - self.font * 0.6)
            .features("'liga' 0, 'kern' 0")
    }
    pub fn compact(self) -> Self {
        Self {
            font: self.font * 0.875,
            cell: self.cell * 0.875,
            ..self
        }
    }
    pub fn overflow_message(self, ed: &Editor) -> bool {
        ed.mode().is_editing()
            && ed.pending() == Pending::None
            && !ed.has_japanese_preedit()
            && !ed.msg.is_empty()
            && (ed.msg.contains('\n')
                || (ed.msg.width() + 18) as f32 * self.cell > self.status_width)
    }
    fn tabs(self, session: &Session, state: &Workspace, cx: &mut Cx<Workspace>, kit: &Kit) -> El {
        // Rune measures tabs before decoration. Reserve space at the default mono
        // size, then restyle only the resting and hovered titles, not the avatar.
        fn style_tab(el: &mut El, mark: &mut Option<El>) {
            if el.key_ref() == Some("status-mark") {
                el.children.clear();
                el.children.extend(mark.take());
                return;
            }
            if matches!(el.key_ref(), Some("label" | "label-rest"))
                && let Some(text) = &mut el.text
            {
                let style = TextStyle { size: 11., ..text.style }.family(Family::Named(SANS));
                text.set_style(style);
            }
            for child in &mut el.children {
                style_tab(child, mark);
            }
        }

        let plus = IconButton::new(&PLUS)
            .label("New tab")
            .variant(IconButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(|s: &mut Workspace, tx: &mut Tx| {
                s.focus_editor(tx);
                s.session.get_mut().new_scratch();
                s.changed(tx);
            })
            .build(kit)
            .key("new");
        let items = state.tab_order.displayed(session).into_iter().map(|i| {
            let ed = &session.tabs[i];
            let mut title = tab_title(&ed.title(), ed.buffer.is_dirty(), ed.disk_conflict, None);
            let status = session.remote_status(ed).map(|status| match status {
                RemoteStatus::Offline => (&NETWORK_OFF, "Project offline"),
                RemoteStatus::Saving => (&CLOUD_UPLOAD, "Saving to remote project"),
                RemoteStatus::Unconfirmed => (&QUESTION_CIRCLE, "Waiting for save confirmation"),
                RemoteStatus::NeedsCheck => (&ALERT_CIRCLE, "Remote save needs attention"),
            });
            let avatar = if ed.ghosttext_source.is_some() && !ed.ghosttext_connected {
                title.drain(..title.len() - title.trim_start_matches('👻').len());
                el().size(16., 16.)
                    .child(text("👻").font(self.mono()).dim(0.5))
                    .child(
                        el().size(17., 1.5)
                            .absolute(0., 7.)
                            .fill(Color::srgb(self.theme["ui.text"].fg.unwrap()))
                            .rotate(-FRAC_PI_4),
                    )
            } else if let Some(icon) = state.ghosttext.favicon(ed) {
                title.drain(..title.len() - title.trim_start_matches('👻').len());
                el().size(16., 16.).pixels_fit(icon.pixels(), SurfaceFit::Fit)
            } else {
                el()
            };
            let has_avatar = ed.ghosttext_source.is_some();
            let mut tab = TabItem::new(i.to_string(), title).avatar(avatar);
            let mut mark = status.map(|(glyph, _)| {
                icon(glyph, IconButtonMetrics::kit(kit).mini.icon).color(self.status_color())
            });
            if let Some((_, label)) = status {
                // Let Rune swap the mark for the close button on hover.
                tab = tab
                    .status(Some(TabItemStatus::Attention))
                    .help_detail(label)
                    .description(label);
            }
            tab.decorate(move |mut slot, _| {
                // Rune reserves an avatar slot even for text-only tabs.
                slot.children.retain(|child| child.key_ref() != Some("separator"));
                style_tab(&mut slot, &mut mark);
                if !has_avatar
                    && let Some(pill) =
                        slot.children.iter_mut().find(|child| child.key_ref() == Some("pill"))
                {
                    pill.children.retain(|child| child.key_ref() != Some("avatar"));
                }
                slot.on_secondary_press(move |s: &mut Workspace, point, tx| {
                    s.editor_menu = Some(Menu::Tab(point, i));
                    s.changed(tx);
                })
            })
        });
        let active = session.panes.active().to_string();
        let mut tab_kit = kit.clone();
        tab_kit.ty.ui_compact = kit.ty.ui_compact.family(Family::Named(MONO));
        let tabs = TabStrip::new("tabs", TabOrientation::Horizontal)
            .tabs(items)
            .active(Some(&active))
            .overflow(Scroll { fade_width: 12. })
            .viewport_width(cx.layout_size("tabs").map(|size| size[0]))
            .row_height(TITLE_HEIGHT)
            .gap(0.)
            .tab_radius(0.)
            .close_icon(&CLOSE)
            .trailing_action(plus)
            .select_on_drag_start(false)
            .drag_state(&state.tab_drag, |s: &mut Workspace| &mut s.tab_drag)
            .on_select(|s: &mut Workspace, id, tx| {
                s.focus_editor(tx);
                s.session.get_mut().panes.select(id.parse().unwrap());
                s.changed(tx);
            })
            .on_close(|s: &mut Workspace, id, tx| {
                s.close(id.parse().unwrap(), LastTab::NewScratch, tx);
                s.changed(tx);
            })
            .on_reorder(|s: &mut Workspace, r, tx| {
                s.tab_order.reorder(s.session.get_mut(), r.from, r.to);
                s.changed(tx);
            })
            .build(&tab_kit)
            .on_wheel(move |s: &mut Workspace, w, tx| {
                let n = s.session.get_mut().tabs.len();
                if n < 2 || w.mods.ctrl || w.dy == 0. {
                    return false;
                }
                let steps = wheel_steps(&mut s.tab_scroll, &w, self.line, false);
                if steps == 0 {
                    return true;
                }
                let session = s.session.get_mut();
                let i = s.tab_order.wheel_target(session, steps);
                session.panes.select(i);
                s.focus_editor(tx);
                s.changed(tx);
                true
            });
        WindowTitlebar::from_insets(cx.chrome_insets())
            .height(TITLE_HEIGHT)
            .leading_padding(8.)
            .leading(icon(&APP_ICON, 16.))
            .gap(8.)
            .trailing_padding(8.)
            .tabs(tabs)
            .build(kit)
    }

    pub fn panel_kit(self, kit: &Kit) -> Kit {
        let mut kit = kit.with_text_scale(self.font / 16.);
        kit.ty.ui = self.ui();
        kit.ty.ui_compact = kit.ty.text_xsmall;
        kit.ty.small = kit.ty.text_xsmall_medium;
        kit
    }

    pub fn flat_header(self, kit: &Kit, header: SidebarHeader, background: Color) -> El {
        solid_background(header.build(kit).h(self.line).pt(0.).radius(0.), background)
    }

    pub fn panel_header(self, kit: &Kit, panel: Panel, header: SidebarHeader) -> El {
        let size = kit.text_size(12.);
        self.flat_header(kit, header, kit.c.layer_02)
            .pl(8. + size + 4.)
            .child(
                icon(panel.icon(), size)
                    .color(kit.c.text_muted)
                    .a11y_hidden()
                    .absolute(8., (self.line - size) / 2.),
            )
    }

    pub fn panel_button(self, kit: &Kit, icon: &'static Icon) -> IconButton {
        IconButton::new(icon)
            .control_size(ControlSize::Mini)
            .side(self.line.min(kit.text_size(20.)))
            .variant(IconButtonVariant::Ghost)
    }

    fn network_selector(
        self,
        session: &Session,
        state: &Workspace,
        kit: &Kit,
        window: f32,
        layer: &mut Vec<El>,
    ) -> El {
        use untitled_network::Connection;
        let open = state.panels.network_menu;
        let connection = state.network.connection();
        let (glyph, label) = match connection {
            Connection::Off => (&NETWORK_OFF, "Network off: log in"),
            Connection::Connecting => (&CLOCK, "Network: connecting"),
            Connection::LookingForPeers => (&NETWORK, "Network: looking for editors"),
            Connection::Connected => (&NETWORK_CONNECTED, "Network: connected"),
        };
        let mut button_kit = kit.clone();
        button_kit.c.text_base = self.status_color();
        let trigger = self
            .panel_button(&button_kit, glyph)
            .label(label)
            .help(label)
            .pressed(open)
            .on_press(|s: &mut Workspace, _: &mut Tx| {
                s.panels.network_menu = !s.panels.network_menu;
            })
            .build(&button_kit);
        let mut popup = Popover::new("network-selector")
            .trigger(trigger)
            .open(open)
            .label("Network")
            .placement(Placement::TopEnd)
            .focus_return_key("workspace")
            .close_on_escape(true)
            .padding(12.)
            .on_close_tx(|s: &mut Workspace, tx| {
                s.panels.network_menu = false;
                tx.focus("workspace", false);
            });
        if open {
            let kit = &self.panel_kit(kit);
            popup = popup.width((window - 24.).clamp(1., kit.text_size(360.)));
            let mut rows = col().gap(8.);
            for (label, detail, action) in session.network_rows(&state.network) {
                let mut line = row()
                    .gap(12.)
                    .child(
                        text(label)
                            .font(kit.ty.ui)
                            .color(kit.c.text_base)
                            .w(kit.text_size(88.))
                            .wrap(),
                    )
                    .child(
                        text(detail)
                            .font(kit.ty.ui_compact)
                            .color(kit.c.text_muted)
                            .grow(1.)
                            .wrap(),
                    );
                if let Some(action) = action {
                    line = line.child(
                        Button::new(action.label())
                            .control_size(ControlSize::Small)
                            .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                                if s.session.get_mut().network_action(&action) {
                                    s.panels.network_menu = false;
                                    tx.focus("workspace", false);
                                }
                                s.changed(tx);
                            })
                            .build(kit),
                    );
                }
                rows = rows.child(line);
            }
            let mut actions = row().gap(8.);
            if connection == Connection::Off {
                rows = rows.child(text(format!("Share {} with your other editors.", Session::SHARING_SCOPE)).font(kit.ty.small).color(kit.c.text_muted).wrap());
                actions = actions.child(
                    Button::new("Log in")
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut Workspace, tx: &mut Tx| {
                            s.session.get_mut().confirm_network_login(&mut s.network, &s.file);
                            s.changed(tx);
                        })
                        .build(kit)
                        .key("network-login"),
                );
            }
            if connection != Connection::Off || session.network_enabled() {
                actions = actions.child(
                    Button::new("Log out")
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut Workspace, tx: &mut Tx| {
                            s.session.get_mut().logout_network(&mut s.network, &s.file);
                            s.panels.network_menu = false;
                            tx.focus("workspace", false);
                            s.changed(tx);
                        })
                        .build(kit)
                        .key("network-logout"),
                );
            }
            popup = popup.child(fit_scroll(rows.child(actions)));
        }
        popup.build(kit, layer)
    }

    fn workspace_selector(
        self,
        session: &Session,
        open: bool,
        name: String,
        width: f32,
        kit: &Kit,
        layer: &mut Vec<El>,
    ) -> El {
        let help = session.project_root().map_or_else(
            || format!("Workspace: {name}"),
            |root| format!("Workspace: {}", root.display()),
        );
        let trigger = row()
            .size(width, self.line)
            .items_center()
            .px(6.)
            .hover_fill(kit.c.layer_02)
            .help(help)
            .child(
                text(name)
                    .font(self.compact().ui())
                    .color(self.status_color())
                    .shrink()
                    .truncate_fade(),
            )
            .on_press(|s: &mut Workspace| {
                s.panels.workspace_menu = !s.panels.workspace_menu;
            });
        let mut menu = rune_kit::Menu::new("workspace-switcher")
            .standard()
            .label("Workspace")
            .trigger(trigger)
            .open(open)
            .placement(Placement::TopEnd)
            .focus_return("workspace")
            .on_close(|s: &mut Workspace| s.panels.workspace_menu = false);
        if open {
            let item = |label: String, action: WorkspaceAction| {
                MenuItem::new(label).on_select_tx(move |s: &mut Workspace, tx| {
                    s.panels.workspace_menu = false;
                    s.focus_editor(tx);
                    let session = s.session.get_mut();
                    let result = match action {
                        WorkspaceAction::Select(index) => session.select_workspace(index),
                        WorkspaceAction::Open => {
                            session.active().reading = false;
                            session.prompt_open_folder();
                            Ok(())
                        }
                        WorkspaceAction::Close => return s.close_project(false, tx),
                    };
                    if let Err(err) = result {
                        session.active().msg = err.to_string();
                    }
                    s.changed(tx);
                })
            };
            let active = session.active_workspace_index();
            for (i, (label, detail)) in session.workspace_choices().into_iter().enumerate() {
                let mut choice = item(label, WorkspaceAction::Select(i))
                    .key(format!("workspace-{i}"))
                    .radio(i == active);
                if !detail.is_empty() {
                    choice = choice.description(&detail).help(detail);
                }
                menu = menu.item(choice);
            }
            menu = menu
                .separator()
                .item(item("Open Folder…".into(), WorkspaceAction::Open).key("open-folder"));
            if session.in_project() {
                menu = menu
                    .item(item("Close Folder".into(), WorkspaceAction::Close).key("close-folder"));
            }
            let mut menu_kit = self.panel_kit(kit);
            menu_kit.ty.text_small_medium = menu_kit.ty.ui;
            menu_kit.c.text_strong = kit.c.text_base;
            menu_kit.c.text_weak = kit.c.text_muted;
            return menu
                .min_width(menu_kit.text_size(200.))
                .max_width(menu_kit.text_size(440.))
                .build(&menu_kit, layer);
        }
        menu.build(kit, layer)
    }

    fn panel_buttons(
        self,
        state: &Workspace,
        kit: &Kit,
        network: El,
        preview: bool,
        files: bool,
        project: bool,
    ) -> El {
        let mut kit = kit.clone();
        kit.c.text_base = self.status_color();
        let mut bar = row().key("panel-buttons").gap(2.).items_center().child(network);
        for (key, label, panel) in [
            ("files", "Explorer", Panel::Files),
            ("toggle-outline", "Outline", Panel::Outline),
            ("toggle-history", "History (Ctrl+Shift+H)", Panel::History),
            ("native-preview", "Preview", Panel::Preview),
            ("toggle-terminal", "Terminal", Panel::Terminal),
            ("ed", "Ed", Panel::Ed),
        ] {
            if panel == Panel::History && !project {
                continue;
            }
            bar = bar.child(
                self.panel_button(&kit, panel.icon())
                    .label(label)
                    .help(label)
                    .pressed(match panel {
                        Panel::Preview => preview,
                        Panel::Files => files,
                        Panel::Outline => state.panels.outline,
                        Panel::History => state.panels.history,
                        Panel::Terminal => state.terminal.borrow().visible(),
                        Panel::Ed => state.panels.ed,
                    })
                    .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                        s.toggle(panel, tx);
                        s.changed(tx);
                    })
                    .build(&kit)
                    .key(key),
            );
        }
        bar
    }
}

#[derive(Clone, Copy)]
enum WorkspaceAction {
    Select(usize),
    Open,
    Close,
}

pub fn view(s: &Workspace, cx: &mut Cx<Workspace>) -> El {
    let mut session = s.session.borrow_mut();
    #[cfg(target_os = "macos")]
    CAPTURE_JIS.set(
        !session.tabs.is_empty()
            && !s.terminal.borrow().focused()
            && s.editor_menu.is_none()
            && !s.panels.workspace_menu
            && !s.panels.network_menu
            && s.lightbox.is_none()
            && s.diagram.as_ref().is_none_or(|d| d.label.is_some())
            && session.active().pending() != Pending::Reload,
    );
    if session.tabs.is_empty() && !session.has_explorer() {
        return el();
    }
    let (width, height) = cx.window_size();
    let scale = cx.env().scale;
    let dark = session.appearance == Appearance::Dark
        || session.appearance == Appearance::System && cx.env().system_dark;
    cx.caption_color(if dark { Color::WHITE } else { Color::BLACK });
    let theme = session.appearance.theme(dark);
    let font = 16. + 2. * f32::from(session.zoom_steps.clamp(MIN_ZOOM, MAX_ZOOM));
    let line = (font * (26. / 19.) * scale).round() / scale;
    let cell = font * (9. / 16.);
    let name = session.workspace_name();
    let project = session.in_project();
    let buttons = PANEL_BUTTONS - if project { 0. } else { 22. };
    let mut m = Metrics {
        font,
        line,
        cell,
        theme,
        status_width: width - buttons,
    };
    let selector_cell = m.compact().ui().size * 0.6;
    let selector_width = (name.width() as f32 * selector_cell + 12.).ceil().min(width * 0.25);
    m.status_width = (m.status_width - selector_width).max(0.);
    let mut kit = Kit::neutral(dark);
    // Both bundled mono families use Regular for Rune's Medium styles.
    kit.ty.ui_medium = kit.ty.ui;
    kit.ty.small_medium = kit.ty.small;
    kit.ty.body_medium = kit.ty.body;
    kit.ty.text_small_medium = kit.ty.text_small;
    kit.ty.text_xsmall_medium = kit.ty.text_xsmall;
    kit.glyph.chevron_down = &CHEVRON_DOWN;
    kit.glyph.triangle_right = &CHEVRON_RIGHT;
    kit.glyph.close = &CLOSE;
    kit.metrics.keybind = Some(KeybindMetrics {
        fill: Some(kit.c.layer_02),
        ..KeybindMetrics::kit(&kit)
    });
    if let Some(diagram) = &s.diagram {
        return diagram.view(&kit, m, width, height, cx.chrome_insets());
    }
    let tabs = m.tabs(&session, s, cx, &kit);
    let h = (height - TITLE_HEIGHT - line).max(0.);
    let paper = Color::srgb(theme["ui.background"].bg.unwrap());
    let files = s.panels.files && session.has_explorer();
    let outline = s.panels.outline
        && (!s.browser.headings(session.active()).is_empty()
            || matches!(s.sidebar_focus, Some(SidebarFocus::Outline(_))));
    let search = session.active().global_search()
        && !s.chat_focused
        && s.sidebar_focus.is_none()
        && !s.terminal.borrow().focused();
    let history = s.panels.history && project;
    let widths = s
        .panels
        .layout(width, session.display, files || outline || history, search);
    let main = widths.editor;
    let left = widths.files;
    let terminal = s.terminal.borrow().visible();
    let preview = session.active().reading;
    if preview {
        let ed = session.active();
        let reviews = s.reviews.borrow();
        let review = reviews
            .get(ed.buffer.document_id())
            .filter(|r| r.visible && !terminal);
        s.previews.borrow_mut().prepare(ed, review);
    } else {
        s.previews.borrow_mut().editor_position = None;
    }
    let stacked = session.panes.horizontal();
    let available = (h - DIVIDER).max(0.);
    let min_editor = (line * if stacked { 8. } else { 4. }).min(available * 0.55);
    let max_panel = available - min_editor;
    let current = s.panels.terminal_height.get();
    let min_panel = (3. * line).min(max_panel).min(current.unwrap_or(max_panel));
    let panel_h = current
        .or(session.display.terminal_height)
        .unwrap_or(height * 0.4)
        .clamp(min_panel, max_panel);
    s.panels.terminal_height.set(terminal.then_some(panel_h));
    let pane_h = if terminal { available - panel_h } else { h };
    let panes = session.panes;
    s.previews.borrow_mut().sync(&session.tabs);
    let (mut content, status) = if session.tabs.is_empty() || preview {
        let ed = session.active();
        let (body, label) = if preview {
            let label = match s.previews.borrow().prefix {
                Pending::Space => "Space …",
                Pending::Goto => "g …",
                _ => "Preview",
            };
            (s.embedded_preview(ed, &kit, main, m), label.to_owned())
        } else if !project {
            let body = col()
                .size(main, pane_h)
                .items_center()
                .justify_center()
                .gap(10.)
                .child(text("Ed").font(m.ui()).color(kit.c.text_base))
                .child(text("Open guidance, preferences or a skill in Explorer.").font(kit.ty.small).color(kit.c.text_muted))
                .child(text("Saved changes apply to your next request.").font(kit.ty.small).color(kit.c.text_muted))
                .child(Button::new("Manage skills").on_press(|s: &mut Workspace, tx: &mut Tx| s.manage_skills(None, tx)).build(&kit));
            (body, ed.msg.clone())
        } else {
            (el().size(main, pane_h), ed.msg.clone())
        };
        let bar = row()
            .key("status-bar")
            .size(m.status_width, line)
            .items_center()
            .clip_soft(0.)
            .pl(5.)
            .child(
                text(label)
                    .font(if preview { m.ui() } else { m.mono() })
                    .color(m.status_color())
                    .grow(1.),
            );
        (body, Some(bar))
    } else if panes.tabs().len() == 1 {
        s.pane(&mut session, cx, &kit, 0, m, (left, 0., main, pane_h))
    } else {
        let span = ((if stacked { pane_h } else { main }) - DIVIDER).max(0.);
        let min = (if stacked { line * 4. } else { cell * 16. }).min(span / 2.);
        let first = (span * panes.ratio()).clamp(min, span - min);
        let second = span - first;
        let offset = first + DIVIDER;
        let (a, b) = if stacked {
            ((left, 0., main, first), (left, offset, main, second))
        } else {
            ((left, 0., first, pane_h), (left + offset, 0., second, pane_h))
        };
        let (left, bar) = s.pane(&mut session, cx, &kit, 0, m, a);
        let (right, other) = s.pane(&mut session, cx, &kit, 1, m, b);
        let split = if stacked { SplitPane::vertical } else { SplitPane::horizontal };
        let content = split(first / span.max(1.), left, right)
            .key("panes")
            .handle_key("editor-resize")
            .divider_width(DIVIDER)
            .divider_color(Color::srgb(theme["ui.window"].fg.unwrap()))
            .hover_color(kit.c.border_focus)
            .min_sizes(min, min)
            .on_change_tx(|s: &mut Workspace, ratio, tx| {
                s.session.get_mut().panes.resize(ratio);
                tx.instant();
            })
            .on_double_press_tx(|s: &mut Workspace, tx| {
                s.session.get_mut().panes.resize(0.5);
                tx.instant();
            })
            .build(&kit)
            .size(main, pane_h);
        (content, bar.or(other))
    };
    let search_panel = search.then(|| panel(session.active(), left, h, m, &kit));
    let visible = (main * 0.3).round();
    let preview_width = main - visible;
    let overlay = if let Some(results) = &search_panel {
        let ed = session.active();
        let key = format!("search-preview-{}", results.selected);
        let close = |s: &mut Workspace| s.session.get_mut().active().toggle_preview();
        if let Some(body) = search_preview(ed, preview_width - 24., m.font, &kit, &key) {
            let (title, _, _) = ed.search_preview().unwrap();
            Some(FilePreview::frame(
                title.into(),
                body,
                key,
                (preview_width, pane_h),
                m,
                &kit,
                close,
            ))
        } else {
            FilePreview::search(ed, &results.matched).map(|file| {
                FilePreview::overlay(Some(&file), key, preview_width, pane_h, m, &kit, close)
            })
        }
    } else if let Some(reference) = s.chat.reference() {
        Some(FilePreview::overlay(
            Some(reference),
            "ed-reference".into(),
            preview_width,
            pane_h,
            m,
            &kit,
            |s| s.chat.close_reference(),
        ))
    } else if history && left > 0. && s.sidebar_focus == Some(SidebarFocus::History) {
        s.history.overlay(preview_width, pane_h, m, &kit)
    } else if files && left > 0. {
        s.browser.overlay(preview_width, pane_h, m, &kit)
    } else {
        None
    };
    let mut editor = solid_background(row(), paper)
        .key(if preview { "reading" } else { "editor" })
        .size(main, pane_h);
    if let Some(overlay) = overlay {
        // Clip the covered side without moving the document or changing its wrap width.
        let from_left = search || s.chat.reference().is_none();
        let offset = if from_left { preview_width } else { 0. };
        content = el()
            .size(visible, pane_h)
            .clip_soft(0.)
            .child(content.absolute(-offset, 0.));
        let edge = if from_left { preview_width - 1. } else { 0. };
        let overlay =
            overlay.child(el().size(1., pane_h).fill(kit.c.border_muted).absolute(edge, 0.));
        editor = if from_left {
            editor.child(overlay).child(content)
        } else {
            editor.child(content).child(overlay)
        };
    } else {
        editor = editor.child(content);
    }
    if terminal {
        let bottom = s.terminal.borrow_mut().panel(main, panel_h, m, &kit);
        let resize = move |s: &mut Workspace, size, tx: &mut Tx| {
            s.session.get_mut().display.terminal_height = size;
            s.panels.terminal_height.set(size);
            s.changed(tx);
        };
        editor = SplitPane::vertical(pane_h / available.max(1.), editor, bottom)
            .key("terminal-split")
            .handle_key("bottom-resize")
            .label("Resize terminal")
            .divider_width(DIVIDER)
            .min_sizes(min_editor, min_panel)
            .on_change_tx(move |s, ratio, tx| resize(s, Some((1. - ratio) * available), tx))
            .on_double_press_tx(move |s, tx| resize(s, None, tx))
            .build(&kit);
    }
    let body = if left > 0. || widths.ed > 0. {
        // Paint only the docks in the panel color, using the same path as the editor.
        let surface = kit.c.layer_01;
        let mut split = SplitView::new(editor)
            .no_background()
            .titlebar(false)
            .flat_main(true)
            .sidebar_padding(0., 0.)
            .grip_keys("sidebar-resize", "ed-resize");
        if left > 0. {
            let files = if let Some(results) = search_panel {
                results.panel
            } else {
                let upper = (files || outline)
                    .then(|| s.browser.panel(s, &mut session, files, left, m, &kit));
                if history { s.history.panel(s, upper, m, &kit) } else { upper.unwrap() }
            };
            split = split
                .sidebar(
                    &s.panels.left.borrow(),
                    |s: &mut Workspace| s.panels.left.get_mut(),
                    solid_background(files, surface),
                )
                .on_sidebar_width_change_tx(move |s: &mut Workspace, size, tx| {
                    if search {
                        s.panels.search_width = Some(size);
                    } else {
                        s.session.get_mut().display.files_width = Some(size);
                    }
                    s.panels.resize(Panel::Files, size);
                    s.changed(tx);
                });
        }
        if widths.ed > 0. {
            let chat = s.chat_panel(cx, &kit, widths.ed, h, m, &session);
            split = split
                .inspector(
                    &s.panels.right.borrow(),
                    |s: &mut Workspace| s.panels.right.get_mut(),
                    solid_background(chat, surface),
                )
                .on_inspector_width_change_tx(|s: &mut Workspace, size, tx| {
                    s.session.get_mut().display.sidebar_width = Some(size);
                    s.panels.resize(Panel::Ed, size);
                    s.changed(tx);
                });
        }
        split.build(&kit)
    } else {
        editor
    };
    s.images.borrow_mut().finish_frame();
    let mut layer = Vec::new();
    if session.active().pending() == Pending::Reload {
        let cancel = |s: &mut Workspace, tx: &mut Tx| s.answer_reload(false, tx);
        let buttons = row()
            .gap(6.)
            .items_center()
            .child(
                Button::new("Cancel")
                    .control_size(ControlSize::Small)
                    .on_press(cancel)
                    .build(&kit),
            )
            .child(
                Button::new("Reload")
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut Workspace, tx: &mut Tx| s.answer_reload(true, tx))
                    .build(&kit),
            );
        Dialog::new("reload", "Reload from disk?")
            .open(true)
            .width(360.)
            .fit()
            .close_button(false)
            .description(format!(
                "Replace your edits to {} with the disk version. You can undo this.",
                session.active().title()
            ))
            .footer(buttons)
            .on_close_tx(cancel)
            .build(&kit, &mut layer);
    }
    if let Some(menu) = &s.editor_menu {
        menu.build(&session, &kit, &mut layer);
    }
    let target = if s.chat_focused {
        let placement =
            if s.chat.searching() { Placement::BottomStart } else { Placement::TopStart };
        let anchor = if s.chat.renaming() { "history-edit" } else { "prompt" };
        s.chat.prompt().map(|ed| (ed, anchor, placement))
    } else if s.sidebar_focus == Some(SidebarFocus::Files) {
        s.browser
            .editing_filter
            .as_deref()
            .map(|ed| (ed, "file-filter", Placement::BottomStart))
    } else if search {
        Some((&*session.active(), "search-input", Placement::BottomStart))
    } else {
        None
    };
    if let Some((ed, anchor, placement)) = target
        && ed.japanese_active_clause().is_some()
    {
        let (list, w) = candidates(ed.conversion_rows(ed.rows), &kit, m);
        list.anchor(anchor)
            .placement(placement)
            .width((w + 6.).min(width))
            .padding(3.)
            .max_height((h - 2. * line - 12.).max(line))
            .build(&kit, &mut layer);
    }
    if !search
        && !session.active().mode().is_editing()
        && !s.chat_focused
        && s.sidebar_focus.is_none()
        && !s.terminal.borrow().focused()
    {
        build(session.active(), &kit, m, width, h, &mut layer);
    } else if m.compact().overflow_message(session.active()) {
        let toast = Toast::new("editor-message", session.active().msg.clone())
            .width((width - 16.).clamp(1., 440.))
            .wrap_title(true)
            .on_close(|s: &mut Workspace| s.session.get_mut().active().msg.clear())
            .build(&kit);
        layer.push(
            ToastRegion::new()
                .pin(None, None, Some(8.), Some(line + 6.))
                .toast(toast)
                .build(&kit),
        );
    }
    let network_selector = m.network_selector(&session, s, &kit, width, &mut layer);
    let selector = m.workspace_selector(
        &session,
        s.panels.workspace_menu,
        name,
        selector_width,
        &kit,
        &mut layer,
    );
    if let Some(lightbox) = &s.lightbox {
        layer.push(lightbox.overlay(&kit, width, height));
    }
    let collapsed = match s.sidebar_focus {
        Some(SidebarFocus::Files) => !files || left == 0.,
        Some(SidebarFocus::Outline(_)) => !outline || left == 0.,
        Some(SidebarFocus::History) => !history || left == 0.,
        None => false,
    };
    if (s.chat_focused && widths.ed == 0.) || collapsed {
        layer.push(el().key("collapsed-focus").on_mount(|s: &mut Workspace, tx| {
            s.focus_editor(tx);
            s.changed(tx);
        }));
    }
    col()
        .key("workspace")
        .focusable(true)
        .on_physical_input(Workspace::physical_input)
        .w_full()
        .h_full()
        .fill(paper)
        .child(tabs)
        .child(body.size(width, h))
        .child(
            solid_background(row(), kit.c.bg_deep)
                .size(width, line)
                .items_center()
                .child(status.expect("focused pane"))
                .child(selector)
                .child(
                    m.panel_buttons(s, &kit, network_selector, preview, files, project)
                        .w(buttons),
                ),
        )
        .children(layer)
        .on_wheel(move |s: &mut Workspace, w, tx| {
            if !w.mods.ctrl || w.dy == 0. {
                return false;
            }
            let steps = wheel_steps(&mut s.zoom_scroll, &w, line, false);
            if steps != 0 {
                s.zoom(steps);
                s.changed(tx);
            }
            true
        })
        .on_drop_files(Workspace::open_files)
        .on_paste_content(|s: &mut Workspace, content, tx| {
            if s.lightbox.is_some()
                || s.reading()
                || matches!(s.sidebar_focus, Some(SidebarFocus::Outline(_) | SidebarFocus::History))
            {
                return;
            }
            let value = content.text();
            if value.is_empty() {
                if !s.session.get_mut().tabs.is_empty()
                    && !s.terminal.get_mut().focused()
                    && !s.chat_focused
                    && s.sidebar_focus.is_none()
                    && let Some(image) = content.image()
                {
                    s.before_suggestion_input();
                    paste_png(s.session.get_mut(), image.png());
                    s.changed(tx);
                }
                return;
            } else if s.terminal.get_mut().focused() {
                s.terminal.get_mut().write(value);
            } else if s.chat_focused {
                s.chat_paste(value);
            } else if s.sidebar_focus == Some(SidebarFocus::Files) {
                s.browser.paste(value);
            } else if !s.session.get_mut().tabs.is_empty()
                || !s.session.get_mut().active().mode().is_editing()
            {
                s.before_suggestion_input();
                s.session.get_mut().active().clipboard_paste(value.to_owned());
            }
            s.changed(tx);
        })
}
