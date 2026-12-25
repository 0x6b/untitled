use std::ops::Range;

use pulldown_cmark::{Event, Parser, Tag};
use untitled_app::editor::{Editor, TextVersion, is_markdown};
use untitled_markdown::{front_matter_end, markdown_options};

use super::grid::{Grid, Item, TIPS};
use crate::{DocumentId, Mode};

pub(super) struct Source {
    document: DocumentId,
    version: TextVersion,
    range: Range<usize>,
    insert: bool,
}

pub(super) struct Change {
    pub edit: Option<(Range<usize>, String)>,
    pub caret: usize,
    pub cache: Option<Vec<u8>>,
}

impl Source {
    pub fn open(ed: &Editor) -> Result<(Self, Option<String>), &'static str> {
        if ed.mode() != Mode::Normal
            || ed.reading
            || ed.has_japanese_preedit()
            || ed.buffer.spans.ranges.len() > 1
            || (!ed.path.as_os_str().is_empty() && !is_markdown(&ed.path))
        {
            return Err("Use a single cursor in Markdown source.");
        }
        let md = ed.buffer.text();
        let head = ed.buffer.head();
        let base = front_matter_end(md).unwrap_or(0);
        if head < base {
            return Err("Move outside the front matter.");
        }
        let start = md[..head].rfind('\n').map_or(0, |i| i + 1);
        let end = md[head..].find('\n').map_or(md.len(), |i| head + i + 1);
        let at = if md[start..end].trim().is_empty() { start } else { end };
        let mut target = Self {
            document: ed.buffer.document_id().clone(),
            version: ed.buffer.text_version().clone(),
            range: at..at,
            insert: true,
        };
        for r in Self::blocks(md, base) {
            if !(r.contains(&head) || head == r.end && !md[r.clone()].ends_with('\n')) {
                continue;
            }
            let (range, body) = Self::body(md, r)?;
            target.range = range;
            target.insert = false;
            return Ok((target, (!body.trim().is_empty()).then_some(body)));
        }
        Ok((target, None))
    }

    fn blocks(md: &str, base: usize) -> impl Iterator<Item = Range<usize>> + '_ {
        Parser::new_ext(&md[base..], markdown_options()).into_offset_iter().filter_map(
            move |(event, r)| {
                matches!(event, Event::Start(Tag::CodeBlock(_)))
                    .then_some(r.start + base..r.end + base)
            },
        )
    }

    fn body(md: &str, r: Range<usize>) -> Result<(Range<usize>, String), &'static str> {
        let (first, rest) = md[r.clone()].split_once('\n').ok_or("Use a closed text fence.")?;
        if !matches!(first.trim_end(), "```text" | "```")
            || !md[..r.start].ends_with('\n') && r.start != 0
            || rest.lines().last().map(str::trim) != Some("```")
        {
            return Err("Use a top-level text fence.");
        }
        let start = r.start + first.len() + 1;
        let close = rest.trim_end().rfind('\n').map_or(0, |i| i + 1);
        Ok((start..start + close, rest[..close].replace("\r\n", "\n")))
    }

    pub fn candidates(md: &str) -> impl Iterator<Item = (usize, String)> + '_ {
        Self::blocks(md, front_matter_end(md).unwrap_or(0)).filter_map(|r| {
            let at = r.start;
            let (_, body) = Self::body(md, r).ok()?;
            (!body.trim().is_empty()).then_some((at, body))
        })
    }

    pub fn restore(body: &str, data: &[u8]) -> Option<Vec<Item>> {
        let mut items = serde_json::from_slice::<Vec<Item>>(data).ok()?;
        if items.iter().any(|it| it.tips.iter().any(|&t| t >= TIPS.len())) {
            return None;
        }
        let grid = Grid::render(&items);
        if grid.error.is_some() || grid.source() != body {
            return None;
        }
        grid.pin(&mut items);
        Some(items)
    }

    pub fn prepare(&self, ed: &Editor, body: &str, items: &[Item]) -> Result<Change, &'static str> {
        if ed.buffer.document_id() != &self.document
            || ed.buffer.text_version() != &self.version
            || ed.mode() != Mode::Normal
            || ed.reading
        {
            return Err("Source changed. Cancel and reopen the diagram.");
        }
        if body.lines().any(|l| {
            let s = l.trim();
            s.len() >= 3 && s.bytes().all(|b| b == b'`')
        }) {
            return Err("Remove the closing fence from the diagram.");
        }
        let md = ed.buffer.text();
        let mut text = if self.insert {
            let prefix = if self.range.start > 0 && !md[..self.range.start].ends_with('\n') {
                "\n"
            } else {
                ""
            };
            format!("{prefix}```text\n{body}```\n")
        } else {
            body.to_owned()
        };
        if md.contains("\r\n") {
            text = text.replace('\n', "\r\n");
        }
        let caret = self.range.start + if self.insert { text.find('`').unwrap() } else { 0 };
        Ok(Change {
            edit: (md[self.range.clone()] != text).then_some((self.range.clone(), text)),
            caret,
            cache: serde_json::to_vec(items).ok(),
        })
    }
}
