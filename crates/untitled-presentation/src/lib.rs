//! Shared presentation state and labels, independent of Rune and the terminal.

mod labels;
mod startup;
mod tabs;

pub use labels::{cursor_details, mode_badge, tab_title};
pub use startup::startup_clock_row;
pub use tabs::TabOrder;
