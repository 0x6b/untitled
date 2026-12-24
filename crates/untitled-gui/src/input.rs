use std::{
    env::var,
    io::{Error, Result},
    mem::take,
};

use arboard::Clipboard;
use crossterm::event::ModifierKeyCode;
#[cfg(all(target_os = "macos", feature = "ime"))]
use rune::AppHandle;
use rune::{Clause, Ime, Key, KeyEvent, PhysicalInput, PhysicalKeyCode, Tx};
use untitled_app::editor::{
    Editor, InputOrigin, Pending,
    named::{Builtin, ClipboardRequest, Outcome, PrefixCommand},
    session::LastTab,
};
use untitled_host::{clipboard::RichClipboard, open_external};

#[cfg(all(target_os = "macos", feature = "ime"))]
use crate::macos_ime::install;
use crate::{
    GuiCommand, K, Mode, Mods, Panel, SidebarFocus, Workspace, inline_images::paste,
    review::manuscript,
};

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
    #[cfg(all(target_os = "macos", feature = "ime"))]
    pub(super) fn install_jis(handle: AppHandle<Self>) -> impl Fn() {
        install(move |key| {
            handle.update(move |s, tx| {
                if !s.terminal.get_mut().focused() && !s.session.get_mut().tabs.is_empty() {
                    s.key(&KeyEvent { key: Key::Function(key), mods: rune::Mods::NONE }, tx);
                }
            });
        })
    }

    pub fn reading(&self) -> bool {
        let session = self.session.borrow();
        !session.tabs.is_empty()
            && session.tabs[session.panes.active()].reading
            && !self.chat_focused
            && self.sidebar_focus.is_none()
            && !self.terminal.borrow().focused()
    }

    pub fn composing(&self) -> bool {
        !self.preedit.is_empty() || self.browser.composing() || self.terminal.borrow().composing()
    }

    pub fn focus_editor(&mut self, tx: &mut Tx) {
        self.chat_focused = false;
        self.sidebar_focus = None;
        self.browser.blur();
        self.terminal.get_mut().blur();
        self.preedit.clear();
        self.preedit_clause = None;
        self.suggestion_composing(false);
        tx.blur();
    }

    pub fn toggle(&mut self, panel: Panel, tx: &mut Tx) {
        if panel == Panel::Terminal {
            return self.gui(GuiCommand::ToggleTerminal, tx);
        }
        if panel == Panel::Preview {
            if self.session.get_mut().tabs.is_empty() {
                return;
            }
            let ed = self.session.get_mut().active();
            if !ed.reading && (!ed.mode().is_editing() || ed.has_japanese_preedit()) {
                return;
            }
            ed.reading = !ed.reading;
            self.previews.get_mut().prefix = Pending::None;
            self.previews.get_mut().editor_position = None;
            return;
        }
        self.panels.reset();
        match panel {
            Panel::Outline => {
                self.panels.outline = !self.panels.outline;
                if matches!(self.sidebar_focus, Some(SidebarFocus::Outline(_))) {
                    self.focus_editor(tx);
                }
            }
            Panel::Files => self.toggle_explorer(tx),
            Panel::History if self.panels.history => {
                self.panels.history = false;
                if self.sidebar_focus == Some(SidebarFocus::History) {
                    self.focus_editor(tx);
                }
            }
            Panel::History => self.focus_history(tx),
            Panel::Ed if self.panels.ed => {
                self.panels.ed = false;
                if self.chat_focused {
                    self.focus_editor(tx);
                }
            }
            Panel::Ed => self.show_ed(tx),
            Panel::Preview | Panel::Terminal => unreachable!(),
        }
    }

    pub(super) fn gui(&mut self, command: GuiCommand, tx: &mut Tx) {
        use GuiCommand::*;
        let session = self.session.get_mut();
        if session.tabs.is_empty()
            && matches!(command, RevealFile | Browser | ClipboardPaste | OpenPreview | Quote)
        {
            return;
        }
        match command {
            RevealFile => {
                let i = session.panes.active();
                self.reveal_file(i);
            }
            CopyImage => {
                let ed = session.active();
                match ed.link_at(ed.buffer.head()) {
                    Some((address, true)) => self.copy_image(&address),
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
                if !session.in_project() {
                    session.active().msg = "Open a folder to use Explorer".into();
                    return;
                }
                self.panels.reset();
                self.focus_explorer(tx);
                self.changed(tx);
                self.file_command(command);
            }
            Chat => self.toggle(Panel::Ed, tx),
            Quote => self.quote_in_ed(tx),
            ToggleFiles => self.toggle(Panel::Files, tx),
            ToggleOutline => self.toggle(Panel::Outline, tx),
            ToggleHistory => self.toggle(Panel::History, tx),
            TogglePreview => self.toggle(Panel::Preview, tx),
            OpenPreview => {
                let ed = session.active();
                if let Err(e) = self.previews.get_mut().open(ed).and_then(open_external) {
                    ed.msg = format!("Preview: {e}");
                }
            }
            ToggleTerminal => {
                self.chat_focused = false;
                self.sidebar_focus = None;
                self.toggle_terminal();
            }
            Browser => {
                let tab = session.panes.active();
                self.focus_browser_field(tab);
            }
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
            ToggleFont | ToggleLigatures => {
                if command == ToggleFont {
                    self.font.jetbrains = !self.font.jetbrains;
                    let families = self.font.families();
                    tx.set_font_families(families, families);
                } else {
                    self.font.ligatures = !self.font.ligatures;
                }
                let state = if self.font.ligatures { "on" } else { "off" };
                session.active().msg = match self.font.save(&self.file) {
                    Ok(()) if self.font.jetbrains => format!("JetBrains Mono · Ligatures {state}"),
                    Ok(()) => format!("Warpnine Mono · JetBrains ligatures {state}"),
                    Err(e) => format!("Font changed but not saved: {e}"),
                };
            }
            ZoomIn => self.zoom(1),
            ZoomOut => self.zoom(-1),
            ZoomReset => self.session.get_mut().zoom_steps = 0,
            ClipboardPaste => {
                self.before_suggestion_input();
                paste(self.session.get_mut());
            }
            Lint | LintProject | StopLint | ToggleReview | CancelReview | NextReview
            | PreviousReview => {
                self.review_command(command);
            }
        }
    }

    pub fn modifiers(&mut self, m: rune::Mods, tx: &mut Tx) {
        if self.lightbox.is_some() || self.composing() || self.reading() {
            self.shift_tap = ShiftTap::Idle;
            return;
        }
        let session = self.session.get_mut();
        let mut prompt = if self.chat_focused {
            self.chat.prompt_mut()
        } else if self.sidebar_focus == Some(SidebarFocus::Files) {
            self.browser.editing_filter.as_deref_mut()
        } else {
            None
        };
        let ed = if self.chat_focused || self.sidebar_focus.is_some() {
            prompt.as_deref_mut()
        } else if self.terminal.get_mut().focused() {
            None
        } else {
            Some(session.active())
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
        let key = K::Modifier(ModifierKeyCode::LeftShift);
        if ed.japanese_shift_released()
            || tap
                && match prompt {
                    Some(input) => session.japanese_prompt_key(input, key, Mods::NONE),
                    None => session.japanese_key(key, Mods::NONE),
                }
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
        if let Some(focus) = self.sidebar_focus {
            return focus != SidebarFocus::Files || self.browser.ime(ev);
        }
        let mode = if self.chat_focused {
            self.chat.prompt().map(Editor::mode)
        } else {
            Some(self.session.get_mut().active().mode())
        };
        if matches!(mode, Some(Mode::Normal | Mode::Select)) {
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
        if self.chat_focused {
            // Keep the caret and IME anchor in step with each preedit update.
            tx.instant();
        }
        if self.ready_to_sync() {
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

    pub fn physical_input(&mut self, ev: &PhysicalInput, tx: &mut Tx) -> bool {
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
        if self.editor_menu.is_some()
            || self.panels.workspace_menu
            || self.panels.network_menu
            || self.composing()
        {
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
                && self.sidebar_focus.is_none()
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
        let renaming = self.chat_focused && self.chat.renaming();
        let key = match &ev.key {
            Key::Command(c) => K::Char(*c),
            Key::Text(s) => {
                if renaming {
                    let session = self.session.get_mut();
                    return s.chars().all(|c| self.chat.rename_key(session, K::Char(c), mods, tx))
                        || self.chat.rename_direct(ev, tx);
                }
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
        if renaming {
            return self.chat.rename_key(self.session.get_mut(), key, mods, tx)
                || self.chat.rename_direct(ev, tx);
        }
        if self.chat_focused
            && !self.chat.searching()
            && let Some(prompt) = self.chat.prompt()
            && !prompt.has_japanese_preedit()
        {
            if tx.focused() == Some("chat-usage") {
                tx.focus("workspace", false);
                if matches!(key, K::Tab | K::BackTab) || (key == K::Esc && !self.chat.handing_off())
                {
                    return true;
                }
            } else if key == K::BackTab {
                tx.focus("chat-usage", true);
                return true;
            }
        }
        self.input(key, mods, tx);
        self.changed(tx);
        true
    }

    fn preview_scroll(&mut self, key: K, tx: &mut Tx) {
        match key {
            K::Char('j') | K::Down => tx.scroll_by_f64("preview", None, Some(48.)),
            K::Char('k') | K::Up => tx.scroll_by_f64("preview", None, Some(-48.)),
            K::PageDown => tx.scroll_page("preview", 1),
            K::PageUp => tx.scroll_page("preview", -1),
            K::Home => tx.scroll_to_instant("preview", 0., 0.),
            K::End => tx.scroll_to_bottom_instant("preview"),
            _ => return,
        }
        self.previews.get_mut().keyboard_scroll = true;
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
        } else if cfg!(target_os = "macos") && mods == Mods::ALT && matches!(key, K::Char(_)) {
            // Option produces text such as å for A. Only shortcut lookup needs the base key.
            tx.key_base().map_or(key, K::Char)
        } else {
            key
        };
        let mut binding = PrefixCommand::shortcut(shortcut, mods);
        if key == K::Backspace && mods == Mods::CONTROL {
            let ed = self.session.get_mut().active();
            if self.sidebar_focus == Some(SidebarFocus::History)
                || (self.sidebar_focus.is_none()
                    && !self.chat_focused
                    && !ed.reading
                    && ed.mode() == Mode::Normal
                    && ed.pending() == Pending::None)
            {
                binding = Some(Gui(GuiCommand::ToggleHistory));
            }
        }
        let preview_prefix = take(&mut self.previews.get_mut().prefix);
        if let Some(Gui(
            cmd @ (GuiCommand::Chat
            | GuiCommand::ToggleFiles
            | GuiCommand::ToggleOutline
            | GuiCommand::ToggleHistory),
        )) = binding
        {
            if self.terminal.get_mut().focused()
                || self.session.get_mut().active().pending() == Pending::Window
            {
                binding = None;
            } else {
                if !tx.key_repeat() {
                    match cmd {
                        GuiCommand::Chat => self.toggle_chat_prompt(tx),
                        GuiCommand::ToggleHistory
                            if self.sidebar_focus != Some(SidebarFocus::History) =>
                        {
                            self.focus_history(tx);
                        }
                        GuiCommand::ToggleFiles
                            if self.sidebar_focus != Some(SidebarFocus::Files)
                                && self.panels.files =>
                        {
                            self.panels.reset();
                            self.focus_explorer(tx);
                        }
                        GuiCommand::ToggleOutline
                            if !matches!(self.sidebar_focus, Some(SidebarFocus::Outline(_))) =>
                        {
                            self.focus_outline(tx);
                        }
                        _ => self.gui(cmd, tx),
                    }
                }
                return;
            }
        }
        if let Some(Gui(cmd @ (GuiCommand::AcceptReview | GuiCommand::DeclineReview))) = binding
            && !tx.key_repeat()
            && !self.terminal.get_mut().focused()
            && self.sidebar_focus.is_none()
            && (self.chat_focused
                || (!self.reading() && self.session.get_mut().active().mode() == Mode::Normal))
            && self.decide_file(cmd == GuiCommand::AcceptReview, None)
        {
            return;
        }
        if self.chat_focused {
            if let K::Char('m' | 'M') = key
                && mods == (Mods::CONTROL | Mods::SHIFT)
            {
                let result = self.chat_link();
                self.copy_link_result(result, tx);
                return;
            }
            self.chat_key(key, mods, tx);
            return;
        }
        if self.sidebar_focus == Some(SidebarFocus::History) {
            self.history_key(key, mods, tx);
            return;
        }
        if let Some(SidebarFocus::Outline(index)) = self.sidebar_focus {
            self.outline_key(index, key, mods, tx);
            return;
        }
        if self.sidebar_focus == Some(SidebarFocus::Files) {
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
            && matches!(binding, Some(PrefixCommand::Builtin(Builtin::New) | PrefixCommand::Tab(_)))
        {
            return;
        }
        if binding == Some(PrefixCommand::Builtin(Builtin::New))
            && !(mods == Mods::CONTROL && self.session.get_mut().active().mode() == Mode::Files)
        {
            self.focus_editor(tx);
            return self.session.get_mut().new_in_scratch();
        }
        if let Some(PrefixCommand::Tab(cmd)) = binding {
            let active = self.session.get_mut().panes.active();
            return self.tab_command(cmd, active, tx);
        }
        if let Some(Gui(cmd @ GuiCommand::ToggleTerminal)) = binding
            && (self.terminal.get_mut().focused()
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
        if preview && self.session.get_mut().active().mode() != Mode::Command {
            if matches!(binding, Some(PrefixCommand::TabNumber(_) | PrefixCommand::Workspace(_))) {
                if let Some(outcome) = self.session.get_mut().workspace_key(key, mods) {
                    self.finish(outcome, tx);
                }
            } else if preview_prefix == Pending::Space {
                match key {
                    K::Char('v') => self.toggle(Panel::Preview, tx),
                    K::Char('d') => self.gui(GuiCommand::ToggleReview, tx),
                    _ => (),
                }
            } else if let Some(Gui(
                cmd @ (GuiCommand::NextReview
                | GuiCommand::PreviousReview
                | GuiCommand::ZoomIn
                | GuiCommand::ZoomOut
                | GuiCommand::ZoomReset),
            )) = binding
            {
                self.gui(cmd, tx);
            } else if mods == Mods::CONTROL {
                match key {
                    K::Char('f') => self.preview_scroll(K::PageDown, tx),
                    K::Char('b') => self.preview_scroll(K::PageUp, tx),
                    K::Char('d' | 'u') => {
                        let previews = self.previews.get_mut();
                        let half = f64::from(previews.viewport_height) / 2.;
                        previews.keyboard_scroll = true;
                        let delta = if key == K::Char('d') { half } else { -half };
                        tx.scroll_by_f64("preview", None, Some(delta));
                    }
                    _ => (),
                }
            } else if mods.is_empty() || mods == Mods::SHIFT {
                let previews = self.previews.get_mut();
                previews.keyboard_scroll = false;
                match (preview_prefix, key) {
                    (Pending::None, K::Char(' ')) => previews.prefix = Pending::Space,
                    (Pending::None, K::Char('g')) => previews.prefix = Pending::Goto,
                    (Pending::None, K::Esc) => self.toggle(Panel::Preview, tx),
                    (Pending::None, K::Char(':')) => {
                        let ed = self.session.get_mut().active();
                        ed.set_mode(Mode::Normal);
                        ed.key_with_register(key, &mut self.register);
                    }
                    (Pending::Goto, K::Char('g')) => self.preview_scroll(K::Home, tx),
                    (Pending::Goto, K::Char('e')) => self.preview_scroll(K::End, tx),
                    (Pending::None, key) => self.preview_scroll(key, tx),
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
        if self.suggestion_key(key, mods, tx.key_repeat()) {
            return;
        }
        let session = self.session.get_mut();
        if session.japanese_key(key, mods) {
            // An existing layout spring survives instant() when the next reading has the same
            // width.
            if session.active().has_japanese_preedit() {
                tx.settle();
            }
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
        let ed = session.active();
        mods = ed.editing_modifiers(key, mods);
        if key == K::Char('q')
            && mods.is_empty()
            && ed.search_results_focused()
            && !ed.has_japanese_preedit()
        {
            return self.quote_search(tx);
        }
        if key == K::Enter
            && mods.is_empty()
            && !ed.has_japanese_preedit()
            && let Some((thread, position)) = ed.search_chat()
        {
            return self.open_search_chat(thread, position, tx);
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
            if key == K::Enter
                && ed.cmd.trim() == "accept all"
                && self
                    .reviews
                    .get_mut()
                    .get(ed.buffer.document_id())
                    .is_some_and(manuscript)
            {
                ed.finish_command();
                return self.accept_manuscript_batch();
            }
            if key == K::Enter
                && self
                    .reviews
                    .get_mut()
                    .get(ed.buffer.document_id())
                    .is_some_and(manuscript)
                && let Some(cmd @ (Builtin::Accept | Builtin::Decline | Builtin::Cancel)) =
                    Builtin::lookup(ed.cmd.trim())
            {
                ed.finish_command();
                if cmd == Builtin::Cancel {
                    return self.review_command(GuiCommand::CancelReview);
                }
                return self.decide_review(cmd == Builtin::Accept);
            }
            if key == K::Enter
                && let Some(cmd) = GuiCommand::lookup(ed.cmd.trim())
            {
                ed.finish_command();
                return self.gui(cmd, tx);
            }
        }
        let clipboard = |request| match request {
            ClipboardRequest::Write(s) => {
                copy(&mut self.clipboard, s, tx);
                Ok(String::new())
            }
            ClipboardRequest::WriteText(s) => {
                tx.copy(s);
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

    pub(super) fn copy_link_result(&mut self, result: Result<String>, tx: &mut Tx) {
        self.session.get_mut().active().msg = match result {
            Ok(text) => {
                tx.copy(text);
                "Copied to clipboard".into()
            }
            Err(err) => err.to_string(),
        };
    }

    pub(super) fn finish(&mut self, outcome: Outcome, tx: &mut Tx) {
        match outcome {
            Outcome::OpenChat(id, position) => self.open_uri_chat(id, position, tx),
            Outcome::Gui(cmd) => self.gui(cmd, tx),
            Outcome::Tab(cmd, index) => self.tab_command(cmd, index, tx),
            Outcome::CycleTab { forward, count } => {
                let session = self.session.get_mut();
                session
                    .panes
                    .select(self.tab_order.cycle_target(session, forward, count));
            }
            Outcome::Close(_) => {
                let index = self.session.get_mut().panes.active();
                self.close(index, LastTab::NewScratch, tx);
            }
            Outcome::ShowNetwork => self.panels.network_menu = true,
            Outcome::LoginNetwork => {
                self.session.get_mut().login_network(&mut self.network, &self.file);
            }
            Outcome::LogoutNetwork => {
                self.session.get_mut().logout_network(&mut self.network, &self.file);
            }
            Outcome::CloseFolder => self.close_project(false, tx),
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
