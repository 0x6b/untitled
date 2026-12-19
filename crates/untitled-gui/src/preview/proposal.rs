use std::{collections::BTreeMap, mem::take, ops::Range, slice::from_ref, sync::Weak};

use imara_diff::{Algorithm, Diff, InternedInput};
use rune::{Color, El, Span, col, text};
use rune_kit::{Kit, markdown::Rendered};
use unicode_segmentation::UnicodeSegmentation;
use untitled_assistant::review::Review;
use untitled_core::editor::Editor;
use untitled_markdown::{LocatedSection, Section, located_sections, sections};

use super::Previews;
use crate::{
    Workspace,
    markdown::MarkdownView,
    review::{change_colors, change_frame},
};

pub(super) struct Proposal {
    pub token: Weak<()>,
    pub active: Option<usize>,
    pub anchor: usize,
    pub markers: BTreeMap<usize, bool>,
    pub rows: BTreeMap<usize, Change>,
}

pub(super) struct Change {
    pub at: usize,
    display: Display,
}

enum Display {
    Inline { value: String, removed: Vec<Range<usize>>, added: Vec<Range<usize>> },
    Blocks { remove: bool, prepend: bool, after: Vec<Section> },
}

impl Previews {
    pub fn prepare(&mut self, editor: &Editor, review: Option<&Review>) {
        let version = editor.buffer.text_version();
        if self.embedded.as_ref().is_none_or(|(v, _)| v != version) {
            self.embedded = Some((version.clone(), located_sections(editor.buffer.text())));
            self.heights.clear();
            self.proposal = None;
        }
        let Some(review) = review else {
            self.proposal = None;
            return;
        };
        let token = review.token();
        let active = review.preview().active;
        if self
            .proposal
            .as_ref()
            .is_some_and(|p| p.token.ptr_eq(&token) && p.active == active)
        {
            return;
        }
        let (_, blocks) = self.embedded.as_ref().unwrap();
        let section = |at| blocks.partition_point(|b| b.start <= at).saturating_sub(1);
        let anchor = section(review.active_marker().map_or(editor.buffer.head(), |r| r.start));
        let mut markers = BTreeMap::new();
        for (range, selected) in review.marks() {
            *markers.entry(section(range.start)).or_default() |= selected;
        }
        let rows = review
            .proposed_edits()
            .and_then(|edits| changes(editor.buffer.text(), blocks, &edits))
            .unwrap_or_default();
        self.proposal = Some(Proposal { token, active, anchor, markers, rows });
    }
}

// Rune omits rendered diagrams from its searchable text.
fn diagram(src: &str) -> bool {
    let first = src.lines().next().unwrap_or_default().trim();
    (first.starts_with("```") || first.starts_with("~~~"))
        && first.trim_start_matches(['`', '~']).trim() == "mermaid"
}

// Group linked edits that touch the same block. If any part has no visible
// representation, keep the full source diff so approval never hides a change.
fn changes(
    source: &str,
    blocks: &[LocatedSection],
    mut edits: &[(Range<usize>, &str)],
) -> Option<BTreeMap<usize, Change>> {
    let mut rows = BTreeMap::new();
    while let Some((range, _)) = edits.first() {
        let first = blocks.partition_point(|b| b.start <= range.start).saturating_sub(1);
        let start = blocks.get(first)?.start;
        let mut last = first;
        let mut count = 0;
        for (r, _) in edits {
            if count > 0 && r.start >= blocks[last].end {
                break;
            }
            while r.end > blocks[last].end && last + 1 < blocks.len() {
                last += 1;
            }
            count += 1;
        }
        let end = blocks[last].end.max(edits[count - 1].0.end);
        let before = source.get(start..end)?;
        let original = Rendered::new(before.trim_end());
        let mut after = before.to_owned();
        for (r, replacement) in edits[..count].iter().rev() {
            let local = r.start.checked_sub(start)?..r.end.checked_sub(start)?;
            if count > 1 && !diagram(before) {
                let mut single = before.to_owned();
                single.replace_range(local.clone(), replacement);
                if original.texts().eq(Rendered::new(single.trim_end()).texts()) {
                    return None;
                }
            }
            after.replace_range(local, replacement);
        }
        let at = range.start;
        edits = &edits[count..];
        let old = before.trim_end();
        let new = after.trim_end();
        let revised = Rendered::new(new);
        if !diagram(old) && !diagram(new) && original.texts().eq(revised.texts()) {
            return None;
        }
        if first == last
            && !old.is_empty()
            && !new.is_empty()
            && original.texts().eq([old])
            && revised.texts().eq([new])
            && matches!(&blocks[first].section, Section::Markdown(_))
        {
            rows.insert(first, Change { at, display: inline(old, new) });
            continue;
        }
        let prefix = new.strip_suffix(old).filter(|head| head.ends_with("\n\n"));
        let addition =
            prefix.or_else(|| new.strip_prefix(old).filter(|tail| tail.starts_with("\n\n")));
        let mut after = sections(addition.unwrap_or(new));
        for i in (first..=last).rev() {
            let display = Display::Blocks {
                remove: addition.is_none(),
                prepend: prefix.is_some(),
                after: take(&mut after),
            };
            rows.insert(i, Change { at, display });
        }
    }
    Some(rows)
}

