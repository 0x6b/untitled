use alloc::{borrow::Cow, format, string::String, vec::Vec};
use core::ops::Range;

use pulldown_cmark::{Event, Parser, Tag};
use untitled_markdown::{front_matter_end, markdown_options};

use crate::{Grid, Item, TIPS};

pub enum Source {
    Insert(usize),
    Replace(Range<usize>),
}

pub struct Change {
    pub edit: Option<(Range<usize>, String)>,
    pub caret: usize,
    pub cache: Option<Vec<u8>>,
}

impl Source {
    pub fn open(md: &str, head: usize) -> Result<(Self, Option<Cow<'_, str>>), &'static str> {
        let base = front_matter_end(md).unwrap_or(0);
        if head < base {
            return Err("Move outside the front matter.");
        }
        for r in Self::blocks(md, base) {
            if !(r.contains(&head) || head == r.end && !md[r.clone()].ends_with('\n')) {
                continue;
            }
            let (range, body) = Self::body(md, r)?;
            return Ok((Self::Replace(range), (!body.trim().is_empty()).then_some(body)));
        }
        let start = md[..head].rfind('\n').map_or(0, |i| i + 1);
        let end = md[head..].find('\n').map_or(md.len(), |i| head + i + 1);
        let at = if md[start..end].trim().is_empty() { start } else { end };
        Ok((Self::Insert(at), None))
    }

    fn blocks(md: &str, base: usize) -> impl Iterator<Item = Range<usize>> + '_ {
        Parser::new_ext(&md[base..], markdown_options()).into_offset_iter().filter_map(
            move |(event, r)| {
                matches!(event, Event::Start(Tag::CodeBlock(_)))
                    .then_some(r.start + base..r.end + base)
            },
        )
    }

    fn body(md: &str, r: Range<usize>) -> Result<(Range<usize>, Cow<'_, str>), &'static str> {
        let (first, rest) = md[r.clone()].split_once('\n').ok_or("Use a closed text fence.")?;
        if !matches!(first.trim_end(), "```text" | "```")
            || !md[..r.start].ends_with('\n') && r.start != 0
            || rest.lines().last().map(str::trim) != Some("```")
        {
            return Err("Use a top-level text fence.");
        }
        let start = r.start + first.len() + 1;
        let close = rest.trim_end().rfind('\n').map_or(0, |i| i + 1);
        let body = &rest[..close];
        let body = if body.contains("\r\n") {
            Cow::Owned(body.replace("\r\n", "\n"))
        } else {
            Cow::Borrowed(body)
        };
        Ok((start..start + close, body))
    }

    pub fn candidates(md: &str) -> impl Iterator<Item = (usize, Cow<'_, str>)> {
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

    /// Use the same Markdown revision passed to `open`.
    pub fn prepare(&self, md: &str, body: &str, items: &[Item]) -> Result<Change, &'static str> {
        if body.lines().any(|l| {
            let s = l.trim();
            s.len() >= 3 && s.bytes().all(|b| b == b'`')
        }) {
            return Err("Remove the closing fence from the diagram.");
        }
        let newline = if md.contains("\r\n") { "\r\n" } else { "\n" };
        let body = if newline == "\n" {
            Cow::Borrowed(body)
        } else {
            Cow::Owned(body.replace('\n', newline))
        };
        let (range, text, caret) = match *self {
            Self::Insert(at) => {
                let prefix = if at > 0 && !md[..at].ends_with('\n') { newline } else { "" };
                let text = format!("{prefix}```text{newline}{body}```{newline}");
                (at..at, Cow::Owned(text), at + prefix.len())
            }
            Self::Replace(ref range) => (range.clone(), body, range.start),
        };
        Ok(Change {
            edit: (md[range.clone()] != text).then(|| (range, text.into_owned())),
            caret,
            cache: serde_json::to_vec(items).ok(),
        })
    }
}

#[test]
fn inserting_and_reopening_a_fence_preserves_crlf_and_caret_offsets() {
    let mut md = String::from("# 図\r\n本文");
    let (source, _) = Source::open(&md, md.len()).unwrap();
    let change = source.prepare(&md, " 猫\n", &[]).unwrap();
    let (range, text) = change.edit.unwrap();
    md.replace_range(range, &text);
    assert_eq!(md, "# 図\r\n本文\r\n```text\r\n 猫\r\n```\r\n");
    assert_eq!(change.caret, md.find('`').unwrap());
    let (source, body) = Source::open(&md, change.caret).unwrap();
    assert_eq!(body.as_deref(), Some(" 猫\n"));
    assert!(source.prepare(&md, " 猫\n", &[]).unwrap().edit.is_none());
    assert!(source.prepare(&md, "  ```\n", &[]).is_err());
}
