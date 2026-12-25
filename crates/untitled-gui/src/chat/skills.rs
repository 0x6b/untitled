use std::path::absolute;

use rune::Link;
use rune_kit::Markdown;
use untitled_app::editor::session::Session;
use untitled_assistant::definitions::Restore;
use untitled_markdown::link_destinations;

use super::*;
use crate::context::Menu;

#[derive(Clone)]
pub(super) enum Action {
    Details(String),
    Open(Option<String>),
    Remove(String),
    New,
    Restore,
}

fn citation(url: &str) -> Option<(&str, usize)> {
    let (path, number) = url.rsplit_once("#L")?;
    let line = number.parse::<usize>().ok()?;
    (line > 0 && number.bytes().all(|b| b.is_ascii_digit())).then_some((path, line))
}

pub(super) fn reference_links(md: Markdown, skill: Option<&SkillUse>, web: bool) -> Markdown {
    let skill = skill.filter(|s| !s.resources.is_empty());
    let external =
        move |url: &str| web && (url.starts_with("https://") || url.starts_with("http://"));
    let resources = skill.map_or_default(|s| s.resources.clone());
    let name = skill.map_or_default(|s| s.name.clone());
    md.link_targets(move |url| {
        external(url)
            || url.parse::<Uri>().is_ok()
            || citation(url).is_some_and(|(path, _)| resources.iter().any(|p| p == path))
    })
    .on_link_tx(move |s: &mut Workspace, url, tx| {
        if external(url) {
            if let Err(error) = open_external(url)
                && let Some(side) = &mut s.chat.0
            {
                side.chats.active.notice = error.to_string();
            }
        } else if url.parse::<Uri>().is_ok() {
            if s.chat.prompt().is_some_and(Editor::has_japanese_preedit) {
                return;
            }
            s.focus_editor(tx);
            s.open_preview_link(url, tx);
            s.changed(tx);
        } else if let Some((path, line)) = citation(url) {
            s.open_skill(&name, Some(path), Some(line), tx);
        }
    })
    .on_link_key((web, skill.map(|s| (&s.name, &s.resources))))
}

pub(super) fn links(skill: &SkillUse, reply: &str, kit: &Kit) -> El {
    let link = |label: String, resource: Option<String>, line: Option<usize>| {
        let name = skill.name.clone();
        text(label.clone())
            .link(Link::new(0..label.len(), label))
            .font(kit.ty.ui_compact)
            .color(kit.c.border_focus)
            .self_end()
            .wrap_anywhere()
            .on_link(move |s: &mut Workspace, _, tx| {
                s.open_skill(&name, resource.as_deref(), line, tx);
            })
    };
    let mode = if skill.automatic { "Auto" } else { "Manual" };
    let mut list =
        col()
            .w_full()
            .gap(4.)
            .child(link(format!("Skill: ${} · {mode}", skill.name), None, None));
    let destinations: Vec<_> = link_destinations(reply).collect();
    for path in &skill.resources {
        let line = destinations
            .iter()
            .filter_map(|url| citation(url))
            .find_map(|(file, line)| (file == path).then_some(line));
        let mut label = format!("Read: {path}");
        if let Some(line) = line {
            write!(label, ":{line}").unwrap();
        }
        list = list.child(link(label, Some(path.clone()), line));
    }
    list
}

fn check_saved(session: &Session, plan: &Restore) -> Result<(), String> {
    if plan.removes_resource() && session.all_tabs().any(|ed| ed.path == plan.files[0].path) {
        return Err("Close the reference tab before removing the file.".into());
    }
    if let Some(file) = plan.files.iter().find(|file| {
        session
            .all_tabs()
            .any(|ed| ed.path == file.path && ed.buffer.is_dirty())
    }) {
        return Err(format!(
            "Save or discard unsaved changes to {} before restoring.",
            file.relative
        ));
    }
    Ok(())
}

