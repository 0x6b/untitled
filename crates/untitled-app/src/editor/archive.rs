//! Read-only access to checkpointed local history, including abandoned branches.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fs::read_to_string,
    io::{Error, ErrorKind, Result},
    path::{Path, PathBuf},
    slice::from_mut,
};

use ignore::{DirEntry, WalkBuilder};
use tokio::runtime::Builder;
use untitled_network::{Network, ProjectReader};
pub use untitled_store::HistoryRow;
use untitled_store::{self as store, Document, checkpoint, invalid_graph};
pub use untitled_vcs::FileVersion;
use untitled_vcs::{project_history, read_parent, read_version};
use untitled_workspace::{LocalHistory, LocalHistory::Rows, Request, local_document};

use super::{
    Editor, HistoryDirection, Revision,
    remote::history,
    revision_sqlite::{self, decode_editor},
    session::{Session, WorkspaceId},
};

/// Read one archived version without changing the live undo branch.
pub fn read(db: &Path, id: &str, target: i64) -> Result<String> {
    Ok(read_pair(db, id, 0, target)?.1)
}

/// Read (comparison base, revision) together for a local history row.
pub fn read_pair(db: &Path, id: &str, parent: i64, revision: i64) -> Result<(String, String)> {
    let args = LocalHistory::Revision { document: id.into(), revision };
    // Keep the comparison base local so only one manuscript crosses the response limit.
    let mut before = String::new();
    let after = local_document("history", args, |input| {
        let Request::LocalHistory(LocalHistory::Revision { document, revision }) = input else {
            return Err(ErrorKind::InvalidData.into());
        };
        let (base, text) = revision_sqlite::read(db, &document, parent, revision)?;
        before = base;
        Ok(text)
    })?;
    Ok((before, after))
}

