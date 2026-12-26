use std::{
    io::{Error, Result},
    path::Path,
    thread::{JoinHandle, spawn},
    time::{Duration, Instant},
};

use untitled_app::editor::session::{CheckpointSchedule, Session};
use untitled_host::runtime_log::failure;

#[derive(Default)]
pub(crate) struct Checkpoint {
    worker: Option<JoinHandle<Result<()>>>,
    schedule: CheckpointSchedule,
}

impl Drop for Checkpoint {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Checkpoint {
    pub(crate) fn new() -> Self {
        let mut checkpoint = Self::default();
        checkpoint.schedule();
        checkpoint
    }

    pub(crate) fn schedule(&mut self) {
        self.schedule.schedule(Instant::now());
    }

    pub(crate) fn clear_deadline(&mut self) {
        self.schedule.clear();
    }

    pub(crate) fn timeout(&self) -> Option<Duration> {
        if self.worker.is_some() {
            Some(CheckpointSchedule::INTERVAL)
        } else {
            self.schedule.delay(Instant::now())
        }
    }

    pub(crate) fn update(&mut self, session: &mut Session, file: &Path) {
        if self.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            let result = self
                .worker
                .take()
                .unwrap()
                .join()
                .unwrap_or_else(|_| Err(Error::other("Checkpoint worker stopped")));
            session.apply_checkpoint_commits();
            if let Err(err) = result {
                session.checkpoint_failed(&err, failure);
            }
        }
        if self.worker.is_none()
            && let Some(save) = self.schedule.prepare_due(session, file)
        {
            match save {
                Ok(save) => self.worker = Some(spawn(save)),
                Err(err) => session.checkpoint_failed(&err, failure),
            }
        }
    }
}
