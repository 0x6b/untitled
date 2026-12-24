#[cfg(test)]
use std::fs::{create_dir, write};
use std::{
    cmp::Reverse,
    collections::HashMap,
    env::current_dir,
    fs::{File, read_dir},
    io::{Error, Read, Result},
    mem::{replace, take},
    ops::Range,
    path::Path,
};

use helix_core::{Position, Selection, pos_at_coords};
use ignore::WalkBuilder;
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use owner::project_id;
use project_search::{Entry, Previous};
use remote::{NetworkAction, conflict::Comparison};
use untitled_network::Network;
use untitled_store::chat::{Excerpt, context};
use untitled_workspace::{Project, local_read};

use super::{named::Outcome, project_search::Search, session::Session, *};
#[cfg(test)]
use crate::test_support::temp_project;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Step {
    Next,
    Previous,
}

impl Step {
    pub(super) fn from_key(key: K) -> Option<Self> {
        match key {
            K::Down | K::Tab => Some(Self::Next),
            K::Up | K::BackTab => Some(Self::Previous),
            _ => None,
        }
    }

    pub(super) fn index(self, current: Option<usize>, len: usize) -> usize {
        match self {
            Self::Next => current.map_or(0, |i| (i + 1) % len),
            Self::Previous => (current.unwrap_or(0) + len - 1) % len,
        }
    }
}

#[derive(Default)]
struct Files {
    root: PathBuf,
    ranked: Vec<(Reverse<u32>, usize)>,
    next: usize,
    preview: bool,
    cached: Option<(usize, String)>,
}

enum Source {
    Files(Files),
    Buffers,
    Workspaces(Vec<session::WorkspaceId>),
    Remote(session::WorkspaceId, Vec<String>),
    Export(Vec<session::WorkspaceId>, String),
    Network(Vec<Option<NetworkAction>>),
    Review(Option<Box<Comparison>>),
    Headings { offsets: Vec<Heading>, version: TextVersion, top: usize },
    Search(Box<Search>),
}

pub struct Heading {
    pub offset: usize,
    pub depth: usize,
    parent: Option<usize>,
    pub title: String,
    line: usize,
}

pub struct PickerPage<'a> {
    pub rows: Vec<PickerRow<'a>>,
    pub preview: Vec<String>,
    pub selected: usize,
    pub start: usize,
    pub count: usize,
    pub status: PickerStatus,
}

/// Reason to show when the picker has no visible rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerStatus {
    NoFiles,
    NoBuffers,
    NoWorkspaces,
    NoHeadings,
    EmptyQuery,
    Searching,
    Incomplete,
    NoLines,
}

#[derive(Debug, PartialEq)]
pub enum PickerRow<'a> {
    File {
        path: &'a str,
        preview: &'a str,
    },
    Heading {
        parents: Vec<&'a str>,
        title: &'a str,
        line: usize,
    },
    Search {
        path: &'a Path,
        chat: bool,
        line: usize,
        column: usize,
        snippet: &'a str,
        highlight: Range<usize>,
    },
}

pub struct Picker {
    source: Source,
    names: Vec<String>,
    // A missing entry is uninspected; None is a rejected file.
    labels: HashMap<usize, Option<(String, String)>>,
    matcher: Matcher,
    utf32: Vec<char>,
    // Sort by descending score, then by index in the sorted file list.
    hits: Vec<(Reverse<u32>, usize)>,
    selected: usize,
    previous: Mode,
}

impl Picker {
    fn file_names(root: &Path) -> Result<Vec<String>> {
        read_dir(root)?;
        let mut names = Vec::new();
        for entry in WalkBuilder::new(root).require_git(false).build().flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if let Some(name) = entry
                .path()
                .strip_prefix(root)
                .ok()
                .and_then(|p| p.to_str())
                .filter(|p| !p.chars().any(char::is_control))
            {
                names.push(name.to_owned());
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    fn local_files(root: &Path) -> Result<Vec<String>> {
        let args = Project { project: project_id(root) };
        local_read("files", args, |_| Self::file_names(root))
    }

    fn files(root: PathBuf, previous: Mode) -> Result<Self> {
        let names = Self::local_files(&root)?;
        let files = Files { root, ..Default::default() };
        Ok(Self::new(Source::Files(files), names, previous, 0, Config::DEFAULT.match_paths()))
    }
}

impl Buffer {
    pub fn headings(&mut self) -> Vec<Heading> {
        let text = self.text.as_str();
        let tree = self.markdown.tree(text);
        let mut cursor = tree.walk();
        let mut parents: Vec<(usize, usize)> = Vec::new();
        let mut offsets = Vec::new();
        'walk: loop {
            let node = cursor.node();
            if matches!(node.kind(), "atx_heading" | "setext_heading") {
                let level = if node.kind() == "atx_heading" {
                    node.named_child(0).unwrap().byte_range().len()
                } else if node
                    .named_child(u32::try_from(node.named_child_count() - 1).unwrap())
                    .unwrap()
                    .kind()
                    == "setext_h1_underline"
                {
                    1
                } else {
                    2
                };
                let content = node
                    .child_by_field_name("heading_content")
                    .map_or("", |n| &text[n.byte_range()]);
                let mut title = content.split_whitespace().collect::<Vec<_>>().join(" ");
                if node.kind() == "atx_heading" && title.ends_with('#') {
                    let prefix = title.trim_end_matches('#');
                    if prefix.is_empty() || prefix.ends_with(' ') {
                        title.truncate(prefix.trim_end().len());
                    }
                }
                title.retain(|c| !c.is_control());
                if title.is_empty() {
                    title.push_str("(untitled heading)");
                }
                parents.retain(|(l, _)| *l < level);
                let parent = parents.last().map(|&(_, i)| i);
                parents.push((level, offsets.len()));
                offsets.push(Heading {
                    offset: node.start_byte(),
                    depth: parents.len() - 1,
                    parent,
                    title,
                    line: node.start_position().row + 1,
                });
            } else if cursor.goto_first_child() {
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    break 'walk;
                }
            }
        }
        offsets
    }
}

