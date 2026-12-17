use std::{env::current_dir, fs::read_dir};

use chat::Chat;
#[cfg(test)]
use fs::write;
use fs::{File, metadata};
use markdown::highlights;
use serde_json::to_writer;
#[cfg(test)]
use tempfile::tempdir;
#[cfg(test)]
use untitled_core::theme::Appearance;
use untitled_core::theme::Theme;

use super::*;

pub(super) struct Sidebar {
    pub(super) chat: Option<Chat>,
    pub(super) browser: Option<FileBrowser>,
    pub(super) focus: FocusHandle,
    pub(super) width: Option<f32>,
    pub(super) resize: Option<SidebarResize>,
}

pub(super) const SIDEBAR_SPLITTER: f32 = 6.;

pub(super) struct SidebarResize {
    pub(super) start_x: Pixels,
    pub(super) start_width: f32,
    pub(super) width: f32,
}

#[derive(Clone, Copy)]
enum FileOrder {
    Name,
    Modified,
    Created,
}

struct BrowserEntry {
    path: PathBuf,
    directory: bool,
    text: OnceCell<bool>,
    folded_name: OnceCell<Box<str>>,
}

impl BrowserEntry {
    fn matches(&self, query: &str) -> bool {
        if !query.is_empty() {
            let name = self.folded_name.get_or_init(|| {
                self.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_lowercase()
                    .into_boxed_str()
            });
            if !name.contains(query) {
                return false;
            }
        }
        self.directory
            || *self.text.get_or_init(|| {
                File::open(&self.path)
                    .ok()
                    .is_some_and(|mut file| text_file_prefix(&mut file).is_some())
            })
    }
}

pub(super) struct FileBrowser {
    dir: PathBuf,
    entries: Result<Vec<BrowserEntry>>,
    order: FileOrder,
    scroll: ScrollHandle,
    selected: usize,
    filter: String,
    editing_filter: Option<Box<Editor>>,
    pub(super) marked: Option<Range<usize>>,
    expanded: bool,
    preview: Option<FilePreview>,
}

struct FilePreview {
    path: PathBuf,
    text: SharedString,
    spans: Vec<(Range<usize>, usize)>,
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
        let mut spans = Vec::new();
        let text = match bytes.as_deref() {
            None => "Preview unavailable".into(),
            Some([]) => "Empty file".into(),
            Some(bytes) => {
                let text = String::from_utf8_lossy(bytes)
                    .replace("\r\n", "\n")
                    .replace(|c: char| c != '\n' && c.is_control(), " ");
                if is_markdown(&path) {
                    spans = highlight_scopes(&text, 0..text.len());
                }
                text.into()
            }
        };
        Self { path, text, spans }
    }
}

#[core::prelude::v1::test]
fn preview_highlights_only_markdown_at_displayed_byte_offsets() {
    let dir = tempdir().unwrap();
    for name in ["notes.md", "notes.MARKDOWN", "notes.txt"] {
        let path = dir.path().join(name);
        write(&path, "日本語\r\n\r\n`code`").unwrap();
        let preview = FilePreview::read(path);
        assert_eq!(preview.text.as_ref(), "日本語\n\n`code`");
        if name == "notes.txt" {
            assert!(preview.spans.is_empty());
        } else {
            let theme = Appearance::Light.theme(false);
            let at = preview.text.find("code").unwrap();
            let (_, scope) = preview.spans.iter().find(|(r, _)| r.contains(&at)).unwrap();
            assert_eq!(theme.syntax[*scope].fg, theme["markup.raw"].fg);
        }
    }
}