impl Workspace {
    pub(crate) fn manage_skills(&mut self, skill: Option<String>, tx: &mut Tx) {
        self.show_ed(tx);
        if let Some(chat) = &mut self.chat.0
            && !chat.prompt.buffer.text().is_empty()
        {
            chat.chats.active.notice = "Finish the current draft before managing skills".into();
            return;
        }
        self.list_skills(skill);
        self.changed(tx);
    }

    pub(super) fn list_skills(&mut self, skill: Option<String>) {
        let Some(chat) = &mut self.chat.0 else { return };
        let Some(defs) = &self.definitions else {
            chat.chats.active.notice = "Cannot locate Ed directory".into();
            return;
        };
        if let Some(error) = defs.load_error() {
            chat.chats.active.notice = error.to_owned();
            return;
        }
        let origin = |name| match (defs.builtin(name), defs.local_body(name)) {
            (None, _) => "Custom",
            (Some(_), true) => "Local copy",
            (Some(_), false) => "Built-in",
        };
        let mut entries = Vec::new();
        if let Some(name) = &skill {
            entries.push((Action::Open(None), format!("SKILL.md · {}", origin(name))));
            for (path, readonly) in defs.resources(name) {
                let label = if readonly { format!("{path} · Read only") } else { path.to_owned() };
                entries.push((Action::Open(Some(path.to_owned())), label));
            }
            entries.push((Action::New, "+ Add reference".into()));
            if defs.local_body(name) && defs.builtin(name).is_some() {
                entries.push((Action::Restore, "Revert to built-in…".into()));
            }
            for (path, readonly) in defs.resources(name) {
                if !readonly {
                    entries.push((Action::Remove(path.to_owned()), format!("Remove {path}…")));
                }
            }
        } else {
            for (name, description, hint) in defs.skill_descriptions() {
                let description = description.replace(['\r', '\n'], " ");
                let hint = hint.map_or_default(|hint| format!(" {hint}"));
                let label = format!("${name}{hint} · {} · {description}", origin(name));
                entries.push((Action::Details(name.to_owned()), label));
            }
            entries.push((Action::New, "+ New skill".into()));
        }
        chat.clear_command();
        chat.chats.active.notice.clear();
        chat.scroll_top = None;
        chat.screen = Screen::Skills { skill, entries, selected: 0 };
    }

    pub(super) fn skill_action(&mut self, action: &Action, tx: &mut Tx) {
        let Some(chat) = &mut self.chat.0 else { return };
        let Screen::Skills { skill, .. } = &chat.screen else {
            return;
        };
        let skill = skill.clone();
        match (action, skill) {
            (Action::Details(name), _) => self.list_skills(Some(name.clone())),
            (Action::Open(path), Some(name)) => self.open_skill(&name, path.as_deref(), None, tx),
            (Action::Restore, Some(name)) => self.preview_ed_restore(Some((&name, None))),
            (Action::Remove(path), Some(name)) => {
                self.preview_ed_restore(Some((&name, Some(path))))
            }
            (Action::New, name) => {
                let (prefix, notice) = match name {
                    Some(name) => {
                        (format!("/ed reference {name} "), "Enter a file name, e.g. glossary.md")
                    }
                    None => ("/ed new ".into(), "Enter a skill name, e.g. my-review"),
                };
                chat.screen = Screen::Compose;
                chat.prompt = Sidebar::draft_editor(prefix);
                chat.chats.active.notice = notice.into();
                chat.reveal_input(tx);
            }
            _ => return,
        }
        self.changed(tx);
    }

    pub(super) fn create_skill_file(&mut self, name: &str, reference: Option<&str>, tx: &mut Tx) {
        let Some(chat) = &mut self.chat.0 else { return };
        let Some(defs) = &self.definitions else {
            return;
        };
        let session = self.session.get_mut();
        let result = defs.new_file(name, reference).and_then(|file| {
            session.add(file.path).map_err(|e| e.to_string())?;
            session.active().load_template(&file.text);
            Ok(())
        });
        match result {
            Ok(()) => {
                chat.clear_command();
                chat.screen = Screen::Compose;
                chat.chats.active.notice = "Save to apply changes to the next request".into();
                self.focus_editor(tx);
            }
            Err(error) => chat.chats.active.notice = error,
        }
        self.changed(tx);
    }

