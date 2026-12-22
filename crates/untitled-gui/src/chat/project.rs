use rune::Link;

use super::*;

impl Workspace {
    pub(super) fn project_pending(&self, thread: i64) -> bool {
        self.pending_message(thread).is_some()
    }

    fn pending_message(&self, thread: i64) -> Option<(i64, usize)> {
        let reviews = self.reviews.borrow();
        self.project_reviews
            .iter()
            .filter_map(|(&key, project)| {
                (key.0 == thread && project.pending(&reviews)).then_some(key)
            })
            .max()
    }

    pub(crate) fn pending_chat_review(&self) -> Option<(i64, usize)> {
        let side = self.chat.0.as_ref()?;
        let chat = &side.chats.active;
        if side.chats.detached() || chat.running() || chat.thread.btw.is_some() {
            return None;
        }
        self.pending_message(chat.thread.id)
    }

    pub(super) fn project_progress(&self, side: &Sidebar, index: usize, kit: &Kit) -> Option<El> {
        let chat = &side.chats.active;
        let key = (chat.thread.id, index);
        if side.chats.detached()
            || chat.thread.btw.is_some()
            || chat.running() && index + 1 == chat.thread.messages.len()
        {
            return None;
        }
        let project = self.project_reviews.get(&key)?;
        let mut group = col().gap(3.).w_full();
        let link = |label: String, path: Option<String>| {
            text(label.clone())
                .link(Link::new(0..label.len(), label))
                .color(kit.c.border_focus)
                .on_link(move |s: &mut Workspace, _, tx| {
                    if s.composing() || s.chat.prompt().is_some_and(Editor::has_japanese_preedit) {
                        return;
                    }
                    s.focus_editor(tx);
                    if let Some(path) = &path {
                        s.visit_project_review(key, Some(path), true);
                    } else {
                        s.return_from_review(key);
                    }
                    s.changed(tx);
                })
        };
        for (path, count, stale) in project.progress(&self.reviews.borrow()) {
            let status = if stale {
                "Recheck".into()
            } else if count == 0 {
                "Done".into()
            } else {
                format!("{count} pending")
            };
            let name = if !stale && count > 0 {
                link(path.clone(), Some(path.clone())).key(format!("review-file-{index}-{path}"))
            } else {
                text(path.clone()).color(kit.c.text_muted)
            };
            let line = row()
                .items_center()
                .gap(6.)
                .w_full()
                .py(2.)
                .child(name.font(kit.ty.ui.mono()).min_w(0.).shrink().truncate())
                .child(el().grow(1.))
                .child(text(status).font(kit.ty.ui_compact).color(kit.c.text_muted))
                .help(path);
            group = group.child(line);
        }
        if let Some(origin) = project.origin(&self.session.borrow()) {
            group = group.child(
                link(format!("↩ {origin}"), None)
                    .font(kit.ty.ui_compact)
                    .self_start()
                    .truncate()
                    .help("Return to the starting position")
                    .key(format!("review-return-{index}")),
            );
        }
        Some(group)
    }
}
