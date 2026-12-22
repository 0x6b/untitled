use std::{collections::HashSet, io::Error, path::PathBuf};

use crate::editor::{DocumentId, Editor};

#[derive(Default)]
pub struct SyncResult {
    pub changed: bool,
    pub failed: bool,
}

pub fn sync<'a>(
    tabs: impl IntoIterator<Item = &'a mut Editor>,
    save_edits: bool,
    failure: fn(&'static str, &Error),
) -> SyncResult {
    let mut result = SyncResult::default();
    for ed in tabs {
        // Reloading would cancel unconfirmed input; formatting can move its insertion point.
        if ed.has_japanese_preedit() {
            continue;
        }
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

pub fn save_on_leave<'a>(
    tabs: impl IntoIterator<Item = &'a mut Editor>,
    id: &DocumentId,
    failure: fn(&'static str, &Error),
) {
    if let Some(ed) = tabs.into_iter().find(|ed| ed.buffer.document_id() == id)
        && ed.buffer.is_dirty()
    {
        sync([ed], true, failure);
    }
}

pub fn refresh(
    tabs: &mut [Editor],
    paths: &HashSet<PathBuf>,
    failure: fn(&'static str, &Error),
) -> bool {
    if paths.is_empty() {
        return false;
    }
    let result = sync(tabs.iter_mut().filter(|ed| paths.contains(&ed.path)), false, failure);
    result.changed || result.failed
}
