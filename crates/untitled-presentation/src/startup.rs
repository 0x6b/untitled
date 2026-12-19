#[cfg(test)]
use std::io::Result;

use untitled_core::editor::{Editor, Mode, Pending};

pub fn startup_clock_row(ed: &Editor, cols: usize, rows: usize) -> Option<usize> {
    (ed.ghosttext_source.is_none()
        && ed.path.as_os_str().is_empty()
        && ed.buffer.text().is_empty()
        && matches!(ed.mode(), Mode::Normal | Mode::Insert)
        && ed.pending() == Pending::None
        && cols >= "2026-12-05 (Sat) 12:34".len() + 2
        && rows >= 3)
        .then_some(rows / 2)
}

#[test]
fn startup_screen_appears_in_each_empty_scratch() -> Result<()> {
    use untitled_core::editor::session::Session;

    let mut s = Session::default();
    s.add(None)?;
    let first = s.active();
    assert_eq!(startup_clock_row(first, 80, 25), Some(12));
    assert_eq!(startup_clock_row(first, 80, 3), Some(1));
    assert_eq!(startup_clock_row(first, 80, 2), None);
    first.set_mode(Mode::Insert);
    assert!(startup_clock_row(first, 80, 25).is_some());
    first.replace(0, 0, "x");
    first.set_mode(Mode::Normal);
    assert!(startup_clock_row(first, 80, 25).is_none());
    s.add(None)?;
    let numbered = s.active();
    assert_eq!(numbered.title(), "[scratch 2]");
    assert_eq!(startup_clock_row(numbered, 80, 25), Some(12));
    numbered.set_mode(Mode::Insert);
    numbered.replace(0, 0, "x");
    assert_eq!(startup_clock_row(numbered, 80, 25), None);
    Ok(())
}
