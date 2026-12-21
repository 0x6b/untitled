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
}