    pub(super) fn open_skill(
        &mut self,
        name: &str,
        resource: Option<&str>,
        line: Option<usize>,
        tx: &mut Tx,
    ) {
        if self.chat.prompt().is_some_and(Editor::has_japanese_preedit) {
            return;
        }
        let Some(chat) = &mut self.chat.0 else { return };
        let result = self
            .definitions
            .as_ref()
            .ok_or_else(|| "Cannot locate Ed directory".to_owned())
            .and_then(|defs| defs.skill_file(name, resource));
        match result {
            Ok(file)
                if matches!(chat.screen, Screen::Skills { .. })
                    && resource.is_none()
                    && file.path.is_none() =>
            {
                return self.create_skill_file(name, None, tx);
            }
            Ok(file) if matches!(chat.screen, Screen::Skills { .. }) && file.path.is_some() => {
                if let Err(error) = self.session.get_mut().add(file.path) {
                    chat.chats.active.notice = error.to_string();
                } else {
                    chat.screen = Screen::Compose;
                    self.focus_editor(tx);
                }
            }
            Ok(file) => {
                chat.screen = Screen::Compose;
                let label = resource.unwrap_or("SKILL.md");
                let uri = file.path.and_then(|p| absolute(p).ok()).map(|path| match line {
                    Some(n) => Uri::Lines(Box::new(Uri::File(path)), n, n),
                    None => Uri::File(path),
                });
                chat.reference = Some(Reference {
                    preview: FilePreview::reference(label, &file.text, line, tx),
                    uri,
                    label: label.into(),
                });
                self.focus_editor(tx);
                self.chat_focused = true;
            }
            Err(error) => chat.chats.active.notice = error,
        }
        self.changed(tx);
    }

    pub(super) fn preview_ed_restore(&mut self, skill: Option<(&str, Option<&str>)>) {
        let Some(chat) = &mut self.chat.0 else { return };
        let plan = self
            .definitions
            .as_ref()
            .ok_or_else(|| "Cannot locate Ed directory".to_owned())
            .and_then(|defs| match skill {
                Some((name, Some(path))) => defs.plan_remove_resource(name, path),
                Some((name, None)) => defs.plan_skill_restore(name),
                None => defs.plan_restore(),
            })
            .and_then(|plan| {
                check_saved(self.session.get_mut(), &plan)?;
                Ok(plan)
            });
        match plan {
            Ok(plan) if plan.files.is_empty() => {
                chat.clear_command();
                chat.chats.active.notice = "Ed defaults are already up to date".into();
            }
            Ok(plan) => self.editor_menu = Some(Menu::RestoreEd(plan)),
            Err(error) => chat.chats.active.notice = error,
        }
    }

    pub(crate) fn confirm_ed_restore(&mut self, plan: &Restore, tx: &mut Tx) {
        let Some(chat) = &mut self.chat.0 else { return };
        let session = self.session.get_mut();
        let result = check_saved(session, plan).and_then(|()| {
            self.definitions
                .as_mut()
                .ok_or("Cannot locate Ed directory")?
                .restore(plan)
        });
        match result {
            Ok(()) => {
                for ed in session.all_tabs_mut() {
                    if let Some(file) = plan.files.iter().find(|file| ed.path == file.path) {
                        if file.removes_override() {
                            ed.load_template(file.default_text());
                        } else {
                            ed.reload_from_disk();
                        }
                    }
                }
                chat.screen = Screen::Compose;
                chat.clear_command();
                chat.chats.active.notice = if plan.removes_resource() {
                    "Removed reference and reloaded definitions"
                } else {
                    "Restored Ed defaults and reloaded definitions"
                }
                .into();
            }
            Err(error) => chat.chats.active.notice = error,
        }
        self.changed(tx);
    }
}
