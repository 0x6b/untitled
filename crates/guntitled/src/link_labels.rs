use std::{ops::Range, path::Path, rc::Rc};

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag};
use unicode_segmentation::UnicodeSegmentation;
use untitled_core::layout::RowIndex;

#[derive(Default)]
pub struct LinkLabels {
    version: Option<Rc<()>>,
    pub text: String,
    pub index: RowIndex,
    labels: Vec<Label>,
}

struct Label {
    source: Range<usize>,
    first: usize,
    last: usize,
    end: usize,
    display: Range<usize>,
}

impl LinkLabels {
    pub fn update(&mut self, path: &Path, version: &Rc<()>, text: &str) {
        let markdown = path.extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
        });
        if !markdown {
            *self = Self::default();
            return;
        }
        if self.version.as_ref().is_some_and(|v| Rc::ptr_eq(v, version)) {
            return;
        }
        self.version = Some(version.clone());
        self.labels.clear();
        self.text.clear();
        self.index = RowIndex::default();
        let mut copied = 0;
        for (event, source) in
            Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS)
                .into_offset_iter()
        {
            let prefix = match event {
                Event::Start(Tag::Link { link_type: LinkType::Inline, .. }) => 0,
                Event::Start(Tag::Image { link_type: LinkType::Inline, .. }) => 1,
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
