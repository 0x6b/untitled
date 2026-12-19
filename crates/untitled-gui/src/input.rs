use std::{env::var, mem::take};

use arboard::Clipboard;
use crossterm::event::ModifierKeyCode;
use inline_images::paste;
use io::Error;
use rune::{Clause, Ime, Key, KeyEvent, PhysicalKeyCode};
use untitled_core::editor::InputOrigin;

use super::*;
use crate::sidebar::file_path;

#[derive(Default, PartialEq)]
pub(super) enum ShiftTap {
    #[default]
    Idle,
    Armed,
    Cancelled,
}

pub(super) fn copy(clipboard: &mut RichClipboard, value: String, tx: &mut Tx) {
    if clipboard.copy(&value).is_err() {
        tx.copy(value);
    }
}

impl Workspace {
    pub fn reading(&self) -> bool {
        let session = self.session.borrow();
        !session.tabs.is_empty()
            && session.tabs[session.panes.active()].reading
            && !self.chat_focused
            && !self.browser_focused
            && !self.terminal.borrow().focused()
    }

    pub fn composing(&self) -> bool {
        !self.preedit.is_empty() || self.browser.composing() || self.terminal.borrow().composing()
    }

    pub fn focus_editor(&mut self, tx: &mut Tx) {
        self.chat_focused = false;
        self.browser_focused = false;
        self.browser.blur();
        self.terminal.get_mut().blur();
        self.preedit.clear();
        self.preedit_clause = None;
        self.suggestion_composing(false);
        tx.blur();
    }

    pub fn close(&mut self, index: usize, last: LastTab, tx: &mut Tx) {
        if !self.chat_flush() {
            self.session.get_mut().active().msg = "Chat not saved".into();
            return;
        }
        let session = self.session.get_mut();
        session.tabs[index].finish_image_label(false);
        let id = session.tabs[index].buffer.document_id().clone();
        if let Err(e) = session.close_tab_at(index, &self.file, last) {
            session.active().msg = e.to_string();
        } else {
            self.tab_order.remove(&id);
            self.reviews.get_mut().remove(&id);
            if session.tabs.is_empty() {
                tx.quit();
            } else {
                self.focus_editor(tx);
            }
        }
    }

    pub fn toggle(&mut self, panel: Panel, tx: &mut Tx) {
        if panel == Panel::Preview {
            let ed = self.session.get_mut().active();
            if !ed.reading && (!ed.mode().is_editing() || ed.has_japanese_preedit()) {
                return;
            }
            ed.reading = !ed.reading;
            self.previews.get_mut().prefix = false;
            self.previews.get_mut().editor_position = None;
            return;
        }
        self.panels.reset();
        match panel {
            Panel::Outline => self.panels.outline = !self.panels.outline,
            Panel::Files => {
                self.panels.files = !self.panels.files;
                if self.panels.files && file_path(self.session.get_mut().active()).is_some() {
                    self.focus_editor(tx);
                    self.session.get_mut().active().cancel_japanese();
                    self.browser_focused = true;
                } else if self.browser_focused {
                    self.focus_editor(tx);
                }
            }
            Panel::Ed if self.panels.ed => {
                self.panels.ed = false;
                if self.chat_focused {
                    self.focus_editor(tx);
                }
            }
            Panel::Ed => self.show_ed(tx),
            Panel::Preview => unreachable!(),
        }
    }

    pub(super) fn gui(&mut self, command: GuiCommand, tx: &mut Tx) {
        self.gui_command(command, "", tx);
    }

