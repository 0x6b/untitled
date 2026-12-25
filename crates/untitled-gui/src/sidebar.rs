#[cfg(test)]
use std::fs::create_dir;
#[cfg(test)]
use std::fs::create_dir_all;
#[cfg(test)]
use std::fs::remove_file;
#[cfg(test)]
use std::fs::rename;
#[cfg(test)]
use std::fs::write;
#[cfg(test)]
use std::process;
#[cfg(test)]
use std::time::UNIX_EPOCH;
use std::{
    cell::{Cell, OnceCell, Ref, RefCell},
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fs::{File, metadata, read_dir},
    io::{Read, Result},
    iter::once,
    mem::take,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

#[cfg(test)]
use rune::Env;
#[cfg(test)]
use rune::Key;
#[cfg(test)]
use rune::KeyEvent;
#[cfg(test)]
use rune::PhysicalKeyCode;
#[cfg(test)]
use rune::Runtime;
use rune::{Color, El, ScrollSpec, TextHighlight, TextStyle, Tx, col, el, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, FileNode, FileTree, IconButton, IconButtonVariant, Kit,
    Markdown, MissingImage, ScrollBar, SidebarHeader, Tree, TreeItem, TreeModel, TreeStyle,
    markdown::Highlight,
    shell::{Sidebar, SplitPane},
};
use untitled_app::editor::{
    Editor, Heading, Mode, TextVersion, is_markdown,
    named::Builtin,
    remote::ExplorerMetadata,
    session::{FileOrder, WorkspaceId, absolute},
    text_file_prefix,
};
#[cfg(test)]
use untitled_app::test_support::tempdir;
use untitled_assistant::definitions::Definitions;
use untitled_host::open_external;
use untitled_markdown::front_matter_table;
use untitled_network::Network;

#[cfg(test)]
use crate::app;
#[cfg(test)]
use crate::tests::editor;
#[cfg(test)]
use crate::tests::focus_explorer;
#[cfg(test)]
use crate::tests::panel_key;
#[cfg(test)]
use crate::tests::repeat_key;
use crate::{
    GuiCommand, K, Menu, Mods, Panel, Session, SidebarFocus, Workspace,
    git_marks::file_color,
    icons::{CLOSE, EYE, explorer},
    markdown::MarkdownView,
    palette::prompt_field,
    view::{Metrics, solid_background},
};

fn file_path(editor: &Editor) -> Option<&Path> {
    (!editor.path.as_os_str().is_empty()
        && editor.ghosttext_source.is_none()
        && !editor.ghosttext_connected)
        .then_some(&editor.path)
}

struct BrowserEntry {
    path: PathBuf,
    metadata: ExplorerMetadata,
    directory: bool,
    open: bool,
    text: OnceCell<bool>,
    folded_name: OnceCell<Box<str>>,
}

impl BrowserEntry {
    fn new(path: PathBuf, directory: bool) -> Self {
        Self {
            path,
            metadata: ExplorerMetadata::default(),
            directory,
            open: false,
            text: OnceCell::new(),
            folded_name: OnceCell::new(),
        }
    }

    fn matches_name(&self, query: &str) -> bool {
        query.is_empty()
            || self
                .folded_name
                .get_or_init(|| {
                    self.path
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .to_lowercase()
                        .into_boxed_str()
                })
                .contains(query)
    }

    fn readable(&self) -> bool {
        self.directory
            || *self.text.get_or_init(|| {
                File::open(&self.path)
                    .ok()
                    .is_some_and(|mut file| text_file_prefix(&mut file).is_some())
            })
    }
}

#[derive(Default)]
pub struct Browser {
    dir: PathBuf,
    remote: Option<Arc<[String]>>,
    remote_preview: Option<Arc<str>>,
    active: Option<PathBuf>,
    entries: Vec<BrowserEntry>,
    rendered_files: RefCell<HashSet<usize>>,
    tree: TreeModel<FileNode<usize>>,
    error: Option<String>,
    order: FileOrder,
    focused: bool,
    applied: String,
    reveal: bool,
    filter: String,
    pub(super) editing_filter: Option<Box<Editor>>,
    expanded: bool,
    preview: RefCell<Option<FilePreview>>,
    outline: RefCell<Option<(TextVersion, Vec<Heading>)>>,
    pub(super) center_heading: Cell<bool>,
    pub wheel_anchor: Option<(TextVersion, usize)>,
    outline_view: Rc<Cell<Option<(usize, f32, f32)>>>,
    split: Option<f32>,
}

pub(super) struct FilePreview {
    path: PathBuf,
    pub(super) title: Option<String>,
    text: String,
    target: Option<(usize, Range<usize>)>,
    query: Option<String>,
}

impl FilePreview {
    fn read(path: PathBuf) -> Self {
        let bytes = File::open(&path).ok().and_then(|mut file| {
            let mut bytes = text_file_prefix(&mut file)?;
            if bytes.len() == 512 {
                file.take(8192 - 512).read_to_end(&mut bytes).ok()?;
            }
            Some(bytes)
        });
        let text = match bytes.as_deref() {
            None => "Preview unavailable".into(),
            Some([]) => "Empty file".into(),
            Some(bytes) => String::from_utf8_lossy(bytes),
        };
        Self::excerpt(path, &text)
    }

    fn excerpt(path: PathBuf, text: &str) -> Self {
        let mut file = Self::new(path, text);
        if is_markdown(&file.path)
            && let Some((mut table, end)) = front_matter_table(&file.text)
        {
            table.push('\n');
            file.text.replace_range(..end, &table);
        }
        file
    }

    pub(super) fn new(path: PathBuf, source: &str) -> Self {
        let mut text = String::with_capacity(source.len());
        let mut chars = source.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' if chars.peek() == Some(&'\n') => continue,
                '\n' => text.push('\n'),
                c if c.is_control() => text.push(' '),
                c => text.push(c),
            }
        }
        Self { path, title: None, text, target: None, query: None }
    }

    fn at_line(path: &str, source: &str, line: Option<usize>) -> Self {
        let mut file = Self::new(path.into(), source);
        if let Some(line) = line {
            let mut starts = once(0).chain(file.text.match_indices('\n').map(|(i, _)| i + 1));
            if let Some(start) = starts.nth(line - 1) {
                let end = starts.next().map_or(file.text.len(), |next| next - 1);
                file.target = Some((line, start..end));
            }
        }
        file
    }

    pub(super) fn search(ed: &Editor, matched: &str) -> Option<Self> {
        let (title, source, line) = ed.search_preview()?;
        let mut file = Self::at_line(title, source, Some(line));
        file.query = Some(matched.to_owned());
        Some(file)
    }

    pub(super) fn reference(path: &str, source: &str, line: Option<usize>, tx: &mut Tx) -> Self {
        let file = Self::at_line(path, source, line);
        if file.target.is_some() {
            tx.scroll_center_in_instant("ed-reference", "cited-line");
        } else {
            tx.scroll_to_instant("ed-reference", 0., 0.);
        }
        file
    }
}

#[test]
fn file_preview_targets_normalized_lines_without_splitting_unicode() {
    let file = FilePreview::at_line("note.txt", "猫\r\n犬\t\u{85}🌸\r!\n末尾", Some(2));
    assert_eq!(file.text, "猫\n犬  🌸 !\n末尾");
    let (line, range) = file.target.unwrap();
    assert_eq!(line, 2);
    assert_eq!(&file.text[range], "犬  🌸 !");
}

#[test]
fn files_preview_renders_only_markdown() {
    let dir = tempdir().unwrap();
    let source = "---\ntitle: '春 | 夏'\ndraft: false\n---\n# 日本語\n\n**太字**";
    for name in ["notes.md", "notes.MARKDOWN", "notes.txt"] {
        let path = dir.path().join(name);
        write(&path, source.replace('\n', "\r\n")).unwrap();
        let mut rt = editor("");
        rt.state.session.get_mut().add(Some(path)).unwrap();
        focus_explorer(&mut rt, dir.path());
        rt.key(KeyEvent { key: Key::Text("p".into()), mods: rune::Mods::NONE });
        rt.frame(0.05);
        assert!(rt.find("file-overlay").unwrap().0 < rt.find("editor").unwrap().0);
        let expected: &[&str] = if name == "notes.txt" {
            &[source]
        } else {
            &["title", "draft", "春 | 夏", "false", "太字"]
        };
        let elements = rt.elements();
        for &cell in expected {
            assert!(elements.iter().any(|e| e.text.as_deref() == Some(cell)), "{name}: {cell}");
        }
    }
}

impl Browser {
    pub fn git_paths(&self) -> Vec<PathBuf> {
        if self.remote.is_some() {
            return Vec::new();
        }
        self.rendered_files
            .borrow()
            .iter()
            .filter_map(|&i| self.entries.get(i))
            .filter(|e| !e.directory)
            .map(|e| e.path.clone())
            .collect()
    }