fn inline(before: &str, after: &str) -> Display {
    let mut input = InternedInput::default();
    input.update_before(before.graphemes(true));
    input.update_after(after.graphemes(true));
    let diff = Diff::compute(Algorithm::Myers, &input);
    let mut value = String::new();
    let mut removed = Vec::new();
    let mut added = Vec::new();
    let mut cursor = 0;
    let mut hunks = diff.hunks().peekable();
    while let Some(mut hunk) = hunks.next() {
        // Isolated matching kana in a rewrite make the two readings hard to follow.
        while let Some(next) = hunks.next_if(|next| next.before.start - hunk.before.end < 3) {
            hunk.before.end = next.before.end;
            hunk.after.end = next.after.end;
        }
        for i in cursor..hunk.before.start {
            value.push_str(input.interner[input.before[i as usize]]);
        }
        cursor = hunk.before.end;
        for (range, tokens, spans) in
            [(hunk.before, &input.before, &mut removed), (hunk.after, &input.after, &mut added)]
        {
            if !range.is_empty() {
                let start = value.len();
                for i in range {
                    value.push_str(input.interner[tokens[i as usize]]);
                }
                spans.push(start..value.len());
            }
        }
    }
    for token in &input.before[cursor as usize..] {
        value.push_str(input.interner[*token]);
    }
    Display::Inline { value, removed, added }
}

impl Change {
    pub fn render(
        &self,
        s: &Workspace,
        editor: &Editor,
        kit: &Kit,
        view: &MarkdownView,
        block: &LocatedSection,
    ) -> El {
        let (red, green) = change_colors(kit);
        match &self.display {
            Display::Inline { value, removed, added } => {
                let spans = [(removed, red), (added, green)]
                    .into_iter()
                    .flat_map(|(ranges, color)| {
                        ranges.iter().map(move |r| {
                            Span::new(r.start, r.end).color(color).bg(color.alpha(0.16), 0.)
                        })
                    })
                    .collect::<Vec<_>>();
                text(value.clone())
                    .key("inline-change")
                    .font(view.style.body_text_style())
                    .color(view.style.base_text_color())
                    .w_full()
                    .wrap_anywhere()
                    .selectable(true)
                    .spans(spans)
                    .strikes(removed.iter().map(|r| (r.start, r.end, None)))
            }
            Display::Blocks { remove, prepend, after } => {
                let render = |blocks: &[Section], color: Color| {
                    view.render(change_frame(color), blocks, |md, _| {
                        md.images(s.preview_images(editor))
                    })
                };
                let original = from_ref(&block.section);
                let before = if *remove {
                    render(original, red).key("before-change")
                } else {
                    view.render(col().w_full(), original, |md, _| {
                        md.images(s.preview_images(editor))
                    })
                };
                if after.is_empty() {
                    return before;
                }
                let added = render(after, green).key("after-change");
                let pair = col().w_full().gap(8.);
                if *prepend {
                    pair.child(added).child(before)
                } else {
                    pair.child(before).child(added)
                }
            }
        }
    }
}
