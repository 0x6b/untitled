use std::{mem::take, ops::Range};

use cache::PaneColors;
use untitled_app::editor::Editor;
use untitled_presentation::HighlightRequest;

use super::Workspace;

mod cache;

#[derive(Default)]
pub struct Colors {
    colors: PaneColors,
    // DocumentId and TextVersion are local identities, not worker data.
    running: Option<HighlightRequest>,
}

impl Colors {
    pub fn visible(
        &mut self,
        workspace: &Workspace,
        p: usize,
        ed: &Editor,
        visible: Range<usize>,
    ) -> &[(Range<usize>, usize)] {
        if let Some(request) = self.colors.request(ed, visible) {
            let text = ed.buffer.snapshot();
            let range = request.visible.clone();
            let json = request.json;
            self.running = Some(request);
            let mut cache = take(&mut self.colors.cache);
            let handle = workspace.handle.clone();
            if rune::task::spawn("highlight", move || {
                let spans = cache.highlight(&text, range, json);
                handle.update(move |s, _| {
                    let pane = s.colors[p].get_mut();
                    pane.colors.cache = cache;
                    pane.colors.finish(&pane.running.take().unwrap(), spans);
                });
            })
            .is_err()
            {
                *self = Self::default();
            }
        }
        &self.colors.spans
    }
}