    fn read(dir: &Path, order: FileOrder) -> Self {
        let mut browser = Self {
            dir: dir.to_owned(),
            focused: true,
            order,
            ..Self::default()
        };
        browser.toggle_folder(dir);
        browser
    }

    fn toggle_folder(&mut self, dir: &Path) {
        self.error = None;
        let mut folder = self.entries.iter_mut().find(|entry| entry.path == dir);
        if self.remote.is_some() {
            if let Some(entry) = folder {
                entry.open = !entry.open;
                let open = entry.open;
                self.tree.set_expanded(&self.id(dir), open);
            }
            return;
        }
        if let Some(entry) = folder.as_mut()
            && entry.open
        {
            entry.open = false;
            self.entries.retain(|e| e.path == dir || !e.path.starts_with(dir));
        } else {
            let entries = match read_dir(dir) {
                Ok(entries) => entries,
                Err(err) => {
                    self.error = Some(format!("Cannot read folder: {err}"));
                    if dir != self.dir {
                        self.tree.set_expanded(&self.id(dir), false);
                    }
                    return;
                }
            };
            if let Some(entry) = folder {
                entry.open = true;
            }
            self.entries.extend(
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
                    .filter_map(|entry| {
                        let path = entry.path();
                        let kind = entry.file_type().ok()?;
                        let directory = kind.is_dir() || kind.is_symlink() && path.is_dir();
                        (directory || kind.is_file() || kind.is_symlink() && path.is_file())
                            .then_some(BrowserEntry::new(path, directory))
                    }),
            );
        }
        self.sort(self.order);
    }

    pub fn folders(&self) -> impl Iterator<Item = &Path> {
        once(self.dir.as_path()).filter(|p| !p.as_os_str().is_empty()).chain(
            self.entries
                .iter()
                .take_while(|e| e.directory)
                .filter(|e| self.remote.is_none() && e.open)
                .map(|e| e.path.as_path()),
        )
    }

    pub fn refresh(&mut self, paths: &HashSet<PathBuf>) -> bool {
        let mut changed = false;
        for path in paths {
            if !self.folders().any(|dir| Some(dir) == path.parent())
                || path
                    .file_name()
                    .is_none_or(|name| name.to_string_lossy().starts_with('.'))
            {
                continue;
            }
            let kind = metadata(path)
                .ok()
                .filter(|m| m.is_dir() || m.is_file())
                .map(|m| m.is_dir());
            let old = self.entries.iter().find(|e| e.path == *path).map(|e| e.directory);
            if old == kind {
                continue;
            }
            self.entries.retain(|e| !e.path.starts_with(path));
            if let Some(directory) = kind {
                self.entries.push(BrowserEntry::new(path.clone(), directory));
            }
            changed = true;
        }
        if changed {
            let cursor = self.tree.cursor().map(str::to_owned);
            self.sort(self.order);
            if let Some(id) = cursor.filter(|id| self.tree.visible_row(id).is_some()) {
                self.tree.select(&id);
            }
            self.reveal = false;
        }
        changed
    }

    pub fn update(
        &mut self,
        session: &mut Session,
        network: &Network,
        visible: bool,
        focused: bool,
        tx: &mut Tx,
    ) {
        if let Some(rows) = session.explorer_files(network, visible) {
            self.focused = focused;
            self.follow_paths(rows, session.explorer_active_path().map(Path::new), session);
            self.sync(tx);
            let path = self.selected().and_then(|(dir, path)| {
                if !dir && self.expanded && focused { path.to_str() } else { None }
            });
            let source = session.explorer_preview(network, path);
            if source
                .as_ref()
                .zip(self.remote_preview.as_ref())
                .is_none_or(|(a, b)| !Arc::ptr_eq(a, b))
            {
                *self.preview.get_mut() = None;
            }
            self.remote_preview = source;
            return;
        }
        let Some(root) = session.project_root().filter(|_| visible) else {
            if self.remote.is_some() || !self.dir.as_os_str().is_empty() {
                *self = Self { split: self.split, ..Self::default() };
            }
            return;
        };
        let path = session.tabs.get(session.panes.active()).and_then(file_path);
        self.follow(root, path, session.display.file_browser_order, focused);
        self.sync(tx);
    }

    pub(super) fn follow_skills(
        &mut self,
        defs: &Definitions,
        session: &Session,
        focused: bool,
        tx: &mut Tx,
    ) {
        self.focused = focused;
        self.error = defs.load_error().map(str::to_owned);
        let mut paths = vec!["ED.md".to_owned(), "PREFERENCES.md".to_owned()];
        for (name, _, _) in defs.skill_descriptions() {
            paths.push(format!("skills/{name}/SKILL.md"));
            paths.extend(
                defs.resources(name)
                    .map(|(file, _)| format!("skills/{name}/{file}")),
            );
        }
        let mut active = None;
        for (i, ed) in session.tabs.iter().enumerate() {
            let Some(path) = session.skill_path(&ed.path) else {
                continue;
            };
            if i == session.panes.active() {
                active = Some(path);
            }
            if !paths.iter().any(|p| Path::new(p) == path) {
                paths.push(path.to_string_lossy().replace('\\', "/"));
            }
        }
        let rows = self
            .remote
            .clone()
            .filter(|old| **old == paths)
            .unwrap_or_else(|| paths.into());
        self.follow_paths(rows, active, session);
        self.sync(tx);
        if self.expanded
            && let Some((false, path)) = self.selected()
            && self
                .preview
                .borrow()
                .as_ref()
                .is_none_or(|p| p.path != path)
            && let Some((name, file)) = path.to_str().and_then(|p| p.strip_prefix("skills/")) .and_then(|p| p.split_once('/'))
        {
            let resource = (file != "SKILL.md").then_some(file);
            if let Ok(file) = defs.skill_file(name, resource) {
                let mut preview = FilePreview::excerpt(path.to_owned(), &file.text);
                if resource.is_some() && file.path.is_none() {
                    preview.title = Some(format!("{} · Read only", file_name(path)));
                }
                *self.preview.borrow_mut() = Some(preview);
            }
        }
    }

    // Virtual trees supply all names at once. Never read these relative paths from disk.
    fn follow_paths(&mut self, rows: Arc<[String]>, path: Option<&Path>, session: &Session) {
        let changed = self.active.as_deref() != path;
        if self.remote.as_ref().is_none_or(|old| !Arc::ptr_eq(old, &rows)) {
            let open: HashSet<_> =
                self.entries.drain(..).filter(|e| e.open).map(|e| e.path).collect();
            let mut folders = HashSet::new();
            for name in rows.iter() {
                if let Some(folder) = name.strip_suffix('/') {
                    folders.insert(Path::new(folder));
                    continue;
                }
                let file = Path::new(name);
                folders.extend(file.ancestors().skip(1).filter(|p| !p.as_os_str().is_empty()));
                let mut entry = BrowserEntry::new(file.to_owned(), false);
                entry.metadata = session.explorer_metadata(name);
                self.entries.push(entry);
            }
            for folder in folders {
                let mut entry = BrowserEntry::new(folder.to_owned(), true);
                entry.open = open.contains(folder);
                self.entries.push(entry);
            }
            self.remote = Some(rows);
            let cursor = self.tree.cursor().map(str::to_owned);
            self.sort(session.display.file_browser_order);
            if !changed && let Some(id) = cursor.filter(|id| self.tree.visible_row(id).is_some()) {
                self.tree.select(&id);
                return;
            }
        } else if !changed {
            return;
        }
        self.active = path.map(Path::to_owned);
        self.editing_filter = None;
        self.filter.clear();
        for entry in &mut self.entries {
            if entry.directory && path.is_some_and(|p| p.starts_with(&entry.path)) {
                entry.open = true;
            }
        }
        self.apply_filter();
        if let Some(path) = path {
            let id = self.id(path);
            if self.tree.visible_row(&id).is_some() {
                self.tree.select(&id);
                self.reveal = true;
            }
        }
    }

    fn follow(&mut self, root: &Path, path: Option<&Path>, order: FileOrder, focused: bool) {
        self.focused = focused;
        let path = path.filter(|path| path.starts_with(root));
        if root != self.dir {
            let split = self.split;
            *self = Self::read(root, order);
            self.split = split;
            self.focused = focused;
        } else if self.active.as_deref() == path {
            return;
        } else {
            // The move command can finish before the directory watcher reports the old path.
            if let Some(previous) = self.active.take().filter(|p| !p.exists()) {
                self.refresh(&[previous].into());
            }
            self.editing_filter = None;
            self.filter.clear();
            self.apply_filter();
        }
        self.active = path.map(Path::to_owned);
        let Some(path) = path else { return };
        // Reveal nested files without changing the root or loading unrelated branches.
        let mut folder = root.to_owned();
        for part in path.strip_prefix(root).unwrap() {
            folder.push(part);
            if folder == path {
                break;
            }
            if self
                .entries
                .iter()
                .any(|e| e.path == folder && e.directory && !e.open)
            {
                self.toggle_folder(&folder);
            }
        }
        if !self.entries.iter().any(|e| e.path == path) {
            self.refresh(&[path.to_owned()].into());
        }
        let id = self.id(path);
        if self.tree.visible_row(&id).is_some() {
            self.tree.select(&id);
            self.reveal = true;
        }
    }

