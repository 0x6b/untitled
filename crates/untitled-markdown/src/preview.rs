use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag};

use crate::Alert;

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
    Parser::new_ext(
        markdown,
        Options::ENABLE_TABLES
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_GFM,
    )
}

pub enum Section {
    Markdown(String),
    Heading(u8, String),
    Table(String),
    Alert(Alert, String),
}

pub fn sections(markdown: &str) -> Vec<Section> {
    located_sections(markdown).into_iter().map(|s| s.section).collect()
}

pub struct LocatedSection {
    pub section: Section,
    pub start: usize,
    end: usize,
    // Alert bodies omit the label and each line's quote prefix.
    lines: Vec<(usize, usize)>,
}

impl LocatedSection {
    pub fn source_byte(&self, offset: usize) -> Option<usize> {
        let n = self.lines.partition_point(|&(local, _)| local <= offset);
        let (local, original) = if n == 0 { (0, self.start) } else { self.lines[n - 1] };
        let byte = original + (offset - local);
        (byte < self.end).then_some(byte)
    }
}

// Only split out top-level blocks that need their own frame in the native renderer.
pub fn located_sections(markdown: &str) -> Vec<LocatedSection> {
    let mut events = parser(markdown).into_offset_iter();
    let mut references = Vec::new();
    let mut result = Vec::new();
    let mut start = 0;
    let mut depth = 0;
    while let Some((event, range)) = events.next() {
        let tag = match event {
            Event::Start(tag) => {
                depth += 1;
                if let Tag::Link { id, .. } | Tag::Image { id, .. } = &tag
                    && !id.is_empty()
                    && let Some(def) = events.reference_definitions().get(id)
                {
                    references.push((range.start, def.span.clone()));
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
            Tag::Heading { level: level @ (HeadingLevel::H1 | HeadingLevel::H2), .. } => {
                Section::Heading(level as u8, source.to_owned())
            }
            Tag::Table(_) => Section::Table(source.to_owned()),
            Tag::BlockQuote(Some(kind)) => {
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
                Section::Alert(kind, body)
            }
            _ => continue,
        };
        let before = &markdown[start..range.start];
        if !before.trim().is_empty() {
            result.push(LocatedSection {
                start,
                end: range.start,
                section: Section::Markdown(before.to_owned()),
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
            section: Section::Markdown(markdown[start..].to_owned()),
            lines: vec![],
        });
    }
    // Carry only definitions used by this section across renderer boundaries.
    let mut references = references.into_iter().peekable();
    let mut seen = std::collections::HashSet::new();
    let mut previous = 0;
    for LocatedSection { end, section, .. } in &mut result {
        seen.clear();
        while let Some((_, def)) = references.next_if(|(at, _)| *at < *end) {
            if (previous..*end).contains(&def.start) || !seen.insert(def.start) {
                continue;
            }
            let (Section::Markdown(s)
            | Section::Heading(_, s)
            | Section::Table(s)
            | Section::Alert(_, s)) = section;
            s.push_str("\n\n");
            s.push_str(&markdown[def]);
        }
        previous = *end;
    }
    result
}

#[test]
fn tasks_map_back_through_quoted_lines_and_section_boundaries() {
    let source = "# 猫\r\n\r\n> [!NOTE]\r\n> - [ ] a\r\n>   - [x] b\r\n\r\n- [ ] c";
    let blocks = located_sections(source);
    let Section::Alert(_, body) = &blocks[1].section else { panic!() };
    assert_eq!(blocks[1].source_byte(body.find("[x]").unwrap()), source.find("[x]"));
    let Section::Markdown(rest) = &blocks[2].section else { panic!() };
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
