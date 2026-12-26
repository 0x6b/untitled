use alloc::{string::String, vec::Vec};

use super::Buffer;
pub struct Heading {
    pub offset: usize,
    pub depth: usize,
    pub parent: Option<usize>,
    pub title: String,
    pub line: usize,
}
impl Buffer {
    pub fn headings(&mut self) -> Vec<Heading> {
        let text = self.text.as_str();
        let tree = self.markdown.tree(text);
        let mut cursor = tree.walk();
        let mut parents: Vec<(usize, usize)> = Vec::new();
        let mut offsets = Vec::new();
        'walk: loop {
            let node = cursor.node();
            if matches!(node.kind(), "atx_heading" | "setext_heading") {
                let level = if node.kind() == "atx_heading" {
                    node.named_child(0).unwrap().byte_range().len()
                } else if node
                    .named_child(u32::try_from(node.named_child_count() - 1).unwrap())
                    .unwrap()
                    .kind()
                    == "setext_h1_underline"
                {
                    1
                } else {
                    2
                };
                let content = node
                    .child_by_field_name("heading_content")
                    .map_or("", |n| &text[n.byte_range()]);
                let mut title = content.split_whitespace().collect::<Vec<_>>().join(" ");
                if node.kind() == "atx_heading" && title.ends_with('#') {
                    let prefix = title.trim_end_matches('#');
                    if prefix.is_empty() || prefix.ends_with(' ') {
                        title.truncate(prefix.trim_end().len());
                    }
                }
                title.retain(|c| !c.is_control());
                if title.is_empty() {
                    title.push_str("(untitled heading)");
                }
                parents.retain(|(l, _)| *l < level);
                let parent = parents.last().map(|&(_, i)| i);
                parents.push((level, offsets.len()));
                offsets.push(Heading {
                    offset: node.start_byte(),
                    depth: parents.len() - 1,
                    parent,
                    title,
                    line: node.start_position().row + 1,
                });
            } else if cursor.goto_first_child() {
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    break 'walk;
                }
            }
        }
        offsets
    }
}