impl Picker {
    fn headings(buffer: &mut Buffer, previous: Mode) -> Self {
        let offsets = buffer.headings();
        let mut names = Vec::with_capacity(offsets.len());
        for h in &offsets {
            names.push(match h.parent {
                Some(i) => format!("{} › {}", names[i], h.title),
                None => h.title.clone(),
            });
        }
        let selected = offsets.partition_point(|h| h.offset <= buffer.head).saturating_sub(1);
        Self::new(
            Source::Headings {
                offsets,
                version: buffer.text_version.clone(),
                top: 0,
            },
            names,
            previous,
            selected,
            Config::DEFAULT,
        )
    }
    fn new(
        mut source: Source,
        names: Vec<String>,
        previous: Mode,
        selected: usize,
        config: Config,
    ) -> Self {
        let mut hits = (0..names.len()).map(|i| (Reverse(0), i)).collect::<Vec<_>>();
        if let Source::Files(files) = &mut source {
            files.ranked = take(&mut hits);
        }
        Self {
            source,
            names,
            labels: HashMap::new(),
            matcher: Matcher::new(config),
            utf32: Vec::new(),
            hits,
            selected,
            previous,
        }
    }
    pub(super) fn prefix(&self) -> &'static str {
        match self.source {
            Source::Files(_) | Source::Remote(..) => "Files: ",
            Source::Buffers => "Buffers: ",
            Source::Workspaces(_) => "Workspaces: ",
            Source::Export(..) => "Save to: ",
            Source::Network(_) => "Network (Esc to return): ",
            Source::Review(Some(_)) => "Ctrl-R restore owner copy · Esc keep draft: ",
            Source::Review(None) => "Review (Esc to return): ",
            Source::Headings { .. } => "TOC: ",
            Source::Search(_) => "Search: ",
        }
    }
    pub fn filter(&mut self, query: &str) {
        self.selected = 0;
        let ranked = match &mut self.source {
            Source::Search(search) => return search.query(query),
            Source::Files(files) => {
                self.hits.clear();
                files.next = 0;
                &mut files.ranked
            }
            Source::Workspaces(_)
            | Source::Remote(..)
            | Source::Export(..)
            | Source::Network(_)
            | Source::Review(_)
            | Source::Buffers
            | Source::Headings { .. } => &mut self.hits,
        };
        let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
        ranked.clear();
        ranked.extend(self.names.iter().enumerate().filter_map(|(i, name)| {
            let score = pattern.score(Utf32Str::new(name, &mut self.utf32), &mut self.matcher)?;
            Some((Reverse(score), i))
        }));
        ranked.sort_unstable();
    }
    fn fill(&mut self, count: usize) {
        let Source::Files(files) = &mut self.source else {
            return;
        };
        while self.hits.len() < count {
            let Some(hit @ (_, i)) = files.ranked.get(files.next).copied() else {
                break;
            };
            files.next += 1;
            if self
                .labels
                .entry(i)
                .or_insert_with(|| file_label(&files.root, &self.names[i]))
                .is_some()
            {
                self.hits.push(hit);
            }
        }
    }
    fn preview_lines(&mut self) -> impl Iterator<Item = &str> {
        if matches!(&self.source, Source::Files(files) if files.preview) {
            self.fill(self.selected + 1);
        }
        let Source::Files(files) = &mut self.source else {
            return "".lines().take(4);
        };
        let id = self
            .hits
            .get(self.selected)
            .map(|&(_, i)| i)
            .filter(|_| files.preview);
        if files.cached.as_ref().map(|c| c.0) != id {
            files.cached = id.map(|i| {
                let path = files.root.join(&self.names[i]);
                let mut bytes = Vec::new();
                let read = File::open(path).and_then(|f| f.take(8192).read_to_end(&mut bytes));
                let text = match read {
                    Err(e) => e.to_string(),
                    Ok(_) if bytes.contains(&0) => "Binary file".into(),
                    Ok(0) => "Empty file".into(),
                    Ok(_) => String::from_utf8_lossy(&bytes)
                        .chars()
                        .map(|c| if c == '\n' || !c.is_control() { c } else { ' ' })
                        .collect(),
                };
                (i, text)
            });
        }
        files.cached.as_ref().map_or("", |c| c.1.as_str()).lines().take(4)
    }
    fn len(&self) -> usize {
        match &self.source {
            Source::Search(search) => search.results.len(),
            _ => self.hits.len(),
        }
    }
    pub fn navigate(&mut self, k: K, page: usize) -> bool {
        if let Some(step) = Step::from_key(k) {
            match step {
                Step::Previous if self.selected == 0 => self.fill(usize::MAX),
                Step::Next => self.fill(self.selected + 2),
                _ => (),
            }
            self.selected = step.index(Some(self.selected), self.len().max(1));
            return true;
        }
        match k {
            K::End => self.fill(usize::MAX),
            K::PageDown => self.fill(self.selected + page + 1),
            _ => (),
        }
        let len = self.len().max(1);
        self.selected = match k {
            K::Home => 0,
            K::End => len - 1,
            K::PageUp => self.selected.saturating_sub(page),
            K::PageDown => (self.selected + page).min(len - 1),
            _ => return false,
        };
        true
    }
    fn page_start(&mut self, max: usize) -> usize {
        let start = if let Source::Headings { top, .. } = &mut self.source {
            *top = (*top)
                .min(self.selected)
                .max((self.selected + 1).saturating_sub(max))
                .min(self.hits.len().saturating_sub(max));
            *top
        } else {
            (self.selected / max.max(1)) * max
        };
        self.fill(start + max);
        start
    }
    fn status(&self) -> PickerStatus {
        match &self.source {
            Source::Files(_) | Source::Remote(..) => PickerStatus::NoFiles,
            Source::Buffers => PickerStatus::NoBuffers,
            Source::Workspaces(_) | Source::Export(..) => PickerStatus::NoWorkspaces,
            Source::Network(_) | Source::Review(_) => PickerStatus::NoLines,
            Source::Headings { .. } => PickerStatus::NoHeadings,
            Source::Search(search) => search.status(),
        }
    }
}

