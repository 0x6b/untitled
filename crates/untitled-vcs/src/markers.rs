use std::{
    collections::HashMap,
    fs::read,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    git::Git,
    jj::Jj,
    manuscript::{discover, text},
    provider::{Provider, checkout},
};

pub(crate) const LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub struct Status {
    pub changed: bool,
    pub staged: bool,
    pub baseline: Option<Arc<Baseline>>,
}

#[derive(Debug, PartialEq)]
pub struct Baseline {
    pub head: String,
}

pub(crate) trait MarkerSource {
    fn status(&self, path: &Path, file: &Path, visible: bool) -> Option<Status>;
}

pub(crate) fn changed(file: &Path, before: &str) -> Option<bool> {
    let saved = read(file).ok()?;
    let saved = text(&saved).ok()?;
    Some(saved != before && !(saved.contains("\r\n") && saved.replace("\r\n", "\n") == before))
}

/// Load each workspace once per poll, keeping text only for visible panes.
pub fn markers(files: &[PathBuf], panes: &[PathBuf]) -> HashMap<PathBuf, Status> {
    let mut dirs = HashMap::new();
    let mut groups = HashMap::new();
    for file in files.iter().chain(panes) {
        let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else { continue };
        let Some((key, prefix)) = dirs.entry(dir).or_insert_with(|| {
            let dir = dir.canonicalize().ok()?;
            let (provider, root) = checkout(&dir).ok()??;
            Some(((provider, root.to_owned()), dir.strip_prefix(root).ok()?.to_owned()))
        }) else {
            continue;
        };
        groups
            .entry(key.clone())
            .or_insert_with(HashMap::new)
            .insert(file, prefix.join(name));
    }
    let mut result = HashMap::new();
    for ((provider, root), paths) in groups {
        let collect = |source: &dyn MarkerSource| {
            for (file, path) in paths {
                if let Ok(meta) = file.symlink_metadata()
                    && meta.is_file()
                    && meta.len() <= LIMIT
                    && let Some(status) = source.status(&path, file, panes.contains(file))
                {
                    result.insert(file.clone(), status);
                }
            }
        };
        match provider {
            Provider::Git => {
                if let Ok(repo) = discover(&root)
                    && let Some(source) = Git::open(&repo, &root)
                {
                    collect(&source);
                }
            }
            Provider::Jj => {
                if let Some(source) = Jj::open(&root) {
                    collect(&source);
                }
            }
        }
    }
    result
}
