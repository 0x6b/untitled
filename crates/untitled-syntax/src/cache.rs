use std::ops::Range;

use tree_sitter::{InputEdit, Point, Tree};

use super::{MarkdownTree, highlight_file_scopes, highlight_window, scopes};

/// Keep only the current Markdown parsing window, not the document snapshot.
#[derive(Default)]
pub struct HighlightCache {
    source: String,
    markdown: MarkdownTree,
}

impl HighlightCache {
    fn parse(&mut self, text: &str) -> Tree {
        if self.source != text {
            self.markdown.edit(|| difference(&self.source, text));
            self.source.clear();
            self.source.push_str(text);
        }
        self.markdown.tree(text).clone()
    }

    pub fn highlight(
        &mut self,
        text: &str,
        visible: Range<usize>,
        json: bool,
    ) -> Vec<(Range<usize>, usize)> {
        if json || visible.is_empty() {
            return highlight_file_scopes(text, visible, json);
        }
        let (window, _) = highlight_window(text, &visible, |s| self.parse(s));
        scopes(text, visible, "markdown", window)
    }
}

// A background worker may skip several versions. Describe the entire changed
// middle as one edit, including any change to the window's trailing boundary.
fn difference(old: &str, new: &str) -> InputEdit {
    let prefix = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    let start = old.floor_char_boundary(prefix);
    let suffix = old[start..].bytes().rev().zip(new[start..].bytes().rev())
        .take_while(|(a, b)| a == b).count();
    let old_end = old.ceil_char_boundary(old.len() - suffix);
    let new_end = new.len() - (old.len() - old_end);
    let point = |s: &str| {
        let row = s.bytes().filter(|&b| b == b'\n').count();
        Point::new(row, s.rfind('\n').map_or(s.len(), |i| s.len() - i - 1))
    };
    InputEdit {
        start_byte: start,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: point(&old[..start]),
        old_end_position: point(&old[..old_end]),
        new_end_position: point(&new[..new_end]),
    }
}

#[test]
fn incremental_windows_match_fresh_trees_across_utf8_and_line_edits() {
    let mut cache = HighlightCache::default();
    for text in ["# 春\r\n\r\n猫", "# 昔\r\n\r\n猫", "# 昔\n\n犬", "```\n犬", "", "鳥\n"] {
        let tree = cache.parse(text);
        let fresh = super::parse_markdown(text, None);
        assert_eq!(tree.root_node().to_sexp(), fresh.root_node().to_sexp());
        assert_eq!(tree.root_node().range(), fresh.root_node().range());
    }
}
