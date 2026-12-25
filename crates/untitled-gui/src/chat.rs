use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fmt::Write as _,
    io,
    mem::take,
    ops::Range,
    time::{Duration, SystemTime},
};

use jiff::{Timestamp, ZonedDateTime};
use rune::{
    Cx, El, GrowthSpec, ScrollSpec, Span, TextHighlight, TextStyle, Tx, col, color::Color, el,
    icon, row, text,
};
use rune_kit::{IconButton, IconButtonVariant, Kit, MissingImage, ScrollBar, SidebarHeader, shell};
use untitled_app::{
    editor::{
        Editor, Mode, Pending as EditorPending,
        action::Action,
        session::{Session, WorkspaceId},
    },
    theme::{Theme, highlight_scopes},
    uri::Uri,
};
use untitled_assistant::definitions::Definitions;
use untitled_layout::RowIndex;
use untitled_markdown::{Section, reply_sections};
use untitled_store::chat::{
    Branch, Decision, Message, Role, SearchHit, SkillUse, Store, Thread, ThreadSummary, path,
};

use crate::{
    GuiCommand, K, Mods, Workspace,
    ed::{Conversation, Conversations},
    icons::{CLOCK, CLOSE, COPY, SEARCH},
    markdown::MarkdownView,
    sidebar::FilePreview,
    view::{Metrics, caret_color, preedit_run, wheel_steps},
};

pub(crate) mod agents;
mod btw;
mod completion;
pub(crate) mod file;
pub(crate) mod git;
mod handoff;
mod history;
mod owner;
mod project;
mod skills;
mod usage;
use std::{io::Error, mem::replace, sync::Arc};

use agents::{running, spinner};
use btw::button;
use completion::{COMMANDS, Completion, MANAGEMENT};
use git::Commit;
use handoff::{Link, Pending};
use history::{History, tree};
use rune::text::measure_byte_x_with;
use rune_kit::markdown;
use skills::{links, reference_links};
use untitled_assistant::ed;
use untitled_host::open_external;
use untitled_store::chat::link_title;
use usage::Meter;

use crate::Panel;

#[derive(Default)]
pub struct Chat(Option<Sidebar>);

fn local_command(input: &str) -> Option<(&str, &str)> {
    if ed::web_prompt(input).is_some() {
        return None;
    }
    if input == "$" {
        return Some(("ed", "skills"));
    }
    let command = input.strip_prefix('/')?;
    Some(
        command
            .split_once(char::is_whitespace)
            .map_or((command, ""), |(name, rest)| (name, rest.trim())),
    )
}

fn manual_skill(input: &str) -> Option<&str> {
    let input = ed::web_prompt(input).unwrap_or(input);
    let name = input.strip_prefix('$')?.split(char::is_whitespace).next()?;
    (!name.is_empty()).then_some(name)
}

fn manuscript_command(input: &str, remote: bool) -> Result<Option<&str>, &'static str> {
    match local_command(input) {
        Some(("resume" | "btw" | "back", _)) if remote => Ok(Some(input)),
        None if remote => {
            let prompt = input.trim();
            if prompt.is_empty() {
                return Err("Enter a manuscript question");
            }
            ed::web_query(prompt)?;
            Ok(Some(prompt))
        }
        _ => Ok(None),
    }
}

fn manage(definitions: &mut Definitions, arg: &str) -> Result<String, String> {
    match arg {
        "" => Ok(MANAGEMENT
            .iter()
            .map(|(name, description)| format!("{name} · {description}"))
            .collect::<Vec<_>>()
            .join("\n")),
        "reload" => definitions.reload().map(|()| "Ed definitions reloaded".into()),
        "open-directory" => {
            let directory = definitions.directory()?;
            open_external(directory).map_err(|e| e.to_string())?;
            Ok(directory.display().to_string())
        }
        _ => Err("Unknown management command. See /ed.".into()),
    }
}

#[derive(Default)]
enum Screen {
    #[default]
    Compose,
    History,
    Skills {
        skill: Option<String>,
        entries: Vec<(skills::Action, String)>,
        selected: usize,
    },
    Find(Box<Find>),
    Read {
        position: usize,
        editor: Box<Editor>,
        search: Option<Box<Find>>,
    },
}

#[derive(Default)]
struct Find {
    input: Editor,
    all: bool,
    query: String,
    hits: Vec<SearchHit>,
    selected: usize,
}

struct Reference {
    preview: FilePreview,
    uri: Option<Uri>,
    label: String,
}

struct Sidebar {
    chats: Conversations,
    owner: owner::Owner,
    reference: Option<Reference>,
    history: History,
    handoff: Option<Arc<Pending>>,
    links: Vec<Link>,
    replies: RefCell<HashMap<(i64, usize), Vec<Section>>>,
    target: Option<String>,
    screen: Screen,
    scroll_top: Option<usize>,
    wheel: f32,
    prompt: Editor,
    completion: Completion,
    cols: Cell<usize>,
    has_selection: bool,
    focused: bool,
}

impl Sidebar {
    fn resume(&mut self, thread: Thread) {
        if self.chats.resume(thread) {
            self.reset_prompt();
        }
    }

    fn reset_prompt(&mut self) {
        self.screen = Screen::Compose;
        self.handoff = None;
        self.reference = None;
        self.history.close();
        self.replies.get_mut().clear();
        self.completion = Default::default();
        self.prompt = Self::draft_editor(self.chats.active.thread.draft.clone());
        self.refresh_links();
    }

    fn draft_editor(draft: String) -> Editor {
        let end = draft.len();
        let mut editor = Editor::from_text(draft);
        editor.set_mode(Mode::Insert);
        editor.set_external_selection(end..end);
        editor.rows = 6;
        editor
    }

    fn navigate(&mut self, session: &mut Session, thread: Thread) {
        self.chats.remember();
        if let Some(id) = thread.document.as_deref()
            && session.open_conversation_document(id).is_ok()
        {
            self.chats.document = session.conversation_scope();
        }
        self.resume(thread);
    }

    fn history(&mut self) {
        self.scroll_top = None;
        self.wheel = 0.;
        let Ok(threads) = self.chats.store.summaries() else {
            self.chats.active.notice = "Cannot read conversations".into();
            return;
        };
        self.history
            .open(threads, self.chats.document.as_deref(), self.chats.active.thread.id);
        self.screen = Screen::History;
    }

    fn save(&mut self) {
        let text = self.prompt.buffer.text();
        if self.handoff.as_ref().is_some_and(|h| h.command != text) {
            self.handoff = None;
        }
        // Local commands and the skill picker don't belong in conversation history.
        let draft = if local_command(text).is_some() { "" } else { text };
        if self.chats.save_draft(draft) {
            self.refresh_links();
        }
    }

    fn clear_command(&mut self) {
        self.prompt = Self::draft_editor(String::new());
        self.save();
    }

    fn insert(&mut self, value: &str) {
        self.prompt.clipboard_paste(value.to_owned());
    }

    fn quote(&mut self, editor: &Editor) {
        let selection = &editor.buffer.text()[editor.external_selection()];
        self.insert_quote(selection);
    }

    fn insert_quote(&mut self, selection: &str) {
        if selection.is_empty() {
            self.chats.active.notice = "Select text in the editor first".into();
            return;
        }
        let mut quote = String::new();
        let prefix = &self.prompt.buffer.text()[..self.prompt.buffer.head()];
        if !prefix.is_empty() && !prefix.ends_with('\n') {
            quote.push('\n');
        }
        for line in selection.lines() {
            quote.push_str("> ");
            quote.push_str(line);
            quote.push('\n');
        }
        self.insert(&quote);
    }

    fn read(&mut self, position: usize) {
        if let Some(message) = self.chats.active.thread.messages.get(position) {
            self.scroll_top = None;
            self.wheel = 0.;
            // Snapshot the text so a partial reply cannot move the reader's selection.
            let editor = Box::new(Editor::from_text(message.content.clone()));
            self.screen = Screen::Read { position, editor, search: None };
        }
    }

    fn find(&mut self, all: bool) {
        self.history.close();
        let mut search = Box::<Find>::default();
        search.input.set_mode(Mode::Files);
        search.input.rows = 12;
        search.all = all;
        self.screen = Screen::Find(search);
        self.wheel = 0.;
        self.scroll_top = None;
    }

    fn refresh_results(&mut self) {
        let Screen::Find(search) = &mut self.screen else { return };
        self.scroll_top = None;
        search.selected = 0;
        search.query.clone_from(&search.input.cmd);
        let query = &search.query;
        let thread = &self.chats.active.thread;
        search.hits = if query.is_empty() || self.owner.remote() {
            Vec::new()
        } else if search.all {
            self.chats.store.find(query).unwrap_or_else(|_| {
                self.chats.active.notice = "Cannot search conversations".into();
                Vec::new()
            })
        } else {
            // Include the live tail, even when it has not yet reached SQLite.
            thread
                .messages
                .iter()
                .enumerate()
                .map(|(i, m)| (Some(i), &m.content))
                .chain([(None, &thread.draft)])
                .filter_map(|(position, body)| {
                    let at = body.find(query)?;
                    Some(SearchHit {
                        thread: thread.id,
                        position,
                        preview: body[at..].chars().take(80).collect(),
                    })
                })
                .collect()
        };
    }

    fn result_thread(&mut self, id: i64) -> Result<Option<Thread>, ()> {
        if self.chats.active.thread.id == id {
            return Ok(None);
        }
        if self.chats.active.running() {
            self.chats.active.notice = "Reply in progress".into();
            return Err(());
        }
        if !self.chats.flush() {
            return Err(());
        }
        let Ok(thread) = self.chats.store.load(id) else {
            self.chats.active.notice = "Cannot read conversation".into();
            return Err(());
        };
        Ok(Some(thread))
    }

    fn read_match(&mut self, position: usize, query: &str) {
        self.read(position);
        if let Screen::Read { editor, .. } = &mut self.screen
            && let Some(at) = editor.buffer.text().find(query)
        {
            editor.set_external_selection(at..at + query.len());
        }
    }

    fn open_result(&mut self, session: &mut Session) {
        let Screen::Find(search) = &self.screen else { return };
        let Some(hit) = search.hits.get(search.selected) else { return };
        let (id, position) = (hit.thread, hit.position);
        if self.owner.remote() {
            return self.owner_resume(session, id, position);
        }
        let Ok(other) = self.result_thread(id) else { return };
        let Screen::Find(find) = take(&mut self.screen) else { unreachable!() };
        if let Some(thread) = other {
            self.navigate(session, thread);
        }
        if let Some(position) = position {
            self.read_match(position, &find.input.cmd);
            if let Screen::Read { search, .. } = &mut self.screen {
                *search = Some(find);
            }
        } else if let Some(at) = self.prompt.buffer.text().find(&find.input.cmd) {
            self.prompt.set_mode(Mode::Insert);
            self.prompt.set_external_selection(at..at);
        }
    }
}

impl Chat {
    pub fn handing_off(&self) -> bool {
        self.0.as_ref().is_some_and(|side| side.handoff.is_some())
    }

    pub fn record(&mut self, decision: Decision) -> bool {
        self.0.as_mut().is_some_and(|side| side.chats.record(decision))
    }

    pub fn searching(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|side| matches!(side.screen, Screen::Find(_)))
    }

    pub(super) fn reference(&self) -> Option<&FilePreview> {
        Some(&self.0.as_ref()?.reference.as_ref()?.preview)
    }

    pub(super) fn close_reference(&mut self) {
        if let Some(chat) = &mut self.0 {
            chat.reference = None;
        }
    }

    pub fn prompt(&self) -> Option<&Editor> {
        let side = self.0.as_ref()?;
        if side.chats.active.view.file.is_some() {
            return None;
        }
        if let Some(commit) = &side.chats.active.view.commit {
            return commit.input();
        }
        match &side.screen {
            Screen::Compose if !side.chats.detached() => Some(&side.prompt),
            Screen::Find(search) => Some(&search.input),
            Screen::History => side.history.input(),
            _ => None,
        }
    }

    pub fn prompt_mut(&mut self) -> Option<&mut Editor> {
        let side = self.0.as_mut()?;
        if side.chats.active.view.file.is_some() {
            return None;
        }
        if let Some(commit) = &mut side.chats.active.view.commit {
            return commit.input_mut();
        }
        match &mut side.screen {
            Screen::Compose if side.chats.document == side.chats.active.thread.document => {
                Some(&mut side.prompt)
            }
            Screen::Find(search) => Some(&mut search.input),
            Screen::History => side.history.input_mut(),
            _ => None,
        }
    }

    pub fn can_leave_prompt(&self, id: i64) -> bool {
        self.0.as_ref().is_some_and(|chat| {
            chat.chats.active.thread.id == id
                && matches!(chat.screen, Screen::Compose)
                && (chat.target.is_none() || chat.prompt.buffer.text().is_empty())
                && !chat.prompt.has_japanese_preedit()
        })
    }

    pub fn conversation(&mut self, id: i64) -> Option<(&mut Conversation, &mut Store)> {
        self.0.as_mut()?.chats.get_mut(id)
    }

    pub fn record_usage(&mut self, id: i64, fraction: Option<f32>) {
        if let Some(side) = &mut self.0 {
            side.chats.record_usage(id, fraction);
        }
    }
}

impl Workspace {
    pub fn chat_open(&mut self) {
        if self.chat.0.is_none() {
            let document = self.session.get_mut().conversation_scope();
            let editor = self.session.get_mut().active();
            let Ok(store) = Store::open(&path(&self.file)) else {
                editor.msg = "Cannot open chat.sqlite".into();
                return;
            };
            let Ok(chats) = Conversations::new(store, document) else {
                editor.msg = "Cannot read chat.sqlite".into();
                return;
            };
            let mut chat = Sidebar {
                chats,
                owner: Default::default(),
                reference: None,
                history: History::default(),
                handoff: None,
                links: Vec::new(),
                replies: RefCell::default(),
                target: None,
                screen: Screen::Compose,
                scroll_top: None,
                wheel: 0.,
                prompt: Editor::default(),
                completion: Default::default(),
                cols: Cell::new(40),
                has_selection: false,
                focused: true,
            };
            chat.reset_prompt();
            if let Some(error) = self.definitions.as_ref().and_then(Definitions::load_error) {
                error.clone_into(&mut chat.chats.active.notice);
            }
            self.chat.0 = Some(chat);
        }
        self.chat_follow();
    }

