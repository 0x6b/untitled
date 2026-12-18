use rune::{El, el, row};
use rune_kit::{Button, ControlSize, Dialog, Kit, MenuItem, PopupRowMetrics, context_menu};
use untitled_core::editor::{
    Editor, TextVersion, action::Action, is_markdown, named::WorkspaceCommand,
};

use super::*;

pub enum Menu {
    Editor {
        point: PointerPress,
        version: TextVersion,
        at: usize,
        link: Option<(String, bool)>,
        task: bool,
        table: bool,
    },
    Tab(PointerPress, usize),
    ConfirmClose(HashSet<DocumentId>),
}

fn item(
    label: &str,
    shortcut: &str,
    action: impl Fn(&mut Workspace, &mut Tx) + 'static,
) -> MenuItem {
    MenuItem::new(label).key(label).shortcut(shortcut).on_select_tx(move |s: &mut Workspace, tx| {
        s.editor_menu = None;
        s.focus_editor(tx);
        action(s, tx);
        s.changed(tx);
    })
}

impl Menu {
    pub fn editor(point: PointerPress, ed: &Editor, at: usize) -> Self {
        let markdown = ed.path.as_os_str().is_empty() || is_markdown(&ed.path);
        Self::Editor {
            point,
            version: ed.buffer.text_version().clone(),
            at,
            link: if markdown { ed.link_at(at) } else { None },
            task: markdown && ed.task_at(at),
            table: markdown && ed.table_at(at).is_some(),
        }
    }

