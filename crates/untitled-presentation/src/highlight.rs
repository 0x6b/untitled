use std::ops::Range;

use untitled_core::editor::{DocumentId, TextVersion};

#[derive(Clone, PartialEq, Eq)]
pub struct HighlightRequest {
    pub document: DocumentId,
    pub version: TextVersion,
    pub json: bool,
    pub visible: Range<usize>,
}

impl HighlightRequest {
    pub fn new(
        document: &DocumentId,
        version: &TextVersion,
        json: bool,
        visible: Range<usize>,
    ) -> Self {
        Self {
            document: document.clone(),
            version: version.clone(),
            json,
            visible,
        }
    }
}