/// Read the same bounded text sample used to decide whether to show a file in the picker.
pub fn text_file_prefix(file: &mut File) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(512);
    file.by_ref().take(512).read_to_end(&mut bytes).ok()?;
    if bytes.iter().any(|b| b.is_ascii_control() && !b.is_ascii_whitespace())
        || std::str::from_utf8(&bytes).is_err_and(|e| bytes.len() < 512 || e.error_len().is_some())
    {
        return None;
    }
    Some(bytes)
}

fn file_label(root: &Path, name: &str) -> Option<(String, String)> {
    let mut file = File::open(root.join(name)).ok()?;
    let mut bytes = text_file_prefix(&mut file)?;
    if bytes.len() == 512 {
        file.take(8192 - 512).read_to_end(&mut bytes).ok()?;
    }
    Some(if bytes.contains(&0) {
        (name.to_owned(), String::new())
    } else {
        picker_label(name, &String::from_utf8_lossy(&bytes))
    })
}

fn suffixes(path: &Path) -> impl Iterator<Item = &Path> {
    path.ancestors().skip(1).map(|p| path.strip_prefix(p).unwrap())
}

fn picker_label(name: &str, text: &str) -> (String, String) {
    let Some(line) = text.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return (name.to_owned(), String::new());
    };
    let preview: String = line
        .chars()
        .take(120)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    (name.to_owned(), preview)
}

#[cfg(test)]
fn paths(e: &mut Editor, height: usize) -> Vec<(&str, bool)> {
    e.rows = height;
    let page = e.picker_page().unwrap();
    page.rows
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            let (PickerRow::Heading { title: path, .. } | PickerRow::File { path, .. }) = row
            else {
                panic!()
            };
            (path, page.start + i == page.selected)
        })
        .collect()
}

#[test]
fn toc_scrolls_one_heading_at_a_time() {
    for height in [8, 12] {
        let text = (1..=20).map(|i| format!("# Chapter {i}\n")).collect::<String>();
        let mut e = Editor::default();
        e.buffer.text = text.clone().into();
        e.start_toc();
        let check = |e: &mut Editor, first, last, selected| {
            let rows = paths(e, height);
            assert_eq!(rows.len(), 8);
            assert_eq!(rows[0].0, first);
            assert_eq!(rows[7].0, last);
            assert_eq!(rows.iter().position(|row| row.1), Some(selected));
        };
        check(&mut e, "Chapter 1", "Chapter 8", 0);
        for _ in 0..7 {
            e.key(K::Down);
        }
        check(&mut e, "Chapter 1", "Chapter 8", 7);
        e.key(K::Down);
        check(&mut e, "Chapter 2", "Chapter 9", 7);
        e.key(K::Down);
        check(&mut e, "Chapter 3", "Chapter 10", 7);
        for _ in 0..7 {
            e.key(K::Up);
        }
        check(&mut e, "Chapter 3", "Chapter 10", 0);
        e.key(K::Up);
        check(&mut e, "Chapter 2", "Chapter 9", 0);
        assert_eq!(paths(&mut e, 1), [("Chapter 2", true)]);
        e.key(K::End);
        check(&mut e, "Chapter 13", "Chapter 20", 7);
        e.key(K::Down);
        check(&mut e, "Chapter 1", "Chapter 8", 0);
        e.key(K::Up);
        e.clipboard_paste("20".into());
        assert_eq!(paths(&mut e, 8), [("Chapter 20", true)]);
        e.key(K::Enter);
        assert_eq!(e.buffer.head, text.find("# Chapter 20").unwrap());
    }
}

