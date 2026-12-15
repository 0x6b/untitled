use crate::inline_images::ImageLinks;
use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use unicode_segmentation::UnicodeSegmentation;
use untitled_core::editor::TextVersion;
use untitled_layout::RowIndex;

#[derive(Default)]
pub struct MarkdownPresentation {
    version: Option<TextVersion>,
    path: PathBuf,
    pub images: ImageLinks,
    pub text: String,
    pub index: RowIndex,
    labels: Vec<Label>,
    headings: Vec<(Range<usize>, String)>,
}

struct Label {
    source: Range<usize>,
    first: usize,
    last: usize,
    end: usize,
    display: Range<usize>,
}

impl MarkdownPresentation {
    pub fn update(&mut self, path: &Path, version: &TextVersion, text: &str) {
        if !untitled_core::editor::is_markdown(path) {
            *self = Self::default();
            return;
        }
        if self.path == path && self.version.as_ref() == Some(version) {
            return;
        }
        self.path = path.to_owned();
        self.images = ImageLinks::default();
        let dir = path.parent().filter(|_| path.is_absolute());
        self.version = Some(version.clone());
        self.labels.clear();
        self.headings.clear();
        let mut title = None;
        self.text.clear();
        self.index = RowIndex::default();
        let mut copied = 0;
        for (event, source) in
            Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS)
                .into_offset_iter()
        {
            match (&event, &mut title) {
                (Event::Start(Tag::Heading { level, .. }), _) => {
                    title = Some(format!("{} ", "#".repeat(*level as usize)));
                }
                (Event::End(TagEnd::Heading(_)), _) => {
                    self.headings.push((source, title.take().unwrap()));
                    continue;
                }
                (Event::Text(s) | Event::Code(s), Some(t)) => t.push_str(s),
                (Event::SoftBreak | Event::HardBreak, Some(t)) => t.push(' '),
                _ => {}
            }
            let prefix = match event {
                Event::Start(Tag::Link { link_type: LinkType::Inline, .. }) => 0,
                Event::Start(Tag::Image { link_type: LinkType::Inline, dest_url, .. }) => {
                    if let Some(dir) = dir {
                        self.images.add(text, source.clone(), dir, &dest_url);
                    }
                    1
                }
                _ => continue,
            };
            if source.start < copied || text[source.clone()].contains('\n') {
                continue;
            }
            let first = source.start + prefix;
            let Some((label, _)) = text[first + 1..source.end].split_once("](") else {
                continue;
            };
            if label.trim().is_empty() || label.contains(['[', ']', '\\']) {
                continue;
            }
            self.text.push_str(&text[copied..source.start]);
            let display = self.text.len();
            let last = first + 1 + label.len();
            let end = last + 1;
            self.text.push_str(&text[first..end]);
            copied = source.end;
            self.labels.push(Label { source, first, last, end, display: display..self.text.len() });
        }
        if copied != 0 {
            self.text.push_str(&text[copied..]);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.labels.is_empty()
    }

    pub fn sticky_heading(&self, top: usize) -> Option<(usize, &str)> {
        let i = self.headings.partition_point(|(span, _)| span.start <= top);
        let (span, title) = self.headings.get(i.checked_sub(1)?)?;
        (span.end <= top && !title.is_empty()).then_some((span.start, title))
    }

    pub fn source_at(&self, at: usize) -> usize {
        match self.labels.partition_point(|l| l.display.start <= at).checked_sub(1) {
            Some(i) => {
                let l = &self.labels[i];
                if at < l.display.end {
                    l.first + (at - l.display.start)
                } else {
                    l.source.end + (at - l.display.end)
                }
            }
            None => at,
        }
    }

    pub fn display_at(&self, at: usize) -> usize {
        match self.labels.partition_point(|l| l.source.start <= at).checked_sub(1) {
            Some(i) => {
                let l = &self.labels[i];
                if at < l.source.end {
                    l.display.start + (if at < l.end { at.max(l.first) } else { l.last } - l.first)
                } else {
                    l.display.end + (at - l.source.end)
                }
            }
            None => at,
        }
    }

    pub fn contains(&self, at: usize) -> bool {
        self.labels
            .get(self.labels.partition_point(|l| l.display.end <= at))
            .is_some_and(|l| l.display.contains(&at))
    }

    pub fn source_boundary(&self, at: usize) -> usize {
        match self.labels.binary_search_by_key(&at, |l| l.display.start) {
            Ok(i) => self.labels[i].source.start,
            Err(_) => self.source_at(at),
        }
    }

    pub fn skip_hidden(&self, at: usize, forward: bool) -> usize {
        let Some(l) = self.labels.get(self.labels.partition_point(|l| l.source.end <= at)) else {
            return at;
        };
        if (l.source.start..l.first).contains(&at) {
            if forward {
                l.first
            } else {
                self.text[..l.display.start]
                    .grapheme_indices(true)
                    .next_back()
                    .filter(|(_, g)| !g.ends_with('\n'))
                    .map_or(l.first, |(i, _)| self.source_at(i))
            }
        } else if (l.end..l.source.end).contains(&at) {
            if forward { self.source_at(l.display.end) } else { l.last }
        } else {
            at
        }
    }
}

#[test]
fn sticky_heading_tracks_only_the_last_fully_scrolled_heading() {
    let mut labels = MarkdownPresentation::default();
    let text = "章\n===\n本文\n## [次](url) `節`\n```\n# fake\n```\n終";
    labels.update(Path::new("note.md"), &TextVersion::default(), text);
    assert_eq!(labels.sticky_heading(0), None);
    assert_eq!(labels.sticky_heading(text.find("本文").unwrap()), Some((0, "# 章")));
    let second = text.find("##").unwrap();
    assert_eq!(labels.sticky_heading(second), None);
    assert_eq!(labels.sticky_heading(second + 4), None);
    assert_eq!(labels.sticky_heading(text.find('終').unwrap()), Some((second, "## 次 節")));
    labels.update(Path::new("note.md"), &TextVersion::default(), "本文");
    assert_eq!(labels.sticky_heading(3), None);
}