    pub fn chat_follow(&mut self) {
        let Some(chat) = &mut self.chat.0 else { return };
        let session = self.session.get_mut();
        if chat.owner.follow(session) {
            if chat.chats.active.view.commit.as_ref().is_some_and(Commit::remote) {
                chat.chats.active.view.commit = None;
            }
            chat.reset_prompt();
        }
        if session.tabs.is_empty() && session.project_root().is_none() {
            chat.handoff = None;
            return;
        }
        match chat.chats.follow(session.conversation_scope().as_deref()) {
            Ok(true) => chat.reset_prompt(),
            Ok(false) => (),
            Err(_) => {
                chat.chats.active.notice = "Cannot switch conversations. Check chat.sqlite.".into();
                self.chat_focused = false;
                return;
            }
        }
        chat.target = session
            .project_root()
            .zip(session.tabs.get(session.panes.active()))
            .map(|(root, editor)| {
                editor
                    .path
                    .strip_prefix(root)
                    .map_or_else(|_| editor.title(), |path| path.display().to_string())
            });
        chat.has_selection = session.active().external_selections().next().is_some();
        if self.chat_focused && !chat.focused && chat.prompt.mode() != Mode::Insert {
            chat.prompt.set_mode(Mode::Normal);
            chat.prompt.run_action(Action::AppendMode, &mut self.register);
        }
        chat.focused = self.chat_focused;
        if !self.panels.ed || !chat.focused || !matches!(chat.screen, Screen::Compose) {
            chat.handoff = None;
            chat.reference = None;
        }
        // Modifier-only IME commits can update the prompt outside chat_key.
        chat.history.sync_input();
        if let Screen::Find(search) = &chat.screen
            && search.input.cmd != search.query
        {
            chat.refresh_results();
        }
        let remote = chat.owner.remote();
        if remote {
            chat.owner_follow(session);
            if let Some(commit) = &mut chat.chats.active.view.commit
                && let Err(error) = commit.receive_owner()
            {
                chat.chats.active.notice = error.to_string();
                chat.chats.active.view.commit = None;
            }
        }
        let btw = if remote {
            session.manuscript_aside()
        } else {
            chat.chats.active.thread.btw.is_some()
        };
        chat.completion
            .update(&chat.prompt, self.definitions.as_ref(), btw, &chat.owner);
        // Enter submits even when the slash menu is still open. Esc must stop the worker.
        if chat.handoff.is_some() {
            chat.completion.dismiss();
        }
    }

    pub fn project_chat_busy(&self) -> bool {
        let Some(chat) = &self.chat.0 else { return false };
        let scope = self.session.borrow().conversation_scope();
        chat.chats.iter().any(|c| {
            c.thread.document == scope
                && (c.running() || c.view.confirming() || self.project_pending(c.thread.id))
        }) || chat.handoff.is_some()
    }

    pub fn chat_flush(&mut self) -> bool {
        self.chat.0.as_mut().is_none_or(|side| side.chats.flush())
    }

    pub fn show_ed(&mut self, tx: &mut Tx) {
        self.focus_editor(tx);
        self.chat_focused = true;
        self.ensure_ed();
    }

    pub(super) fn toggle_chat_prompt(&mut self, tx: &mut Tx) {
        if self.chat_focused
            && tx.focused() != Some("chat-usage")
            && self
                .chat
                .0
                .as_ref()
                .is_some_and(|side| matches!(side.screen, Screen::Compose))
        {
            self.toggle(Panel::Ed, tx);
            return;
        }
        self.panels.reset();
        self.show_ed(tx);
        if let Some(side) = &mut self.chat.0 {
            side.history.close();
            side.screen = Screen::Compose;
        }
    }

    fn ensure_ed(&mut self) {
        if !self.panels.ed {
            self.panels.ed = true;
            self.panels.reset();
        }
        self.chat_open();
    }

    pub(super) fn open_search_chat(&mut self, id: i64, position: usize, tx: &mut Tx) {
        self.open_uri_chat(id, Some(position), tx);
    }

    pub(super) fn open_uri_chat(&mut self, id: i64, position: Option<usize>, tx: &mut Tx) {
        self.show_ed(tx);
        let Some(chat) = &mut self.chat.0 else { return };
        if chat.chats.active.view.confirming() {
            chat.chats.active.notice = "Finish the local confirmation first".into();
            return;
        }
        let Ok(other) = chat.result_thread(id) else { return };
        let thread = other.as_ref().unwrap_or(&chat.chats.active.thread);
        if position.is_some_and(|p| p >= thread.messages.len()) {
            chat.chats.active.notice = "Message not found".into();
            return;
        }
        let session = self.session.get_mut();
        let query = session.active().global_search().then(|| session.suspend_search());
        if let Some(thread) = other {
            chat.navigate(session, thread);
            if chat.chats.active.thread.id != id {
                return;
            }
        }
        chat.history.close();
        chat.reference = None;
        match (position, query) {
            (Some(position), Some(query)) => chat.read_match(position, &query),
            (Some(position), None) => chat.read(position),
            (None, _) => {
                chat.screen = Screen::Compose;
                chat.reveal_input(tx);
            }
        }
    }

    pub(super) fn chat_link(&self) -> io::Result<String> {
        let chat = self.chat.0.as_ref().ok_or_else(|| Error::other("No chat open"))?;
        if let Some(reference) = &chat.reference {
            let uri = reference
                .uri
                .as_ref()
                .ok_or_else(|| Error::other("No local file for this reference"))?;
            return Ok(uri.markdown(&reference.label));
        }
        let id = chat.chats.active.thread.id;
        if id == 0 || chat.chats.active.unsaved {
            return Err(Error::other("Chat not saved"));
        }
        let position = match chat.screen {
            Screen::Compose => None,
            Screen::Read { position, .. } => Some(position),
            _ => return Err(Error::other("Open a conversation or message first")),
        };
        let title = link_title(&self.file, id)?;
        Ok(Uri::Chat(id, position).markdown(&format!("Ed › {title}")))
    }

    pub(super) fn quote_search(&mut self, tx: &mut Tx) {
        let mut quote = match self.session.get_mut().search_quote() {
            Ok(quote) => quote,
            Err(error) => {
                self.session.get_mut().active().msg = error.to_string();
                return;
            }
        };
        // Keep keyboard focus and the current result in the global picker.
        self.ensure_ed();
        let Some(chat) = &mut self.chat.0 else { return };
        if chat.chats.detached()
            || chat.chats.document != self.session.get_mut().conversation_scope()
        {
            self.session.get_mut().active().msg = "Open an editable conversation first".into();
            return;
        }
        if chat.chats.active.view.confirming() || local_command(chat.prompt.buffer.text()).is_some()
        {
            self.session.get_mut().active().msg = "Finish the Ed command first".into();
            return;
        }
        chat.history.close();
        chat.screen = Screen::Compose;
        let prefix = &chat.prompt.buffer.text()[..chat.prompt.buffer.head()];
        if !prefix.is_empty() && !prefix.ends_with('\n') {
            quote.insert(0, '\n');
        }
        // A blank line ends the blockquote before the next citation or draft text.
        while !quote.ends_with("\n\n") {
            quote.push('\n');
        }
        chat.insert(&quote);
        chat.save();
        chat.reveal_input(tx);
    }

    pub fn quote_in_ed(&mut self, tx: &mut Tx) {
        self.show_ed(tx);
        if self.chat_focused
            && let Some(chat) = &mut self.chat.0
            && !chat.chats.detached()
            && !chat.chats.active.view.confirming()
        {
            chat.screen = Screen::Compose;
            chat.quote(self.session.get_mut().active());
            chat.save();
        }
    }

    pub fn chat_paste(&mut self, value: &str) {
        if self.chat_focused
            && let Some(chat) = &mut self.chat.0
            && chat.chats.active.view.file.is_none()
        {
            if let Some(commit) = &mut chat.chats.active.view.commit {
                return commit.paste(value);
            }
            match &mut chat.screen {
                Screen::History => chat.history.paste(value),
                Screen::Find(search) => {
                    let at = search.input.prompt_pos();
                    search.input.prompt_replace(at..at, value);
                    chat.refresh_results();
                }
                Screen::Compose if chat.chats.document == chat.chats.active.thread.document => {
                    chat.insert(value);
                    chat.save();
                }
                _ => (),
            }
        }
    }

    fn send(&mut self, tx: &mut Tx) {
        // :send-chat can focus Ed and capture the manuscript in the same key event.
        self.save_on_focus_change();
        self.chat_follow();
        let Some(chat) = &mut self.chat.0 else { return };
        if !self.chat_focused || chat.chats.detached() || !chat.chats.flush() {
            return;
        }
        if chat.handoff.is_some() {
            return;
        }
        let session = self.session.get_mut();
        let remote = matches!(session.workspace_id(), WorkspaceId::Remote { .. });
        let proposal = match manuscript_command(chat.prompt.buffer.text(), remote) {
            Ok(command) => command,
            Err(message) => {
                chat.chats.active.notice = message.into();
                return;
            }
        };
        if let Some(arg) = proposal {
            if chat.chats.active.running() || chat.chats.active.thread.btw.is_some() {
                chat.chats.active.notice = "Finish the current conversation first".into();
            } else if let Err(err) = session.ask_from_sidebar(arg) {
                chat.chats.active.notice = err.to_string();
            } else {
                chat.clear_command();
                chat.chats.active.notice.clear();
                self.changed(tx);
            }
            return;
        }
        if let Some(("btw", question)) = local_command(chat.prompt.buffer.text()) {
            let question = question.to_owned();
            if !chat.begin_btw(question) {
                return;
            }
            if !chat.chats.active.awaiting_reply() {
                chat.reveal_input(tx);
                return;
            }
        } else if let Some((name, arg)) = local_command(chat.prompt.buffer.text()) {
            let result = match name {
                "back" if arg.is_empty() && chat.chats.active.thread.btw.is_some() => {
                    return chat.back_to_main(None);
                }
                "handoff" | "commit" | "ed"
                    if chat.chats.active.thread.btw.is_some()
                        || remote && session.manuscript_aside() =>
                {
                    Err("Return to the main chat first".into())
                }
                "ed" if remote && arg == "skills" => {
                    chat.prompt = Sidebar::draft_editor("$".into());
                    chat.completion = Default::default();
                    chat.owner_follow(session);
                    return;
                }
                "ed" | "handoff" if remote => Err("Manage Ed on the owner device".into()),
                "" => Ok(COMMANDS.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(" · ")),
                "ed" if arg == "restore-defaults" => return self.preview_ed_restore(None),
                "ed" if arg == "conflicts" => {
                    match self.definitions.as_ref().ok_or_else(|| "No Ed directory".to_string()).and_then(Definitions::conflicts) {
                        Ok(report) if report.is_empty() => Ok("No Ed conflicts".into()),
                        Ok(report) => {
                            chat.clear_command();
                            chat.reference = Some(Reference {
                                preview: FilePreview::reference("Ed conflicts", &report, None, tx),
                                uri: None,
                                label: "Ed conflicts".into(),
                            });
                            self.changed(tx);
                            return;
                        }
                        Err(error) => Err(error),
                    }
                }
                "ed" if arg.starts_with("resolve ") => {
                    let path = arg[8..].trim();
                    if session.all_tabs().any(|e| session.skill_path(&e.path) == Some(std::path::Path::new(path)) && (e.buffer.is_dirty() || e.has_japanese_preedit())) {
                        Err("Save the merged file first".into())
                    } else {
                        self.definitions.as_mut().ok_or_else(|| "No Ed directory".to_string())
                            .and_then(|d| d.resolve(path)).map(|remaining| {
                                session.ed_resolved(remaining);
                                "Resolved using the saved local version".into()
                            })
                    }
                }
                "ed" if arg == "skills" => {
                    chat.clear_command();
                    session.open_skills();
                    self.changed(tx);
                    self.panels.files = true;
                    return self.manage_skills(None, tx);
                }
                "ed" if arg == "new" || arg.starts_with("new ") => {
                    let name = arg[3..].trim().to_owned();
                    return self.create_skill_file(&name, None, tx);
                }
                "ed" if arg.starts_with("reference ") => {
                    let args = arg[10..].to_owned();
                    let (name, file) = args.split_once(' ').unwrap_or((&args, ""));
                    return self.create_skill_file(name, Some(file.trim()), tx);
                }
                "ed" => self
                    .definitions
                    .as_mut()
                    .ok_or_else(|| "Cannot locate Ed directory".to_string())
                    .and_then(|d| manage(d, arg)),
                "search" => {
                    let query = arg.to_owned();
                    chat.clear_command();
                    chat.find(true);
                    if let Screen::Find(search) = &mut chat.screen {
                        search.input.prompt_replace(0..0, &query);
                    }
                    chat.refresh_results();
                    return;
                }
                _ if !arg.is_empty() && name != "commit" => {
                    Err(format!("/{name} takes no arguments"))
                }
                "new" | "history" | "handoff" | "commit" if chat.chats.active.running() => {
                    Err("Reply in progress".into())
                }
                "commit" => {
                    let message = arg.to_owned();
                    chat.clear_command();
                    chat.chats.active.notice.clear();
                    match Commit::manual(session, &message) {
                        Ok(commit) => chat.chats.active.view.commit = Some(commit),
                        Err(error) => chat.chats.active.notice = error.to_string(),
                    }
                    return;
                }
                "handoff" => return self.start_handoff(),
                "quote" => {
                    chat.clear_command();
                    chat.quote(self.session.get_mut().active());
                    chat.save();
                    return;
                }
                _ => {
                    let action = match name {
                        "new" => GuiCommand::NewChat,
                        "history" => GuiCommand::ListChats,
                        "copy" => GuiCommand::CopyChat,
                        _ => {
                            chat.chats.active.notice =
                                format!("Unknown command /{name}. Use $ for skills.");
                            return;
                        }
                    };
                    chat.clear_command();
                    return self.chat_command(action, tx);
                }
            };
            if result.is_ok() {
                chat.clear_command();
            }
            chat.chats.active.notice = result.unwrap_or_else(|e| e);
            return;
        }
        if chat.chats.active.running() {
            return;
        }
        let sending = !chat.prompt.buffer.text().trim().is_empty();
        if sending {
            match ed::web_query(chat.prompt.buffer.text()) {
                Ok(Some(_)) if chat.chats.active.thread.btw.is_some() => {
                    chat.chats.active.notice = "Use /web in the main chat".into();
                    return;
                }
                Err(error) => {
                    chat.chats.active.notice = error.into();
                    return;
                }
                _ => (),
            }
        }
        let manual = if sending {
            manual_skill(chat.prompt.buffer.text())
        } else if chat.chats.active.awaiting_reply() {
            let thread = &chat.chats.active.thread;
            if let Some(target) = thread.target(thread.messages.len() - 1)
                && chat.target.as_deref() != Some(target)
            {
                chat.chats.active.notice = format!("Return to {target} to retry this request");
                return;
            }
            manual_skill(&thread.messages.last().unwrap().content)
        } else {
            return;
        };
        let turn = if chat.chats.active.thread.btw.is_some() {
            if manual.is_some() && sending {
                chat.chats.active.notice = "Use skills in the main chat".into();
                return;
            }
            None
        } else {
            let Some(definitions) = &self.definitions else {
                chat.chats.active.notice = "Cannot locate Ed directory".into();
                return;
            };
            match definitions.turn(manual) {
                Ok(turn) => Some(turn),
                Err(error) => {
                    chat.chats.active.notice = error;
                    return;
                }
            }
        };
        if sending {
            let mut message = Message::new(Role::User, chat.prompt.buffer.text());
            message.skill = manual.map(|name| SkillUse {
                name: name.to_owned(),
                automatic: false,
                resources: Vec::new(),
            });
            let thread = &mut chat.chats.active.thread;
            if let Some(target) = &chat.target
                && thread.btw.is_none()
            {
                thread.targets.insert(thread.messages.len(), target.clone());
            }
            thread.messages.push(message);
            thread.draft.clear();
            chat.prompt = Sidebar::draft_editor(String::new());
            chat.chats.active.persist(&mut chat.chats.store);
        }
        if chat.chats.active.unsaved || !chat.chats.active.awaiting_reply() {
            return;
        }
        chat.reveal_input(tx);
        let session = self.session.get_mut();
        crate::ed::start(
            &mut chat.chats.active,
            turn,
            session,
            &self.network,
            &self.file,
            self.handle.clone(),
        );
    }

