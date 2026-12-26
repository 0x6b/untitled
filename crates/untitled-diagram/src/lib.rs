//! Unicode diagrams and edits to fenced Markdown blocks, independent of the editor.

mod drag;
mod grid;
mod source;

pub use drag::Drag;
pub use grid::{Grid, Item, Point, SIZE, Shape, Stroke, TIPS};
pub use source::{Change, Source};
