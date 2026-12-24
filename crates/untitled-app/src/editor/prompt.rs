use std::{ops::Range, path::is_separator};

use KeyModifiers as M;
use unicode_segmentation::GraphemeCursor;

use super::*;

#[test]
fn editing_a_search_updates_its_match_and_cancel_restores_the_cursor() {
    let mut e = Editor {
        buffer: Buffer {
            text: "A 犬 e\u{301}猫".to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    e.key(K::Char('/'));
    e.clipboard_paste("犬猫".into());
    e.key(K::Home);
    e.key(K::Delete);
    e.clipboard_paste("e\u{301}".into());
    assert_eq!(e.cmd, "e\u{301}猫");
    assert_eq!(e.buffer.head, "A 犬 e\u{301}".len());
    e.modified_key(K::Char('h'), M::CONTROL);
    assert_eq!(e.cmd, "猫");
    e.modified_key(K::Char('c'), M::CONTROL);
    assert!(e.mode() == Mode::Normal);
    assert_eq!(e.buffer.head, 0);
}

#[test]
fn prompt_cursor_follows_graphemes_joined_across_an_edit() {
    for (left, right, joined) in [
        ("e", "\u{301}", "e\u{301}"),
        ("👩\u{200d}", "💻", "👩‍💻"),
        ("🇯", "🇵🇦", "🇯🇵"),
        ("猫", "犬", "猫"),
    ] {
        let mut e = Editor { cmd: format!("a{right}z"), ..Default::default() };
        e.prompt_replace(1..1, left);
        assert_eq!(e.prompt_pos(), 1 + joined.len());
        e.prompt_replace(1..e.cmd.len(), left);
        assert_eq!(e.prompt_pos(), e.cmd.len());
    }
}

impl Editor {
    pub fn prompt_pos(&self) -> usize {
        self.prompt_cursor.unwrap_or(self.cmd.len())
    }

    pub fn prompt_replace(&mut self, range: Range<usize>, text: &str) {
        let end = range.start + text.len();
        self.cmd.replace_range(range, text);
        // Insertion can join a following combining mark into the same grapheme.
        self.prompt_cursor = if end == self.cmd.len() {
            None
        } else {
            let mut cursor = GraphemeCursor::new(end, self.cmd.len(), true);
            if cursor.is_boundary(&self.cmd, 0).unwrap() {
                Some(end)
            } else {
                cursor
                    .next_boundary(&self.cmd, 0)
                    .unwrap()
                    .filter(|&i| i < self.cmd.len())
            }
        };
        if let InputState::Picker(files) = &mut self.interaction.input {
            files.filter(&self.cmd);
        }
        self.interaction.completion = None;
        if self.mode() == Mode::Search {
            self.preview_search();
        }
    }

    pub fn prompt_key(&mut self, k: K, m: M) -> bool {
        let pos = self.prompt_pos();
        let (left, right) = self.cmd.split_at(pos);
        let sep = |s: &str| s.chars().next().is_some_and(|c| c.is_whitespace() || is_separator(c));
        let prev = || left.grapheme_indices(true).next_back().map_or(0, |(i, _)| i);
        let next = || pos + right.graphemes(true).next().map_or(0, str::len);
        let prev_word = || {
            let mut it = left.grapheme_indices(true).rev().peekable();
            while it.next_if(|(_, g)| sep(g)).is_some() {}
            while it.next_if(|(_, g)| !sep(g)).is_some() {}
            it.next().map_or(0, |(i, g)| i + g.len())
        };
        let next_word = || {
            let mut it = right.grapheme_indices(true).peekable();
            while it.next_if(|(_, g)| !sep(g)).is_some() {}
            while it.next_if(|(_, g)| sep(g)).is_some() {}
            it.next().map_or(self.cmd.len(), |(i, _)| pos + i)
        };
        let (dest, delete) = match (m, k) {
            (M::CONTROL, K::Char('c')) => {
                self.key_with_register(K::Esc, &mut Vec::new());
                return true;
            }
            (M::ALT, K::Char('b')) | (M::CONTROL, K::Left) => (prev_word(), false),
            (M::ALT, K::Char('f')) | (M::CONTROL, K::Right) => (next_word(), false),
            (M::CONTROL, K::Char('b')) | (M::NONE, K::Left) => (prev(), false),
            (M::CONTROL, K::Char('f')) | (M::NONE, K::Right) => (next(), false),
            (M::CONTROL, K::Char('a')) | (M::NONE, K::Home) => (0, false),
            (M::CONTROL, K::Char('e')) | (M::NONE, K::End) => (self.cmd.len(), false),
            (M::CONTROL, K::Char('w') | K::Backspace) | (M::ALT, K::Backspace) => {
                (prev_word(), true)
            }
            (M::ALT, K::Char('d') | K::Delete) | (M::CONTROL, K::Delete) => (next_word(), true),
            (M::CONTROL, K::Char('u')) => (0, true),
            (M::CONTROL, K::Char('k')) => (self.cmd.len(), true),
            (M::CONTROL, K::Char('h')) | (M::NONE | M::SHIFT, K::Backspace) => (prev(), true),
            (M::CONTROL, K::Char('d')) | (M::NONE, K::Delete) => (next(), true),
            _ => return false,
        };
        if delete {
            self.prompt_replace(pos.min(dest)..pos.max(dest), "");
        } else {
            self.prompt_cursor = (dest < self.cmd.len()).then_some(dest);
            self.interaction.completion = None;
        }
        true
    }
}