    fn sort(&mut self, order: FileOrder) {
        self.order = order;
        let entries = &mut self.entries;
        entries.sort_unstable_by(|a, b| {
            b.directory.cmp(&a.directory).then_with(|| a.path.cmp(&b.path))
        });
        if !matches!(order, FileOrder::Name) {
            // Keep directories and equal or unavailable timestamps in name order.
            let first_file = entries.partition_point(|entry| entry.directory);
            entries[first_file..].sort_by_cached_key(|entry| {
                if self.remote.is_some() {
                    return Reverse(match order {
                        FileOrder::Modified => entry.metadata.modified,
                        FileOrder::Created => entry.metadata.created,
                        FileOrder::Name => None,
                    });
                }
                Reverse(metadata(&entry.path).ok().and_then(|metadata| match order {
                    FileOrder::Modified => metadata.modified().ok(),
                    FileOrder::Created => metadata.created().ok(),
                    FileOrder::Name => None,
                }))
            });
        }
        self.tree = FileTree::new()
            .key("files-tree")
            .compact_folders(false)
            .build_entries(
                self.entries
                    .iter()
                    .enumerate()
                    .map(|(i, entry)| (self.id(&entry.path), (!entry.directory).then_some(i))),
            );
        for (i, entry) in self.entries.iter().enumerate() {
            let key = self.id(&entry.path);
            let node = self.tree.get_mut(&key).unwrap();
            node.name = file_name(&entry.path);
            if entry.directory {
                node.name.push('/');
                node.data = Some(i);
            }
        }
        if !matches!(order, FileOrder::Name) {
            self.tree.sort_by(|a, b| a.data.cmp(&b.data));
        }
        self.apply_filter();
        self.select_first();
    }

    // FileTree uses slash-separated UTF-8 ids. Keep native paths for I/O.
    fn id(&self, path: &Path) -> String {
        path.strip_prefix(&self.dir)
            .unwrap()
            .iter()
            .map(|part| format!("{part:?}"))
            .collect::<Vec<_>>()
            .join("/")
    }

    fn apply_filter(&mut self) {
        self.applied = self.query().to_owned();
        let query = self.applied.to_lowercase();
        self.tree.filter(|node| match node.data {
            None => query.is_empty(),
            Some(i) => {
                let entry = &self.entries[i];
                entry.text.get() != Some(&false) && entry.matches_name(&query)
            }
        });
        // Rune expands all filtered branches, including folders not loaded yet.
        for entry in self.entries.iter().take_while(|e| e.directory) {
            self.tree.set_expanded(&self.id(&entry.path), entry.open);
        }
    }

    fn select_first(&mut self) {
        let first = (0..self.tree.visible_len()).find(|&i| {
            let (node, row) = self.tree.row(i).unwrap();
            self.tree.is_match(row.id) && self.readable(node)
        });
        if let Some(i) = first {
            let id = self.tree.visible_id(i).unwrap().to_owned();
            self.tree.select(&id);
        }
        self.reveal = true;
    }

    pub fn sync(&mut self, tx: &mut Tx) {
        if self.applied != self.query() {
            self.apply_filter();
            self.select_first();
        }
        if take(&mut self.reveal)
            && let Some(id) = self.tree.cursor()
        {
            tx.scroll_into_view_in("files-tree", id);
        }
    }

    fn query(&self) -> &str {
        self.editing_filter
            .as_ref()
            .map_or(&self.filter, |prompt| &prompt.cmd)
    }

    fn readable(&self, node: &FileNode<usize>) -> bool {
        self.remote.is_some() || node.data.is_none_or(|i| self.entries[i].readable())
    }

    fn selected(&self) -> Option<(bool, &Path)> {
        let node = self.tree.get(self.tree.cursor()?)?;
        Some((node.dir, &self.entries[node.data?].path))
    }

    fn selected_folder(&self) -> Option<&Path> {
        let (directory, path) = self.selected()?;
        if directory { Some(path) } else { path.parent() }
    }

    fn step(&mut self, delta: isize) {
        let Some(mut index) = self.tree.cursor().and_then(|id| self.tree.visible_row(id)) else {
            return;
        };
        while let Some(next) = index.checked_add_signed(delta) {
            let Some((node, row)) = self.tree.row(next) else {
                break;
            };
            if self.readable(node) {
                let id = row.id.to_owned();
                self.tree.select(&id);
                break;
            }
            index = next;
        }
        self.reveal = true;
    }
}

#[test]
fn skills_explorer_opens_virtual_files_and_keeps_tabs_separate() {
    let dir = tempdir().unwrap();
    // A config path can differ from the canonical path used for editor tabs.
    create_dir(dir.path().join("nested")).unwrap();
    let file = dir.path().join("nested/../session.sqlite");
    let session = Session::open_locked(&file, vec![], |_| {}).unwrap();
    let mut rt = app(session, file, None).headless_runtime((1120., 640.), Env::new(false, 1.));
    rt.frame(0.);
    let switch = |rt: &mut Runtime<Workspace>, label: &str| {
        rt.update(|s, tx| {
            let session = s.session.get_mut();
            let i = session
                .workspace_choices()
                .iter()
                .position(|(name, _)| name == label)
                .unwrap();
            session.select_workspace(i).unwrap();
            s.changed(tx);
        });
        rt.frame(0.3);
        rt.frame(0.3);
    };
    let click = |rt: &mut Runtime<Workspace>, name: &str| {
        let id = rt.state.browser.id(Path::new(name));
        let (x, y) = rt.find(&id).unwrap_or_else(|| panic!("missing {name}"));
        rt.pointer_down(x, y);
        rt.frame(0.02);
        rt.pointer_up(x, y);
        rt.frame(0.3);
        rt.frame(0.3);
    };
    switch(&mut rt, "Ed");
    assert!(rt.state.session.get_mut().tabs.is_empty());
    click(&mut rt, "ED.md");
    let ed = rt.state.session.get_mut().active();
    assert!(!ed.path.exists());
    assert_eq!(ed.buffer.text(), untitled_assistant::definitions::builtin_file("ED.md").unwrap());
    panel_key(&mut rt, 'b');
    assert_eq!(rt.state.session.get_mut().active().cmd, "", "{:?}", rt.state.current);
    assert_eq!(rt.state.current, WorkspaceId::EdSkills);
    assert!(rt.state.sidebar_focus == Some(SidebarFocus::Files));
    panel_key(&mut rt, 'b');
    assert!(rt.find("files-tree").is_none());
    panel_key(&mut rt, 'b');
    assert!(rt.state.sidebar_focus == Some(SidebarFocus::Files));
    click(&mut rt, "skills");
    click(&mut rt, "skills/translate");
    click(&mut rt, "skills/translate/SKILL.md");
    let ed = rt.state.session.get_mut().active();
    assert!(ed.buffer.text().contains("name: translate"));
    assert!(!ed.path.exists());
    switch(&mut rt, "Scratch");
    assert!(
        rt.state
            .session
            .get_mut()
            .active()
            .path
            .as_os_str()
            .is_empty()
    );
    switch(&mut rt, "Ed");
    assert!(
        rt.state
            .session
            .get_mut()
            .active()
            .path
            .ends_with("translate/SKILL.md")
    );
    click(&mut rt, "skills/help");
    click(&mut rt, "skills/help/references");
    click(&mut rt, "skills/help/references/USAGE.md");
    assert!(
        rt.state
            .browser
            .preview
            .borrow()
            .as_ref()
            .is_some_and(|p| p.path.ends_with("USAGE.md"))
    );
    assert_eq!(rt.state.session.get_mut().tabs.len(), 2);
    click(&mut rt, "PREFERENCES.md");
    let before = rt.state.definitions.as_ref().unwrap().turn(None).unwrap();
    rt.update(|s, tx| {
        let ed = s.session.get_mut().active();
        assert!(!ed.path.exists());
        ed.replace(0, 0, "Use Japanese for replies.");
        ed.sync_with_disk(true).unwrap();
        s.changed(tx);
    });
    rt.frame(0.3);
    assert!(rt.state.definitions.as_ref().unwrap().turn(None).unwrap() != before);
}

