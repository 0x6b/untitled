use std::{
    io::{Error, Result},
    ops::Range,
    path::Path,
    sync::Arc,
};

use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use unicode_segmentation::UnicodeSegmentation;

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
    pub fn regex(&self) -> &RegexMatcher {
        &self.0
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