#[test]
fn toc_filters_the_draft_and_jumps_to_the_selected_duplicate() {
    let text =
        "設計\n====\n\n## Windows\n### 検証 ###\n```md\n# ignored\n```\n\n## Linux\n### 検証\n";
    let mut e = Editor {
        buffer: Buffer {
            text: text.to_owned().into(),
            head: text.find("```md").unwrap(),
            dirty: true,
            ..Default::default()
        },
        ..Default::default()
    };
    for c in [' ', 's'] {
        assert!(e.space_key(K::Char(c), |_| unreachable!()));
    }
    assert_eq!(
        paths(&mut e, 8),
        [("設計", false), ("Windows", false), ("検証", true), ("Linux", false), ("検証", false)]
    );
    e.clipboard_paste("検証".into());
    let rows = e.picker_page().unwrap().rows;
    assert!(
        matches!(&rows[0], PickerRow::Heading { parents, .. } if parents == &["設計", "Windows"])
    );
    assert!(
        matches!(&rows[1], PickerRow::Heading { parents, .. } if parents == &["設計", "Linux"])
    );
    e.key(K::Down);
    e.key(K::Enter);
    assert_eq!(e.buffer.head, text.rfind("### 検証").unwrap());
    assert!(e.mode() == Mode::Normal && e.buffer.dirty);

    let revised = text.replace("設計", "概要");
    e.apply_format(&revised);
    e.apply_format(&format!("# 前書き\n\n{revised}"));
    e.start_toc();
    let rows = paths(&mut e, 8);
    assert_eq!(rows[0].0, "前書き");
    assert_eq!(rows[1].0, "概要");
}

#[test]
fn picker_respects_ignore_rules_and_preserves_dirty_buffer() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path();
    create_dir(root.join("docs"))?;
    write(root.join(".gitignore"), "old*\n")?;
    for name in ["docs/note.md", "設計メモ.md", "old設計.md"] {
        write(root.join(name), name)?;
    }
    write(root.join("memo.TXT"), "\n　\t\r\n  初稿\tです\n次の行")?;
    write(root.join("memo.json"), "{}")?;
    write(root.join("README"), "notes")?;
    write(root.join("binary.md"), b"\x00binary")?;
    let mut e = Editor {
        path: root.join("docs/note.md"),
        buffer: Buffer {
            text: "draft".to_owned().into(),
            dirty: true,
            ..Default::default()
        },
        ..Default::default()
    };
    e.start_picker(false)?;
    e.rows = 8;
    let rows = e.picker_page().unwrap().rows;
    assert_eq!(rows.len(), 5);
    assert!(rows.contains(&PickerRow::File { path: "README", preview: "notes" }));
    assert!(rows.contains(&PickerRow::File { path: "memo.json", preview: "{}" }));
    assert!(
        !rows
            .iter()
            .any(|r| matches!(r, PickerRow::File { path: "binary.md", .. }))
    );
    assert!(rows.contains(&PickerRow::File { path: "memo.TXT", preview: "初稿 です" }));
    e.clipboard_paste("設計".into());
    e.key(K::Tab);
    assert_eq!(e.picked_path(), Some(root.join("設計メモ.md")));
    e.key(K::Enter);
    assert_eq!(e.buffer.text.as_str(), "draft");
    assert!(e.msg.contains("Unsaved"));
    let mut session = Session::default();
    session.tabs.push(e);
    session.active().start_picker(false)?;
    session.active().clipboard_paste("設計".into());
    assert_eq!(session.workspace_key(K::Enter, KeyModifiers::NONE), Some(Outcome::Done));
    assert_eq!(session.active().path, root.join("設計メモ.md"));
    assert_eq!(session.tabs[0].buffer.text(), "draft");
    assert!(session.tabs[0].mode() != Mode::Files);
    Ok(())
}

#[test]
fn file_picker_checks_offscreen_paths_when_they_first_match() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path();
    for (name, data) in [("a", "\0"), ("b", "first"), ("c", "\0"), ("d", "last")] {
        write(root.join(name), data)?;
    }
    let mut e = Editor { path: root.join("draft"), ..Default::default() };
    e.start_picker(false)?;
    e.rows = 1;
    assert_eq!(e.picker_page().unwrap().rows, [PickerRow::File { path: "b", preview: "first" }]);
    write(root.join("c"), "now text")?;
    e.clipboard_paste("c".into());
    assert_eq!(e.picked_path(), Some(root.join("c")));
    assert_eq!(e.picker_page().unwrap().rows, [PickerRow::File { path: "c", preview: "now text" }]);
    e.key(K::Backspace);
    e.key(K::BackTab);
    assert_eq!(e.picked_path(), Some(root.join("d")));
    e.key(K::Tab);
    assert_eq!(e.picked_path(), Some(root.join("b")));
    Ok(())
}

#[test]
fn buffer_labels_stay_distinct_when_filtering_by_a_hidden_parent() {
    let work = Path::new("work").join("docs").join("README.md");
    let home = Path::new("home").join("docs").join("README.md");
    let mut session = Session {
        tabs: [
            Path::new("archive").join(&work),
            Path::new("local").join(&home),
            Path::new("local").join("notes.md"),
            PathBuf::new(),
        ]
        .map(|path| Editor { path, ..Default::default() })
        .into(),
        ..Default::default()
    };
    session.start_buffer_picker();
    let work = work.to_str().unwrap();
    let home = home.to_str().unwrap();
    assert_eq!(
        paths(session.active(), 8),
        [(work, true), (home, false), ("notes.md", false), ("[scratch]", false)]
    );
    session.active().clipboard_paste("archive".into());
    assert_eq!(paths(session.active(), 8), [(work, true)]);
}

