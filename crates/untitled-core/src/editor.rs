pub mod action;
pub mod archive;
mod buffer;
mod commands;
mod completion;
pub mod context;
mod japanese;
mod link;
pub mod named;
pub mod panes;
use panes::{Axis, Panes};
mod picker;
mod project_search;
mod prompt;
mod revision_sqlite;
pub mod session;
#[cfg(test)]
mod tests;
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::VecDeque,
    hash::{Hash, Hasher},
    mem::take,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

pub fn is_json(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json") || ext.eq_ignore_ascii_case("jsonc"))
}

pub fn is_markdown(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"))
}

use std::{cell::RefCell, env::current_dir, io, rc::Weak};

use action::{Action, Binding};
pub use buffer::TrackedRanges;
use commands::{MatchKey, image::PastedImage, newline::Markdown};
use completion::Completion;
use crossterm::event::{KeyCode as K, KeyModifiers};
use helix_core::Rope;
#[cfg(feature = "ime")]
use japanese::PreviousCommit;
use named::{Builtin, PrefixCommand, completion_label};
use picker::Picker;
pub use picker::{PickerPage, PickerRow, text_file_prefix};
use regex_cursor::engines::meta::Regex;
use revision_sqlite::Journal;
use serde::{Deserialize, Serialize, Serializer};
use unicode_segmentation::UnicodeSegmentation;
pub use untitled_history::InputOrigin;
use untitled_history::{HistoryDirection, Origins, Revision, Spans};
#[cfg(feature = "ime")]
use untitled_ime::JapaneseInput;
use untitled_layout::{Cell, Layout, RowIndex};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub struct MenuRow {
    pub label: Cow<'static, str>,
    pub selected: bool,
    pub binding: Option<Range<usize>>,
}

impl MenuRow {
    /// Place a candidate page around the visible clause without changing the viewport.
    pub fn candidate_panel(
        mut page: Vec<Self>,
        clause: Range<usize>,
        rows: usize,
        border: usize,
    ) -> Option<(usize, Vec<Self>)> {
        let above = clause.start;
        let below = rows.saturating_sub(clause.end);
        let upwards = page.len() + border > below && above > below;
        let space = if upwards { above } else { below };
        let len = page.len().min(space.saturating_sub(border));
        if len == 0 {
            return None;
        }
        // Keep the original page numbers in sync with the IME's digit shortcuts.
        let selected = page.iter().position(|row| row.selected).unwrap_or(0);
        let start = (selected + 1).saturating_sub(len);
        page.truncate(start + len);
        page.drain(..start);
        let top = if upwards { above - len - border } else { clause.end };
        Some((top, page))
    }

