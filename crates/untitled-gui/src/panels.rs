use std::cell::{Cell, RefCell};

use rune_kit::shell::PaneState;

use untitled_core::editor::session::DisplaySettings;

use crate::Panel;

const FILES: f32 = 220.;
const MIN_FILES: f32 = 120.;
const MIN_ED: f32 = 240.;

#[derive(Default)]
pub struct Panels {
    pub workspace_menu: bool,
    pub files: bool,
    pub outline: bool,
    pub ed: bool,
    pub search_width: Option<f32>,
    pub left: RefCell<PaneState>,
    pub right: RefCell<PaneState>,
    // Only explicit toggles and divider drags change the reference layout. Resizing
    // the window must not overwrite the user's widths or forget collapsed panes.
    reference: Cell<Option<Widths>>,
    visible: Cell<Widths>,
}

#[derive(Clone, Copy, Default)]
pub struct Widths {
    pub files: f32,
    pub editor: f32,
    pub ed: f32,
}

impl Panels {
    pub fn resize(&mut self, panel: Panel, size: f32) {
        let mut w = self.visible.get();
        match panel {
            Panel::Files | Panel::Outline => {
                w.editor += w.files - size;
                w.files = size;
            }
            Panel::Ed => {
                w.editor += w.ed - size;
                w.ed = size;
            }
            Panel::Preview => unreachable!("preview uses the editor area"),
        }
        // Keep any automatically hidden panels in the reference for expansion.
        if let Some(base) = self.reference.get()
            && w.files == 0.
        {
            w.files = base.files;
        }
        self.reference.set(Some(w));
    }

    pub fn reset(&mut self) {
        self.reference.set(None);
    }

    pub fn layout(&self, width: f32, display: DisplaySettings, left: bool, search: bool) -> Widths {
        let default_ed = (width / 3.).round().clamp(420., 640.);
        let base = self.reference.get().unwrap_or_else(|| {
            let mut w = Widths::default();
            let reserve = (width * 0.25).ceil();
            let budget = width - reserve;
            if self.ed {
                let files = if self.files || self.outline { MIN_FILES } else { 0. };
                w.ed = display
                    .sidebar_width
                    .unwrap_or(default_ed)
                    .round()
                    .clamp(MIN_ED, (budget - files).max(MIN_ED));
            }
            if self.files || self.outline {
                w.files = display
                    .files_width
                    .unwrap_or(FILES)
                    .round()
                    .clamp(MIN_FILES, (budget - w.ed).max(MIN_FILES));
            }
            w.editor = (width - w.ed - w.files).max(reserve);
            self.reference.set(Some(w));
            w
        });
        let mut w = base;
        let mut spare = width - base.editor - base.ed - base.files;
        for (size, min) in [(&mut w.files, MIN_FILES), (&mut w.ed, MIN_ED)] {
            if spare >= 0. || *size == 0. {
                continue;
            }
            let available = *size + spare;
            *size = if available >= min { available } else { 0. };
            spare = available - *size;
        }
        if w.ed > 0. {
            w.ed += spare;
        } else if w.files > 0. {
            w.files += spare;
        } else {
            w.editor = width;
        }
        if search {
            // Search temporarily replaces Explorer, even when Explorer is collapsed.
            let target = self.search_width.unwrap_or(300.).max(MIN_FILES);
            w.files = target.min((width - w.ed - width * 0.25).max(MIN_FILES)).min(width);
            if width - w.files - w.ed < width * 0.2 {
                w.ed = 0.;
            }
            w.editor = width - w.files - w.ed;
        } else if !left {
            w.editor += w.files;
            w.files = 0.;
        }
        for (state, size, default, min) in
            [(&self.left, w.files, FILES, MIN_FILES), (&self.right, w.ed, default_ed, MIN_ED)]
        {
            let mut pane = state.borrow_mut();
            if size > 0. && !pane.is_resizing() {
                let extra = w.editor * 0.6;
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
