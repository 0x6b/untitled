use std::path::absolute;

use rune::Link;
use rune_kit::Markdown;
use untitled_assistant::definitions::Restore;
use untitled_core::editor::session::Session;
use untitled_markdown::link_destinations;

use super::*;
use crate::context::Menu;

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
            if s.composing() || s.chat.prompt().is_some_and(Editor::has_japanese_preedit) {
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
    if let Some(file) = plan.files.iter().find(|file| {
        session
            .tabs
            .iter()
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
    pub(super) fn list_skills(&mut self) {
        let Some(chat) = &mut self.chat.0 else { return };
        let Some(defs) = &self.definitions else {
            chat.chats.active.notice = "Cannot locate Ed directory".into();
            return;
        };
        if let Some(error) = defs.load_error() {
            chat.chats.active.notice = error.to_owned();
            return;
        }
        let entries: Vec<_> = defs
            .skill_descriptions()
            .map(|(name, description, hint)| {
                let description = description.replace(['\r', '\n'], " ");
                let label = match hint {
                    Some(hint) => format!("${name} {hint} · {description}"),
                    None => format!("${name} · {description}"),
                };
                (name.to_owned(), label)
            })
            .collect();
        chat.clear_command();
        if entries.is_empty() {
            chat.chats.active.notice = "No skills loaded".into();
        } else {
            chat.scroll_top = None;
            chat.screen = Screen::Skills { entries, selected: 0 };
        }
    }

    pub(super) fn open_skill(
        &mut self,
        name: &str,
        resource: Option<&str>,
        line: Option<usize>,
        tx: &mut Tx,
    ) {
        if self.composing() || self.chat.prompt().is_some_and(Editor::has_japanese_preedit) {
            return;
        }
        let Some(chat) = &mut self.chat.0 else { return };
        let result = self
            .definitions
            .as_ref()
            .ok_or_else(|| "Cannot locate Ed directory".to_owned())
            .and_then(|defs| defs.skill_file(name, resource));
        match result {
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

    pub(super) fn preview_ed_restore(&mut self) {
        let Some(chat) = &mut self.chat.0 else { return };
        let plan = self
            .definitions
            .as_ref()
            .ok_or_else(|| "Cannot locate Ed directory".to_owned())
            .and_then(Definitions::plan_restore)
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
                for ed in &mut session.tabs {
                    if plan.files.iter().any(|file| ed.path == file.path) {
                        ed.reload_from_disk();
                    }
                }
                chat.clear_command();
                chat.chats.active.notice = "Restored Ed defaults and reloaded definitions".into();
            }
            Err(error) => chat.chats.active.notice = error,
        }
        self.changed(tx);
    }
}
