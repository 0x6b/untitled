//! Unicode diagrams and edits to fenced Markdown blocks, independent of the editor.

mod grid;
mod source;

pub use grid::{Grid, Item, Point, SIZE, Shape, Stroke, TIPS};
pub use source::{Change, Source};
