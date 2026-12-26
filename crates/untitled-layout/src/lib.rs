#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod rows;

pub use rows::{Cell, Layout, RowIndex, candidate_panel, whitespace_mark};