impl Session {
    fn show_choices(&mut self, source: Source, choices: Vec<(String, String)>, selected: usize) {
        let names = choices
            .iter()
            .map(|(label, detail)| format!("{label} {detail}"))
            .collect();
        let mut picker = Picker::new(
            source,
            names,
            self.active().mode(),
            selected,
            Config::DEFAULT.match_paths(),
        );
        for (index, pair) in choices.into_iter().enumerate() {
            picker.labels.insert(index, Some(pair));
        }
        self.active().show_picker(picker);
    }

    pub(super) fn remote_picker(&mut self, target: session::WorkspaceId, rows: Vec<String>) {
        if rows.is_empty() {
            self.switch_to_workspace(target);
            self.prompt_file_command(Builtin::NewFile, "");
            return;
        }
        let detail = target.label().replace(char::is_control, " ");
        let choices = rows
            .iter()
            .map(|path| (path.replace(char::is_control, "◆"), detail.clone()))
            .collect();
        self.show_choices(Source::Remote(target, rows), choices, 0);
    }

    pub(super) fn remote_files_target(&self) -> Option<&session::WorkspaceId> {
        let tab = self
            .tabs
            .get(self.panes.active())
            .or(self.project_prompt.as_deref())?;
        let InputState::Picker(p) = &tab.interaction.input else { return None };
        let Source::Remote(id, _) = &p.source else { return None };
        Some(id)
    }

    pub(super) fn refresh_remote_files(
        &mut self,
        target: session::WorkspaceId,
        rows: Vec<String>,
    ) -> bool {
        if self.remote_files_target() != Some(&target) {
            return false;
        }
        let e = self.active();
        let InputState::Picker(p) = &mut e.interaction.input else { return false };
        let Source::Remote(_, items) = &p.source else { return false };
        if items == &rows {
            return false;
        }
        let selected = p.hits.get(p.selected).map(|&(_, i)| items[i].clone());
        let detail = target.label().replace(char::is_control, " ");
        p.labels.clear();
        p.names.clear();
        for (i, name) in rows.iter().enumerate() {
            let label = name.replace(char::is_control, "◆");
            p.names.push(format!("{label} {detail}"));
            p.labels.insert(i, Some((label, detail.clone())));
        }
        let index = rows.iter().position(|name| Some(name) == selected.as_ref());
        p.source = Source::Remote(target, rows);
        p.filter(&e.cmd);
        p.selected = p.hits.iter().position(|&(_, i)| Some(i) == index).unwrap_or(0);
        true
    }

    pub(super) fn export_picker(&mut self, path: &str) {
        let (ids, choices) = self
            .network
            .projects
            .iter()
            .filter_map(|p| {
                let session::WorkspaceId::Remote { peer, .. } = &p.id else {
                    return None;
                };
                Some((p.id.clone(), (p.id.label(), self.network.project_label(&p.id, peer, None))))
            })
            .unzip();
        self.show_choices(Source::Export(ids, path.to_owned()), choices, 0);
    }

    pub fn show_network(&mut self, network: &Network) {
        let mut actions = Vec::new();
        let mut rows = Vec::new();
        for (label, detail, action) in self.network_rows(network) {
            for line in detail.lines() {
                let hint = action.as_ref().map_or_default(|a| format!("Enter: {}", a.label()));
                rows.push((format!("{label}  {line}"), hint));
                actions.push(action.clone());
            }
        }
        self.show_choices(Source::Network(actions), rows, 0);
    }

    pub(super) fn show_review(&mut self, display: &str) {
        self.show_comparison(display, None);
    }

    pub(super) fn show_comparison(&mut self, display: &str, comparison: Option<Box<Comparison>>) {
        let choices = display
            .lines()
            .map(|line| (line.replace(char::is_control, " "), String::new()))
            .collect();
        self.show_choices(Source::Review(comparison), choices, 0);
    }

    pub(super) fn restore_reviewed_copy(&mut self) -> bool {
        let editor = self.active();
        let InputState::Picker(picker) = &mut editor.interaction.input else { return false };
        let Source::Review(comparison) = &mut picker.source else { return false };
        let Some(comparison) = comparison.take() else { return false };
        editor.close_picker();
        comparison.restore(editor);
        true
    }

    pub(super) fn start_workspace_picker(&mut self) {
        self.show_choices(
            Source::Workspaces(self.choices()),
            self.workspace_choices(),
            self.active_workspace_index(),
        );
    }