pub fn history_rows(db: &Path, id: &str, path: &Path) -> Result<Vec<HistoryRow>> {
    let args = Rows { document: id.into() };
    local_document("history", args, |input| {
        let Request::LocalHistory(LocalHistory::Rows { document }) = input else {
            return Err(ErrorKind::InvalidData.into());
        };
        store::history_rows(db, &document, path)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Saved,
    Scratch,
    GhostText,
}

pub fn describe(editor: &Editor) -> (Kind, String) {
    if editor.ghosttext_connected || editor.ghosttext_source.is_some() {
        (Kind::GhostText, "GhostText".into())
    } else if editor.path.as_os_str().is_empty() {
        (Kind::Scratch, editor.title())
    } else {
        (Kind::Saved, editor.title())
    }
}

impl Session {
    pub fn project_drafts(&self) -> HashSet<String> {
        let Some(root) = self.project_root() else { return HashSet::new() };
        self.tabs
            .iter()
            .filter_map(|ed| ed.persistent_document_id().map(str::to_owned))
            .chain(
                self.closed_ids
                    .iter()
                    .filter(|id| self.closed_projects.get(*id).is_some_and(|p| p == root))
                    .cloned(),
            )
            .collect()
    }
}

pub fn project_files(root: &Path) -> HashSet<PathBuf> {
    walk_files(root).collect()
}

pub(super) fn walk_files(root: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    WalkBuilder::new(root)
        .require_git(false)
        .build()
        .flatten()
        .filter(|entry| entry.file_type().is_some_and(|ty| ty.is_file()))
        .map(DirEntry::into_path)
}

#[derive(Default, Debug)]
pub struct HistoryFile {
    pub document: String,
    pub path: PathBuf,
    pub title: String,
}

/// Capture the project and its current connection together. A disconnected
/// owner still has cached revisions, never a local checkout at the same path.
#[derive(Clone, PartialEq)]
pub enum ProjectHistory {
    Local(PathBuf),
    Remote(WorkspaceId, Option<ProjectReader>),
}

impl Session {
    pub fn project_history(&self, network: &Network) -> Option<ProjectHistory> {
        match self.workspace_id() {
            WorkspaceId::Project(root) => Some(ProjectHistory::Local(root.clone())),
            id @ WorkspaceId::Remote { peer, project, .. } => {
                Some(ProjectHistory::Remote(id.clone(), network.project_reader(peer, project)))
            }
            _ => None,
        }
    }
}

impl ProjectHistory {
    pub fn root(&self) -> Option<&Path> {
        match self {
            Self::Local(root) => Some(root),
            Self::Remote(..) => None,
        }
    }

    pub fn path(&self, editor: &Editor) -> PathBuf {
        match self {
            Self::Local(_) => editor.path.clone(),
            Self::Remote(..) => editor.title().into(),
        }
    }

    pub fn files(&self, db: &Path, drafts: &HashSet<String>) -> Result<Vec<HistoryFile>> {
        match self {
            Self::Local(root) => history_files(db, root, drafts),
            Self::Remote(id, _) => {
                let mut files = cached_history_files(db, id)?;
                for file in &mut files {
                    file.path = file.title.clone().into();
                }
                Ok(files)
            }
        }
    }

    pub fn can_scan(&self) -> bool {
        !matches!(self, Self::Remote(_, None))
    }

    /// Run on the history worker, not the editor thread.
    pub fn scan(&self, emit: impl FnMut(Vec<(PathBuf, FileVersion)>) -> bool) -> Result<()> {
        match self {
            Self::Local(root) => project_history(project_files(root), emit),
            Self::Remote(_, Some(reader)) => Builder::new_current_thread()
                .build()?
                .block_on(history::scan(reader, emit)),
            Self::Remote(_, None) => Err(Error::other("Owner unavailable")),
        }
    }

    pub fn commit_text(&self, path: &Path, version: &FileVersion, parent: bool) -> Result<String> {
        match self {
            Self::Local(root) if path.is_absolute() && path.starts_with(root) => {
                if parent {
                    read_parent(path, version)
                } else {
                    read_version(path, version)
                }
            }
            Self::Remote(_, Some(reader)) => Builder::new_current_thread()
                .build()?
                .block_on(history::read(reader, path, version, parent)),
            _ => Err(Error::other("Owner unavailable")),
        }
    }

    pub fn current(&self, db: &Path, file: &HistoryFile) -> Result<String> {
        match self {
            Self::Local(_) if !file.path.as_os_str().is_empty() => read_to_string(&file.path),
            Self::Remote(_, reader)
                if file.document.is_empty() && !file.path.as_os_str().is_empty() =>
            {
                let reader = reader.as_ref().ok_or_else(|| Error::other("Owner unavailable"))?;
                Ok(Builder::new_current_thread()
                    .build()?
                    .block_on(reader.read_text(&file.title))?
                    .text)
            }
            _ => read(db, &file.document, checkpoint(db, &file.document)?.current),
        }
    }
}

pub fn cached_history_files(db: &Path, workspace: &WorkspaceId) -> Result<Vec<HistoryFile>> {
    let files = store::documents(db, |doc| {
        let editor = decode_editor(&doc.state)?;
        let Some(binding) = editor.context.remote.filter(|b| &b.workspace == workspace) else {
            return Ok(None);
        };
        Ok(Some(HistoryFile {
            document: doc.id,
            path: PathBuf::new(),
            title: binding.path,
        }))
    })?;
    Ok(files.into_iter().flatten().collect())
}

pub fn history_files(db: &Path, root: &Path, drafts: &HashSet<String>) -> Result<Vec<HistoryFile>> {
    let visible = project_files(root);
    let files = store::documents(db, |doc| {
        let editor = decode_editor(&doc.state)?;
        let title = match describe(&editor) {
            (Kind::Scratch, title) if drafts.contains(&doc.id) => title,
            (Kind::Saved, _)
                if visible.contains(&editor.path)
                    || (drafts.contains(&doc.id) && editor.path.starts_with(root)) =>
            {
                editor
                    .path
                    .strip_prefix(root)
                    .map_err(Error::other)?
                    .display()
                    .to_string()
            }
            _ => return Ok(None),
        };
        Ok(Some(HistoryFile { document: doc.id, path: editor.path, title }))
    })?;
    Ok(files.into_iter().flatten().collect())
}

#[derive(Debug)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub current: i64,
    pub updated_at: i64,
    pub closed: bool,
    pub kind: Kind,
}

pub(super) fn check_editor(editor: &Editor) -> Result<()> {
    if editor.ghosttext_connected || editor.ghosttext_source.is_some() {
        return Err(Error::new(ErrorKind::NotFound, "Document not available in local history"));
    }
    Ok(())
}

impl Entry {
    pub(super) fn decode(doc: Document, visible: &HashSet<PathBuf>) -> Result<(Self, bool)> {
        let editor = decode_editor(&doc.state)?;
        let (kind, title) = describe(&editor);
        let in_project = kind == Kind::Saved && visible.contains(&editor.path);
        let entry = Self {
            id: doc.id,
            title,
            current: doc.current,
            updated_at: doc.updated_at,
            closed: doc.closed,
            kind,
        };
        Ok((entry, in_project))
    }
}

/// List the most recently checkpointed documents first, without directory names.
pub fn documents(path: &Path) -> Result<Vec<Entry>> {
    let visible = HashSet::new();
    let mut entries = store::documents(path, |doc| Ok(Entry::decode(doc, &visible)?.0))?;
    entries.sort_by_key(|entry| Reverse(entry.updated_at));
    Ok(entries)
}

/// Only a saved path still visible in the project can establish membership for a closed tab.
pub fn workspace_documents(
    path: &Path,
    visible: Option<&HashSet<PathBuf>>,
    is_open: impl Fn(&str) -> bool,
) -> Result<Vec<Entry>> {
    let empty = HashSet::new();
    let entries = store::documents(path, |doc| {
        let open = is_open(&doc.id);
        if !open && visible.is_none() {
            return Ok(None);
        }
        let (mut entry, in_project) = Entry::decode(doc, visible.unwrap_or(&empty))?;
        entry.closed = !open;
        Ok((open || in_project).then_some(entry))
    })?;
    let mut entries: Vec<_> = entries.into_iter().flatten().collect();
    entries.sort_by_key(|entry| Reverse(entry.updated_at));
    Ok(entries)
}

/// Return (revision, parent, updated_at in Unix milliseconds), newest first.
pub fn revisions(path: &Path, id: &str) -> Result<Vec<(i64, i64, i64)>> {
    let mut rows: Vec<_> = store::revisions(path, id)?
        .into_values()
        .map(|r| (r.ids.0, r.ids.1, r.timestamps.1))
        .collect();
    rows.sort_unstable_by_key(|&(id, _, updated)| Reverse((updated, id)));
    Ok(rows)
}

/// Visit each stored revision depth-first, stopping when the callback returns false.
/// The synthetic empty root (0) is not a stored revision.
pub fn visit(path: &Path, id: &str, mut f: impl FnMut(&Revision, &str) -> bool) -> Result<()> {
    use HistoryDirection::{Redo, Undo};
    let mut graph = store::revisions(path, id)?;
    let mut children = HashMap::new();
    for &(id, parent) in graph.values().map(|r| &r.ids) {
        if parent != 0 && !graph.contains_key(&parent) {
            return Err(invalid_graph());
        }
        children.entry(parent).or_insert_with(Vec::new).push((id, Redo));
    }
    // Walk each edge once in each direction with a single text buffer. An
    // explicit stack avoids recursion even on very long linear histories.
    let mut stack = children.remove(&0).unwrap_or_default();
    let mut text = String::new();
    while let Some((id, direction)) = stack.pop() {
        let revision = graph.get_mut(&id).ok_or_else(invalid_graph)?;
        text = Revision::replay(from_mut(revision), text, direction).ok_or_else(invalid_graph)?;
        if direction == Redo {
            if !f(revision, &text) {
                break;
            }
            stack.push((id, Undo));
            if let Some(next) = children.remove(&id) {
                stack.extend(next);
            }
        }
    }
    Ok(())
}
