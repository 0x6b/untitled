use std::{borrow::Cow, ops::Range};

use crossterm::event::{KeyCode, KeyModifiers};
#[cfg(feature = "ime")]
use jiff::{Timestamp, ZonedDateTime};
#[cfg(feature = "ime")]
use untitled_ime::{Commit, Engine, JapaneseInput, Key, Modifiers};
use untitled_layout::{Layout, RowIndex};
use untitled_text::ByteEdit;

#[cfg(feature = "ime")]
use super::TextVersion;
use super::{Builtin, Editor, Mode, session::Session};
#[cfg(feature = "ime")]
use super::{
    named::{PrefixCommand, WorkspaceCommand},
    session::user_dictionary_path,
};

/// Display-only insertions. Document offsets exclude IME preedits and suggestions.
pub struct InlineDisplay {
    text: String,
    index: RowIndex,
    cols: usize,
    edits: Vec<ByteEdit>,
    pub primary: Range<usize>,
    pub clause: Option<Range<usize>>,
}

#[cfg(feature = "ime")]
pub(super) struct PreviousCommit {
    version: TextVersion,
    head: usize,
    reading: String,
    text: String,
}

impl Session {
    pub fn japanese_key(&mut self, key: KeyCode, mods: KeyModifiers) -> bool {
        // Let the workspace switch tabs without sending the shortcut to the composing editor.
        #[cfg(feature = "ime")]
        if !mods.is_empty()
            && matches!(
                PrefixCommand::shortcut(key, mods),
                Some(
                    PrefixCommand::TabNumber(_)
                        | PrefixCommand::Workspace(
                            WorkspaceCommand::NextBuffer | WorkspaceCommand::PreviousBuffer
                        )
                )
            )
        {
            return false;
        }
        #[cfg(feature = "ime")]
        if (key, mods) == (KeyCode::Enter, KeyModifiers::NONE)
            && let Some((reading, spelling)) = self
                .active()
                .interaction
                .japanese
                .as_ref()
                .and_then(JapaneseInput::registration_entry)
                .map(|(reading, spelling)| (reading.to_owned(), spelling.to_owned()))
        {
            let result = user_dictionary_path()
                .and_then(|path| self.register_word(&path, &reading, &spelling));
            let editor = self.active();
            match result {
                Ok(()) => {
                    editor.interaction.japanese.as_mut().unwrap().finish_registration();
                    editor.msg.clear();
                }
                Err(err) => editor.msg = format!("Dictionary: {err}"),
            }
            return true;
        }
        #[cfg(feature = "ime")]
        {
            let mut input = self.ime.take().unwrap_or_default();
            input.poll();
            let handled = self.active().handle_japanese_key(key, mods, true, &mut input.engine);
            input.persist();
            self.ime = Some(input);
            handled
        }
        #[cfg(not(feature = "ime"))]
        self.active().japanese_key(key, mods)
    }

    pub fn japanese_prompt_key(
        &mut self,
        editor: &mut Editor,
        key: KeyCode,
        mods: KeyModifiers,
    ) -> bool {
        #[cfg(feature = "ime")]
        if let Some(input) = &mut self.ime {
            input.poll();
            let handled = editor.handle_japanese_key(key, mods, false, &mut input.engine);
            input.persist();
            return handled;
        }
        editor.japanese_key(key, mods)
    }

    pub fn japanese_predictions(&self, reading: &str) -> Vec<(String, String)> {
        #[cfg(feature = "ime")]
        if let Some(input) = &self.ime {
            return input.engine.history.predictions(reading);
        }
        #[cfg(not(feature = "ime"))]
        let _ = reading;
        Vec::new()
    }

    pub fn commit_prediction(&mut self, reading: String, phrase: String) {
        #[cfg(feature = "ime")]
        {
            self.active().cancel_japanese();
            self.active().insert_committed_text(&phrase);
            let input = self.ime.get_or_insert_default();
            input
                .engine
                .history
                .remember_phrases([(reading, phrase)], Timestamp::now().as_second());
            input.persist();
        }
        #[cfg(not(feature = "ime"))]
        let _ = (reading, phrase);
    }
}

