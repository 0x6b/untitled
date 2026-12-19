//! Shared presentation state and labels, independent of Rune and the terminal.

mod labels;
mod tabs;

pub use labels::{cursor_details, mode_badge, tab_title};
pub use tabs::TabOrder;
