use super::{
    ToolResult,
    tools::{Edit, Find, Operation},
};
use pulldown_cmark::{Event, Parser, Tag};
use schemars::JsonSchema;
use serde::Serialize;
use std::ops::Range;
use std::iter::once;


#[derive(Serialize, JsonSchema)]
pub(super) struct SelectionPage {
    start_line: usize,
    end_line: usize,
    text: String,
    next_cursor: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct TextPage {
    start_line: usize,
    end_line: usize,
    total_lines: usize,
    text: String,
    next_line: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Matches {
    total_matches: usize,
    matches: Vec<Hit>,
    next_line: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
struct Hit {
    line: usize,
    text: String,
    truncated: bool,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Outline {
    headings: Vec<Heading>,
    total_lines: usize,
    next_line: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
struct Heading {
    line: usize,
    level: u8,
    text: String,
}

// Keep offsets in the original snapshot, including CRLF and a final empty line.
pub(super) struct Lines<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

const MAX_BYTES: usize = 32 * 1024;

impl<'a> Lines<'a> {
    pub fn new(text: &'a str) -> Self {
        let starts = once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        Self { text, starts }
    }

    fn number(&self, at: usize) -> usize {
        self.starts.partition_point(|&start| start <= at)
    }

    fn range(&self, start: Option<usize>, end: Option<usize>) -> ToolResult<Range<usize>> {
        let start = start.unwrap_or(1);
        let end = end.unwrap_or(self.starts.len());
        if start == 0 || start > end || start > self.starts.len() {
            return Err("Invalid line range");
        }
        Ok(start - 1..end.min(self.starts.len()))
    }

    fn offset(&self, index: usize) -> usize {
        self.starts.get(index).copied().unwrap_or(self.text.len())
    }

    pub fn selection(&self, range: Range<usize>, cursor: usize) -> ToolResult<SelectionPage> {
        let selected = &self.text[range.clone()];
        if cursor >= selected.len() || !selected.is_char_boundary(cursor) {
            return Err("Invalid selection cursor; use next_cursor from read_selection");
        }
        let start = range.start + cursor;
        let line = self.number(start);
        let end = self.text.floor_char_boundary(
            (start + MAX_BYTES)
                .min(range.end)
                .min(self.offset(line + 199)),
        );
        Ok(SelectionPage {
            start_line: line,
            end_line: self.number(end - 1),
            text: self.text[start..end].into(),
            next_cursor: (end < range.end).then_some(end - range.start),
        })
    }

    pub fn read(&self, first: Option<usize>, last: Option<usize>) -> ToolResult<TextPage> {
        let lines = self.range(first, last)?;
        let start = self.offset(lines.start);
        let mut end = lines.start;
        while end < lines.end
            && end - lines.start < 200
            && self.offset(end + 1) - start <= MAX_BYTES
        {
            end += 1;
        }
        if end == lines.start {
            return Err("Line exceeds 32 KiB. Use find or select a shorter passage.");
        }
        Ok(TextPage {
            start_line: lines.start + 1,
            end_line: end,
            total_lines: self.starts.len(),
            text: self.text[start..self.offset(end)].into(),
            next_line: (end < lines.end).then_some(end + 1),
        })
    }

    pub fn find(&self, args: &Find) -> ToolResult<Matches> {
        let query = args.query.as_str();
        if query.is_empty() {
            return Err("Missing query");
        }
        let start = self.range(args.start_line, None)?.start;
        let context = args.context.min(5);
        let mut results = Vec::new();
        let mut next = None;
        let mut bytes = 0;
        let mut total = 0;
        for (i, line) in self.text.split('\n').enumerate() {
            let Some(at) = line.find(query) else { continue };
            total += 1;
            if i < start || next.is_some() {
                continue;
            }
            if results.len() == 20 || bytes >= MAX_BYTES {
                next = Some(i + 1);
                continue;
            }
            let from = i.saturating_sub(context);
            let to = (i + context + 1).min(self.starts.len());
            let block = &self.text[self.offset(from)..self.offset(to)];
            let hit = self.offset(i) - self.offset(from) + at;
            let text = excerpt(block, hit, query.len());
            bytes += text.len();
            results.push(Hit {
                line: i + 1,
                text: text.into(),
                truncated: text.len() != block.len(),
            });
        }
        Ok(Matches {
            total_matches: total,
            matches: results,
            next_line: next,
        })
    }

    pub fn outline(&self, first: Option<usize>) -> ToolResult<Outline> {
        let start = self.range(first, None)?.start;
        let mut headings = Vec::new();
        let mut next = None;
        for (event, range) in Parser::new(self.text).into_offset_iter() {
            if let Event::Start(Tag::Heading { level, .. }) = event
                && range.start >= self.offset(start)
            {
                let line = self.number(range.start);
                if headings.len() == 100 {
                    next = Some(line);
                    break;
                }
                let title = self.text[range].trim();
                headings.push(Heading {
                    line,
                    level: level as u8,
                    text: title[..title.floor_char_boundary(512)].into(),
                });
            }
        }
        Ok(Outline {
            headings,
            total_lines: self.starts.len(),
            next_line: next,
        })
    }

    pub fn locate(&self, args: &Edit, scope: &Range<usize>) -> ToolResult<Range<usize>> {
        let lines = self.range(args.start_line, args.end_line)?;
        let start = self.offset(lines.start).max(scope.start);
        let end = self.offset(lines.end).min(scope.end);
        let text = self.text.get(start..end).ok_or("Outside selection")?;
        let original = args.original.as_str();
        if original.is_empty() && !self.text.is_empty() {
            return Err("Use a unique passage as the insertion anchor");
        }
        let at = text.find(original).ok_or("Original not found in range")?;
        if text.rfind(original) != Some(at) {
            return Err("Ambiguous original; narrow the range");
        }
        let offset = start - scope.start + at;
        let end = offset + original.len();
        match args.operation {
            Operation::InsertBefore => Ok(offset..offset),
            Operation::InsertAfter => Ok(end..end),
            Operation::Replace => Ok(offset..end),
        }
    }
}

pub(super) fn excerpt(text: &str, at: usize, len: usize) -> &str {
    if text.len() <= 2048 {
        return text;
    }
    &text[text.ceil_char_boundary(at.saturating_sub(512))
        ..text.floor_char_boundary(at + len.min(1024) + 512)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_pages_preserve_partial_lines_and_multibyte_text() {
        let passage = format!("{}{}末", "雨\n".repeat(200), "橋".repeat(11000));
        let text = format!("前\n外{passage}外");
        let lines = Lines::new(&text);
        let range = 7..7 + passage.len();
        let first = lines.selection(range.clone(), 0).unwrap();
        assert_eq!(first.start_line, 2);
        assert_eq!(first.end_line, 201);
        assert_eq!(first.text, "雨\n".repeat(200));
        let second = lines
            .selection(range.clone(), first.next_cursor.unwrap())
            .unwrap();
        assert_eq!(second.text, "橋".repeat(10922));
        let last = lines
            .selection(range.clone(), second.next_cursor.unwrap())
            .unwrap();
        assert_eq!(last.text, format!("{}末", "橋".repeat(78)));
        assert_eq!(last.next_cursor, None);
        assert!(lines.selection(range, 1).is_err());
    }

    #[test]
    fn pages_use_absolute_logical_lines_including_trailing_empty_line() {
        let text = "雨\r\n".repeat(201);
        let lines = Lines::new(&text);
        let first = lines.read(None, None).unwrap();
        assert_eq!(first.next_line, Some(201));
        assert_eq!(first.total_lines, 202);
        assert_eq!(lines.read(Some(201), Some(201)).unwrap().text, "雨\r\n");
        assert_eq!(lines.read(Some(202), None).unwrap().text, "");
        assert!(lines.read(Some(0), None).is_err());
        assert!(lines.read(Some(3), Some(2)).is_err());
        let page = lines
            .find(&Find {
                query: "雨".into(),
                start_line: Some(2),
                context: 0,
            })
            .unwrap();
        assert_eq!(page.total_matches, 201);
        assert_eq!(page.next_line, Some(22));
        assert_eq!(page.matches[0].line, 2);
    }
}