#[cfg(feature = "ime")]
impl Editor {
    fn insert_japanese(&mut self, commit: Commit, document: bool, engine: &mut Engine) {
        let learn = document && self.can_predict_japanese();
        let head = self.buffer.head();
        let version = self.buffer.text_version().clone();
        self.insert_committed_text(&commit.text);
        let Some(mut reading) = commit.reading else { return };
        if !learn || version == *self.buffer.text_version() {
            return;
        }
        let previous = self.interaction.previous_commit.take();
        let buffer = &self.buffer;
        let Some(text) = buffer.text().get(head..buffer.head()) else { return };
        if text.is_empty()
            || text.contains(char::is_control)
            || reading.contains(|c: char| c.is_ascii())
        {
            return;
        }
        let mut text = text.to_owned();
        let mut clauses = commit.clauses;
        // A one-clause conversion counts as one confirmation, not two.
        clauses.retain(|(_, spelling)| *spelling != text);
        clauses.push((reading.clone(), text.clone()));
        if let Some(prev) = previous
            && prev.version == version
            && prev.head == head
            && !prev.text.ends_with(['。', '！', '？'])
            && prev.text.chars().count() + text.chars().count() <= 80
        {
            reading.insert_str(0, &prev.reading);
            text.insert_str(0, &prev.text);
            clauses.push((reading.clone(), text.clone()));
        }
        engine.history.remember_phrases(clauses, Timestamp::now().as_second());
        self.interaction.previous_commit = Some(PreviousCommit {
            version: buffer.text_version().clone(),
            head: buffer.head(),
            reading,
            text,
        });
    }
}

impl InlineDisplay {
    /// Translate the preedit-local clause to byte offsets in the primary display insertion.
    pub fn primary_clause(&self) -> Option<Range<usize>> {
        self.clause
            .as_ref()
            .map(|r| self.primary.start + r.start..self.primary.start + r.end)
    }

    /// Keep the caret at the end of the actual preedit, before the virtual suffix.
    pub fn append_prediction(&mut self, suffix: &str) {
        let [edit] = self.edits.as_mut_slice() else { return };
        let at = self.primary.end;
        self.text.insert_str(at, suffix);
        edit.new_end += suffix.len();
        self.index
            .update(&self.text, &[ByteEdit { old: at..at, new_end: edit.new_end }]);
    }

    pub fn layout(&self) -> Layout<'_> {
        self.index.clone().layout(&self.text, self.cols)
    }

    /// Map a display byte to the document and, inside a preedit, its local byte offset.
    pub fn source(&self, at: usize) -> (usize, Option<usize>) {
        let i = self.edits.partition_point(|edit| edit.new_end <= at);
        let shift = self.edits[..i].last().map_or(0, |edit| edit.new_end - edit.old.end);
        let source = at - shift;
        if let Some(edit) = self.edits.get(i)
            && source >= edit.old.start
        {
            (edit.old.start, Some(source - edit.old.start))
        } else {
            (source, None)
        }
    }
}

impl Editor {
    pub fn japanese_key(&mut self, key: KeyCode, mods: KeyModifiers) -> bool {
        #[cfg(feature = "ime")]
        {
            let mut engine = self.interaction.standalone_ime.take().unwrap_or_default();
            let handled = self.handle_japanese_key(key, mods, false, &mut engine);
            self.interaction.standalone_ime = Some(engine);
            handled
        }
        #[cfg(not(feature = "ime"))]
        {
            let _ = (key, mods);
            false
        }
    }

    pub fn japanese_reading(&self) -> Option<&str> {
        #[cfg(feature = "ime")]
        return self.interaction.japanese.as_ref()?.phrase_reading();
        #[cfg(not(feature = "ime"))]
        None
    }

