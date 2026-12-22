use std::{collections::HashMap, mem::take, ops::Range};

use tree_sitter::{InputEdit, Node, Point, Tree};

use super::highlight::{
    CHUNK, MarkdownTree, highlight_file_scopes, highlight_window, parse_markdown, restart, scopes,
    with_front_matter,
};

type Spans = Vec<(Range<usize>, usize)>;

/// Keep only the current Markdown parsing window, not the document snapshot.
#[derive(Default)]
pub struct HighlightCache {
    source: String,
    markdown: MarkdownTree,
    cuts: Vec<usize>,
    blocks: HashMap<String, (Spans, bool)>,
}

impl HighlightCache {
    fn parse(&mut self, text: &str) -> Tree {
        if text.len() > 2 * CHUNK {
            return parse_markdown(text, None);
        }
        if self.source != text {
            self.markdown.edit(|| difference(&self.source, text));
            self.source.clear();
            self.source.push_str(text);
        }
        self.markdown.tree(text).clone()
    }

    pub fn highlight(&mut self, text: &str, visible: Range<usize>, json: bool) -> Spans {
        if json || visible.is_empty() {
            *self = Self::default();
            return highlight_file_scopes(text, visible, json);
        }
        with_front_matter(text, visible, |body, visible| self.highlight_body(body, visible))
    }

    fn highlight_body(&mut self, text: &str, visible: Range<usize>) -> Spans {
        let (window, tree) = highlight_window(text, &visible, |s| self.parse(s));
        let slice = &text[window.clone()];
        // A single long line or open fence can prevent any restart point.
        if slice.len() > 2 * CHUNK {
            *self = Self::default();
            return scopes(text, visible, "markdown", window);
        }
        let tree = tree.unwrap_or_else(|| self.parse(slice));
        let cuts = &mut self.cuts;
        cuts.clear();
        cuts.push(0);
        let local = visible.start - window.start..visible.end - window.start;
        boundaries(tree.root_node(), slice, &local, cuts);
        if *cuts.last().unwrap() < local.end {
            cuts.push(slice.len());
        }

        // Tree-sitter's highlight API parses its own input, including injected
        // languages. Reuse only complete, independently parseable source blocks.
        let mut out = Vec::new();
        for pair in cuts.windows(2) {
            let block = &slice[pair[0]..pair[1]];
            let base = window.start + pair[0];
            if block.len() > CHUNK {
                out.extend(scopes(text, visible.clone(), "markdown", base..base + block.len()));
                continue;
            }
            let (spans, used) = match self.blocks.get_mut(block) {
                Some(cached) => cached,
                None => self.blocks.entry(block.to_owned()).or_insert_with(|| {
                    (scopes(block, 0..block.len(), "markdown", 0..block.len()), false)
                }),
            };
            *used = true;
            for (range, style) in spans.iter() {
                let start = (base + range.start).max(visible.start);
                let end = (base + range.end).min(visible.end);
                if start < end {
                    out.push((start..end, *style));
                }
            }
        }
        // Evict off-screen blocks without rebuilding the table on every scroll.
        self.blocks.retain(|_, (_, used)| take(used));
        out
    }
}

fn boundaries(parent: Node, text: &str, visible: &Range<usize>, cuts: &mut Vec<usize>) {
    for node in parent.named_children(&mut parent.walk()) {
        let at = node.start_byte();
        if at >= text.len() || *cuts.last().unwrap() >= visible.end {
            break;
        }
        if node.kind() == "section" {
            boundaries(node, text, visible, cuts);
        } else if restart(node, text) {
            if at <= visible.start {
                cuts[0] = at;
            } else {
                cuts.push(at);
            }
        }
    }
}

// A background worker may skip several versions. Describe the entire changed
// middle as one edit, including any change to the window's trailing boundary.
fn difference(old: &str, new: &str) -> InputEdit {
    let prefix = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    let start = old.floor_char_boundary(prefix);
    let suffix = old[start..]
        .bytes()
        .rev()
        .zip(new[start..].bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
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
        let fresh = parse_markdown(text, None);
        assert_eq!(tree.root_node().to_sexp(), fresh.root_node().to_sexp());
        assert_eq!(tree.root_node().range(), fresh.root_node().range());
    }
}

#[test]
fn cached_colors_match_fresh_highlighting_after_edits_and_scrolls() {
    let mut cache = HighlightCache::default();
    let styles = |spans: Spans| {
        spans
            .into_iter()
            .flat_map(|(r, style)| r.map(move |i| (i, style)))
            .collect::<Vec<_>>()
    };
    let tail = "**日本語**\n\n- [ ] task\n\n  nested\n\n> quote\n\n## End\n\n**日本語**\n\n";
    for prefix in [
        "",
        "# Title\r\n\r\n",
        "```json\n[true]\n\n",
        "```json\n[true]\n```\n\n",
        "title\n===\n\n[link][id]\n\n[id]: /url\n\n",
        "| a | b |\n|---|---|\n| 1 | 2 |\n\n",
        "    code\n\n",
        "\n\n",
    ] {
        let text = format!("{prefix}{tail}");
        for visible in [0..text.len(), prefix.len() + 2..text.len() - 4, 0..14] {
            assert_eq!(
                styles(cache.highlight(&text, visible.clone(), false)),
                styles(highlight_file_scopes(&text, visible.clone(), false)),
                "{prefix:?} {visible:?}"
            );
        }
    }
    let text = "# Heading\n\n**text** and `code`\n\n".repeat(2100);
    for visible in [0..750, 32500..33100, 41200..41900, text.len() - 300..text.len()] {
        assert_eq!(
            styles(cache.highlight(&text, visible.clone(), false)),
            styles(highlight_file_scopes(&text, visible, false))
        );
    }
}