    fn copy_chat(&mut self, id: i64, position: Option<usize>, tx: &mut Tx) {
        let Some(side) = &mut self.chat.0 else { return };
        let chat =
            if id == side.chats.active.thread.id { &side.chats.active } else { side.main_chat() };
        if chat.thread.id != id {
            return;
        }
        let messages = &chat.thread.messages;
        if messages.is_empty() {
            side.chats.active.notice = "No messages".into();
            return;
        }
        let value = match position {
            Some(i) => messages[i].content.clone(),
            None => transcript(messages),
        };
        self.register = vec![value.clone()];
        tx.copy(value);
        side.chats.active.notice = "Copied Markdown".into();
        tx.instant();
    }

    pub(super) fn chat_command(&mut self, command: GuiCommand, tx: &mut Tx) {
        use GuiCommand::*;
        self.chat_follow();
        let Some(chat) = &mut self.chat.0 else { return };
        if chat.chats.active.view.confirming() && !matches!(command, StopChat) {
            return;
        }
        let latest = chat.chats.active.thread.messages.len().saturating_sub(1);
        let id = chat.chats.active.thread.id;
        match command {
            CopyChat => self.copy_chat(id, None, tx),
            CopyMessage => {
                let i =
                    if let Screen::Read { position, .. } = chat.screen { position } else { latest };
                self.copy_chat(id, Some(i), tx);
            }
            ReadChat => chat.read(latest),
            ListChats if chat.owner.remote() => {
                chat.history.close();
                chat.screen = Screen::History;
                chat.owner.refresh();
                self.changed(tx);
            }
            FindChat | FindChats => chat.find(command == FindChats),
            StopChat if self.session.get_mut().manuscript_running() => {
                if let Err(err) = self.session.get_mut().stop_manuscript() {
                    chat.chats.active.notice = err.to_string();
                }
                self.changed(tx);
            }
            StopChat if chat.handoff.take().is_some() => {
                chat.chats.active.notice = "Stopped".into();
            }
            StopChat => crate::ed::stop(&mut chat.chats.active, &mut chat.chats.store),
            SendChat => {
                chat.screen = Screen::Compose;
                self.send(tx);
            }
            NewChat
                if matches!(self.session.get_mut().workspace_id(), WorkspaceId::Remote { .. }) =>
            {
                match self.session.get_mut().new_manuscript_conversation() {
                    Ok(()) => {
                        chat.clear_command();
                        chat.chats.active.notice.clear();
                    }
                    Err(e) => chat.chats.active.notice = e.to_string(),
                }
            }
            NewChat | ListChats => {
                if chat.chats.active.running() {
                    chat.chats.active.notice = "Reply in progress".into();
                } else if chat.chats.flush() {
                    if command == ListChats {
                        chat.history();
                        chat.history.reveal(tx);
                    } else {
                        chat.resume(Thread {
                            document: chat.chats.document.clone(),
                            ..Default::default()
                        });
                    }
                }
            }
            _ => unreachable!(),
        }
    }

    pub fn chat_key(&mut self, key: K, mods: Mods, tx: &mut Tx) -> bool {
        self.chat_follow();
        let Some(chat) = &mut self.chat.0 else {
            self.chat_focused = false;
            return true;
        };
        if !self.chat_focused {
            return true;
        }
        if chat.chats.active.view.file.is_some() {
            if matches!((key, mods), (K::Esc, _) | (K::Char('c'), Mods::CONTROL)) {
                crate::ed::stop(&mut chat.chats.active, &mut chat.chats.store);
                chat.chats.active.notice = "File operation declined".into();
            }
            return true;
        }
        if chat.chats.active.view.commit.is_some() {
            self.git_key(key, mods, tx);
            return true;
        }
        let session = self.session.get_mut();
        chat.prompt.wrap_cols = chat.cols.get();
        if matches!(chat.screen, Screen::Compose)
            && !chat.chats.detached()
            && session.japanese_prompt_key(&mut chat.prompt, key, mods)
        {
            if chat.prompt.has_japanese_preedit() {
                tx.settle();
            }
            chat.save();
            return true;
        }
        if let Screen::Find(search) = &mut chat.screen {
            search.input.wrap_cols = chat.cols.get();
            if session.japanese_prompt_key(&mut search.input, key, mods) {
                if search.input.cmd != search.query {
                    chat.refresh_results();
                }
                return true;
            }
        }
        chat.chats.active.notice.clear();
        // Plain Ctrl+F remains the prompt's forward-character command.
        if matches!(key, K::Char('f' | 'F'))
            && (mods == Mods::SUPER || mods == (Mods::CONTROL | Mods::SHIFT))
        {
            let all = matches!(chat.screen, Screen::History);
            self.chat_command(if all { GuiCommand::FindChats } else { GuiCommand::FindChat }, tx);
            return true;
        }
        if mods == Mods::CONTROL
            && let K::Char(c @ ('c' | 'l' | 'n')) = key
        {
            self.chat_command(
                match c {
                    'c' => GuiCommand::StopChat,
                    'l' => GuiCommand::ListChats,
                    _ => GuiCommand::NewChat,
                },
                tx,
            );
            return true;
        }
        if matches!(key, K::Char('j' | 'k') | K::Down | K::Up) {
            chat.scroll_top = None;
        }
        if chat.owner.remote()
            && matches!(chat.screen, Screen::History | Screen::Find(_))
            && matches!(key, K::PageUp | K::PageDown)
        {
            chat.owner_page(key);
            return true;
        }
        match &mut chat.screen {
            Screen::Find(search) => match (key, mods) {
                (K::Esc, _) => chat.screen = Screen::Compose,
                (K::Tab, _) => {
                    search.all = !search.all;
                    chat.refresh_results();
                }
                (K::Up, _) => search.selected = search.selected.saturating_sub(1),
                (K::Down, _) if search.selected + 1 < search.hits.len() => search.selected += 1,
                (K::Enter, _) => chat.open_result(self.session.get_mut()),
                (K::Char('v'), Mods::CONTROL | Mods::SUPER) => {
                    tx.read_clipboard(|s: &mut Workspace, value, _| s.chat_paste(value.text()));
                }
                (K::Char(c), Mods::NONE | Mods::SHIFT) => self.chat_paste(&c.to_string()),
                _ => {
                    search.input.prompt_key(key, mods);
                    if search.input.cmd != search.query {
                        chat.refresh_results();
                    }
                }
            },
            Screen::History => {
                chat.history_key(key, mods, self.handle.clone(), self.session.get_mut(), tx);
            }
            Screen::Skills { entries, selected, skill } => match key {
                K::Esc | K::Left if skill.is_some() => self.list_skills(None),
                K::Esc => chat.screen = Screen::Compose,
                K::Up | K::Char('k') => *selected = selected.saturating_sub(1),
                K::Down | K::Char('j') if *selected + 1 < entries.len() => *selected += 1,
                K::Enter | K::Right => {
                    let action = entries[*selected].0.clone();
                    self.skill_action(&action, tx);
                }
                _ => (),
            },
            Screen::Read { position, editor, search } => match key {
                K::Esc if search.is_some() => {
                    chat.scroll_top = None;
                    chat.screen = Screen::Find(search.take().unwrap());
                }
                K::Esc | K::Tab => chat.screen = Screen::Compose,
                K::Char('q')
                    if chat.chats.active.thread.btw.is_some()
                        && chat.chats.document == chat.chats.active.thread.document =>
                {
                    let quote = editor.buffer.text()[editor.buffer.primary_range()].to_owned();
                    if !quote.is_empty() {
                        chat.back_to_main(Some(quote));
                    }
                }
                K::Char('n' | 'N') if search.is_some() => {
                    let query = &search.as_ref().unwrap().input.cmd;
                    let text = editor.buffer.text();
                    let range = editor.buffer.primary_range();
                    let next = if key == K::Char('N') || mods.contains(Mods::SHIFT) {
                        text[..range.start].rfind(query).or_else(|| text.rfind(query))
                    } else {
                        text[range.end..]
                            .find(query)
                            .map(|i| i + range.end)
                            .or_else(|| text.find(query))
                    };
                    if let Some(at) = next {
                        editor.set_external_selection(at..at + query.len());
                        chat.scroll_top = None;
                    }
                }
                K::Char('[' | ']') => {
                    let next = if key == K::Char('[') {
                        position.saturating_sub(1)
                    } else {
                        *position + 1
                    };
                    if next != *position {
                        chat.read(next);
                    }
                }
                K::Char('y' | 'Y') => {
                    let value = if key == K::Char('Y') || mods.contains(Mods::SHIFT) {
                        editor.buffer.text()
                    } else {
                        &editor.buffer.text()[editor.buffer.primary_range()]
                    };
                    if !value.is_empty() {
                        self.register = vec![value.to_owned()];
                        tx.copy(value.to_owned());
                        chat.chats.active.notice = "Copied".into();
                    }
                }
                K::Char('h' | 'j' | 'k' | 'l' | 'w' | 'b' | 'e' | 'v' | 'x' | 'g' | ';')
                | K::Left
                | K::Right
                | K::Up
                | K::Down
                    if mods.is_empty() =>
                {
                    editor.wrap_cols = chat.cols.get();
                    editor.key_with_register(key, &mut Vec::new());
                    chat.scroll_top = None;
                }
                _ => (),
            },
            Screen::Compose => {
                if chat.chats.detached() && !matches!(key, K::Tab | K::Esc) {
                    return true;
                }
                if mods.is_empty() && chat.completion.key(key, &mut chat.prompt) {
                    chat.save();
                    return true;
                }
                match (key, mods) {
                    (K::Esc, _) if chat.reference.take().is_some() => (),
                    (K::Esc, _) if chat.handoff.take().is_some() => {
                        chat.chats.active.notice = "Stopped".into();
                    }
                    (K::Esc, _)
                        if !chat.chats.detached()
                            && (chat.prompt.mode() != Mode::Normal
                                || chat.prompt.pending() != EditorPending::None) =>
                    {
                        chat.prompt.key_with_register(K::Esc, &mut self.register);
                    }
                    (K::Esc, _) if chat.chats.active.thread.btw.is_some() => {
                        chat.back_to_main(None);
                        return true;
                    }
                    (K::Esc, _) => {
                        self.chat_focused = false;
                        chat.focused = false;
                        tx.blur();
                    }
                    (K::Tab, _) => {
                        chat.read(chat.chats.active.thread.messages.len().saturating_sub(1));
                    }
                    (K::Enter, Mods::NONE | Mods::CONTROL) => {
                        if !tx.key_repeat() {
                            self.chat_command(GuiCommand::SendChat, tx);
                        }
                        return true;
                    }
                    (K::Up | K::Down, Mods::NONE) if chat.prompt.mode() == Mode::Insert => {
                        let layout = chat.prompt.buffer.layout(chat.cols.get());
                        let cursor = layout.at(chat.prompt.buffer.head());
                        let row = if key == K::Up {
                            cursor.row.saturating_sub(1)
                        } else {
                            (cursor.row + 1).min(layout.last_row())
                        };
                        let at = layout.at_col(row, cursor.col).at;
                        chat.prompt.set_external_selection(at..at);
                    }
                    (K::Char('q'), Mods::CONTROL) => chat.quote(self.session.get_mut().active()),
                    (K::Char('v'), Mods::CONTROL | Mods::SUPER) => {
                        tx.read_clipboard(|s: &mut Workspace, value, _| {
                            s.chat_paste(value.text());
                            s.chat_follow();
                        });
                    }
                    _ => {
                        draft_key(&mut chat.prompt, key, mods, &mut self.register);
                    }
                }
                if !chat.chats.detached() {
                    chat.save();
                }
            }
        }
        true
    }
}

fn draft_key(editor: &mut Editor, key: K, mods: Mods, register: &mut Vec<String>) {
    let mode = editor.mode();
    if mode == Mode::Insert {
        match (key, mods) {
            (K::Char(c @ ('b' | 'f')), Mods::CONTROL) => {
                editor.key_with_register(if c == 'b' { K::Left } else { K::Right }, register);
                return;
            }
            (K::Home, Mods::NONE) | (K::Char('a'), Mods::CONTROL) => {
                editor.set_external_selection(0..0);
                return;
            }
            (K::End, Mods::NONE) | (K::Char('e'), Mods::CONTROL) => {
                let end = editor.buffer.text().len();
                editor.set_external_selection(end..end);
                return;
            }
            _ => (),
        }
    }
    if matches!(mods, Mods::NONE | Mods::SHIFT) {
        editor.key_with_register(key, register);
    } else if !editor.modified_key(key, mods)
        && mods == Mods::CONTROL
        && let K::Char(c) = key
    {
        editor.control(c);
    }
    // The composer has no command line, regex prompt or shell prompt.
    if !editor.mode().is_editing() {
        editor.set_mode(mode);
    }
}

enum Highlight {
    Selection(Range<usize>),
    Preedit { range: Range<usize>, clause: Option<Range<usize>> },
}

// Use the editor's byte ranges for both the prompt and the frozen message reader.
fn styled(
    value: &str,
    range: Range<usize>,
    highlight: Option<&Highlight>,
    theme: &Theme,
    font: TextStyle,
) -> El {
    let mut content = value[range.clone()].trim_end_matches(['\r', '\n']).to_owned();
    let end = range.start + content.len();
    let mut spans = Vec::new();
    for (r, index) in highlight_scopes(value, range.start..end) {
        let style = theme.syntax[index];
        let mut span =
            Span::new(r.start.max(range.start) - range.start, r.end.min(end) - range.start);
        span.color = style.fg.map(Color::srgb);
        if style.bold {
            span = span.weight(700.);
        }
        spans.push(span);
    }
    let mut backgrounds = Vec::new();
    if let Some(Highlight::Selection(selected)) = highlight {
        if end == value.len() || value[end..].starts_with(['\r', '\n']) {
            content.push(' ');
        }
        let start = selected.start.max(range.start);
        let stop = selected.end.min(range.start + content.len());
        if start < stop {
            let style = theme["ui.selection.primary"];
            spans.push(
                Span::new(start - range.start, stop - range.start)
                    .bg(Color::srgb(style.bg.unwrap()), 0.)
                    .color(Color::srgb(style.fg.unwrap())),
            );
        }
    } else if let Some(Highlight::Preedit { range: pending, clause }) = highlight {
        let mut at = pending.start.max(range.start);
        let stop = pending.end.min(end);
        while at < stop {
            let (scope, next) = preedit_run(clause.as_ref(), at - pending.start);
            let until = next.map_or(stop, |n| (pending.start + n).min(stop));
            let style = theme[scope];
            let bytes = at - range.start..until - range.start;
            backgrounds.push(
                TextHighlight::new(bytes, Color::srgb(style.bg.unwrap()))
                    .color(Color::srgb(style.fg.unwrap()))
                    .pad(0.)
                    .radius(0.),
            );
            at = until;
        }
    }
    text(content)
        .font(font)
        .color(Color::srgb(theme["ui.text"].fg.unwrap()))
        .spans(spans)
        .text_highlights(backgrounds)
}