    pub fn japanese_prediction_prefix(&self) -> Option<&str> {
        #[cfg(feature = "ime")]
        return self.interaction.japanese.as_ref()?.prediction_prefix();
        #[cfg(not(feature = "ime"))]
        None
    }

    pub fn can_predict_japanese(&self) -> bool {
        self.mode() == Mode::Insert
            && !self.ghosttext_connected
            && self.ghosttext_source.is_none()
            && self.buffer.spans.ranges.len() <= 1
            && !self.buffer.has_selected_text()
    }

    pub fn japanese_shift_released(&mut self) -> bool {
        #[cfg(feature = "ime")]
        return self
            .interaction
            .japanese
            .as_mut()
            .is_some_and(JapaneseInput::shift_released);
        #[cfg(not(feature = "ime"))]
        false
    }

    /// A searchable palette accepts Japanese before the first command argument.
    pub fn enable_palette_ime(&mut self) {
        if let super::InputState::Command { palette, .. } = &mut self.interaction.input {
            *palette = true;
        }
    }

    pub(super) fn japanese_prompt(&self) -> bool {
        use super::Mode;

        match self.mode() {
            Mode::Pattern | Mode::Keep | Mode::Remove | Mode::Search | Mode::Files => true,
            Mode::Command
                if matches!(
                    self.interaction.input,
                    super::InputState::Command { palette: true, .. }
                ) =>
            {
                true
            }
            Mode::Command => self.cmd.split_once(' ').is_some_and(|(name, _)| {
                self.prompt_pos() > name.len()
                    && (matches!(name, "open" | "w")
                        || Builtin::lookup(name).and_then(Builtin::file_command_name).is_some())
            }),
            _ => false,
        }
    }

    pub fn japanese_display(&self, original: &Layout<'_>) -> Option<InlineDisplay> {
        self.japanese_display_on(original, original.text, &self.buffer.index.borrow(), |at| at)
    }

    pub fn suggestion_display(&self, original: &Layout<'_>, text: &str) -> InlineDisplay {
        self.inline_display(original, original.text, &self.buffer.index.borrow(), |at| at, text)
    }

    /// Insert preedits into the same text and row index the pane will paint.
    pub fn japanese_display_on(
        &self,
        original: &Layout<'_>,
        base: &str,
        index: &RowIndex,
        display_at: impl Fn(usize) -> usize,
    ) -> Option<InlineDisplay> {
        if self.mode() != Mode::Insert {
            return None;
        }
        let preedit = self.japanese_preedit()?;
        Some(self.inline_display(original, base, index, display_at, &preedit))
    }

    pub fn inline_display(
        &self,
        original: &Layout<'_>,
        base: &str,
        index: &RowIndex,
        display_at: impl Fn(usize) -> usize,
        preedit: &str,
    ) -> InlineDisplay {
        let count = self.buffer.spans.ranges.len().max(1);
        let mut text = String::with_capacity(base.len() + count * preedit.len());
        let mut edits = Vec::with_capacity(count);
        let mut previous = 0;
        let mut primary = 0..0;
        for (cursor, active) in self.buffer.cursors(original) {
            let at = display_at(cursor.at);
            text.push_str(&base[previous..at]);
            let start = text.len();
            text.push_str(preedit);
            edits.push(ByteEdit { old: at..at, new_end: text.len() });
            if active {
                primary = start..text.len();
            }
            previous = at;
        }
        text.push_str(&base[previous..]);
        let mut index = index.clone();
        index.update(&text, &edits);
        InlineDisplay {
            text,
            index,
            cols: self.wrap_cols,
            edits,
            primary,
            clause: self.japanese_active_clause(),
        }
    }
}

