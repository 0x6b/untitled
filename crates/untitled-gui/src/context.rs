#[cfg(any(target_os = "macos", windows))]
use std::process::Command;
use std::{
    collections::HashSet,
    path::{MAIN_SEPARATOR, Path, PathBuf},
};

use rune::{El, PointerPress, Tx, col, el, row, text};
use rune_kit::{Button, ControlSize, Dialog, Kit, MenuItem, PopupRowMetrics, context_menu};
use untitled_app::editor::{
    action::Action,
    context::EditContext,
    named::{Builtin, TabCommand, WorkspaceCommand},
    session::{LastTab, absolute},
};
use untitled_assistant::definitions::Restore;
#[cfg(not(any(target_os = "macos", windows)))]
use untitled_host::open_external;

use crate::{
    DocumentId, GuiCommand, K, Mode, Mods, Panel, Session, Workspace, WorkspaceId, input::copy,
};

const LINKS: [(&str, &str, bool); 2] = [("Copy Link", "y", false), ("Copy Permalink", "Y", true)];

pub enum Menu {
    Editor(PointerPress, EditContext),
    Explorer(PointerPress, PathBuf, bool),
    History(PointerPress, bool, Option<String>),
    PreviewLink(PointerPress, String),
    Tab(PointerPress, usize),
    ConfirmClose(HashSet<DocumentId>),
    CloseFolder(WorkspaceId),
    RestoreEd(Restore),
}

fn item(
    label: &str,
    shortcut: &str,
    action: impl Fn(&mut Workspace, &mut Tx) + 'static,
) -> MenuItem {
    MenuItem::new(label)
        .key(label)
        .shortcut(shortcut)
        .on_select_tx(move |s: &mut Workspace, tx| {
            s.editor_menu = None;
            s.focus_editor(tx);
            action(s, tx);
            s.changed(tx);
        })
}

