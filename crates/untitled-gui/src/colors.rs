use std::{mem::take, ops::Range, thread::spawn};

use untitled_core::{
    editor::{DocumentId, Editor, TextVersion, is_json},
    theme::HighlightCache,
};

use super::Workspace;

include!("color_cache.rs");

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
            spawn(move || {
                let spans = cache.highlight(&text, range, json);
                handle.update(move |s, _| {
                    let pane = s.colors[p].get_mut();
                    pane.colors.cache = cache;
                    pane.colors.finish(&pane.running.take().unwrap(), spans);
                });
            });
        }
        &self.colors.spans
    }
}