    fn gui_command(&mut self, command: GuiCommand, arg: &str, tx: &mut Tx) {
        use GuiCommand::*;
        let session = self.session.get_mut();
        match command {
            MoveTab => match arg.parse::<usize>() {
                Ok(n) if (1..=session.tabs.len()).contains(&n) => self.move_tab(None, n - 1),
                _ => {
                    session.active().msg = format!("Use :move-tab N (1 to {})", session.tabs.len());
                }
            },
            CloseOthers | CloseAll | CopyPath | CopyRelative | RevealFile => {
                let i = session.panes.active();
                self.tab_command(command, i, tx);
            }
            CopyCode => {
                let ed = session.active();
                if let Some(code) = ed.code_at_cursor() {
                    tx.copy(code);
                } else {
                    ed.msg = "No code block at cursor".into();
                }
            }
            CopyImage | CopyLink | CopyImagePath => {
                let ed = session.active();
                match ed.link_at(ed.buffer.head()) {
                    Some((address, true)) if command == CopyImage => self.copy_image(&address),
                    Some((address, image)) if image == (command != CopyLink) => tx.copy(address),
                    _ => ed.msg = "No matching link or image at cursor".into(),
                }
            }
            SubmitBrowser => self.submit_browser_field(),
            AcceptReview | DeclineReview => {
                let ed = session.active();
                if !self.terminal.get_mut().visible()
                    && (ed.reading
                        || self
                            .reviews
                            .get_mut()
                            .get_mut(ed.buffer.document_id())
                            .is_some_and(|review| review.follow_cursor(ed.buffer.head()).is_some()))
                {
                    self.decide_review(command == AcceptReview);
                }
            }
            NewChat | ListChats | FindChat | FindChats | SendChat | StopChat | CopyChat
            | CopyMessage | ReadChat => {
                self.show_ed(tx);
                self.chat_command(command, tx);
            }
            SortFiles | FilePreview | FilterFiles | OpenFolder => {
                if file_path(session.active()).is_none() {
                    session.active().msg = "Files requires a file-backed tab".into();
                    return;
                }
                self.focus_editor(tx);
                self.panels.files = true;
                self.panels.reset();
                self.browser_focused = true;
                self.changed(tx);
                self.file_command(command);
            }
            Chat => self.toggle(Panel::Ed, tx),
            Quote => self.quote_in_ed(tx),
            ToggleFiles => self.toggle(Panel::Files, tx),
            ToggleOutline => self.toggle(Panel::Outline, tx),
            TogglePreview => self.toggle(Panel::Preview, tx),
            OpenPreview => {
                let ed = session.active();
                if let Err(e) = self.previews.get_mut().open(ed).and_then(open_external) {
                    ed.msg = format!("Preview: {e}");
                }
            }
            ToggleTerminal => {
                self.chat_focused = false;
                self.browser_focused = false;
                self.toggle_terminal();
            }
            Browser => {
                let tab = session.panes.active();
                self.focus_browser_field(tab);
            }
            ReopenClosedTab => match session.reopen_closed_tab() {
                Ok(true) => self.focus_editor(tx),
                Ok(false) => session.active().msg = "No closed tabs".into(),
                Err(e) => session.active().msg = e.to_string(),
            },
            ToggleSuggestions => {
                self.nes.clear();
                session.nes_enabled = !session.nes_enabled;
                session.active().msg = if session.nes_enabled {
                    "NES sends open tabs to OpenAI and saves a local plaintext log"
                } else {
                    "NES off"
                }
                .into();
            }
            ToggleImeDecisions => {
                self.prediction.cancel_lookup();
                session.ime_decisions = !session.ime_decisions;
                session.active().msg = if !session.ime_decisions {
                    "IME predictions: local only"
                } else if var("OPENAI_API_KEY").is_ok_and(|k| !k.trim().is_empty()) {
                    "IME predictions: OpenAI Decisions on"
                } else {
                    "Decisions on, using local predictions until OPENAI_API_KEY is set"
                }
                .into();
            }
            ToggleInputOrigins => {
                session.show_input_origins = !session.show_input_origins;
                session.active().msg = if session.show_input_origins {
                    "Input origins: orange–violet = paste, blue–teal = review"
                } else {
                    "Input origins hidden"
                }
                .into();
            }
            ZoomIn => self.zoom(1),
            ZoomOut => self.zoom(-1),
            ClipboardPaste => {
                self.before_suggestion_input();
                paste(self.session.get_mut().active());
            }
            Lint | ToggleReview | NextReview | PreviousReview => {
                self.review_command(command);
            }
        }
    }

