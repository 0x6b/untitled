use std::collections::BTreeMap;

use newline::Markdown;

use super::*;

impl Markdown {
    /// Only the middle cell of a parsed task marker is interactive.
    pub(super) fn task_at(&mut self, text: &str, at: usize) -> Option<&'static str> {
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

impl Editor {
    /// Match the line-based ToggleTask command, not just a click inside the checkbox.
    pub fn task_at(&self, byte: usize) -> bool {
        let text = self.buffer.text.as_str();
        if byte >= text.len() {
            return false;
        }
        let doc = self.buffer.document();
        let line = doc.byte_to_line(byte);
        let start = doc.line_to_byte(line);
        let end = doc.line_to_byte(line + 1);
        let mut markdown = Markdown::default();
        text[start..end]
            .match_indices('[')
            .any(|(offset, _)| markdown.task_at(text, start + offset + 1).is_some())
    }

    pub fn toggle_task_at(&mut self, at: usize) {
        let Some(value) = self.buffer.markdown.task_at(&self.buffer.text, at) else { return };
        let doc = self.buffer.document();
        let changes = BTreeMap::from([(doc.byte_to_char(at), value)]);
        self.apply_tasks(doc, changes);
    }

    pub(crate) fn toggle_tasks(&mut self, at_cursor: bool) {
        let doc = self.buffer.document();
        let sel = self.buffer.selection(&doc);
        let text = self.buffer.text.as_str();
        let mut changes = BTreeMap::new();
        let mut check = |at| {
            if let Some(value) = self.buffer.markdown.task_at(text, at) {
                changes.insert(doc.byte_to_char(at), value);
            }
        };
        for r in &sel {
            if at_cursor {
                check(doc.char_to_byte(r.cursor(doc.slice(..))));
            } else {
                let (first, last) = r.line_range(doc.slice(..));
                for line in first..=last {
                    let start = doc.line_to_byte(line);
                    let end = doc.line_to_byte((line + 1).min(doc.len_lines()));
                    for (offset, _) in text[start..end].match_indices('[') {
                        check(start + offset + 1);
                    }
                }
            }
        }
        self.apply_tasks(doc, changes);
    }

    fn apply_tasks(&mut self, doc: Rope, changes: BTreeMap<usize, &'static str>) {
        if !changes.is_empty() {
            let sel = self.buffer.selection(&doc);
            let tx = Transaction::change(
                &doc,
                changes.into_iter().map(|(pos, s)| (pos, pos + 1, Some(s.into()))),
            )
            .with_selection(sel.clone());
            self.apply(doc, sel, &tx, Placement::Transaction);
        }
    }
}

#[test]
fn task_lookup_requires_a_marker_on_the_clicked_line() {
    let text = "> - [X] 猫\n\n```\n- [ ] code\n```\n[ ] link";
    let e = Editor::from_text(text.into());
    assert!(e.task_at(text.find('猫').unwrap()));
    assert!(!e.task_at(text.find("code").unwrap()));
    assert!(!e.task_at(text.find("link").unwrap()));
    assert!(!e.task_at(text.len()));
}
