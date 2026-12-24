use std::collections::HashSet;

use rune::Tx;
use untitled_core::{
    editor::DocumentId,
    watch::{refresh, save_on_leave, sync, sync_on_focus},
};
use untitled_host::{runtime_log::failure, watch::DiskWatch};

use super::Workspace;

pub(super) struct DeferredSync {
    document: DocumentId,
    save: bool,
}

impl Workspace {
    fn composing_tab(&mut self) -> Option<usize> {
        let session = self.session.get_mut();
        (!self.preedit.is_empty() && !self.chat_focused && !session.tabs.is_empty())
            .then(|| session.panes.active())
    }

    // Rune finishes composition after blur. Neither a watcher notification nor
    // focus gain may downgrade a pending save to a refresh.
    fn defer_sync(&mut self, index: usize, save: bool) {
        let session = self.session.get_mut();
        let pending = self.deferred_disk.get_or_insert_with(|| DeferredSync {
            document: session.tabs[index].buffer.document_id().clone(),
            save: false,
        });
        pending.save |= save;
    }

    pub(super) fn watch_files(&mut self) {
        let handle = self.handle.clone();
        self.watch = Some(DiskWatch::new(move |paths| {
            let mut paths: HashSet<_> = paths.into_iter().collect();
            handle.update_if(move |s, tx| {
                if let Some(index) = s.composing_tab()
                    && paths.remove(&s.session.get_mut().active().path)
                {
                    s.defer_sync(index, false);
                }
                let files = s.panels.files && s.browser.refresh(&paths);
                let changed = refresh(&mut s.session.get_mut().tabs, &paths, failure) || files;
                if changed {
                    s.changed(tx);
                }
                changed
            });
        }));
    }

    pub(super) fn sync_on_focus(&mut self, active: bool, tx: &mut Tx) {
        let composing = self.composing_tab();
        if let Some(index) = composing {
            self.defer_sync(index, !active);
        }
        let result = sync_on_focus(self.session.get_mut(), composing, !active, failure);
        if result.changed || result.failed {
            self.changed(tx);
        }
    }

    pub(crate) fn save_on_focus_change(&mut self) {
        let session = self.session.get_mut();
        let current = session.active().buffer.document_id().clone();
        let (previous, was_in_chat) = &self.last_focus;
        if self.preedit.is_empty()
            && (previous != &current || (self.chat_focused && !was_in_chat))
            && save_on_leave(session, previous, failure).changed
        {
            self.network.waker().wake();
        }
        self.last_focus = (current, self.chat_focused);
    }

    pub(crate) fn ready_to_sync(&self) -> bool {
        self.preedit.is_empty() && self.deferred_disk.is_some()
    }

    pub(super) fn resume_disk_sync(&mut self) {
        if self.preedit.is_empty()
            && let Some(pending) = self.deferred_disk.take()
        {
            let session = self.session.get_mut();
            if pending.save {
                if save_on_leave(session, &pending.document, failure).changed {
                    self.network.waker().wake();
                }
            } else {
                let tab = session
                    .all_tabs_mut()
                    .find(|ed| ed.buffer.document_id() == &pending.document);
                sync(tab, false, failure);
            }
        }
    }

    pub(super) fn track_folders(&mut self) {
        if let Some(watch) = &mut self.watch {
            let session = self.session.get_mut();
            let folders = self.browser.folders().filter(|_| self.panels.files);
            watch.track(session.tabs.iter().filter_map(|e| e.path.parent()).chain(folders));
        }
    }
}
