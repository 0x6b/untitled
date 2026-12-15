use crate::editor::{Editor, Mode, Pending};

impl Editor {
    pub fn startup_clock_row(&self, cols: usize, rows: usize) -> Option<usize> {
        (self.ghosttext_source.is_none()
            && self.path.as_os_str().is_empty()
            && self.buffer.text().is_empty()
            && matches!(self.mode(), Mode::Normal | Mode::Insert)
            && self.pending() == Pending::None
            && cols >= "2026-12-05 (Sat) 12:34".len() + 2
            && rows >= 3)
            .then_some(rows / 2)
    }
}
