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
use std::{
    cell::{Cell, OnceCell, RefCell},
    cmp::Reverse,
    collections::HashSet,
    fs::{File, metadata, read_dir},
    io::{Read, Result},
    iter::once,
    mem::take,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

#[cfg(test)]
use rune::Key;
#[cfg(test)]
use rune::KeyEvent;
#[cfg(test)]
use rune::PhysicalKeyCode;
#[cfg(test)]
use rune::Runtime;
use rune::{Color, El, Ime, ScrollSpec, TextHighlight, TextStyle, Tx, col, el, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, FileNode, FileTree, IconButton, IconButtonVariant, Kit,
    Markdown, MissingImage, ScrollBar, SidebarHeader, TextInput, Tree, TreeItem, TreeModel,
    TreeStyle,
    glyphs::{CLOSE, EYE},
    markdown::Highlight,
    shell::{Sidebar, SplitPane},
};
use untitled_core::editor::{
    Editor, Heading, Mode, TextVersion, is_markdown,
    session::{FileOrder, absolute},
    text_file_prefix,
};
#[cfg(test)]
use untitled_core::test_support::tempdir;
use untitled_host::open_external;

#[cfg(test)]
use crate::tests::editor;
#[cfg(test)]
use crate::tests::focus_explorer;
#[cfg(test)]
use crate::tests::panel_key;
#[cfg(test)]
use crate::tests::repeat_key;
use crate::{
    GuiCommand, K, Menu, Mods, Session, Workspace, markdown::MarkdownView, palette::prompt_edit,
    view::Metrics,
};

fn file_path(editor: &Editor) -> Option<&Path> {
    (!editor.path.as_os_str().is_empty()
        && editor.ghosttext_source.is_none()
        && !editor.ghosttext_connected)
        .then_some(&editor.path)
}

struct BrowserEntry {
    path: PathBuf,
    directory: bool,
    open: bool,
    text: OnceCell<bool>,
    folded_name: OnceCell<Box<str>>,
}

impl BrowserEntry {
    fn new(path: PathBuf, directory: bool) -> Self {
        Self {
            path,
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
    active: Option<PathBuf>,
    entries: Vec<BrowserEntry>,
    tree: TreeModel<FileNode<usize>>,
    error: Option<String>,
    order: FileOrder,
    focused: bool,
    applied: String,
    reveal: bool,
    filter: String,
    pub(super) editing_filter: Option<Box<Editor>>,
    marked: Option<Range<usize>>,
    expanded: bool,
    preview: RefCell<Option<FilePreview>>,
    outline: RefCell<Option<(TextVersion, Vec<Heading>)>>,
    pub wheel_anchor: Option<(TextVersion, usize)>,
    outline_view: Rc<Cell<Option<(usize, f32, f32)>>>,
    split: Option<f32>,
}

pub(super) struct FilePreview {
    path: PathBuf,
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
        Self::new(path, &text)
    }

    fn new(path: PathBuf, source: &str) -> Self {
        let text = source
            .replace("\r\n", "\n")
            .replace(|c: char| c != '\n' && c.is_control(), " ");
        Self { path, text, target: None, query: None }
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
fn files_preview_renders_only_markdown() {
    let dir = tempdir().unwrap();
    for name in ["notes.md", "notes.MARKDOWN", "notes.txt"] {
        let path = dir.path().join(name);
        write(&path, "# 日本語\r\n\r\n**太字**").unwrap();
        let mut rt = editor("");
        rt.state.session.get_mut().add(Some(path)).unwrap();
        focus_explorer(&mut rt, dir.path());
        rt.key(KeyEvent { key: Key::Text("p".into()), mods: rune::Mods::NONE });
        rt.frame(0.05);
        assert!(rt.find("file-overlay").unwrap().0 < rt.find("editor").unwrap().0);
        let expected = if name == "notes.txt" { "# 日本語\n\n**太字**" } else { "太字" };
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(expected)), "{name}");
    }
}

impl Browser {
    pub fn composing(&self) -> bool {
        self.marked.is_some()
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
                .filter(|e| e.open)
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

    pub fn update(&mut self, session: &Session, visible: bool, focused: bool, tx: &mut Tx) {
        let Some(root) = session.project_root().filter(|_| visible) else {
            if !self.dir.as_os_str().is_empty() {
                *self = Self { split: self.split, ..Self::default() };
            }
            return;
        };
        let path = session.tabs.get(session.panes.active()).and_then(file_path);
        self.follow(root, path, session.display.file_browser_order, focused);
        self.sync(tx);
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
        node.data.is_none_or(|i| self.entries[i].readable())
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
    assert!(!rt.state.browser_focused);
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
    assert!(rt.state.browser_focused);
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
        if self.session.get_mut().project_root().is_none() {
            self.focus_editor(tx);
            self.session.get_mut().active().reading = false;
            self.session.get_mut().prompt_open_folder();
            return;
        }
        if !self.panels.files {
            return self.focus_explorer(tx);
        }
        self.panels.files = false;
        if self.browser_focused {
            self.focus_editor(tx);
        }
    }

    pub(super) fn focus_explorer(&mut self, tx: &mut Tx) {
        self.focus_editor(tx);
        self.session.get_mut().active().cancel_japanese();
        self.panels.files = true;
        self.browser_focused = true;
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
        } else {
            match session.add(Some(path.to_owned())) {
                Ok(()) => {
                    self.browser_focused = false;
                    self.browser.blur();
                }
                Err(err) => session.active().msg = format!("Cannot open {}: {err}", path.display()),
            }
        }
    }

    pub(super) fn copy_browser_file(&mut self, path: &Path, permanent: bool) {
        let session = self.session.get_mut();
        let result = absolute(path).and_then(|absolute| {
            let text = session.link_file(&absolute, permanent)?;
            self.clipboard.copy_text(&text)
        });
        if let Err(err) = result {
            session.active().msg = format!("Explorer: {err}");
        }
    }

    pub fn browser_key(&mut self, key: K, mods: Mods, repeat: bool) -> bool {
        let b = &mut self.browser;
        if !self.panels.files || !self.browser_focused {
            return false;
        }
        if let Some(prompt) = &mut b.editing_filter {
            if b.marked.is_some() {
                return true;
            }
            if !prompt.japanese_key(key, mods) {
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
                K::Char(c @ ('y' | 'Y')) if !repeat => {
                    if let Some((false, path)) = b.selected() {
                        let path = path.to_owned();
                        self.copy_browser_file(&path, c == 'Y' || mods.contains(Mods::SHIFT));
                    }
                }
                K::Char('o') if !repeat => self.file_command(GuiCommand::OpenFolder),
                K::Char('p') if !repeat => self.file_command(GuiCommand::FilePreview),
                K::Char('s') if !repeat => self.file_command(GuiCommand::SortFiles),
                K::Char('/') => self.file_command(GuiCommand::FilterFiles),
                K::Esc if b.expanded => b.expanded = false,
                K::Esc if b.filter.is_empty() => {
                    b.blur();
                    self.browser_focused = false;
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
fn filter_ime_replaces_only_the_marked_text() {
    let mut prompt = Box::<Editor>::default();
    prompt.set_mode(Mode::Files);
    prompt.cmd = "猫.md".into();
    prompt.prompt_replace("猫".len().."猫".len(), "");
    let mut browser = Browser {
        focused: true,
        editing_filter: Some(prompt),
        ..Browser::default()
    };
    assert!(browser.ime(&Ime::Preedit("い".into(), None, vec![])));
    assert!(browser.ime(&Ime::Preedit("いぬ".into(), None, vec![])));
    assert_eq!(browser.query(), "猫いぬ.md");
    assert!(browser.ime(&Ime::Commit("犬\n".into())));
    assert_eq!(browser.query(), "猫犬.md");
    assert!(browser.marked.is_none());
}

impl Browser {
    pub fn blur(&mut self) {
        self.focused = false;
        self.expanded = false;
        self.preview.get_mut().take();
        if self.marked.is_some() {
            self.replace("", false);
        }
    }

    fn replace(&mut self, value: &str, mark: bool) -> bool {
        let Some(prompt) = &mut self.editing_filter else {
            return false;
        };
        let pos = prompt.prompt_pos();
        let range = self.marked.take().unwrap_or(pos..pos);
        let value = value.replace(char::is_control, "");
        let start = range.start;
        prompt.prompt_replace(range, &value);
        self.marked = (mark && !value.is_empty()).then_some(start..start + value.len());
        true
    }

    pub fn ime(&mut self, ev: &Ime) -> bool {
        if !self.focused {
            return false;
        }
        match ev {
            Ime::Preedit(s, ..) => self.replace(s, true),
            Ime::Commit(s) => self.paste(s),
            Ime::Disabled if self.marked.is_some() => self.replace("", false),
            _ => false,
        }
    }

    pub fn paste(&mut self, value: &str) -> bool {
        self.focused && self.replace(value, false)
    }

    pub fn has_headings(&self, editor: &mut Editor) -> bool {
        let mut cache = self.outline.borrow_mut();
        if cache.as_ref().is_none_or(|(v, _)| v != editor.buffer.text_version()) {
            *cache = Some((editor.buffer.text_version().clone(), editor.buffer.headings()));
            self.outline_view.set(None);
        }
        !cache.as_ref().unwrap().1.is_empty()
    }

    pub fn panel(
        &self,
        state: &Workspace,
        editor: &mut Editor,
        files: bool,
        width: f32,
        metrics: Metrics,
        kit: &Kit,
    ) -> El {
        let files = files.then(|| self.files(state, width, metrics, kit));
        let cache = self.outline.borrow();
        let Some((version, headings)) = cache
            .as_ref()
            .filter(|(_, headings)| state.panels.outline && !headings.is_empty())
        else {
            return files.unwrap();
        };
        let head = editor.buffer.head();
        let position = if editor.reading {
            state.previews.borrow().visible_start
        } else if self
            .wheel_anchor
            .as_ref()
            .is_some_and(|(v, at)| v == version && *at == head)
        {
            let layout = editor.buffer.layout(editor.wrap_cols);
            layout.row_start(editor.top.min(layout.last_row()))
        } else {
            head
        };
        let current = headings.partition_point(|h| h.offset <= position);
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
                let view = Some((current, height, line));
                if last.replace(view) == view || height <= 0. {
                    return;
                }
                // Keep two full neighbours when possible, without recentering every row.
                let margin = ((height / line - 1.) / 2.).floor().clamp(0., 2.) * line;
                let y = current.saturating_sub(1) as f32 * line;
                let upper = (y - margin).max(0.);
                let lower = (y + line + margin - height).min(upper);
                let target = pos.offset[1].clamp(lower, upper).min(pos.max[1]);
                if target != pos.offset[1] {
                    handle.update(move |_, tx| tx.scroll_to_instant("outline", 0., target));
                }
            });
        for (i, heading) in headings.iter().enumerate() {
            let at = heading.offset;
            let version = version.clone();
            let mut label = text(heading.title.clone())
                .font(metrics.compact().mono())
                .color(kit.c.text_base)
                .truncate();
            if i + 1 == current {
                label = label.key("active-heading");
            }
            let mut row = rune::row()
                .key(format!("heading-{at}"))
                .h(metrics.line)
                .items_center()
                .pl(12. + heading.depth as f32 * 12.)
                .pr(8.)
                .child(label)
                .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                    if s.composing() {
                        return;
                    }
                    let ed = s.session.get_mut().active();
                    if !ed.mode().is_editing()
                        || ed.buffer.text_version() != &version
                        || ed.has_japanese_preedit()
                    {
                        return;
                    }
                    ed.set_external_selection(at..at);
                    s.browser.wheel_anchor = None;
                    s.reveal_preview(at, tx);
                    s.focus_editor(tx);
                    s.changed(tx);
                });
            if i + 1 == current {
                row = row.fill(Color::srgb(metrics.theme["ui.cursorline"].bg.unwrap()));
            }
            list = list.child(row);
        }
        let outline = col()
            .fill(kit.c.layer_01)
            .child(
                SidebarHeader::new("Outline")
                    .build(kit)
                    .h(metrics.line)
                    .pt(0.)
                    .radius(0.)
                    .fill(kit.c.layer_02),
            )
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

    fn files(&self, state: &Workspace, width: f32, metrics: Metrics, kit: &Kit) -> El {
        let Metrics { line, font, theme, .. } = metrics;
        let inactive = theme["ui.statusline.inactive"];
        let ink = Color::srgb(inactive.fg.unwrap());
        let mono = TextStyle::new(font, 400.).mono();
        let label = |name: String, color: Color| {
            el().size(width, line)
                .clip_soft(0.)
                .child(text(name).font(mono).color(color).absolute(12., (line - font) / 2.))
        };
        let focus = |s: &mut Workspace, tx: &mut Tx| {
            if s.composing() {
                return;
            }
            tx.blur();
            tx.instant();
            s.terminal.get_mut().blur();
            s.browser_focused = true;
            s.chat_focused = false;
            s.session.get_mut().active().cancel_japanese();
            s.browser.focused = true;
        };
        let mut panel = col().key("file-browser").clip_soft(0.).on_press(focus).on_mount(
            |s: &mut Workspace, tx| {
                let b = &s.browser;
                if let Some(path) = &b.active {
                    tx.scroll_into_view_in("files-tree", b.id(path));
                }
            },
        );
        let eye = IconButton::new(&EYE)
            .label("Preview (p)")
            .help("Preview (p)")
            .control_size(ControlSize::Small)
            .variant(IconButtonVariant::Ghost)
            .pressed(self.expanded)
            .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                focus(s, tx);
                s.file_command(GuiCommand::FilePreview);
            })
            .build(kit);
        let sort = Button::new(format!("{:?}", self.order))
            .variant(ButtonVariant::Ghost)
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
        let header = SidebarHeader::new("Explorer")
            .action(rune::row().items_center().child(sort).child(eye))
            .build(kit)
            .h(line)
            .pt(0.)
            .radius(0.)
            .fill(kit.c.layer_02);
        if let Some(prompt) = self.editing_filter.as_ref().filter(|_| self.focused) {
            let (edit, caret) = prompt_edit(prompt, "", width, kit, theme);
            let field = TextInput::new(&edit)
                .plain()
                .width(Some(width))
                .height(line)
                .build(kit);
            panel = panel.child(
                field
                    .key("file-filter")
                    .child(caret.absolute(8., (line - kit.ty.ui_compact.line_px()) / 2.)),
            );
        } else if !self.query().is_empty() {
            panel = panel.child(label(format!("/{}", self.query()), ink));
        }
        let mut style =
            TreeStyle::from_kit(kit).label(metrics.mono(), kit.c.text_base, kit.c.text_base);
        style.row_height = line;
        style.selected = Color::TRANSPARENT;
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
        .row(TreeItem::file)
        .row_el(move |s, node, info, mut row| {
            if s.browser.readable(node) {
                row = row.radius(0.);
                if active.as_deref() == Some(info.id) {
                    row = row.fill(highlight).hover(highlight);
                }
                if info.selected && s.browser.focused && s.browser.editing_filter.is_none() {
                    row = row.border(1., border);
                }
                if !node.dir {
                    let id = node.path.clone();
                    return row.on_secondary_press(move |s: &mut Workspace, point, tx| {
                        if s.composing() {
                            return;
                        }
                        focus(s, tx);
                        s.browser.tree.select(&id);
                        if let Some((false, path)) = s.browser.selected() {
                            s.editor_menu = Some(Menu::ExplorerFile(point, path.to_owned()));
                            s.changed(tx);
                        }
                    });
                }
                return row;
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
            if s.composing() {
                return;
            }
            focus(s, tx);
            if let Some((directory, path)) = s.browser.selected()
                && (directory || !s.browser.expanded)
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
            .fill(kit.c.layer_01)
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
            *preview = path.map(FilePreview::read);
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
            let title = if file.query.is_some() {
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
        let line = metrics.line;
        let inactive = metrics.theme["ui.statusline.inactive"];
        let close = IconButton::new(&CLOSE)
            .label("Close preview")
            .control_size(ControlSize::Small)
            .variant(IconButtonVariant::Ghost)
            .on_press(close)
            .build(kit)
            .key("close-preview");
        col()
            .key("file-overlay")
            .size(width, height)
            .fill(Color::srgb(inactive.bg.unwrap()))
            .clip_soft(0.)
            .child(
                SidebarHeader::new(title)
                    .action(close)
                    .build(kit)
                    .h(line)
                    .pt(0.)
                    .radius(0.)
                    .fill(kit.c.layer_02),
            )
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
        .replace(char::is_control, "�")
}
