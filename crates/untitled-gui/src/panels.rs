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
    pub network_menu: bool,
    pub files: bool,
    pub outline: bool,
    pub history: bool,
    pub ed: bool,
    pub search_width: Option<f32>,
    pub left: RefCell<PaneState>,
    pub right: RefCell<PaneState>,
    // Window changes start from the last frame, not the saved divider positions.
    visible: Cell<Option<Widths>>,
    pub terminal_height: Cell<Option<f32>>,
}

#[derive(Clone, Copy, Default)]
pub struct Widths {
    pub files: f32,
    pub editor: f32,
    pub ed: f32,
    left: bool,
    search: bool,
}

impl Panels {
    pub fn resize(&mut self, panel: Panel, size: f32) {
        let Some(mut w) = self.visible.get() else { return };
        match panel {
            Panel::Files | Panel::Outline | Panel::History => {
                w.editor += w.files - size;
                w.files = size;
            }
            Panel::Ed => {
                w.editor += w.ed - size;
                w.ed = size;
            }
            Panel::Preview | Panel::Terminal => {
                unreachable!("only side panels resize horizontally")
            }
        }
        self.visible.set(Some(w));
    }

    pub fn reset(&mut self) {
        self.visible.set(None);
    }

    pub fn layout(&self, width: f32, display: DisplaySettings, left: bool, search: bool) -> Widths {
        let default_ed = (width / 3.).round().clamp(420., 640.);
        let previous = self.visible.get().filter(|w| w.left == left && w.search == search);
        let mut w = previous.unwrap_or_else(|| {
            let mut w = Widths { left, search, ..Default::default() };
            let reserve = (width * 0.25).ceil();
            let budget = width - reserve;
            if self.ed {
                let files = if left { MIN_FILES } else { 0. };
                w.ed = display
                    .sidebar_width
                    .unwrap_or(default_ed)
                    .round()
                    .clamp(MIN_ED, (budget - files).max(MIN_ED));
            }
            if left {
                w.files = display
                    .files_width
                    .unwrap_or(FILES)
                    .round()
                    .clamp(MIN_FILES, (budget - w.ed).max(MIN_FILES));
            }
            w.editor = (width - w.ed - w.files).max(reserve);
            w
        });
        if search {
            // Search temporarily replaces Explorer, even when Explorer is collapsed.
            let target = previous.map(|w| w.files).or(self.search_width).unwrap_or(300.);
            w.files = target.min((width - w.ed - width * 0.25).max(MIN_FILES)).min(width);
            if width - w.files - w.ed < width * 0.2 {
                w.ed = 0.;
            }
        } else if width < w.editor + w.files + w.ed {
            let budget = width - w.editor;
            w.files = w.files.min(budget - w.ed);
            if w.files < MIN_FILES {
                w.files = 0.;
                if w.ed > 0. {
                    w.ed = if budget >= MIN_ED { budget } else { 0. };
                }
            }
        }
        w.editor = width - w.files - w.ed;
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
        self.visible.set(Some(w));
        w
    }
}
