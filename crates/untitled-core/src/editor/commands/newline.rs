use tree_sitter::{InputEdit, Node, Point, Tree};
use untitled_syntax::MarkdownTree;
use untitled_text::ByteEdit;

use super::*;

#[derive(Default)]
pub(in crate::editor) struct Markdown {
    syntax: MarkdownTree,
    pub(in crate::editor) expansions: Vec<Selection>,
}

impl Markdown {
    pub(in crate::editor) fn edit(&mut self, old: &Rope, new: &Rope, edits: &[ByteEdit]) {
        self.expansions.clear();
        self.syntax.edit(|| {
            let start = edits[0].old.start;
            let last = edits.last().unwrap();
            let (end, after) = (last.old.end, last.new_end);
            let point = |doc: &Rope, byte| {
                let row = doc.byte_to_line(byte);
                Point::new(row, byte - doc.line_to_byte(row))
            };
            InputEdit {
                start_byte: start,
                old_end_byte: end,
                new_end_byte: after,
                start_position: point(old, start),
                old_end_position: point(old, end),
                new_end_position: point(new, after),
            }
        });
    }

    pub(in crate::editor) fn tree(&mut self, text: &str) -> &Tree {
        self.syntax.tree(text)
    }

    fn marker(&mut self, text: &str, at: usize, quote: bool) -> bool {
        let node = self
            .tree(text)
            .root_node()
            .named_descendant_for_byte_range(at, at + 1);
        node.is_some_and(|n| {
            if quote {
                matches!(n.kind(), "block_quote_marker" | "block_continuation")
            } else {
                n.kind().starts_with("list_marker_")
            }
        })
    }
}

pub(super) fn list_tab(
    doc: &Rope,
    text: &str,
    root: Node<'_>,
    start: usize,
    end: usize,
    at: usize,
    back: bool,
) -> Option<Vec<(usize, usize, String)>> {
    let line = &text[start..end];
    let marker = end - line.trim_start_matches([' ', '\t', '>']).len();
    if marker == end {
        return None;
    }
    // At EOF the parser can put a bare marker under ERROR instead of list_item.
    // Give it a temporary body so Tab can find the previous item and its width.
    let mut completed = MarkdownTree::default();
    let root = if end == text.len() && root.has_error() && line.ends_with([' ', '\t']) {
        completed.tree(&format!("{text}x")).root_node()
    } else {
        root
    };
    let node = root.named_descendant_for_byte_range(marker, marker + 1)?;
    if !node.kind().starts_with("list_marker_") {
        return None;
    }
    let marker_end = |marker: Node<'_>| {
        marker.start_byte() + text[marker.byte_range()].trim_end_matches([' ', '\t']).len()
    };
    let after = marker_end(node);
    let body = end - text[after..end].trim_start_matches([' ', '\t']).len();
    if at > body {
        return None;
    }
    let item = node.parent()?;
    let prefix = text[start..marker].trim_end_matches([' ', '\t']);
    let changes = || {
        let other = if back {
            let parent = item.parent()?.parent()?;
            (parent.kind() == "list_item").then_some(parent)?
        } else {
            item.prev_named_sibling()?
        };
        let other = other
            .named_child(0)
            .filter(|n| n.kind().starts_with("list_marker_"))?;
        let other_line = other.start_position().row;
        let other_start = doc.line_to_byte(other_line);
        let other_end = doc.char_to_byte(line_end_char_index(&doc.slice(..), other_line));
        let other_marker = other_end
            - text[other_start..other_end]
                .trim_start_matches([' ', '\t', '>'])
                .len();
        let other_prefix = &text[other_start..other_marker];
        let current_prefix = &text[start..marker];
        if !other_prefix.starts_with(prefix)
            || other_prefix[prefix.len()..].contains(['\t', '>'])
            || current_prefix[prefix.len()..].contains('\t')
        {
            return None;
        }
        let target = if back {
            other_marker - other_start
        } else {
            let tail = &text[marker_end(other)..other_end];
            let padding = &tail[..tail.len() - tail.trim_start_matches([' ', '\t']).len()];
            let width = if padding.starts_with('\t') {
                4 - (marker_end(other) - other_start) % 4
            } else {
                padding.len()
            };
            marker_end(other) - other_start + if (1..=4).contains(&width) { width } else { 1 }
        };
        let current = marker - start;
        let width =
            if back { current.checked_sub(target)? } else { target.checked_sub(current)? };
        if width == 0 {
            return None;
        }
        let first = doc.byte_to_line(start);
        // A non-1 ordered marker cannot interrupt the parent's paragraph in CommonMark.
        let needs_blank = !back
            && matches!(node.kind(), "list_marker_dot" | "list_marker_parenthesis")
            && text[marker..after - 1].parse::<u32>().is_ok_and(|n| n != 1)
            && first.checked_sub(1).is_some_and(|row| {
                let previous = &text[doc.line_to_byte(row)..start];
                !previous.trim_matches([' ', '\t', '\r', '\n', '>']).is_empty()
            });
        let last_line = doc.byte_to_line(item.end_byte().saturating_sub(1));
        let mut edits = Vec::new();
        for row in first..=last_line {
            let start = doc.line_to_byte(row);
            let end = doc.char_to_byte(line_end_char_index(&doc.slice(..), row));
            let Some(rest) = text[start..end].strip_prefix(prefix) else { continue };
            let pos = start + prefix.len();
            if rest.trim().is_empty() {
                continue;
            }
            if back {
                let remove = rest.bytes().take(width).take_while(|&b| b == b' ').count();
                if remove > 0 {
                    edits.push((pos, pos + remove, String::new()));
                }
            } else {
                let mut spaces = " ".repeat(width);
                if row == first && needs_blank {
                    let nl = auto_detect_line_ending(doc).map_or("\n", |e| e.as_str());
                    spaces = format!("{nl}{prefix}{spaces}");
                }
                edits.push((pos, pos, spaces));
            }
        }
        Some(edits)
    };
    Some(changes().unwrap_or_default())
}