#[cfg(feature = "ime")]
impl Editor {
    fn handle_japanese_key(
        &mut self,
        key: KeyCode,
        mods: KeyModifiers,
        document: bool,
        engine: &mut Engine,
    ) -> bool {
        use untitled_ime::KeyOutcome;

        use super::{Mode, Pending};

        if matches!(key, KeyCode::F(2 | 13 | 14))
            && mods.is_empty()
            && self.mode() == Mode::Normal
            && self.pending() == Pending::None
        {
            if key == KeyCode::F(13) {
                return true;
            }
            self.key_with_register(KeyCode::Char('i'), &mut Vec::new());
        }
        let mode = self.mode();
        if mode != Mode::Insert && !self.japanese_prompt() {
            self.interaction.japanese = None;
            return false;
        }
        if mods.is_empty()
            && let KeyCode::F(f @ (2 | 13 | 14)) = key
        {
            self.msg.clear();
            if f == 13 || (f == 2 && self.interaction.japanese.is_some()) {
                if let Some(mut ime) = self.interaction.japanese.take()
                    && !ime.registering()
                {
                    let commit = ime.commit(engine, ZonedDateTime::now().date());
                    self.insert_japanese(commit, document, engine);
                }
            } else {
                self.interaction.japanese.get_or_insert_with(Default::default);
            }
            return true;
        }
        let Some(ime) = &mut self.interaction.japanese else {
            return false;
        };
        if mode == Mode::Insert
            && (key, mods) == (KeyCode::Char('r'), KeyModifiers::CONTROL)
            && ime.active_clause().is_some()
        {
            self.msg = if ime.start_registration() {
                String::new()
            } else {
                "Dictionary registration needs a kana reading of 1–20 characters".into()
            };
            return true;
        }
        let (key, mods) = input_key(key, mods);
        let (handled, commit) =
            match ime.key(key, mods, self.rows, engine, ZonedDateTime::now().date()) {
                KeyOutcome::Pass(commit) => (false, commit),
                KeyOutcome::Handled(commit) => (true, commit),
                KeyOutcome::Ignored => return true,
            };
        if handled {
            self.msg.clear();
        }
        if let Some(commit) = commit {
            self.insert_japanese(commit, document, engine);
        }
        handled
    }

    pub fn cancel_japanese(&mut self) {
        if let Some(ime) = &mut self.interaction.japanese {
            *ime = Default::default();
        }
    }

    pub fn japanese_enabled(&self) -> bool {
        self.interaction.japanese.is_some()
    }

    pub fn has_japanese_preedit(&self) -> bool {
        self.interaction
            .japanese
            .as_ref()
            .is_some_and(JapaneseInput::has_preedit)
    }

    /// Display-only text. Never part of the document or Undo.
    pub fn japanese_preedit(&self) -> Option<Cow<'_, str>> {
        self.interaction.japanese.as_ref()?.preedit()
    }

    /// Byte range in the preedit, not in the document.
    pub fn japanese_active_clause(&self) -> Option<Range<usize>> {
        self.interaction.japanese.as_ref()?.active_clause()
    }
}

#[cfg(feature = "ime")]
fn input_key(key: KeyCode, mods: KeyModifiers) -> (Key, Modifiers) {
    use crossterm::event::ModifierKeyCode::{LeftShift, RightShift};
    let key = match key {
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Modifier(LeftShift | RightShift) => Key::Shift,
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Esc,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => Key::BackTab,
        _ => Key::Other,
    };
    let mods = match mods {
        KeyModifiers::NONE => Modifiers::None,
        KeyModifiers::SHIFT => Modifiers::Shift,
        KeyModifiers::CONTROL => Modifiers::Control,
        m if m == KeyModifiers::CONTROL | KeyModifiers::SHIFT => Modifiers::ControlShift,
        m if m.contains(KeyModifiers::SHIFT) => Modifiers::OtherShift,
        _ => Modifiers::Other,
    };
    (key, mods)
}

#[cfg(not(feature = "ime"))]
impl Editor {
    pub fn cancel_japanese(&mut self) {}

    pub fn japanese_enabled(&self) -> bool {
        false
    }

    pub fn has_japanese_preedit(&self) -> bool {
        false
    }

    pub fn japanese_preedit(&self) -> Option<Cow<'_, str>> {
        None
    }

    pub fn japanese_active_clause(&self) -> Option<Range<usize>> {
        None
    }
}