#[test]
fn remote_explorer_opens_nested_owner_files_without_local_paths() {
    use std::{
        thread::sleep,
        time::{Duration, Instant},
    };

    use untitled_app::test_support::temp_project;
    use untitled_network::Network;

    let dir = temp_project().unwrap();
    let root = dir.path().join("Field Notes");
    create_dir_all(root.join("Journal/Autumn")).unwrap();
    create_dir_all(root.join("Outlines")).unwrap();
    create_dir_all(root.join(".private")).unwrap();
    write(root.join("Contents.md"), "# Contents\n").unwrap();
    write(root.join("Journal/Autumn/Harbor.md"), "# Old title\n").unwrap();
    for args in [["init", "--template="], ["add", "."]] {
        let result = process::Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    }
    write(
        root.join("Journal/Autumn/Harbor.md"),
        "# The harbor\n\nThe tide was turning when we reached the pier.\n",
    )
    .unwrap();
    write(root.join("Journal/Autumn/Island.md"), "# The island\n").unwrap();
    File::options()
        .write(true)
        .open(root.join("Journal/Autumn/Harbor.md"))
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    let db = dir.path().join("client.sqlite");
    let mut client = Session::open_locked(&db, vec![], |_| {}).unwrap();
    let mut owner =
        Session::open_locked(&dir.path().join("owner.sqlite"), vec![root], |_| {}).unwrap();
    let (mut net, mut peer) = Network::pair();
    client.enable_test_peer();
    owner.enable_test_peer();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut wait = |client: &mut Session, ready: fn(&mut Session) -> bool| {
        while !ready(client) {
            assert!(Instant::now() < deadline, "{}", client.active().msg);
            owner.poll_network(&mut peer);
            client.poll_network(&mut net);
            sleep(Duration::from_millis(2));
        }
    };
    wait(&mut client, |s| s.workspace_choices().len() > 1);
    client.select_workspace(1).unwrap();
    wait(&mut client, |s| s.active().select_picker_row(0));
    client.workspace_key(K::Enter, Mods::NONE);
    wait(&mut client, |s| s.explorer_active_path() == Some("Contents.md"));
    let mut rt = app(client, db, None).headless_runtime((980., 520.), Env::new(false, 1.));
    rt.state.network = net;
    let mut poll = |rt: &mut Runtime<Workspace>| {
        assert!(Instant::now() < deadline, "{}", rt.state.session.get_mut().active().msg);
        owner.poll_network(&mut peer);
        rt.update(|s, tx| s.changed(tx));
        rt.frame(0.05);
        sleep(Duration::from_millis(2));
    };
    poll(&mut rt);
    while rt.find("\"Journal\"").is_none() {
        poll(&mut rt);
    }
    assert!(rt.find("files-tree").is_some());
    assert!(rt.find("file-sort").is_some());
    assert!(rt.find("\"Outlines\"").is_some());
    assert!(rt.find("\".private\"").is_none());
    let session = rt.state.session.get_mut();
    assert!(session.explorer_metadata("Contents.md").staged);
    assert!(session.explorer_metadata("Journal/Autumn/Harbor.md").changed);
    assert!(!session.explorer_metadata("Journal/Autumn/Island.md").changed);
    let press = |rt: &mut Runtime<Workspace>, key| {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.05);
    };
    for name in ["Journal", "Journal/Autumn", "Journal/Autumn/Harbor.md"] {
        if name.ends_with(".md") {
            press(&mut rt, Key::Text("s".into()));
            assert_eq!(rt.state.browser.order, FileOrder::Modified);
            let entries = &rt.state.browser.entries;
            let index = |file: &str| entries.iter().position(|e| e.path.ends_with(file)).unwrap();
            assert!(index("Island.md") < index("Harbor.md"));
            press(&mut rt, Key::Text("p".into()));
        }
        let id = rt.state.browser.id(Path::new(name));
        let (x, y) = rt.find(&id).unwrap_or_else(|| panic!("missing {name}"));
        rt.pointer_down(x, y);
        rt.frame(0.02);
        rt.pointer_up(x, y);
        rt.frame(0.2);
    }
    while !rt
        .state
        .browser
        .preview
        .borrow()
        .as_ref()
        .is_some_and(|p| p.text.starts_with("# The harbor"))
    {
        poll(&mut rt);
    }
    assert_eq!(rt.state.session.get_mut().tabs.len(), 1);
    assert_eq!(rt.state.session.get_mut().explorer_active_path(), Some("Contents.md"));
    press(&mut rt, Key::Enter);
    while rt.state.session.get_mut().explorer_active_path() != Some("Journal/Autumn/Harbor.md") {
        poll(&mut rt);
    }
    rt.frame(0.1);
    let session = rt.state.session.get_mut();
    assert!(session.active().buffer.text().starts_with("# The harbor"));
    assert!(session.active().path.as_os_str().is_empty());
    assert!(rt.state.browser.folders().next().is_none());
    assert!(rt.state.browser.git_paths().is_empty());
    assert_eq!(rt.state.browser.selected(), Some((false, Path::new("Journal/Autumn/Harbor.md"))));
    assert!(session.open_explorer_file("../Contents.md").is_err());

    use crate::tests::{choose, right_click};
    let (x, y) = rt.find("t-0").unwrap();
    right_click(&mut rt, x, y);
    assert!(rt.find("Save Scratch As…").is_none());
    assert!(rt.find("Reveal in File Manager").is_none());
    choose(&mut rt, "Move…");
    assert_eq!(rt.state.session.get_mut().active().cmd, "move-file Contents.md");
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.2);
    let (_, y) = rt.find("\"Outlines\"").unwrap();
    right_click(&mut rt, 88., y);
    assert!(rt.find("Rename…").is_none());
    choose(&mut rt, "New File…");
    assert_eq!(rt.state.session.get_mut().active().cmd, "new-file Outlines/");
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.2);
    let id = rt.state.browser.id(Path::new("Journal/Autumn/Island.md"));
    let (x, y) = rt.find(&id).unwrap();
    right_click(&mut rt, x, y);
    for label in ["New File…", "Move…", "Copy Link", "Copy Relative Path", "Copy Absolute Path"]
    {
        assert!(rt.find(label).is_some(), "{label}");
    }
    assert!(rt.find("Reveal in File Manager").is_none());
    choose(&mut rt, "Rename…");
    while rt.state.session.get_mut().active().cmd != "rename-file Journal/Autumn/Island.md" {
        poll(&mut rt);
    }
    let folder = dir.path().join("Field Notes/Journal/Autumn");
    assert!(folder.join("Island.md").exists());
    for key in [Key::Text("s".into()), Key::Enter] {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.2);
    }
    while rt.state.session.get_mut().explorer_active_path() != Some("Journal/Autumn/Islands.md") {
        poll(&mut rt);
    }
    assert!(!folder.join("Island.md").exists());
    assert_eq!(std::fs::read_to_string(folder.join("Islands.md")).unwrap(), "# The island\n");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("Field Notes/Contents.md")).unwrap(),
        "# Contents\n"
    );
    let title_x = |rt: &Runtime<Workspace>| {
        rt.elements()
            .iter()
            .find(|e| e.path.ends_with("/t-0/pill/title"))
            .unwrap()
            .rect[0]
    };
    let online_x = title_x(&rt);
    rt.update(|s, tx| {
        s.session.get_mut().logout_network(&mut s.network, &s.file);
        s.changed(tx);
    });
    rt.frame(0.2);
    assert!(rt.elements().iter().any(|e| e.help.as_deref() == Some("Project offline")));
    assert_eq!(title_x(&rt), online_x);
    let (x, y) = rt.find("t-0").unwrap();
    rt.pointer_move(x, y);
    rt.frame(0.2);
    assert_eq!(title_x(&rt), online_x);
}

#[test]
fn workspace_menu_switches_projects_and_hides_explorer_outside_a_project() {
    use rune::{Key, KeyEvent};

    let dir = tempdir().unwrap();
    let mut rt = editor("");
    let mut roots = Vec::new();
    for parent in ["one", "two"] {
        let folder = dir.path().join(parent).join("notes");
        create_dir_all(&folder).unwrap();
        rt.state.session.get_mut().open_folder(&folder).unwrap();
        roots.push(folder);
    }
    rt.update(|s, tx| s.changed(tx));
    rt.frame(0.2);
    assert!(rt.find("files-tree").is_some());
    let click = |rt: &mut Runtime<Workspace>, key: &str| {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_down(x, y);
        rt.frame(0.02);
        rt.pointer_up(x, y);
        rt.frame(0.2);
    };
    let trigger = "workspace-switcher-trigger";
    click(&mut rt, trigger);
    assert!(rt.find("close-folder").unwrap().1 < rt.find(trigger).unwrap().1);
    for root in &roots {
        let path = root.to_string_lossy();
        assert!(
            rt.elements()
                .iter()
                .any(|e| { e.text.as_deref().is_some_and(|t| t.contains(path.as_ref())) })
        );
    }
    click(&mut rt, "close-folder");
    assert!(rt.find("files-tree").is_none());
    assert!(rt.state.sidebar_focus.is_none());
    click(&mut rt, trigger);
    let choices = rt.state.session.get_mut().workspace_choices();
    let recent = choices
        .iter()
        .position(|(_, detail)| detail.starts_with("Recent"))
        .unwrap();
    click(&mut rt, &format!("workspace-{recent}"));
    assert_eq!(rt.state.browser.dir, roots[1]);
    assert!(rt.find("files-tree").is_some());
    click(&mut rt, trigger);
    click(&mut rt, "workspace-0");
    assert!(rt.find("files-tree").is_none());
    click(&mut rt, trigger);
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
    rt.frame(0.2);
    assert!(!rt.state.panels.workspace_menu);
    panel_key(&mut rt, 'b');
    assert!(rt.state.session.get_mut().active().mode() == Mode::Command);
}

