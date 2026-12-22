#[cfg(test)]
use std::fs::write;
use std::{
    cell::LazyCell,
    collections::HashMap,
    io::{Error, Result},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::UTF8};
use ignore::WalkBuilder;
#[cfg(test)]
use tempfile::tempdir;
use unicode_segmentation::UnicodeSegmentation;

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Zero-based line and grapheme column in the searched text.
#[derive(Clone)]
pub struct Hit {
    pub path: Arc<Path>,
    pub line: usize,
    pub column: usize,
    pub snippet: String,
    /// UTF-8 byte range after trimming, clipping and replacing control characters.
    pub highlight: Range<usize>,
}

pub struct Literal(RegexMatcher);

impl Literal {
    pub fn new(query: &str) -> Result<Self> {
        RegexMatcherBuilder::new()
            .fixed_strings(true)
            .case_smart(true)
            .build(query)
            .map(Self)
            .map_err(Error::other)
    }
    pub fn find(&self, text: &str) -> Option<Range<usize>> {
        self.0.find(text.as_bytes()).unwrap().map(|m| m.start()..m.end())
    }
}

impl Hit {
    pub fn matched(path: Arc<Path>, line: usize, content: &str, range: Range<usize>) -> Self {
        let at = range.start;
        let column = content
            .grapheme_indices(true)
            .take_while(|&(i, _)| i <= at)
            .count()
            .saturating_sub(1);
        let context = content[content.floor_char_boundary(at.saturating_sub(48))..].trim_start();
        let start = content.len() - context.len();
        let context = context.trim_end();
        const LIMIT: usize = 120;
        let mut snippet = String::with_capacity(context.len().min(LIMIT));
        let mut highlight = 0..0;
        for (i, c) in context.char_indices().take(LIMIT) {
            snippet.push(if c.is_control() { ' ' } else { c });
            if start + i < at {
                highlight.start = snippet.len();
            }
            if start + i < range.end {
                highlight.end = snippet.len();
            }
        }
        Self { path, line, column, snippet, highlight }
    }
}

pub fn scan(
    root: &Path,
    query: &str,
    open: &HashMap<PathBuf, Arc<String>>,
    cancelled: &AtomicBool,
    mut send: impl FnMut(Hit) -> bool,
) -> Result<()> {
    let matcher = Literal::new(query)?;
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(0))
        .heap_limit(Some(MAX_FILE_BYTES as usize * 2))
        .build();
    let mut running = true;
    let mut remaining: Vec<_> = open.keys().filter(|p| p.starts_with(root)).collect();
    root.read_dir()?;
    for entry in WalkBuilder::new(root)
        .require_git(false)
        .sort_by_file_path(Path::cmp)
        .build()
        .flatten()
    {
        if !running || cancelled.load(Relaxed) {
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
            let Some(m) = matcher.find(content) else {
                return Ok(true);
            };
            running = send(Hit::matched(Arc::clone(&shared_path), number as usize - 1, content, m));
            Ok(running)
        });
        if let Some(text) = open.get(path) {
            remaining.retain(|p| *p != path);
            let _ = searcher.search_slice(&matcher.0, text.as_bytes(), sink);
        } else if entry.metadata().is_ok_and(|m| m.len() <= MAX_FILE_BYTES) {
            let _ = searcher.search_path(&matcher.0, path, sink);
        }
    }
    // A new or ignored file can still have a live tab in this workspace.
    for path in remaining {
        let shared = Arc::<Path>::from(path.as_path());
        for (line, content) in open[path].lines().enumerate() {
            if !running || cancelled.load(Relaxed) {
                return Ok(());
            }
            if let Some(at) = matcher.find(content) {
                running = send(Hit::matched(shared.clone(), line, content, at));
            }
        }
    }
    Ok(())
}

#[test]
fn searches_in_path_order_with_live_text_and_a_global_limit() -> Result<()> {
    let dir = tempdir()?;
    let first = dir.path().join("a");
    let second = dir.path().join("b");
    write(&second, "[猫]\n".repeat(1100))?;
    write(&first, "stale")?;
    let live = Arc::new("e\u{301}犬[猫]".to_owned());
    let mut hits = Vec::new();
    scan(
        dir.path(),
        "[猫]",
        &HashMap::from([(first.clone(), live)]),
        &AtomicBool::new(false),
        |hit| {
            hits.push(hit);
            hits.len() < 1000
        },
    )?;
    assert_eq!(hits.len(), 1000);
    assert_eq!(hits[0].path.as_ref(), first);
    assert_eq!((hits[0].line, hits[0].column), (0, 2));
    assert_eq!(&hits[0].snippet[hits[0].highlight.clone()], "[猫]");
    assert_eq!(hits[999].path.as_ref(), second);
    assert!(Arc::ptr_eq(&hits[1].path, &hits[999].path));
    assert_eq!(hits[999].line, 998);
    Ok(())
}
