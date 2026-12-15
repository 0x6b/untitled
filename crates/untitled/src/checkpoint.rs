use std::{
    io::{Error, Result},
    path::Path,
    thread::{JoinHandle, spawn},
    time::{Duration, Instant},
};

use untitled_core::editor::session::Session;
use untitled_host::runtime_log::failure;

const INTERVAL: Duration = Duration::from_millis(500);

pub(crate) struct Checkpoint {
    worker: Option<JoinHandle<Result<()>>>,
    deadline: Option<Instant>,
}

impl Checkpoint {
    pub(crate) fn new() -> Self {
        Self {
            worker: None,
            deadline: Some(Instant::now() + INTERVAL),
        }
    }

    pub(crate) fn schedule(&mut self) {
        self.deadline
            .get_or_insert_with(|| Instant::now() + INTERVAL);
    }

    pub(crate) fn clear_deadline(&mut self) {
        self.deadline = None;
    }

    pub(crate) fn timeout(&self) -> Option<Duration> {
        if self.worker.is_some() {
            Some(INTERVAL)
        } else {
            self.deadline
                .map(|due| due.saturating_duration_since(Instant::now()))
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
        if self.worker.is_none() && self.deadline.is_some_and(|due| Instant::now() >= due) {
            self.deadline = None;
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