#[test]
fn held_files_actions_only_repeat_as_filter_text() {
    use rune::{Key, KeyEvent};
    let mut rt = editor("");
    let press = |rt: &mut Runtime<Workspace>, key| {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.02);
    };
    let dir = tempdir().unwrap();
    let path = dir.path().join("note.md");
    write(&path, "note").unwrap();
    rt.state.session.get_mut().open_folder(dir.path()).unwrap();
    rt.update(|s, tx| s.changed(tx));
    rt.frame(0.2);
    panel_key(&mut rt, 'b');
    assert!(rt.state.sidebar_focus == Some(SidebarFocus::Files));
    press(&mut rt, Key::Text("p".into()));
    repeat_key(&mut rt, PhysicalKeyCode::KeyP, Key::Text("p".into()));
    assert!(rt.state.browser.expanded);
    press(&mut rt, Key::Text("p".into()));
    let initial = rt.state.browser.order;
    press(&mut rt, Key::Text("s".into()));
    let sorted = rt.state.browser.order;
    assert_ne!(initial, sorted);
    repeat_key(&mut rt, PhysicalKeyCode::KeyS, Key::Text("s".into()));
    assert_eq!(rt.state.browser.order, sorted);
    press(&mut rt, Key::Text("/".into()));
    for (code, c) in [(PhysicalKeyCode::KeyP, "p"), (PhysicalKeyCode::KeyS, "s")] {
        press(&mut rt, Key::Text(c.into()));
        repeat_key(&mut rt, code, Key::Text(c.into()));
    }
    assert_eq!(rt.state.browser.query(), "ppss");
}

#[test]
fn browser_expands_only_open_folders_and_refreshes_on_reopen() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("原稿");
    create_dir(&folder).unwrap();
    let file = folder.join("猫.md");
    write(&file, "猫").unwrap();
    let mut b = Browser::read(dir.path(), FileOrder::Name);
    assert_eq!(b.entries.len(), 1);
    assert_eq!(b.selected_folder(), Some(folder.as_path()));
    b.toggle_folder(&folder);
    assert_eq!(b.tree.row(1).unwrap().1.depth, 1);
    b.sort(FileOrder::Created);
    b.filter = "猫".into();
    b.sync(&mut Tx::default());
    assert_eq!(b.selected(), Some((false, file.as_path())));
    assert_eq!(b.selected_folder(), Some(folder.as_path()));
    b.toggle_folder(&folder);
    remove_file(file).unwrap();
    b.toggle_folder(&folder);
    assert!(b.selected().is_none());
    assert!(b.selected_folder().is_none());
}

#[test]
fn explorer_stays_at_project_root_for_nested_files_and_scratch() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("drafts");
    create_dir(&folder).unwrap();
    let path = folder.join("draft.md");
    write(&path, "note").unwrap();
    let mut b = Browser::default();
    b.follow(dir.path(), Some(&path), FileOrder::Name, false);
    assert_eq!(b.selected(), Some((false, path.as_path())));
    b.follow(dir.path(), None, FileOrder::Name, false);
    assert_eq!(b.dir, dir.path());
    assert_eq!(b.folders().collect::<Vec<_>>(), [dir.path(), folder.as_path()]);
    assert!(b.tree.get("..").is_none());
    b.follow(&folder, Some(dir.path()), FileOrder::Name, false);
    assert_eq!(b.dir, folder);
    assert!(b.active.is_none());
}

#[test]
fn files_follows_the_active_path_and_refreshes_open_folders_without_moving_selection() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("原稿");
    create_dir(&folder).unwrap();
    let mut b = Browser::default();
    for name in ["a.md", "b.md"] {
        let path = dir.path().join(name);
        write(&path, name).unwrap();
        b.follow(dir.path(), Some(&path), FileOrder::Name, false);
        assert_eq!(b.selected(), Some((false, path.as_path())));
        if name == "a.md" {
            b.toggle_folder(&folder);
        }
    }
    b.step(-1);
    let selected = b.tree.cursor().unwrap().to_owned();
    let a = folder.join("draft.md");
    let z = folder.join("final.md");
    write(&a, "# Hello").unwrap();
    assert!(b.refresh(&[a.clone()].into()));
    assert!(b.tree.visible_row(&b.id(&a)).is_some());
    rename(&a, &z).unwrap();
    assert!(b.refresh(&[a.clone(), z.clone()].into()));
    assert!(b.tree.visible_row(&b.id(&a)).is_none());
    assert!(b.tree.visible_row(&b.id(&z)).is_some());
    remove_file(&z).unwrap();
    assert!(b.refresh(&[z.clone()].into()));
    assert!(b.tree.visible_row(&b.id(&z)).is_none());
    assert_eq!(b.tree.cursor(), Some(selected.as_str()));
    assert!(!b.reveal);
}

#[test]
fn browser_filters_names_before_inspecting_files() {
    let dir = tempdir().unwrap();
    let note = dir.path().join("Ａ猫.md");
    let other = dir.path().join("B.md");
    let first = dir.path().join("drafts");
    create_dir(&first).unwrap();
    write(&note, "猫").unwrap();
    write(&other, "\0").unwrap();
    let mut browser = Browser::read(dir.path(), FileOrder::Name);
    assert_eq!(browser.selected(), Some((true, first.as_path())));
    browser.filter = "ａ猫".into();
    browser.sync(&mut Tx::default());
    assert_eq!(browser.selected(), Some((false, note.as_path())));
    assert_eq!(browser.tree.visible_len(), 1);
    write(&other, "now text").unwrap();
    browser.sort(FileOrder::Modified);
    browser.filter = "b".into();
    browser.sync(&mut Tx::default());
    assert_eq!(browser.selected(), Some((false, other.as_path())));
    assert_eq!(browser.tree.visible_len(), 1);
}

impl Workspace {
    pub(super) fn toggle_explorer(&mut self, tx: &mut Tx) {
        if !self.session.get_mut().has_explorer() {
            self.focus_editor(tx);
            self.session.get_mut().active().reading = false;
            self.session.get_mut().prompt_open_folder();
            return;
        }
        if !self.panels.files {
            return self.focus_explorer(tx);
        }
        self.panels.files = false;
        if self.sidebar_focus == Some(SidebarFocus::Files) {
            self.focus_editor(tx);
        }
    }

    pub(super) fn focus_explorer(&mut self, tx: &mut Tx) {
        self.focus_editor(tx);
        self.session.get_mut().active().cancel_japanese();
        self.panels.files = true;
        self.sidebar_focus = Some(SidebarFocus::Files);
    }

    pub(super) fn focus_outline(&mut self, tx: &mut Tx) {
        self.focus_editor(tx);
        self.panels.reset();
        self.panels.outline = true;
        let ed = self.session.get_mut().active();
        ed.cancel_japanese();
        let headings = self.browser.headings(ed);
        let preview = self.previews.get_mut().visible_start;
        let current = self.browser.current_heading(ed, &headings, preview);
        self.sidebar_focus = Some(SidebarFocus::Outline(current.saturating_sub(1)));
        self.browser.outline_view.set(None);
    }

    pub(super) fn outline_key(&mut self, index: usize, key: K, mods: Mods, tx: &mut Tx) {
        if !mods.is_empty() {
            return;
        }
        if key == K::Esc {
            return self.focus_editor(tx);
        }
        let headings = self.browser.headings(self.session.get_mut().active());
        let Some(last) = headings.len().checked_sub(1) else { return };
        let index = index.min(last);
        let next = match key {
            K::Up | K::Char('k') => index.saturating_sub(1),
            K::Down | K::Char('j') => (index + 1).min(last),
            K::Left | K::Char('h') => headings[..index]
                .iter()
                .rposition(|h| h.depth < headings[index].depth)
                .unwrap_or(index),
            K::Right | K::Char('l') | K::Enter => {
                let at = headings[index].offset;
                drop(headings);
                return self.jump_to_heading(at, tx);
            }
            _ => return,
        };
        self.sidebar_focus = Some(SidebarFocus::Outline(next));
    }

    fn jump_to_heading(&mut self, at: usize, tx: &mut Tx) {
        let ed = self.session.get_mut().active();
        if !ed.mode().is_editing() || ed.has_japanese_preedit() {
            return;
        }
        ed.set_external_selection(at..at);
        self.browser.center_heading.set(!ed.reading);
        self.browser.wheel_anchor = None;
        self.reveal_preview(at, tx);
        self.focus_editor(tx);
    }

