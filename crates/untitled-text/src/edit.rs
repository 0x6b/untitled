use core::ops::Range;

/// Ranges refer to the original text; ends include all earlier edits in the batch.
pub struct ByteEdit {
    pub old: Range<usize>,
    pub new_end: usize,
}