impl FileBrowser {
    fn read(dir: PathBuf, order: FileOrder) -> Self {
        let entries = read_dir(&dir).map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
                .filter_map(|entry| {
                    let path = entry.path();
                    let kind = entry.file_type().ok()?;
                    let directory = kind.is_dir() || kind.is_symlink() && path.is_dir();
                    (directory || kind.is_file() || kind.is_symlink() && path.is_file()).then_some(
                        BrowserEntry {
                            path,
                            directory,
                            text: OnceCell::new(),
                            folded_name: OnceCell::new(),
                        },
                    )
                })
                .collect()
        });
        let mut browser = Self {
            dir,
            entries,
            order,
            scroll: ScrollHandle::new(),
            selected: 0,
            filter: String::new(),
            editing_filter: None,
            marked: None,
            expanded: false,
            preview: None,
        };
        browser.sort(order);
        browser
    }

    fn sort(&mut self, order: FileOrder) {
        self.order = order;
        if let Ok(entries) = &mut self.entries {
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
        }
    }

    fn query(&self) -> &str {
        self.editing_filter
            .as_ref()
            .map_or(&self.filter, |prompt| &prompt.cmd)
    }

    fn visible(&self) -> impl Iterator<Item = (bool, &Path)> {
        let query = self.query().to_lowercase();
        let parent = self
            .dir
            .parent()
            .filter(|_| query.is_empty())
            .map(|path| (true, path));
        let entries = self
            .entries
            .iter()
            .flatten()
            .filter(move |entry| entry.matches(&query))
            .map(|entry| (entry.directory, entry.path.as_path()));
        parent.into_iter().chain(entries)
    }
}

#[core::prelude::v1::test]
fn browser_filters_names_before_inspecting_files() {
    let dir = tempdir().unwrap();
    let note = dir.path().join("Ａ猫.md");
    let other = dir.path().join("B.md");
    write(&note, "猫").unwrap();
    write(&other, "\0").unwrap();
    let mut browser = FileBrowser::read(dir.path().into(), FileOrder::Name);
    assert_eq!(browser.visible().next(), Some((true, dir.path().parent().unwrap())));
    browser.filter = "ａ猫".into();
    assert_eq!(browser.visible().collect::<Vec<_>>(), [(false, note.as_path())]);
    write(&other, "now text").unwrap();
    browser.sort(FileOrder::Modified);
    browser.filter = "b".into();
    assert_eq!(browser.visible().collect::<Vec<_>>(), [(false, other.as_path())]);
}

