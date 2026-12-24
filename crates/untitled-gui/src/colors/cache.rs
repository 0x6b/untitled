use std::{mem::take, ops::Range};

use untitled_core::{
    editor::{Editor, is_json},
    theme::HighlightCache,
};
use untitled_presentation::HighlightRequest;

#[derive(Default)]
enum HighlightState {
    #[default]
    Pending,
    Computing,
    Ready,
}

#[derive(Default)]
pub(super) struct PaneColors {
    requested: Option<HighlightRequest>,
    state: HighlightState,
    pub(super) cache: HighlightCache,
    text: String,
    pub(super) spans: Vec<(Range<usize>, usize)>,
}

impl PaneColors {
    pub(super) fn request(
        &mut self,
        editor: &Editor,
        visible: Range<usize>,
    ) -> Option<HighlightRequest> {
        let next = HighlightRequest::new(
            editor.buffer.document_id(),
            editor.buffer.text_version(),
            is_json(&editor.path),
            visible.clone(),
        );
        if self.requested.as_ref() != Some(&next) {
            let text = &editor.buffer.text()[visible.clone()];
            if let Some(old) = &self.requested
                && old.document == next.document
                && old.json == next.json
                && old.visible.start < visible.end
                && visible.start < old.visible.end
            {
                if old.version != next.version {
                    self.retain_lines(text, old.visible.start, visible.start);
                } else {
                    self.spans.retain_mut(|(r, _)| {
                        r.start = r.start.max(visible.start);
                        r.end = r.end.min(visible.end);
                        r.start < r.end
                    });
                }
            } else {
                self.spans.clear();
            }
            self.text.clear();
            self.text.push_str(text);
            self.requested = Some(next);
            if matches!(self.state, HighlightState::Ready) {
                self.state = HighlightState::Pending;
            }
        }
        if visible.is_empty() || !matches!(self.state, HighlightState::Pending) {
            return None;
        }
        self.state = HighlightState::Computing;
        self.requested.clone()
    }

    pub(super) fn finish(&mut self, request: &HighlightRequest, spans: Vec<(Range<usize>, usize)>) {
        if self.requested.as_ref() == Some(request) {
            self.spans = spans;
            self.state = HighlightState::Ready;
        } else {
            self.state = HighlightState::Pending;
        }
    }

    fn retain_lines(&mut self, new: &str, mut old_at: usize, mut new_at: usize) {
        use imara_diff::{Algorithm, Diff, InternedInput};
        let input = InternedInput::new(self.text.as_str(), new);
        let diff = Diff::compute(Algorithm::Histogram, &input);
        let mut old = self.text.split_inclusive('\n').enumerate();
        let spans = take(&mut self.spans);
        for (i, line) in new.split_inclusive('\n').enumerate() {
            if !diff.is_added(i as u32) {
                for (j, prev) in old.by_ref() {
                    let from = old_at;
                    old_at += prev.len();
                    if diff.is_removed(j as u32) {
                        continue;
                    }
                    let first = spans.partition_point(|(r, _)| r.end <= from);
                    for (r, style) in spans[first..].iter().take_while(|(r, _)| r.start < old_at) {
                        self.spans.push((
                            new_at + (r.start.max(from) - from)
                                ..new_at + (r.end.min(old_at) - from),
                            *style,
                        ));
                    }
                    break;
                }
            }
            new_at += line.len();
        }
    }
}

#[test]
fn highlights_keep_overlapping_colors_and_discard_stale_results() {
    let mut editor = Editor::default();
    editor.replace(0, 0, "ab\ncd\n");
    let mut colors = PaneColors::default();
    let initial = colors.request(&editor, 0..6).unwrap();
    colors.finish(&initial, vec![(0..2, 1), (3..5, 2)]);
    assert!(colors.request(&editor, 0..6).is_none());
    let scrolling = colors.request(&editor, 1..6).unwrap();
    assert_eq!(colors.spans, [(1..2, 1), (3..5, 2)]);
    editor.set_external_selection(0..0);
    editor.replace(0, 1, "x");
    assert!(colors.request(&editor, 0..6).is_none());
    colors.finish(&scrolling, vec![(1..6, 3)]);
    assert_eq!(colors.spans, [(3..5, 2)]);
    let edited = colors.request(&editor, 0..6).unwrap();
    editor.path = "note.json".into();
    assert!(colors.request(&editor, 0..6).is_none());
    colors.finish(&edited, vec![(0..6, 4)]);
    assert!(colors.spans.is_empty());
    assert!(colors.request(&editor, 0..6).unwrap().json);
}