    pub fn modifiers(&mut self, m: rune::Mods, tx: &mut Tx) {
        if self.lightbox.is_some() || self.composing() || self.reading() {
            self.shift_tap = ShiftTap::Idle;
            return;
        }
        let ed = if self.chat_focused {
            self.chat.prompt_mut()
        } else if self.browser_focused {
            self.browser.editing_filter.as_deref_mut()
        } else if self.terminal.get_mut().focused() {
            None
        } else {
            Some(self.session.get_mut().active())
        };
        let Some(ed) = ed.filter(|e| e.japanese_enabled()) else {
            self.shift_tap = ShiftTap::Idle;
            return;
        };
        if m.shift {
            if m.alt || m.ctrl || m.cmd || m.logo {
                self.shift_tap = ShiftTap::Cancelled;
            } else if self.shift_tap == ShiftTap::Idle {
                self.shift_tap = ShiftTap::Armed;
            }
            return;
        }
        let tap = take(&mut self.shift_tap) == ShiftTap::Armed && m == rune::Mods::NONE;
        if ed.japanese_shift_released()
            || tap && ed.japanese_key(K::Modifier(ModifierKeyCode::LeftShift), Mods::NONE)
        {
            self.changed(tx);
        }
    }

    pub fn ime(&mut self, ev: &Ime, tx: &mut Tx) -> bool {
        if self.lightbox.is_some() || self.reading() {
            return true;
        }
        if self.terminal.get_mut().focused() {
            return self.terminal.get_mut().ime(ev);
        }
        if self.browser_focused {
            return self.browser.ime(ev);
        }
        if !self.chat_focused
            && matches!(self.session.get_mut().active().mode(), Mode::Normal | Mode::Select)
        {
            return false;
        }
        match ev {
            Ime::Preedit(text, selection, clauses) => {
                if !self.chat_focused && !text.is_empty() {
                    self.session.get_mut().active().cancel_japanese();
                }
                self.preedit_clause = clauses
                    .iter()
                    .find(|c| c.is_target())
                    .map(Clause::range)
                    .or_else(|| selection.map(|(a, b)| a.min(b)..a.max(b)))
                    .filter(|r| !r.is_empty() && text.get(r.clone()).is_some());
                self.preedit.clone_from(text);
                self.suggestion_composing(!text.is_empty());
            }
            Ime::Commit(text) => {
                let composing = !self.preedit.is_empty();
                self.preedit.clear();
                self.preedit_clause = None;
                self.suggestion_composing(false);
                if text.is_empty() {
                    self.changed(tx);
                    return true;
                }
                if self.chat_focused {
                    self.chat_paste(text);
                    self.changed(tx);
                    return true;
                }
                self.before_suggestion_input();
                let ed = self.session.get_mut().active();
                if !composing && ed.japanese_active_clause().is_some() {
                    return true;
                }
                if ed.mode() == Mode::Insert
                    && !composing
                    && let Some(c) = text.chars().next().filter(|c| c.len_utf8() == text.len())
                {
                    ed.key_with_register(K::Char(c), &mut self.register);
                } else if ed.mode() == Mode::Insert {
                    let range = ed.buffer.primary_range();
                    ed.replace_with_origin(range.start, range.end, text, Some(InputOrigin::Typed));
                } else {
                    let pos = ed.prompt_pos();
                    ed.prompt_replace(pos..pos, text);
                }
                self.changed(tx);
            }
            Ime::Disabled => {
                self.preedit.clear();
                self.preedit_clause = None;
                self.suggestion_composing(false);
            }
            _ => return false,
        }
        if self.preedit.is_empty() && self.deferred_disk.is_some() {
            self.changed(tx);
        }
        true
    }

    pub fn answer_reload(&mut self, discard: bool, tx: &mut Tx) {
        if self.session.get_mut().active().pending() == Pending::Reload {
            self.input(K::Char(if discard { 'y' } else { 'n' }), Mods::NONE, tx);
            self.changed(tx);
        }
    }

