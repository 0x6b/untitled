use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use gix::{
    ObjectId,
    index::entry::Flags,
    path::{into_bstr, to_unix_separators_on_windows},
};

use crate::{
    Error,
    manuscript::{discover, text},
};

#[derive(Debug, PartialEq)]
pub struct Status {
    pub changed: bool,
    pub staged: bool,
    pub baseline: Option<Arc<Baseline>>,
}

#[derive(Debug)]
pub struct Baseline {
    id: Option<ObjectId>,
    pub head: String,
}

impl PartialEq for Baseline {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

/// Best effort, tracked text only. Retain blob contents only for visible panes.
pub fn markers(files: &[PathBuf], panes: &[PathBuf]) -> HashMap<PathBuf, Status> {
    let mut groups = HashMap::<_, Vec<_>>::new();
    for file in files.iter().chain(panes) {
        if let Some(dir) = file.parent() {
            groups.entry(dir).or_default().push(file);
        }
    }
    let mut result = HashMap::new();
    for (dir, paths) in groups {
        let _ = directory(dir, paths, panes, &mut result);
    }
    result
}

fn directory(
    dir: &Path,
    paths: Vec<&PathBuf>,
    panes: &[PathBuf],
    result: &mut HashMap<PathBuf, Status>,
) -> Result<(), Error> {
    let dir = dir.canonicalize()?;
    let repo = discover(&dir)?;
    let root = repo.workdir().ok_or(Error::NotFile)?.canonicalize()?;
    let prefix = dir.strip_prefix(root).map_err(|_| Error::NotFile)?;
    let index = repo.open_index()?;
    let tree = repo.find_tree(repo.head_tree_id_or_empty()?)?;
    const LIMIT: u64 = 2 * 1024 * 1024;
    let blob = |id: ObjectId| -> Result<String, Error> {
        if repo.find_header(id)?.size() > LIMIT {
            return Err(Error::NotText);
        }
        Ok(text(&repo.find_blob(id)?.data)?.to_owned())
    };
    let status = |file: &Path| -> Result<Status, Error> {
        let path = prefix.join(file.file_name().ok_or(Error::NotFile)?);
        let key = to_unix_separators_on_windows(into_bstr(path.as_path())?);
        let entry = index.entry_by_path(&key).ok_or(Error::Untracked)?;
        if entry.stage_raw() != 0
            || entry
                .flags
                .intersects(Flags::INTENT_TO_ADD | Flags::SKIP_WORKTREE | Flags::ASSUME_VALID)
            || !entry.mode.to_tree_entry_mode().is_some_and(|mode| mode.is_blob())
        {
            return Err(Error::SpecialIndexEntry);
        }
        let meta = file.symlink_metadata()?;
        if !meta.is_file() || meta.len() > LIMIT {
            return Err(Error::NotFile);
        }
        let head = tree.lookup_entry_by_path(&path)?;
        let staged = head.as_ref().is_none_or(|e| {
            e.object_id() != entry.id || Some(e.mode()) != entry.mode.to_tree_entry_mode()
        });
        let index = blob(entry.id)?;
        let saved = fs::read(file)?;
        let saved = text(&saved)?;
        let changed =
            saved != index && !(saved.contains("\r\n") && saved.replace("\r\n", "\n") == index);
        let baseline = if panes.iter().any(|p| p == file) {
            let id = head.map(|e| e.object_id());
            let head = match id {
                Some(id) if id == entry.id => index,
                Some(id) => blob(id)?,
                None => String::new(),
            };
            Some(Arc::new(Baseline { id, head }))
        } else {
            None
        };
        Ok(Status { changed, staged, baseline })
    };
    for file in paths {
        if !result.contains_key(file)
            && let Ok(value) = status(file)
        {
            result.insert(file.clone(), value);
        }
    }
    Ok(())
}
