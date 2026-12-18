use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use crossterm::event::KeyCode;
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use untitled_core::editor::{Editor, Mode, TextVersion, is_markdown};
use untitled_layout::{Layout, RowIndex};

use crate::inline_images::ImageLinks;

#[derive(Default)]
pub struct MarkdownPresentation {
    version: Option<TextVersion>,
    path: PathBuf,
    insert_lines: Vec<usize>,
    has_inline_links: bool,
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
    pub fn prepare(&mut self, editor: &Editor, original: &Layout<'_>, focused: bool) {
        let mut lines = Vec::new();
        if focused && editor.mode() == Mode::Insert {
            for (cursor, _) in editor.buffer.spans().cursors(original) {
                let start = original.text[..cursor.at].rfind('\n').map_or(0, |at| at + 1);
                if lines.last() != Some(&start) {
                    lines.push(start);
                }
            }
        }
        self.update(&editor.path, editor.buffer.text_version(), original.text, &lines);
    }

    pub fn update(&mut self, path: &Path, version: &TextVersion, text: &str, lines: &[usize]) {
        if !path.as_os_str().is_empty() && !is_markdown(path) {
            *self = Self::default();
            return;
        }
        if self.path == path
            && self.version.as_ref() == Some(version)
            && (!self.has_inline_links || self.insert_lines == lines)
        {
            return;
        }
        self.has_inline_links = false;
        self.insert_lines.clear();
        self.insert_lines.extend_from_slice(lines);
        path.clone_into(&mut self.path);
        self.images = ImageLinks::default();
        let dir = path.parent().filter(|_| path.is_absolute());
        self.version = Some(version.clone());
        self.labels.clear();
        self.headings.clear();
        let mut title = None;
        self.text.clear();
        self.index = RowIndex::default();
        let mut copied = 0;
        let mut expanded = false;
        for (event, source) in
            Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS)
                .into_offset_iter()
        {
            // Tight list items have no Paragraph event. Include indentation and quote markers.
            if !lines.is_empty()
                && matches!(
                    event,
                    Event::Start(
                        Tag::Paragraph
                            | Tag::Heading { .. }
                            | Tag::Item
                            | Tag::TableHead
                            | Tag::TableRow
                    )
                )
            {
                let start = text[..source.start].rfind('\n').map_or(0, |at| at + 1);
                let next = lines.partition_point(|&at| at < start);
                expanded = lines.get(next).is_some_and(|&at| at < source.end);
            }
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
            // Moving the insert cursor can collapse a currently expanded link.
            self.has_inline_links = true;
            if expanded || source.start < copied || text[source.clone()].contains('\n') {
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
            self.labels.push(Label {
                source,
                first,
                last,
                end,
                display: display..self.text.len(),
            });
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

    pub fn move_cursor(&mut self, editor: &mut Editor, key: KeyCode) -> bool {
        if !matches!(editor.mode(), Mode::Normal | Mode::Select) {
            return false;
        }
        self.update(&editor.path, editor.buffer.text_version(), editor.buffer.text(), &[]);
        if self.is_empty() {
            return false;
        }
        let cells = self.index.layout(&self.text, editor.wrap_cols);
        let selecting = editor.mode() == Mode::Select;
        editor.move_on_display(
            key,
            &cells,
            |at| self.display_at(at),
            |at| {
                if selecting { self.source_boundary(at) } else { self.source_at(at) }
            },
        )
    }
}

#[test]
fn unnamed_drafts_show_labels_until_saved_as_plain_text() {
    let mut editor = Editor::from_text("[link](url)\n\n![map](map.png)".into());
    let mut view = MarkdownPresentation::default();
    for (mode, expected) in [
        (Mode::Normal, "[link]\n\n[map]"),
        (Mode::Select, "[link]\n\n[map]"),
        (Mode::Insert, "[link](url)\n\n[map]"),
    ] {
        editor.set_mode(mode);
        view.prepare(&editor, &editor.buffer.layout(40), true);
        assert_eq!(view.text, expected);
    }
    editor.path = "note.txt".into();
    view.prepare(&editor, &editor.buffer.layout(40), true);
    assert!(view.is_empty());
}

#[test]
fn only_insert_cursors_expand_their_markdown_paragraphs() {
    let source = "# [章](a)\n本文\n![図](map.png) [補足](b)\n\n- [次](c)\n- [末](d)";
    let mut editor = Editor::from_text(source.into());
    editor.path = "note.md".into();
    editor.set_mode(Mode::Insert);
    let mut view = MarkdownPresentation::default();
    let compact = "# [章]\n本文\n[図] [補足]\n\n- [次]\n- [末]";
    for (at, expected) in [
        (source.find("本文").unwrap(), "# [章]\n本文\n![図](map.png) [補足](b)\n\n- [次]\n- [末]"),
        (source.find("\n\n").unwrap() + 1, compact),
        (source.len(), "# [章]\n本文\n[図] [補足]\n\n- [次]\n- [末](d)"),
    ] {
        editor.set_external_selection(at..at);
        view.prepare(&editor, &editor.buffer.layout(6), true);
        assert_eq!(view.text, expected);
        assert_eq!(view.source_at(view.display_at(at)), at);
    }
    view.prepare(&editor, &editor.buffer.layout(6), false);
    assert_eq!(view.text, compact);
    editor.set_mode(Mode::Normal);
    view.prepare(&editor, &editor.buffer.layout(6), true);
    assert_eq!(view.text, compact);
}

#[cfg(feature = "ime")]
#[test]
fn preedit_between_compact_links_maps_back_to_the_document() {
    use crossterm::event::KeyModifiers;

    let source = "[前](long-url)\n\n本文\n\n[後](url)";
    let mut editor = Editor::from_text(source.into());
    editor.path = "note.md".into();
    editor.wrap_cols = 6;
    let at = source.find("本文").unwrap();
    editor.set_external_selection(at..at);
    assert!(editor.japanese_key(KeyCode::F(2), KeyModifiers::NONE));
    for c in "neko".chars() {
        assert!(editor.japanese_key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let original = editor.buffer.layout(editor.wrap_cols);
    let mut view = MarkdownPresentation::default();
    view.prepare(&editor, &original, true);
    view.index.layout(&view.text, editor.wrap_cols);
    let display = editor
        .japanese_display_on(&original, &view.text, &view.index, |at| view.display_at(at))
        .unwrap();
    let cells = display.layout();
    let preedit = editor.japanese_preedit().unwrap();
    assert_eq!(cells.text, format!("[前]\n\n{preedit}本文\n\n[後]"));
    assert_eq!(view.source_at(display.source(display.primary.start).0), at);
    let after = cells.text.find('後').unwrap();
    assert_eq!(view.source_at(display.source(after).0), source.find('後').unwrap());
}

#[test]
fn compact_selection_moves_by_visible_cells_and_yanks_source() {
    let source = "[猫](https://example.org)![図](map.png)後";
    let mut editor = Editor::from_text(source.into());
    editor.path = "note.md".into();
    editor.wrap_cols = 40;
    let mut view = MarkdownPresentation::default();
    let mut register = Vec::new();
    editor.key_with_register(KeyCode::Char('v'), &mut register);
    editor.key_with_register(KeyCode::Char('2'), &mut register);
    assert!(view.move_cursor(&mut editor, KeyCode::Right));
    assert_eq!(view.text, "[猫][図]後");
    assert_eq!(&source[editor.external_selection()], "[猫](https://example.org)");
    assert!(view.move_cursor(&mut editor, KeyCode::Char('l')));
    assert_eq!(view.display_at(editor.buffer.head()), "[猫]".len());
    assert!(view.move_cursor(&mut editor, KeyCode::Left));
    assert_eq!(view.display_at(editor.buffer.head()), "[猫".len());
    assert_eq!(editor.buffer.highlight(view.source_at(4)), Some(true));
    assert_eq!(editor.buffer.highlight(view.source_at(5)), None);
    editor.key_with_register(KeyCode::Char('3'), &mut register);
    assert!(view.move_cursor(&mut editor, KeyCode::Char('l')));
    let before = view.display_at(editor.buffer.head());
    editor.key_with_register(KeyCode::Char('y'), &mut register);
    assert_eq!(register, ["[猫](https://example.org)![図](map.png)"]);
    assert_eq!(editor.buffer.text(), source);
    assert!(editor.mode() == Mode::Normal && !editor.external_selection().is_empty());
    view.prepare(&editor, &editor.buffer.layout(40), true);
    assert_eq!(view.text, "[猫][図]後");
    assert_eq!(view.display_at(editor.buffer.head()), before);
}

#[test]
fn backward_image_selection_keeps_its_anchor_and_edits_source() {
    let mut editor = Editor::from_text("a![図](map.png)b\n123456".into());
    editor.path = "note.markdown".into();
    editor.wrap_cols = 8;
    let mut view = MarkdownPresentation::default();
    let mut register = Vec::new();
    editor.key_with_register(KeyCode::Char('3'), &mut register);
    assert!(view.move_cursor(&mut editor, KeyCode::Right));
    editor.key_with_register(KeyCode::Char('v'), &mut register);
    assert!(view.move_cursor(&mut editor, KeyCode::Down));
    assert_eq!(&editor.buffer.text()[editor.buffer.head()..], "56");
    assert!(view.move_cursor(&mut editor, KeyCode::Up));
    for _ in 0..2 {
        assert!(view.move_cursor(&mut editor, KeyCode::Char('h')));
    }
    assert_eq!(editor.buffer.head(), 1);
    editor.key_with_register(KeyCode::Char('c'), &mut register);
    assert_eq!(editor.buffer.text(), "ab\n123456");
    assert!(editor.mode() == Mode::Insert);
    assert!(!view.move_cursor(&mut editor, KeyCode::Char('l')));
    editor.key_with_register(KeyCode::Char('l'), &mut register);
    assert_eq!(editor.buffer.text(), "alb\n123456");
}

#[test]
fn sticky_heading_tracks_only_the_last_fully_scrolled_heading() {
    let mut labels = MarkdownPresentation::default();
    let text = "章\n===\n本文\n## [次](url) `節`\n```\n# fake\n```\n終";
    labels.update(Path::new("note.md"), &TextVersion::default(), text, &[]);
    assert_eq!(labels.sticky_heading(0), None);
    assert_eq!(labels.sticky_heading(text.find("本文").unwrap()), Some((0, "# 章")));
    let second = text.find("##").unwrap();
    assert_eq!(labels.sticky_heading(second), None);
    assert_eq!(labels.sticky_heading(second + 4), None);
    assert_eq!(labels.sticky_heading(text.find('終').unwrap()), Some((second, "## 次 節")));
    labels.update(Path::new("note.md"), &TextVersion::default(), "本文", &[]);
    assert_eq!(labels.sticky_heading(3), None);
}
