use std::{
    thread::{JoinHandle, spawn},
    time::Instant,
};

use untitled_app::editor::{TextVersion, session::CheckpointSchedule};
use untitled_host::runtime_log::failure;

use super::Workspace;

#[derive(Default)]
pub(super) struct Checkpoint {
    schedule: CheckpointSchedule,
    saving: bool,
    worker: Option<JoinHandle<()>>,
    stamp: Option<(TextVersion, bool)>,
}

impl Drop for Checkpoint {
    fn drop(&mut self) {
        // The write must finish before main stops MCP and the database.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Workspace {
    pub(super) fn schedule_checkpoint(&mut self) {
        if !self.file.as_os_str().is_empty() {
            self.checkpoint.schedule.schedule(Instant::now());
            self.save_later();
        }
    }

    fn finish_checkpoint(&mut self) {
        self.checkpoint.saving = false;
        self.save_later();
    }

    fn save_later(&mut self) {
        if self.checkpoint.saving || !self.checkpoint.schedule.is_pending() {
            return;
        }
        let handle = self.handle.clone();
        let timer = rune::task::spawn_after("checkpoint", CheckpointSchedule::INTERVAL, move || {
            handle.update_if(|s, _| {
                let Some(save) = s.checkpoint.schedule.prepare_due(s.session.get_mut(), &s.file)
                else {
                    s.finish_checkpoint();
                    return false;
                };
                let handle = s.handle.clone();
                let session = s.session.get_mut();
                s.checkpoint.stamp =
                    (session.in_project() && !session.tabs.is_empty()).then(|| {
                        let buffer = &session.active().buffer;
                        (buffer.text_version().clone(), buffer.is_dirty())
                    });
                s.checkpoint.worker = Some(spawn(move || {
                    let result = save.and_then(|write| write());
                    handle.update_if(move |s, _| {
                        s.session.get_mut().apply_checkpoint_commits();
                        s.finish_checkpoint();
                        if let Err(e) = result {
                            s.session.get_mut().checkpoint_failed(&e, failure);
                            return true;
                        }
                        let session = s.session.get_mut();
                        if s.panels.history
                            && !session.tabs.is_empty()
                            && let Some((version, dirty)) = s.checkpoint.stamp.take()
                            && let buffer = &session.active().buffer
                            && dirty == buffer.is_dirty()
                            && &version == buffer.text_version()
                        {
                            s.load_local_history(true);
                        }
                        false
                    });
                }));
                false
            });
        });
        match timer {
            Ok(()) => self.checkpoint.saving = true,
            Err(e) => self.session.get_mut().checkpoint_failed(&e, failure),
        }
    }
}
