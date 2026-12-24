use std::collections::HashSet;

use rune::Tx;
use untitled_app::watch::{refresh, save_on_leave, sync_on_focus};
use untitled_host::{runtime_log::failure, watch::DiskWatch};

use super::Workspace;

impl Workspace {
    pub(super) fn watch_files(&mut self) {
        let handle = self.handle.clone();
        self.watch = Some(DiskWatch::new(move |paths| {
            let paths: HashSet<_> = paths.into_iter().collect();
            handle.update_if(move |s, tx| {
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
        let result = sync_on_focus(self.session.get_mut(), !active, failure);
        if result.changed || result.failed {
            self.changed(tx);
        }
    }

    pub(crate) fn save_on_focus_change(&mut self) {
        let session = self.session.get_mut();
        let current = session.active().buffer.document_id().clone();
        let (previous, was_in_chat) = &self.last_focus;
        if (previous != &current || (self.chat_focused && !was_in_chat))
            && save_on_leave(session, previous, failure).changed
        {
            self.network.waker().wake();
        }
        self.last_focus = (current, self.chat_focused);
    }

    pub(super) fn track_folders(&mut self) {
        if let Some(watch) = &mut self.watch {
            let session = self.session.get_mut();
            let folders = self.browser.folders().filter(|_| self.panels.files);
            watch.track(session.tabs.iter().filter_map(|e| e.path.parent()).chain(folders));
        }
    }
}
