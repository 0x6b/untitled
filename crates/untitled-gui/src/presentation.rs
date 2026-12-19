use std::path::PathBuf;

use untitled_core::editor::{Editor, TextVersion, markdown::MarkdownMap};
use untitled_layout::Layout;

use crate::inline_images::ImageLinks;

#[derive(Default)]
pub struct MarkdownPresentation {
    pub map: MarkdownMap,
    pub images: ImageLinks,
    version: Option<TextVersion>,
    path: PathBuf,
}

impl MarkdownPresentation {
    pub fn prepare(&mut self, editor: &Editor, original: &Layout<'_>, editing: bool) {
        self.map.prepare(editor, original, editing);
        // Resolving image URLs is independent of which paragraphs are expanded.
        let version = editor.buffer.text_version();
        if self.version.as_ref() == Some(version) && self.path == editor.path {
            return;
        }
        self.version = Some(version.clone());
        self.path.clone_from(&editor.path);
        self.images = ImageLinks::default();
        if let Some(dir) = self.path.parent().filter(|_| self.path.is_absolute()) {
            for (source, url) in &self.map.images {
                self.images.add(original.text, source.clone(), dir, url);
            }
        }
    }
}