fn transcript(messages: &[Message]) -> String {
    let mut value = String::new();
    for message in messages {
        if !value.is_empty() {
            value.push_str("\n\n");
        }
        value.push_str(match message.role {
            Role::User => "## You\n\n",
            Role::Assistant => "## Ed\n\n",
        });
        value.push_str(&message.content);
    }
    value
}

fn copy_button(kit: &Kit, button: IconButton, id: i64, position: Option<usize>) -> El {
    button
        .label(if position.is_some() {
            "Copy message as Markdown"
        } else {
            "Copy conversation as Markdown"
        })
        .on_press(move |s: &mut Workspace, tx: &mut Tx| {
            s.copy_chat(id, position, tx);
        })
        .build(kit)
        .key(position.map_or_else(|| "copy-chat".to_owned(), |i| format!("copy-message-{i}")))
}

fn message_time(time: &ZonedDateTime, now: &ZonedDateTime) -> String {
    let age = now.timestamp().as_second() - time.timestamp().as_second();
    match age {
        0..60 => "Just now".into(),
        60..3600 => format!("{} min ago", age / 60),
        _ if time.date() == now.date() => time.strftime("Today %H:%M").to_string(),
        _ if now.date().yesterday().is_ok_and(|day| time.date() == day) => {
            time.strftime("Yesterday %H:%M").to_string()
        }
        _ if time.year() == now.year() => time.strftime("%m-%d %H:%M").to_string(),
        _ => time.strftime("%Y-%m-%d %H:%M").to_string(),
    }
}

fn user_bubble(kit: &Kit, width: f32) -> El {
    col()
        .max_w(width * 0.8)
        .px(9.)
        .py(4.)
        .radius(10.)
        .fill(kit.c.layer_01.mix(kit.c.layer_03, 0.4))
}

pub(super) fn search_preview(
    ed: &Editor,
    width: f32,
    font: f32,
    kit: &Kit,
    key: &str,
) -> Option<El> {
    use rune::TextHighlight;
    use rune_kit::Markdown;

    let (_, position) = ed.search_chat()?;
    let messages = ed.search_messages()?;
    let markdown = MarkdownView::compact(kit, width, font);
    let mut body = col().w_full().gap(12.);
    let mark = kit.c.border_focus.alpha(0.4);
    for message in messages {
        let current = message.position == position as i64;
        let content = message.text.trim_matches(['\r', '\n']);
        let hits = content.match_indices(&ed.cmd).map(|(i, value)| i..i + value.len());
        let mut item = if message.role == Role::User {
            let plain = text(content.to_owned())
                .font(MarkdownView::body_font(font))
                .color(kit.c.text_base)
                .wrap_anywhere()
                .selectable(true)
                .text_highlights(hits.map(|range| TextHighlight::new(range, mark)));
            user_bubble(kit, width).child(plain).self_end()
        } else {
            Markdown::new(content)
                .selectable(true)
                .missing_image(MissingImage::AltText)
                .highlights(hits.map(|range| (range, markdown::Highlight::new().bg(mark))))
                .render(&markdown.style)
        };
        if current {
            let scroll = key.to_owned();
            item = item.key("search-message").on_mount(move |_: &mut Workspace, tx| {
                tx.scroll_center_in_instant(scroll.clone(), "search-message");
            });
        }
        body = body.child(item);
    }
    Some(body)
}

impl Sidebar {
    fn header_target(&self) -> Option<&str> {
        if self.chats.detached() || self.chats.active.thread.btw.is_some() {
            return None;
        }
        self.target.as_deref()
    }

    fn message(
        &self,
        chat: &Conversation,
        i: usize,
        kit: &Kit,
        markdown: &MarkdownView,
        width: f32,
        font: f32,
    ) -> El {
        let id = chat.thread.id;
        let messages = &chat.thread.messages;
        let m = &messages[i];
        let content = m.content.trim_matches(['\r', '\n']);
        let detail = kit.ty.ui_compact;
        let mut item = col().w_full().gap(4.).hover_group_pointer();
        if m.review.iter().any(|item| item.path.is_some()) {
            item = item.child(text("Project Review").font(detail).color(kit.c.text_muted));
        } else if let Some(target) = chat.thread.target(i)
            && (m.role != Role::User || Some(target) != self.header_target())
        {
            let label = if m.role == Role::User {
                target.to_owned()
            } else {
                format!("Review in: {target}")
            };
            let name = text(label)
                .font(detail.mono())
                .color(kit.c.text_muted)
                .wrap_anywhere()
                .key("target");
            item = item.child(if m.role == Role::User { name.self_end() } else { name });
        }
        if m.role == Role::User {
            let bubble = user_bubble(kit, width);
            let style = kit.ty.ui;
            let ink = kit.c.text_base;
            let plain = move |s: &str| {
                text(s.to_owned())
                    .font(style)
                    .color(ink)
                    .wrap_anywhere()
                    .selectable(true)
            };
            let bubble = if content.len() > 4096 {
                // Keep byte ranges, not a second copy of every offscreen line.
                let mut offset = m.content.len() - m.content.trim_start_matches(['\r', '\n']).len();
                let lines: Vec<_> = content
                    .split_inclusive('\n')
                    .map(|line| {
                        let start = offset;
                        offset += line.len();
                        start..start + line.trim_end_matches(['\r', '\n']).len()
                    })
                    .collect();
                bubble.w(width * 0.8).child(
                    col()
                        .key("lines")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            lines.len(),
                            font * 1.4,
                            |_: &Workspace, line| line.to_string().into(),
                            move |s: &Workspace, line| {
                                let side = s.chat.0.as_ref().unwrap();
                                let chat = if id == side.chats.active.thread.id {
                                    &side.chats.active
                                } else {
                                    side.main_chat()
                                };
                                let messages = &chat.thread.messages;
                                plain(&messages[i].content[lines[line].clone()])
                                    .w_full()
                                    .min_h(font * 1.4)
                            },
                        ),
                )
            } else {
                bubble.child(plain(content))
            };
            item = item.child(bubble.self_end());
            if let Some(skill) = &m.skill {
                let reply = messages.get(i + 1).filter(|next| next.role == Role::Assistant);
                let reply = reply.map_or("", |m| m.content.as_str());
                item = item.child(links(skill, reply, kit).key("skill-links"));
            }
        } else {
            let streaming = chat.running() && i + 1 == messages.len();
            let mut replies = self.replies.borrow_mut();
            let blocks = if streaming {
                &reply_sections(content)
            } else {
                replies.entry((id, i)).or_insert_with(|| reply_sections(content))
            };
            let request = messages[..i].last();
            let skill = request.and_then(|request| request.skill.as_ref());
            let web = request.is_some_and(|m| ed::web_prompt(&m.content).is_some());
            let reply = markdown.render(col().w_full(), blocks, |md, last| {
                let md = reference_links(md, skill, web);
                md.missing_image(MissingImage::AltText).streaming(streaming && last)
            });
            item = item.child(reply);
        }
        if !m.review.is_empty() {
            let accepted = m.review.iter().filter(|item| item.accepted == Some(true)).count();
            let declined = m.review.iter().filter(|item| item.accepted == Some(false)).count();
            let unknown = m.review.len() - accepted - declined;
            let mut summary = format!("Accepted: {accepted} · Declined: {declined}");
            if unknown > 0 {
                write!(summary, " · No decision: {unknown}").unwrap();
            }
            item = item.child(
                text(summary)
                    .key("decisions")
                    .font(detail)
                    .color(kit.c.text_base)
                    .w_full()
                    .wrap(),
            );
        }
        let mut footer = row().items_center().gap(3.).group_opacity(0., 1.);
        if m.role == Role::User {
            footer = footer.self_end();
        }
        if let Some(time) = m.created_at.and_then(|t| Timestamp::from_second(t).ok()) {
            let now = ZonedDateTime::now();
            let local = time.to_zoned_datetime(now.time_zone().clone());
            footer = footer.child(
                text(message_time(&local, &now))
                    .help(local.strftime("%Y-%m-%d %H:%M:%S").to_string())
                    .font(detail)
                    .color(kit.c.text_muted),
            );
        }
        let copy = IconButton::from_el(icon(&COPY, detail.size).color(kit.c.text_muted))
            .side(detail.size + 6.)
            .variant(IconButtonVariant::Ghost);
        let footer = footer.child(copy_button(kit, copy, chat.thread.id, Some(i)));
        if i + (if chat.awaiting_reply() { 1 } else { 2 }) == messages.len()
            && !chat.view.sources.is_empty()
        {
            let sources = text(format!("Read: {}", chat.view.sources.join(", ")))
                .key("sources")
                .font(detail)
                .color(kit.c.text_muted)
                .min_w(0.)
                .grow(1.)
                .shrink()
                .wrap();
            item = item.child(row().w_full().items_center().gap(6.).child(sources).child(footer));
        } else {
            item = item.child(footer);
        }
        if let Some(records) = chat.thread.research.get(&i) {
            let group = chat.view.research.get(&i).cloned().unwrap_or_default();
            let research =
                group.view((id, i), records, kit, markdown, id == self.chats.active.thread.id);
            item = item.child(
                research
                    .mt(6.)
                    .mb(6.)
                    .px(6.)
                    .py(4.)
                    .radius(8.)
                    .fill(side_background(kit)),
            );
        }
        item
    }
}

fn side_background(kit: &Kit) -> Color {
    if kit.dark { kit.c.layer_02 } else { kit.c.layer_01.mix(kit.c.layer_03, 0.14) }
}