    fn edit_skill_path(&mut self, path: &Path) {
        let session = self.session.get_mut();
        let Some(defs) = &self.definitions else {
            return;
        };
        if let Some(index) = session
            .tabs
            .iter()
            .position(|ed| session.skill_path(&ed.path) == Some(path))
        {
            session.panes.select(index);
        } else if let Some(file @ ("ED.md" | "PREFERENCES.md")) = path.to_str() {
            let result = defs.guidance_file(file).and_then(|source| {
                session.add(source.path).map_err(|e| e.to_string())?;
                session.active().load_template(&source.text);
                Ok(())
            });
            if let Err(error) = result {
                session.active().msg = error;
                return;
            }
        } else {
            let Some((name, file)) = path.to_str().and_then(|p| p.strip_prefix("skills/")).and_then(|p| p.split_once('/')) else {
                return;
            };
            let resource = (file != "SKILL.md").then_some(file);
            if defs
                .resources(name)
                .any(|(p, ro)| ro && Some(p) == resource)
            {
                self.browser.expanded = true;
                return;
            }
            let result = defs.skill_file(name, resource).and_then(|file| {
                if let Some(path) = file.path {
                    session.add(Some(path)).map_err(|e| e.to_string())?;
                } else {
                    let template = defs.new_file(name, None)?;
                    session.add(template.path).map_err(|e| e.to_string())?;
                    session.active().load_template(&template.text);
                }
                Ok(())
            });
            if let Err(error) = result {
                session.active().msg = error;
                return;
            }
        }
        self.sidebar_focus = None;
        self.browser.blur();
    }

    fn open_browser_entry(&mut self, path: &Path, directory: bool) {
        let session = self.session.get_mut();
        if directory {
            let b = &mut self.browser;
            b.toggle_folder(path);
            let id = b.id(path);
            if b.tree.visible_row(&id).is_some() {
                b.tree.select(&id);
            }
        } else if self.current == WorkspaceId::EdSkills {
            self.edit_skill_path(path);
        } else {
            let result = if self.browser.remote.is_some() {
                session.open_explorer_file(path.to_str().unwrap())
            } else {
                session.add(Some(path.to_owned()))
            };
            match result {
                Ok(()) => {
                    self.sidebar_focus = None;
                    self.browser.blur();
                }
                Err(err) => session.active().msg = format!("Cannot open {}: {err}", path.display()),
            }
        }
    }

    pub(super) fn copy_browser_file(&mut self, path: &Path, permanent: bool) {
        let session = self.session.get_mut();
        let result = if self.browser.remote.is_some() {
            session.link_file(path, permanent)
        } else {
            absolute(path).and_then(|path| session.link_file(&path, permanent))
        }
        .and_then(|text| self.clipboard.copy_text(&text));
        if let Err(err) = result {
            session.active().msg = format!("Explorer: {err}");
        }
    }

    pub fn browser_key(&mut self, key: K, mods: Mods, repeat: bool) -> bool {
        let b = &mut self.browser;
        if !self.panels.files || self.sidebar_focus != Some(SidebarFocus::Files) {
            return false;
        }
        if let Some(prompt) = &mut b.editing_filter {
            if !self.session.get_mut().japanese_prompt_key(prompt, key, mods) {
                match (key, mods) {
                    (K::Esc, Mods::NONE) | (K::Char('c'), Mods::CONTROL) => b.editing_filter = None,
                    (K::Enter, Mods::NONE) => b.filter = b.editing_filter.take().unwrap().cmd,
                    _ if prompt.prompt_key(key, mods) => (),
                    (K::Char(c), Mods::NONE | Mods::SHIFT) if !c.is_control() => {
                        let pos = prompt.prompt_pos();
                        prompt.prompt_replace(pos..pos, c.encode_utf8(&mut [0; 4]));
                    }
                    _ => return true,
                }
            }
        } else if !mods.intersects(Mods::CONTROL | Mods::ALT | Mods::SUPER) {
            match key {
                K::Char('j') | K::Down => b.step(1),
                K::Char('k') | K::Up => b.step(-1),
                K::Char('h' | 'l') | K::Left | K::Right | K::Enter => {
                    let entry = if matches!(key, K::Char('h') | K::Left) {
                        let folder = b.tree.cursor().and_then(|id| {
                            let folder = if b.tree.is_branch(id) && b.tree.is_expanded(id) {
                                id
                            } else {
                                b.tree.parent(id)?
                            };
                            Some(b.entries[b.tree.get(folder)?.data?].path.as_path())
                        });
                        folder.map(|p| (true, p))
                    } else {
                        b.selected()
                    };
                    if let Some((directory, path)) = entry {
                        let path = path.to_owned();
                        self.open_browser_entry(&path, directory);
                    }
                    return true;
                }
                K::Char('x' | 'y' | 'Y' | 'r' | 'm') if self.current == WorkspaceId::EdSkills => return true,
                K::Char('x') if b.remote.is_some() => return true,
                K::Char(c @ ('y' | 'Y')) if !repeat => {
                    if let Some((false, path)) = b.selected() {
                        let path = path.to_owned();
                        self.copy_browser_file(&path, c == 'Y' || mods.contains(Mods::SHIFT));
                    }
                }
                K::Char(c @ ('r' | 'm')) if !repeat => {
                    if let Some((false, path)) = b.selected() {
                        let path = path.to_owned();
                        let command =
                            if c == 'r' { Builtin::RenameFile } else { Builtin::MoveFile };
                        b.blur();
                        self.sidebar_focus = None;
                        self.prompt_project_file(command, &path, false);
                    }
                }
                K::Char('x') if !repeat => {
                    if let Some((_, path)) = b.selected() {
                        let path = path.to_owned();
                        self.reveal_path(&path);
                    }
                }
                K::Char('o') if !repeat => self.file_command(GuiCommand::OpenFolder),
                K::Char('p') if !repeat => self.file_command(GuiCommand::FilePreview),
                K::Char('s') if !repeat => self.file_command(GuiCommand::SortFiles),
                K::Char('/') => self.file_command(GuiCommand::FilterFiles),
                K::Esc if b.expanded => b.expanded = false,
                K::Esc if b.filter.is_empty() => {
                    b.blur();
                    self.sidebar_focus = None;
                    self.panels.files = false;
                    self.panels.reset();
                }
                K::Esc => b.filter.clear(),
                _ => return true,
            }
        }
        true
    }

