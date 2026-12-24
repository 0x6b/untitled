use std::collections::BTreeMap;

use helix_core::{
    graphemes::ensure_grapheme_boundary_prev,
    line_ending::auto_detect_line_ending,
    match_brackets::{PAIRS, get_pair},
    search::find_nth_char,
    textobject::{TextObject, textobject_paragraph, textobject_word},
};

use super::*;

#[derive(Copy, Clone, PartialEq)]
pub enum MatchKey {
    Paragraph(Direction),
    Find(Direction, bool),
    Menu,
    Object(TextObject),
    Add,
    Delete,
    Replace,
    With(char),
}

fn paired_bounds(doc: &Rope, r: Range, target: char, count: usize) -> Option<(usize, usize)> {
    let specified = (target != 'm').then(|| get_pair(target));
    let mut opened = std::collections::HashMap::<char, Vec<usize>>::new();
    let mut found = Vec::new();
    let mut escaped = false;
    for (i, ch) in doc.chars().enumerate() {
        let pair = get_pair(ch);
        if !escaped && specified.map_or_else(|| PAIRS.contains(&pair), |s| s == pair) {
            let stack = opened.entry(pair.0).or_default();
            if ch == pair.1
                && let Some(start) = stack.pop()
            {
                if start <= r.from() && i + 1 >= r.to() {
                    found.push((start, i));
                }
            } else if ch == pair.0 {
                stack.push(i);
            }
        }
        escaped = ch == '\\' && !escaped;
        if i >= r.to()
            && opened
                .values()
                .all(|stack| stack.first().is_none_or(|&start| start > r.from()))
        {
            break;
        }
    }
    found.sort_unstable_by_key(|&(start, end)| end - start);
    found.get(count - 1).copied()
}

fn enclosing(doc: &Rope, r: Range, ch: char, n: usize) -> Option<(usize, usize)> {
    let text = doc.slice(..);
    let (open, close) = get_pair(ch);
    let last = prev_grapheme_boundary(text, r.to()).max(r.from());
    if ch == 'm' || open != close || (r.from() == last && text.get_char(last) == Some(ch)) {
        return paired_bounds(doc, r, ch, n);
    }
    // List markers and spaces earlier in the document don't establish pairs.
    let find = |mut pos, dir| {
        let mut remaining = n;
        loop {
            let i = find_nth_char(1, text, ch, pos, dir)?;
            if ch == ' ' || text.chars_at(i).reversed().take_while(|&c| c == '\\').count() % 2 == 0
            {
                remaining -= 1;
                if remaining == 0 {
                    return Some(i);
                }
            }
            pos = i + usize::from(dir == Direction::Forward);
        }
    };
    let left = find((r.from() + 1).min(text.len_chars()), Direction::Backward)?;
    let right = find(last, Direction::Forward)?;
    (left < right).then_some((left, right))
}

impl Editor {
    pub(super) fn match_key(
        &mut self,
        doc: Rope,
        sel: Selection,
        pending: MatchKey,
        key: K,
        n: usize,
        extend: bool,
    ) -> Option<MatchKey> {
        use MatchKey::*;
        let text = doc.slice(..);
        match (pending, key) {
            (Find(dir, inclusive), K::Char(_) | K::Enter | K::Tab) => {
                let target = match key {
                    K::Char(c) => c,
                    K::Enter => '\n',
                    _ => '\t',
                };
                let after = sel.transform(|r| {
                    let cursor = r.cursor(text);
                    let forward = dir == Direction::Forward;
                    let start = if forward { next_grapheme_boundary(text, cursor) } else { cursor };
                    let adjacent =
                        if forward { start } else { prev_grapheme_boundary(text, start) };
                    let adjacent_matches = text
                        .slice(adjacent..next_grapheme_boundary(text, adjacent))
                        .chars()
                        .any(|c| c == target);
                    let Some(pos) = find_nth_char(
                        n + usize::from(!inclusive && adjacent_matches),
                        text,
                        target,
                        start,
                        dir,
                    ) else {
                        return r;
                    };
                    let pos = ensure_grapheme_boundary_prev(text, pos);
                    let dest = if inclusive {
                        pos
                    } else if forward {
                        prev_grapheme_boundary(text, pos)
                    } else {
                        next_grapheme_boundary(text, pos)
                    };
                    let anchor = if extend { r } else { Range::point(cursor) };
                    anchor.put_cursor(text, dest, true)
                });
                self.buffer.set_selection(&doc, after);
                None
            }
            (Replace, K::Char(old)) => Some(With(old)),
            (Object(kind), K::Char(ch)) => {
                let after = sel.transform(|r| match ch {
                    'w' | 'W' => textobject_word(text, r, kind, n, ch == 'W'),
                    'p' => textobject_paragraph(text, r, kind, n),
                    _ if ch == 'm' || !ch.is_ascii_alphanumeric() => enclosing(&doc, r, ch, n)
                        .map_or(r, |(a, b)| {
                            let selected = if kind == TextObject::Inside {
                                Range::new(next_grapheme_boundary(text, a), b)
                            } else {
                                Range::new(a, next_grapheme_boundary(text, b))
                            };
                            selected.with_direction(r.direction())
                        }),
                    _ => r,
                });
                self.buffer.set_selection(&doc, after);
                None
            }
            (Add, K::Char(_) | K::Enter) => {
                let (a, b) = if let K::Char(ch) = key {
                    let (a, b) = get_pair(ch);
                    (a.to_string(), b.to_string())
                } else {
                    let nl = auto_detect_line_ending(&doc).map_or("\n", |e| e.as_str());
                    (nl.to_owned(), nl.to_owned())
                };
                let width = a.chars().count() + b.chars().count();
                let mut changes = Vec::new();
                let ranges = sel
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        changes.push((r.from(), r.from(), Some(a.as_str().into())));
                        changes.push((r.to(), r.to(), Some(b.as_str().into())));
                        Range::new(r.from() + i * width, r.to() + (i + 1) * width)
                            .with_direction(r.direction())
                    })
                    .collect();
                let tx = Transaction::change(&doc, changes.into_iter())
                    .with_selection(Selection::new(ranges, sel.primary_index()));
                self.set_mode(Mode::Normal);
                self.apply(doc, sel, &tx, Placement::Transaction);
                None
            }
            (action @ (With(_) | Delete), K::Char(ch)) => {
                let (target, new) = match action {
                    With(old) => (old, Some(get_pair(ch))),
                    _ => (ch, None),
                };
                let mut changes = BTreeMap::new();
                for &r in &sel {
                    let Some((a, b)) = enclosing(&doc, r, target, n) else {
                        self.msg = "Surround pair not found at every selection".into();
                        return None;
                    };
                    if changes.insert(a, new.map(|p| p.0)).is_some()
                        || changes.insert(b, new.map(|p| p.1)).is_some()
                    {
                        self.msg = "Selections share a surround pair".into();
                        return None;
                    }
                }
                let tx = Transaction::change(
                    &doc,
                    changes
                        .into_iter()
                        .map(|(pos, ch)| (pos, pos + 1, ch.map(|c| c.to_string().into()))),
                );
                self.set_mode(Mode::Normal);
                self.apply(doc, sel, &tx, Placement::Transaction);
                None
            }
            _ => None,
        }
    }
}

