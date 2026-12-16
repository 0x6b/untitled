//! Read-only access to checkpointed local history, including abandoned branches.

use std::{
    collections::HashMap,
    io::{Error, ErrorKind, Result},
    path::Path,
};

use untitled_store::{self as store, invalid_graph};

pub use super::revision_sqlite::read;
use super::{Editor, HistoryDirection, Revision};
use serde_json::from_slice;
use std::cmp::Reverse;
use std::slice::from_mut;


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

/// List the most recently checkpointed documents first, without directory names.
pub fn documents(path: &Path) -> Result<Vec<Entry>> {
    let mut entries = store::documents(path, |doc| {
        let editor: Editor = from_slice(&doc.state)?;
        let (kind, title) = describe(&editor);
        Ok(Entry {
            id: doc.id,
            title,
            current: doc.current,
            updated_at: doc.updated_at,
            closed: doc.closed,
            kind,
        })
    })?;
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
pub fn visit(path: &Path, id: &str, mut f: impl FnMut(i64, i64, &str) -> bool) -> Result<()> {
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
        text = Revision::replay(from_mut(revision), text, direction)
            .ok_or_else(invalid_graph)?;
        if direction == Redo {
            if !f(id, revision.timestamps.1, &text) {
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