    fn plain(label: impl Into<Cow<'static, str>>, selected: bool) -> Self {
        Self { label: label.into(), selected, binding: None }
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub enum Mode {
    #[default]
    Normal,
    Select,
    Insert,
    Command,
    Files,
    Pattern,
    Keep,
    Remove,
    Search,
    Shell(bool), // insert output instead of piping the selection
}
impl Mode {
    pub fn status_label(self) -> Option<(&'static str, &'static str)> {
        let (label, scope) = match self {
            Self::Normal => (" NOR ", "ui.statusline.normal"),
            Self::Insert => (" INS ", "ui.statusline.insert"),
            Self::Select => (" SEL ", "ui.statusline.select"),
            Self::Command
            | Self::Files
            | Self::Pattern
            | Self::Keep
            | Self::Remove
            | Self::Search
            | Self::Shell(_) => {
                return None;
            }
        };
        Some((label, scope))
    }
}

#[derive(Default, Copy, Clone, PartialEq)]
pub enum Pending {
    #[default]
    None,
    Goto,
    View,
    Replace,
    Match(MatchKey),
    Space,
    Window,
    Reload,
}

#[derive(Clone, Copy)]
pub struct KeyHelp {
    pub prefix: &'static [&'static str],
    pub title: &'static str,
    pending: Pending,
}

pub struct KeyHint {
    /// Alternative next keys. Empty for an instruction without a binding.
    pub keys: Vec<String>,
    pub description: &'static str,
    pub submenu: bool,
    pub command: Option<PrefixCommand>,
}

impl Pending {
    pub fn key_help(self) -> Option<KeyHelp> {
        use helix_core::{movement::Direction, textobject::TextObject};
        let (prefix, title): (&[&str], _) = match self {
            Self::Space => (&["Space"], "Commands"),
            Self::Window => (&["Ctrl-w"], "Window"),
            Self::Goto => (&["g"], "Go to"),
            Self::View => (&["z"], "View"),
            Self::Match(MatchKey::Menu) => (&["m"], "Match"),
            Self::Match(MatchKey::Object(TextObject::Inside)) => (&["m", "i"], "Select inside"),
            Self::Match(MatchKey::Object(TextObject::Around)) => (&["m", "a"], "Select around"),
            Self::Match(MatchKey::Add) => (&["m", "s"], "Add surround"),
            Self::Match(MatchKey::Delete) => (&["m", "d"], "Delete surround"),
            Self::Match(MatchKey::Replace | MatchKey::With(_)) => (&["m", "r"], "Replace surround"),
            Self::Match(MatchKey::Paragraph(Direction::Forward)) => (&["]"], "Paragraph"),
            Self::Match(MatchKey::Paragraph(Direction::Backward)) => (&["["], "Paragraph"),
            _ => return None,
        };
        Some(KeyHelp { prefix, title, pending: self })
    }
}

impl KeyHelp {
    pub fn hints(self) -> Vec<KeyHint> {
        use action::Action::*;
        use helix_core::movement::Direction;

        let instruction = |description| {
            vec![KeyHint { keys: Vec::new(), description, submenu: false, command: None }]
        };
        let actions: &[(Action, &str)] = match self.pending {
            Pending::Goto => &[
                (GotoFileStart, "File start or numbered line"),
                (GotoLine, "Numbered line"),
                (GotoLastLine, "File end"),
                (GotoLineStart, "Line start"),
                (GotoLineEnd, "Line end"),
                (GotoFirstNonwhitespace, "First nonblank"),
                (GotoColumn, "Column"),
                (MoveLineDown, "Line down"),
                (MoveLineUp, "Line up"),
                (GotoWindowTop, "Screen top"),
                (GotoWindowCenter, "Screen center"),
                (GotoWindowBottom, "Screen bottom"),
            ],
            Pending::View => &[(AlignViewCenter, "Center cursor line")],
            Pending::Match(MatchKey::Menu) => &[
                (SelectTextobjectInner, "Select inside"),
                (SelectTextobjectAround, "Select around"),
                (SurroundAdd, "Add surround"),
                (SurroundDelete, "Delete surround"),
                (SurroundReplace, "Replace surround"),
            ],
            Pending::Match(MatchKey::Paragraph(Direction::Forward)) => {
                &[(GotoNextParagraph, "Paragraph")]
            }
            Pending::Match(MatchKey::Paragraph(Direction::Backward)) => {
                &[(GotoPrevParagraph, "Paragraph")]
            }
            Pending::Match(MatchKey::Object(_)) => {
                return [
                    ("w", "Word"),
                    ("W", "WORD"),
                    ("p", "Paragraph"),
                    ("m", "Closest surround"),
                    ("<char>", "Explicit surround"),
                ]
                .into_iter()
                .map(|(key, description)| KeyHint {
                    keys: vec![key.to_owned()],
                    description,
                    submenu: false,
                    command: None,
                })
                .collect();
            }
            Pending::Match(MatchKey::Add) => return instruction("Type the surround character"),
            Pending::Match(MatchKey::Delete | MatchKey::Replace) => {
                return instruction("Type the existing surround (m for closest)");
            }
            Pending::Match(MatchKey::With(_)) => {
                return instruction("Type the new surround character");
            }
            _ => &[],
        };
        let hint = |(action, description): (Action, &'static str)| {
            let keys = action
                .bindings()
                .iter()
                .filter_map(|b| match (self.pending, b) {
                    (Pending::Goto, Binding::Goto(k))
                    | (Pending::View, Binding::View(k))
                    | (Pending::Match(MatchKey::Menu), Binding::Match(k))
                    | (Pending::Match(MatchKey::Paragraph(Direction::Forward)), Binding::Next(k))
                    | (Pending::Match(MatchKey::Paragraph(Direction::Backward)), Binding::Prev(k)) => {
                        Some(k.to_string())
                    }
                    _ => None,
                })
                .collect();
            let submenu = self.pending == Pending::Match(MatchKey::Menu);
            KeyHint { keys, description, submenu, command: None }
        };
        actions
            .iter()
            .copied()
            .map(hint)
            .chain(PrefixCommand::hints(self.pending))
            .chain((self.pending == Pending::Goto).then(|| hint((GotoLastModification, "Last edit"))))
            .collect()
    }
}

#[derive(Default, Copy, Clone)]
pub(crate) struct Navigation {
    pub count: usize,
    pub pending: Pending,
}

#[derive(Default)]
enum InsertState {
    #[default]
    Fresh,
    Before(Spans),
    Grouped,
}

#[derive(Default)]
struct SearchPreview {
    origin: Spans,
    mode: Mode,
    reverse: bool,
    stepped: bool,
    matches: std::cell::OnceCell<usize>,
}

#[derive(Deserialize)]
#[serde(from = "Mode")]
enum InputState {
    Normal(Navigation),
    Select(Navigation),
    Insert(InsertState),
    Command { palette: bool },
    Picker(Box<Picker>),
    TextPrompt,
    Pattern,
    Keep,
    Remove,
    Search(SearchPreview),
    Shell(bool),
}
impl Default for InputState {
    fn default() -> Self {
        Self::Normal(Navigation::default())
    }
}
impl From<Mode> for InputState {
    fn from(m: Mode) -> Self {
        match m {
            Mode::Normal => Self::default(),
            Mode::Select => Self::Select(Default::default()),
            Mode::Insert => Self::Insert(Default::default()),
            Mode::Command => Self::Command { palette: false },
            // Sidebar filters and chat use the same prompt without a results list.
            Mode::Files => Self::TextPrompt,
            Mode::Pattern => Self::Pattern,
            Mode::Keep => Self::Keep,
            Mode::Remove => Self::Remove,
            Mode::Search => Self::Search(Default::default()),
            Mode::Shell(b) => Self::Shell(b),
        }
    }
}
impl InputState {
    fn mode(&self) -> Mode {
        match self {
            Self::Normal(_) => Mode::Normal,
            Self::Select(_) => Mode::Select,
            Self::Insert(_) => Mode::Insert,
            Self::Command { .. } => Mode::Command,
            Self::Picker(_) | Self::TextPrompt => Mode::Files,
            Self::Pattern => Mode::Pattern,
            Self::Keep => Mode::Keep,
            Self::Remove => Mode::Remove,
            Self::Search(_) => Mode::Search,
            Self::Shell(b) => Mode::Shell(*b),
        }
    }
}
impl Serialize for InputState {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.mode().serialize(s)
    }
}

