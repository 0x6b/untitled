use alloc::vec::Vec;

use helix_core::{Rope, Selection};
use tree_sitter::{InputEdit, Point, Tree};
use untitled_syntax::MarkdownTree;
use untitled_text::ByteEdit;

#[derive(Default)]
pub struct Markdown {
    syntax: MarkdownTree,
    pub expansions: Vec<Selection>,
}

impl Markdown {
    pub fn edit(&mut self, old: &Rope, new: &Rope, edits: &[ByteEdit]) {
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

    pub fn tree(&mut self, text: &str) -> &Tree {
        self.syntax.tree(text)
    }

    pub fn marker(&mut self, text: &str, at: usize, quote: bool) -> bool {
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
impl Markdown {
    /// Only the middle cell of a parsed task marker is interactive.
    pub fn task_at(&mut self, text: &str, at: usize) -> Option<&'static str> {
        let start = at.checked_sub(1)?;
        let replacement = match text.as_bytes().get(start..at + 2)? {
            b"[ ]" | b"[\t]" => "x",
            b"[x]" | b"[X]" => " ",
            _ => return None,
        };
        let node = self
            .tree(text)
            .root_node()
            .named_descendant_for_byte_range(at, at + 1)?;
        matches!(node.kind(), "task_list_marker_checked" | "task_list_marker_unchecked")
            .then_some(replacement)
    }
}
