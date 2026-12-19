#[cfg(test)]
use std::fs::write;
use std::{
    cell::LazyCell,
    collections::HashMap,
    io::{Error, Result},
    ops::Range,
    path::{Path, PathBuf},
    result,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    },
    thread::Builder,
};

use grep_matcher::Matcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::UTF8};
use ignore::WalkBuilder;
#[cfg(test)]
use tempfile::tempdir;
use unicode_segmentation::UnicodeSegmentation;

const MAX_HITS: usize = 1000;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Zero-based line and grapheme column in the searched text.
pub struct Hit {
    pub path: Arc<Path>,
    pub line: usize,
    pub column: usize,
    pub snippet: String,
    /// UTF-8 byte range after trimming, clipping and replacing control characters.
    pub highlight: Range<usize>,
}

/// Dropping a job cancels the scan and releases a blocked sender.
pub struct Job {
    cancelled: Arc<AtomicBool>,
    results: Receiver<Hit>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Relaxed);
    }
}

impl Job {
    pub fn start<'a>(
        root: PathBuf,
        query: String,
        buffers: impl IntoIterator<Item = (&'a Path, &'a Arc<String>)>,
    ) -> Result<Self> {
        let open = buffers
            .into_iter()
            .filter(|(path, _)| path.starts_with(&root))
            .map(|(path, text)| (path.to_owned(), text.clone()))
            .collect();
        let (tx, results) = sync_channel(64);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        Builder::new().spawn(move || scan(&root, &query, &open, &stop, &tx))?;
        Ok(Self { cancelled, results })
    }

    pub fn try_recv(&self) -> result::Result<Hit, TryRecvError> {
        self.results.try_recv()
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
        let shared_path = LazyCell::new(|| Arc::<Path>::from(path));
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
            let context = &content[content.floor_char_boundary(at.saturating_sub(48))..];
            let start = content.len() - context.trim_start().len();
            let mut snippet = String::new();
            let mut highlight = 0..0;
            for (i, c) in context.trim().char_indices().take(120) {
                snippet.push(if c.is_control() { ' ' } else { c });
                if start + i < at {
                    highlight.start = snippet.len();
                }
                if start + i < m.end() {
                    highlight.end = snippet.len();
                }
            }
            if tx
                .send(Hit {
                    path: Arc::clone(&shared_path),
                    line: number as usize - 1,
                    column,
                    snippet,
                    highlight,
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

#[test]
fn searches_in_path_order_with_live_text_and_a_global_limit() -> Result<()> {
    let dir = tempdir()?;
    let first = dir.path().join("a");
    let second = dir.path().join("b");
    write(&second, "[猫]\n".repeat(1100))?;
    write(&first, "stale")?;
    let live = Arc::new("e\u{301}犬[猫]".to_owned());
    let job = Job::start(dir.path().into(), "[猫]".into(), [(first.as_path(), &live)])?;
    let hits: Vec<_> = job.results.iter().collect();
    assert_eq!(hits.len(), 1000);
    assert_eq!(hits[0].path.as_ref(), first);
    assert_eq!((hits[0].line, hits[0].column), (0, 2));
    assert_eq!(&hits[0].snippet[hits[0].highlight.clone()], "[猫]");
    assert_eq!(hits[999].path.as_ref(), second);
    assert!(Arc::ptr_eq(&hits[1].path, &hits[999].path));
    assert_eq!(hits[999].line, 998);
    Ok(())
}
