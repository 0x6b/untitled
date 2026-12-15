use std::{
    io::{Error, Result},
    path::Path,
    thread::{JoinHandle, spawn},
    time::{Duration, Instant},
};

use untitled_core::editor::session::{CheckpointSchedule, Session};
use untitled_host::runtime_log::failure;

#[derive(Default)]
pub(crate) struct Checkpoint {
    worker: Option<JoinHandle<Result<()>>>,
    schedule: CheckpointSchedule,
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
            if let Err(err) = result {
                failure("session.checkpoint_failed", &err);
                session.active().msg = format!("Session not saved: {err}");
            }
        }
        if self.worker.is_none() && self.schedule.take_due(Instant::now()) {
            match session.prepare_sqlite_checkpoint(file) {
                Ok(save) => self.worker = Some(spawn(save)),
                Err(err) => {
                    failure("session.checkpoint_failed", &err);
                    session.active().msg = format!("Session not saved: {err}");
                }
            }
        }
    }
}
