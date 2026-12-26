use alloc::{borrow::ToOwned, format, string::String, vec, vec::Vec};
use core::fmt::Write;

use hashbrown::HashSet;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag};
use serde_json::to_string;
use serde_yaml_ng::{Mapping, Value, from_str};

use crate::Alert;

pub const PREVIEW_CSS: &str = concat!(
    "/*\n",
    include_str!("../../../assets/preview/LICENSE-github-markdown-css"),
    "\n",
    include_str!("../../../assets/preview/LICENSE-gh-mdp"),
    "\nAlert icons adapted from Primer Octicons (https://github.com/primer/octicons)\n",
    include_str!("../../../assets/preview/LICENSE-octicons"),
    "\n*/\n",
    include_str!("../../../assets/preview/github-markdown.min.css"),
    "\n",
    include_str!("../../../assets/preview/layout.css"),
);

pub fn alert_title(kind: Alert) -> &'static str {
    match kind {
        Alert::Note => "Note",
        Alert::Tip => "Tip",
        Alert::Important => "Important",
        Alert::Warning => "Warning",
        Alert::Caution => "Caution",
    }
}

pub(crate) fn parser(markdown: &str) -> Parser<'_> {
    Parser::new_ext(markdown, markdown_options())
}

pub fn markdown_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_GFM
}

/// Byte offset after the closing line (including its newline) of a leading YAML mapping.
pub fn front_matter_end(markdown: &str) -> Option<usize> {
    front_matter(markdown).map(|(_, end)| end)
}

// Match the YAML fences used by pulldown-cmark without parsing the entire
// document or treating horizontal rules in the body as metadata delimiters.
fn front_matter(markdown: &str) -> Option<(Mapping, usize)> {
    markdown.strip_prefix("---")?;
    let mut lines = markdown.split_inclusive('\n');
    let opening = lines.next()?;
    if opening.trim_end() != "---" {
        return None;
    }
    let mut end = opening.len();
    for line in lines {
        if matches!(line.trim_end(), "---" | "...") {
            let fields: Mapping = from_str(&markdown[opening.len()..end]).ok()?;
            return (!fields.is_empty()).then_some((fields, end + line.len()));
        }
        end += line.len();
    }
    None
}

/// Markdown table and the byte offset where the original body begins.
pub fn front_matter_table(markdown: &str) -> Option<(String, usize)> {
    let (fields, end) = front_matter(markdown)?;
    // Both Markdown renderers decode character references after splitting
    // cells and parsing inline markup, so even pipes and links stay literal.
    let mut header = String::from("|");
    let mut row = String::from("|");
    let separator = "---|".repeat(fields.len());
    for (key, value) in fields {
        for (line, field) in [(&mut header, key), (&mut row, value)] {
            let text = match field {
                Value::String(s) => s,
                _ => to_string(&field).ok()?,
            };
            for c in text.chars() {
                match c {
                    '\r' | '\n' | '\t' => line.push(' '),
                    c if c.is_ascii_punctuation() => write!(line, "&#{};", c as u32).unwrap(),
                    _ => line.push(c),
                }
            }
            line.push('|');
        }
    }
    Some((format!("{header}\n|{separator}\n{row}\n"), end))
}

pub enum Section<T = String> {
    Markdown(T),
    Heading(u8, T),
    Table(T),
    Alert(Alert, String),
    Callout(Option<String>, String),
    Compare(Vec<(String, String)>),
}

pub fn sections(markdown: &str) -> Vec<Section> {
    located_sections(markdown)
        .into_iter()
        .map(|s| s.into_owned(markdown))
        .collect()
}

pub fn link_destinations(markdown: &str) -> impl Iterator<Item = String> + '_ {
    parser(markdown).filter_map(|event| match event {
        Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.into_string()),
        _ => None,
    })
}

pub fn reply_sections(markdown: &str) -> Vec<Section> {
    split_sections(markdown, true)
        .into_iter()
        .map(|s| s.into_owned(markdown))
        .collect()
}

const COMPARE: &str = "compare";

/// The original fence for the last comparison that the reply UI labels A, B, …
pub fn last_comparison(markdown: &str) -> Option<&str> {
    if !markdown.contains(COMPARE) {
        return None;
    }
    let block = split_sections(markdown, true)
        .into_iter()
        .rfind(|s| matches!(s.section, Section::Compare(_)))?;
    Some(&markdown[block.start..block.end])
}