impl Workspace {
    pub(super) fn finish_sidebar_resize(&mut self, cx: &mut Context<Self>) {
        let Some(resize) = self.sidebar.resize.take() else { return };
        if resize.width != resize.start_width {
            self.sidebar.width = Some(resize.width);
            let save = || -> Result<()> {
                let path = self.file.with_file_name("gui-file-browser-width.json");
                let mut tmp = NamedTempFile::new_in(path.parent().unwrap())?;
                to_writer(&mut tmp, &resize.width)?;
                tmp.persist(path)?;
                Ok(())
            };
            if let Err(err) = save() {
                failure("gui.file_browser_width_save_failed", &err);
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_file_browser(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(chat) = &mut self.sidebar.chat {
            if chat.marked.is_some() {
                return;
            }
            chat.hide();
        }
        if self.sidebar.browser.take().is_some() {
            self.finish_sidebar_resize(cx);
            self.handle.focus(w);
        } else if !self.composition.is_active() && !self.terminal.composing() {
            let dir = self
                .session
                .active()
                .path
                .parent()
                .map_or_else(current_dir, |dir| Ok(dir.to_owned()));
            match dir {
                Ok(dir) => self.open_browser_entry(&dir, true, w, cx),
                Err(err) => self.session.active().msg = format!("Files: {err}"),
            }
        }
        cx.notify();
    }

    fn open_browser_entry(
        &mut self,
        path: &Path,
        directory: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if directory {
            let order = self
                .sidebar
                .browser
                .as_ref()
                .map_or(FileOrder::Name, |browser| browser.order);
            self.sidebar.browser = Some(FileBrowser::read(path.to_owned(), order));
            self.sidebar.focus.focus(w);
            cx.notify();
        } else if !self.composition.is_active() && !self.terminal.composing() {
            match self.session.add(Some(path.to_owned())) {
                Ok(()) => {
                    self.terminal.blur();
                    self.handle.focus(w);
                    self.changed(cx);
                }
                Err(err) => {
                    self.session.active().msg = format!("Cannot open {}: {err}", path.display());
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn file_browser_key(
        &mut self,
        ev: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = &ev.keystroke;
        let browser = self.sidebar.browser.as_mut().unwrap();
        if let Some(prompt) = &mut browser.editing_filter {
            if browser.marked.is_some() {
                return false;
            }
            let (code, mods) = japanese_keystroke(key);
            let ime_handled = (ev.is_held && matches!(code, KeyCode::F(2 | 13 | 14)))
                || prompt.japanese_key(code, mods);
            if !ime_handled {
                match (code, mods) {
                    (KeyCode::Esc, KeyModifiers::NONE)
                    | (KeyCode::Char('c'), KeyModifiers::CONTROL) => browser.editing_filter = None,
                    (KeyCode::Enter, KeyModifiers::NONE) => {
                        browser.filter = browser.editing_filter.take().unwrap().cmd;
                    }
                    _ if prompt.prompt_key(code, mods) => (),
                    _ => return false,
                }
            }
            browser.selected = 0;
        } else {
            if key.modifiers.control || key.modifiers.alt || key.modifiers.platform {
                return true;
            }
            match key.key.as_str() {
                "j" => {
                    if browser.visible().nth(browser.selected + 1).is_some() {
                        browser.selected += 1;
                    }
                }
                "k" => browser.selected = browser.selected.saturating_sub(1),
                "h" | "l" | "enter" => {
                    let entry = if key.key == "h" {
                        browser.dir.parent().map(|path| (true, path))
                    } else {
                        browser.visible().nth(browser.selected)
                    };
                    if let Some((directory, path)) = entry {
                        let path = path.to_owned();
                        self.open_browser_entry(&path, directory, w, cx);
                    }
                    return true;
                }
                "o" => cx.open_with_system(&browser.dir),
                "p" if !ev.is_held => browser.expanded = !browser.expanded,
                "s" if !ev.is_held => {
                    browser.sort(match browser.order {
                        FileOrder::Name => FileOrder::Modified,
                        FileOrder::Modified => FileOrder::Created,
                        FileOrder::Created => FileOrder::Name,
                    });
                    browser.selected = 0;
                    browser.scroll.set_offset(point(px(0.), px(0.)));
                }
                "escape" if browser.expanded => browser.expanded = false,
                "escape" if browser.filter.is_empty() => {
                    self.toggle_file_browser(w, cx);
                    return true;
                }
                "escape" => {
                    browser.filter.clear();
                    browser.selected = 0;
                }
                name if matches!(name, "/" | "slash") || key.key_char.as_deref() == Some("/") => {
                    let mut prompt = Box::<Editor>::default();
                    prompt.set_mode(Mode::Files);
                    prompt.rows = 6;
                    prompt.cmd.clone_from(&browser.filter);
                    browser.editing_filter = Some(prompt);
                }
                _ => return true,
            }
        }
        browser.scroll.scroll_to_item(browser.selected);
        cx.notify();
        true
    }

    pub(super) fn sidebar_input(&self, w: &Window) -> Option<(&Editor, Option<&Range<usize>>)> {
        if !self.sidebar.focus.is_focused(w) {
            return None;
        }
        if let Some(chat) = self.sidebar.chat.as_ref().filter(|c| c.visible) {
            return Some((&chat.prompt, chat.marked.as_ref()));
        }
        let browser = self.sidebar.browser.as_ref()?;
        Some((browser.editing_filter.as_deref()?, browser.marked.as_ref()))
    }

    pub(super) fn replace_sidebar(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        mark: bool,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((prompt, marked)) = self.sidebar_input(w) else { return false };
        let query = &prompt.cmd;
        let range = range
            .map(|r| Utf16Range(r).resolve(query, Surrogate::After).bytes)
            .or_else(|| marked.cloned())
            .unwrap_or_else(|| {
                let head = prompt.prompt_pos();
                head..head
            });
        let start = range.start;
        if let Some(chat) = self.sidebar.chat.as_mut().filter(|c| c.visible) {
            if chat.composing() {
                chat.prompt.prompt_replace(range, text);
                chat.marked = (mark && !text.is_empty()).then_some(start..start + text.len());
                chat.save_draft();
                cx.notify();
            }
            return true;
        }
        let browser = self.sidebar.browser.as_mut().unwrap();
        let text = text.replace(char::is_control, "");
        browser.editing_filter.as_mut().unwrap().prompt_replace(range, &text);
        browser.marked = (mark && !text.is_empty()).then_some(start..start + text.len());
        browser.selected = 0;
        browser.scroll.scroll_to_item(0);
        cx.notify();
        true
    }
}

impl Sidebar {
    pub(super) fn panel(
        &mut self,
        (editor, review): (&Editor, Option<&Review>),
        sidebar_width: f32,
        (cell_width, line_height): (f32, f32),
        theme: &'static Theme,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> (Option<Stateful<Div>>, Option<Div>) {
        let current = editor.path.as_path();
        let sz = w.viewport_size();
        let active = theme["ui.bufferline.active"];
        let inactive = theme["ui.statusline.inactive"];
        let chat = self.chat.as_mut().filter(|c| c.visible);
        let browser_border = rgb(theme["ui.window"].fg.unwrap());
        let mut overlay = None;
        let sidebar = self
            .browser
            .as_mut()
            .map(|browser| {
                let focused = self.focus.is_focused(w);
                browser.expanded &= focused;
                let focus = self.focus.clone();
                let view = cx.entity();
                let candidates = browser
                    .editing_filter
                    .as_mut()
                    .filter(|_| focused)
                    .map_or_default(|prompt| prompt.menu_rows(6, true));
                let row = |directory, path: &Path, selected| {
                    let label = if path == browser.dir.parent().unwrap_or(&browser.dir) {
                        "../".into()
                    } else {
                        let name = path
                            .file_name()
                            .unwrap()
                            .to_string_lossy()
                            .replace(char::is_control, "�");
                        let suffix = if directory { "/" } else { "" };
                        format!("{name}{suffix}")
                    };
                    let path = path.to_owned();
                    div()
                        .id(Arc::<Path>::from(path.as_path()))
                        .flex_none()
                        .px_3()
                        .truncate()
                        .cursor_pointer()
                        .when(directory, |row| {
                            row.text_color(rgb(theme["ui.statusline.normal"].fg.unwrap()))
                        })
                        .when(selected, |row| {
                            row.bg(rgb(active.bg.unwrap())).text_color(rgb(active.fg.unwrap()))
                        })
                        .when(!selected, |row| {
                            row.hover(move |style| {
                                style.bg(rgb(theme["ui.cursorline"].bg.unwrap()))
                            })
                        })
                        .child(label)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_browser_entry(&path, directory, w, cx);
                        }))
                };
                let mut entries = div()
                    .id("file-list")
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&browser.scroll);
                let first = (-f32::from(browser.scroll.offset().y) / line_height) as usize;
                let rows = (f32::from(sz.height) / line_height).ceil() as usize;
                // Keep the current viewport and one screen ahead available to wheel scrolling.
                let limit = first.max(browser.selected) + 2 * rows;
                let mut preview_path = None;
                for (i, (directory, path)) in browser.visible().take(limit).enumerate() {
                    let selected =
                        if focused { i == browser.selected } else { !directory && path == current };
                    if browser.expanded && selected && !directory {
                        preview_path = Some(path.to_owned());
                    }
                    entries = entries.child(row(directory, path, selected));
                }
                if let Err(err) = &browser.entries {
                    entries =
                        entries.child(div().px_3().child(format!("Cannot read folder: {err}")));
                }
                if browser.preview.as_ref().map(|p| &p.path) != preview_path.as_ref() {
                    browser.preview = preview_path.map(FilePreview::read);
                }
                if browser.expanded {
                    let file = browser.preview.as_ref();
                    let title = file.map_or_else(
                        || "Preview".into(),
                        |p| {
                            p.path
                                .file_name()
                                .unwrap()
                                .to_string_lossy()
                                .replace(char::is_control, "�")
                        },
                    );
                    let text = file.map_or_else(
                        || StyledText::new("Select a file with j/k"),
                        |p| {
                            StyledText::new(p.text.clone())
                                .with_highlights(highlights(&p.spans, theme))
                        },
                    );
                    overlay = Some(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .h_full()
                            .w(relative(0.7))
                            .flex()
                            .flex_col()
                            .occlude()
                            .overflow_hidden()
                            .border_l_1()
                            .border_color(browser_border)
                            .bg(rgb(inactive.bg.unwrap()))
                            .text_color(rgb(inactive.fg.unwrap()))
                            .child(
                                div()
                                    .flex_none()
                                    .px_3()
                                    .truncate()
                                    .bg(rgb(active.bg.unwrap()))
                                    .text_color(rgb(active.fg.unwrap()))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .id(file.map_or_else(
                                        || ElementId::from("file-preview"),
                                        |p| ElementId::from(Arc::<Path>::from(p.path.as_path())),
                                    ))
                                    .flex_1()
                                    .min_h_0()
                                    .p_3()
                                    .overflow_y_scroll()
                                    .child(text),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .px_3()
                                    .truncate()
                                    .border_t_1()
                                    .border_color(browser_border)
                                    .child("Preview  ·  j/k  ·  Esc to close"),
                            ),
                    );
                }
                div()
                    .id("file-browser")
                    .track_focus(&self.focus)
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(sidebar_width))
                    .min_h_0()
                    .overflow_hidden()
                    .bg(rgb(inactive.bg.unwrap()))
                    .text_color(rgb(inactive.fg.unwrap()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _, w, cx| {
                            if !v.composition.is_active() && !v.terminal.composing() {
                                v.sidebar.focus.focus(w);
                                cx.notify();
                            }
                        }),
                    )
                    .when(browser.editing_filter.is_some() || !browser.query().is_empty(), |d| {
                        let label =
                            browser.editing_filter.as_ref().filter(|_| focused).map_or_else(
                                || format!("/{}", browser.query()),
                                |prompt| prompt.command_line().replacen("Files: ", "/", 1),
                            );
                        d.child(div().relative().flex_none().px_3().truncate().child(label).when(
                            focused && browser.editing_filter.is_some(),
                            |prompt| {
                                prompt.child(
                                    canvas(
                                        |_, _, _| (),
                                        move |bounds, (), w, cx| {
                                            w.handle_input(
                                                &focus,
                                                ElementInputHandler::new(bounds, view),
                                                cx,
                                            );
                                        },
                                    )
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full(),
                                )
                            },
                        ))
                    })
                    .children(candidates.into_iter().map(|candidate| {
                        let style =
                            theme[if candidate.selected { "ui.menu.selected" } else { "ui.menu" }];
                        div()
                            .flex_none()
                            .px_3()
                            .truncate()
                            .bg(rgb(style.bg.unwrap()))
                            .text_color(rgb(style.fg.unwrap()))
                            .child(candidate.label.into_owned())
                    }))
                    .child(entries)
                    .child(
                        div()
                            .mt_auto()
                            .flex_none()
                            .px_3()
                            .truncate()
                            .border_t_1()
                            .border_color(browser_border)
                            .child(match browser.order {
                                FileOrder::Name => "Sort: Name",
                                FileOrder::Modified => "Sort: Modified",
                                FileOrder::Created => "Sort: Created",
                            }),
                    )
            })
            .or_else(|| {
                chat.map(|chat| {
                    chat.panel(
                        &self.focus,
                        (editor, review),
                        (sidebar_width, cell_width, line_height),
                        theme,
                        w,
                        cx,
                    )
                })
            });
        (sidebar, overlay)
    }
}
