use super::*;
include!("color_cache.rs");

impl PaneColors {
    pub(super) fn visible_spans(
        &mut self,
        p: usize,
        e: &Editor,
        visible: Range<usize>,
        cx: &mut Context<Workspace>,
    ) -> &[(Range<usize>, usize)] {
        if let Some(request) = self.request(e, visible) {
            let text = e.buffer.snapshot();
            let range = request.visible.clone();
            let json = request.json;
            let mut cache = take(&mut self.cache);
            let job = cx.background_executor().spawn(async move {
                let spans = cache.highlight(&text, range, json);
                (cache, spans)
            });
            cx.spawn(async move |view, cx| {
                let (cache, spans) = job.await;
                let _ = view.update(cx, |v, cx| {
                    let colors = &mut v.panes[p].colors;
                    // The cache checks source text even when the request is stale.
                    colors.cache = cache;
                    colors.finish(&request, spans);
                    // If the result was stale, render schedules only the latest request.
                    cx.notify();
                });
            })
            .detach();
        }
        &self.spans
    }
}
