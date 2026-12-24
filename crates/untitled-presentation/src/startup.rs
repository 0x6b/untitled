pub fn startup_clock_row(cols: usize, rows: usize) -> Option<usize> {
    (cols >= "2026-12-05 (Sat) 12:34".len() + 2 && rows >= 3).then_some(rows / 2)
}

#[test]
fn startup_clock_needs_room_for_margins_and_weather() {
    assert_eq!(startup_clock_row(80, 25), Some(12));
    assert_eq!(startup_clock_row(24, 3), Some(1));
    assert_eq!(startup_clock_row(23, 3), None);
    assert_eq!(startup_clock_row(80, 2), None);
}
