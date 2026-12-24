use std::{collections::HashSet, io::Error, path::PathBuf};

use crate::editor::{DocumentId, Editor, session::Session};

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

pub fn sync_on_focus(
    session: &mut Session,
    composing: Option<usize>,
    save: bool,
    failure: fn(&'static str, &Error),
) -> SyncResult {
    let mut result = SyncResult::default();
    for i in 0..session.tabs.len() {
        if Some(i) == composing {
            continue;
        }
        let ed = &mut session.tabs[i];
        let change = if save && ed.path.as_os_str().is_empty() && ed.buffer.is_dirty() {
            let id = ed.buffer.document_id().clone();
            save_on_leave(session, &id, failure)
        } else {
            sync([ed], save, failure)
        };
        result.changed |= change.changed;
        result.failed |= change.failed;
    }
    result
}

pub fn save_on_leave(
    session: &mut Session,
    id: &DocumentId,
    failure: fn(&'static str, &Error),
) -> SyncResult {
    if let Some(ed) = session.all_tabs_mut().find(|ed| ed.buffer.document_id() == id) {
        if !ed.buffer.is_dirty() {
            return SyncResult::default();
        }
        if !ed.path.as_os_str().is_empty() {
            return sync([ed], true, failure);
        }
    }
    match session.autosave_remote(id) {
        Ok(changed) => SyncResult { changed, failed: false },
        Err(err) => {
            failure("remote.autosave_failed", &err);
            session.active().msg = format!("Autosave failed: {err}");
            SyncResult { changed: false, failed: true }
        }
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
