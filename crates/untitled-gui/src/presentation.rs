use std::path::{Path, PathBuf};

use untitled_core::editor::{Editor, TextVersion, markdown::MarkdownMap, remote::ProjectImages};
use untitled_layout::Layout;

use crate::inline_images::ImageLinks;

#[derive(Default)]
pub struct MarkdownPresentation {
    pub map: MarkdownMap,
    pub images: ImageLinks,
    version: Option<TextVersion>,
    path: PathBuf,
    project: Option<ProjectImages>,
}

impl MarkdownPresentation {
    pub fn prepare(&mut self, editor: &Editor, original: &Layout<'_>, editing: bool) {
        self.map.prepare(editor, original, editing);
        // Resolving image URLs is independent of which paragraphs are expanded.
        let version = editor.buffer.text_version();
        let project = editor.project_images();
        if self.version.as_ref() == Some(version)
            && self.path == editor.path
            && self.project == project
        {
            return;
        }
        self.project = project;
        self.version = Some(version.clone());
        self.path.clone_from(&editor.path);
        self.images = ImageLinks::default();
        if self.path.is_absolute() || self.project.is_some() {
            let dir = self.path.parent().unwrap_or(Path::new(""));
            for (source, url) in &self.map.images {
                self.images
                    .add(original.text, source.clone(), dir, self.project.as_ref(), url);
            }
        }
    }
}
