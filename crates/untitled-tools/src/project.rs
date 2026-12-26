#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    collections::HashMap,
    fs::File,
    hash::{BuildHasher, RandomState},
    io::Read,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use ignore::{DirEntry, WalkBuilder};
use schemars::JsonSchema;
use serde::Serialize;
use untitled_app::{
    editor::{ProjectEdits, is_markdown},
    uri::Uri,
};
use untitled_review::ChangeSet;

use super::{
    Action, Document, Receipt, ToolResult,
    lines::{Lines, TextPage, excerpt},
    tools::{Page, ProposeEdits, ProposeMultiFileEdits, ReadProjectFile, SearchProject},
};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const PAGE: usize = 20;

#[derive(Clone)]
pub(super) struct Project {
    pub root: PathBuf,
    pub open: HashMap<PathBuf, Arc<String>>,
    pub review: Review,
}

#[derive(Clone, Default)]
pub(super) struct Review {
    ids: HashMap<String, PathBuf>,
    proposed: HashMap<PathBuf, Vec<Range<usize>>>,
}

impl Review {
    pub(super) fn path(&self, file_id: &str) -> ToolResult<&PathBuf> {
        self.ids
            .get(file_id)
            .ok_or("Use a file_id from read_project_file this turn")
    }
}

#[derive(Serialize, JsonSchema)]
pub(super) struct ProjectPage {
    #[serde(flatten)]
    page: TextPage,
    file_id: String,
}

pub fn valid_project_file(root: &Path, path: &Path) -> bool {
    let project = Project {
        root: root.into(),
        open: HashMap::new(),
        review: Review::default(),
    };
    path.is_absolute()
        && path.starts_with(root)
        && project.walk(Some(path.to_owned())).any(|p| p == path)
        && project.text(path).is_some()
}

/// Use the same file eligibility and live snapshots as project review.
pub fn project_markdown(
    root: PathBuf,
    open: HashMap<PathBuf, Arc<String>>,
) -> impl Iterator<Item = (PathBuf, Option<Arc<String>>)> {
    let project = Project { root, open, review: Review::default() };
    project.walk(None).filter(|p| is_markdown(p)).map(move |path| {
        let text = project.text(&path);
        (path, text)
    })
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
        self.walk(None)
    }

    fn walk(&self, target: Option<PathBuf>) -> impl Iterator<Item = PathBuf> + use<> {
        WalkBuilder::new(&self.root)
            .require_git(false)
            .sort_by_file_path(Path::cmp)
            .filter_entry(move |e| {
                e.depth() == 0
                    || (!e.file_name().as_encoded_bytes().starts_with(b".")
                        && target.as_ref().is_none_or(|path| path.starts_with(e.path())))
            })
            .build()
            .flatten()
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(DirEntry::into_path)
            .filter(|path| path.to_str().is_some() && path.canonicalize().is_ok_and(|p| p == *path))
    }

    pub(super) fn text(&self, path: &Path) -> Option<Arc<String>> {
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

    pub(super) fn project_page(
        &self,
        args: &ReadProjectFile,
    ) -> ToolResult<(PathBuf, Arc<String>, TextPage)> {
        let project = self.project.as_ref().ok_or("No active Project")?;
        let (path, text) = project
            .files()
            .find(|p| p.strip_prefix(&project.root).ok().and_then(Path::to_str) == Some(&args.path))
            .and_then(|path| project.text(&path).map(|text| (path, text)))
            .ok_or("Project text unavailable; use a path from search_project")?;
        let page = Lines::new(&text).read(args.start_line, args.end_line)?;
        Ok((path, text, page))
    }

    pub(super) fn read_project_file(&mut self, args: &ReadProjectFile) -> ToolResult<ProjectPage> {
        let (path, text, page) = self.project_page(args)?;
        let project = self.project.as_mut().unwrap();
        let ids = &mut project.review.ids;
        let file_id = if let Some((id, _)) = ids.iter().find(|(_, p)| **p == path) {
            id.clone()
        } else {
            let id = format!("{:016x}", RandomState::new().hash_one(&path));
            project.open.insert(path.clone(), text);
            ids.insert(id.clone(), path);
            id
        };
        Ok(ProjectPage { page, file_id })
    }

    pub(super) fn propose_multi_file_edits(
        &mut self,
        args: ProposeMultiFileEdits,
        apply: impl FnOnce(Action) -> ToolResult<Receipt>,
    ) -> ToolResult<Receipt> {
        let project = self.project.as_ref().ok_or("No active Project")?;
        let review = &project.review;
        if args.files.is_empty()
            || args
                .files
                .iter()
                .flat_map(|f| &f.changes)
                .map(|c| c.edits.len())
                .sum::<usize>()
                > 100
        {
            return Err("Expected 1 to 100 edits across all files");
        }
        let mut batch = Vec::new();
        for file in args.files {
            let path = review.path(&file.file_id)?;
            let text = project.open[path].clone();
            let changes = Self::project_changes(&text, ProposeEdits { changes: file.changes })?;
            batch.push(ProjectEdits { path: path.clone(), text, changes });
        }
        self.submit_project(batch, apply)
    }

    pub(super) fn submit_project(
        &mut self,
        batch: Vec<ProjectEdits<ChangeSet>>,
        apply: impl FnOnce(Action) -> ToolResult<Receipt>,
    ) -> ToolResult<Receipt> {
        let review = &mut self.project.as_mut().ok_or("No active Project")?.review;
        if self.acted && review.proposed.is_empty() {
            return Err("Another action already completed this turn");
        }
        let mut pending = HashMap::new();
        for ProjectEdits { path, changes, .. } in &batch {
            let mut ranges = review.proposed.get(path).cloned().unwrap_or_default();
            ranges.extend(changes.iter().flat_map(|c| c.edits.iter().map(|(r, _)| r.clone())));
            ranges.sort_by_key(|r| r.start);
            if ranges
                .array_windows()
                .any(|[a, b]| a.end > b.start || a.start == b.start)
            {
                return Err("Overlapping changes across batches");
            }
            if pending.insert(path.clone(), ranges).is_some() {
                return Err("List each file only once per batch");
            }
        }
        let receipt = apply(Action::ProjectEdits(batch))?;
        review.proposed.extend(pending);
        self.acted = true;
        Ok(receipt)
    }
}