    pub(super) fn start_buffer_picker(&mut self) {
        let names = self
            .tabs
            .iter()
            .map(|e| {
                if e.path.as_os_str().is_empty() {
                    e.title()
                } else {
                    e.path.to_string_lossy().replace(char::is_control, "◆")
                }
            })
            .collect();
        let index = self.panes.active();
        let mut picker = Picker::new(
            Source::Buffers,
            names,
            self.active().mode(),
            index,
            Config::DEFAULT.match_paths(),
        );
        let mut counts = HashMap::new();
        for name in &picker.names {
            for suffix in suffixes(Path::new(name)) {
                *counts.entry(suffix).or_insert(0usize) += 1;
            }
        }
        for (i, e) in self.tabs.iter().enumerate() {
            let path = Path::new(&picker.names[i]);
            let suffix = suffixes(path).find(|s| counts[s] == 1).unwrap_or(path);
            let mut name = suffix.to_string_lossy().into_owned();
            if e.buffer.dirty {
                name.push_str(" [+]");
            }
            picker.labels.insert(i, Some(picker_label(&name, &e.buffer.text)));
        }
        for (name, e) in picker.names.iter_mut().zip(&self.tabs) {
            if e.buffer.dirty {
                name.push_str(" [+]");
            }
        }
        let e = self.active();
        e.msg.clear();
        e.show_picker(picker);
    }
    pub(super) fn workspace_picker_key(&mut self, key: K) -> Option<Outcome> {
        if self.active().pending() == Pending::Space
            && let Some(PrefixCommand::Workspace(command)) =
                PrefixCommand::bound(Pending::Space, key)
        {
            self.active().navigation().unwrap().pending = Pending::None;
            self.active().msg.clear();
            return Some(self.run_workspace(command));
        } else if key == K::Enter
            && let InputState::Picker(p) = &self.active().interaction.input
        {
            match &p.source {
                Source::Files(_) => {
                    let path = self.active().picked_path()?;
                    self.active().close_picker();
                    if let Err(err) = self.add(Some(path)) {
                        self.active().msg = err.to_string();
                    }
                }
                Source::Workspaces(ids) => {
                    if let Some(&(_, i)) = p.hits.get(p.selected) {
                        let id = ids[i].clone();
                        self.active().close_picker();
                        if let Err(err) = self.activate_workspace(id) {
                            self.active().msg = err.to_string();
                        }
                    }
                }
                Source::Remote(id, items) => {
                    let &(_, i) = p.hits.get(p.selected)?;
                    let path = items[i].clone();
                    let target = id.clone();
                    self.active().close_picker();
                    if let Err(e) = self.remote_read(target, &path, 0) {
                        self.active().msg = e.to_string();
                    }
                }
                Source::Export(ids, path) => {
                    let &(_, i) = p.hits.get(p.selected)?;
                    let target = ids[i].clone();
                    let path = path.clone();
                    self.active().close_picker();
                    if let Err(e) = self.save_remote(target, &path, None, Builtin::Write) {
                        self.active().msg = e.to_string();
                    }
                }
                Source::Network(actions) => {
                    let action = p.hits.get(p.selected).and_then(|&(_, i)| actions[i].clone());
                    self.active().close_picker();
                    if let Some(action) = action {
                        self.network_action(&action);
                    }
                }
                Source::Review(_) => self.active().close_picker(),
                Source::Buffers => {
                    if let Some(&(_, i)) = p.hits.get(p.selected) {
                        self.active().close_picker();
                        self.panes.select(i);
                    }
                }
                Source::Search(search) => {
                    if let Some(result) = search.results.get(p.selected).cloned() {
                        if matches!(result.target, project_search::Target::Chat(..)) {
                            let InputState::Picker(p) = &mut self.active().interaction.input else {
                                unreachable!()
                            };
                            let Source::Search(search) = &mut p.source else { unreachable!() };
                            search.preview = true;
                            search.expanded = !search.expanded;
                            return Some(Outcome::Done);
                        }
                        let query = self.suspend_search();
                        if let Err(err) = result.open(self, &query) {
                            self.active().msg = err.to_string();
                        }
                    }
                }
                Source::Headings { .. } => return None,
            }
        } else {
            return None;
        }
        Some(Outcome::Done)
    }

    pub fn suspend_search(&mut self) -> String {
        let workspace = self.workspace_id().clone();
        let ed = self.active();
        let InputState::Picker(p) = &mut ed.interaction.input else { unreachable!() };
        let Source::Search(search) = replace(&mut p.source, Source::Buffers) else {
            unreachable!()
        };
        let query = ed.cmd.clone();
        let previous = Previous {
            workspace,
            query: query.clone(),
            selected: p.selected,
            search,
        };
        ed.close_picker();
        self.previous_search = Some(previous);
        query
    }

    pub fn show_chat_context(&mut self, id: i64, position: Option<usize>) -> Result<()> {
        let db = self
            .sqlite_history
            .clone()
            .ok_or_else(|| Error::other("No chat history"))?;
        let pos = position.unwrap_or(0);
        let messages = context(&db, None, id, pos as i64, 0, 0, 400)?;
        let message = messages.first().ok_or_else(|| Error::other("Message not found"))?;
        self.previous_search = None;
        self.start_global_search()?;
        let InputState::Picker(p) = &mut self.active().interaction.input else { unreachable!() };
        let Source::Search(search) = &mut p.source else { unreachable!() };
        search.show_message(db, id, pos, &message.text);
        Ok(())
    }

    pub fn search_quote(&mut self) -> Result<String> {
        self.active().search_hit()?.link(self, true, true)
    }

    pub(super) fn search_link(&mut self, permanent: bool) -> Result<String> {
        self.active().search_hit()?.link(self, permanent, false)
    }

    pub fn show_search(&mut self, query: &str, thread: i64, position: usize) -> Result<()> {
        self.previous_search = None;
        self.start_global_search()?;
        let ed = self.active();
        let InputState::Picker(p) = &mut ed.interaction.input else { unreachable!() };
        let Source::Search(search) = &mut p.source else { unreachable!() };
        search.request = Some((query.to_owned(), thread, position));
        ed.prompt_replace(0..0, query);
        Ok(())
    }

