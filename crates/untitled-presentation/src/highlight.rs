use std::ops::Range;

use untitled_core::editor::{DocumentId, Editor, TextVersion, is_json};

#[derive(Clone, PartialEq, Eq)]
pub struct HighlightRequest {
    pub document: DocumentId,
    pub version: TextVersion,
    pub json: bool,
    pub visible: Range<usize>,
}

impl HighlightRequest {
    pub fn new(editor: &Editor, visible: Range<usize>) -> Self {
        Self {
            document: editor.buffer.document_id().clone(),
            version: editor.buffer.text_version().clone(),
            json: is_json(&editor.path),
            visible,
        }
    }
}
