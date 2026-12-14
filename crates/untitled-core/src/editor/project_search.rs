use std::{
    mem::take,
    path::PathBuf,
    sync::mpsc::TryRecvError,
    time::{Duration, Instant},
};

use helix_core::Position;
use untitled_search::{Hit, Job};

use super::Editor;

enum State {
    Idle(&'static str),
    Pending { due: Instant, query: String },
    Running(Job),
}

pub(super) struct Search {
    root: PathBuf,
    state: State,
    pub results: Vec<(PathBuf, Position)>,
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

    pub fn poll(&mut self, tabs: &[Editor], mut push: impl FnMut(String)) -> bool {
        if let State::Pending { due, query } = &mut self.state {
            if Instant::now() < *due {
                return false;
            }
            let buffers = tabs.iter().map(|e| (e.path.as_path(), &e.buffer.text));
            let Ok(job) = Job::start(self.root.clone(), take(query), buffers) else {
                self.state = State::Idle("Could not start search");
                return true;
            };
            self.state = State::Running(job);
        }
        let State::Running(job) = &self.state else {
            return false;
        };
        let before = self.results.len();
        for _ in 0..128 {
            match job.try_recv() {
                Ok(Hit {
                    path,
                    line,
                    column,
                    snippet,
                }) => {
                    let relative = path
                        .strip_prefix(&self.root)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .replace(char::is_control, "�");
                    push(format!(
                        "{relative}:{}:{}  ·  {snippet}",
                        line + 1,
                        column + 1
                    ));
                    self.results.push((path, Position::new(line, column)));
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