impl Editor {
    pub(super) fn insert_markdown_newline(&mut self, keep_indent: bool) {
        let doc = self.buffer.document();
        let sel = self.buffer.selection(&doc);
        let text = self.buffer.text.as_str();
        let nl = if self.buffer.has_crlf() { "\r\n" } else { "\n" };
        let mut previous = None;
        let mut following = sel.iter().skip(1);
        let mut toggled = BTreeSet::new();
        let tx = Transaction::change_by_selection(&doc, &sel, |r| {
            let line = doc.char_to_line(r.from());
            let start = doc.line_to_byte(line);
            let at = doc.char_to_byte(r.from());
            let left = &text[start..at];
            let spaces = |s: &str| s.len() - s.trim_start_matches([' ', '\t']).len();
            let mut i = spaces(left);
            if keep_indent {
                return (r.from(), r.to(), Some(format!("{nl}{}", &left[..i]).into()));
            }
            let next = following.next();
            if r.is_empty() && i == left.len() {
                let end = line_end_char_index(&doc.slice(..), line);
                let indent = &text[start..doc.char_to_byte(end)];
                if !indent.is_empty() && indent[i..].trim_matches([' ', '\t']).is_empty() {
                    // Only the last caret on a blank line removes indentation.
                    let pos = previous.unwrap_or(0);
                    if next.is_some_and(|n| n.from() <= end) {
                        return (pos, pos, None);
                    }
                    let spaces = indent.len() - indent.trim_end_matches(' ').len();
                    let from = end - spaces.clamp(1, MARKDOWN_TAB_WIDTH);
                    previous = Some(end);
                    return (from.max(pos), end, None);
                }
            }
            let prev = previous.replace(r.to());
            if r.from() == r.to() {
                let center =
                    if text.as_bytes().get(at) == Some(&b']') { at.saturating_sub(1) } else { at };
                if let Some(value) = self.buffer.markdown.task_at(text, center) {
                    let pos = doc.byte_to_char(center);
                    if toggled.insert(pos) {
                        return (pos, pos + 1, Some(value.into()));
                    }
                    return (r.head, r.head, None);
                }
            }
            let mut last_quote = None;
            while left[i..].starts_with('>') && self.buffer.markdown.marker(text, start + i, true) {
                last_quote = Some(i);
                i += 1;
                i += spaces(&left[i..]);
            }
            let mut prefix = left[..i].to_owned();
            let rest = &left[i..];
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            let bullet = rest.starts_with(['-', '+', '*']);
            let ordered = (1..=9).contains(&digits) && rest[digits..].starts_with(['.', ')']);
            let mut empty_from = last_quote.filter(|_| rest.is_empty());
            if (bullet || ordered) && self.buffer.markdown.marker(text, start + i, false) {
                let end = digits + 1;
                let gap = spaces(&rest[end..]);
                if gap > 0 || rest.len() == end {
                    if ordered {
                        prefix.push_str(&(rest[..digits].parse::<u32>().unwrap() + 1).to_string());
                    }
                    prefix.push_str(&rest[digits..end]);
                    let mut body = &rest[end + gap..];
                    if gap == 0 {
                        prefix.push(' ');
                    } else {
                        prefix.push_str(&rest[end..end + gap]);
                    }
                    if body.starts_with("[ ]") || body.starts_with("[x]") || body.starts_with("[X]")
                    {
                        let gap = spaces(&body[3..]);
                        if gap > 0 || body.len() == 3 {
                            prefix.push_str("[ ] ");
                            body = &body[3 + gap..];
                        }
                    }
                    empty_from = body.is_empty().then_some(i);
                }
            }
            if let Some(i) = empty_from
                && r.from() == r.to()
                && r.head == line_end_char_index(&doc.slice(..), line)
                && prev.is_none_or(|end| end < doc.byte_to_char(start + i))
            {
                return (doc.byte_to_char(start + i), r.to(), None);
            }
            (r.from(), r.to(), Some(format!("{nl}{prefix}").into()))
        });
        if toggled.is_empty() {
            self.apply(doc, sel, &tx, Placement::EndOfEdit);
        } else {
            let after = sel.clone().transform(|r| {
                let assoc = if toggled.contains(&r.head) { Assoc::Before } else { Assoc::After };
                Range::point(tx.changes().map_pos(r.to(), assoc))
            });
            self.apply(doc, sel, &tx.with_selection(after), Placement::Transaction);
        }
    }
}
