use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use notify::{
    Event, EventKind, RecommendedWatcher, RecursiveMode, Result, Watcher, recommended_watcher,
};

use crate::runtime_log::debug;
use std::mem::take;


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

    pub fn track<'a>(&mut self, dirs: impl IntoIterator<Item = &'a Path>) {
        let Some(backend) = &mut self.backend else { return };
        // Mark live directories in place, without copying paths on every frame.
        for dir in dirs {
            if let Some(seen) = self.dirs.get_mut(dir) {
                *seen = true;
            } else if backend.watch(dir, RecursiveMode::NonRecursive).is_ok() {
                self.dirs.insert(dir.to_owned(), true);
            }
        }
        self.dirs.retain(|dir, seen| {
            let keep = take(seen);
            if !keep {
                let _ = backend.unwatch(dir);
            }
            keep
        });
    }
}
