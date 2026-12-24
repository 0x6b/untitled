#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Left,
    Right,
    Up,
    Down,
    Shift,
    Enter,
    Esc,
    Backspace,
    Tab,
    BackTab,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modifiers {
    None,
    Shift,
    Control,
    ControlShift,
    Other,
    OtherShift,
}
