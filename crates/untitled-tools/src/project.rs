#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

use ignore::{DirEntry, WalkBuilder};
use schemars::JsonSchema;
use serde::Serialize;
use untitled_core::uri::Uri;

use super::{
    Document, ToolResult,
    lines::{Lines, TextPage, excerpt},
    tools::{Page, ReadProjectFile, SearchProject},
};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const PAGE: usize = 20;

#[derive(Clone)]
pub(super) struct Project {
    pub root: PathBuf,
    pub open: HashMap<PathBuf, Arc<String>>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct ProjectFile {
    uri: String,
    path: String,
    line: Option<usize>,
    excerpt: Option<String>,
}

impl Project {
    // Only paths from this walk can reach File::open. A guessed name must
    // pass exactly the same filters as a search result, including .ignore.
    pub fn files(&self) -> impl Iterator<Item = PathBuf> + '_ {
        WalkBuilder::new(&self.root)
            .require_git(false)
            .sort_by_file_path(Path::cmp)
            .filter_entry(|e| e.depth() == 0 || !e.file_name().as_encoded_bytes().starts_with(b"."))
            .build()
            .flatten()
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(DirEntry::into_path)
            .filter(|path| path.to_str().is_some() && path.canonicalize().is_ok_and(|p| p == *path))
    }

    fn text(&self, path: &Path) -> Option<Arc<String>> {
        let text = if let Some(snapshot) = self.open.get(path) {
            snapshot.clone()
        } else {
            let file = File::open(path).ok()?;
            let meta = file.metadata().ok()?;
            if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
                return None;
            }
            #[cfg(unix)]
            if MetadataExt::nlink(&meta) != 1 {
                return None;
            }
            let mut text = String::new();
            file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text).ok()?;
            Arc::new(text)
        };
        (text.len() <= MAX_BYTES && !text.contains('\0')).then_some(text)
    }
}

impl Document {
    pub(super) fn search_project(&self, args: &SearchProject) -> ToolResult<Page<ProjectFile>> {
        let project = self.project.as_ref().ok_or("No active Project")?;
        let cursor = args.cursor.unwrap_or_default();
        let mut files = project.files().skip(cursor);
        let mut results = Vec::new();
        for file in files.by_ref().take(PAGE) {
            let Some(text) = project.text(&file) else {
                continue;
            };
            let path = file
                .strip_prefix(&project.root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let (line, excerpt) = if let Some(query) = args.query.as_deref() {
                let Some(hit) = text.lines().enumerate().find_map(|(i, line)| {
                    let at = line.find(query)?;
                    Some((Some(i + 1), Some(excerpt(line, at, query.len()).to_owned())))
                }) else {
                    continue;
                };
                hit
            } else {
                (None, None)
            };
            // Do not send the absolute Project root to Ed.
            let base = Uri::project(&project.root, Path::new(&path));
            let uri = match line {
                Some(n) => Uri::Lines(Box::new(base), n, n),
                None => base,
            }
            .to_string();
            results.push(ProjectFile { uri, path, line, excerpt });
        }
        let next_cursor = files.next().map(|_| cursor + PAGE);
        Ok(Page { results, next_cursor })
    }

    pub(super) fn read_project_file(&self, args: &ReadProjectFile) -> ToolResult<TextPage> {
        let project = self.project.as_ref().ok_or("No active Project")?;
        let text = project
            .files()
            .find(|p| p.strip_prefix(&project.root).ok().and_then(Path::to_str) == Some(&args.path))
            .and_then(|path| project.text(&path))
            .ok_or("Project text unavailable; use a path from search_project")?;
        Lines::new(&text).read(args.start_line, args.end_line)
    }
}