fn comparison(source: &str) -> Option<Section<Option<String>>> {
    let mut lines = source.lines();
    let fence = lines.next()?.trim_end().strip_suffix(COMPARE)?.trim_end();
    let closing = lines.next_back()?.trim();
    if !closing.starts_with(fence) || !closing.chars().all(|c| fence.starts_with(c)) {
        return None;
    }
    let mut choices = Vec::new();
    for line in lines.filter(|line| !line.trim().is_empty()) {
        let (heading, body) = line.split_once([':', '：'])?;
        if heading.trim().is_empty() || body.trim().is_empty() {
            return None;
        }
        choices.push((heading.trim().to_owned(), body.trim().to_owned()));
    }
    (2..=26).contains(&choices.len()).then_some(Section::Compare(choices))
}

pub struct LocatedSection {
    /// None means the original start..end slice, resolved against the same text version.
    pub section: Section<Option<String>>,
    pub start: usize,
    pub end: usize,
    // Alert bodies omit the label and each line's quote prefix.
    lines: Vec<(usize, usize)>,
}

impl LocatedSection {
    fn into_owned(self, markdown: &str) -> Section {
        let original = || markdown[self.start..self.end].to_owned();
        match self.section {
            Section::Markdown(s) => Section::Markdown(s.unwrap_or_else(original)),
            Section::Heading(level, s) => Section::Heading(level, s.unwrap_or_else(original)),
            Section::Table(s) => Section::Table(s.unwrap_or_else(original)),
            Section::Alert(kind, body) => Section::Alert(kind, body),
            Section::Callout(label, body) => Section::Callout(label, body),
            Section::Compare(choices) => Section::Compare(choices),
        }
    }

    pub fn source_byte(&self, offset: usize) -> Option<usize> {
        let n = self.lines.partition_point(|&(local, _)| local <= offset);
        let (local, original) = if n == 0 { (0, self.start) } else { self.lines[n - 1] };
        let byte = original + (offset - local);
        (byte < self.end).then_some(byte)
    }
}

pub fn located_sections(markdown: &str) -> Vec<LocatedSection> {
    split_sections(markdown, false)
}

// Keep editable preview blocks addressable without breaking nested lists and quotes.
fn split_sections(markdown: &str, reply: bool) -> Vec<LocatedSection> {
    let mut references = Vec::new();
    let mut result = Vec::new();
    let mut base = 0;
    if !reply && let Some((table, end)) = front_matter_table(markdown) {
        result.push(LocatedSection {
            start: 0,
            end,
            section: Section::Table(Some(table)),
            lines: vec![],
        });
        base = end;
    }
    let mut events = parser(&markdown[base..]).into_offset_iter();
    let mut start = base;
    let mut depth = 0;
    while let Some((event, range)) = events.next() {
        let range = base + range.start..base + range.end;
        let tag = match event {
            Event::Start(tag) => {
                depth += 1;
                if let Tag::Link { id, .. } | Tag::Image { id, .. } = &tag
                    && !id.is_empty()
                    && let Some(def) = events.reference_definitions().get(id)
                {
                    references.push((range.start, base + def.span.start..base + def.span.end));
                }
                if depth != 1 {
                    continue;
                }
                tag
            }
            Event::End(_) => {
                depth -= 1;
                continue;
            }
            _ => continue,
        };
        let source = &markdown[range.clone()];
        let mut lines = Vec::new();
        let section = match tag {
            Tag::Heading {
                level: level @ (HeadingLevel::H1 | HeadingLevel::H2),
                ..
            } => Section::Heading(level as u8, None),
            Tag::Table(_) => Section::Table(None),
            Tag::Paragraph | Tag::Heading { .. } | Tag::CodeBlock(_) | Tag::List(_) if !reply => {
                Section::Markdown(None)
            }
            Tag::CodeBlock(CodeBlockKind::Fenced(lang)) if reply && lang.as_ref() == COMPARE => {
                let Some(block) = comparison(source) else { continue };
                block
            }
            Tag::BlockQuote(kind) => {
                let label = source.lines().next().and_then(|line| {
                    let marker = line.strip_prefix('>')?.trim();
                    Some(marker.strip_prefix("[!")?.strip_suffix(']')?.trim())
                });
                let callout = label.filter(|s| {
                    reply
                        && matches!(kind, None | Some(Alert::Note))
                        && !s.is_empty()
                        && !s.contains(']')
                });
                if callout.is_none() && kind.is_none() {
                    continue;
                }
                let mut body = String::new();
                let mut original = range.start;
                for (i, raw) in source.split_inclusive('\n').enumerate() {
                    original += raw.len();
                    if i == 0 {
                        continue;
                    }
                    let line = raw.trim_end_matches(['\r', '\n']);
                    let end = original - (raw.len() - line.len());
                    let line = match line.trim_start().strip_prefix('>') {
                        Some(rest) => rest.strip_prefix(' ').unwrap_or(rest),
                        None => line,
                    };
                    lines.push((body.len(), end - line.len()));
                    body.push_str(line);
                    body.push('\n');
                }
                match (callout, kind) {
                    (Some(label), _) => Section::Callout(
                        (!label.eq_ignore_ascii_case("note")).then(|| label.to_owned()),
                        body,
                    ),
                    (_, Some(kind)) => Section::Alert(kind, body),
                    _ => continue,
                }
            }
            _ => continue,
        };
        let before = &markdown[start..range.start];
        if !before.trim().is_empty() {
            result.push(LocatedSection {
                start,
                end: range.start,
                section: Section::Markdown(None),
                lines: vec![],
            });
        }
        result.push(LocatedSection { start: range.start, end: range.end, section, lines });
        start = range.end;
    }
    if !markdown[start..].trim().is_empty() {
        result.push(LocatedSection {
            start,
            end: markdown.len(),
            section: Section::Markdown(None),
            lines: vec![],
        });
    }
    // Carry only definitions used by this section across renderer boundaries.
    let mut references = references.into_iter().peekable();
    let mut seen = HashSet::new();
    let mut previous = 0;
    for LocatedSection { start, end, section, .. } in &mut result {
        seen.clear();
        while let Some((_, def)) = references.next_if(|(at, _)| *at < *end) {
            if (previous..*end).contains(&def.start) || !seen.insert(def.start) {
                continue;
            }
            let s = match section {
                Section::Markdown(s) | Section::Heading(_, s) | Section::Table(s) => {
                    s.get_or_insert_with(|| markdown[*start..*end].to_owned())
                }
                Section::Callout(_, s) | Section::Alert(_, s) => s,
                Section::Compare(_) => continue,
            };
            s.push_str("\n\n");
            s.push_str(&markdown[def]);
        }
        previous = *end;
    }
    result
}

