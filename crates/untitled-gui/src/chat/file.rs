use std::{path::PathBuf, rc::Rc};

use io::Result;
use rune_kit::{Button, ControlSize};
use untitled_core::editor::{
    DocumentId,
    session::{FileOperation, PendingFileOperation, WorkspaceId},
};

use super::*;

pub(crate) struct FileProposal {
    pending: PendingFileOperation,
    workspace: WorkspaceId,
    document: DocumentId,
    path: PathBuf,
    visible: Rc<Cell<bool>>,
}

impl FileProposal {
    pub fn prepare(session: &mut Session, operation: FileOperation) -> Result<Self> {
        Ok(Self {
            pending: session.prepare_file_operation(operation)?,
            workspace: session.workspace_id().clone(),
            document: session.active().buffer.document_id().clone(),
            path: session.active().path.clone(),
            visible: Rc::default(),
        })
    }

    fn apply(self, session: &mut Session) -> Result<String> {
        if session.workspace_id() != &self.workspace
            || session.active().buffer.document_id() != &self.document
            || session.active().path != self.path
        {
            return Err(Error::other("Workspace or tab changed. Ask Ed to try again."));
        }
        let notice = match self.pending.operation() {
            FileOperation::Create { path, .. } => format!("Created {path}"),
            FileOperation::Move { path, .. } => format!("Moved to {path}"),
            FileOperation::SaveScratch { path, .. } => format!("Saved {path}"),
        };
        session.apply_file_operation(self.pending)?;
        Ok(notice)
    }

    fn action(&self) -> &'static str {
        match self.pending.operation() {
            FileOperation::Create { .. } => "Create file",
            FileOperation::Move { .. } => "Move file",
            FileOperation::SaveScratch { .. } => "Save scratch",
        }
    }

    pub(super) fn card(&self, kit: &Kit, font: f32, height: f32) -> El {
        let label = |s: String| {
            text(s)
                .w_full()
                .wrap_anywhere()
                .font(kit.ty.ui)
                .color(kit.c.text_base)
        };
        let (path, contents) = match self.pending.operation() {
            FileOperation::Create { path, text } => (path, Some(text.as_str())),
            FileOperation::SaveScratch { path, text } => (path, Some(text.as_str())),
            FileOperation::Move { path, .. } => (path, None),
        };
        let mut body = col()
            .key("file-preview")
            .w_full()
            .max_h((height * 0.35).min(190.))
            .gap(4.)
            .px(8.)
            .py(4.)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(label(self.action().into()).font(TextStyle { weight: 700., ..kit.ty.ui }));
        if let WorkspaceId::Project(root) = &self.workspace {
            body = body.child(
                label(root.display().to_string())
                    .font(kit.ty.ui_compact.mono())
                    .color(kit.c.text_muted),
            );
        }
        if let FileOperation::Move { from, .. } = self.pending.operation() {
            body = body.child(label(format!("From: {from}")).font(kit.ty.ui.mono()));
        }
        body = body.child(label(format!("To: {path}")).font(kit.ty.ui.mono()));
        if let Some(contents) = contents {
            let preview = if contents.is_empty() {
                label("Empty file".into()).color(kit.c.text_muted)
            } else {
                label(contents.to_owned()).font(TextStyle::new(font, 400.).mono())
            };
            body = body.child(
                col()
                    .w_full()
                    .padding(6.)
                    .radius(5.)
                    .fill(kit.c.layer_01)
                    .child(preview),
            );
        }
        col()
            .key("file-proposal")
            .w_full()
            .radius(9.)
            .clip_rounded(9.)
            .border(1., kit.c.border_muted)
            .fill(side_background(kit))
            .child(body.scroll_bar(kit))
            .child(self.footer(kit))
    }

    fn footer(&self, kit: &Kit) -> El {
        let button = |label: &'static str, approve| {
            let token = self.visible.clone();
            Button::new(label)
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                    if s.decide_file(approve, Some(&token)) {
                        s.changed(tx);
                    }
                })
                .build(kit)
                .key(label)
        };
        // Ed may collapse on resize even when the panel is still enabled.
        let visible = self.visible.clone();
        let mounted = visible.clone();
        row()
            .key(format!("file-footer-{:p}", Rc::as_ptr(&visible)))
            .on_visible_any(move |on, _| visible.set(on))
            .on_unmount_any(move |_| mounted.set(false))
            .gap(6.)
            .px(9.)
            .pb(6.)
            .child(button("Decline", false))
            .child(button(self.action(), true))
    }
}

impl Workspace {
    pub(crate) fn decide_file(&mut self, approve: bool, clicked: Option<&Rc<Cell<bool>>>) -> bool {
        if !self.panels.ed
            || self.composing()
            || self.session.get_mut().active().has_japanese_preedit()
        {
            return false;
        }
        let Some(side) = &mut self.chat.0 else { return false };
        if side.prompt.has_japanese_preedit() {
            return false;
        }
        let chat = &mut side.chats.active;
        let Some(proposal) = chat.view.file.take_if(|p| {
            p.visible.get() && clicked.is_none_or(|token| Rc::ptr_eq(token, &p.visible))
        }) else {
            return false;
        };
        chat.notice = if approve {
            proposal
                .apply(self.session.get_mut())
                .unwrap_or_else(|e| e.to_string())
        } else {
            "File operation declined".into()
        };
        true
    }
}