#[test]
fn find_and_till_distinguish_direction_count_and_adjacent_targets() {
    for (keys, expected) in [
        ("t猫y", "a猫\r\nb"),
        ("2f猫y", "a猫\r\nb猫"),
        ("geglT猫y", "\r\nb猫z"),
        ("geglF猫y", "猫z"),
    ] {
        let mut e = Editor {
            buffer: Buffer {
                text: "a猫\r\nb猫z".to_owned().into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut register = Vec::new();
        for c in keys.chars() {
            e.key_with_register(K::Char(c), &mut register);
        }
        assert_eq!(register, [expected], "{keys}");
    }
}

#[test]
fn selects_inside_and_around_text_objects() {
    for (text, keys, expected) in [
        ("foo-bar baz", "miwy", "foo"),
        ("foo-bar baz", "maWy", "foo-bar "),
        ("a\nb\n\nc", "mipy", "a\nb\n"),
        ("a\nb\n\nc", "mapy", "a\nb\n\n"),
        ("* list: *日本語*", "10lmi*y", "日本語"),
        ("* list: **日本語**", "11lmi*y", "日本語"),
        (r"*猫\*犬*", "lmi*y", r"猫\*犬"),
        ("one two 日本語 four", "9lmi y", "日本語"),
        ("| before |猫犬|", "10lma|y", "|猫犬|"),
        ("_ before __猫犬__", "11l2mi_y", "_猫犬_"),
        ("「['猫']」", "3lmi'y", "猫"),
        ("「['猫']」", "3lmamy", "'猫'"),
        ("「['猫']」", "3l2mamy", "['猫']"),
        ("「['猫']」", "3lma「y", "「['猫']」"),
    ] {
        let mut e = Editor {
            buffer: Buffer { text: text.to_owned().into(), ..Default::default() },
            ..Default::default()
        };
        let mut register = Vec::new();
        for ch in keys.chars() {
            e.key_with_register(K::Char(ch), &mut register);
        }
        assert_eq!(register, [expected], "{keys}");
    }
}

#[test]
fn surround_edits_use_the_same_pair_as_text_objects() {
    for (keys, expected) in [("10lma_md_", "_ before 猫犬"), ("10lmi_mr_(", "_ before (猫犬)")]
    {
        let mut e = Editor {
            buffer: Buffer {
                text: "_ before _猫犬_".to_owned().into(),
                ..Default::default()
            },
            ..Default::default()
        };
        for c in keys.chars() {
            e.key(K::Char(c));
        }
        assert_eq!(e.buffer.text.as_str(), expected, "{keys}");
    }
}

#[test]
fn edits_surrounds_across_selections_as_one_change() {
    let mut e = Editor {
        buffer: Buffer {
            text: "猫\n犬".to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    for (keys, expected) in
        [("Cms(", "(猫)\n(犬)"), ("mr([", "[猫]\n[犬]"), ("mdm", "猫\n犬"), ("u", "[猫]\n[犬]")]
    {
        for ch in keys.chars() {
            e.key(K::Char(ch));
        }
        assert_eq!(e.buffer.text.as_str(), expected, "{keys}");
    }
}