#[test]
fn only_replies_frame_top_level_notes_and_complete_comparisons() {
    let md = "> 原稿\n\n> [!留意点]\n> **補足**\n\n> [!note]\n> 一言\n\n```compare\n音: 雨: 夜\n色：青\n```";
    assert!(matches!(reply_sections(md).as_slice(),
        [Section::Markdown(q), Section::Callout(Some(label), body), Section::Callout(None, _), Section::Compare(choices)]
        if q.trim() == "> 原稿" && label == "留意点" && body.trim() == "**補足**" && choices[0].1 == "雨: 夜" && choices[1].1 == "青"));
    assert!(matches!(
        sections(md).as_slice(),
        [Section::Markdown(_), Section::Alert(Alert::Note, _), Section::Markdown(_)]
    ));
    assert!(matches!(
        reply_sections("> [!WARNING]\n> 注意").as_slice(),
        [Section::Alert(Alert::Warning, _)]
    ));
    for raw in [
        "```compare\na: 1\nb: 2",
        "```compare\na: 1\nb\n```",
        "```compare\na: 1\n```",
        "```facts\n> [!補足]\n```",
        "- > [!補足]\n  > 本文",
    ] {
        assert!(matches!(reply_sections(raw).as_slice(), [Section::Markdown(s)] if s == raw));
    }
}

#[test]
fn located_sections_only_copy_transformed_source() {
    let md = "# 猫\n\nText\n\n| h |\n|---|\n| v |\n\n[one][a] [two][a]\n\n[a]: map.png";
    let blocks = located_sections(md);
    assert!(matches!(blocks[0].section, Section::Heading(1, None)));
    assert!(matches!(blocks[1].section, Section::Markdown(None)));
    assert!(matches!(blocks[2].section, Section::Table(None)));
    let Section::Markdown(Some(body)) = &blocks[3].section else { panic!() };
    assert!(body.starts_with(&md[blocks[3].start..blocks[3].end]));
    assert_eq!(body.matches("[a]: map.png").count(), 1);
    assert!(matches!(blocks[4].section, Section::Markdown(None)));
}

#[test]
fn tasks_map_back_through_quoted_lines_and_section_boundaries() {
    let source = "# 猫\r\n\r\n> [!NOTE]\r\n> - [ ] a\r\n>   - [x] b\r\n\r\n- [ ] c";
    let blocks = located_sections(source);
    let Section::Alert(_, body) = &blocks[1].section else { panic!() };
    assert_eq!(blocks[1].source_byte(body.find("[x]").unwrap()), source.find("[x]"));
    let Section::Markdown(None) = &blocks[2].section else { panic!() };
    let rest = &source[blocks[2].start..blocks[2].end];
    assert_eq!(blocks[2].source_byte(rest.find('[').unwrap()), source.rfind('['));
}

#[test]
fn references_cross_heading_and_alert_boundaries() {
    let blocks =
        sections("# Title\n\n> [!NOTE]\n> ![map][a]\n\n## More\n\n[a]: map.png\n[b]: other.png");
    let Section::Alert(_, body) = &blocks[1] else { panic!() };
    assert!(body.contains("[a]: map.png"));
    assert!(!body.contains("other.png"));
}
