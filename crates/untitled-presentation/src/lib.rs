//! Shared presentation state and labels, independent of Rune and the terminal.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod highlight;
mod labels;
mod picker;
mod startup;
mod state;
pub use highlight::HighlightRequest;
pub use labels::{cursor_details, menu_label, mode_badge, tab_title};
pub use picker::{picker_message, search_filter, search_status};
pub use startup::startup_clock_row;
pub use state::{
    CursorStatus, MenuRow, Mode, PickerStatus, RemoteStatus, SearchFilter, SearchSource,
};
