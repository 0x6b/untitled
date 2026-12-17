use untitled_core::editor::session::CheckpointSchedule;

use super::*;

pub(super) struct Autosave {
    _task: Task<()>,
    schedule: CheckpointSchedule,
}

impl Workspace {
    pub(super) fn changed(&mut self, cx: &mut Context<Self>) {
        self.session.active().check_image_label();
        let save = self.autosave.get_or_insert_with(|| {
            let task = cx.spawn(async |view, cx| {
                loop {
                    // GPUI starts a fresh interval after the previous write finishes.
                    cx.background_executor().timer(CheckpointSchedule::INTERVAL).await;
                    let Ok(Some(prepared)) = view.update(cx, |v, _| {
                        v.autosave.as_mut()?.schedule.clear();
                        Some(v.session.prepare_sqlite_checkpoint(&v.file))
                    }) else {
                        break;
                    };
                    let result = match prepared {
                        Ok(save) => cx.background_executor().spawn(async move { save() }).await,
                        Err(err) => Err(err),
                    };
                    let again = view.update(cx, |v, cx| {
                        if let Err(err) = result {
                            failure("session.checkpoint_failed", &err);
                            v.session.active().msg = format!("Session not saved: {err}");
                            cx.notify();
                        }
                        v.autosave.take_if(|save| !save.schedule.is_pending());
                        v.autosave.is_some()
                    });
                    if !matches!(again, Ok(true)) {
                        break;
                    }
                }
            });
            Autosave {
                _task: task,
                schedule: CheckpointSchedule::default(),
            }
        });
        save.schedule.schedule(Instant::now());
        cx.notify();
    }
    pub(super) fn checkpoint(&mut self, cx: &mut Context<Self>) -> bool {
        if self.sidebar.chat.as_mut().is_some_and(|chat| !chat.flush()) {
            self.session.active().msg = "Chat not saved".into();
            cx.notify();
            return false;
        }
        for editor in &mut self.session.tabs {
            editor.finish_image_label(false);
        }
        self.autosave.take();
        if let Err(e) = self.session.persist(&self.file) {
            failure("session.checkpoint_failed", &e);
            self.session.active().msg = format!("Session not saved: {e}");
            cx.notify();
            false
        } else {
            self.nes.shutdown();
            true
        }
    }
}
