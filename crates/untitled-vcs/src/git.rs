use std::{path::Path, sync::Arc};

use gix::{
    ObjectId, Repository,
    index::entry::Flags,
    path::{into_bstr, to_unix_separators_on_windows},
};

use crate::{
    Baseline, Status,
    manuscript::text,
    markers::{LIMIT, MarkerSource, changed},
};

pub(crate) struct Git<'a> {
    repo: &'a Repository,
    tree: gix::Tree<'a>,
    index: gix::index::File,
}

impl<'a> Git<'a> {
    pub fn open(repo: &'a Repository, root: &Path) -> Option<Self> {
        if repo.workdir()?.canonicalize().ok()? != root {
            return None;
        }
        Some(Self {
            repo,
            tree: repo.find_tree(repo.head_tree_id_or_empty().ok()?).ok()?,
            index: repo.open_index().ok()?,
        })
    }

    fn blob(&self, id: ObjectId) -> Option<String> {
        if self.repo.find_header(id).ok()?.size() > LIMIT {
            return None;
        }
        Some(text(&self.repo.find_blob(id).ok()?.data).ok()?.to_owned())
    }
}

impl MarkerSource for Git<'_> {
    fn status(&self, path: &Path, file: &Path, visible: bool) -> Option<Status> {
        let key = to_unix_separators_on_windows(into_bstr(path).ok()?);
        let entry = self.index.entry_by_path(&key)?;
        if entry.stage_raw() != 0
            || entry
                .flags
                .intersects(Flags::INTENT_TO_ADD | Flags::SKIP_WORKTREE | Flags::ASSUME_VALID)
            || !entry.mode.to_tree_entry_mode().is_some_and(|mode| mode.is_blob())
        {
            return None;
        }
        let head = self.tree.lookup_entry_by_path(path).ok()?;
        let staged = head.as_ref().is_none_or(|e| {
            e.object_id() != entry.id || Some(e.mode()) != entry.mode.to_tree_entry_mode()
        });
        let index = self.blob(entry.id)?;
        let changed = changed(file, &index)?;
        let baseline = if visible {
            let head = match head.map(|e| e.object_id()) {
                Some(id) if id == entry.id => index,
                Some(id) => self.blob(id)?,
                None => String::new(),
            };
            Some(Arc::new(Baseline { head }))
        } else {
            None
        };
        Some(Status { changed, staged, baseline })
    }
}
