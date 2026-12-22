#[cfg(test)]
mod tests;
mod timeline;

use std::{
    path::PathBuf,
    sync::{Arc, mpsc::Sender},
};

use rune_kit::TreeModel;
use untitled_core::editor::archive::HistoryFile;
use untitled_store::HistoryRow;
use untitled_vcs::FileVersion;

#[derive(Clone)]
enum Version {
    Current,
    Local(i64),
    Commit(FileVersion),
}

struct Entry {
    file: Arc<HistoryFile>,
    label: String,
    stamp: String,
    compact: std::cell::Cell<usize>,
    version: Option<Version>,
    commit: Option<usize>,
    parent: i64,
}

#[derive(Default)]
pub(super) struct History {
    root: Option<PathBuf>,
    filtered: bool,
    document: Option<String>,
    path: PathBuf,
    local: Vec<(Arc<HistoryFile>, HistoryRow)>,
    commits: Vec<(PathBuf, FileVersion)>,
    tree: TreeModel<Entry>,
    groups: std::collections::HashMap<String, Vec<usize>>,
    pinned: Option<String>,
    next: Option<Sender<()>>,
}

impl History {
    fn commit<'a>(&'a self, entry: &'a Entry) -> Option<&'a FileVersion> {
        entry.commit.map(|i| &self.commits[i].1)
    }

    fn commit_hash(&self, id: &str) -> Option<&str> {
        self.commit(self.tree.get(id)?)?.id.split_once(':').map(|(_, hash)| hash)
    }

    fn version(&self, id: &str) -> Option<Version> {
        self.tree.get(id)?.version.clone()
    }
}
