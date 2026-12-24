pub mod action;
pub mod archive;
mod buffer;
mod commands;
mod completion;
pub mod context;
pub mod headless;
mod japanese;
mod link;
pub mod markdown;
pub mod named;
mod owner;
pub mod panes;
use panes::{Axis, Panes};
mod picker;
mod project_search;
mod prompt;
pub mod remote;
pub mod replica;
pub mod repository;
mod revision_sqlite;
mod revisions;
use revisions::Revisions;
pub mod session;
#[cfg(test)]
mod tests;
use std::{
    cell::OnceCell,
    collections::VecDeque,
    hash::{Hash, Hasher},
    mem::take,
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

use std::{cell::RefCell, env::current_dir, io, iter::once, rc::Weak};

use action::{Action, Binding};
pub use buffer::TrackedRanges;
use commands::{MatchKey, image::PastedImage, newline::Markdown};
use completion::Completion;
use crossterm::event::{KeyCode as K, KeyModifiers};
use helix_core::{Rope, movement, textobject};
#[cfg(feature = "ime")]
use japanese::PreviousCommit;
use named::{Builtin, PrefixCommand};
use picker::Picker;
pub use picker::{Heading, PickerPage, PickerRow, PickerStatus, text_file_prefix};
pub use project_search::{SearchFilter, SearchProgress, SearchSource};
use regex_cursor::engines::meta::Regex;
use remote::image::{Label, Paste};
use revision_sqlite::Journal;
use serde::{Deserialize, Serialize, Serializer};
use unicode_segmentation::UnicodeSegmentation;
pub use untitled_history::InputOrigin;
use untitled_history::{HistoryDirection, Origins, Revision, Spans};
#[cfg(feature = "ime")]
use untitled_ime::JapaneseInput;
use untitled_layout::{Cell, Layout, RowIndex};
use untitled_network::ImageReader;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum MenuRow {
    Completion { name: String, selected: bool },
    Candidate { digit: char, text: String, selected: bool },
    Registration { reading: String, text: String, preedit: String },
    RegistrationHelp,
    Notice(String),
    FindCharacter,
    ReplaceCharacter,
}

impl MenuRow {
    pub fn selected(&self) -> bool {
        matches!(
            self,
            Self::Completion { selected: true, .. } | Self::Candidate { selected: true, .. }
        )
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
    pub fn is_editing(self) -> bool {
        matches!(self, Self::Normal | Self::Insert | Self::Select)
    }
}

pub struct CursorStatus {
    pub selections: usize,
    pub row: usize,
    pub column: usize,
    pub percent: usize,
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
        let (prefix, title): (&[&str], _) = match self {
            Self::Space => (&["Space"], "Commands"),
            Self::Window => (&["Ctrl-w"], "Window"),
            Self::Goto => (&["g"], "Go to"),
            Self::View => (&["z"], "View"),
            Self::Match(MatchKey::Menu) => (&["m"], "Match"),
            Self::Match(MatchKey::Object(textobject::TextObject::Inside)) => {
                (&["m", "i"], "Select inside")
            }
            Self::Match(MatchKey::Object(textobject::TextObject::Around)) => {
                (&["m", "a"], "Select around")
            }
            Self::Match(MatchKey::Add) => (&["m", "s"], "Add surround"),
            Self::Match(MatchKey::Delete) => (&["m", "d"], "Delete surround"),
            Self::Match(MatchKey::Replace | MatchKey::With(_)) => (&["m", "r"], "Replace surround"),
            Self::Match(MatchKey::Paragraph(movement::Direction::Forward)) => (&["]"], "Paragraph"),
            Self::Match(MatchKey::Paragraph(movement::Direction::Backward)) => {
                (&["["], "Paragraph")
            }
            _ => return None,
        };
        Some(KeyHelp { prefix, title, pending: self })
    }
}

impl KeyHelp {
    pub fn hints(self) -> Vec<KeyHint> {
        use action::Action::*;

        let instruction = |description| {
            vec![KeyHint {
                keys: Vec::new(),
                description,
                submenu: false,
                command: None,
            }]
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
            Pending::Match(MatchKey::Paragraph(movement::Direction::Forward)) => {
                &[(GotoNextParagraph, "Paragraph")]
            }
            Pending::Match(MatchKey::Paragraph(movement::Direction::Backward)) => {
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
                    | (
                        Pending::Match(MatchKey::Paragraph(movement::Direction::Forward)),
                        Binding::Next(k),
                    )
                    | (
                        Pending::Match(MatchKey::Paragraph(movement::Direction::Backward)),
                        Binding::Prev(k),
                    ) => Some(k.to_string()),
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
            .chain(
                (self.pending == Pending::Goto).then(|| hint((GotoLastModification, "Last edit"))),
            )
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
    matches: OnceCell<usize>,
}

#[derive(Deserialize)]
#[serde(from = "Mode")]
enum InputState {
    Normal(Navigation),
    Select(Navigation),
    Insert(InsertState),
    Command { palette: bool, from_select: bool },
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
            Mode::Command => Self::Command { palette: false, from_select: false },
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
    revisions: Option<Revisions>,
    #[serde(skip)]
    history_bytes: usize,
    spans: Spans,
    text: Arc<String>,
    head: usize,
    dirty: bool,
}

/// Input and navigation belong to the tab even when its workspace disconnects.
#[derive(Default, Serialize, Deserialize)]
struct Interaction {
    #[serde(skip)]
    mouse_anchor: Option<(usize, bool)>, // byte offset, dragged
    #[serde(rename = "mode")]
    input: InputState,
    #[cfg(feature = "ime")]
    #[serde(skip)]
    japanese: Option<JapaneseInput>,
    #[cfg(feature = "ime")]
    #[serde(skip)]
    previous_commit: Option<PreviousCommit>,
    #[serde(skip)]
    completion: Option<Completion>,
    #[serde(skip)]
    search_regex: Option<(String, Regex)>,
    #[serde(skip)]
    last_search: String,
}

impl Interaction {
    // An edit after a checkpoint must not extend the undo group we just shared.
    fn finish_group(&mut self) {
        if let InputState::Insert(state @ InsertState::Grouped) = &mut self.input {
            *state = InsertState::Fresh;
        }
    }

    fn transition(&mut self, next: InputState) {
        #[cfg(feature = "ime")]
        if next.mode() != Mode::Insert {
            self.japanese = None;
        }
        self.input = next;
    }
}

/// Only the binding and scratch number survive session restore. The active
/// workspace supplies the checkout root and live image access again.
#[derive(Default, Serialize, Deserialize)]
struct WorkspaceContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote: Option<remote::Binding>,
    #[serde(default)]
    scratch_number: usize,
    #[serde(skip)]
    image_reader: Option<ImageReader>,
    #[serde(skip)]
    root: Option<PathBuf>,
    #[serde(skip)]
    pasted_image: Option<PastedImage>,
    #[serde(skip)]
    pending_image: Option<Box<Paste>>,
    #[serde(skip)]
    image_label: Option<Box<Label>>,
    #[serde(skip)]
    unlinked_image: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Editor {
    #[serde(flatten)]
    pub buffer: Buffer,
    #[serde(skip)]
    journal: Option<Journal>,
    #[serde(flatten)]
    interaction: Interaction,
    #[serde(flatten)]
    context: WorkspaceContext,
    #[serde(skip)]
    pub rows: usize,
    pub path: PathBuf,
    #[serde(skip)]
    pub ghosttext_connected: bool,
    #[serde(default, skip_serializing)]
    pub ghosttext_source: Option<GhostTextSource>,
    #[serde(skip)]
    pub disk_conflict: bool,
    pub cmd: String,
    #[serde(skip)]
    pub prompt_cursor: Option<usize>, // None follows the end, including path completions.
    pub msg: String,
    pub top: usize,
    #[serde(skip)]
    pub reading: bool,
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
        self.interaction.input.mode()
    }
    pub fn set_mode(&mut self, mode: Mode) {
        let mut input = InputState::from(mode);
        if let InputState::Command { from_select, .. } = &mut input {
            *from_select = self.mode() == Mode::Select;
        }
        self.set_input(input);
    }
    fn set_input(&mut self, input: InputState) {
        self.finish_image_label(false);
        self.interaction.transition(input);
    }
    pub(crate) fn navigation(&mut self) -> Option<&mut Navigation> {
        match &mut self.interaction.input {
            InputState::Normal(n) | InputState::Select(n) => Some(n),
            _ => None,
        }
    }
    pub fn pending(&self) -> Pending {
        match self.interaction.input {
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
        let prefix = match &self.interaction.input {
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
            && !self.interaction.last_search.is_empty()
            && !self.has_japanese_preedit())
        .then_some(self.interaction.last_search.as_str())
    }
    pub fn conversion_rows(&self, rows: usize) -> Vec<MenuRow> {
        #[cfg(not(feature = "ime"))]
        let _ = rows;
        #[cfg(feature = "ime")]
        if let Some(ime) = &self.interaction.japanese
            && ime.active_clause().is_some()
        {
            let mut lines = Vec::new();
            if (ime.registering() || self.mode() == Mode::Insert) && !self.msg.is_empty() {
                lines.push(MenuRow::Notice(self.msg.clone()));
            }
            let candidates = ime.menu_rows(rows);
            if let Some(draft) = ime.registration_draft() {
                lines.push(MenuRow::Registration {
                    reading: draft.reading.to_owned(),
                    text: draft.text.to_owned(),
                    preedit: draft.preedit.unwrap_or_default().into_owned(),
                });
                if candidates.is_empty() {
                    lines.push(MenuRow::RegistrationHelp);
                }
            }
            lines.extend(candidates.into_iter().map(|row| MenuRow::Candidate {
                text: row.text,
                selected: row.selected,
                digit: row.digit,
            }));
            return lines;
        }
        Vec::new()
    }
    pub fn completing_command(&self) -> bool {
        self.interaction
            .completion
            .as_ref()
            .is_some_and(|menu| menu.start == 0)
            && self.japanese_active_clause().is_none()
    }
    pub fn menu_rows(&mut self, rows: usize) -> Vec<MenuRow> {
        if self.japanese_active_clause().is_some() {
            return self.conversion_rows(rows);
        }
        let limit = rows.min(8);
        let prompt = match self.pending() {
            Pending::Match(MatchKey::Find(_, _)) => MenuRow::FindCharacter,
            Pending::Replace => MenuRow::ReplaceCharacter,
            _ => {
                return self
                    .candidates(limit)
                    .map(|(name, selected)| MenuRow::Completion { name: name.to_owned(), selected })
                    .collect();
            }
        };
        once(prompt).take(rows).collect()
    }
    pub fn cursor_status(&self, head: &Cell<'_>, cells: &Layout<'_>) -> CursorStatus {
        let row = head.line + 1;
        CursorStatus {
            selections: self.buffer.spans.ranges.len().max(1),
            row,
            column: head.grapheme + 1,
            percent: row * 100 / (cells.last_line() + 1),
        }
    }
    #[cfg(test)]
    fn key(&mut self, k: K) -> bool {
        self.key_with_register(k, &mut Vec::new())
    }
    pub fn key_with_register(&mut self, k: K, register: &mut Vec<String>) -> bool {
        self.msg.clear();
        let mode = match &mut self.interaction.input {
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
        if matches!(self.interaction.input, InputState::Picker(_)) {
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
        self.interaction.completion = None;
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
