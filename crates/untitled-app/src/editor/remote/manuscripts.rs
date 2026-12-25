use untitled_network::{ProjectReader, ProjectText};
use uuid::Uuid;

use super::*;

#[derive(Clone, PartialEq, Eq)]
pub struct Manuscripts {
    workspace: WorkspaceId,
    reader: ProjectReader,
}

pub struct Manuscript {
    binding: Binding,
    document: Document,
}

/// Feedback belongs to the original conversation, not necessarily the file being reviewed.
pub struct Approval {
    pub(super) turn: Uuid,
    pub(super) origin: String,
    pub(super) workspace: WorkspaceId,
    pub(super) path: String,
    pub(super) original: Arc<String>,
}

impl Approval {
    pub fn current(&self, session: &Session) -> bool {
        let Some(ed) = session.tabs.get(session.panes.active()) else {
            return false;
        };
        self.workspace == *session.workspace_id()
            && (Arc::ptr_eq(ed.buffer.shared_text(), &self.original)
                || ed.buffer.text() == *self.original)
            && match (&self.workspace, &ed.context.remote) {
                (Remote { .. }, Some(b)) => b.workspace == self.workspace && b.path == self.path,
                (Remote { .. }, _) | (_, Some(_)) => false,
                (WorkspaceId::Project(root), _) if owner::valid_path(&self.path) => {
                    ed.path == root.join(&self.path)
                }
                _ => true,
            }
    }

    pub fn record(&mut self, session: &mut Session, item: usize, accepted: bool) {
        self.original = session.active().buffer.snapshot();
        session.manuscript_decision(&self.turn.to_string(), &self.origin, item, accepted);
    }
}

impl Session {
    pub fn remote_manuscripts(&self, network: &Network) -> Option<Manuscripts> {
        let workspace = self.workspace_id();
        let Remote { peer, project, .. } = workspace else {
            return None;
        };
        if !self.network.projects.iter().any(|p| &p.id == workspace) {
            return None;
        }
        Some(Manuscripts {
            workspace: workspace.clone(),
            reader: network.project_reader(peer, project)?,
        })
    }

    #[cfg(feature = "test-support")]
    pub fn enable_test_peer(&mut self) {
        self.network.enabled = Some(true);
    }
}

impl Manuscripts {
    pub fn valid_path(path: &str) -> bool {
        owner::valid_path(path)
    }

    pub fn active(&self, session: &Session) -> bool {
        session.workspace_id() == &self.workspace
    }

    pub fn binding<'a>(&self, ed: &'a Editor) -> Option<(&'a str, &'a str)> {
        let binding = ed.context.remote.as_ref()?;
        (binding.workspace == self.workspace).then_some((&binding.path, &binding.base))
    }

    pub async fn files(&self) -> Result<Vec<String>> {
        let mut names = self.reader.files().await?;
        // Like local project lint, exclude untitled drafts and non-Markdown files.
        names.retain(|name| owner::valid_path(name));
        names.sort_unstable();
        names.dedup();
        Ok(names)
    }

    pub async fn read_text(&self, path: &str) -> Result<ProjectText> {
        if !owner::valid_path(path) {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.reader.read_text(path).await
    }

    pub async fn read(&self, path: &str) -> Result<Manuscript> {
        if !owner::valid_path(path) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let document = self.reader.read(path).await?;
        let binding = Binding {
            workspace: self.workspace.clone(),
            path: path.into(),
            base: document.base.clone(),
            shared: Vec::new(),
            needs_check: false,
        };
        Ok(Manuscript { binding, document })
    }
}

impl Manuscript {
    pub fn text(&self) -> &str {
        &self.document.text
    }

    pub fn base(&self) -> &str {
        &self.binding.base
    }

    /// Never replace a tab that was opened or edited while the read was in flight.
    pub fn open(self, session: &mut Session) -> Result<()> {
        if session.workspace_id() != &self.binding.workspace
            || session
                .tabs
                .iter()
                .any(|e| e.context.remote.as_ref().is_some_and(|b| b.path == self.binding.path))
        {
            return Err(Error::other("Project or tab changed"));
        }
        let mut e = Editor::default();
        e.set_journal(session.sqlite_history.as_deref().map(Journal::new));
        e.install_remote(self.binding, self.document.history, &self.document.text)?;
        session.add_recovered_tab(e);
        Ok(())
    }
}
