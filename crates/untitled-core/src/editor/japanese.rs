use std::ops::Range;

use crossterm::event::{KeyCode, KeyModifiers};
#[cfg(feature = "ime")]
use untitled_ime::JapaneseInput;

#[cfg(feature = "ime")]
use super::session::user_dictionary_path;
use super::{Editor, Mode, session::Session};
use untitled_layout::{Layout, RowIndex};

/// Display-only IME insertions. Document offsets never include the preedit.
pub struct JapaneseDisplay {
    text: String,
    index: RowIndex,
    cols: usize,
    edits: Vec<(usize, usize, usize)>,
    pub primary: Range<usize>,
    pub clause: Option<Range<usize>>,
}

impl Session {
    pub fn japanese_key(&mut self, key: KeyCode, mods: KeyModifiers) -> bool {
        #[cfg(feature = "ime")]
        if (key, mods) == (KeyCode::Enter, KeyModifiers::NONE)
            && let Some((reading, spelling)) = self
                .active()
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
                    editor.japanese.as_mut().unwrap().finish_registration();
                    editor.msg.clear();
                }
                Err(err) => editor.msg = format!("Dictionary: {err}"),
            }
            return true;
        }
        self.active().japanese_key(key, mods)
    }
}

impl JapaneseDisplay {
    pub fn layout(&self) -> Layout<'_> {
        self.index.clone().layout(&self.text, self.cols)
    }

    /// Map a display byte to the document and, inside a preedit, its local byte offset.
    pub fn source(&self, at: usize) -> (usize, Option<usize>) {
        let i = self.edits.partition_point(|&(_, _, end)| end <= at);
        let shift = i.checked_sub(1).map_or(0, |i| {
            let (_, source, end) = self.edits[i];
            end - source
        });
        let source = at - shift;
        if let Some(&(start, _, _)) = self.edits.get(i)
            && source >= start
        {
            (start, Some(source - start))
        } else {
            (source, None)
        }
    }
}

impl Editor {
    pub fn japanese_shift_released(&mut self) -> bool {
        #[cfg(feature = "ime")]
        return self.japanese.as_mut().is_some_and(JapaneseInput::shift_released);
        #[cfg(not(feature = "ime"))]
        false
    }

    pub(super) fn japanese_prompt(&self) -> bool {
        use super::Mode;

        match self.mode() {
            Mode::Pattern | Mode::Keep | Mode::Remove | Mode::Search | Mode::Files => true,
            Mode::Command => self.cmd.split_once(' ').is_some_and(|(name, _)| {
                matches!(name, "open" | "w") && self.prompt_pos() > name.len()
            }),
            _ => false,
        }
    }

    pub fn japanese_display(&self, original: &Layout<'_>) -> Option<JapaneseDisplay> {
        if self.mode() != Mode::Insert {
            return None;
        }
        let preedit = self.japanese_preedit()?;
        let mut text = String::with_capacity(original.text.len());
        let mut edits = Vec::new();
        let mut previous = 0;
        let mut primary = 0..0;
        for (cursor, active) in self.buffer.spans.cursors(original) {
            text.push_str(&original.text[previous..cursor.at]);
            let start = text.len();
            text.push_str(&preedit);
            edits.push((cursor.at, cursor.at, text.len()));
            if active {
                primary = start..text.len();
            }
            previous = cursor.at;
        }
        text.push_str(&original.text[previous..]);
        let mut index = self.buffer.index.clone();
        index.update(&text, &edits);
        Some(JapaneseDisplay {
            text,
            index,
            cols: self.wrap_cols,
            edits,
            primary,
            clause: self.japanese_active_clause(),
        })
    }
}

#[cfg(feature = "ime")]
impl Editor {
    pub fn japanese_key(&mut self, key: KeyCode, mods: KeyModifiers) -> bool {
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
            self.japanese = None;
            return false;
        }
        if mods.is_empty()
            && let KeyCode::F(f @ (2 | 13 | 14)) = key
        {
            if f == 13 || (f == 2 && self.japanese.is_some()) {
                self.japanese = None;
            } else {
                self.japanese.get_or_insert_with(Default::default);
            }
            self.msg.clear();
            return true;
        }
        let Some(ime) = &mut self.japanese else {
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
        let (handled, text) = match ime.key(key, mods, self.rows) {
            KeyOutcome::Pass(text) => (false, text),
            KeyOutcome::Handled(text) => (true, text),
            KeyOutcome::Ignored => return true,
        };
        if handled {
            self.msg.clear();
        }
        if let Some(text) = text {
            if mode == Mode::Insert {
                self.insert_committed_text(&text);
            } else {
                let at = self.prompt_pos();
                self.prompt_replace(at..at, &text);
            }
        }
        handled
    }

    pub fn cancel_japanese(&mut self) {
        if let Some(ime) = &mut self.japanese {
            *ime = Default::default();
        }
    }

    pub fn japanese_enabled(&self) -> bool {
        self.japanese.is_some()
    }

    /// Display-only text. Never part of the document or Undo.
    pub fn japanese_preedit(&self) -> Option<String> {
        self.japanese.as_ref()?.preedit()
    }

    /// Byte range in the preedit, not in the document.
    pub fn japanese_active_clause(&self) -> Option<Range<usize>> {
        self.japanese.as_ref()?.active_clause()
    }
}

#[cfg(not(feature = "ime"))]
impl Editor {
    pub fn japanese_key(&mut self, _: KeyCode, _: KeyModifiers) -> bool {
        false
    }

    pub fn cancel_japanese(&mut self) {}

    pub fn japanese_enabled(&self) -> bool {
        false
    }

    pub fn japanese_preedit(&self) -> Option<String> {
        None
    }

    pub fn japanese_active_clause(&self) -> Option<Range<usize>> {
        None
    }
}
