use std::{collections::HashSet, path::PathBuf};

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
    dirs: HashSet<PathBuf>,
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
        Self { backend, dirs: HashSet::new() }
    }

    pub fn track(&mut self, tabs: &[Editor]) {
        let Some(backend) = &mut self.backend else { return };
        self.dirs.retain(|dir| {
            let keep = tabs.iter().any(|ed| ed.path.parent() == Some(dir.as_path()));
            if !keep {
                let _ = backend.unwatch(dir);
            }
            keep
        });
        for dir in tabs.iter().filter_map(|ed| ed.path.parent()) {
            if !self.dirs.contains(dir) && backend.watch(dir, RecursiveMode::NonRecursive).is_ok() {
                self.dirs.insert(dir.to_owned());
            }
        }
    }
}

pub fn refresh(tabs: &mut [Editor], paths: &HashSet<PathBuf>) -> bool {
    let mut changed = false;
    for ed in tabs {
        if paths.contains(&ed.path) {
            changed |= ed.sync_with_disk(false).unwrap_or_else(|err| {
                failure("disk.sync_failed", &err);
                ed.msg = format!("Disk sync failed: {err}");
                true
            });
        }
    }
    changed
}
