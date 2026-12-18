use std::{env::var, mem::take};

use arboard::Clipboard;
use crossterm::event::ModifierKeyCode;
use inline_images::paste;
use io::Error;
use palette::{COMMANDS, TOGGLE_PREVIEW};
use rune::{Clause, Ime, Key, KeyEvent, PhysicalKeyCode};
use untitled_core::editor::InputOrigin;

use super::*;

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
            self.reviews.get_mut().remove(&id);
            if session.tabs.is_empty() {
                tx.quit();
            } else {
                self.focus_editor(tx);
            }
        }
    }

    pub fn toggle(&mut self, panel: Panel, tx: &mut Tx) {
        let close = self.panel == Some(panel) && (panel != Panel::Ed || self.chat_focused);
        self.focus_editor(tx);
        if close {
            self.panel = None;
            return;
        }
        self.panel = Some(panel);
        match panel {
            Panel::Ed => {
                self.chat_focused = true;
                self.chat_open();
            }
            Panel::Files => {
                self.browser_focused = true;
                self.open_browser();
            }
            Panel::Preview => (),
        }
    }

    pub fn zoom(&mut self, steps: i8) {
        let session = self.session.get_mut();
        session.zoom_steps = session.zoom_steps.saturating_add(steps).clamp(-5, 14);
    }

    pub(super) fn gui(&mut self, command: GuiCommand, tx: &mut Tx) {
        use GuiCommand::*;
        let session = self.session.get_mut();
        match command {
            Chat => self.toggle(Panel::Ed, tx),
            ToggleFiles => self.toggle(Panel::Files, tx),
            Preview => {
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
            Review | Lint | ToggleReview | NextReview | PreviousReview => {
                self.review_command(command);
            }
        }
    }

    pub fn modifiers(&mut self, m: rune::Mods, tx: &mut Tx) {
        if self.composing() {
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
                && self.session.get_mut().active().mode() == Mode::Files)
            || ev.is_command('c')
                && self.panel == Some(Panel::Preview)
                && !self.terminal.get_mut().focused()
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
        if tx.key_repeat() && matches!(key, K::F(2 | 8 | 9 | 13 | 14)) {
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
        let binding = PrefixCommand::shortcut(key, mods);
        if let Some(Gui(cmd @ (GuiCommand::Chat | GuiCommand::ToggleFiles))) = binding {
            return self.gui(cmd, tx);
        }
        if self.chat_focused {
            self.chat_key(key, mods, tx);
            return;
        }
        if self.browser_focused {
            self.browser_key(key, mods, tx.key_repeat());
            return;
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
        if key == K::Enter
            && mods == Mods::CONTROL
            && self.session.get_mut().active().ghosttext_connected
            && self.session.get_mut().active().mode().status_label().is_some()
        {
            if !tx.key_repeat() {
                self.submit_browser_field();
            }
            return;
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
        if let Some(outcome) = binding.and_then(|command| session.workspace_shortcut(command)) {
            return self.finish(outcome, tx);
        }
        let ed = session.active();
        if mods == Mods::ALT
            && matches!(key, K::Char('a' | 'd'))
            && matches!(ed.mode(), Mode::Normal | Mode::Select)
            && !self.terminal.get_mut().visible()
        {
            if !tx.key_repeat()
                && let Some(review) = self.reviews.get_mut().get_mut(ed.buffer.document_id())
            {
                review.decide(ed, key == K::Char('a'));
            }
            return;
        }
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
        if ed.modified_key(key, mods) {
            return;
        }
        if !mods.is_empty() {
            if let K::Char(c) = key {
                if mods == Mods::CONTROL {
                    ed.control(c);
                } else if mods.contains(Mods::ALT)
                    && matches!(ed.mode(), Mode::Normal | Mode::Select)
                {
                    ed.alt(if mods.contains(Mods::SHIFT) && c == 'k' { 'K' } else { c });
                }
            }
            return;
        }
        let mut clipboard = |request| match request {
            ClipboardRequest::Write(s) => {
                copy(&mut self.clipboard, s, tx);
                Ok(String::new())
            }
            ClipboardRequest::ReadMarkdown => self.clipboard.markdown(),
            ClipboardRequest::ReadText => {
                Clipboard::new().and_then(|mut c| c.get_text()).map_err(Error::other)
            }
        };
        let shortcut = Builtin::space_shortcut(ed.pending(), key);
        let bound = PrefixCommand::bound(ed.pending(), key);
        if shortcut.is_none() && ed.space_key(key, &mut clipboard) {
            match bound {
                Some(Gui(GuiCommand::Preview)) => self.toggle(Panel::Preview, tx),
                Some(Gui(cmd)) => self.gui(cmd, tx),
                _ => (),
            }
            return;
        }
        if let Some(Gui(cmd)) = bound {
            ed.set_mode(ed.mode());
            return self.gui(cmd, tx);
        }
        if let Some(outcome) = session.goto_tab(key) {
            return self.finish(outcome, tx);
        }
        let pane = session.panes.focus();
        let ed = session.active();
        if ed.palette_key(key, &COMMANDS) {
            return;
        }
        let outcome = if let Some(cmd) = shortcut {
            session.builtin(cmd, "")
        } else if key == K::Enter && ed.mode() == Mode::Command {
            if ed.cmd.trim() == TOGGLE_PREVIEW {
                ed.finish_command();
                return self.toggle(Panel::Preview, tx);
            }
            if let Some(cmd) = GuiCommand::lookup(ed.cmd.trim()) {
                ed.finish_command();
                return self.gui(cmd, tx);
            }
            session.submit_command(&mut self.register, clipboard)
        } else {
            if !self.panes[pane].get_mut().move_cursor(ed, key) {
                ed.key_with_register(key, &mut self.register);
            }
            return;
        };
        self.finish(outcome, tx);
    }

    pub(super) fn finish(&mut self, outcome: Outcome, tx: &mut Tx) {
        match outcome {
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
