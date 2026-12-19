use untitled_assistant::definitions::Restore;
use untitled_core::editor::session::Session;

use super::*;
use crate::context::Menu;

pub(super) fn links(skill: &SkillUse, kit: &Kit) -> El {
    let link = |label: String, resource: Option<String>| {
        let name = skill.name.clone();
        text(label.clone())
            .key(label)
            .font(kit.ty.ui_compact)
            .color(kit.c.border_focus)
            .self_end()
            .wrap_anywhere()
            .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                s.open_skill(&name, resource.as_deref(), tx);
            })
    };
    let mode = if skill.automatic { "Auto" } else { "Manual" };
    let mut list = col()
        .w_full()
        .child(link(format!("Skill: ${} · {mode}", skill.name), None));
    for path in &skill.resources {
        list = list.child(link(format!("Read: {path}"), Some(path.clone())));
    }
    list
}

fn check_saved(session: &Session, plan: &Restore) -> Result<(), String> {
    if session
        .tabs
        .iter()
        .any(|ed| ed.path == plan.path && ed.buffer.is_dirty())
    {
        return Err("Save or discard unsaved changes to ED.md before restoring.".into());
    }
    Ok(())
}

impl Workspace {
    pub(super) fn list_skills(&mut self) {
        let Some(chat) = &mut self.chat.0 else { return };
        let Some(defs) = &self.definitions else {
            chat.active.notice = "Cannot locate Ed directory".into();
            return;
        };
        if let Some(error) = defs.load_error() {
            chat.active.notice = error.to_owned();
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
            chat.active.notice = "No skills loaded".into();
        } else {
            chat.scroll_top = None;
            chat.screen = Screen::Skills { entries, selected: 0 };
        }
    }

    pub(super) fn open_skill(&mut self, name: &str, resource: Option<&str>, tx: &mut Tx) {
        if self.composing() || self.chat.prompt().is_some_and(Editor::has_japanese_preedit) {
            return;
        }
        let Some(chat) = &mut self.chat.0 else { return };
        let result = self
            .definitions
            .as_ref()
            .ok_or_else(|| "Cannot locate Ed directory".to_owned())
            .and_then(|defs| defs.skill_file(name, resource))
            .and_then(|path| self.session.get_mut().add(Some(path)).map_err(|e| e.to_string()));
        match result {
            Ok(()) => {
                chat.screen = Screen::Compose;
                self.focus_editor(tx);
            }
            Err(error) => chat.active.notice = error,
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
            Ok(plan) => self.editor_menu = Some(Menu::RestoreEd(plan)),
            Err(error) => chat.active.notice = error,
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
                for ed in session.tabs.iter_mut().filter(|ed| ed.path == plan.path) {
                    ed.reload_from_disk();
                }
                chat.clear_command();
                chat.active.notice = "Restored ED.md and reloaded definitions".into();
            }
            Err(error) => chat.active.notice = error,
        }
        self.changed(tx);
    }
}