    pub(super) fn start_global_search(&mut self) -> Result<()> {
        let remote = matches!(self.workspace_id(), session::WorkspaceId::Remote { .. });
        let root = if remote {
            PathBuf::new()
        } else {
            self.active().project_root(&current_dir()?).to_owned()
        };
        let (search, selected, query) = match self.previous_search.take() {
            Some(prev) if &prev.workspace == self.workspace_id() && prev.search.root == root => {
                (prev.search, prev.selected, prev.query)
            }
            _ => {
                let mut search = Search::new(root);
                if remote {
                    search.remote = Some(Default::default());
                    search.filter = SearchFilter::Files;
                }
                (Box::new(search), 0, String::new())
            }
        };
        let ed = self.active();
        ed.show_picker(Picker::new(
            Source::Search(search),
            Vec::new(),
            ed.mode(),
            selected,
            Config::DEFAULT,
        ));
        ed.cmd = query;
        Ok(())
    }

    pub fn project_search_running(&self) -> bool {
        self.tabs.iter().chain(self.project_prompt.as_deref()).any(|tab| {
            let InputState::Picker(picker) = &tab.interaction.input else {
                return false;
            };
            matches!(&picker.source, Source::Search(search) if search.running(picker.selected))
        })
    }

    pub fn poll_project_search(&mut self) -> bool {
        let mut changed = false;
        for i in 0..self.tabs.len().max(1) {
            let Some(tab) = self.tabs.get(i).or(self.project_prompt.as_deref()) else {
                break;
            };
            let Some((search, _)) = tab.search_picker() else {
                continue;
            };
            let start = (search.remote.is_none() && search.ready()).then(|| {
                (search.start(self, &tab.cmd), self.sqlite_history.clone().unwrap_or_default())
            });
            let tab = if self.tabs.is_empty() { self.active() } else { &mut self.tabs[i] };
            let InputState::Picker(picker) = &mut tab.interaction.input else {
                continue;
            };
            let Source::Search(search) = &mut picker.source else {
                continue;
            };
            if search.remote.is_some() {
                if let Some((token, lifetime)) = search.request_page(picker.selected) {
                    let offset = search.results.len();
                    let query = tab.cmd.clone();
                    self.queue_search(token, lifetime, query, offset);
                    changed = true;
                }
                continue;
            }
            changed |= search.poll(picker.selected, start);
        }
        changed
    }

    pub(super) fn pending_search(&mut self, token: &str) -> Option<&mut Search> {
        let matches =
            |s: &Search| s.remote.as_ref().and_then(|r| r.pending.as_deref()) == Some(token);
        if let Some(prev) = &mut self.previous_search
            && matches(&prev.search)
        {
            return Some(&mut prev.search);
        }
        self.tabs
            .iter_mut()
            .chain(self.project_prompt.as_deref_mut())
            .chain(self.parked.iter_mut().flat_map(|w| &mut w.tabs))
            .find_map(|tab| {
                let InputState::Picker(p) = &mut tab.interaction.input else { return None };
                let Source::Search(s) = &mut p.source else { return None };
                matches(s).then_some(s.as_mut())
            })
    }
}