    pub fn build(&self, session: &Session, kit: &Kit, layer: &mut Vec<El>) {
        let menu = match *self {
            Self::ConfirmClose(ref ids) => {
                let cancel = |s: &mut Workspace, _: &mut Tx| s.editor_menu = None;
                let buttons = row()
                    .gap(6.)
                    .child(
                        Button::new("Cancel")
                            .control_size(ControlSize::Small)
                            .on_press(cancel)
                            .build(kit),
                    )
                    .child(
                        Button::new("Close Without Saving")
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut Workspace, tx: &mut Tx| {
                                if let Some(Self::ConfirmClose(ids)) = s.editor_menu.take() {
                                    s.close_documents(&ids, tx);
                                    s.changed(tx);
                                }
                            })
                            .build(kit),
                    );
                Dialog::new("confirm-close", "Unsaved changes")
                    .open(true)
                    .width(360.)
                    .fit()
                    .close_button(false)
                    .description(if ids.len() == 1 {
                        "Close this tab without saving changes to disk?".to_owned()
                    } else {
                        format!("Close {} tabs without saving changes to disk?", ids.len())
                    })
                    .footer(buttons)
                    .on_close_tx(cancel)
                    .build(kit, layer);
                return;
            }
            Self::Tab(point, i) => Self::tab_menu(session, point, i),
            Self::Editor { point, at, ref link, task, table, .. } => {
                let ed = &session.tabs[session.panes.active()];
                let menu = context_menu("editor-context", el(), Some(point)).label("Editor");
                let menu = Self::markdown_items(menu, at, link.as_ref(), task, table);
                Self::editing_items(menu, !ed.external_selection().is_empty())
            }
        };
        let mut kit = kit.clone();
        kit.metrics.popup_row =
            Some(PopupRowMetrics { height: 22., radius: 3., selected_fill: None });
        menu.padding(3.)
            .on_close(|s: &mut Workspace| s.editor_menu = None)
            .build_overlay(&kit, layer);
    }

    fn tab_menu(session: &Session, point: PointerPress, i: usize) -> rune_kit::Menu {
        let mut menu = context_menu("tab-context", el(), Some(point)).label("Tab");
        let path = &session.tabs[i].path;
        if path.parent().is_some() {
            menu = menu
                .item(item("Copy File Path", "", move |s, tx| {
                    tx.copy(s.session.get_mut().tabs[i].path.display().to_string())
                }))
                .item(item("Copy Relative Path", "", move |s, tx| {
                    let ed = &s.session.get_mut().tabs[i];
                    let root = ed.project_root(ed.path.parent().unwrap());
                    tx.copy(ed.path.strip_prefix(root).unwrap().display().to_string());
                }))
                .item(item("Reveal in File Manager", "", move |s, _| {
                    let path = &s.session.get_mut().tabs[i].path;
                    #[cfg(windows)]
                    let result = std::process::Command::new("explorer.exe")
                        .arg("/select,")
                        .arg(path)
                        .spawn()
                        .map(drop);
                    #[cfg(target_os = "macos")]
                    let result =
                        std::process::Command::new("open").arg("-R").arg(path).spawn().map(drop);
                    #[cfg(not(any(windows, target_os = "macos")))]
                    let result = open_external(path.parent().unwrap());
                    if let Err(e) = result {
                        s.session.get_mut().active().msg = e.to_string();
                    }
                }))
                .separator();
        }
        for (label, cmd) in
            [("Split Right", WorkspaceCommand::Vsplit), ("Split Down", WorkspaceCommand::Hsplit)]
        {
            menu = menu.item(item(label, "", move |s, _| {
                let session = s.session.get_mut();
                session.run_workspace(cmd);
                session.panes.select(i);
            }));
        }
        menu = menu
            .separator()
            .item(item("Close", "", move |s, tx| s.close(i, LastTab::NewScratch, tx)));
        if session.tabs.len() > 1 {
            menu = menu.item(item("Close Others", "", move |s, tx| s.request_close(Some(i), tx)));
        }
        menu.item(item("Close All", "", |s, tx| s.request_close(None, tx))).item(item(
            "Reopen Closed Tab",
            "",
            |s, tx| s.gui(GuiCommand::ReopenClosedTab, tx),
        ))
    }
    fn markdown_items(
        mut menu: rune_kit::Menu,
        at: usize,
        link: Option<&(String, bool)>,
        task: bool,
        table: bool,
    ) -> rune_kit::Menu {
        if let Some((address, image)) = link {
            let address = address.clone();
            menu = menu.item(item(
                if *image { "Open Image" } else { "Open Link" },
                "Space o",
                move |s, tx| match s.session.get_mut().open_link_at(at) {
                    Ok(result) => s.finish(result, tx),
                    Err(err) => s.session.get_mut().active().msg = err.to_string(),
                },
            ));
            if *image {
                let source = address.clone();
                menu = menu.item(item("Copy Image", "", move |s, _| s.copy_image(&source)));
            }
            menu = menu.item(item(
                if *image { "Copy Image Path" } else { "Copy Link Address" },
                "",
                move |_, tx| tx.copy(address.clone()),
            ));
        }
        if task {
            menu = menu.item(item("Toggle Task", "", move |s, _| {
                let session = s.session.get_mut();
                session.active().set_external_selection(at..at);
                session.builtin(Builtin::ToggleTask, "");
            }));
        }
        if table {
            menu = menu.item(item("Add Column Right", "", move |s, _| {
                s.session.get_mut().active().add_column_right(at)
            }));
            for (label, collapse) in [("Format Table", false), ("Collapse Table", true)] {
                menu = menu.item(item(label, "", move |s, _| {
                    s.session.get_mut().active().format_table_at(at, collapse)
                }));
            }
        }
        if link.is_some() || task || table {
            menu = menu.separator();
        }
        menu
    }

    fn editing_items(mut menu: rune_kit::Menu, selected: bool) -> rune_kit::Menu {
        let copy = |s: &mut Workspace, tx: &mut Tx| {
            s.session.get_mut().active().copy_selections(|text| {
                input::copy(&mut s.clipboard, text, tx);
                Ok(())
            });
        };
        if selected {
            menu = menu.item(item("Cut", "", move |s, tx| {
                copy(s, tx);
                let ed = s.session.get_mut().active();
                ed.set_mode(Mode::Select);
                ed.run_action(Action::DeleteSelection, &mut s.register);
            }));
        }
        menu = menu
            .item(item("Copy", "Space y", copy))
            .item(item("Paste", "", |s, tx| s.gui(GuiCommand::ClipboardPaste, tx)))
            .item(item("Paste as Markdown", "Space p", |s, _| {
                s.before_suggestion_input();
                s.session.get_mut().active().paste_markdown(s.clipboard.markdown());
            }))
            .separator()
            .item(item("Select All", "%", |s, _| {
                let ed = s.session.get_mut().active();
                ed.set_external_selection(0..ed.buffer.text().len());
            }))
            .item(item("Find", "/", |s, _| {
                let ed = s.session.get_mut().active();
                if ed.mode() == Mode::Insert {
                    ed.key_with_register(K::Esc, &mut s.register);
                }
                ed.run_action(Action::Search, &mut s.register);
            }));
        if selected {
            menu = menu
                .item(item("Find Selection", "*", |s, _| {
                    let ed = s.session.get_mut().active();
                    if ed.mode() == Mode::Insert {
                        ed.set_mode(Mode::Select);
                    }
                    ed.run_action(Action::SearchSelectionDetectWordBoundaries, &mut s.register);
                }))
                .separator()
                .item(item("Quote in Ed", "", Workspace::quote_in_ed))
                .item(item("Review Selection", "Space r", |s, _| {
                    s.review_command(GuiCommand::Review)
                }));
        }
        menu.separator()
            .item(item("Format", "Space m", |s, _| {
                s.session.get_mut().active().format_buffer(false)
            }))
            .item(item("Toggle Preview", "Space v", |s, tx| s.toggle(Panel::Preview, tx)))
    }
}

impl Workspace {
    fn request_close(&mut self, keep: Option<usize>, tx: &mut Tx) {
        let mut dirty = false;
        let ids: HashSet<_> = self
            .session
            .get_mut()
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != keep)
            .map(|(_, ed)| {
                dirty |= ed.buffer.is_dirty();
                ed.buffer.document_id().clone()
            })
            .collect();
        if dirty {
            self.editor_menu = Some(Menu::ConfirmClose(ids));
        } else {
            self.close_documents(&ids, tx);
        }
    }

    fn close_documents(&mut self, ids: &HashSet<DocumentId>, tx: &mut Tx) {
        for i in (0..self.session.get_mut().tabs.len()).rev() {
            let tabs = &self.session.get_mut().tabs;
            if ids.contains(tabs[i].buffer.document_id()) {
                let len = tabs.len();
                self.close(i, LastTab::NewScratch, tx);
                if self.session.get_mut().tabs.len() == len {
                    break;
                }
            }
        }
    }
}
