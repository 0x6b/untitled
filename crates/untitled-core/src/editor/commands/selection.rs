use std::iter::successors;

use tree_sitter::{Node, Parser};
use tree_sitter_md::INLINE_LANGUAGE;

use super::*;

fn ancestors(node: Option<Node<'_>>) -> impl Iterator<Item = Node<'_>> {
    successors(node, Node::parent)
}

impl Buffer {
    pub(super) fn syntax_selection(
        &mut self,
        doc: &Rope,
        sel: Selection,
        expand: bool,
    ) -> Selection {
        let history = &mut self.markdown.expansions;
        if history.last() != Some(&sel) {
            history.clear();
        }
        if !expand {
            history.pop();
            return history.last().cloned().unwrap_or(sel);
        }
        let root = self.markdown.tree(&self.text).root_node();
        let mut inline = None;
        let next = sel
            .clone()
            .transform(|r| {
                let from = doc.char_to_byte(r.from());
                let to = doc.char_to_byte(r.to());
                let mut best = None;
                let mut consider = |start, end| {
                    if start <= from
                        && end >= to
                        && (start < from || end > to)
                        && best.is_none_or(|(a, b)| end - start < b - a)
                    {
                        best = Some((start, end));
                    }
                };
                let line = doc.byte_to_line(from);
                consider(doc.line_to_byte(line), doc.line_to_byte((line + 1).min(doc.len_lines())));
                for node in ancestors(root.named_descendant_for_byte_range(from, to)) {
                    match node.kind() {
                        "inline" | "pipe_table_cell" => {
                            let start = node.start_byte();
                            if inline.as_ref().is_none_or(|(at, _)| *at != start) {
                                let mut parser = Parser::new();
                                parser.set_language(&INLINE_LANGUAGE.into()).unwrap();
                                inline = parser
                                    .parse(&self.text[node.byte_range()], None)
                                    .map(|t| (start, t));
                            }
                            if let Some((_, tree)) = &inline {
                                let leaf = tree
                                    .root_node()
                                    .named_descendant_for_byte_range(from - start, to - start);
                                for part in ancestors(leaf) {
                                    if part.kind() != "inline"
                                        && !part.kind().ends_with("delimiter")
                                    {
                                        consider(
                                            start + part.start_byte(),
                                            start + part.end_byte(),
                                        );
                                    }
                                }
                            }
                            if node.kind() == "pipe_table_cell" {
                                consider(start, node.end_byte());
                            }
                        }
                        "paragraph"
                        | "atx_heading"
                        | "setext_heading"
                        | "list_item"
                        | "list"
                        | "block_quote"
                        | "section"
                        | "document"
                        | "fenced_code_block"
                        | "indented_code_block"
                        | "pipe_table"
                        | "code_fence_content" => {
                            let start = node.start_byte();
                            let bol = doc.line_to_byte(doc.byte_to_line(start));
                            if self.text[bol..start].bytes().all(|b| matches!(b, b' ' | b'\t')) {
                                let last = doc.byte_to_line(node.end_byte().saturating_sub(1));
                                consider(bol, doc.line_to_byte((last + 1).min(doc.len_lines())));
                            }
                        }
                        _ => (),
                    }
                }
                best.map_or(r, |(a, b)| {
                    Range::new(doc.byte_to_char(a), doc.byte_to_char(b))
                        .with_direction(r.direction())
                })
            })
            .ensure_invariants(doc.slice(..));
        if next != sel {
            let history = &mut self.markdown.expansions;
            if history.is_empty() {
                history.push(sel);
            }
            history.push(next.clone());
        }
        next
    }
}