impl Editor {
    fn search_picker(&self) -> Option<(&Search, usize)> {
        let InputState::Picker(p) = &self.interaction.input else {
            return None;
        };
        let Source::Search(s) = &p.source else {
            return None;
        };
        Some((s, p.selected))
    }
    pub fn global_search(&self) -> bool {
        self.search_picker().is_some()
    }
    fn search_hit(&self) -> Result<Entry> {
        self.search_picker()
            .and_then(|(s, i)| s.results.get(i).cloned())
            .ok_or_else(|| Error::other("No search result selected"))
    }
    pub fn search_filter(&self) -> SearchFilter {
        self.search_picker().map_or(SearchFilter::All, |(s, _)| s.filter)
    }
    pub fn cycle_search_filter(&mut self, backwards: bool) {
        let InputState::Picker(p) = &mut self.interaction.input else {
            return;
        };
        let Source::Search(s) = &mut p.source else {
            return;
        };
        if s.remote.is_some() {
            return;
        }
        s.filter = s.filter.cycle(backwards);
        p.filter(&self.cmd);
    }
    pub fn search_preview(&self) -> Option<(&str, &str, usize)> {
        let (s, i) = self.search_picker()?;
        s.context(i)
    }
    pub fn search_messages(&self) -> Option<&[Excerpt]> {
        let (s, i) = self.search_picker()?;
        s.messages(i)
    }
    pub fn search_chat(&self) -> Option<(i64, usize)> {
        let (s, i) = self.search_picker()?;
        match s.results.get(i)?.target {
            project_search::Target::Chat(id, pos) => Some((id, pos)),
            _ => None,
        }
    }
    pub fn search_progress(&self) -> Option<SearchProgress<'_>> {
        self.search_picker().map(|(s, _)| s.progress())
    }
    pub fn search_chat_expanded(&self) -> bool {
        self.search_chat().is_some() && self.search_picker().is_some_and(|(s, _)| s.expanded)
    }
    pub(super) fn jump_to_position(&mut self, coords: Position) {
        let doc = self.buffer.document();
        let pos = pos_at_coords(doc.slice(..), coords, true);
        self.buffer.set_selection(&doc, Selection::single(pos, pos));
    }
    pub fn picker_page(&mut self) -> Option<PickerPage<'_>> {
        if self.japanese_active_clause().is_some() {
            return None;
        }
        let InputState::Picker(p) = &mut self.interaction.input else {
            return None;
        };
        let limit = self.rows.clamp(1, 8);
        let preview = p.preview_lines().map(str::to_owned).collect();
        let start = p.page_start(limit);
        let p = &**p;
        let rows = (start..p.len())
            .take(limit)
            .map(|i| match &p.source {
                Source::Search(s) => {
                    let Entry { hit, target } = &s.results[i];
                    PickerRow::Search {
                        path: hit.path.strip_prefix(&s.root).unwrap_or(&hit.path),
                        chat: matches!(target, project_search::Target::Chat(..)),
                        line: hit.line + 1,
                        column: hit.column + 1,
                        snippet: &hit.snippet,
                        highlight: hit.highlight.clone(),
                    }
                }
                Source::Headings { offsets, .. } => {
                    let h = &offsets[p.hits[i].1];
                    let mut parents = Vec::new();
                    let mut parent = h.parent;
                    while let Some(index) = parent {
                        parents.push(offsets[index].title.as_str());
                        parent = offsets[index].parent;
                    }
                    parents.reverse();
                    PickerRow::Heading { parents, title: &h.title, line: h.line }
                }
                Source::Files(_)
                | Source::Buffers
                | Source::Workspaces(_)
                | Source::Remote(..)
                | Source::Export(..)
                | Source::Network(_)
                | Source::Review(_) => {
                    let (path, preview) = p.labels[&p.hits[i].1].as_ref().unwrap();
                    PickerRow::File { path, preview }
                }
            })
            .collect();
        Some(PickerPage {
            rows,
            preview,
            start,
            count: p.len(),
            selected: p.selected,
            status: p.status(),
        })
    }

    pub fn select_picker_row(&mut self, index: usize) -> bool {
        let InputState::Picker(p) = &mut self.interaction.input else {
            return false;
        };
        if index >= p.len() {
            return false;
        }
        p.selected = index;
        if let Source::Search(s) = &mut p.source {
            s.results_focused = true;
        }
        true
    }

    pub fn search_results_focused(&self) -> bool {
        self.search_picker().is_some_and(|(s, _)| s.results_focused)
    }

    pub fn focus_search_input(&mut self) {
        if let InputState::Picker(p) = &mut self.interaction.input
            && let Source::Search(s) = &mut p.source
        {
            s.results_focused = false;
        }
    }

    pub fn picker_nav(&mut self, k: K) -> bool {
        if self.search_results_focused() {
            match k {
                K::Char('p') => {
                    self.toggle_preview();
                    return true;
                }
                K::Left | K::Right => {
                    self.focus_search_input();
                    return true;
                }
                _ => (),
            }
        }
        let InputState::Picker(picker) = &mut self.interaction.input else {
            return false;
        };
        let moved = picker.navigate(k, self.rows.clamp(1, 8));
        if moved && let Source::Search(s) = &mut picker.source {
            s.results_focused = !s.results.is_empty();
        }
        moved
    }
    pub fn toggle_preview(&mut self) {
        if let InputState::Picker(picker) = &mut self.interaction.input {
            match &mut picker.source {
                Source::Files(files) => files.preview = !files.preview,
                Source::Search(s) => {
                    s.preview = !s.preview;
                    s.expanded = false;
                }
                _ => (),
            }
        }
    }
    pub fn start_picker(&mut self, cwd: bool) -> Result<()> {
        let current = current_dir()?;
        let root = if cwd { current.as_path() } else { self.project_root(&current) };
        self.show_picker(Picker::files(root.to_owned(), self.mode())?);
        Ok(())
    }
    pub fn project_root<'a>(&'a self, current: &'a Path) -> &'a Path {
        if let Some(root) = &self.context.root {
            return root;
        }
        let base = self.path.parent().filter(|p| p.is_absolute()).unwrap_or(current);
        base.ancestors().find(|p| p.join(".git").exists()).unwrap_or(base)
    }
    pub(super) fn start_toc(&mut self) {
        let previous = self.mode();
        let picker = Picker::headings(&mut self.buffer, previous);
        self.show_picker(picker);
    }
    fn show_picker(&mut self, picker: Picker) {
        self.cmd.clear();
        self.prompt_cursor = None;
        self.set_input(InputState::Picker(Box::new(picker)));
    }
    pub(super) fn picked_path(&mut self) -> Option<PathBuf> {
        let InputState::Picker(f) = &mut self.interaction.input else {
            return None;
        };
        f.fill(f.selected + 1);
        let &(_, i) = f.hits.get(f.selected)?;
        let Source::Files(files) = &f.source else {
            return None;
        };
        Some(files.root.join(&f.names[i]))
    }
    pub(super) fn jump_to_heading(&mut self) {
        let InputState::Picker(f) = &self.interaction.input else {
            return;
        };
        let Source::Headings { offsets, version, .. } = &f.source else {
            return;
        };
        if version != &self.buffer.text_version {
            self.close_picker();
            self.start_toc();
            return;
        }
        let Some(&(_, i)) = f.hits.get(f.selected) else {
            return;
        };
        let at = offsets[i].offset;
        self.close_picker();
        let doc = self.buffer.document();
        let pos = doc.byte_to_char(at);
        self.buffer.set_selection(&doc, Selection::single(pos, pos));
    }
    pub(super) fn close_picker(&mut self) {
        let InputState::Picker(picker) = &self.interaction.input else {
            return;
        };
        self.set_mode(picker.previous);
        self.cmd.clear();
        self.prompt_cursor = None;
    }
}