impl Menu {
    pub fn build(&self, session: &Session, kit: &Kit, layer: &mut Vec<El>) {
        let menu = match *self {
            Self::RestoreEd(ref plan) => {
                let cancel = |s: &mut Workspace, _: &mut Tx| s.editor_menu = None;
                let remove = plan.removes_resource();
                let mut files = col().w_full().gap(5.);
                for file in &plan.files {
                    let action = if remove || file.removes_override() {
                        "Remove"
                    } else if file.replaces_file() {
                        "Replace"
                    } else {
                        "Create"
                    };
                    files = files.child(
                        row()
                            .w_full()
                            .gap(8.)
                            .child(
                                text(action).font(kit.ty.ui_medium).w(64.).color(kit.c.text_muted),
                            )
                            .child(
                                text(file.relative.clone())
                                    .font(kit.ty.ui.mono())
                                    .color(kit.c.text_base)
                                    .wrap_anywhere(),
                            ),
                    );
                }
                let buttons = row()
                    .gap(6.)
                    .child(
                        Button::new("Cancel")
                            .control_size(ControlSize::Small)
                            .on_press(cancel)
                            .build(kit)
                            .key("cancel-ed-restore"),
                    )
                    .child(
                        Button::new(if remove { "Remove" } else { "Restore" })
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut Workspace, tx: &mut Tx| {
                                if let Some(Self::RestoreEd(plan)) = s.editor_menu.take() {
                                    s.confirm_ed_restore(&plan, tx);
                                }
                            })
                            .build(kit)
                            .key("confirm-ed-restore"),
                    );
                Dialog::new("restore-ed", if remove { "Remove reference?" } else { "Restore Ed defaults?" })
                    .open(true)
                    .width(540.)
                    .fit()
                    .close_button(false)
                    .description(if remove { "This deletes the file from disk. The skill instructions will not change." } else { "Removing a local SKILL.md restores the built-in instructions. References and assets are kept. Only the files listed below will change." })
                    .body_padded(true)
                    .body_scrollable(true)
                    .child(files)
                    .footer(buttons)
                    .on_close_tx(cancel)
                    .build(kit, layer);
                return;
            }
            Self::CloseFolder(_) => {
                let cancel = |s: &mut Workspace, _: &mut Tx| s.editor_menu = None;
                let buttons = row()
                    .gap(6.)
                    .child(
                        Button::new("Cancel")
                            .control_size(ControlSize::Small)
                            .on_press(cancel)
                            .build(kit)
                            .key("cancel-folder-close"),
                    )
                    .child(
                        Button::new("Close Folder")
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut Workspace, tx: &mut Tx| {
                                if let Some(Self::CloseFolder(id)) = s.editor_menu.take()
                                    && id == s.current
                                {
                                    s.close_project(true, tx);
                                }
                            })
                            .build(kit)
                            .key("confirm-folder-close"),
                    );
                Dialog::new("close-project", "Close folder and stop Terminal?")
                    .open(true)
                    .width(410.)
                    .fit()
                    .close_button(false)
                    .description(format!("Closing {} ends its terminal session and may interrupt running commands. Switch workspaces to keep it running.", session.workspace_name()))
                    .footer(buttons)
                    .on_close_tx(cancel)
                    .build(kit, layer);
                return;
            }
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
            Self::Explorer(point, ref path, dir) => Self::explorer_menu(session, point, path, dir),
            Self::History(point, pinned, ref hash) => {
                let menu = context_menu("history-menu", el(), Some(point))
                    .label("History")
                    .item(item(
                        if pinned { "Clear Comparison" } else { "Select for Compare" },
                        "m",
                        |s, tx| {
                            s.focus_history(tx);
                            s.pin_history();
                        },
                    ))
                    .item(item("Compare with Parent or Selection", "d", |s, tx| {
                        s.focus_history(tx);
                        s.history_key(K::Char('d'), Mods::NONE, tx);
                    }))
                    .item(item("Compare with Current", "Shift+D", |s, tx| {
                        s.focus_history(tx);
                        s.history_key(K::Char('D'), Mods::SHIFT, tx);
                    }));
                if let Some(hash) = hash.clone() {
                    menu.item(item("Copy Commit Hash", "y", move |s, tx| {
                        s.focus_history(tx);
                        copy(&mut s.clipboard, hash.clone(), tx);
                    }))
                } else {
                    menu
                }
            }
            Self::PreviewLink(point, ref address) => {
                let url = address.clone();
                let copy = address.clone();
                context_menu("preview-link", el(), Some(point))
                    .label("Link")
                    .item(item("Open Link", "", move |s, tx| s.open_preview_link(&url, tx)))
                    .item(item("Copy Link Address", "", move |_, tx| tx.copy(copy.clone())))
            }
            Self::Editor(point, ref target) => {
                let menu = context_menu("editor-context", el(), Some(point)).label("Editor");
                Self::editing_items(Self::markdown_items(menu, target), target.selected, session)
            }
        };
        let mut kit = kit.clone();
        kit.metrics.popup_row =
            Some(PopupRowMetrics { height: 22., radius: 3., selected_fill: None });
        menu.padding(3.)
            .on_close(|s: &mut Workspace| s.editor_menu = None)
            .build_overlay(&kit, layer);
    }

    fn move_items(mut menu: rune_kit::Menu, path: &Path, explorer: bool) -> rune_kit::Menu {
        for (label, key, command) in
            [("Rename…", "r", Builtin::RenameFile), ("Move…", "m", Builtin::MoveFile)]
        {
            let path = path.to_owned();
            menu = menu.item(item(label, if explorer { key } else { "" }, move |s, _| {
                s.prompt_project_file(command, &path, false);
            }));
        }
        menu
    }

    fn path_items(
        mut menu: rune_kit::Menu,
        session: &Session,
        path: &Path,
        relative: Option<&Path>,
        shortcut: &str,
    ) -> rune_kit::Menu {
        let remote = matches!(session.workspace_id(), WorkspaceId::Remote { .. });
        let (absolute, relative) = if remote {
            let relative = path.to_string_lossy().replace(MAIN_SEPARATOR, "/");
            (session.owner_path_label(&relative), Some(relative))
        } else {
            (Some(path.display().to_string()), relative.map(|p| p.display().to_string()))
        };
        if let Some(absolute) = absolute {
            menu =
                menu.item(item("Copy Absolute Path", "", move |_, tx| tx.copy(absolute.clone())));
        }
        if let Some(relative) = relative.filter(|p| !p.is_empty()) {
            menu =
                menu.item(item("Copy Relative Path", "", move |_, tx| tx.copy(relative.clone())));
        }
        if remote {
            return menu;
        }
        let path = path.to_owned();
        menu.separator()
            .item(item("Reveal in File Manager", shortcut, move |s, _| {
                s.reveal_path(&path);
            }))
    }

    fn explorer_menu(
        session: &Session,
        point: PointerPress,
        path: &Path,
        dir: bool,
    ) -> rune_kit::Menu {
        let prompt = |label, command| {
            let path = path.to_owned();
            item(label, "", move |s, _| s.prompt_project_file(command, &path, dir))
        };
        let mut menu = context_menu("explorer-file", el(), Some(point))
            .label(if dir { "Folder" } else { "File" })
            .item(prompt("New File…", Builtin::NewFile));
        let remote = matches!(session.workspace_id(), WorkspaceId::Remote { .. });
        if !remote
            && session
                .tabs
                .get(session.panes.active())
                .is_some_and(|e| e.path.as_os_str().is_empty())
        {
            menu = menu.item(prompt("Save Scratch As…", Builtin::Write));
        }
        if !dir {
            menu = Self::move_items(menu.separator(), path, true).separator();
            let can_permalink = if remote {
                session.tabs.iter().any(|ed| {
                    ed.remote_file_path().map(Path::new) == Some(path) && ed.can_permalink()
                })
            } else {
                absolute(path).is_ok_and(|path| {
                    session.all_tabs().any(|ed| ed.path == path && ed.can_permalink())
                })
            };
            for (label, shortcut, permanent) in LINKS {
                if permanent && !can_permalink {
                    continue;
                }
                let path = path.to_owned();
                menu = menu.item(MenuItem::new(label).key(label).shortcut(shortcut).on_select_tx(
                    move |s: &mut Workspace, tx| {
                        s.editor_menu = None;
                        s.copy_browser_file(&path, permanent);
                        s.changed(tx);
                    },
                ));
            }
        }
        let relative = session.project_root().and_then(|root| path.strip_prefix(root).ok());
        Self::path_items(menu.separator(), session, path, relative, "x")
    }

    fn link_items(
        mut menu: rune_kit::Menu,
        session: &Session,
        i: usize,
        selection: bool,
    ) -> rune_kit::Menu {
        let ed = &session.tabs[i];
        for (label, _, permanent) in LINKS {
            if permanent && !ed.can_permalink() {
                continue;
            }
            menu = menu.item(item(label, "", move |s, tx| {
                let result = s.session.get_mut().copy_link(i, selection, permanent);
                s.copy_link_result(result, tx);
            }));
        }
        menu
    }

    fn tab_menu(session: &Session, point: PointerPress, i: usize) -> rune_kit::Menu {
        let mut menu = context_menu("tab-context", el(), Some(point)).label("Tab");
        let ed = &session.tabs[i];
        let path = ed.remote_file_path().map_or(ed.path.as_path(), Path::new);
        if ed.remote_file_path().is_some()
            || session.project_root().is_some_and(|root| path.starts_with(root))
        {
            menu = Self::move_items(menu, path, false).separator();
        } else if path.as_os_str().is_empty()
            && !matches!(session.workspace_id(), WorkspaceId::Remote { .. })
        {
            menu = menu
                .item(item("Save Scratch As…", "", move |s, _| {
                    let session = s.session.get_mut();
                    session.panes.select(i);
                    session.prompt_file_command(Builtin::Write, "");
                }))
                .separator();
        }
        if ed.document_uri().is_some() {
            menu = Self::link_items(menu, session, i, false).separator();
        }
        if path.parent().is_some() {
            menu =
                Self::path_items(menu, session, path, ed.project_relative_path(), "").separator();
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
            menu = menu.item(item("Close Others", "", move |s, tx| {
                s.tab_command(TabCommand::CloseOthers, i, tx);
            }));
        }
        menu.item(item("Close All", "", move |s, tx| s.tab_command(TabCommand::CloseAll, i, tx)))
            .item(item("Reopen Closed Tab", "", move |s, tx| {
                s.tab_command(TabCommand::ReopenClosedTab, i, tx);
            }))
    }
    fn markdown_items(mut menu: rune_kit::Menu, target: &EditContext) -> rune_kit::Menu {
        let at = target.at;
        if let Some(link) = &target.link {
            let address = link.address.clone();
            menu = menu.item(item(
                if link.image { "Open Image" } else { "Open Link" },
                "Space o",
                move |s, tx| match s.session.get_mut().open_link_at(at) {
                    Ok(result) => s.finish(result, tx),
                    Err(err) => s.session.get_mut().active().msg = err.to_string(),
                },
            ));
            if link.image {
                let source = address.clone();
                menu = menu.item(item("Copy Image", "", move |s, _| s.copy_image(&source)));
            }
            menu = menu.item(item(
                if link.image { "Copy Image Path" } else { "Copy Link Address" },
                "",
                move |_, tx| tx.copy(address.clone()),
            ));
        }
        if target.task {
            menu = menu.item(item("Toggle Task", "", move |s, _| {
                let session = s.session.get_mut();
                session.active().set_external_selection(at..at);
                session.builtin(Builtin::ToggleTask, "");
            }));
        }
        if target.table {
            menu = menu.item(item("Add Column Right", "", move |s, _| {
                s.session.get_mut().active().add_column_right(at);
            }));
            for (label, collapse) in [("Format Table", false), ("Collapse Table", true)] {
                menu = menu.item(item(label, "", move |s, _| {
                    s.session.get_mut().active().format_table_at(at, collapse);
                }));
            }
        }
        if target.link.is_some() || target.task || target.table {
            menu = menu.separator();
        }
        menu
    }

    fn editing_items(
        mut menu: rune_kit::Menu,
        selected: bool,
        session: &Session,
    ) -> rune_kit::Menu {
        let copy = |s: &mut Workspace, tx: &mut Tx| {
            s.session.get_mut().active().copy_selections(|text| {
                copy(&mut s.clipboard, text, tx);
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
        menu = menu.item(item("Copy", "Space y", copy));
        let i = session.panes.active();
        if session.tabs[i].document_uri().is_some() {
            menu = Self::link_items(menu, session, i, true);
        }
        menu = menu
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
                .item(item("Quote in Ed", "Space r", Workspace::quote_in_ed));
        }
        menu.separator()
            .item(item("Format", "Space m", |s, _| {
                s.session.get_mut().active().format_buffer(false);
            }))
            .item(item("Toggle Preview", "Space v", |s, tx| s.toggle(Panel::Preview, tx)))
    }
}

impl Workspace {
    pub(super) fn prompt_project_file(&mut self, command: Builtin, path: &Path, dir: bool) {
        let session = self.session.get_mut();
        let moving = matches!(command, Builtin::RenameFile | Builtin::MoveFile);
        let target = if moving || dir { path } else { path.parent().unwrap() };
        let relative = match session.workspace_id() {
            WorkspaceId::Remote { .. } => target.to_str(),
            WorkspaceId::Project(root) => target.strip_prefix(root).ok().and_then(Path::to_str),
            _ => return,
        };
        let Some(relative) = relative else {
            session.active().msg = "Expected a UTF-8 Project path".into();
            return;
        };
        let mut relative = relative.replace(MAIN_SEPARATOR, "/");
        if moving {
            if matches!(session.workspace_id(), WorkspaceId::Remote { .. }) {
                if let Err(err) = session.prompt_remote_move(command, &relative) {
                    session.active().msg = err.to_string();
                }
                return;
            }
            if !path.is_file() || !path.canonicalize().is_ok_and(|p| p == path) {
                session.active().msg = "Project file unavailable".into();
                return;
            }
            if let Err(err) = session.add(Some(path.to_owned())) {
                session.active().msg = err.to_string();
                return;
            }
        } else if !relative.is_empty() {
            relative.push('/');
        }
        session.prompt_file_command(command, &relative);
    }

    pub(super) fn reveal_file(&mut self, i: usize) {
        let session = self.session.get_mut();
        let ed = &session.tabs[i];
        if ed.path.parent().is_none() {
            session.active().msg = "No file for this tab".into();
            return;
        }
        let path = ed.path.clone();
        self.reveal_path(&path);
    }

    pub(super) fn reveal_path(&mut self, path: &Path) {
        #[cfg(windows)]
        let result = Command::new("explorer.exe")
            .arg("/select,")
            .arg(path)
            .spawn()
            .map(drop);
        #[cfg(target_os = "macos")]
        let result = Command::new("open").arg("-R").arg(path).spawn().map(drop);
        #[cfg(not(any(windows, target_os = "macos")))]
        let result = open_external(path.parent().unwrap_or(path));
        if let Err(e) = result {
            self.session.get_mut().active().msg = e.to_string();
        }
    }

    pub(super) fn tab_command(&mut self, cmd: TabCommand, index: usize, tx: &mut Tx) {
        let session = self.session.get_mut();
        let len = session.tabs.len();
        let Some(targets) = self.tab_order.command(session, cmd, index) else {
            if cmd == TabCommand::ReopenClosedTab && session.tabs.len() > len {
                self.focus_editor(tx);
            }
            return;
        };
        if targets.unsaved > 0 {
            self.editor_menu = Some(Menu::ConfirmClose(targets.documents));
        } else {
            self.close_documents(&targets.documents, tx);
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
