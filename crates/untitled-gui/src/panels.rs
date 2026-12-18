use std::cell::{Cell, RefCell};

use rune_kit::shell::PaneState;

use crate::{Panel, Session};

const FILES: f32 = 220.;
const MIN_FILES: f32 = 120.;
pub const MIN_PREVIEW: f32 = 160.;
const MIN_ED: f32 = 240.;

#[derive(Default)]
pub struct Panels {
    pub files: bool,
    pub preview: bool,
    pub ed: bool,
    pub left: RefCell<PaneState>,
    pub right: RefCell<PaneState>,
    preview_ratio: Option<f32>,
    // Only explicit toggles and divider drags change the reference layout. Resizing
    // the window must not overwrite the user's widths or forget collapsed panes.
    reference: Cell<Option<Widths>>,
    visible: Cell<Widths>,
}

#[derive(Clone, Copy, Default)]
pub struct Widths {
    pub files: f32,
    pub editor: f32,
    pub preview: f32,
    pub ed: f32,
}

impl Panels {
    pub fn resize(&mut self, panel: Panel, size: f32) {
        let mut w = self.visible.get();
        let mut center = w.editor + w.preview;
        match panel {
            Panel::Files => {
                center += w.files - size;
                w.files = size;
            }
            Panel::Ed => {
                center += w.ed - size;
                w.ed = size;
            }
            Panel::Preview => self.preview_ratio = Some(size),
        }
        if w.preview > 0. {
            w.preview = (center * self.preview_ratio.unwrap_or(0.5))
                .round()
                .clamp(MIN_PREVIEW, center - MIN_PREVIEW);
        }
        w.editor = center - w.preview;
        // Keep any automatically hidden panels in the reference for expansion.
        if let Some(base) = self.reference.get() {
            if w.files == 0. {
                w.files = base.files;
            }
            if w.preview == 0. {
                w.preview = base.preview;
            }
        }
        self.reference.set(Some(w));
    }

    pub fn reset(&mut self) {
        self.reference.set(None);
    }

    pub fn visible(&self, panel: Panel) -> bool {
        let widths = self.visible.get();
        match panel {
            Panel::Files => widths.files > 0.,
            Panel::Preview => widths.preview > 0.,
            Panel::Ed => widths.ed > 0.,
        }
    }

    pub fn layout(&self, width: f32, session: &Session) -> Widths {
        let default_ed = (width / 3.).round().clamp(420., 640.);
        let base = self.reference.get().unwrap_or_else(|| {
            let mut w = Widths::default();
            // Reserve both halves before sizing the sidebars. Even when a pane
            // cannot fit now, remember it so the resize pass can restore it.
            let reserve = if self.preview { 2. * MIN_PREVIEW } else { (width * 0.25).ceil() };
            let budget = width - reserve;
            if self.ed {
                let files = if self.files { MIN_FILES } else { 0. };
                w.ed = session
                    .sidebar_width
                    .unwrap_or(default_ed)
                    .round()
                    .clamp(MIN_ED, (budget - files).max(MIN_ED));
            }
            if self.files {
                w.files = session
                    .files_width
                    .unwrap_or(FILES)
                    .round()
                    .clamp(MIN_FILES, (budget - w.ed).max(MIN_FILES));
            }
            let center = (width - w.ed - w.files).max(reserve);
            if self.preview {
                w.preview = (center * self.preview_ratio.unwrap_or(0.5))
                    .round()
                    .clamp(MIN_PREVIEW, center - MIN_PREVIEW);
            }
            w.editor = center - w.preview;
            self.reference.set(Some(w));
            w
        });
        let mut w = base;
        let mut spare = width - base.editor - base.ed - base.preview - base.files;
        for (size, min) in
            [(&mut w.files, MIN_FILES), (&mut w.preview, MIN_PREVIEW), (&mut w.ed, MIN_ED)]
        {
            if spare >= 0. || *size == 0. {
                continue;
            }
            let available = *size + spare;
            *size = if available >= min { available } else { 0. };
            spare = available - *size;
        }
        if w.ed > 0. {
            w.ed += spare;
        } else if w.preview > 0. {
            w.preview += spare;
        } else if w.files > 0. {
            w.files += spare;
        } else {
            w.editor = width;
        }
        for (state, size, default, min) in
            [(&self.left, w.files, FILES, MIN_FILES), (&self.right, w.ed, default_ed, MIN_ED)]
        {
            let mut pane = state.borrow_mut();
            if size > 0. && !pane.is_resizing() {
                let extra = if w.preview > 0. {
                    w.editor + w.preview - 2. * MIN_PREVIEW
                } else {
                    w.editor * 0.6
                };
                *pane = PaneState::new(default)
                    .range(min, size + extra)
                    .with_width(size)
                    .auto_collapse(false);
            }
        }
        self.visible.set(w);
        w
    }
}
