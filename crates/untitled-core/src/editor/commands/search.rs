use std::mem::take;

use helix_core::regex::escape;
use regex_cursor::{Input, engines::meta::Regex, regex_automata::util::syntax::Config};

use super::*;

impl Editor {
    pub(super) fn search_selection(&mut self, doc: &Rope, sel: &Selection, boundaries: bool) {
        use helix_core::chars::char_is_word;
        let t = doc.slice(..);
        let word = |pos| t.get_char(pos).is_some_and(char_is_word);
        let mut alternatives = Vec::new();
        for r in sel {
            let mut pattern = escape(&r.fragment(t));
            if boundaries && word(r.from()) && (r.from() == 0 || !word(r.from() - 1)) {
                pattern.insert_str(0, r"\b");
            }
            if boundaries
                && r.to() > 0
                && r.to() < t.len_chars()
                && word(r.to() - 1)
                && !word(r.to())
            {
                pattern.push_str(r"\b");
            }
            if !alternatives.contains(&pattern) {
                alternatives.push(pattern);
            }
        }
        self.interaction.last_search = alternatives.join("|");
        self.msg = format!("Search: {}", self.interaction.last_search);
    }
    /// Counts above 1,000 are capped so common patterns need not scan every match.
    pub fn search_count(&self) -> Option<usize> {
        let InputState::Search(preview) = &self.interaction.input else { return None };
        let (query, regex) = self.interaction.search_regex.as_ref()?;
        if query != &self.cmd || query.is_empty() {
            return None;
        }
        Some(*preview.matches.get_or_init(|| {
            regex
                .find_iter(Input::new(self.buffer.text.as_str()))
                .take(1001)
                .count()
        }))
    }

    pub fn preview_search(&mut self) {
        let InputState::Search(preview) = &mut self.interaction.input else {
            return;
        };
        preview.matches.take();
        preview.stepped = false;
        let (reverse, extend) = (preview.reverse, preview.mode == Mode::Select);
        self.buffer.spans.clone_from(&preview.origin);
        self.buffer.normalize();
        self.msg.clear();
        self.search_matches(reverse, extend, 1);
    }

    pub fn step_search(&mut self, forward: bool) {
        let InputState::Search(preview) = &mut self.interaction.input else { return };
        let extend = preview.mode == Mode::Select;
        preview.stepped = true;
        self.search_matches(!forward, extend, 1);
    }

    pub fn finish_search(&mut self, accept: bool) {
        if accept && self.cmd.is_empty() {
            self.cmd = self.interaction.last_search.clone();
        }
        if !matches!(&self.interaction.input, InputState::Search(s) if s.stepped) {
            self.preview_search();
        }
        if let InputState::Search(preview) = &mut self.interaction.input {
            let SearchPreview { mode, origin, .. } = take(preview);
            self.set_mode(mode);
            if accept && self.msg.is_empty() {
                self.interaction.last_search = self.cmd.clone();
            } else {
                self.buffer.spans = origin;
                self.buffer.normalize();
                if !accept {
                    self.msg.clear();
                }
            }
        }
    }

    pub(super) fn search_matches(&mut self, reverse: bool, extend: bool, count: usize) {
        let query =
            if self.mode() == Mode::Search { &self.cmd } else { &self.interaction.last_search };
        if query.is_empty() {
            return;
        }
        let re = match &self.interaction.search_regex {
            Some((pattern, re)) if pattern == query => re,
            _ => {
                let config = Config::new()
                    .multi_line(true)
                    .case_insensitive(!query.chars().any(char::is_uppercase));
                match Regex::builder().syntax(config).build(query) {
                    Ok(re) => &self.interaction.search_regex.insert((query.clone(), re)).1,
                    Err(err) => {
                        self.msg = format!("Invalid regex: {err}");
                        return;
                    }
                }
            }
        };
        let doc = self.buffer.document();
        let mut sel = self.buffer.selection(&doc);
        for _ in 0..count {
            let primary = sel.primary();
            let input = || Input::new(self.buffer.text.as_str());
            let m = if reverse {
                re.find_iter(input().range(..doc.char_to_byte(primary.from())))
                    .last()
                    .or_else(|| re.find_iter(input()).last())
            } else {
                re.find(input().range(doc.char_to_byte(primary.to())..))
                    .or_else(|| re.find(input()))
            };
            let Some(m) = m else {
                self.msg = "No matches".into();
                break;
            };
            let r = Range::new(doc.byte_to_char(m.start()), doc.byte_to_char(m.end()))
                .with_direction(primary.direction());
            let i = sel.primary_index();
            sel = if extend { sel.push(r) } else { sel.replace(i, r) }
                .ensure_invariants(doc.slice(..));
        }
        self.buffer.set_selection(&doc, sel);
    }
}

#[test]
fn selected_search_distinguishes_whole_words_from_substrings() {
    for (bounded, expected) in [(true, 8), (false, 3)] {
        let mut e = Editor {
            buffer: Buffer {
                text: "a cat x a".to_owned().into(),
                ..Default::default()
            },
            ..Default::default()
        };
        if bounded {
            e.key(K::Char('*'));
        } else {
            e.alt('*');
        }
        e.key(K::Char('n'));
        assert_eq!(e.buffer.head, expected);
    }
}

#[test]
fn search_previews_wraps_and_restores_cancelled_selections() {
    let mut e = Editor {
        buffer: Buffer {
            text: "猫 Cat 犬 cat".to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    for c in "/ca.".chars() {
        e.key(K::Char(c));
    }
    assert_eq!(e.search_count(), Some(2));
    e.key(K::Char('x'));
    assert_eq!(e.search_count(), Some(0));
    e.key(K::Backspace);
    assert_eq!(e.search_count(), Some(2));
    assert_eq!(e.buffer.head, "猫 Ca".len());
    e.step_search(true);
    assert_eq!(e.buffer.head, "猫 Cat 犬 ca".len());
    e.key(K::Enter);
    assert_eq!(e.buffer.head, "猫 Cat 犬 ca".len());
    e.key(K::Char('n'));
    e.key(K::Char('N'));
    assert_eq!(e.buffer.head, "猫 Cat 犬 ca".len());
    e.key(K::Char('n'));
    assert_eq!(e.buffer.head, "猫 Ca".len());
    for c in "/犬".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Esc);
    assert_eq!(e.buffer.head, "猫 Ca".len());
    e.key(K::Char('v'));
    e.key(K::Char('n'));
    let mut register = Vec::new();
    e.key_with_register(K::Char('y'), &mut register);
    assert_eq!(register, ["Cat", "cat"]);
}