    pub fn physical_input(&mut self, ev: &rune::PhysicalInput, tx: &mut Tx) -> bool {
        use rune::PhysicalInput;
        let PhysicalInput::Key { key, mods, pressed: true, repeat, .. } = ev else {
            return false;
        };
        if !cfg!(feature = "ime") || *mods != rune::Mods::NONE || self.terminal.get_mut().focused()
        {
            return false;
        }
        let alias = match key {
            PhysicalKeyCode::Lang2 => 13,
            PhysicalKeyCode::Lang1 | PhysicalKeyCode::KanaMode | PhysicalKeyCode::Hiragana => 14,
            _ => return false,
        };
        *repeat || self.key(&KeyEvent { key: Key::Function(alias), mods: *mods }, tx)
    }

    pub fn key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.lightbox.is_some() {
            if ev.key == Key::Escape {
                self.lightbox = None;
                tx.instant();
            }
            return true;
        }
        if self.shift_tap == ShiftTap::Armed {
            self.shift_tap = ShiftTap::Cancelled;
        }
        if self.editor_menu.is_some() || self.composing() {
            return false;
        }
        if self.session.get_mut().active().pending() == Pending::Reload {
            let discard =
                ev.mods == rune::Mods::NONE && matches!(&ev.key, Key::Text(value) if value == "y");
            self.answer_reload(discard, tx);
            return true;
        }
        if ev.is_command('v')
            && !ev.mods.shift
            && !(ev.mods.ctrl
                && !self.chat_focused
                && !self.browser_focused
                && !self.terminal.get_mut().focused()
                && (self.session.get_mut().active().mode() == Mode::Files
                    || self.session.get_mut().active().pending() == Pending::Window))
            || ev.is_command('c') && self.reading()
        {
            return false;
        }
        self.keyboard_motion(&ev.key, tx.key_repeat());
        let mut mods = Mods::NONE;
        mods.set(Mods::SUPER, ev.mods.logo);
        mods.set(Mods::CONTROL, ev.mods.ctrl || ev.mods.cmd && !cfg!(target_os = "macos"));
        mods.set(Mods::ALT, ev.mods.alt);
        mods.set(Mods::SHIFT, ev.mods.shift);
        let key = match &ev.key {
            Key::Command(c) => K::Char(*c),
            Key::Text(s) => {
                for c in s.chars() {
                    self.input(K::Char(c), mods, tx);
                }
                self.changed(tx);
                return true;
            }
            Key::Function(n) => K::F(*n),
            Key::Escape => K::Esc,
            Key::Enter => K::Enter,
            Key::Tab if mods == Mods::SHIFT => K::BackTab,
            Key::Tab => K::Tab,
            Key::Backspace => K::Backspace,
            Key::Delete => K::Delete,
            Key::Insert => K::Insert,
            Key::Left => K::Left,
            Key::Right => K::Right,
            Key::Up => K::Up,
            Key::Down => K::Down,
            Key::PageUp => K::PageUp,
            Key::PageDown => K::PageDown,
            Key::Home => K::Home,
            Key::End => K::End,
            _ => return false,
        };
        if tx.key_repeat() && matches!(key, K::F(2 | 13 | 14)) {
            return true;
        }
        self.input(key, mods, tx);
        self.changed(tx);
        true
    }

    fn input(&mut self, key: K, mut mods: Mods, tx: &mut Tx) {
        use PrefixCommand::Gui;
        if matches!(key, K::Char('+' | '=' | '-')) {
            mods.remove(Mods::SHIFT);
        }
        let shortcut = if let K::Char(c) = key
            && mods == (Mods::CONTROL | Mods::SHIFT)
        {
            K::Char(c.to_ascii_lowercase())
        } else {
            key
        };
        let mut binding = PrefixCommand::shortcut(shortcut, mods);
        if let Some(Gui(
            cmd @ (GuiCommand::Chat | GuiCommand::ToggleFiles | GuiCommand::ToggleOutline),
        )) = binding
        {
            if self.terminal.get_mut().focused()
                || self.session.get_mut().active().pending() == Pending::Window
            {
                binding = None;
            } else {
                if !tx.key_repeat() {
                    self.gui(cmd, tx);
                }
                return;
            }
        }
        if self.chat_focused {
            self.chat_key(key, mods, tx);
            return;
        }
        if self.browser_focused {
            self.browser_key(key, mods, tx.key_repeat());
            return;
        }
        if mods == Mods::CONTROL
            && !self.terminal.get_mut().focused()
            && self.session.get_mut().active().pending() == Pending::Window
            && PrefixCommand::bound(Pending::Window, key).is_some()
        {
            binding = None;
        }
        if tx.key_repeat()
            && matches!(
                binding,
                Some(PrefixCommand::Builtin(Builtin::New) | Gui(GuiCommand::ReopenClosedTab))
            )
        {
            return;
        }
        if binding == Some(PrefixCommand::Builtin(Builtin::New))
            && !(mods == Mods::CONTROL && self.session.get_mut().active().mode() == Mode::Files)
        {
            self.focus_editor(tx);
            return self.session.get_mut().new_scratch();
        }
        if let Some(Gui(cmd @ (GuiCommand::ReopenClosedTab | GuiCommand::ToggleTerminal))) = binding
            && (cmd != GuiCommand::ToggleTerminal
                || self.terminal.get_mut().focused()
                || self.session.get_mut().active().japanese_active_clause().is_none())
        {
            return self.gui(cmd, tx);
        }
        if self.terminal.get_mut().focused() {
            self.terminal_key(key, mods);
            return;
        }
        let preview = self.session.get_mut().active().reading;
        if let Some(Gui(cmd @ (GuiCommand::AcceptReview | GuiCommand::DeclineReview))) = binding {
            if preview
                || matches!(self.session.get_mut().active().mode(), Mode::Normal | Mode::Select)
            {
                if !tx.key_repeat() {
                    self.gui(cmd, tx);
                }
                return;
            }
            binding = None; // Alt+D deletes a word in Insert mode.
        }
        if matches!(binding, Some(PrefixCommand::TabNumber(_))) && !self.tab_order.is_empty() {
            let tabs = self.displayed_tabs(&self.session.borrow());
            self.previews.get_mut().prefix = false;
            let session = self.session.get_mut();
            session.workspace_key(key, mods);
            session.panes.select(tabs[session.panes.active()]);
            return;
        }
        if preview && self.session.get_mut().active().mode() != Mode::Command {
            if matches!(binding, Some(PrefixCommand::TabNumber(_) | PrefixCommand::Workspace(_))) {
                self.previews.get_mut().prefix = false;
                if let Some(outcome) = self.session.get_mut().workspace_key(key, mods) {
                    self.finish(outcome, tx);
                }
            } else if take(&mut self.previews.get_mut().prefix) {
                match key {
                    K::Char('v') => self.toggle(Panel::Preview, tx),
                    K::Char('d') => self.gui(GuiCommand::ToggleReview, tx),
                    _ => (),
                }
            } else if let Some(Gui(
                cmd @ (GuiCommand::NextReview
                | GuiCommand::PreviousReview
                | GuiCommand::ZoomIn
                | GuiCommand::ZoomOut),
            )) = binding
            {
                self.gui(cmd, tx);
            } else if mods.is_empty() || mods == Mods::SHIFT {
                self.previews.get_mut().keyboard_scroll = matches!(
                    key,
                    K::Char('j' | 'k')
                        | K::Down
                        | K::Up
                        | K::PageDown
                        | K::PageUp
                        | K::Home
                        | K::End
                );
                match key {
                    K::Char(' ') => self.previews.get_mut().prefix = true,
                    K::Esc => self.toggle(Panel::Preview, tx),
                    K::Char(':') => {
                        let ed = self.session.get_mut().active();
                        ed.set_mode(Mode::Normal);
                        ed.key_with_register(key, &mut self.register);
                    }
                    K::Char('j') | K::Down => tx.scroll_by_f64("preview", None, Some(48.)),
                    K::Char('k') | K::Up => tx.scroll_by_f64("preview", None, Some(-48.)),
                    K::PageDown => tx.scroll_page("preview", 1),
                    K::PageUp => tx.scroll_page("preview", -1),
                    K::Home => tx.scroll_to_instant("preview", 0., 0.),
                    K::End => tx.scroll_to_bottom_instant("preview"),
                    _ => (),
                }
            }
            return;
        }
        if binding == Some(Gui(GuiCommand::SubmitBrowser)) {
            let ed = self.session.get_mut().active();
            if ed.ghosttext_connected && ed.mode().is_editing() {
                if !tx.key_repeat() {
                    self.gui(GuiCommand::SubmitBrowser, tx);
                }
                return;
            }
            binding = None;
        }
        self.session.get_mut().active().enable_palette_ime();
        if self.suggestion_key(key, mods, tx.key_repeat())
            || self.session.get_mut().japanese_key(key, mods)
        {
            return;
        }
        if let Some(Gui(cmd)) = binding {
            if cmd == GuiCommand::ToggleTerminal {
                // F12 belongs to the active Japanese clause until conversion finishes.
                return;
            }
            if matches!(cmd, GuiCommand::NextReview | GuiCommand::PreviousReview)
                && !matches!(self.session.get_mut().active().mode(), Mode::Normal | Mode::Select)
            {
                return;
            }
            return self.gui(cmd, tx);
        }
        let session = self.session.get_mut();
        if mods == Mods::SHIFT {
            mods = Mods::NONE;
        }
        if let Some(outcome) = session.workspace_key(key, mods) {
            return self.finish(outcome, tx);
        }
        if key == K::Char('s') && (mods == Mods::CONTROL || mods == Mods::SUPER) {
            session.builtin(Builtin::Write, "");
            return;
        }
        let ed = session.active();
        if key == K::Char('p') && mods == Mods::CONTROL && ed.mode() == Mode::Files {
            ed.toggle_preview();
            return;
        }
        if mods.is_empty() && ed.mode() == Mode::Command {
            if ed.palette_key(key, GuiCommand::NAMES) {
                return;
            }
            if key == K::Enter {
                let input = ed.cmd.trim();
                let (name, arg) = input.split_once(' ').unwrap_or((input, ""));
                if let Some(cmd) = GuiCommand::lookup(name)
                    && (arg.is_empty() || cmd == GuiCommand::MoveTab)
                {
                    let arg = arg.trim().to_owned();
                    ed.finish_command();
                    return self.gui_command(cmd, &arg, tx);
                }
            }
        }
        let clipboard = |request| match request {
            ClipboardRequest::Write(s) => {
                copy(&mut self.clipboard, s, tx);
                Ok(String::new())
            }
            ClipboardRequest::ReadMarkdown => self.clipboard.markdown(),
            ClipboardRequest::ReadText => {
                Clipboard::new().and_then(|mut c| c.get_text()).map_err(Error::other)
            }
        };
        if let Some(outcome) = session.editor_key(key, mods, &mut self.register, clipboard) {
            return self.finish(outcome, tx);
        }
        let pane = session.panes.focus();
        let ed = session.active();
        if !self.panes[pane].get_mut().map.move_cursor(ed, key) {
            ed.key_with_register(key, &mut self.register);
        }
    }

    pub(super) fn finish(&mut self, outcome: Outcome, tx: &mut Tx) {
        match outcome {
            Outcome::Gui(cmd) => self.gui(cmd, tx),
            Outcome::Close(last) => {
                let index = self.session.get_mut().panes.active();
                self.close(index, last, tx);
            }
            Outcome::QuitAll => tx.request_quit(),
            Outcome::OpenExternal(target) => {
                if let Err(e) = open_external(target) {
                    self.session.get_mut().active().msg = e.to_string();
                }
            }
            Outcome::Done => (),
        }
    }
}