impl Workspace {
    pub fn chat_panel(
        &self,
        cx: &mut Cx<Workspace>,
        kit: &Kit,
        width: f32,
        height: f32,
        metrics: Metrics,
        session: &Session,
    ) -> El {
        let kit = &metrics.panel_kit(kit);
        let header = |header| metrics.panel_header(kit, Panel::Ed, header);
        let metrics = metrics.compact();
        let Metrics { theme, font, line, .. } = metrics;
        let body_font = kit.ty.ui;
        let ink = kit.c.text_base;
        let selected = theme["ui.menu.selected"];
        let label = |s: String| text(s).font(body_font).color(ink);
        let title = |s: String| {
            label(s)
                .font(TextStyle { weight: 700., ..body_font })
                .w_full()
                .h(line)
        };
        let choice = |s, active| {
            let item = label(s).w_full().h(line);
            if active {
                item.fill(Color::srgb(selected.bg.unwrap()))
                    .color(Color::srgb(selected.fg.unwrap()))
            } else {
                item
            }
        };
        let mut panel = shell::Sidebar::new().inset(0.).header_padding(0., 0.);
        let Some(side) = &self.chat.0 else {
            return panel.body(label("Cannot open chat.sqlite".into())).build(kit);
        };
        let chat = &side.chats.active;
        let btw = chat.thread.btw.is_some();
        let paused = chat.view.file.is_some();
        let messages = &chat.thread.messages;
        let cell = metrics.cell;
        let usage = Meter { fraction: side.chats.usage(), btw };
        let indicators = if matches!(side.screen, Screen::Compose) && !chat.view.confirming() {
            usage.width(kit) + 4. + if chat.running() { kit.text_size(16.) + 4. } else { 0. }
        } else {
            0.
        };
        let inset = 8.;
        let cols = ((width - 4. * inset - 2. - indicators) / cell).max(4.) as usize;
        side.cols.set(cols);
        let finding = !paused && self.chat.searching();
        let rows = ((height / line) as usize)
            .saturating_sub(if finding { 4 } else { 3 })
            .max(1);
        let viewport = |body: El, cursor: usize, count: usize| {
            let last = count.saturating_sub(rows);
            let first = side
                .scroll_top
                .unwrap_or_else(|| cursor.saturating_sub(rows / 2))
                .min(last);
            let body = body.on_wheel(move |s: &mut Workspace, w, tx| {
                if w.mods.ctrl || w.dy == 0. {
                    return false;
                }
                let Some(chat) = &mut s.chat.0 else {
                    return false;
                };
                let delta = -wheel_steps(&mut chat.wheel, &w, line, true);
                let top = chat.scroll_top.unwrap_or(first).min(last);
                chat.scroll_top = Some(top.saturating_add_signed(delta).min(last));
                tx.instant();
                true
            });
            (body, first)
        };
        let mut body = col().w_full().grow(1.).shrink().px(8.).py(4.).clip_soft(0.);
        let mut content = col();
        let mut bottom = None;
        let mut notice = if side.chats.unsaved() {
            "Chat not saved".to_owned()
        } else if side.chats.detached()
            && matches!(side.screen, Screen::Compose | Screen::Read { .. })
        {
            "Outside current chat scope · Read only · Ctrl+L for history".into()
        } else if side.handoff.is_some() {
            "Preparing handoff… · Esc or Ctrl+C to stop".into()
        } else {
            chat.notice.clone()
        };
        let action = |icon, label: &'static str, key, mods| {
            metrics
                .panel_button(kit, icon)
                .label(label)
                .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                    if s.chat.prompt().is_some_and(Editor::has_japanese_preedit) {
                        return;
                    }
                    s.focus_editor(tx);
                    s.chat_focused = true;
                    s.chat_key(key, mods, tx);
                    s.changed(tx);
                })
                .build(kit)
                .key(label)
        };
        let screen = if paused { &Screen::Compose } else { &side.screen };
        match screen {
            _ if let Some(commit) = &chat.view.commit => {
                panel = panel.header(header(SidebarHeader::new(commit.title())));
                body = commit.body(kit, body, font);
            }
            Screen::Skills { entries, selected, skill } => {
                let heading = skill.as_ref().map_or_else(|| "Skills".into(), |s| format!("${s}"));
                panel = panel.header(header(SidebarHeader::new(heading).action(action(
                    &CLOSE,
                    if skill.is_some() { "Back to skills" } else { "Close skills" },
                    K::Esc,
                    Mods::NONE,
                ))));
                let first;
                (body, first) = viewport(body, *selected, entries.len());
                for (i, (target, label)) in entries.iter().enumerate().skip(first).take(rows) {
                    let target = target.clone();
                    body = body.child(
                        choice(label.clone(), i == *selected)
                            .key(format!("skill-{i}"))
                            .help(label.clone())
                            .truncate()
                            .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                                s.skill_action(&target, tx);
                            }),
                    );
                }
            }
            Screen::Find(search) => {
                let scope = match (search.all, side.owner.remote()) {
                    (false, _) => "This chat",
                    (true, true) => "This manuscript",
                    (true, false) => "All chats",
                };
                let count = search.hits.len();
                panel = panel.header(header(
                    SidebarHeader::new(format!("{scope} · {count}")).action(
                        row()
                            .child(action(&CLOCK, "Switch scope (Tab)", K::Tab, Mods::NONE))
                            .child(action(&CLOSE, "Close search", K::Esc, Mods::NONE)),
                    ),
                ));
                if count == 0 && !search.input.cmd.is_empty() && !side.owner.loading() {
                    body = body.child(title("No matches".into()));
                }
                let first;
                (body, first) = viewport(body, search.selected, count);
                for (i, hit) in search.hits.iter().enumerate().skip(first).take(rows) {
                    // Remote positions are the exact handles accepted by /resume.
                    let position = hit.position.map_or_else(
                        || "draft".into(),
                        |p| if side.owner.remote() { p } else { p + 1 }.to_string(),
                    );
                    let preview = hit.preview.replace(['\r', '\n'], " ");
                    body = body.child(
                        choice(
                            format!("{}:{position}  {preview}", hit.thread),
                            i == search.selected,
                        )
                        .truncate()
                        .key(format!("hit-{i}"))
                        .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                            if let Some(Sidebar { screen: Screen::Find(search), .. }) =
                                &mut s.chat.0
                                && !search.input.has_japanese_preedit()
                            {
                                search.selected = i;
                                s.focus_editor(tx);
                                s.chat_focused = true;
                                s.chat_key(K::Enter, Mods::NONE, tx);
                                s.changed(tx);
                            }
                        }),
                    );
                }
                if notice.is_empty() {
                    notice = if side.owner.remote() {
                        format!("Tab scope · {}", side.owner.hint())
                    } else {
                        "Tab scope · ↑↓ select · Enter open".into()
                    };
                }
            }
            Screen::History => {
                panel = panel.header(header(SidebarHeader::new("History").action(action(
                    &SEARCH,
                    if side.owner.remote() {
                        "Search manuscript chats (/)"
                    } else {
                        "Search all chats (/)"
                    },
                    K::Char('/'),
                    Mods::NONE,
                ))));
                if side.history.empty() {
                    let message =
                        if side.owner.loading() { "Loading…" } else { "No conversations yet" };
                    body = body.child(title(message.into()));
                } else {
                    body = body.child(tree(self, kit, metrics));
                    if notice.is_empty() {
                        notice = side.history.hint(&side.owner).into();
                    }
                }
            }
            Screen::Read { position, editor, search } => {
                let layout = editor.buffer.layout(cols);
                let cursor = layout.at(editor.buffer.head());
                let first;
                (body, first) = viewport(body, cursor.row, layout.last_row() + 1);
                for i in first..(first + rows).min(layout.last_row() + 1) {
                    body = body.child(
                        styled(
                            editor.buffer.text(),
                            layout.visible_bytes(i, 1),
                            Some(&Highlight::Selection(editor.buffer.primary_range())),
                            theme,
                            metrics.mono(),
                        )
                        .w_full()
                        .h(line),
                    );
                }
                if search.is_some() && notice.is_empty() {
                    notice = "n/N match · Esc results · Tab chat".into();
                }
                if btw && !side.chats.detached() {
                    notice.push_str("  q quote selection in main chat");
                }
                notice = format!("{}/{}  {notice}", position + 1, messages.len());
            }
            Screen::Compose => {
                let selection =
                    if chat.running() { chat.view.sent_selection } else { side.has_selection };
                let mut actions = row().items_center();
                if !paused {
                    if !side.chats.detached() && side.handoff.is_none() {
                        actions = actions.child(button(kit, metrics, btw));
                    }
                    actions = actions
                        .child(action(&CLOCK, "History (Ctrl+L)", K::Char('l'), Mods::CONTROL))
                        .child(action(
                            &SEARCH,
                            "Search chat (Ctrl+Shift+F)",
                            K::Char('f'),
                            Mods::CONTROL | Mods::SHIFT,
                        ));
                }
                if !messages.is_empty() {
                    let copy = metrics.panel_button(kit, &COPY);
                    actions = actions.child(copy_button(kit, copy, chat.thread.id, None));
                }
                let title = if !btw && selection && !side.chats.detached() {
                    "Ed · Selection"
                } else {
                    "Ed"
                };
                let header = if let Some(target) = side.header_target() {
                    let label = format!("{title} · {target}");
                    let file = Span::new(label.len() - target.len(), label.len()).mono();
                    let mut bar = header(SidebarHeader::new(label).action(actions));
                    // SidebarHeader accepts only plain text. Keep its single truncating label.
                    if let Some(title) =
                        bar.children.iter_mut().find(|e| e.key_ref() == Some("section-title"))
                        && let Some(label) = title.children.first_mut()
                    {
                        *label = replace(label, el()).spans([file]);
                    }
                    bar.help(target.to_owned())
                } else {
                    header(SidebarHeader::new(title).action(actions))
                };
                panel = panel.header(header);
                let main = side.main_chat();
                let count = main.thread.messages.len() + side.links.len();
                body = body
                    .key(format!("history-{}", main.thread.id))
                    .pt(line)
                    // The last message already reserves its hover footer.
                    .pb(8.)
                    .scroll(ScrollSpec { stick_bottom: true });
                if count > 0 {
                    let ticking =
                        main.running() && main.thread.research.values().flatten().any(running);
                    cx.wake_at_wall_time(
                        SystemTime::now() + Duration::from_secs(if ticking { 1 } else { 60 }),
                    );
                    let markdown = MarkdownView::compact(kit, width - 24., font);
                    let kit = kit.clone();
                    body = body.child(
                        col()
                            .key("messages")
                            .w_full()
                            .gap(6.)
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                count,
                                line * 4.,
                                |s: &Workspace, i| {
                                    s.chat
                                        .0
                                        .as_ref()
                                        .unwrap()
                                        .row_at(i)
                                        .map_or_else(Link::key, |index| format!("message-{index}"))
                                        .into()
                                },
                                move |s: &Workspace, i| {
                                    let side = s.chat.0.as_ref().unwrap();
                                    match side.row_at(i) {
                                        Ok(index) => side
                                            .message(
                                                side.main_chat(),
                                                index,
                                                &kit,
                                                &markdown,
                                                width,
                                                font,
                                            )
                                            .children(s.project_progress(side, index, &kit)),
                                        Err(link) => link.view(side, &kit, width, font),
                                    }
                                },
                            ),
                    );
                }
                if matches!(session.workspace_id(), WorkspaceId::Remote { .. }) {
                    let markdown = MarkdownView::compact(kit, width - 24., font);
                    let mut pairs = session.manuscript_messages().peekable();
                    while let Some((prompt, reply)) = pairs.next() {
                        let streaming = session.manuscript_running() && pairs.peek().is_none();
                        body = body.child(
                            user_bubble(kit, width)
                                .child(label(prompt.into()).wrap_anywhere().selectable(true))
                                .self_end(),
                        );
                        body = body.child(markdown.render(
                            col().w_full(),
                            &reply_sections(reply),
                            |md, last| {
                                md.missing_image(MissingImage::AltText).streaming(streaming && last)
                            },
                        ));
                    }
                }
                body = body.scroll_bar(kit);
            }
        }
        if side.chats.detached()
            && matches!(side.screen, Screen::Compose)
            && !chat.thread.draft.is_empty()
        {
            body = body.child(
                text(format!("Draft: {}", chat.thread.draft))
                    .font(kit.ty.ui)
                    .color(kit.c.text_muted)
                    .w_full()
                    .wrap_anywhere(),
            );
        }
        let input = if paused { Some(&side.prompt) } else { self.chat.prompt() };
        if (chat.view.commit.is_some() || !matches!(screen, Screen::History))
            && let Some(input) = input
        {
            let focused = side.focused && !paused;
            let mode = input.mode();
            let (mut value, mut caret) = if mode.is_editing() {
                (input.buffer.text().to_owned(), input.buffer.head())
            } else {
                (input.cmd.clone(), input.prompt_pos())
            };
            let navigating = matches!(mode, Mode::Normal | Mode::Select);
            let mut highlight =
                navigating.then(|| Highlight::Selection(input.buffer.primary_range()));
            if focused
                && !navigating
                && let Some(preedit) = input.japanese_preedit()
            {
                highlight = Some(Highlight::Preedit {
                    range: caret..caret + preedit.len(),
                    clause: input.japanese_active_clause(),
                });
                value.insert_str(caret, &preedit);
                caret += preedit.len();
            }
            let layout = RowIndex::default().layout(&value, cols);
            let cursor = layout.at(caret);
            // Keep the core prompt's grapheme cursor and conversion menu.
            let mut prompt = col()
                .key("prompt")
                .label(if chat.view.commit.is_some() {
                    "Commit message"
                } else if finding {
                    "Search chats"
                } else if btw {
                    "Reply to BTW"
                } else {
                    "Message Ed"
                })
                .w_full()
                .px(inset)
                .py(4.)
                .radius(kit.radius.md)
                .fill(if btw && !finding { side_background(kit) } else { kit.c.surface_raised })
                .border(1., if focused { kit.c.border_focus } else { kit.c.border_muted });
            if !paused {
                prompt = prompt.on_press(|s: &mut Workspace, tx: &mut Tx| {
                    s.focus_editor(tx);
                    s.chat_focused = true;
                    s.changed(tx);
                });
            }
            let extra = if finding || paused { 0 } else { 5 };
            let first = cursor.row.saturating_sub(extra);
            let style = metrics.grid_font(metrics.mono());
            for i in first..=(first + extra).min(layout.last_row()) {
                let range = layout.visible_bytes(i, 1);
                let content = if value.is_empty() {
                    let hint = if paused {
                        "Review the file proposal to continue"
                    } else if chat.view.commit.is_some() {
                        "Type here…"
                    } else if finding {
                        "Search messages and drafts…"
                    } else if btw && !chat.running() {
                        "Reply to BTW… · Esc in Normal to return"
                    } else if !chat.running() {
                        "Enter to send · Shift+Enter for newline"
                    } else if chat.awaiting_reply() {
                        "Thinking…  Ctrl+C to stop"
                    } else {
                        "Streaming…  Ctrl+C to stop"
                    };
                    text(hint).font(kit.ty.ui).color(kit.c.text_muted).pl(4.).truncate()
                } else if paused {
                    text(value[range.clone()].to_owned())
                        .font(style)
                        .color(kit.c.text_muted)
                } else {
                    styled(&value, range.clone(), highlight.as_ref(), theme, style)
                };
                let mut line_view = row().h(line).w_full().items_center().child(content);
                if focused && cursor.row == i {
                    let x = measure_byte_x_with(
                        value[range.clone()].trim_end_matches(['\r', '\n']),
                        caret - range.start,
                        style,
                        Default::default(),
                    );
                    let color = caret_color(theme, input.japanese_enabled());
                    let bar = el().key("prompt-caret");
                    let width = cell * cursor.width.max(1) as f32;
                    line_view = line_view.child(match mode {
                        Mode::Normal => {
                            bar.size(width, line).fill(color.alpha(0.45)).absolute(x, 0.)
                        }
                        Mode::Select => bar.size(width, 3.).fill(color).absolute(x, line - 3.),
                        _ => bar.size(2., line).fill(color).absolute(x, 0.),
                    });
                }
                prompt = prompt.child(line_view);
            }
            let field = col().w_full().px(inset);
            if let Some(file) = &chat.view.file {
                bottom = Some(
                    field
                        .pb(inset)
                        .gap(8.)
                        .child(file.card(kit, font, height))
                        .child(prompt),
                );
            } else if chat.view.commit.is_some() {
                bottom = Some(prompt);
            } else if finding {
                content = content.child(field.pt(inset).child(prompt));
            } else {
                let mut field = field.pb(inset).gap(4.);
                if side.focused
                    && !input.has_japanese_preedit()
                    && let Some(menu) = side.completion.panel(kit, line, rows, width)
                {
                    field = field.child(menu);
                }
                let mut compose =
                    row().w_full().items_center().gap(4.).child(prompt.min_w(0.).shrink());
                if chat.running() || session.manuscript_running() {
                    compose = compose.child(spinner(kit).key("ed-spinner"));
                }
                bottom = Some(field.child(compose.child(usage.view(kit))));
            }
        }
        if let Some(commit) = &chat.view.commit {
            bottom = Some(commit.footer(kit, bottom));
        }
        content = content.child(body);
        if !notice.is_empty() {
            content = content.child(
                label(notice)
                    .font(kit.ty.ui_compact)
                    .key("ed-notice")
                    .w_full()
                    .px(8.)
                    .wrap(),
            );
        }
        panel.body(content.children(bottom)).build(kit)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::fs::create_dir_all;
    #[cfg(test)]
    use std::fs::write;
    use std::path::Path;

    #[cfg(test)]
    use rune::Env;
    #[cfg(test)]
    use rune::Key;
    #[cfg(test)]
    use rune::KeyEvent;
    #[cfg(test)]
    use rune::Runtime;
    #[cfg(test)]
    use rune::WheelEvent;
    use untitled_app::editor::session::Session;
    #[cfg(test)]
    use untitled_app::test_support::tempdir;
    #[cfg(test)]
    use untitled_presentation::mode_badge;

    use super::*;
    #[cfg(test)]
    use crate::Panel;
    #[cfg(test)]
    use crate::app;
    #[cfg(test)]
    use crate::tests;

    #[test]
    fn enter_submits_the_whole_draft_in_each_mode() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("原稿");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            for mode in [Mode::Insert, Mode::Normal, Mode::Select] {
                s.chat_paste("/search 第三章");
                if mode != Mode::Insert {
                    s.chat_key(K::Esc, Mods::NONE, tx);
                }
                if mode == Mode::Select {
                    s.chat_key(K::Char('v'), Mods::NONE, tx);
                    s.chat_key(K::Char('h'), Mods::NONE, tx);
                }
                assert!(s.chat.prompt().unwrap().mode() == mode);
                s.chat_key(K::Enter, Mods::NONE, tx);
                let Screen::Find(search) = &s.chat.0.as_ref().unwrap().screen else { panic!() };
                assert_eq!(search.query, "第三章");
                s.chat_key(K::Esc, Mods::NONE, tx);
                let draft = s.chat.prompt().unwrap();
                assert!(draft.mode() == Mode::Insert && draft.buffer.text().is_empty());
            }
        });
    }

    #[test]
    fn draft_edits_use_the_editor_register_and_independent_undo_history() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("原稿");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
        });
        let press = |rt: &mut Runtime<Workspace>, key, mode, expected: &str| {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.02);
            let draft = rt.state.chat.prompt().unwrap();
            assert!(draft.mode() == mode);
            assert_eq!(draft.buffer.text(), expected);
            assert_eq!(rt.state.chat.0.as_ref().unwrap().chats.active.thread.draft, expected);
            let label = mode_badge(mode).unwrap().0;
            assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(label)));
        };
        press(&mut rt, Key::Text("abc日本".into()), Mode::Insert, "abc日本");
        press(&mut rt, Key::Escape, Mode::Normal, "abc日本");
        press(&mut rt, Key::Text("vh".into()), Mode::Select, "abc日本");
        press(&mut rt, Key::Text("d".into()), Mode::Normal, "abc");
        assert_eq!(rt.state.register, ["日本"]);
        press(&mut rt, Key::Text("u".into()), Mode::Normal, "abc日本");
        press(&mut rt, Key::Text("U".into()), Mode::Normal, "abc");
        press(&mut rt, Key::Text("p".into()), Mode::Normal, "abc日本");
        press(&mut rt, Key::Text("A!".into()), Mode::Insert, "abc日本!");
        press(&mut rt, Key::Escape, Mode::Normal, "abc日本!");
        rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
        rt.frame(0.02);
        assert!(!rt.state.chat_focused);
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("INS")));
        assert_eq!(rt.state.session.get_mut().active().buffer.text(), "原稿");
        rt.update(|s, tx| s.show_ed(tx));
        press(&mut rt, Key::Text("続".into()), Mode::Insert, "abc日本!続");
    }

    #[test]
    fn header_names_current_document_and_bubbles_identify_other_documents() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let thread = &mut s.chat.0.as_mut().unwrap().chats.active.thread;
            thread.targets.insert(0, "draft.md".into());
            thread.messages.push(Message::new(Role::User, "hello"));
        });
        for target in ["draft.md", "原稿.md"] {
            rt.update(move |s, tx| {
                s.chat.0.as_mut().unwrap().target = Some(target.into());
                tx.instant();
            });
            rt.frame(0.02);
            let elements = rt.elements();
            let shows = |value: &str| elements.iter().any(|e| e.text.as_deref() == Some(value));
            assert!(shows(&format!("Ed · {target}")));
            assert!(shows("hello"));
            assert_eq!(shows("draft.md"), target != "draft.md");
        }
    }

    #[test]
    fn prompt_paints_wrapped_preedit_and_tracks_clause_focus() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
        });
        rt.frame(0.02);
        let theme = rt.state.session.borrow().appearance.theme(false);
        let selected = Color::srgb(theme["ui.menu.selected"].bg.unwrap());
        let pending = Color::srgb(theme["ui.menu"].bg.unwrap());
        let press = |rt: &mut Runtime<Workspace>, key| {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.02);
        };
        let fills = |rt: &Runtime<Workspace>, color: Color| {
            let [x, y, w, h] = rt.presented("prompt").unwrap().0;
            rt.instances()
                .iter()
                .filter_map(|i| {
                    let [left, top, width, _] = i.rect;
                    let inside = (x..x + w).contains(&left) && (y..y + h).contains(&top);
                    // The two-pixel IME caret uses the selected background too.
                    (inside
                        && width > 2.
                        && (i.fill == color.premul(1.) || i.fill == color.premul_srgb(1.)))
                    .then(|| {
                        assert_eq!(i.radii, [0.; 4]);
                        i.rect
                    })
                })
                .collect::<Vec<_>>()
        };
        // Leave room for only two characters of the first four-character clause.
        let cols = rt.state.chat.0.as_ref().unwrap().cols.get();
        press(&mut rt, Key::Text("x".repeat(cols - 4)));
        press(&mut rt, Key::Function(2));
        press(&mut rt, Key::Text("kyouhaiitenkidesune".into()));
        let live = fills(&rt, selected);
        assert_eq!(live.len(), 2);
        assert!(live[0][1] < live[1][1]);
        press(&mut rt, Key::Tab);
        let first = fills(&rt, pending);
        let second = fills(&rt, selected);
        assert_eq!(first.len(), 2);
        assert_eq!(second.len(), 1);
        assert_eq!(first[0], live[0]);
        assert!((first[1][0] + first[1][2] - second[0][0]).abs() < 0.01);
        press(&mut rt, Key::Tab);
        assert_eq!(fills(&rt, selected), first);
        assert_eq!(fills(&rt, pending), second);
        press(&mut rt, Key::Enter);
        assert!(fills(&rt, selected).is_empty() && fills(&rt, pending).is_empty());
        press(&mut rt, Key::Text("kana".into()));
        assert!(!fills(&rt, selected).is_empty());
        press(&mut rt, Key::Escape);
        assert!(fills(&rt, selected).is_empty() && fills(&rt, pending).is_empty());
    }

    #[test]
    fn prompt_caret_tracks_mixed_text_during_conversion_and_commit() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
        });
        let check = |rt: &mut Runtime<Workspace>, prefix: &str| {
            rt.frame(0.02);
            let (x, y) = rt.find("prompt-caret").unwrap();
            let hit = rt.text_at_in("prompt", x, y, false).unwrap();
            assert_eq!(hit.offset(), prefix.len());
        };
        rt.key(KeyEvent {
            key: Key::Text("日本語でもできる？".into()),
            mods: rune::Mods::NONE,
        });
        rt.key(KeyEvent { key: Key::Left, mods: rune::Mods::NONE });
        check(&mut rt, "日本語でもできる");
        rt.key(KeyEvent {
            key: Key::Text("Ed42".into()),
            mods: rune::Mods::NONE,
        });
        check(&mut rt, "日本語でもできるEd42");
        rt.key(KeyEvent { key: Key::Function(14), mods: rune::Mods::NONE });
        rt.key(KeyEvent {
            key: Key::Text("kakunin".into()),
            mods: rune::Mods::NONE,
        });
        check(&mut rt, "日本語でもできるEd42確認");
        rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods::NONE });
        check(&mut rt, "日本語でもできるEd42確認");
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "日本語でもできるEd42確認？");
    }

    #[test]
    fn enter_confirms_japanese_before_submitting_the_draft() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
        });
        for key in [Key::Text("/search ".into()), Key::Function(14), Key::Text("kakunin".into())] {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        }
        rt.frame(0.02);
        assert!(rt.state.chat.prompt().unwrap().has_japanese_preedit());
        rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods::NONE });
        rt.frame(0.02);
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "/search 確認");
        assert!(!rt.state.chat.searching());
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: rune::Mods { shift: true, ..rune::Mods::NONE },
        });
        rt.frame(0.02);
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "/search 確認\n");
        rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods::NONE });
        rt.frame(0.02);
        let Screen::Find(search) = &rt.state.chat.0.as_ref().unwrap().screen else { panic!() };
        assert_eq!(search.query, "確認");
    }

    #[test]
    fn manuscript_requests_follow_the_workspace_without_running_local_chat_tools() {
        for remote in [false, true] {
            for input in ["/commit 初稿", "/commit", "/history", "/search 季節"] {
                assert_eq!(manuscript_command(input, remote), Ok(None));
            }
            assert_eq!(
                manuscript_command("/resume 5:3", remote),
                Ok(remote.then_some("/resume 5:3"))
            );
        }
        assert_eq!(manuscript_command("推敲", true), Ok(Some("推敲")));
        assert_eq!(manuscript_command("  /commit 初稿", false), Ok(None));
        for input in ["/web query", "$help", "/btw 質問", "/back"] {
            assert_eq!(manuscript_command(input, true), Ok(Some(input)));
        }
    }

    #[test]
    fn send_chat_from_the_manuscript_saves_before_dispatch() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("draft.md");
        write(&path, "first\n").unwrap();
        let mut session = Session::default();
        session.add(Some(path.clone())).unwrap();
        let mut rt = app(session, dir.path().join("session.sqlite"), None)
            .headless_runtime((1100., 720.), Env::new(false, 1.));
        let s = &mut rt.state;
        let tx = &mut Tx::default();
        s.show_ed(tx);
        s.chat_paste("/commit");
        s.focus_editor(tx);
        s.changed(tx);
        s.session.get_mut().active().apply_format("first   word");
        s.gui(GuiCommand::SendChat, tx);
        // The offline command must already see a saved file and try to find a repository.
        let chat = &s.chat.0.as_ref().unwrap().chats.active;
        assert!(chat.view.commit.is_none() && !chat.notice.is_empty());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "first word\n");
    }

    #[test]
    fn completion_never_runs_a_choice_or_takes_focus_from_the_draft() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.definitions = Some(Definitions::open(dir.path().join("ed")));
            s.toggle(Panel::Ed, tx);
        });
        let press = |rt: &mut Runtime<Workspace>, key| {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
            rt.frame(0.02);
        };
        press(&mut rt, Key::Text("/".into()));
        assert!(rt.find("complete-/search").unwrap().1 < rt.find("prompt").unwrap().1);
        press(&mut rt, Key::Escape);
        assert!(rt.state.chat_focused);
        assert!(rt.find("ed-completion").is_none());
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "/");
        press(&mut rt, Key::Text("se".into()));
        assert!(rt.find("complete-/search").is_some());
        assert!(rt.find("complete-/new").is_none());
        press(&mut rt, Key::Tab);
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "/search ");
        assert!(rt.find("ed-completion").is_none());
        assert!(!rt.state.chat.searching());
        rt.state.chat.0.as_mut().unwrap().clear_command();
        press(&mut rt, Key::Text("/we".into()));
        press(&mut rt, Key::Tab);
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "/web ");
        press(&mut rt, Key::Text("$ver".into()));
        press(&mut rt, Key::Tab);
        let prompt = rt.state.chat.prompt().unwrap().buffer.text();
        assert_eq!(prompt, "/web $verify ");
        assert_eq!(manual_skill(prompt), Some("verify"));
        assert!(local_command(prompt).is_none());
        rt.update(|s, tx| s.send(tx));
        assert!(
            rt.state
                .chat
                .0
                .as_ref()
                .unwrap()
                .chats
                .active
                .notice
                .contains("public question")
        );
        rt.state.chat.0.as_mut().unwrap().clear_command();
        press(&mut rt, Key::Text("/ed".into()));
        assert!(rt.find("complete-/search").is_none());
        let (x, y) = rt.find("complete-/ed reload").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "/ed reload");
        assert!(rt.find("ed-completion").is_none());
        let side = rt.state.chat.0.as_ref().unwrap();
        assert!(side.chats.active.thread.messages.is_empty() && !side.chats.active.running());
    }

    #[test]
    fn skill_completion_uses_the_common_prefix_until_a_row_is_selected() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            let root = dir.path().join("ed");
            create_dir_all(&root).unwrap();
            write(root.join("ED.md"), "custom").unwrap();
            let mut definitions = Definitions::open(root.clone());
            for name in ["help", "tighten", "title", "search", "titles"] {
                let folder = root.join("skills").join(name);
                create_dir_all(&folder).unwrap();
                let hint = if name == "tighten" { "argument-hint: '[文字数]'\n" } else { "" };
                write(
                    folder.join("SKILL.md"),
                    format!("---\nname: {name}\ndescription: test\n{hint}---\nbody"),
                )
                .unwrap();
            }
            definitions.reload().unwrap();
            s.definitions = Some(definitions);
            s.toggle(Panel::Ed, tx);
            for (input, expected) in [
                ("/sto", "/history"),
                ("/ed loa", "/ed reload"),
                ("$hel", "$help "),
                ("$ght", "$tighten "),
                ("$tles", "$titles "),
                ("$ear", "$search "),
                ("/ear", "/search "),
                ("$e", "$e"),
            ] {
                s.chat_paste(input);
                s.chat_key(K::Tab, Mods::NONE, tx);
                assert_eq!(s.chat.prompt().unwrap().buffer.text(), expected);
                s.chat.0.as_mut().unwrap().clear_command();
            }
            s.chat_paste("$tit");
            s.chat_key(K::Tab, Mods::NONE, tx);
            assert_eq!(s.chat.prompt().unwrap().buffer.text(), "$title");
            s.chat_key(K::Up, Mods::NONE, tx);
            s.chat_key(K::Down, Mods::NONE, tx);
            assert_eq!(s.chat.prompt().unwrap().buffer.text(), "$title");
            s.chat_key(K::Tab, Mods::NONE, tx);
            assert_eq!(s.chat.prompt().unwrap().buffer.text(), "$title ");
            s.chat_paste("第一章");
            s.chat_key(K::Enter, Mods::SHIFT, tx);
            assert_eq!(s.chat.prompt().unwrap().buffer.text(), "$title 第一章\n");
            assert_eq!(manual_skill(s.chat.prompt().unwrap().buffer.text()), Some("title"));
            assert_eq!(manual_skill("本文 $title"), None);
            assert_eq!(manual_skill("/title"), None);
            assert!(!s.chat.0.as_ref().unwrap().chats.active.running());
            s.chat.0.as_mut().unwrap().clear_command();
            s.chat_paste("/ed skills");
            s.chat_key(K::Enter, Mods::CONTROL, tx);
            for _ in 0..4 {
                s.chat_key(K::Down, Mods::NONE, tx);
            }
            s.chat_key(K::Enter, Mods::NONE, tx);
            s.chat_key(K::Enter, Mods::NONE, tx);
            assert!(s.session.get_mut().active().path.ends_with("skills/tighten/SKILL.md"));
            assert!(!s.chat_focused);
            s.open_skill("help", Some("references/USAGE.md"), Some(375), tx);
            assert!(s.chat.reference().is_some());
            assert!(s.session.get_mut().active().path.ends_with("skills/tighten/SKILL.md"));
            s.chat_key(K::Esc, Mods::NONE, tx);
            assert!(s.chat.reference().is_none());
            assert!(s.chat_focused);
            s.open_skill("tighten", None, Some(2), tx);
            let path = s.session.get_mut().active().path.clone();
            let source = Uri::Lines(Box::new(Uri::File(path)), 2, 2);
            assert_eq!(s.chat_link().unwrap(), source.markdown("SKILL.md"));
        });
    }

    #[test]
    fn skill_files_open_without_copying_and_restore_independently() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("ed");
        let file = dir.path().join("session.sqlite");
        let session = Session::open_locked(&file, vec![], |_| {}).unwrap();
        let mut rt = app(session, file, None).headless_runtime((1120., 640.), Env::new(false, 1.));
        rt.frame(0.);
        rt.update(|s, tx| {
            s.toggle(Panel::Ed, tx);
            s.chat_paste("/ed skills");
            s.chat_key(K::Enter, Mods::CONTROL, tx);
            tx.instant();
        });
        rt.frame(0.3);
        rt.update(|s, tx| {
            s.skill_action(&skills::Action::Details("translate".into()), tx);
            s.chat_key(K::Enter, Mods::NONE, tx);
            let ed = s.session.get_mut().active();
            assert!(ed.path.ends_with("skills/translate/SKILL.md"));
            assert!(!ed.buffer.is_dirty());
            assert!(!ed.sync_with_disk(true).unwrap());
            assert!(!ed.path.exists());
            s.chat_focused = true;
            s.list_skills(Some("translate".into()));
            s.chat_key(K::Down, Mods::NONE, tx);
            s.chat_key(K::Enter, Mods::NONE, tx);
            tx.instant();
        });
        rt.frame(0.3);
        rt.update(|s, tx| {
            s.chat_paste("glossary.md");
            s.chat_key(K::Enter, Mods::CONTROL, tx);
            let ed = s.session.get_mut().active();
            assert!(ed.path.ends_with("skills/translate/references/glossary.md"));
            ed.replace(0, 0, "# Glossary\n\n- Personal Editor Network: PEN\n");
            ed.sync_with_disk(true).unwrap();
            let defs = s.definitions.as_mut().unwrap();
            defs.reload().unwrap();
            assert!(!defs.local_body("translate"));
            assert!(
                defs.skill_file("translate", Some("references/glossary.md"))
                    .unwrap()
                    .text
                    .contains("PEN")
            );
            s.chat_focused = true;
            s.list_skills(Some("translate".into()));
            tx.instant();
        });
        rt.frame(0.3);
        rt.update(|s, tx| {
            s.chat_key(K::Enter, Mods::NONE, tx);
            let ed = s.session.get_mut().active();
            let end = ed.buffer.text().len();
            ed.replace(end, end, "\nUse the glossary.\n");
            ed.sync_with_disk(true).unwrap();
            s.definitions.as_mut().unwrap().reload().unwrap();
            s.chat_focused = true;
            s.list_skills(Some("translate".into()));
            tx.instant();
        });
        rt.frame(0.3);
        rt.update(|s, tx| {
            s.skill_action(&skills::Action::Restore, tx);
            tx.instant();
        });
        rt.frame(0.3);
        rt.update(|s, tx| {
            let Some(crate::context::Menu::RestoreEd(plan)) = s.editor_menu.take() else {
                panic!()
            };
            s.confirm_ed_restore(&plan, tx);
            let ed = s.session.get_mut().active();
            assert!(!ed.path.exists());
            assert!(!ed.buffer.text().contains("Use the glossary."));
            assert!(root.join("skills/translate/references/glossary.md").exists());
            s.list_skills(Some("translate".into()));
            let remove = skills::Action::Remove("references/glossary.md".into());
            s.skill_action(&remove, tx);
            assert!(s.editor_menu.is_none());
            let session = s.session.get_mut();
            let index = session.tabs.iter().position(|ed| ed.path.ends_with("glossary.md")).unwrap();
            session
                .close_tab_at(index, &s.file, untitled_app::editor::session::LastTab::NewScratch)
                .unwrap();
            s.skill_action(&remove, tx);
            tx.instant();
        });
        rt.frame(0.3);
        rt.update(|s, tx| {
            let Some(crate::context::Menu::RestoreEd(plan)) = s.editor_menu.take() else { panic!() };
            s.confirm_ed_restore(&plan, tx);
            assert!(!root.join("skills/translate/references/glossary.md").exists());
        });
    }

    #[test]
    fn restore_requires_confirmation_and_a_clean_tab_even_at_acceptance() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("ED.md");
        write(&path, "custom").unwrap();
        let skill = dir.path().join("skills/yomiyasu/SKILL.md");
        create_dir_all(skill.parent().unwrap()).unwrap();
        write(&skill, "custom").unwrap();
        let mut rt = tests::editor("draft");
        let command = "/ed restore-defaults";
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.definitions = Some(Definitions::open(dir.path().to_owned()));
            s.session.get_mut().add(Some(path.clone())).unwrap();
            s.session.get_mut().add(Some(skill.clone())).unwrap();
            s.toggle(Panel::Ed, tx);
            s.chat_paste(command);
            s.chat_key(K::Enter, Mods::CONTROL, tx);
            tx.instant();
        });
        let click = |rt: &mut rune::Runtime<Workspace>, key: &str| {
            rt.frame(0.3);
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.3);
            assert!(rt.state.editor_menu.is_none());
        };
        click(&mut rt, "cancel-ed-restore");
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), command);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "custom");
        rt.update(|s, tx| {
            s.chat_key(K::Enter, Mods::CONTROL, tx);
            let ed = s.session.get_mut().active();
            ed.set_mode(Mode::Insert);
            ed.set_external_selection(0..6);
            ed.replace(0, 6, "unsaved skill");
            tx.instant();
        });
        click(&mut rt, "confirm-ed-restore");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "custom");
        rt.update(|s, tx| {
            s.chat_key(K::Enter, Mods::CONTROL, tx);
            assert!(s.editor_menu.is_none());
            assert!(
                s.chat
                    .0
                    .as_ref()
                    .unwrap()
                    .chats
                    .active
                    .notice
                    .contains("skills/yomiyasu/SKILL.md")
            );
            assert_eq!(s.session.get_mut().active().buffer.text(), "unsaved skill");
            s.session.get_mut().active().reload_from_disk();
            s.chat_key(K::Enter, Mods::CONTROL, tx);
            tx.instant();
        });
        click(&mut rt, "confirm-ed-restore");
        assert!(!path.exists());
        let restored = untitled_assistant::definitions::builtin_file("ED.md").unwrap();
        let session = rt.state.session.get_mut();
        assert!(!skill.exists());
        assert_eq!(
            session.active().buffer.text(),
            rt.state.definitions.as_ref().unwrap().builtin("yomiyasu").unwrap()
        );
        assert_eq!(session.tabs.iter().find(|ed| ed.path == path).unwrap().buffer.text(), restored);
        assert!(rt.state.chat.prompt().unwrap().buffer.text().is_empty());
        rt.update(|s, tx| {
            s.chat_paste(command);
            s.chat_key(K::Enter, Mods::CONTROL, tx);
            assert!(s.editor_menu.is_none());
            assert!(s.chat.0.as_ref().unwrap().chats.active.notice.contains("up to date"));
        });
    }

    #[test]
    fn ed_conflict_preview_and_resolution_stay_local_to_the_editor() {
        use untitled_assistant::definitions::sync::exchange;

        let dir = tempdir().unwrap();
        let local = dir.path().join("ed");
        let peer = dir.path().join("peer");
        for (root, text) in [(&local, "Local policy"), (&peer, "Remote policy")] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("ED.md"), text).unwrap();
        }
        exchange(&local, Some(exchange(&peer, None).unwrap().0)).unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.definitions = Some(Definitions::open(local.clone()));
            s.session.get_mut().set_skills_root(local.join("skills"));
            s.toggle(Panel::Ed, tx);
            s.chat_paste("/ed conflicts");
            s.chat_key(K::Enter, Mods::CONTROL, tx);
            assert!(s.chat.reference().is_some());
            s.chat_key(K::Esc, Mods::NONE, tx);
            s.chat_paste("/ed resolve ED.md");
            s.chat_key(K::Enter, Mods::CONTROL, tx);
            assert!(s.definitions.as_ref().unwrap().conflicts().unwrap().is_empty());
            assert!(s.chat.0.as_ref().unwrap().chats.active.thread.messages.is_empty());
        });
        assert_eq!(std::fs::read_to_string(local.join("ED.md")).unwrap(), "Local policy");
    }

    #[test]
    fn local_commands_never_create_messages_or_search_their_own_query() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.definitions = Some(Definitions::open(dir.path().join("ed")));
            s.toggle(Panel::Ed, tx);
            let submit = |s: &mut Workspace, tx: &mut Tx, input: &str| {
                s.chat_paste(input);
                s.chat_key(K::Enter, Mods::CONTROL, tx);
            };
            for input in ["/", "$", "/ed", "/ed reload", "/ed skills"] {
                submit(s, tx, input);
                let side = s.chat.0.as_ref().unwrap();
                assert!(side.prompt.buffer.text().is_empty());
                assert!(side.chats.store.summaries().unwrap().is_empty());
                if matches!(input, "$" | "/ed skills") {
                    let Screen::Skills { entries, selected, .. } = &side.screen else { panic!() };
                    assert!(entries[*selected].1.starts_with("$consistency "));
                    assert!(entries.iter().any(|entry| entry.1.starts_with("$help ")));
                    s.chat_key(K::Esc, Mods::NONE, tx);
                } else {
                    assert!(!side.chats.active.notice.is_empty());
                }
            }
            s.chat
                .0
                .as_mut()
                .unwrap()
                .chats
                .store
                .save(&mut Thread {
                    messages: vec![Message::new(Role::Assistant, "第三章  結び")],
                    ..Default::default()
                })
                .unwrap();
            submit(s, tx, "/search");
            let Screen::Find(search) = &s.chat.0.as_ref().unwrap().screen else { panic!() };
            assert!(search.all && search.query.is_empty());
            s.chat_key(K::Esc, Mods::NONE, tx);
            submit(s, tx, "/search 第三章  結び");
            let side = s.chat.0.as_ref().unwrap();
            let Screen::Find(search) = &side.screen else { panic!() };
            assert_eq!(search.input.cmd, "第三章  結び");
            assert_eq!(search.hits.len(), 1);
            assert!(side.chats.active.thread.draft.is_empty());
            assert!(side.chats.active.thread.messages.is_empty() && !side.chats.active.running());
            tx.instant();
        });
        rt.frame(0.02);
        assert!(rt.find("hit-0").is_some());
    }

    #[test]
    fn unknown_commands_and_failed_reload_keep_the_input() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.definitions = Some(Definitions::open(dir.path().join("ed")));
            write(dir.path().join("ed/ED.md"), "").unwrap();
            s.toggle(Panel::Ed, tx);
            for input in ["/ed reload", "/handoff", "/help", "/se", "$unknown", "/ed restore"] {
                let side = s.chat.0.as_mut().unwrap();
                side.clear_command();
                s.chat_paste(input);
                s.chat_key(K::Enter, Mods::CONTROL, tx);
                let side = s.chat.0.as_ref().unwrap();
                assert_eq!(side.prompt.buffer.text(), input);
                assert!(
                    side.chats.active.thread.messages.is_empty() && !side.chats.active.running()
                );
                assert!(!side.chats.active.notice.is_empty());
            }
        });
    }

    #[test]
    fn global_search_previews_chat_without_switching_ed_until_enter() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("session.sqlite");
        let session = Session::open_locked(&file, vec![dir.path().to_owned()], |_| {}).unwrap();
        let mut rt = app(session, file, None).headless_runtime((1200., 720.), Env::new(false, 1.));
        rt.frame(0.);
        rt.update(|s, tx| {
            s.show_ed(tx);
            let chat = s.chat.0.as_mut().unwrap();
            chat.chats
                .store
                .save(&mut Thread {
                    document: chat.chats.document.clone(),
                    draft: "reply".into(),
                    messages: vec![
                        Message::new(Role::User, "question"),
                        Message::new(Role::Assistant, "a needle"),
                    ],
                    ..Default::default()
                })
                .unwrap();
            chat.insert("pending");
            chat.save();
            s.focus_editor(tx);
            s.changed(tx);
        });
        for key in [Key::Escape, Key::Text(" /".into())] {
            rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        }
        rt.key(KeyEvent {
            key: Key::Tab,
            mods: rune::Mods { shift: true, ..rune::Mods::NONE },
        });
        rt.frame(0.1);
        assert_eq!(
            untitled_presentation::search_filter(
                rt.state.session.get_mut().active().search_filter()
            ),
            "Chat"
        );
        rt.key(KeyEvent {
            key: Key::Text("needle".into()),
            mods: rune::Mods::NONE,
        });
        tests::finish_search(&mut rt);
        assert!(!rt.state.chat_focused);
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "pending");
        assert!(rt.find("file-overlay").unwrap().0 < rt.find("prompt").unwrap().0);
        assert!(rt.find("search-message").is_some());
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("question")));
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("a needle")));
        rt.update(|s, tx| {
            let result = s.session.get_mut().active().search_chat().unwrap();
            s.quote_search(tx);
            s.quote_search(tx);
            assert!(!s.chat_focused);
            assert_eq!(s.session.get_mut().active().search_chat(), Some(result));
            let chat = s.chat.0.as_ref().unwrap();
            let draft = chat.prompt.buffer.text();
            assert!(draft.starts_with("pending\n"));
            let link = Uri::Chat(result.0, Some(result.1)).markdown("Ed › question");
            assert_eq!(draft.matches(&format!("{link}\n\n> a needle\n\n")).count(), 2);
            assert_eq!(draft, chat.chats.active.thread.draft);
        });
        rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods::NONE });
        rt.frame(0.1);
        assert!(rt.state.chat_focused);
        assert!(!rt.state.session.get_mut().active().global_search());
        let Screen::Read { position, editor, .. } = &rt.state.chat.0.as_ref().unwrap().screen
        else {
            panic!()
        };
        assert_eq!(*position, 1);
        assert_eq!(editor.buffer.primary_range(), 2..8);
        tests::panel_key(&mut rt, 'e');
        assert!(rt.state.chat_focused && rt.find("prompt").is_some());
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "reply");
    }

    #[test]
    fn chat_links_target_the_reader_or_the_whole_conversation() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.show_ed(tx);
            assert!(s.chat_link().is_err());
            let chat = s.chat.0.as_mut().unwrap();
            chat.insert("pending");
            chat.save();
            let id = chat.chats.active.thread.id;
            let conversation = Uri::Chat(id, None);
            assert_eq!(s.chat_link().unwrap(), conversation.markdown(&format!("Ed › Chat {id}")));
            let chat = s.chat.0.as_mut().unwrap();
            chat.chats
                .active
                .thread
                .messages
                .push(Message::new(Role::User, "question\nmore"));
            chat.chats.active.persist(&mut chat.chats.store);
            let message = Uri::Chat(id, Some(0));
            s.open_uri_chat(id, Some(0), tx);
            assert_eq!(s.chat_link().unwrap(), message.markdown("Ed › question"));
            s.chat
                .0
                .as_mut()
                .unwrap()
                .chats
                .store
                .set_title(id, "New title", true)
                .unwrap();
            s.open_uri_chat(id, Some(1), tx);
            assert_eq!(s.chat.0.as_ref().unwrap().chats.active.notice, "Message not found");
            assert_eq!(s.chat_link().unwrap(), message.markdown("Ed › New title"));
            s.open_uri_chat(id, None, tx);
            assert_eq!(s.chat_link().unwrap(), conversation.markdown("Ed › New title"));
            assert_eq!(s.chat.prompt().unwrap().buffer.text(), "pending");
            let chat = s.chat.0.as_mut().unwrap();
            chat.chats
                .active
                .thread
                .messages
                .push(Message::new(Role::Assistant, message.markdown("Source")));
            s.changed(tx);
        });
        rt.frame(0.05);
        rt.frame(0.3);
        rt.click_by_role("link", "Source");
        rt.frame(0.05);
        assert!(matches!(
            rt.state.chat.0.as_ref().unwrap().screen,
            Screen::Read { position: 0, .. }
        ));
    }

    #[test]
    fn draft_edits_keep_the_last_reported_usage() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let side = s.chat.0.as_mut().unwrap();
            side.insert("draft");
            side.save();
            side.chats.record_usage(side.chats.active.thread.id, Some(0.8));
        });
        rt.frame(0.02);
        rt.key(KeyEvent {
            key: Key::Text("続き".into()),
            mods: rune::Mods::NONE,
        });
        rt.frame(0.02);
        assert_eq!(rt.state.chat.0.as_ref().unwrap().chats.active.thread.draft, "draft続き");
        let elements = rt.elements();
        let meter = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("chat-usage"))
            .unwrap();
        assert_eq!(meter.label.as_deref(), Some("Last response: ≈80% of context"));
    }

    #[test]
    fn search_opens_exact_matches_and_keeps_queries_out_of_drafts() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let chat = s.chat.0.as_mut().unwrap();
            chat.chats
                .store
                .save(&mut Thread {
                    messages: vec![Message::new(Role::Assistant, "古い猫")],
                    ..Default::default()
                })
                .unwrap();
            chat.chats
                .active
                .thread
                .messages
                .push(Message::new(Role::User, "猫と猫"));
            chat.insert("pending");
            chat.save();
            tx.instant();
        });
        rt.frame(0.02);
        let (x, y) = rt.find("chat-usage").unwrap();
        let (px, py) = rt.find("prompt").unwrap();
        assert!(x > px && (y - py).abs() < 1.);
        rt.key(KeyEvent {
            key: Key::Tab,
            mods: rune::Mods { shift: true, ..rune::Mods::NONE },
        });
        rt.frame(0.02);
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.focused && e.key.as_deref() == Some("chat-usage"))
        );
        rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
        rt.frame(0.02);
        assert!(rt.state.chat_focused);
        let (x, y) = rt.find("Search chat (Ctrl+Shift+F)").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        assert!(rt.find("chat-usage").is_none());
        rt.key(KeyEvent {
            key: Key::Text("猫".into()),
            mods: rune::Mods::NONE,
        });
        rt.frame(0.02);
        let field = rt.find("prompt").unwrap().1;
        assert!(rt.find("Close search").unwrap().1 < field);
        assert!(field < rt.find("hit-0").unwrap().1);
        let mut tx = Tx::default();
        let s = &mut rt.state;
        let side = s.chat.0.as_ref().unwrap();
        let Screen::Find(search) = &side.screen else { panic!() };
        assert_eq!(search.hits.len(), 1);
        assert_eq!(side.chats.active.thread.draft, "pending");
        s.chat_key(K::Enter, Mods::NONE, &mut tx);
        s.chat_key(K::Char('n'), Mods::NONE, &mut tx);
        let Screen::Read { editor, .. } = &s.chat.0.as_ref().unwrap().screen else { panic!() };
        assert_eq!(editor.buffer.primary_range(), 6..9);
        s.chat_key(K::Esc, Mods::NONE, &mut tx);
        s.chat_key(K::Tab, Mods::NONE, &mut tx);
        s.chat_key(K::Down, Mods::NONE, &mut tx);
        s.chat_key(K::Enter, Mods::NONE, &mut tx);
        let Screen::Read { editor, .. } = &s.chat.0.as_ref().unwrap().screen else { panic!() };
        assert_eq!(editor.buffer.text(), "古い猫");
        assert_eq!(editor.buffer.primary_range(), 6..9);
    }

    #[test]
    fn message_times_use_local_calendar_days() {
        let now = "2027-01-01T01:00:00+09:00[Asia/Tokyo]"
            .parse::<ZonedDateTime>()
            .unwrap();
        let label = |utc: &str| {
            let time = utc
                .parse::<Timestamp>()
                .unwrap()
                .to_zoned_datetime(now.time_zone().clone());
            message_time(&time, &now)
        };
        assert_eq!(label("2026-12-31T15:59:01Z"), "Just now");
        assert_eq!(label("2026-12-31T15:59:00Z"), "1 min ago");
        assert_eq!(label("2026-12-31T15:00:00Z"), "Today 00:00");
        assert_eq!(label("2026-12-31T14:59:59Z"), "Yesterday 23:59");
        assert_eq!(label("2026-12-29T15:04:00Z"), "2026-12-30 00:04");
        let later = "2027-02-01T01:00:00+09:00[Asia/Tokyo]"
            .parse::<ZonedDateTime>()
            .unwrap();
        assert_eq!(message_time(&now, &later), "01-01 01:00");
    }

    #[test]
    fn copy_buttons_preserve_markdown_and_exclude_the_draft() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let chat = s.chat.0.as_mut().unwrap();
            chat.chats.active.thread.messages =
                vec![Message::new(Role::User, "**猫**"), Message::new(Role::Assistant, "`犬`\n")];
            chat.insert("unsent");
            chat.save();
            tx.instant();
        });
        for (key, expected) in [
            ("copy-message-0", "**猫**"),
            ("copy-message-1", "`犬`\n"),
            ("copy-chat", "## You\n\n**猫**\n\n## Ed\n\n`犬`\n"),
        ] {
            rt.frame(0.02);
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.02);
            assert_eq!(rt.state.register, [expected]);
        }
        for (name, expected) in
            [("copy-chat-message", "`犬`\n"), ("copy-chat", "## You\n\n**猫**\n\n## Ed\n\n`犬`\n")]
        {
            for key in
                [Key::Escape, Key::Escape, Key::Escape, Key::Text(format!(":{name}")), Key::Enter]
            {
                rt.key(KeyEvent { key, mods: rune::Mods::NONE });
                rt.frame(0.02);
            }
            assert_eq!(rt.state.register, [expected]);
        }
    }

    #[test]
    fn long_history_builds_only_the_window_around_the_latest_messages() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let chat = s.chat.0.as_mut().unwrap();
            let messages = &mut chat.chats.active.thread.messages;
            messages.resize(500, Message::new(Role::Assistant, "reply"));
            messages.push(Message::new(Role::User, "long line\n".repeat(1000)));
            tx.instant();
        });
        for _ in 0..5 {
            rt.frame(0.02);
        }
        assert!(rt.find("copy-message-500").is_some());
        assert!(rt.find("copy-message-0").is_none());
        assert!(rt.state.chat.0.as_ref().unwrap().replies.borrow().len() < 100);
        assert!(
            rt.elements()
                .iter()
                .filter(|e| e.text.as_deref() == Some("long line"))
                .count()
                < 100
        );
    }

    #[test]
    fn reader_wheel_preserves_selection_until_keyboard_navigation() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let chat = s.chat.0.as_mut().unwrap();
            chat.screen = Screen::Read {
                position: 0,
                search: None,
                editor: Box::new(Editor::from_text(
                    (0..40).map(|i| format!("line{i}\n")).collect(),
                )),
            };
            tx.instant();
        });
        rt.frame(0.02);
        for _ in 0..2 {
            rt.wheel_event(WheelEvent::new(0., -11.).at(560., 180.).precise(true));
            rt.frame(0.02);
        }
        let chat = rt.state.chat.0.as_ref().unwrap();
        assert_eq!(chat.scroll_top, Some(1));
        let Screen::Read { editor, .. } = &chat.screen else { panic!() };
        assert_eq!(editor.buffer.head(), 0);
        rt.key(KeyEvent { key: Key::Down, mods: rune::Mods::NONE });
        rt.frame(0.02);
        assert_eq!(rt.state.chat.0.as_ref().unwrap().scroll_top, None);
    }

    #[test]
    fn history_and_search_reopen_the_exact_scratch_and_leave_missing_documents_read_only() {
        use untitled_app::editor::session::LastTab;
        let dir = tempdir().unwrap();
        let file = dir.path().join("session.sqlite");
        let mut session = Session::restore(&file).unwrap();
        session.new_scratch();
        let id = session.active().persistent_document_id().unwrap().to_owned();
        let mut store = Store::open(&path(&file)).unwrap();
        let mut parent = Thread {
            document: Some(id.clone()),
            draft: "親の下書き".into(),
            messages: vec![Message::new(Role::User, "構想メモ")],
            ..Default::default()
        };
        store.save(&mut parent).unwrap();
        let child = store.handoff(&parent, "親", "子\n概要".into()).unwrap();
        drop(store);
        session.close_tab(&file, LastTab::NewScratch).unwrap();
        drop(session);
        let mut session = Session::restore(&file).unwrap();
        session.active().replace(0, 0, "別の原稿");
        let mut rt = app(session, file, None)
            .headless_runtime((900., 540.), Env { system_dark: false, scale: 1. });
        let s = &mut rt.state;
        let tx = &mut Tx::default();
        s.toggle(Panel::Ed, tx);
        s.chat_paste("別の下書き");
        s.chat_key(K::Char('l'), Mods::CONTROL, tx);
        s.chat_key(K::Down, Mods::NONE, tx);
        s.chat_key(K::Enter, Mods::NONE, tx);
        assert_eq!(s.chat.0.as_ref().unwrap().chats.active.thread.id, child.id);
        assert_eq!(s.session.get_mut().active().persistent_document_id(), Some(id.as_str()));
        s.close(1, LastTab::NewScratch, tx);
        s.show_ed(tx);
        assert_eq!(s.chat.prompt().unwrap().buffer.text(), "別の下書き");
        s.chat_command(GuiCommand::FindChats, tx);
        s.chat_paste("構想メモ");
        s.chat_key(K::Enter, Mods::NONE, tx);
        s.chat_key(K::Tab, Mods::NONE, tx);
        assert_eq!(s.chat.prompt().unwrap().buffer.text(), "親の下書き");
        assert_eq!(s.session.get_mut().active().persistent_document_id(), Some(id.as_str()));
        s.session.get_mut().panes.select(0);
        s.chat_follow();
        assert_eq!(s.chat.prompt().unwrap().buffer.text(), "別の下書き");
        let side = s.chat.0.as_mut().unwrap();
        let mut missing = Thread {
            document: Some("missing".into()),
            draft: "古い依頼".into(),
            ..Default::default()
        };
        side.chats.store.save(&mut missing).unwrap();
        side.open_thread(s.session.get_mut(), missing.id, None, tx);
        s.chat_paste("送らない");
        s.chat_command(GuiCommand::SendChat, tx);
        let side = s.chat.0.as_mut().unwrap();
        assert!(side.chats.detached());
        assert_eq!(side.chats.active.thread, missing);
        assert_eq!(s.session.get_mut().active().buffer.text(), "別の原稿");
        side.open_thread(s.session.get_mut(), parent.id, Some(child.id), tx);
        assert_eq!(s.session.get_mut().tabs.len(), 2);
        assert_eq!(s.session.get_mut().active().persistent_document_id(), Some(id.as_str()));
        s.session.get_mut().panes.select(0);
        s.chat_follow();
        assert_eq!(s.chat.prompt().unwrap().buffer.text(), "別の下書き");
    }

    #[test]
    fn project_tabs_share_the_selected_chat_but_not_the_request_target() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("session.sqlite");
        let root = dir.path().join("book");
        let other = dir.path().join("other");
        create_dir_all(root.join("part")).unwrap();
        create_dir_all(&other).unwrap();
        let relative = Path::new("part").join("draft.md");
        let path = root.join(&relative);
        write(&path, "first").unwrap();
        let session = Session::open_locked(&file, vec![path], |_| {}).unwrap();
        let mut rt = app(session, file, None).headless_runtime((1100., 720.), Env::new(false, 1.));
        let s = &mut rt.state;
        let tx = &mut Tx::default();
        s.show_ed(tx);
        s.chat_paste("old file draft");
        let old = s.chat.0.as_ref().unwrap().chats.active.thread.id;
        s.session.get_mut().open_folder(&root).unwrap();
        s.chat_follow();
        let target = s.chat.0.as_ref().unwrap().target.as_deref().unwrap();
        assert_eq!(target, relative.to_str().unwrap());
        assert!(s.chat.prompt().unwrap().buffer.text().is_empty());
        s.chat_paste("project draft");
        let first = s.chat.0.as_ref().unwrap().chats.active.thread.id;
        s.session.get_mut().new_scratch();
        s.chat_follow();
        let side = s.chat.0.as_ref().unwrap();
        assert_eq!(side.target, Some(s.session.get_mut().active().title()));
        assert_eq!(side.prompt.buffer.text(), "project draft");
        s.chat_command(GuiCommand::NewChat, tx);
        s.chat_paste("second draft");
        let side = s.chat.0.as_mut().unwrap();
        side.open_thread(s.session.get_mut(), first, None, tx);
        s.session.get_mut().open_folder(&other).unwrap();
        s.chat_follow();
        assert!(s.chat.prompt().unwrap().buffer.text().is_empty());
        s.session.get_mut().open_folder(&root).unwrap();
        s.chat_follow();
        assert_eq!(s.chat.prompt().unwrap().buffer.text(), "project draft");
        let side = s.chat.0.as_mut().unwrap();
        side.open_thread(s.session.get_mut(), old, None, tx);
        s.chat_follow();
        let side = s.chat.0.as_ref().unwrap();
        assert_eq!(side.chats.active.thread.draft, "old file draft");
        assert!(side.chats.detached());
    }

    #[test]
    fn drafts_follow_tabs_and_restore_the_selected_conversation() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("session.sqlite");
        let mut session = Session::restore(&file).unwrap();
        session.new_scratch();
        let editor = session.active();
        editor.replace(0, 0, "猫と犬");
        editor.set_external_selection(0..3);
        let mut rt = app(session, file, None)
            .headless_runtime((900., 540.), Env { system_dark: false, scale: 1. });
        let s = &mut rt.state;
        s.chat_open();
        let chat = s.chat.0.as_mut().unwrap();
        chat.insert("first");
        chat.quote(s.session.get_mut().active());
        chat.save();
        let first = chat.chats.active.thread.id;
        chat.resume(Thread {
            document: chat.chats.document.clone(),
            ..Default::default()
        });
        chat.insert("second");
        chat.save();
        assert!(!s.chat.can_leave_prompt(first));
        let chat = s.chat.0.as_mut().unwrap();
        chat.resume(chat.chats.store.load(first).unwrap());
        assert!(s.chat.can_leave_prompt(first));
        s.chat.0.as_mut().unwrap().history();
        assert!(!s.chat.can_leave_prompt(first));
        s.session.get_mut().new_scratch();
        s.chat_follow();
        assert!(s.chat.0.as_ref().unwrap().prompt.buffer.text().is_empty());
        s.session.get_mut().panes.select(0);
        s.chat_follow();
        assert_eq!(s.chat.0.as_ref().unwrap().prompt.buffer.text(), "first\n> 猫\n");
        s.chat = Chat::default();
        s.chat_open();
        assert_eq!(s.chat.0.as_ref().unwrap().prompt.buffer.text(), "second");
    }
}