// Keep the allocation alive as long as any cache still holds its identity.
#[derive(Clone, Default, Eq)]
struct Identity(Rc<()>);

impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Hash for Identity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Rc::as_ptr(&self.0).hash(state);
    }
}

/// Identity of a live buffer, independent of its path and SQLite journal.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct DocumentId(Identity);

#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct TextVersion(Identity);

#[derive(Default, Serialize, Deserialize)]
pub struct Buffer {
    #[serde(skip)]
    rope: OnceCell<Rope>,
    #[serde(skip)]
    has_crlf: OnceCell<bool>,
    #[serde(skip)]
    markdown: Markdown,
    #[serde(skip)]
    document_id: DocumentId,
    #[serde(skip)]
    text_version: TextVersion,
    #[serde(skip)]
    tracked_ranges: Vec<Weak<TrackedRanges>>,
    #[serde(skip)]
    origins: Arc<Origins>,
    #[serde(skip)]
    index: RefCell<RowIndex>,
    baseline: Option<Arc<String>>,
    undo: VecDeque<Revision>,
    redo: VecDeque<Revision>,
    #[serde(skip)]
    journal: Option<Journal>,
    #[serde(skip)]
    history_bytes: usize,
    spans: Spans,
    text: Arc<String>,
    head: usize,
    dirty: bool,
}
#[derive(Default, Serialize, Deserialize)]
pub struct Editor {
    #[serde(flatten)]
    pub buffer: Buffer,
    #[serde(skip)]
    pub rows: usize,
    #[serde(skip)]
    mouse_anchor: Option<(usize, bool)>, // byte offset, dragged
    #[serde(skip)]
    pasted_image: Option<PastedImage>,
    #[serde(rename = "mode")]
    input: InputState,
    #[cfg(feature = "ime")]
    #[serde(skip)]
    japanese: Option<JapaneseInput>,
    #[cfg(feature = "ime")]
    #[serde(skip)]
    previous_commit: Option<PreviousCommit>,
    pub path: PathBuf,
    #[serde(skip)]
    pub ghosttext_connected: bool,
    #[serde(default, skip_serializing)]
    pub ghosttext_source: Option<GhostTextSource>,
    #[serde(default)]
    scratch_number: usize,
    #[serde(skip)]
    pub disk_conflict: bool,
    #[serde(skip)]
    completion: Option<Completion>,
    #[serde(skip)]
    search_regex: Option<(String, Regex)>,
    #[serde(skip)]
    last_search: String,
    pub cmd: String,
    #[serde(skip)]
    pub prompt_cursor: Option<usize>, // None follows the end, including path completions.
    pub msg: String,
    pub top: usize,
    #[serde(skip)]
    pub wrap_cols: usize,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct GhostTextSource {
    pub host: Option<String>,
    pub page_url: Option<String>,
    pub field_id: Option<Uuid>,
}

impl Editor {
    pub fn from_text(text: String) -> Self {
        let mut buffer = Buffer { text: Arc::new(text), ..Buffer::default() };
        buffer.normalize();
        Self { buffer, ..Self::default() }
    }

