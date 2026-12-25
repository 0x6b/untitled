use rune::{QuitResponse, Tx};
use untitled_app::editor::session::{LastTab, WorkspaceId};

use super::Workspace;
use crate::{context::Menu, review::Review};

impl Workspace {
    fn flush_before_close(&mut self) -> bool {
        if self.chat_flush() {
            return true;
        }
        self.session.get_mut().active().msg = "Chat not saved".into();
        false
    }

    pub(crate) fn close_project(&mut self, confirmed: bool, tx: &mut Tx) {
        if self.session.get_mut().project_root().is_none()
            && !matches!(self.current, WorkspaceId::Remote { .. })
        {
            self.session.get_mut().active().msg = "No folder open".into();
            return;
        }
        if self.project_chat_busy()
            || self.session.get_mut().tabs.iter().any(|e| {
                self.reviews
                    .borrow()
                    .get(e.buffer.document_id())
                    .is_some_and(Review::busy)
            })
        {
            self.session.get_mut().active().msg =
                "Finish Ed or Review first, or switch workspaces instead".into();
            return;
        }
        if !confirmed && self.terminal.get_mut().has_live_shell() {
            self.editor_menu = Some(Menu::CloseFolder(self.current.clone()));
            return;
        }
        if !self.flush_before_close() {
            return;
        }
        let session = self.session.get_mut();
        if let Err(err) = session.close_folder() {
            session.active().msg = format!("Close failed: {err}");
            return;
        }
        self.reviews
            .get_mut()
            .retain(|id, _| session.all_tabs().any(|e| e.buffer.document_id() == id));
        self.previews = Default::default();
        self.panes = Default::default();
        self.images = Default::default();
        self.focus_editor(tx);
        let previous = self.current.clone();
        self.changed(tx);
        self.inactive.remove(&previous);
    }

    pub(crate) fn close(&mut self, index: usize, last: LastTab, tx: &mut Tx) {
        if !self.flush_before_close() {
            return;
        }
        self.refresh_ed();
        let session = self.session.get_mut();
        session.tabs[index].finish_image_label(false);
        let id = session.tabs[index].buffer.document_id().clone();
        if let Err(e) = session.close_tab_at(index, &self.file, last) {
            session.active().msg = e.to_string();
        } else {
            self.tab_order.forget(&id);
            self.reviews.get_mut().remove(&id);
            if session.tabs.is_empty() && session.workspace_id() != &WorkspaceId::EdSkills {
                tx.quit();
            } else {
                self.focus_editor(tx);
            }
        }
    }

    pub(super) fn quit(&mut self, _: &mut Tx) -> QuitResponse {
        if !self.flush_before_close() {
            return QuitResponse::Defer;
        }
        let session = self.session.get_mut();
        for ed in session.all_tabs_mut() {
            ed.finish_image_label(false);
        }
        if let Err(e) = session.persist(&self.file) {
            session.active().msg = e.to_string();
            return QuitResponse::Defer;
        }
        self.nes.shutdown();
        QuitResponse::Quit
    }
}