    pub(super) fn file_command(&mut self, command: GuiCommand) {
        let b = &mut self.browser;
        if self.current == WorkspaceId::EdSkills && command == GuiCommand::SortFiles {
            return;
        }
        if b.remote.is_some() && command == GuiCommand::OpenFolder {
            return;
        }
        match command {
            GuiCommand::OpenFolder => {
                if let Some(folder) = b.selected_folder()
                    && let Err(err) = open_external(folder)
                {
                    self.session.get_mut().active().msg = format!("Explorer: {err}");
                }
            }
            GuiCommand::FilePreview => b.expanded = !b.expanded,
            GuiCommand::SortFiles => {
                b.sort(match b.order {
                    FileOrder::Name => FileOrder::Modified,
                    FileOrder::Modified => FileOrder::Created,
                    FileOrder::Created => FileOrder::Name,
                });
                self.session.get_mut().display.file_browser_order = b.order;
            }
            GuiCommand::FilterFiles => {
                let mut prompt = Box::<Editor>::default();
                prompt.set_mode(Mode::Files);
                prompt.rows = 12;
                prompt.cmd.clone_from(&b.filter);
                b.editing_filter = Some(prompt);
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn filter_paste_inserts_at_the_caret_and_strips_controls() {
    let mut prompt = Box::<Editor>::default();
    prompt.set_mode(Mode::Files);
    prompt.cmd = "猫.md".into();
    prompt.prompt_replace("猫".len().."猫".len(), "");
    let mut browser = Browser {
        focused: true,
        editing_filter: Some(prompt),
        ..Browser::default()
    };
    assert!(browser.paste("犬\n"));
    assert_eq!(browser.query(), "猫犬.md");
    browser.blur();
    assert!(!browser.paste("鳥"));
    assert_eq!(browser.query(), "猫犬.md");
}

impl Browser {
    pub fn blur(&mut self) {
        self.focused = false;
        self.expanded = false;
        self.preview.get_mut().take();
    }

    pub fn paste(&mut self, value: &str) -> bool {
        if !self.focused {
            return false;
        }
        let Some(prompt) = &mut self.editing_filter else {
            return false;
        };
        let pos = prompt.prompt_pos();
        let value = value.replace(char::is_control, "");
        prompt.prompt_replace(pos..pos, &value);
        true
    }

    pub fn headings(&self, editor: &mut Editor) -> Ref<'_, [Heading]> {
        let mut cache = self.outline.borrow_mut();
        if cache.as_ref().is_none_or(|(v, _)| v != editor.buffer.text_version()) {
            *cache = Some((editor.buffer.text_version().clone(), editor.buffer.headings()));
            self.outline_view.set(None);
        }
        drop(cache);
        Ref::map(self.outline.borrow(), |cache| cache.as_ref().unwrap().1.as_slice())
    }

    fn current_heading(&self, editor: &mut Editor, headings: &[Heading], preview: usize) -> usize {
        let head = editor.buffer.head();
        let position = if editor.reading {
            preview
        } else if self
            .wheel_anchor
            .as_ref()
            .is_some_and(|(v, at)| v == editor.buffer.text_version() && *at == head)
        {
            let layout = editor.buffer.layout(editor.wrap_cols);
            layout.row_start(editor.top.min(layout.last_row()))
        } else {
            head
        };
        headings.partition_point(|h| h.offset <= position)
    }

    pub fn panel(
        &self,
        state: &Workspace,
        session: &mut Session,
        files: bool,
        width: f32,
        metrics: Metrics,
        kit: &Kit,
    ) -> El {
        let kit = &metrics.panel_kit(kit);
        let files = files.then(|| self.files(state, session, width, metrics, kit));
        let editor = session.active();
        let focused = matches!(state.sidebar_focus, Some(SidebarFocus::Outline(_)));
        let cache = self.outline.borrow();
        let Some((version, headings)) = cache
            .as_ref()
            .filter(|(_, headings)| state.panels.outline && (focused || !headings.is_empty()))
        else {
            return files.unwrap();
        };
        let current = self.current_heading(editor, headings, state.previews.borrow().visible_start);
        let selected = match state.sidebar_focus {
            Some(SidebarFocus::Outline(index)) => (index + 1).min(headings.len()),
            _ => current,
        };
        let last = self.outline_view.clone();
        let handle = state.handle.clone();
        let line = metrics.line;
        let mut list = col()
            .key("outline")
            .grow(1.)
            .min_h(0.)
            .scroll(ScrollSpec::default())
            .on_scroll_offset(move |pos| {
                let height = pos.viewport[1];
                let view = Some((selected, height, line));
                if last.replace(view) == view || height <= 0. {
                    return;
                }
                // Keep two full neighbours when possible, without recentering every row.
                let margin = ((height / line - 1.) / 2.).floor().clamp(0., 2.) * line;
                let y = selected.saturating_sub(1) as f32 * line;
                let upper = (y - margin).max(0.);
                let lower = (y + line + margin - height).min(upper);
                let target = pos.offset[1].clamp(lower, upper).min(pos.max[1]);
                if target != pos.offset[1] {
                    handle.update(move |_, tx| tx.scroll_to_instant("outline", 0., target));
                }
            });
        if headings.is_empty() {
            list = list.child(text("No headings").font(kit.ty.ui).color(kit.c.text_muted).pl(8.));
        }
        let font = kit.ty.ui;
        for (i, heading) in headings.iter().enumerate() {
            let at = heading.offset;
            let version = version.clone();
            let mut label = text(heading.title.clone())
                .font(font)
                .color(kit.c.text_base)
                .truncate();
            if i + 1 == current {
                label = label.key("active-heading");
            }
            let mut row = rune::row()
                .key(format!("heading-{at}"))
                .h(metrics.line)
                .items_center()
                .pl(8. + heading.depth as f32 * 12.)
                .pr(8.)
                .child(label)
                .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                    if s.session.get_mut().active().buffer.text_version() != &version {
                        return;
                    }
                    s.jump_to_heading(at, tx);
                    s.changed(tx);
                });
            if i + 1 == current {
                let bg = Color::srgb(metrics.theme["ui.cursorline"].bg.unwrap());
                row = solid_background(row, bg);
            }
            if focused && i + 1 == selected {
                row = row.border(1., kit.c.border_focus);
            }
            list = list.child(row);
        }
        let outline = col()
            .child(metrics.panel_header(kit, Panel::Outline, SidebarHeader::new("Outline")))
            .child(list.scroll_bar(kit));
        let Some(files) = files else { return outline };
        SplitPane::vertical(self.split.unwrap_or(0.55), files, outline)
            .key("files-outline")
            .handle_key("outline-resize")
            .label("Resize outline")
            .min_sizes(metrics.line * 2., metrics.line * 2.)
            .on_change_tx(|s: &mut Workspace, ratio, tx| {
                s.browser.split = Some(ratio);
                tx.instant();
            })
            .build(kit)
    }

    fn files(
        &self,
        state: &Workspace,
        session: &Session,
        width: f32,
        metrics: Metrics,
        kit: &Kit,
    ) -> El {
        self.rendered_files.borrow_mut().clear();
        let reviews = state.reviews.borrow();
        let pending: HashSet<_> = session
            .tabs
            .iter()
            .filter(|ed| {
                reviews
                    .get(ed.buffer.document_id())
                    .is_some_and(|r| r.pending_count() > 0)
            })
            .map(|ed| ed.path.clone())
            .chain(
                state
                    .project_reviews
                    .values()
                    .chain(state.project_lint.iter())
                    .flat_map(|project| project.queued_paths().map(Path::to_owned)),
            )
            .collect();
        let Metrics { line, theme, .. } = metrics;
        let inactive = theme["ui.statusline.inactive"];
        let ink = Color::srgb(inactive.fg.unwrap());
        let mono = metrics.compact().mono();
        let label = |name: String, color: Color| {
            el().size(width, line).clip_soft(0.).child(
                text(name)
                    .font(mono)
                    .color(color)
                    .absolute(12., (line - mono.size) / 2.),
            )
        };
        let focus = |s: &mut Workspace, tx: &mut Tx| {
            tx.blur();
            tx.instant();
            s.terminal.get_mut().blur();
            s.sidebar_focus = Some(SidebarFocus::Files);
            s.chat_focused = false;
            s.session.get_mut().active().cancel_japanese();
            s.browser.focused = true;
        };
        let root_menu = move |s: &mut Workspace, point, tx: &mut Tx| {
            if s.current == WorkspaceId::EdSkills {
                return s.manage_skills(None, tx);
            }
            focus(s, tx);
            let root =
                if s.browser.remote.is_some() { PathBuf::new() } else { s.browser.dir.clone() };
            s.editor_menu = Some(Menu::Explorer(point, root, true));
            s.changed(tx);
        };
        let mut panel = col()
            .key("file-browser")
            .clip_soft(0.)
            .on_press(focus)
            .on_secondary_press(root_menu)
            .on_mount(|s: &mut Workspace, tx| {
                let b = &s.browser;
                if let Some(path) = &b.active {
                    tx.scroll_into_view_in("files-tree", b.id(path));
                }
            });
        let eye = metrics
            .panel_button(kit, &EYE)
            .label("Preview (p)")
            .help("Preview (p)")
            .pressed(self.expanded)
            .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                focus(s, tx);
                s.file_command(GuiCommand::FilePreview);
                s.changed(tx);
            })
            .build(kit);
        let sort = Button::new(format!("{:?}", self.order))
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                focus(s, tx);
                if s.browser.editing_filter.is_none() {
                    s.browser_key(K::Char('s'), Mods::NONE, false);
                    s.changed(tx);
                }
            })
            .build(kit)
            .key("file-sort")
            .help("Sort by (s)");
        let actions = if state.current == WorkspaceId::EdSkills {
            Button::new("Manage")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut Workspace, tx: &mut Tx| s.manage_skills(None, tx))
                .build(kit)
        } else {
            rune::row().items_center().child(sort).child(eye)
        };
        let header = SidebarHeader::new("Explorer").action(actions);
        let header = metrics.panel_header(kit, Panel::Files, header);
        if let Some(prompt) = self.editing_filter.as_ref().filter(|_| self.focused) {
            let field = prompt_field(prompt, width, kit, metrics, true);
            panel = panel.child(field.w(width).key("file-filter"));
        } else if !self.query().is_empty() {
            panel = panel.child(label(format!("/{}", self.query()), ink));
        }
        let font = if state.current == WorkspaceId::EdSkills { metrics.compact().ui() } else { mono };
        let mut style = TreeStyle::from_kit(kit).label(font, kit.c.text_base, kit.c.text_base);
        style.row_height = line;
        style.selected = Color::TRANSPARENT;
        let indent = style.indent;
        let icon = kit.text_size(16.);
        let icon_left = style.padding + icon + 4.;
        let git_colors: HashMap<_, _> = if self.remote.is_some() {
            self.entries
                .iter()
                .filter_map(|e| {
                    let color = file_color(kit, e.metadata.changed, e.metadata.staged)?;
                    Some((self.id(&e.path), color))
                })
                .collect()
        } else {
            state
                .git
                .files
                .iter()
                .filter(|(path, _)| path.starts_with(&self.dir))
                .filter_map(|(path, status)| {
                    Some((self.id(path), file_color(kit, status.changed, status.staged)?))
                })
                .collect()
        };
        let amber = Color::srgb(if kit.dark { 0xffbd45 } else { 0xb45a00 });
        let mut origins = HashMap::new();
        if state.current == WorkspaceId::EdSkills
            && let Some(defs) = &state.definitions
        {
            if defs.builtin_updated("ED.md") {
                origins.insert(self.id(Path::new("ED.md")), "Built-in updated");
            }
            for (name, _, _) in defs.skill_descriptions() {
                let origin = match (defs.builtin(name), defs.local_body(name)) {
                    (None, _) => "Custom",
                    (_, true) if defs.builtin_updated(&format!("skills/{name}/SKILL.md")) => "Built-in updated",
                    (_, true) => "Local",
                    _ => "Built-in",
                };
                origins.insert(self.id(&Path::new("skills").join(name)), origin);
            }
        }
        let active = self.active.as_deref().map(|path| self.id(path));
        let highlight = Color::srgb(theme["ui.cursorline"].bg.unwrap());
        let border = kit.c.border_focus;
        let tree = Tree::new(
            |s: &Workspace| &s.browser.tree,
            |s: &mut Workspace| &mut s.browser.tree,
            FileNode::label,
        )
        .name("Explorer")
        .style(style)
        .scroll_bar(true)
        .row(move |node, info| {
            let icon = explorer(node.icon(info.expanded == Some(true)));
            let mut label = node.name.clone();
            if let Some(origin) = origins.get(info.id) {
                label.push(' ');
                label.push_str(origin);
            }
            let item = TreeItem::new(label).icon(icon);
            match git_colors.get(info.id) {
                Some(&color) => item.label_color(color),
                None => item,
            }
        })
        .row_el(move |s, node, info, mut row| {
            if s.browser.readable(node) {
                row = row.radius(0.);
                if let Some(i) = node.data
                    && !s.browser.entries[i].directory
                {
                    s.browser.rendered_files.borrow_mut().insert(i);
                    let path = &s.browser.entries[i].path;
                    let x = icon_left + info.depth as f32 * indent;
                    let y = (line - icon) / 2.;
                    if pending.contains(path) {
                        row = row.child(
                            el().size(7., 7.)
                                .radius(4.)
                                .fill(amber)
                                .absolute(x + icon - 5., y - 1.),
                        );
                    }
                }
                if active.as_deref() == Some(info.id) {
                    row = solid_background(row, highlight).hover(highlight);
                }
                if info.selected && s.browser.focused && s.browser.editing_filter.is_none() {
                    row = row.border(1., border);
                }
                let id = node.path.clone();
                return row.on_secondary_press(move |s: &mut Workspace, point, tx| {
                    focus(s, tx);
                    s.browser.tree.select(&id);
                    if let Some((dir, path)) = s.browser.selected() {
                        if s.current == WorkspaceId::EdSkills {
                            let name = path.iter().nth(1).and_then(|p| p.to_str()).map(str::to_owned);
                            return s.manage_skills(name, tx);
                        }
                        s.editor_menu = Some(Menu::Explorer(point, path.to_owned(), dir));
                        s.changed(tx);
                    }
                });
            }
            // Filter once per batch of binaries discovered by Rune's virtual rows.
            let id = node.path.clone();
            el().on_mount(move |s: &mut Workspace, tx| {
                let b = &mut s.browser;
                if b.tree.is_match(&id) {
                    b.apply_filter();
                    tx.instant();
                }
            })
        })
        .on_select(move |s, _, tx| {
            focus(s, tx);
            if let Some((directory, path)) = s.browser.selected()
                && (directory || !s.browser.expanded || s.current == WorkspaceId::EdSkills)
            {
                let path = path.to_owned();
                s.open_browser_entry(&path, directory);
            }
            s.changed(tx);
        })
        .build(state, kit)
        .grow(1.)
        .min_h(0.);
        panel = panel.child(tree);
        if let Some(err) = &self.error {
            panel = panel.child(label(err.clone(), ink));
        }
        Sidebar::new()
            .inset(0.)
            .header_padding(0., 0.)
            .header(header)
            .body(panel)
            .build(kit)
    }

    pub fn overlay(&self, width: f32, height: f32, metrics: Metrics, kit: &Kit) -> Option<El> {
        let mut preview = self.preview.borrow_mut();
        if !self.expanded {
            *preview = None;
            return None;
        }
        let path = self
            .selected()
            .and_then(|(directory, path)| (!directory).then(|| path.to_owned()));
        if preview.as_ref().map(|p| &p.path) != path.as_ref() {
            *preview = if self.remote.is_some() {
                path.zip(self.remote_preview.as_deref())
                    .map(|(path, text)| FilePreview::excerpt(path, text))
            } else {
                path.map(FilePreview::read)
            };
        }
        let key = format!("file-preview-{}", self.tree.cursor().unwrap_or_default());
        Some(FilePreview::overlay(preview.as_ref(), key, width, height, metrics, kit, |s| {
            s.browser.expanded = false;
        }))
    }
}

