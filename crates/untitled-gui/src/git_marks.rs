use std::{
    collections::HashMap,
    path::PathBuf,
    thread::{sleep, spawn},
    time::Duration,
};

use rune::Color;
use rune_kit::Kit;
use untitled_git::{Status, markers};

use crate::Workspace;

#[derive(Default)]
pub struct Git {
    pub files: HashMap<PathBuf, Status>,
}

impl Workspace {
    // Schedule the next read only after this one finishes, even on slow UNC shares.
    pub fn poll_git(&mut self) {
        let session = self.session.get_mut();
        let panes: Vec<_> = session
            .panes
            .tabs()
            .iter()
            .filter_map(|&i| session.tabs.get(i))
            .filter(|e| {
                !e.path.as_os_str().is_empty()
                    && e.ghosttext_source.is_none()
                    && !e.ghosttext_connected
            })
            .map(|e| e.path.clone())
            .collect();
        let files = if self.panels.files { self.browser.git_paths() } else { Vec::new() };
        let handle = self.handle.clone();
        spawn(move || {
            let next = markers(&files, &panes);
            handle.update_if(move |s, tx| {
                if s.git.files == next {
                    return false;
                }
                s.git.files = next;
                tx.instant();
                true
            });
            sleep(Duration::from_secs(2));
            handle.update_if(|s, _| {
                s.poll_git();
                false
            });
        });
    }

}

pub fn blue(kit: &Kit) -> Color {
    Color::srgb(if kit.dark { 0x70baff } else { 0x0969da })
}
