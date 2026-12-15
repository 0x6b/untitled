use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use notify::{
    Event, EventKind, RecommendedWatcher, RecursiveMode, Result, Watcher, recommended_watcher,
};

use crate::{
    editor::Editor,
    runtime_log::{debug, failure},
};

/// Watch directories rather than files so atomic replacements stay observable.
pub struct DiskWatch {
    backend: Option<RecommendedWatcher>,
    dirs: HashMap<PathBuf, bool>,
}

impl DiskWatch {
    pub fn new(changed: impl Fn(Vec<PathBuf>) + Send + 'static) -> Self {
        let backend = recommended_watcher(move |event: Result<Event>| {
            if let Ok(event) = event
                && matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                )
            {
                changed(event.paths);
            }
        })
        .ok(); // Focus changes still check disk when watching is unavailable.
        debug(if backend.is_some() { "disk.watch_ready" } else { "disk.watch_unavailable" });
        Self { backend, dirs: HashMap::new() }
    }

    pub fn track(&mut self, tabs: &[Editor]) {
        let Some(backend) = &mut self.backend else { return };
        // Mark live directories in place, without copying paths on every frame.
        for dir in tabs.iter().filter_map(|ed| ed.path.parent()) {
            if let Some(seen) = self.dirs.get_mut(dir) {
                *seen = true;
            } else if backend.watch(dir, RecursiveMode::NonRecursive).is_ok() {
                self.dirs.insert(dir.to_owned(), true);
            }
        }
        self.dirs.retain(|dir, seen| {
            let keep = std::mem::take(seen);
            if !keep {
                let _ = backend.unwatch(dir);
            }
            keep
        });
    }
}

#[derive(Default)]
pub struct SyncResult {
    pub changed: bool,
    pub failed: bool,
}

pub fn sync<'a>(tabs: impl IntoIterator<Item = &'a mut Editor>, save_edits: bool) -> SyncResult {
    let mut result = SyncResult::default();
    for ed in tabs {
        match ed.sync_with_disk(save_edits) {
            Ok(updated) => result.changed |= updated,
            Err(err) => {
                failure("disk.sync_failed", &err);
                ed.msg = format!("Disk sync failed: {err}");
                result.failed = true;
            }
        }
    }
    result
}

pub fn refresh(tabs: &mut [Editor], paths: &HashSet<PathBuf>) -> bool {
    if paths.is_empty() {
        return false;
    }
    let result = sync(tabs.iter_mut().filter(|ed| paths.contains(&ed.path)), false);
    result.changed || result.failed
}
