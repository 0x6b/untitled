use std::{
    collections::BTreeMap,
    iter::{once, successors},
};

use pulldown_cmark::{Event, Options, Parser, Tag};
use tree_sitter::Node;

use super::{newline::list_tab, *};

fn cells(row: Node<'_>) -> Vec<Node<'_>> {
    row.named_children(&mut row.walk())
        .filter(|n| matches!(n.kind(), "pipe_table_cell" | "pipe_table_delimiter_cell"))
        .collect()
}

fn is_table_row(n: &Node<'_>) -> bool {
    matches!(n.kind(), "pipe_table_header" | "pipe_table_delimiter_row" | "pipe_table_row")
}

impl Editor {
    pub(super) fn insert_tab(&mut self, doc: Rope, sel: Selection, back: bool) {
        let (text, markdown) = self.buffer.markdown();
        let root = markdown.tree(text).root_node();
        let mut inserts = BTreeMap::new();
        let mut targets = Vec::with_capacity(sel.len());
        for r in &sel {
            let at = doc.char_to_byte(r.head);
            let line = doc.byte_to_line(at);
            let start = doc.line_to_byte(line);
            let end = doc.char_to_byte(line_end_char_index(&doc.slice(..), line));
            let probe = at.min(end.saturating_sub(1)).max(start);
            let leaf = root.named_descendant_for_byte_range(probe, (probe + 1).min(text.len()));
            let row = successors(leaf, Node::parent).find(is_table_row);
            let Some(row) = row else {
                if let Some(edits) = list_tab(&doc, text, root, start, end, at, back) {
                    for (start, end, text) in edits {
                        inserts
                            .entry(doc.byte_to_char(start))
                            .or_insert((doc.byte_to_char(end), text));
                    }
                    targets.push((Range::point(r.head), 0, Assoc::After));
                } else {
                    if !back {
                        inserts.entry(r.head).or_insert((r.head, "\t".into()));
                    }
                    targets.push((Range::point(r.head), usize::from(!back), Assoc::Before));
                }
                continue;
            };
            let columns = cells(row);
            let index = columns
                .windows(2)
                .take_while(|pair| {
                    let end = pair[0].end_byte();
                    text[end..pair[1].start_byte()]
                        .find('|')
                        .is_some_and(|pipe| end + pipe < at)
                })
                .count();
            let adjacent = if back { index.checked_sub(1) } else { Some(index + 1) };
            let target = adjacent.and_then(|i| columns.get(i).copied()).or_else(|| {
                let sibling = |n| {
                    if back { Node::prev_named_sibling(&n) } else { Node::next_named_sibling(&n) }
                };
                let other = successors(sibling(row), |n| sibling(*n)).find(is_table_row)?;
                let cells = cells(other);
                if back { cells.last().copied() } else { cells.first().copied() }
            });
            if let Some(cell) = target {
                let raw = &text[cell.byte_range()];
                let pad = raw.len() - raw.trim_start_matches([' ', '\t']).len();
                let offset = if pad == raw.len() { pad.min(1) } else { pad };
                let start = doc.byte_to_char(cell.start_byte() + offset);
                let len = raw.trim_matches([' ', '\t']).chars().count();
                targets.push((Range::new(start + len, start), 0, Assoc::Before));
            } else if back {
                targets.push((*r, 0, Assoc::Before));
            } else {
                let table = row.parent().unwrap();
                let divider = table
                    .named_children(&mut table.walk())
                    .find(|n| n.kind() == "pipe_table_delimiter_row")
                    .unwrap();
                let count = divider
                    .named_children(&mut divider.walk())
                    .filter(|n| n.kind() == "pipe_table_delimiter_cell")
                    .count();
                let line = doc.byte_to_line(row.start_byte());
                let pos = line_end_char_index(&doc.slice(..), line);
                let prefix = &text[doc.line_to_byte(line)..row.start_byte()];
                let nl = auto_detect_line_ending(&doc).map_or("\n", |e| e.as_str());
                inserts
                    .entry(pos)
                    .or_insert_with(|| (pos, format!("{nl}{prefix}|{}", "  |".repeat(count))));
                targets.push((
                    Range::point(pos),
                    nl.len() + prefix.chars().count() + 2,
                    Assoc::Before,
                ));
            }
        }
        let tx = Transaction::change(
            &doc,
            inserts
                .into_iter()
                .map(|(pos, (end, s))| (pos, end, (!s.is_empty()).then(|| s.into()))),
        );
        let ranges = targets
            .into_iter()
            .map(|(r, offset, assoc)| {
                let map = |p| tx.changes().map_pos(p, assoc) + offset;
                Range::new(map(r.anchor), map(r.head))
            })
            .collect();
        let tx = tx.with_selection(Selection::new(ranges, sel.primary_index()));
        self.apply(doc, sel, &tx, Placement::CellSelection);
    }
}

fn table_events(text: &str) -> impl Iterator<Item = (Event<'_>, ops::Range<usize>)> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS;
    Parser::new_ext(text, options).into_offset_iter()
}

impl Editor {
    pub fn table_at(&self, byte: usize) -> Option<ops::Range<usize>> {
        table_events(self.buffer.text()).find_map(|(event, range)| {
            (matches!(event, Event::Start(Tag::Table(_))) && range.contains(&byte)).then_some(range)
        })
    }

    pub fn format_table_at(&mut self, byte: usize, collapse: bool) {
        if let Some(range) = self.table_at(byte) {
            self.format_table_rows(range, collapse);
        } else {
            self.msg = "No table at cursor".into();
        }
    }

    pub(crate) fn collapse_tables(&mut self) {
        self.format_table_rows(0..self.buffer.text().len(), true);
    }

    pub fn add_column_right(&mut self, byte: usize) {
        let Some(scope) = self.table_at(byte) else {
            self.msg = "No table at cursor".into();
            return;
        };
        let rows = self.table_rows(scope);
        let text = self.buffer.text();
        let selected = rows.partition_point(|(r, _)| r.start <= byte).saturating_sub(1);
        let row = &rows[selected].0;
        let pipes = |r: &ops::Range<usize>| {
            let line = text[r.clone()].trim_end();
            line.match_indices('|')
                .filter(move |&(i, _)| i != 0 && !line[..i].ends_with('\\'))
                .map(move |(i, _)| r.start + i)
                .collect::<Vec<_>>()
        };
        let end = row.start + text[row.clone()].trim_end().len();
        let column = pipes(row)
            .into_iter()
            .take_while(|&p| p < byte && p + 1 < end)
            .count();
        let doc = self.buffer.document();
        let mut target = 0;
        let mut changes = Vec::new();
        for (i, (range, divider)) in rows.iter().enumerate() {
            let separators = pipes(range);
            let mut insert = String::new();
            let at = if let Some(&pipe) = separators.get(column) {
                pipe + 1
            } else {
                // A short body row may omit trailing cells and the closing pipe.
                let end = range.start + text[range.clone()].trim_end().len();
                let closed = separators.last().is_some_and(|p| p + 1 == end);
                if !closed {
                    insert.push_str(" |");
                }
                insert.push_str(&"  |".repeat(column + usize::from(closed) - separators.len()));
                end
            };
            let pos = doc.byte_to_char(at);
            if i == selected {
                target = insert.len() + 1;
            }
            insert.push_str(if *divider { " --- |" } else { "  |" });
            changes.push((pos, pos, Some(insert.into())));
        }
        let pos = changes[selected].0;
        let tx = Transaction::change(&doc, changes.into_iter());
        let caret = tx.changes().map_pos(pos, Assoc::Before) + target;
        let sel = self.buffer.selection(&doc);
        self.apply(doc, sel, &tx.with_selection(Selection::point(caret)), Placement::Transaction);
    }

    fn table_rows(&self, scope: ops::Range<usize>) -> Vec<(ops::Range<usize>, bool)> {
        let text = self.buffer.text();
        // Keep container prefixes and original line endings outside the formatter.
        let mut rows = Vec::new();
        for (event, range) in table_events(text) {
            if !scope.contains(&range.start) {
                continue;
            }
            let header = matches!(event, Event::Start(Tag::TableHead));
            if !header && !matches!(event, Event::Start(Tag::TableRow)) {
                continue;
            }
            let line = text[range.clone()].trim_end_matches(['\r', '\n']);
            let row = line.trim_start_matches([' ', '\t']);
            let end = range.start + line.len();
            rows.push((end - row.len()..end, false));
            if header {
                // The parser omits the delimiter row from its events. Preserve its container
                // prefix.
                let line = text[range.end..].split(['\r', '\n']).next().unwrap();
                if let Some(start) = line.find(['|', ':', '-']) {
                    rows.push((range.end + start..range.end + line.len(), true));
                }
            }
        }
        rows
    }

    fn format_table_rows(&mut self, scope: ops::Range<usize>, collapse: bool) {
        let rows = self.table_rows(scope.clone());
        let text = self.buffer.text();
        let formatted;
        let mut lines = if collapse {
            None
        } else {
            let table = rows
                .iter()
                .map(|(r, _)| &text[r.clone()])
                .collect::<Vec<_>>()
                .join("\n");
            formatted = match Format::MarkdownWithTables.apply(&table) {
                Ok(Some(output)) if output.lines().count() == rows.len() => output,
                Ok(_) => return,
                Err(e) => {
                    self.msg = e;
                    return;
                }
            };
            Some(formatted.lines())
        };
        let mut output = String::new();
        let mut copied = scope.start;
        for (range, divider) in rows {
            let row = &text[range.clone()];
            let replacement = match &mut lines {
                Some(lines) => Cow::Borrowed(lines.next().unwrap()),
                None => Cow::Owned(compact_row(row, divider)),
            };
            if replacement != row {
                output.push_str(&text[copied..range.start]);
                output.push_str(&replacement);
                copied = range.end;
            }
        }
        if copied == scope.start {
            self.msg = if collapse { "No tables to collapse" } else { "Already formatted" }.into();
        } else {
            output.push_str(&text[copied..scope.end]);
            if scope == (0..text.len()) {
                self.apply_format(&output);
            } else {
                self.apply_manuscript_edits(&[(scope, output)]);
            }
            self.msg = if collapse { "Collapsed tables" } else { "Formatted table" }.into();
        }
    }
}

fn compact_row(row: &str, divider: bool) -> String {
    let row = row.trim_end_matches([' ', '\t']);
    let body = row.strip_prefix('|').unwrap_or(row);
    let body = if body.ends_with("\\|") { body } else { body.strip_suffix('|').unwrap_or(body) };
    let mut output = String::from("|");
    let mut start = 0;
    for end in body
        .match_indices('|')
        .map(|(i, _)| i)
        .filter(|&i| !body[..i].ends_with('\\'))
        .chain(once(body.len()))
    {
        let cell = body[start..end].trim_matches([' ', '\t']);
        output.push(' ');
        if divider {
            if cell.starts_with(':') {
                output.push(':');
            }
            output.push('-');
            if cell.ends_with(':') {
                output.push(':');
            }
        } else {
            output.push_str(cell);
        }
        output.push_str(" |");
        start = end + 1;
    }
    output
}

#[test]
fn insert_column_in_clicked_table() {
    let before = "```\na | b\n--- | ---\n```\n\n> ";
    let text = format!("{before}A | B\r\n> :- | -:\r\n> 猫\\|犬 | 色\r\n");
    let mut e = Editor::from_text(text.clone());
    e.add_column_right(text.find('a').unwrap());
    assert_eq!(e.buffer.text(), text);
    e.add_column_right(text.find('犬').unwrap());
    assert_eq!(
        e.buffer.text(),
        format!("{before}A |  | B\r\n> :- | --- | -:\r\n> 猫\\|犬 |  | 色\r\n")
    );
    assert_eq!(&e.buffer.text()[e.buffer.head()..], " | 色\r\n");
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text(), text);
    e.set_external_selection(text.find('色').unwrap()..text.find('色').unwrap());
    for c in ":add-column-right".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Enter);
    assert_eq!(
        e.buffer.text(),
        format!("{before}A | B |  |\r\n> :- | -: | --- |\r\n> 猫\\|犬 | 色 |  |\r\n")
    );
}

#[test]
fn clicked_table_format_preserves_other_blocks_and_is_undoable() {
    let before = "日本語Rust\n\nA | B\n--- | ---\n\n> ";
    let table = "Name | N\r\n> --- | ---:\r\n> 猫  | 42\r\n";
    let after = "\n```\nx | y\n--- | ---\n```";
    let text = format!("{before}{table}{after}");
    let mut e = Editor::from_text(text.clone());
    let at = text.find('猫').unwrap();
    assert_eq!(&text[e.table_at(at).unwrap()], table);
    assert!(e.table_at(text.find("x |").unwrap()).is_none());
    e.set_external_selection(at..at);
    for c in ":collapse-table".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Enter);
    assert_eq!(
        e.buffer.text(),
        format!("{before}| Name | N |\r\n> | - | -: |\r\n> | 猫 | 42 |\r\n{after}")
    );
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text(), text);
    e.set_external_selection(at..at);
    for c in ":format-table".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Enter);
    assert!(e.buffer.text().starts_with(&format!("{before}| Name")));
    assert!(e.buffer.text().contains("\r\n> | 猫"));
    assert!(e.buffer.text().ends_with(after));
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text(), text);
}
