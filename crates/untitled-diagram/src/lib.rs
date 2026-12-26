//! Unicode diagrams and edits to fenced Markdown blocks, independent of the editor.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod drag;
mod drawing;
mod grid;
mod source;

pub use drawing::Drawing;
pub use grid::{Grid, Item, Point, SIZE, Shape, Stroke, TIPS};
pub use source::{Change, Source};
