use std::{ffi::OsString, io::Result, mem::take, num::NonZeroUsize};

use helix_core::line_ending::auto_detect_line_ending;
use io::Error;
#[cfg(feature = "ime")]
use session::user_dictionary_path;
use session::{LastTab, absolute};

use super::{action::Action, session::Session, *};

macro_rules! commands {
    ($ty:ident { $($(#[$attr:meta])* $variant:ident: $name:literal $(| $alias:literal)*),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum $ty { $($(#[$attr])* $variant),+ }
        impl $ty {
            pub fn lookup(name: &str) -> Option<Self> {
                Some(match name { $($(#[$attr])* $name $(| $alias)* => Self::$variant,)+ _ => return None })
            }
            pub const NAMES: &'static [&'static str] = &[$($(#[$attr])* $name, $($alias,)* )+];
        }
    };
}
commands!(Builtin {
    Ask: "ask",
    Review: "review",
    CompareOwner: "compare-owner",
    Accept: "accept",
    Commit: "commit",
    Decline: "decline",
    Cancel: "cancel",
    Open: "open",
    OpenUri: "open-uri",
    OpenProject: "open-folder",
    Line: "goto",
    Theme: "theme",
    Version: "show-version",
    New: "new",
    NewInProject: "new-in-project",
    NewFile: "new-file",
    RenameFile: "rename-file",
    MoveFile: "move-file",
    #[cfg(feature = "ime")]
    UserDictionary: "open-ime-dictionary",
    Only: "only",
    QuitAll: "qa" | "qa!",
    Format: "format" | "fmt",
    FormatAll: "format-with-tables",
    CollapseTables: "collapse-tables",
    FormatTable: "format-table",
    CollapseTable: "collapse-table",
    AddColumnRight: "add-column-right",
    ToggleTask: "toggle-task",
    Write: "w",
    WriteQuit: "wq",
    Quit: "q",
    ForceQuit: "q!"
});
commands!(WorkspaceCommand {
    NextBuffer: "goto-next-buffer",
    PreviousBuffer: "goto-previous-buffer",
    Vsplit: "vsplit",
    Hsplit: "hsplit",
    GrowPane: "grow-pane",
    ShrinkPane: "shrink-pane",
    EqualizePanes: "equalize-panes",
    Buffers: "buffer-picker",
    Workspaces: "workspace-picker" | "switch-workspace",
    ShowNetwork: "show-network",
    LoginNetwork: "login-network",
    LogoutNetwork: "logout-network",
    CloseFolder: "close-folder",
    GlobalSearch: "global-search",
    OpenLink: "open-link",
});
commands!(SpaceCommand {
    Files: "file-picker",
    CwdFiles: "file-picker-in-current-directory",
    Headings: "symbol-picker",
    Reload: "reload",
    Copy: "yank-to-clipboard",
    PasteMarkdown: "paste-as-markdown",
    ReplaceClipboard: "replace-selections-with-clipboard",
});
commands!(LinkCommand { Link: "copy-link", Permalink: "copy-permalink" });
commands!(CopyCommand {
    CopyPath: "copy-file-path",
    CopyRelative: "copy-relative-path",
    CopyLink: "copy-link-address",
    CopyImagePath: "copy-image-path",
    CopyCode: "copy-code-block",
});

impl CopyCommand {
    pub fn text(self, ed: &Editor) -> std::result::Result<String, &'static str> {
        use CopyCommand::*;
        match self {
            CopyPath | CopyRelative if ed.path.parent().is_none() => Err("No file for this tab"),
            CopyPath => Ok(ed.path.display().to_string()),
            CopyRelative => ed
                .project_relative_path()
                .map(|path| path.display().to_string())
                .ok_or("File outside project"),
            CopyCode => ed.code_at_cursor().ok_or("No code block at cursor"),
            CopyLink | CopyImagePath => ed
                .link_at(ed.buffer.head())
                .filter(|(_, image)| *image == (self == CopyImagePath))
                .map(|(address, _)| address)
                .ok_or("No matching link or image at cursor"),
        }
    }
}

pub enum ClipboardRequest {
    Write(String),
    WriteText(String),
    ReadText,
    ReadMarkdown,
}

commands!(TabCommand {
    MoveTab: "move-tab",
    SelectTab: "select-tab",
    ReopenClosedTab: "reopen-closed-tab",
    CloseOthers: "close-other-tabs",
    CloseAll: "close-all-tabs",
});

commands!(GuiCommand {
    RevealFile: "reveal-in-file-manager",
    CopyImage: "copy-image",
    OpenPreview: "open-preview",
    TogglePreview: "toggle-preview",
    Browser: "focus-browser-field",
    SubmitBrowser: "submit-browser-field",
    ToggleFiles: "toggle-file-browser",
    SortFiles: "cycle-file-sort",
    FilePreview: "toggle-file-preview",
    FilterFiles: "filter-files",
    OpenFolder: "open-files-folder",
    ToggleOutline: "toggle-outline",
    ToggleHistory: "toggle-history",
    Chat: "ed" | "chat",
    NewChat: "new-chat",
    ListChats: "list-chats",
    FindChat: "search-chat",
    FindChats: "search-all-chats",
    SendChat: "send-chat",
    StopChat: "stop-chat",
    CopyChat: "copy-chat",
    CopyMessage: "copy-chat-message",
    ReadChat: "read-chat",
    ToggleTerminal: "toggle-terminal",
    Quote: "quote",
    Lint: "lint",
    LintProject: "lint-project",
    StopLint: "stop-lint",
    ToggleReview: "toggle-review",
    CancelReview: "cancel-review",
    ToggleSuggestions: "toggle-suggestions",
    ToggleInputOrigins: "toggle-input-origins",
    ToggleImeDecisions: "toggle-ime-decisions",
    NextReview: "goto-next-finding",
    PreviousReview: "goto-previous-finding",
    AcceptReview: "accept-finding",
    DeclineReview: "decline-finding",
    ToggleFont: "toggle-font",
    ToggleLigatures: "toggle-ligatures",
    ZoomIn: "zoom-in",
    ZoomOut: "zoom-out",
    ZoomReset: "zoom-reset",
    ClipboardPaste: "paste-from-clipboard",
});

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PrefixCommand {
    Builtin(Builtin),
    Workspace(WorkspaceCommand),
    TabNumber(u8),
    Tab(TabCommand),
    Editor(SpaceCommand),
    Gui(GuiCommand),
    WindowMenu,
}

impl PrefixCommand {
    const PRIMARY: KeyModifiers =
        if cfg!(target_os = "macos") { KeyModifiers::SUPER } else { KeyModifiers::CONTROL };
    const SHORTCUTS: &'static [(K, KeyModifiers, Self)] = {
        use KeyModifiers as M;
        &[
            (K::Char('e'), M::CONTROL.union(M::SHIFT), Self::Gui(GuiCommand::Chat)),
            (K::Char('b'), M::CONTROL.union(M::SHIFT), Self::Gui(GuiCommand::ToggleFiles)),
            (K::Char('o'), M::CONTROL.union(M::SHIFT), Self::Gui(GuiCommand::ToggleOutline)),
            (K::Char('h'), M::CONTROL.union(M::SHIFT), Self::Gui(GuiCommand::ToggleHistory)),
            (K::F(12), M::NONE, Self::Gui(GuiCommand::ToggleTerminal)),
            (K::Char('t'), Self::PRIMARY, Self::Builtin(Builtin::New)),
            (K::Char('t'), Self::PRIMARY.union(M::SHIFT), Self::Tab(TabCommand::ReopenClosedTab)),
            (K::Char('n'), M::ALT, Self::Gui(GuiCommand::NextReview)),
            (K::Char('p'), M::ALT, Self::Gui(GuiCommand::PreviousReview)),
            (K::Char('a'), M::ALT, Self::Gui(GuiCommand::AcceptReview)),
            (K::Char('d'), M::ALT, Self::Gui(GuiCommand::DeclineReview)),
            (K::Enter, M::CONTROL, Self::Gui(GuiCommand::SubmitBrowser)),
            (K::Char('+'), M::CONTROL, Self::Gui(GuiCommand::ZoomIn)),
            (K::Char('='), M::CONTROL, Self::Gui(GuiCommand::ZoomIn)),
            (K::Char('-'), M::CONTROL, Self::Gui(GuiCommand::ZoomOut)),
            (K::Char('0'), M::CONTROL, Self::Gui(GuiCommand::ZoomReset)),
            (K::Char('v'), M::CONTROL.union(M::SHIFT), Self::Gui(GuiCommand::ClipboardPaste)),
            (K::Tab, M::CONTROL, Self::Workspace(WorkspaceCommand::NextBuffer)),
            (K::Tab, M::CONTROL.union(M::SHIFT), Self::Workspace(WorkspaceCommand::PreviousBuffer)),
        ]
    };

    pub fn shortcut(key: K, mods: KeyModifiers) -> Option<Self> {
        if key == K::BackTab {
            return Self::shortcut(K::Tab, mods | KeyModifiers::SHIFT);
        }
        if mods == Self::PRIMARY
            && let K::Char(digit @ '1'..='9') = key
        {
            return Some(Self::TabNumber(digit as u8 - b'0'));
        }
        Self::SHORTCUTS
            .iter()
            .find(|b| b.0 == key && b.1 == mods)
            .map(|b| b.2)
    }

    fn bindings(prefix: Pending) -> &'static [(char, Self, &'static str)] {
        match prefix {
            Pending::Space => &[
                ('b', Self::Workspace(WorkspaceCommand::Buffers), "Buffers"),
                ('W', Self::Workspace(WorkspaceCommand::Workspaces), "Workspaces"),
                ('/', Self::Workspace(WorkspaceCommand::GlobalSearch), "Search project text"),
                ('o', Self::Workspace(WorkspaceCommand::OpenLink), "Open link"),
                ('f', Self::Editor(SpaceCommand::Files), "Project files"),
                ('F', Self::Editor(SpaceCommand::CwdFiles), "Files in current directory"),
                ('s', Self::Editor(SpaceCommand::Headings), "Table of contents"),
                ('l', Self::Editor(SpaceCommand::Reload), "Reload"),
                ('m', Self::Builtin(Builtin::Format), "Format"),
                ('n', Self::Builtin(Builtin::New), "New draft in Scratch"),
                ('N', Self::Builtin(Builtin::NewInProject), "New draft in project or Scratch"),
                ('q', Self::Builtin(Builtin::ForceQuit), "Discard tab"),
                ('w', Self::WindowMenu, "Window commands"),
                ('y', Self::Editor(SpaceCommand::Copy), "Copy selections"),
                ('p', Self::Editor(SpaceCommand::PasteMarkdown), "Paste as Markdown"),
                ('R', Self::Editor(SpaceCommand::ReplaceClipboard), "Replace from clipboard"),
                ('v', Self::Gui(GuiCommand::TogglePreview), "Preview"),
                ('r', Self::Gui(GuiCommand::Quote), "Quote in Ed"),
                ('d', Self::Gui(GuiCommand::ToggleReview), "Toggle review"),
            ],
            Pending::Window => &[
                ('v', Self::Workspace(WorkspaceCommand::Vsplit), "Split right"),
                ('s', Self::Workspace(WorkspaceCommand::Hsplit), "Split below"),
                ('o', Self::Builtin(Builtin::Only), "Keep current pane"),
                ('+', Self::Workspace(WorkspaceCommand::GrowPane), "Grow current pane"),
                ('-', Self::Workspace(WorkspaceCommand::ShrinkPane), "Shrink current pane"),
                ('=', Self::Workspace(WorkspaceCommand::EqualizePanes), "Equalize panes"),
            ],
            Pending::Goto => &[
                ('n', Self::Workspace(WorkspaceCommand::NextBuffer), "Next tab"),
                ('p', Self::Workspace(WorkspaceCommand::PreviousBuffer), "Previous tab"),
            ],
            _ => &[],
        }
    }
    pub fn bound(prefix: Pending, key: K) -> Option<Self> {
        let K::Char(key) = key else { return None };
        Self::bindings(prefix).iter().find(|b| b.0 == key).map(|b| b.1)
    }
    pub(super) fn hints(prefix: Pending) -> impl Iterator<Item = KeyHint> {
        Self::bindings(prefix)
            .iter()
            .map(|&(key, command, description)| KeyHint {
                keys: vec![key.to_string()],
                description,
                submenu: command == Self::WindowMenu,
                command: Some(command),
            })
    }
}

impl Builtin {
    pub fn file_command_name(self) -> Option<&'static str> {
        match self {
            Self::NewFile => Some("new-file"),
            Self::RenameFile => Some("rename-file"),
            Self::MoveFile => Some("move-file"),
            _ => None,
        }
    }

    pub fn parse(input: &str) -> Option<(Self, &str)> {
        let (name, arg) = input.trim().split_once(' ').unwrap_or((input.trim(), ""));
        if arg.is_empty() && !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
            return Some((Self::Line, name));
        }
        let command = Self::lookup(name)?;
        (arg.is_empty()
            || (command == Self::Accept && arg.trim() == "all")
            || command.file_command_name().is_some()
            || matches!(
                command,
                Self::Open
                    | Self::Ask
                    | Self::Review
                    | Self::OpenUri
                    | Self::OpenProject
                    | Self::Write
                    | Self::WriteQuit
                    | Self::Line
                    | Self::Theme
            ))
        .then_some((command, arg.trim()))
    }
}

#[derive(Default)]
pub struct CommandBindings {
    pub keys: Vec<String>,
    pub condition: Option<&'static str>,
}

pub fn command_bindings(
    name: &str,
    supports_shortcut: impl Fn(PrefixCommand) -> bool,
) -> CommandBindings {
    if let Some(action) = Action::parse(name) {
        return CommandBindings {
            keys: action.bindings().iter().map(ToString::to_string).collect(),
            condition: None,
        };
    }
    let command = Builtin::lookup(name)
        .map(PrefixCommand::Builtin)
        .or_else(|| WorkspaceCommand::lookup(name).map(PrefixCommand::Workspace))
        .or_else(|| TabCommand::lookup(name).map(PrefixCommand::Tab))
        .or_else(|| SpaceCommand::lookup(name).map(PrefixCommand::Editor))
        .or_else(|| GuiCommand::lookup(name).map(PrefixCommand::Gui));
    let Some(command) = command else {
        return CommandBindings::default();
    };
    let mut keys = Vec::new();
    for (prefix, label) in
        [(Pending::Space, "Space "), (Pending::Window, "Ctrl-w "), (Pending::Goto, "g")]
    {
        for &(key, bound, _) in PrefixCommand::bindings(prefix) {
            if bound == command {
                keys.push(format!("{label}{key}"));
                if prefix == Pending::Window {
                    keys.push(format!("Space w {key}"));
                }
            }
        }
    }
    for &(key, mods, bound) in PrefixCommand::SHORTCUTS {
        if bound != command || !supports_shortcut(bound) {
            continue;
        }
        let mut label = String::new();
        for (modifier, text) in [
            (KeyModifiers::SUPER, "Cmd-"),
            (KeyModifiers::CONTROL, "Ctrl-"),
            (KeyModifiers::ALT, "Alt-"),
            (KeyModifiers::SHIFT, "Shift-"),
        ] {
            if mods.contains(modifier) {
                label.push_str(text);
            }
        }
        keys.push(format!("{label}{key}"));
    }
    let condition = if command == PrefixCommand::Builtin(Builtin::ToggleTask) {
        keys.push("Enter".into());
        Some("inside task marker")
    } else {
        None
    };
    CommandBindings { keys, condition }
}

pub(super) fn names() -> impl Iterator<Item = &'static str> {
    Action::names().chain(
        WorkspaceCommand::NAMES
            .iter()
            .chain(TabCommand::NAMES)
            .chain(LinkCommand::NAMES)
            .chain(CopyCommand::NAMES)
            .chain(SpaceCommand::NAMES)
            .chain(Builtin::NAMES)
            .copied(),
    )
}

impl Session {
    /// After workspace and platform shortcuts, leave only ordinary editing keys
    /// to the caller so it can navigate a compact Markdown view or the source.
    pub fn editor_key(
        &mut self,
        key: K,
        mods: KeyModifiers,
        register: &mut Vec<String>,
        mut clipboard: impl FnMut(ClipboardRequest) -> Result<String>,
    ) -> Option<Outcome> {
        let remote = matches!(self.workspace_id(), session::WorkspaceId::Remote { .. });
        let ed = self.active();
        if !mods.is_empty() {
            if !ed.modified_key(key, mods)
                && let K::Char(c) = key
            {
                if mods == KeyModifiers::CONTROL {
                    ed.control(c);
                } else if mods.difference(KeyModifiers::SHIFT) == KeyModifiers::ALT {
                    ed.alt(if mods.contains(KeyModifiers::SHIFT) && c == 'k' { 'K' } else { c });
                }
            }
            return Some(Outcome::Done);
        }
        if let K::Char(c @ ('y' | 'Y')) = key
            && ed.search_results_focused()
            && !ed.has_japanese_preedit()
        {
            let result = self
                .search_link(c == 'Y')
                .and_then(|text| clipboard(ClipboardRequest::WriteText(text)));
            self.active().msg =
                result.map_or_else(|e| e.to_string(), |_| "Copied to clipboard".into());
            return Some(Outcome::Done);
        }
        if key == K::Enter && ed.mode() == Mode::Command {
            return Some(self.submit_command(register, clipboard));
        }
        let bound = PrefixCommand::bound(ed.pending(), key);
        if remote
            && (bound == Some(PrefixCommand::Editor(SpaceCommand::Reload))
                || (ed.pending() == Pending::Reload && key == K::Char('y')))
        {
            let confirmed = ed.pending() == Pending::Reload;
            ed.finish_command();
            self.reload_project_file(confirmed);
            return Some(Outcome::Done);
        }
        if bound == Some(PrefixCommand::Editor(SpaceCommand::Files)) && remote {
            ed.finish_command();
            if let Err(err) = self.browse_remote(self.workspace_id().clone()) {
                self.active().msg = err.to_string();
            }
            return Some(Outcome::Done);
        }
        if let Some(PrefixCommand::Builtin(
            cmd @ (Builtin::New | Builtin::NewInProject | Builtin::ForceQuit),
        )) = bound
        {
            return Some(self.builtin(cmd, ""));
        }
        ed.space_key(key, clipboard).then_some(match bound {
            Some(PrefixCommand::Gui(cmd)) => Outcome::Gui(cmd),
            _ => Outcome::Done,
        })
    }

    pub fn new_scratch(&mut self) {
        if !matches!(self.workspace_id(), session::WorkspaceId::Remote { .. }) {
            self.prepare_scratch();
        }
        self.add(None).unwrap();
        self.bind_remote_draft();
        self.active().set_mode(Mode::Insert);
    }

    /// The front end owns checkpointing and closing the window, not command parsing.
    pub fn builtin(&mut self, command: Builtin, arg: &str) -> Outcome {
        self.active().finish_command();
        if let Some(result) = self.document_command(command, arg) {
            if let Err(err) = result {
                self.active().msg = err.to_string();
            }
            return Outcome::Done;
        }
        match command {
            Builtin::New => self.new_in_scratch(),
            Builtin::NewInProject => self.new_scratch(),
            Builtin::CompareOwner => {
                if let Err(err) = self.compare_owner() {
                    self.active().msg = err.to_string();
                }
            }
            Builtin::NewFile | Builtin::RenameFile | Builtin::MoveFile => {
                if arg.is_empty() {
                    self.prompt_file_command(command, "");
                } else if let Err(err) = self.file_command(command, arg) {
                    self.active().msg = err.to_string();
                }
            }
            #[cfg(feature = "ime")]
            Builtin::UserDictionary => {
                if let Err(err) =
                    user_dictionary_path().and_then(|path| self.open_user_dictionary(path))
                {
                    self.active().msg = err.to_string();
                }
            }
            Builtin::Theme => {
                use crate::theme::Appearance::*;
                self.appearance = match arg {
                    "dark" => Dark,
                    "light" => Light,
                    "system" => System,
                    _ => {
                        self.active().msg = "Use :theme dark, :theme light or :theme system".into();
                        return Outcome::Done;
                    }
                };
            }
            Builtin::OpenUri => match arg.parse().and_then(|uri| self.open_uri(uri)) {
                Ok(outcome) => return outcome,
                Err(err) => self.active().msg = err.to_string(),
            },
            Builtin::Open if !arg.is_empty() => {
                let path = self.active().command_path(arg);
                if let Err(err) = self.add(Some(path)) {
                    self.active().msg = err.to_string();
                }
            }
            Builtin::OpenProject if arg.is_empty() => self.prompt_open_folder(),
            Builtin::OpenProject => {
                let path = self.active().command_path(arg);
                if let Err(err) = self.open_folder(&path) {
                    self.active().msg = err.to_string();
                }
            }
            Builtin::Only => self.panes = Panes::Single(self.panes.active()),
            Builtin::QuitAll => return Outcome::QuitAll,
            Builtin::Quit | Builtin::ForceQuit if self.tabs.is_empty() => {
                return Outcome::CloseFolder;
            }
            _ if self.tabs.is_empty() => self.active().msg = "No document open".into(),
            Builtin::Write | Builtin::WriteQuit => {
                let result =
                    if arg.is_empty() { self.active().save_file(arg) } else { self.save_as(arg) };
                #[cfg(feature = "ime")]
                if result.is_ok()
                    && let Some(input) = &mut self.ime
                {
                    let editor = &self.tabs[self.panes.active()];
                    if input.dictionary.as_ref() == Some(&editor.path) {
                        let _ = input.replace_dictionary(editor.buffer.text());
                    }
                }
                return self.active().write_outcome(command, result);
            }
            _ => return self.active().buffer_builtin(command, arg),
        }
        Outcome::Done
    }
    pub fn submit_command(
        &mut self,
        register: &mut Vec<String>,
        mut clipboard: impl FnMut(ClipboardRequest) -> Result<String>,
    ) -> Outcome {
        let empty = self.tabs.is_empty();
        let remote = matches!(self.workspace_id(), session::WorkspaceId::Remote { .. });
        let e = self.active();
        let input = take(&mut e.cmd);
        let name = input.trim();
        let (verb, arg) = name.split_once(' ').unwrap_or((name, ""));
        let from_select =
            matches!(e.interaction.input, InputState::Command { from_select: true, .. });
        e.finish_command();
        if empty
            && Builtin::parse(name).is_none()
            && WorkspaceCommand::lookup(name).is_none()
            && WorkspaceCommand::lookup(verb) != Some(WorkspaceCommand::GlobalSearch)
            && !matches!(
                SpaceCommand::lookup(name),
                Some(SpaceCommand::Files | SpaceCommand::CwdFiles)
            )
            && TabCommand::lookup(name) != Some(TabCommand::ReopenClosedTab)
        {
            e.msg = "No document open".into();
        } else if let Some(action) = Action::parse(name) {
            e.run_action(action, register);
        } else if WorkspaceCommand::lookup(verb) == Some(WorkspaceCommand::GlobalSearch) {
            self.search_project(arg.trim());
        } else if let Some(command) = WorkspaceCommand::lookup(name) {
            return self.run_workspace(command);
        } else if let Some(command) = SpaceCommand::lookup(name) {
            if command == SpaceCommand::Reload && remote {
                self.reload_project_file(false);
            } else if command == SpaceCommand::Files && remote {
                if let Err(err) = self.browse_remote(self.workspace_id().clone()) {
                    self.active().msg = err.to_string();
                }
            } else {
                e.run_space(command, clipboard);
            }
        } else if let Some(result) = LinkCommand::lookup(name)
            .map(|cmd| {
                // A one-character Select range and a Normal block cursor look alike after `:`.
                if from_select {
                    self.active().set_mode(Mode::Select);
                }
                self.copy_link(self.panes.active(), true, cmd == LinkCommand::Permalink)
            })
            .or_else(|| {
                CopyCommand::lookup(name).map(|cmd| match (cmd, self.explorer_active_path()) {
                    (CopyCommand::CopyRelative, Some(path)) => Ok(path.to_owned()),
                    (CopyCommand::CopyPath, Some(path)) => self
                        .owner_path_label(path)
                        .ok_or_else(|| Error::other("Project path unavailable")),
                    _ => cmd.text(self.active()).map_err(Error::other),
                })
            })
        {
            self.active().msg = match result {
                Err(msg) => msg.to_string(),
                Ok(text) => match clipboard(ClipboardRequest::WriteText(text)) {
                    Ok(_) => "Copied to clipboard".into(),
                    Err(e) => format!("Clipboard error: {e}"),
                },
            };
        } else if let Some((command, arg)) = Builtin::parse(name) {
            return self.builtin(command, arg);
        } else if let Some(command) = TabCommand::lookup(verb) {
            if matches!(command, TabCommand::MoveTab | TabCommand::SelectTab) {
                let count = self.tabs.len();
                if let Ok(n) = arg.trim().parse::<usize>()
                    && (1..=count).contains(&n)
                {
                    return Outcome::Tab(command, n - 1);
                }
                self.active().msg = format!("Use :{verb} N (1 to {count})");
            } else if arg.is_empty() {
                return Outcome::Tab(command, self.panes.active());
            } else {
                self.active().msg = format!("Use :{verb}");
            }
        } else {
            self.active().msg = "Unknown command".into();
        }
        Outcome::Done
    }
    pub fn run_workspace(&mut self, command: WorkspaceCommand) -> Outcome {
        use WorkspaceCommand::*;
        match command {
            ShowNetwork => return Outcome::ShowNetwork,
            LoginNetwork => return Outcome::LoginNetwork,
            LogoutNetwork => return Outcome::LogoutNetwork,
            _ if self.tabs.is_empty()
                && !matches!(command, Workspaces | CloseFolder | GlobalSearch) =>
            {
                return Outcome::Done;
            }
            NextBuffer | PreviousBuffer => {
                let count = self.active().navigation().map_or(1, |nav| take(nav).count.max(1));
                return Outcome::CycleTab { forward: command == NextBuffer, count };
            }
            Hsplit | Vsplit => {
                let axis = if command == Hsplit { Axis::Horizontal } else { Axis::Vertical };
                self.panes.split_to(self.panes.active(), axis);
            }
            GrowPane => self.panes.resize_focused(0.05),
            ShrinkPane => self.panes.resize_focused(-0.05),
            EqualizePanes => self.panes.resize(0.5),
            Buffers => self.start_buffer_picker(),
            Workspaces => self.start_workspace_picker(),
            CloseFolder => return Outcome::CloseFolder,
            GlobalSearch => self.search_project(""),
            OpenLink => match self.open_link() {
                Ok(outcome) => return outcome,
                Err(err) => self.active().msg = err.to_string(),
            },
        }
        Outcome::Done
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Gui(GuiCommand),
    Tab(TabCommand, usize),
    CycleTab { forward: bool, count: usize },
    OpenExternal(OsString),
    OpenChat(i64, Option<usize>),
    ShowNetwork,
    LoginNetwork,
    LogoutNetwork,
    Done,
    Close(LastTab),
    CloseFolder,
    QuitAll,
}

impl Editor {
    pub fn finish_command(&mut self) {
        self.cmd.clear();
        self.interaction.completion = None;
        self.prompt_cursor = None;
        self.msg.clear();
        self.set_mode(Mode::Normal);
    }
    pub(super) fn buffer_builtin(&mut self, command: Builtin, arg: &str) -> Outcome {
        use Builtin::*;
        match command {
            Format | FormatAll => self.format_buffer(command == FormatAll),
            Line => match arg.parse::<NonZeroUsize>() {
                Ok(n) => self.navigation_action(Action::GotoLine, &mut Vec::new(), n.get(), false),
                Err(_) => self.msg = "Use :goto N (starting at 1)".into(),
            },
            CollapseTables => self.collapse_tables(),
            FormatTable | CollapseTable => {
                self.format_table_at(self.buffer.head(), command == CollapseTable);
            }
            AddColumnRight => self.add_column_right(self.buffer.head()),
            ToggleTask => self.toggle_tasks(false),
            Version => self.msg = concat!("Untitled ", env!("CARGO_PKG_VERSION")).into(),
            Open if arg.is_empty() => self.msg = "Use :open PATH".into(),
            Open => {
                let path = self.command_path(arg);
                if let Err(err) = absolute(&path).and_then(|path| self.switch_to(&path)) {
                    self.msg = err.to_string();
                }
            }
            ForceQuit => return Outcome::Close(LastTab::NewScratch),
            Quit if !self.buffer.dirty => return Outcome::Close(LastTab::Exit),
            Quit => self.msg = "Unsaved changes (:w or :q!)".into(),
            Write | WriteQuit => {
                let result = self.save_file(arg);
                return self.write_outcome(command, result);
            }
            #[cfg(feature = "ime")]
            UserDictionary => self.msg = "Command requires a workspace".into(),
            Ask | Review | CompareOwner | Accept | Commit | Decline | Cancel | New
            | NewInProject | QuitAll | Only | Theme | OpenProject | OpenUri | NewFile
            | RenameFile | MoveFile => {
                self.msg = "Command requires a workspace".into();
            }
        }
        Outcome::Done
    }
    fn write_outcome(&mut self, command: Builtin, result: Result<()>) -> Outcome {
        match result {
            Ok(()) => {
                self.msg = "Written".into();
                if command == Builtin::WriteQuit {
                    return Outcome::Close(LastTab::Exit);
                }
            }
            Err(err) => self.msg = err.to_string(),
        }
        Outcome::Done
    }
    pub(super) fn run_space(
        &mut self,
        command: SpaceCommand,
        mut clipboard: impl FnMut(ClipboardRequest) -> Result<String>,
    ) {
        use SpaceCommand::*;
        match command {
            Files | CwdFiles => {
                if let Err(err) = self.start_picker(command == CwdFiles) {
                    self.msg = err.to_string();
                }
            }
            Headings => self.start_toc(),
            Reload if self.path.as_os_str().is_empty() => {
                self.msg = format!("{}: no file to reload", self.title());
            }
            Reload if self.buffer.dirty => self.navigation().unwrap().pending = Pending::Reload,
            Reload => {
                self.reload_from_disk();
            }
            ReplaceClipboard => self.replace_clipboard(clipboard(ClipboardRequest::ReadText)),
            PasteMarkdown => self.paste_markdown(clipboard(ClipboardRequest::ReadMarkdown)),
            Copy => self.copy_selections(|text| clipboard(ClipboardRequest::Write(text)).map(drop)),
        }
    }

    pub fn paste_markdown(&mut self, value: Result<String>) {
        match value {
            Ok(text) if text.is_empty() => self.msg = "Clipboard is empty".into(),
            Ok(text) => self.clipboard_paste(text),
            Err(e) => self.msg = format!("Clipboard: {e}"),
        }
    }

    pub fn copy_selections(&mut self, copy: impl FnOnce(String) -> Result<()>) {
        let doc = self.buffer.document();
        let separator = auto_detect_line_ending(&doc).map_or("\n", |e| e.as_str());
        let sel = self.buffer.selection(&doc);
        let text = sel.fragments(doc.slice(..)).collect::<Vec<_>>().join(separator);
        self.msg = match copy(text) {
            Ok(()) => format!("Sent {} selection(s) to clipboard", sel.len()),
            Err(e) => format!("Clipboard error: {e}"),
        };
    }
}
