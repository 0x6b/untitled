use std::{
    mem::take,
    path::{Path, PathBuf},
    sync::{Arc, mpsc::TryRecvError},
    time::{Duration, Instant},
};

use helix_core::Position;
use untitled_search::{Hit, Job};

enum State {
    Idle(&'static str),
    Pending { due: Instant, query: String },
    Running { job: Job, relative: String },
}

pub(super) struct Search {
    root: PathBuf,
    state: State,
    pub results: Vec<SearchResult>,
}

pub(super) struct SearchResult {
    pub path: Arc<Path>,
    pub position: Position,
    pub label: String,
    pub snippet_start: usize,
    pub highlight: std::ops::Range<usize>,
}

impl Search {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            state: State::Idle("Type text to search"),
            results: Vec::new(),
        }
    }

    pub fn query(&mut self, text: &str) {
        self.results.clear();
        self.state = if text.is_empty() {
            State::Idle("Type text to search")
        } else {
            State::Pending {
                due: Instant::now() + Duration::from_millis(85),
                query: text.to_owned(),
            }
        };
    }

    pub fn running(&self) -> bool {
        !matches!(self.state, State::Idle(_))
    }

    pub fn status(&self) -> &'static str {
        match self.state {
            State::Idle(message) => message,
            _ => "Searching…",
        }
    }

    pub fn poll<'a>(&mut self, buffers: impl Iterator<Item = (&'a Path, &'a Arc<String>)>) -> bool {
        if let State::Pending { due, query } = &mut self.state {
            if Instant::now() < *due {
                return false;
            }
            let Ok(job) = Job::start(self.root.clone(), take(query), buffers) else {
                self.state = State::Idle("Could not start search");
                return true;
            };
            self.state = State::Running { job, relative: String::new() };
        }
        let State::Running { job, relative } = &mut self.state else {
            return false;
        };
        let before = self.results.len();
        for _ in 0..128 {
            match job.try_recv() {
                Ok(Hit { path, line, column, snippet, highlight }) => {
                    if self.results.last().is_none_or(|last| !Arc::ptr_eq(&last.path, &path)) {
                        *relative = path
                            .strip_prefix(&self.root)
                            .unwrap_or(&path)
                            .to_string_lossy()
                            .replace(char::is_control, "�");
                    }
                    let mut label = format!("{relative}:{}:{}  ·  ", line + 1, column + 1);
                    let snippet_start = label.len();
                    label.push_str(&snippet);
                    self.results.push(SearchResult {
                        path,
                        position: Position::new(line, column),
                        label,
                        snippet_start,
                        highlight,
                    });
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.state = State::Idle("No matching lines");
                    return true;
                }
            }
        }
        self.results.len() != before
    }
}