    pub fn working_dir(&self) -> io::Result<PathBuf> {
        match self.path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => Ok(dir.to_owned()),
            _ => current_dir(),
        }
    }

    pub fn mode(&self) -> Mode {
        self.input.mode()
    }
    pub fn set_mode(&mut self, mode: Mode) {
        self.set_input(mode.into());
    }
    fn set_input(&mut self, input: InputState) {
        self.finish_image_label(false);
        #[cfg(feature = "ime")]
        if input.mode() != Mode::Insert {
            self.japanese = None;
        }
        self.input = input;
    }
    pub(crate) fn navigation(&mut self) -> Option<&mut Navigation> {
        match &mut self.input {
            InputState::Normal(n) | InputState::Select(n) => Some(n),
            _ => None,
        }
    }
    pub fn pending(&self) -> Pending {
        match self.input {
            InputState::Normal(n) | InputState::Select(n) => n.pending,
            _ => Pending::None,
        }
    }
    pub fn command_line(&self) -> String {
        let (mut line, at) = self.prompt_display("");
        line.insert(at, '▏');
        if self.japanese_enabled() && self.japanese_prompt() {
            line.insert_str(0, "[あ] ");
        }
        line
    }

    /// Prompt text and the byte offset of its caret, without mode or cursor glyphs.
    pub fn prompt_display(&self, marked: &str) -> (String, usize) {
        let prefix = match &self.input {
            InputState::Picker(picker) => picker.prefix(),
            InputState::TextPrompt => "Files: ",
            InputState::Shell(true) => "insert output: ",
            InputState::Shell(false) => "pipe: ",
            InputState::Pattern => "select: ",
            InputState::Keep => "keep: ",
            InputState::Remove => "remove: ",
            InputState::Search(s) if s.reverse => "?",
            InputState::Search(_) => "/",
            _ => ":",
        };
        let (left, right) = self.cmd.split_at(self.prompt_pos());
        let local = self.japanese_preedit();
        let preedit = local.as_deref().unwrap_or(marked);
        (format!("{prefix}{left}{preedit}{right}"), prefix.len() + left.len() + preedit.len())
    }
    /// Display-only default for an empty selection regex prompt.
    pub fn regex_placeholder(&self) -> Option<&str> {
        (matches!(self.mode(), Mode::Pattern | Mode::Keep | Mode::Remove)
            && self.cmd.is_empty()
            && !self.last_search.is_empty()
            && !self.has_japanese_preedit())
        .then_some(self.last_search.as_str())
    }
    pub fn conversion_rows(&self, rows: usize) -> Vec<MenuRow> {
        #[cfg(not(feature = "ime"))]
        let _ = rows;
        #[cfg(feature = "ime")]
        if let Some(ime) = &self.japanese
            && ime.active_clause().is_some()
        {
            let mut lines = ime.menu_rows(rows);
            if (ime.registering() || self.mode() == Mode::Insert) && !self.msg.is_empty() {
                lines.insert(0, (self.msg.clone(), false));
            }
            return lines
                .into_iter()
                .map(|(label, selected)| MenuRow::plain(label, selected))
                .collect();
        }
        Vec::new()
    }
    /// Each row carries its label, selection state, and the byte range of its key binding.
    pub fn menu_rows(&mut self, rows: usize, gui: bool) -> Vec<MenuRow> {
        if self.japanese_active_clause().is_some() {
            return self.conversion_rows(rows);
        }
        let limit = rows.min(8);
        if let InputState::Picker(picker) = &mut self.input {
            return picker.menu_rows(rows, limit);
        }
        let prompt = match self.pending() {
            Pending::Match(MatchKey::Find(_, _)) => "Type the character to find",
            Pending::Replace => "Type the replacement character",
            _ => {
                if self.completion.as_ref().is_some_and(|menu| menu.start != 0) {
                    return self
                        .candidates(limit)
                        .map(|(name, sel)| MenuRow::plain(name.to_owned(), sel))
                        .collect();
                }
                let width = self.candidates(limit).map(|(name, _)| name.len()).max().unwrap_or(0);
                return self
                    .candidates(limit)
                    .map(|(name, selected)| {
                        let label = completion_label(name, width, gui);
                        let start = width + 2;
                        let binding = label
                            .get(start..)
                            .filter(|s| !s.is_empty())
                            .map(|suffix| start..start + suffix.find(" (").unwrap_or(suffix.len()));
                        MenuRow { label: label.into(), selected, binding }
                    })
                    .collect();
            }
        };
        std::iter::once(MenuRow::plain(prompt, false)).take(rows).collect()
    }
    pub fn status_details(&self, head: &Cell<'_>, cells: &Layout<'_>, full: bool) -> String {
        let row = head.line + 1;
        let column = head.grapheme + 1;
        let percent = row * 100 / (cells.last_line() + 1);
        let selections = self.buffer.spans.cursors(cells).count();
        let mut details = format!("{selections} sel  {row}:{column}  {percent}%");
        if full {
            let ending = if self.buffer.has_crlf() { "CRLF" } else { "LF" };
            use std::fmt::Write as _;
            write!(details, "  {ending}").unwrap();
        }
        details
    }
    #[cfg(test)]
    fn key(&mut self, k: K) -> bool {
        self.key_with_register(k, &mut Vec::new())
    }
    pub fn key_with_register(&mut self, k: K, register: &mut Vec<String>) -> bool {
        self.msg.clear();
        let mode = match &mut self.input {
            InputState::Insert(state) => {
                let grouped = matches!(state, InsertState::Grouped);
                self.insert_key(k, grouped);
                return true;
            }
            InputState::Normal(nav) => {
                let nav = take(nav);
                self.navigation_key(k, register, nav, false);
                return true;
            }
            InputState::Select(nav) => {
                let nav = take(nav);
                self.navigation_key(k, register, nav, true);
                return true;
            }
            InputState::Command { .. }
            | InputState::Picker(_)
            | InputState::TextPrompt
            | InputState::Pattern
            | InputState::Keep
            | InputState::Remove
            | InputState::Search(_)
            | InputState::Shell(_) => self.mode(),
        };
        if matches!(self.input, InputState::Picker(_)) {
            match k {
                K::Esc => {
                    self.close_picker();
                    return true;
                }
                K::Enter => {
                    if let Some(path) = self.picked_path() {
                        self.close_picker();
                        if let Err(err) = self.switch_to(&path) {
                            self.msg = err.to_string();
                        }
                    } else {
                        self.jump_to_heading();
                    }
                    return true;
                }
                _ if self.picker_nav(k) => return true,
                _ => (),
            }
        }
        if self.completion_key(k, &[]) {
            return true;
        }
        self.completion = None;
        if self.prompt_key(k, KeyModifiers::NONE) {
            return true;
        }
        if let K::Char(c) = k {
            let at = self.prompt_pos();
            self.prompt_replace(at..at, &c.to_string());
            return true;
        }
        if matches!(k, K::Enter | K::Esc) {
            self.prompt_cursor = None;
        }
        if mode == Mode::Files {
            return true;
        }
        if mode == Mode::Search {
            match k {
                K::Esc | K::Enter => self.finish_search(k == K::Enter),
                _ => (),
            }
            return true;
        }
        match k {
            K::Esc => self.set_mode(Mode::Normal),
            K::Enter => {
                if let Mode::Shell(insert) = mode {
                    self.set_mode(Mode::Normal);
                    if let Err(err) = self.shell_output(insert) {
                        self.msg = format!("Shell: {err}");
                    }
                    return true;
                }
                self.set_mode(Mode::Normal);
                if matches!(mode, Mode::Pattern | Mode::Keep | Mode::Remove) {
                    self.select_matches(mode);
                    return true;
                }
                let input = take(&mut self.cmd);
                if let Some((command, arg)) = Builtin::parse(&input) {
                    return !matches!(self.buffer_builtin(command, arg), named::Outcome::Close(_));
                }
                self.msg = "Unknown command".into();
            }
            _ => {}
        }
        true
    }
}
