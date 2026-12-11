use std::{
    collections::HashMap,
    io::Error,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    },
    thread::Builder,
    time::{Duration, Instant},
};

use grep_matcher::Matcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::UTF8};
use ignore::WalkBuilder;
use unicode_segmentation::UnicodeSegmentation;

use super::Editor;

const MAX_HITS: usize = 1000;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

pub(super) struct Hit {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub label: String,
}

pub(super) struct Search {
    root: PathBuf,
    pending: Option<(Instant, String)>,
    job: Option<Job>,
    pub results: Vec<Hit>,
    pub status: &'static str,
}

struct Job {
    cancelled: Arc<AtomicBool>,
    results: Receiver<Hit>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Relaxed);
    }
}

impl Search {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            pending: None,
            job: None,
            results: Vec::new(),
            status: "Type text to search",
        }
    }

    pub fn query(&mut self, text: &str) {
        self.job = None;
        self.results.clear();
        self.pending = (!text.is_empty())
            .then(|| (Instant::now() + Duration::from_millis(85), text.to_owned()));
        self.status = if self.pending.is_some() { "Searching…" } else { "Type text to search" };
    }

    pub fn running(&self) -> bool {
        self.pending.is_some() || self.job.is_some()
    }

    pub fn poll(&mut self, tabs: &[Editor]) -> bool {
        if self.pending.as_ref().is_some_and(|(due, _)| Instant::now() >= *due) {
            let (_, query) = self.pending.take().unwrap();
            let root = self.root.clone();
            let open = tabs
                .iter()
                .filter(|e| e.path.starts_with(&root))
                .map(|e| (e.path.clone(), e.buffer.text.clone()))
                .collect();
            let (tx, results) = sync_channel(64);
            let cancelled = Arc::new(AtomicBool::new(false));
            let stop = cancelled.clone();
            if Builder::new()
                .spawn(move || scan(&root, &query, &open, &stop, &tx))
                .is_err()
            {
                self.status = "Could not start search";
                return true;
            }
            self.job = Some(Job { cancelled, results });
        }
        let Some(job) = &self.job else { return false };
        let before = self.results.len();
        for _ in 0..128 {
            match job.results.try_recv() {
                Ok(hit) => self.results.push(hit),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.job = None;
                    self.status = "No matching lines";
                    return true;
                }
            }
        }
        self.results.len() != before
    }
}

fn scan(
    root: &Path,
    query: &str,
    open: &HashMap<PathBuf, Arc<String>>,
    cancelled: &AtomicBool,
    tx: &SyncSender<Hit>,
) {
    let Ok(matcher) = RegexMatcherBuilder::new()
        .fixed_strings(true)
        .case_smart(true)
        .build(query)
    else {
        return;
    };
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(0))
        .heap_limit(Some(MAX_FILE_BYTES as usize * 2))
        .build();
    let mut count = 0;
    for entry in WalkBuilder::new(root)
        .require_git(false)
        .sort_by_file_path(Path::cmp)
        .build()
        .flatten()
    {
        if count == MAX_HITS || cancelled.load(Relaxed) {
            break;
        }
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace(char::is_control, "�");
        let sink = UTF8(|number, content: &str| {
            if cancelled.load(Relaxed) {
                return Ok(false);
            }
            let Some(m) = matcher.find(content.as_bytes()).map_err(Error::other)? else {
                return Ok(true);
            };
            let at = m.start();
            let column = content
                .grapheme_indices(true)
                .take_while(|&(i, _)| i <= at)
                .count()
                .saturating_sub(1);
            let snippet: String = content[content.floor_char_boundary(at.saturating_sub(48))..]
                .trim()
                .chars()
                .take(120)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            let label = format!("{relative}:{number}:{}  ·  {snippet}", column + 1);
            if tx
                .send(Hit {
                    path: path.to_owned(),
                    line: number as usize - 1,
                    column,
                    label,
                })
                .is_err()
            {
                return Ok(false);
            }
            count += 1;
            Ok(count < MAX_HITS)
        });
        if let Some(text) = open.get(path) {
            let _ = searcher.search_slice(&matcher, text.as_bytes(), sink);
        } else if entry.metadata().is_ok_and(|m| m.len() <= MAX_FILE_BYTES) {
            let _ = searcher.search_path(&matcher, path, sink);
        }
    }
}