impl FilePreview {
    pub(super) fn overlay(
        preview: Option<&Self>,
        key: String,
        width: f32,
        height: f32,
        metrics: Metrics,
        kit: &Kit,
        close: fn(&mut Workspace),
    ) -> El {
        let Metrics { font, theme, .. } = metrics;
        let inactive = theme["ui.statusline.inactive"];
        let ink = Color::srgb(inactive.fg.unwrap());
        let mono = TextStyle::new(font, 400.).mono();
        let (title, body) = if let Some(file) = preview {
            let title = if let Some(title) = &file.title {
                title.clone()
            } else if file.query.is_some() {
                file.path.display().to_string()
            } else if let Some((number, _)) = &file.target {
                format!("{}:{number}", file_name(&file.path))
            } else {
                file_name(&file.path)
            };
            let target = file.target.as_ref().map(|(_, range)| range.clone());
            let accent = kit.c.border_focus.alpha(0.2);
            // Search is literal, including Markdown syntax and partial source lines.
            let body = if file.query.is_none() && is_markdown(&file.path) {
                let view = MarkdownView::compact(kit, width - 24., font);
                let mut md = Markdown::new(&file.text)
                    .selectable(true)
                    .missing_image(MissingImage::AltText);
                if let Some(range) = target {
                    md = md.highlights([(range, Highlight::new().bg(accent).key("cited-line"))]);
                }
                md.render(&view.style)
            } else {
                let mut body = text(file.text.clone())
                    .selectable(true)
                    .w_full()
                    .wrap()
                    .font(mono)
                    .color(ink);
                if let Some(range) = target {
                    let mark = if range.is_empty() {
                        TextHighlight::caret(range.start, kit.c.border_focus)
                    } else {
                        TextHighlight::new(range, accent)
                    };
                    body = body.text_highlight(mark.key("cited-line"));
                }
                if let Some(query) = file.query.as_deref().filter(|q| !q.is_empty()) {
                    body = body.text_highlights(file.text.match_indices(query).map(|(at, hit)| {
                        TextHighlight::new(at..at + hit.len(), kit.c.border_focus.alpha(0.45))
                    }));
                    let scroll = key.clone();
                    body =
                        body.key(format!("{key}-target"))
                            .on_mount(move |_: &mut Workspace, tx| {
                                tx.scroll_center_in_instant(scroll.clone(), "cited-line");
                            });
                }
                body
            };
            (title, body)
        } else {
            ("Preview".into(), text("Select a file").font(kit.ty.ui).color(ink))
        };
        Self::frame(title, body, key, (width, height), metrics, kit, close)
    }

    pub(super) fn frame(
        title: String,
        body: El,
        key: String,
        (width, height): (f32, f32),
        metrics: Metrics,
        kit: &Kit,
        close: fn(&mut Workspace),
    ) -> El {
        let mut preview_kit = metrics.panel_kit(kit);
        preview_kit.ty.text_xsmall_medium = preview_kit.ty.text_xsmall.mono();
        let kit = &preview_kit;
        let close = IconButton::new(&CLOSE)
            .label("Close preview")
            .control_size(ControlSize::Small)
            .variant(IconButtonVariant::Ghost)
            .on_press(close)
            .build(kit)
            .key("close-preview");
        solid_background(col(), kit.c.layer_01)
            .key("file-overlay")
            .size(width, height)
            .clip_soft(0.)
            .child(metrics.flat_header(
                kit,
                SidebarHeader::new(title).action(close),
                kit.c.layer_02,
            ))
            .child(
                col()
                    .key(key)
                    .w_full()
                    .grow(1.)
                    .shrink()
                    .px(12.)
                    .py(6.)
                    .scroll(ScrollSpec::default())
                    .child(body)
                    .scroll_bar(kit),
            )
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap()
        .to_string_lossy()
        .replace(char::is_control, "◆")
}
