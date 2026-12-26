//! The session owns conversion state. Only the writer touches durable learning
//! after startup; network jobs wait on the writer, never on the editor.
use std::{
    io::{Error, ErrorKind, Result},
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    thread::{JoinHandle, spawn},
    time::Duration,
};

use untitled_ime::{DictionaryError, Engine, History, UserDictionary};
use untitled_store::ime::{LIMIT, PHRASE_LIMIT, Rows, Store};
use untitled_sync::ime::Snapshot;

use self::exchange::{exchange, read_dictionary};
use super::session::Session;

mod exchange;
#[cfg(test)]
mod tests;

pub(super) fn dictionary_error(error: DictionaryError) -> Error {
    match error {
        DictionaryError::InvalidLine { .. } => Error::new(ErrorKind::InvalidData, error),
        DictionaryError::InvalidWord => Error::other(error),
    }
}

#[derive(Default)]
pub(super) struct Input {
    pub engine: Engine,
    pub dictionary: Option<PathBuf>,
    pub generation: u64,
    submitted: u64,
    dictionary_version: u64,
    writer: Option<Writer>,
}

struct Writer {
    jobs: Sender<Job>,
    updates: Receiver<Update>,
    handle: Option<JoinHandle<()>>,
}

enum Job {
    Learn(Rows),
    Exchange(Option<Snapshot>, Sender<Result<(Snapshot, bool)>>),
    Reload,
    Dictionary(u64),
    Stop,
}

enum Update {
    Saved(u64),
    Reloaded(u64, Rows),
    Dictionary(u64, UserDictionary),
}

impl Input {
    pub fn open(session: &Path, dictionary: Option<PathBuf>) -> Self {
        let mut input = Self { dictionary: dictionary.clone(), ..Self::default() };
        let store = Store::open(session).ok().map(|(store, rows)| {
            input.engine.history = History::new(rows);
            store
        });
        if let Some(path) = &dictionary
            && let Ok(Some(text)) = read_dictionary(path)
        {
            let _ = input.engine.replace_dictionary(&text);
        }
        let session = session.to_owned();
        let (jobs, rx) = channel();
        let (tx, updates) = channel();
        let handle = spawn(move || run(&session, dictionary.as_deref(), store, &rx, &tx));
        input.writer = Some(Writer { jobs, updates, handle: Some(handle) });
        input
    }

    pub fn replace_dictionary(&mut self, text: &str) -> Result<()> {
        self.engine.replace_dictionary(text).map_err(dictionary_error)?;
        self.dictionary_version += 1;
        if let Some(writer) = &self.writer {
            let _ = writer.jobs.send(Job::Dictionary(self.dictionary_version));
        }
        Ok(())
    }

    pub fn persist(&mut self) {
        let changes = self.engine.history.take_changes();
        if !changes.is_empty()
            && let Some(writer) = &self.writer
            && writer.jobs.send(Job::Learn(changes)).is_ok()
        {
            self.submitted += 1;
        }
    }

    pub fn poll(&mut self) {
        let Some(writer) = &self.writer else { return };
        let mut stale = false;
        for update in writer.updates.try_iter() {
            match update {
                Update::Saved(n) => self.generation = n,
                Update::Reloaded(n, rows) => {
                    // A local confirmation may already be visible but still queued
                    // behind this merge. Read again after the writer catches up.
                    stale = n != self.submitted;
                    if !stale {
                        self.engine.history = History::new(rows);
                    }
                }
                Update::Dictionary(version, dictionary) => {
                    if version == self.dictionary_version {
                        self.engine.install_dictionary(dictionary);
                    }
                }
            }
        }
        if stale {
            let _ = writer.jobs.send(Job::Reload);
        }
    }

    fn jobs(&self) -> Result<Sender<Job>> {
        self.writer
            .as_ref()
            .map(|w| w.jobs.clone())
            .ok_or_else(|| Error::other("IME storage unavailable"))
    }
}

impl Session {
    pub(super) fn ime_exchange(
        &self,
        incoming: Option<Snapshot>,
    ) -> Result<impl FnOnce() -> Result<(Snapshot, bool)> + Send + use<>> {
        let jobs = self
            .ime
            .as_ref()
            .ok_or_else(|| Error::other("IME not initialized"))?
            .jobs()?;
        Ok(move || {
            let (tx, rx) = channel();
            jobs.send(Job::Exchange(incoming, tx))
                .map_err(|_| Error::other("IME writer stopped"))?;
            rx.recv().map_err(Error::other)?
        })
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.jobs.send(Job::Stop);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run(
    session: &Path,
    dictionary: Option<&Path>,
    mut store: Option<Store>,
    jobs: &Receiver<Job>,
    updates: &Sender<Update>,
) {
    let mut pending = Rows::default();
    let mut submitted = 0;
    let mut reload = store.is_none();
    let mut version = 0;
    let mut stamp = None;
    let mut dirty = true;
    loop {
        let mut job = match jobs.recv_timeout(Duration::from_millis(500)) {
            Ok(job) => Some(job),
            Err(RecvTimeoutError::Disconnected) => Some(Job::Stop),
            Err(RecvTimeoutError::Timeout) => None,
        };
        if let Some(Job::Learn(rows)) = &mut job {
            submitted += 1;
            pending.candidates.append(&mut rows.candidates);
            pending.boundaries.append(&mut rows.boundaries);
            pending.phrases.append(&mut rows.phrases);
            pending
                .candidates
                .drain(..pending.candidates.len().saturating_sub(LIMIT));
            pending
                .boundaries
                .drain(..pending.boundaries.len().saturating_sub(LIMIT));
            pending
                .phrases
                .drain(..pending.phrases.len().saturating_sub(PHRASE_LIMIT));
        }
        let saved = if pending.is_empty() {
            Ok(())
        } else {
            let db = match &mut store {
                Some(s) => Ok(s),
                None => Store::open(session).map(|(s, _)| store.insert(s)),
            };
            db.and_then(|s| s.learn(&pending)).map(|()| {
                pending = Rows::default();
                let _ = updates.send(Update::Saved(submitted));
            })
        };
        match job {
            Some(Job::Stop) => break,
            Some(Job::Exchange(remote, reply)) => {
                let result = saved.and_then(|()| {
                    let path = dictionary.ok_or_else(|| Error::other("No user dictionary path"))?;
                    exchange(session, path, remote)
                });
                if matches!(result, Ok((_, true))) {
                    reload = true;
                    dirty = true;
                }
                let _ = reply.send(result);
            }
            Some(Job::Reload) => reload = true,
            Some(Job::Dictionary(n)) => {
                version = n;
                dirty = true;
            }
            _ => {}
        }
        if reload
            && pending.is_empty()
            && let Ok((opened, rows)) = Store::open(session)
        {
            store = Some(opened);
            let _ = updates.send(Update::Reloaded(submitted, rows));
            reload = false;
        }
        if let Some(path) = dictionary {
            let next = path.metadata().ok().and_then(|m| Some((m.modified().ok()?, m.len())));
            if (dirty || stamp != next)
                && let Ok(text) = read_dictionary(path)
            {
                stamp = next;
                dirty = false;
                if let Ok(dictionary) = UserDictionary::parse(text.as_deref().unwrap_or_default()) {
                    let _ = updates.send(Update::Dictionary(version, dictionary));
                }
            }
        }
    }
}
