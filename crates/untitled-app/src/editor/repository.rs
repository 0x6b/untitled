use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::mpsc::Receiver,
};

pub use untitled_vcs::{Baseline, Error, Identity, Requirement, Review, Status};
use untitled_vcs::{markers, review};

use super::{
    DocumentId, Editor,
    remote::OwnerReview,
    session::{Session, WorkspaceId},
};

/// The owner needs a message to prepare its approval request. Bind the
/// request before opening the prompt, then check it again on submission.
pub struct OwnerCommit {
    document: DocumentId,
    path: String,
}

impl OwnerCommit {
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn review(
        &self,
        session: &mut Session,
        message: &str,
    ) -> io::Result<Receiver<io::Result<OwnerReview>>> {
        let editor = session.active();
        if editor.buffer.document_id() != &self.document
            || editor.remote_file_path() != Some(self.path.as_str())
        {
            return Err(io::Error::other("Manuscript changed; review again"));
        }
        session.owner_review(message)
    }
}

/// A local commit stays bound to the manuscript that requested the preview.
pub struct PendingCommit {
    document: DocumentId,
    path: PathBuf,
    proposal: Option<Review>,
}

impl Session {
    pub fn owner_commit(&mut self) -> io::Result<Option<OwnerCommit>> {
        if !matches!(self.workspace_id(), WorkspaceId::Remote { .. }) {
            return Ok(None);
        }
        let editor = self.active();
        let path = editor
            .remote_file_path()
            .ok_or_else(|| io::Error::other("No remote manuscript"))?;
        Ok(Some(OwnerCommit {
            document: editor.buffer.document_id().clone(),
            path: path.into(),
        }))
    }

    pub fn prepare_commit(&mut self) -> Result<PendingCommit, Error> {
        let editor = self.active();
        if editor.path.as_os_str().is_empty() {
            return Err(Error::NotFile);
        }
        let mut pending = PendingCommit {
            document: editor.buffer.document_id().clone(),
            path: editor.path.clone(),
            proposal: None,
        };
        if !editor.buffer.is_dirty() {
            pending.preview(editor)?;
        }
        Ok(pending)
    }

    /// Snapshot visible paths here so repository reads can run off the UI thread.
    pub fn repository_markers(
        &self,
        files: Vec<PathBuf>,
    ) -> impl FnOnce() -> HashMap<PathBuf, Status> + Send + 'static {
        let panes: Vec<_> = self
            .panes
            .tabs()
            .iter()
            .filter_map(|&i| self.tabs.get(i))
            .filter(|e| {
                !e.path.as_os_str().is_empty()
                    && e.ghosttext_source.is_none()
                    && !e.ghosttext_connected
            })
            .map(|e| e.path.clone())
            .collect();
        move || markers(&files, &panes)
    }
}

impl PendingCommit {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn proposal(&self) -> Option<&Review> {
        self.proposal.as_ref()
    }

    fn check(&self, editor: &Editor) -> Result<(), Error> {
        if self.document != *editor.buffer.document_id() || editor.path != self.path {
            return Err(Error::Changed);
        }
        Ok(())
    }

    fn preview(&mut self, editor: &Editor) -> Result<(), Error> {
        let proposal = review(&self.path, editor.buffer.is_dirty())?;
        if !proposal.matches_text(editor.buffer.text()) {
            return Err(Error::Changed);
        }
        self.proposal = Some(proposal);
        Ok(())
    }

    pub fn save_and_review(&mut self, session: &mut Session) -> Result<(), Error> {
        let editor = session.active();
        self.check(editor)?;
        if self.proposal.is_some() {
            return Err(Error::Changed);
        }
        // A save must not touch a staged, untracked or conflicted manuscript.
        match review(&self.path, false) {
            Ok(_) | Err(Error::Unchanged) => (),
            Err(error) => return Err(error),
        }
        editor.sync_with_disk(true)?;
        self.preview(editor)
    }

    pub fn record(&self, session: &mut Session, message: &str) -> Result<(), Error> {
        let editor = session.active();
        self.check(editor)?;
        let proposal = self.proposal().ok_or(Error::Unsaved)?;
        if editor.buffer.is_dirty() || !proposal.matches_text(editor.buffer.text()) {
            return Err(Error::Changed);
        }
        match proposal {
            Review::Git(p) => {
                p.record(&self.path, false, message)?;
            }
            Review::Jj(p) => p.record(&self.path, message)?,
        }
        Ok(())
    }
}
