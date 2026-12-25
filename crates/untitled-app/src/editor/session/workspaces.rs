use std::{collections::HashSet, fmt::Write as _, iter::once};

use WorkspaceId::*;
use fs::read_dir;
use revision_sqlite::load_recent;
use untitled_workspace::local_read;

use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WorkspaceId {
    Scratch,
    Files,
    GhostText,
    EdSkills,
    Project(PathBuf),
    Remote { peer: String, project: String, name: String },
}

impl WorkspaceId {
    pub(in crate::editor) fn label(&self) -> String {
        match self {
            Scratch => "Scratch".into(),
            Files => "Files".into(),
            GhostText => "GhostText".into(),
            EdSkills => "Ed".into(),
            Remote { name, .. } => name.clone(),
            Project(root) => root
                .file_name()
                .unwrap_or(root.as_os_str())
                .to_string_lossy()
                .into_owned(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::editor) struct SavedTab {
    pub(in crate::editor) id: String,
    pub(in crate::editor) path: PathBuf,
    position: TabPosition,
}

impl SavedTab {
    fn restore(&self, e: &mut Editor) -> Result<()> {
        self.position.clone().restore(e);
        if e.path != self.path || !e.buffer.validate_history() {
            return Err(Error::other("Invalid saved project tab"));
        }
        e.finish_command();
        e.buffer.normalize();
        if let Err(err) = e.sync_with_disk(false) {
            e.msg = err.to_string();
        }
        Ok(())
    }
}

// Switching retains live editors. Recent projects keep only SQLite references.
#[derive(Serialize, Deserialize)]
pub(in crate::editor) struct Parked<T> {
    pub(in crate::editor) id: WorkspaceId,
    pub(in crate::editor) tabs: Vec<T>,
    pub(super) panes: Panes,
    pub(in crate::editor) closed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::editor) saved: Vec<SavedTab>,
}

impl<T> Session<T> {
    pub fn all_tabs(&self) -> impl Iterator<Item = &T> {
        self.tabs.iter().chain(self.parked.iter().flat_map(|w| &w.tabs))
    }

    pub fn all_tabs_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.tabs
            .iter_mut()
            .chain(self.parked.iter_mut().flat_map(|w| &mut w.tabs))
    }

    pub(super) fn valid_workspaces(&self) -> bool {
        let mut seen = HashSet::new();
        if let Some(id) = &self.workspace {
            seen.insert(id);
        }
        self.parked.iter().all(|w| {
            let len = w.tabs.len() + w.saved.len();
            seen.insert(&w.id)
                && (w.saved.is_empty()
                    || (w.closed && w.tabs.is_empty() && matches!(w.id, Project(_))))
                && (len == 0 || w.panes.tabs().iter().all(|&i| i < len))
        })
    }
}

impl Session {
    pub fn workspace_id(&self) -> &WorkspaceId {
        self.workspace.as_ref().unwrap_or(&Scratch)
    }

    pub fn workspace_enabled(&self) -> bool {
        self.workspace.is_some()
    }

    pub fn workspace_name(&self) -> String {
        self.workspace_id().label()
    }

    pub fn in_project(&self) -> bool {
        matches!(self.workspace_id(), Project(_) | Remote { .. })
    }

    pub fn has_explorer(&self) -> bool {
        self.in_project() || self.workspace_id() == &EdSkills
    }

    pub fn set_skills_root(&mut self, root: PathBuf) {
        self.skills_root = Some(root);
    }

    pub fn skill_path<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        let relative = path.strip_prefix(self.skills_root.as_ref()?.parent()?).ok()?;
        (relative.starts_with("skills")
            || matches!(relative.to_str(), Some("ED.md" | "PREFERENCES.md")))
        .then_some(relative)
    }

    pub fn open_skills(&mut self) {
        self.switch_to_workspace(EdSkills);
    }

    pub fn project_root(&self) -> Option<&Path> {
        match self.workspace_id() {
            Project(root) => Some(root),
            _ => None,
        }
    }

    pub fn conversation_scope(&self) -> Option<String> {
        if let Some(root) = self.project_root() {
            return Some(format!("project:{}", root.display()));
        }
        self.tabs
            .get(self.panes.active())?
            .persistent_document_id()
            .map(str::to_owned)
    }

    pub(super) fn enable_workspaces(&mut self) {
        if self.workspace.is_none() {
            // Old checkpoints have a single tab list. Partition it without reopening files.
            let active_file = self
                .tabs
                .get(self.panes.active())
                .is_some_and(|e| !e.path.as_os_str().is_empty());
            self.workspace = Some(if active_file { Files } else { Scratch });
            let other = if active_file { Scratch } else { Files };
            let mut moved = Vec::new();
            for i in (0..self.tabs.len()).rev() {
                if self.tabs[i].path.as_os_str().is_empty() == active_file {
                    moved.push(self.close(i));
                }
            }
            if !moved.is_empty() {
                moved.reverse();
                self.parked.push(Parked {
                    id: other,
                    tabs: moved,
                    saved: Vec::new(),
                    panes: Panes::default(),
                    closed: false,
                });
            }
        }
        // A restored browser draft is never a live connection.
        if let Some(i) = self.parked.iter().position(|w| w.id == GhostText) {
            let ghost = self.parked.remove(i);
            if self.workspace_id() == &Scratch {
                self.tabs.extend(ghost.tabs);
            } else if let Some(w) = self.parked.iter_mut().find(|w| w.id == Scratch) {
                w.tabs.extend(ghost.tabs);
            } else {
                self.parked.push(Parked { id: Scratch, ..ghost });
            }
        }
        if self.workspace_id() == &GhostText {
            self.workspace = Some(Scratch);
            if let Some(i) = self.parked.iter().position(|w| w.id == Scratch) {
                self.tabs.extend(self.parked.remove(i).tabs);
            }
        }
        if self.project_root().is_some_and(|root| !root.is_dir()) {
            self.switch_to_workspace(Scratch);
            self.parked[0].closed = true;
        }
        self.leave_empty_workspace();
    }

    pub(in crate::editor) fn choices(&self) -> Vec<WorkspaceId> {
        let mut ids = vec![Scratch];
        for id in [GhostText, Files] {
            if self.workspace_id() == &id || self.parked.iter().any(|w| w.id == id) {
                ids.push(id);
            }
        }
        if self.skills_root.is_some()
            || self.workspace_id() == &EdSkills
            || self.parked.iter().any(|w| w.id == EdSkills)
        {
            ids.push(EdSkills);
        }
        if self.in_project() {
            ids.push(self.workspace_id().clone());
        }
        for closed in [false, true] {
            ids.extend(
                self.parked
                    .iter()
                    .filter(|w| matches!(w.id, Project(_) | Remote { .. }) && w.closed == closed)
                    .map(|w| w.id.clone()),
            );
            ids.extend(
                self.network
                    .projects
                    .iter()
                    .filter(|p| {
                        p.recent == closed
                            && &p.id != self.workspace_id()
                            && !self.parked.iter().any(|w| w.id == p.id)
                    })
                    .map(|p| p.id.clone()),
            );
        }
        let cached = self
            .closed_ids
            .iter()
            .rev()
            .filter_map(|key| self.closed_remote.get(key).map(|(id, _)| id));
        for id in once(self.workspace_id())
            .chain(self.parked.iter().map(|w| &w.id))
            .chain(cached)
        {
            if matches!(id, Remote { .. }) && !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        ids
    }

    pub fn workspace_choices(&self) -> Vec<(String, String)> {
        // Keep the workspace switcher available if the local transport fails.
        #[derive(serde::Serialize, serde::Deserialize)]
        struct Projects {}
        local_read("projects", Projects {}, |_| Ok(self.workspace_rows()))
            .unwrap_or_else(|_| self.workspace_rows())
    }

    fn workspace_rows(&self) -> Vec<(String, String)> {
        self.choices()
            .into_iter()
            .map(|id| {
                let parked = self.parked.iter().find(|w| w.id == id);
                let count = if &id == self.workspace_id() {
                    self.tabs.len()
                } else {
                    parked.map_or(0, |w| w.tabs.len())
                };
                let mut detail = if parked.is_some_and(|w| w.closed) {
                    "Recent".into()
                } else if count == 1 {
                    "1 tab".into()
                } else {
                    format!("{count} tabs")
                };
                if let Project(path) = &id {
                    write!(detail, " · {}", path.display()).unwrap();
                } else if let Remote { peer, .. } = &id {
                    let closed = parked
                        .map(|w| w.closed)
                        .or_else(|| (&id == self.workspace_id()).then_some(false));
                    detail = self.network.project_label(&id, peer, closed);
                }
                (id.label(), detail)
            })
            .collect()
    }

    pub fn active_workspace_index(&self) -> usize {
        self.choices()
            .iter()
            .position(|id| id == self.workspace_id())
            .unwrap_or(0)
    }

    pub fn select_workspace(&mut self, index: usize) -> Result<()> {
        let id = self
            .choices()
            .into_iter()
            .nth(index)
            .ok_or_else(|| Error::other("Workspace no longer available"))?;
        self.activate_workspace(id)
    }

    pub(in crate::editor) fn activate_workspace(&mut self, id: WorkspaceId) -> Result<()> {
        if matches!(id, Remote { .. }) {
            if (self.workspace_id() == &id && !self.tabs.is_empty())
                || self.parked.iter().any(|w| w.id == id && !w.tabs.is_empty())
            {
                self.switch_to_workspace(id);
                return Ok(());
            }
            return self.browse_remote(id);
        }
        if let Project(root) = id {
            return self.open_folder(&root);
        }
        self.switch_to_workspace(id);
        if self.tabs.is_empty() && self.workspace_id() != &EdSkills {
            self.new_scratch();
        }
        Ok(())
    }

    pub fn prompt_open_folder(&mut self) {
        let e = self.active();
        e.set_mode(Mode::Command);
        e.cmd = "open-folder ".into();
        e.prompt_cursor = None;
    }

    pub(in crate::editor) fn switch_to_workspace(&mut self, id: WorkspaceId) {
        if self.workspace.as_ref() == Some(&id) {
            return;
        }
        let next = self
            .parked
            .iter()
            .position(|w| w.id == id)
            .map(|i| self.parked.remove(i));
        let previous = self.workspace.replace(id).unwrap_or(Scratch);
        self.project_prompt = None;
        if !self.tabs.is_empty() || matches!(previous, Project(_) | Remote { .. }) {
            self.parked.insert(
                0,
                Parked {
                    id: previous,
                    tabs: take(&mut self.tabs),
                    saved: Vec::new(),
                    panes: take(&mut self.panes),
                    closed: false,
                },
            );
        }
        self.panes = Panes::default();
        if let Some(w) = next {
            self.tabs = w.tabs;
            self.panes = w.panes;
        }
    }

    pub fn switch_to_ghosttext(&mut self) {
        if self.workspace_enabled() {
            self.switch_to_workspace(GhostText);
        }
    }

    pub fn select_ghosttext_tab(&mut self, document: &DocumentId) -> bool {
        // Switching first could leave the editor in an empty workspace.
        let tabs = match &self.workspace {
            None | Some(GhostText) => &self.tabs,
            Some(_) => {
                let Some(w) = self.parked.iter().find(|w| w.id == GhostText) else {
                    return false;
                };
                &w.tabs
            }
        };
        let Some(index) = tabs.iter().position(|e| e.buffer.document_id() == document) else {
            return false;
        };
        self.switch_to_ghosttext();
        self.panes.select(index);
        true
    }

    /// A restored browser draft lives in Scratch until the browser confirms the match.
    pub fn route_resumed_ghosttext(&mut self, document: &DocumentId) {
        let matches = |e: &Editor| e.buffer.document_id() == document;
        let previous = self.workspace_id().clone();
        let (index, focused) = if let Some(index) = self.tabs.iter().position(matches) {
            if previous == GhostText {
                return;
            }
            (index, self.panes.active() == index)
        } else if let Some((id, index)) = self
            .parked
            .iter()
            .find_map(|w| w.tabs.iter().position(matches).map(|index| (&w.id, index)))
        {
            if id == &GhostText {
                return;
            }
            self.switch_to_workspace(id.clone());
            (index, false)
        } else {
            return;
        };
        let tab = self.close(index);
        self.switch_to_workspace(GhostText);
        self.tabs.push(tab);
        if focused {
            self.panes.select(self.tabs.len() - 1);
        } else {
            self.switch_to_workspace(previous);
        }
    }

    pub(super) fn leave_empty_workspace(&mut self) {
        if self.tabs.is_empty() && matches!(self.workspace_id(), Files | GhostText) {
            let id = self
                .parked
                .iter()
                .find(|w| !w.closed)
                .map_or(Scratch, |w| w.id.clone());
            self.switch_to_workspace(id);
        }
    }

    pub fn close_folder(&mut self) -> Result<()> {
        if matches!(self.workspace_id(), Remote { .. }) {
            self.activate_workspace(Scratch)?;
            self.parked[0].closed = true;
            return Ok(());
        }
        if self.project_root().is_none() {
            return Err(Error::other("No folder open"));
        }
        let project = self.workspace_id().clone();
        let next = if self.parked.iter().any(|w| w.id == Files) { Files } else { Scratch };
        let previous_number = self.last_scratch_number;
        self.activate_workspace(next)?;
        self.parked[0].closed = true;
        if let Some(db) = &self.sqlite_history {
            let w = &mut self.parked[0];
            w.saved = w
                .tabs
                .iter()
                .map(|e| SavedTab {
                    id: document_id(e).unwrap().to_owned(),
                    path: e.path.clone(),
                    position: CheckpointKind::Sqlite.capture(e).position,
                })
                .collect();
            // Checkpoint the documents and the Recent entry together. Keep the live
            // editors available for rollback until the transaction commits.
            if let Err(err) = self.persist(db) {
                if self.last_scratch_number != previous_number {
                    self.tabs.clear();
                    self.last_scratch_number = previous_number;
                }
                self.switch_to_workspace(project);
                return Err(err);
            }
            self.parked[0].tabs = Vec::new();
        }
        Ok(())
    }

    // Stage every read before changing the current workspace. Opening a single
    // chapter must leave the rest of its closed project unloaded.
    pub(super) fn resume_saved(&mut self, path: &Path, folder: bool) -> Result<()> {
        let Some(db) = &self.sqlite_history else {
            return Ok(());
        };
        let mut selected = Vec::new();
        let mut ids = Vec::new();
        for (wi, w) in self.parked.iter().enumerate() {
            let entire = folder && matches!(&w.id, Project(root) if root == path);
            for (i, tab) in w.saved.iter().enumerate() {
                if entire || tab.path == path || (folder && tab.path.starts_with(path)) {
                    selected.push((wi, i, entire));
                    ids.push(tab.id.clone());
                }
            }
        }
        if ids.is_empty() {
            return Ok(());
        }
        let mut editors = load_recent(db, ids)?;
        for (&(wi, i, _), editor) in selected.iter().zip(&mut editors) {
            self.parked[wi].saved[i].restore(editor)?;
        }
        for ((wi, i, entire), editor) in selected.into_iter().zip(editors).rev() {
            let w = &mut self.parked[wi];
            w.saved.remove(i);
            if !entire {
                w.panes.closed(i, w.saved.len());
            }
            w.tabs.insert(0, editor);
        }
        Ok(())
    }

    pub fn open_folder(&mut self, path: &Path) -> Result<()> {
        let root = path.canonicalize()?;
        read_dir(&root)?;
        if root.to_str().is_none() {
            return Err(Error::other("Folder path must be UTF-8"));
        }
        if self.project_root() == Some(&root) {
            return Ok(());
        }
        if self.choices().iter().any(|id| {
            matches!(id, Project(p) if p != &root && (p.starts_with(&root) || root.starts_with(p)))
                && !self.parked.iter().any(|w| &w.id == id && w.closed)
        }) {
            return Err(Error::other("Close the overlapping project first"));
        }
        self.resume_saved(&root, true)?;
        self.switch_to_workspace(Project(root.clone()));
        for w in &mut self.parked {
            if w.id == EdSkills {
                continue;
            }
            let start = self.tabs.len();
            for i in (0..w.tabs.len()).rev() {
                if w.tabs[i].path.starts_with(&root) {
                    self.tabs.insert(start, w.tabs.remove(i));
                    if w.saved.is_empty() {
                        w.panes.closed(i, w.tabs.len());
                    }
                }
            }
        }
        self.parked
            .retain(|w| !w.tabs.is_empty() || matches!(w.id, Project(_)));
        Ok(())
    }

    pub(super) fn destination(&self, path: &Path) -> WorkspaceId {
        if self.skill_path(path).is_some() {
            return EdSkills;
        }
        if self.project_root().is_some_and(|root| path.starts_with(root)) {
            return self.workspace_id().clone();
        }
        self.parked
            .iter()
            .find(|w| !w.closed && matches!(&w.id, Project(root) if path.starts_with(root)))
            .map_or(Files, |w| w.id.clone())
    }

    pub(super) fn route_file(&mut self, path: &Path) {
        if !self.workspace_enabled() {
            return;
        }
        let dest = self.destination(path);
        self.switch_to_workspace(dest);
        for w in &mut self.parked {
            if (w.closed || self.workspace == Some(EdSkills))
                && let Some(i) = w.tabs.iter().position(|t| t.path == path)
            {
                self.tabs.push(w.tabs.remove(i));
                if w.saved.is_empty() {
                    w.panes.closed(i, w.tabs.len());
                }
                break;
            }
        }
    }

    pub(super) fn restore_scratch_workspace(&mut self, id: &str) -> Result<()> {
        if let Some(root) = self.closed_projects.get(id).cloned() {
            self.open_folder(&root)?;
        } else if self.workspace_enabled() {
            self.switch_to_workspace(Scratch);
        }
        Ok(())
    }

    pub fn background_scratch(&mut self, text: &str) -> String {
        let previous = self.workspace.clone();
        self.prepare_scratch();
        let panes = self.panes;
        self.add(None).unwrap();
        let editor = self.active();
        editor.replace_with_origin(0, 0, text, Some(InputOrigin::Review));
        let title = editor.title();
        self.panes = panes;
        if let Some(id) = previous {
            self.switch_to_workspace(id);
        }
        title
    }

    pub fn new_in_scratch(&mut self) {
        if self.workspace_id() != &Scratch {
            self.switch_to_workspace(Scratch);
        }
        self.new_scratch();
    }

    pub(in crate::editor) fn prepare_scratch(&mut self) {
        if matches!(self.workspace_id(), Files | GhostText | EdSkills | Remote { .. }) {
            self.switch_to_workspace(Scratch);
        }
    }

    pub(super) fn route_saved_tab(&mut self) {
        if !self.workspace_enabled() {
            return;
        }
        let dest = self.destination(&self.tabs[self.panes.active()].path);
        if &dest == self.workspace_id() {
            return;
        }
        let tab = self.close(self.panes.active());
        if self.tabs.is_empty() && self.project_root().is_some() {
            self.new_scratch();
        }
        self.switch_to_workspace(dest);
        self.panes.select(self.tabs.len());
        self.tabs.push(tab);
    }

    pub(in crate::editor) fn follow_document(&mut self, id: &str) -> Result<()> {
        if let Some(w) = self.parked.iter().find(|w| {
            w.tabs.iter().any(|e| e.persistent_document_id() == Some(id))
                || w.saved.iter().any(|tab| tab.id == id)
        }) {
            self.activate_workspace(w.id.clone())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use fs::create_dir;
    #[cfg(test)]
    use fs::rename;

    use super::*;

    #[test]
    fn skills_are_never_listed_as_peer_projects() -> Result<()> {
        let root = tempdir()?;
        let file = root.path().join("session.sqlite");
        let mut s = Session::open_locked(&file, vec![], |_| {})?;
        s.set_skills_root(root.path().join("skills"));
        s.open_skills();
        assert!(s.owner_projects().is_empty());
        let path = root.path().join("skills/translate/SKILL.md");
        fs::create_dir_all(path.parent().unwrap())?;
        s.add(Some(path.clone()))?;
        s.active().load_template("instructions");
        assert_eq!(s.workspace_id(), &EdSkills);
        s.select_workspace(0)?;
        assert!(s.owner_projects().is_empty());
        s.add(Some(path))?;
        assert_eq!(s.active().buffer.text(), "instructions");
        s.close_tab(&file, LastTab::NewScratch)?;
        assert_eq!(s.workspace_id(), &EdSkills);
        assert!(s.tabs.is_empty());
        Ok(())
    }

    #[test]
    fn new_commands_keep_project_and_independent_drafts_separate() -> Result<()> {
        let root = tempdir()?;
        let mut s = Session::default();
        s.open_folder(root.path())?;
        let project = s.conversation_scope();
        let run = |s: &mut Session, name: &str| {
            s.active().cmd = name.into();
            s.submit_command(&mut vec![], |_| unreachable!());
        };
        run(&mut s, "new-in-project");
        assert_eq!(s.conversation_scope(), project);
        assert!(s.active().mode() == Mode::Insert);
        s.active().replace(0, 0, "chapter");
        run(&mut s, "new");
        assert_eq!(s.workspace_id(), &Scratch);
        assert_eq!(s.tabs.len(), 1);
        assert_ne!(s.conversation_scope(), project);
        assert!(s.active().mode() == Mode::Insert);
        s.active().replace(0, 0, "note");
        run(&mut s, "new-in-project");
        assert_eq!(s.workspace_id(), &Scratch);
        assert_eq!(s.tabs.len(), 2);
        assert_eq!(s.tabs[0].buffer.text(), "note");
        assert_eq!(s.active().buffer.text(), "");
        assert!(s.active().mode() == Mode::Insert);
        s.open_folder(root.path())?;
        assert_eq!(s.tabs.len(), 1);
        assert_eq!(s.active().buffer.text(), "chapter");
        assert!(read_dir(root.path())?.next().is_none());
        Ok(())
    }

    #[test]
    fn legacy_session_partitions_once_and_keeps_live_tabs_and_split() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("session.sqlite");
        let book = dir.path().join("book");
        create_dir(&book)?;
        let chapter = book.join("chapter.md");
        write(&chapter, "original")?;
        let mut old = Session::restore(&db)?;
        old.new_scratch();
        old.active().replace(0, 0, "私用");
        let note = old.conversation_scope();
        old.add(Some(chapter.clone()))?;
        old.active().set_mode(Mode::Insert);
        old.active().set_external_selection(0..0);
        old.active().replace(0, 0, "new ");
        let id = old.conversation_scope();
        old.persist(&db)?;
        let mut s = Session::open_locked(&db, vec![], |_| {})?;
        assert_eq!(s.workspace_id(), &Files);
        assert_eq!(s.conversation_scope(), id);
        assert_eq!(s.tabs.len(), 1);
        s.open_argument(book.clone())?;
        assert_eq!(s.active().buffer.text(), "new original");
        let scope = s.conversation_scope();
        s.new_scratch();
        assert_eq!(scope, s.conversation_scope());
        s.active().replace(0, 0, "別案");
        s.panes.split_to(0, Axis::Vertical);
        s.select_workspace(0)?;
        assert_eq!(s.conversation_scope(), note);
        assert_eq!(s.active().buffer.text(), "私用");
        s.persist(&db)?;
        let mut s = Session::open_locked(&db, vec![chapter.clone()], |_| {})?;
        assert_eq!(s.conversation_scope(), scope);
        assert_eq!(s.panes.tabs(), &[1, 0]);
        assert_eq!(s.tabs[1].buffer.text(), "別案");
        assert_eq!(s.all_tabs().count(), 3);
        s.close_folder()?;
        assert_eq!(s.all_tabs().count(), 1);
        let mut s = Session::open_locked(&db, vec![], |_| {})?;
        assert_eq!(s.all_tabs().count(), 1);
        s.open_argument(chapter)?;
        assert_eq!(s.active().buffer.text(), "new original");
        assert_eq!(s.all_tabs().count(), 2);
        assert_eq!(s.conversation_scope(), id);
        s.open_folder(&book)?;
        assert_eq!(s.tabs.len(), 2);
        assert_eq!(s.all_tabs().count(), 3);
        Ok(())
    }

    #[test]
    fn recent_releases_text_and_restores_positions_and_history() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("session.sqlite");
        let mut s = Session::open_locked(&db, vec![dir.path().to_owned()], |_| {})?;
        s.new_scratch();
        s.active().replace(0, 0, "chapter");
        let weak = Arc::downgrade(&s.active().buffer.snapshot());
        s.new_scratch();
        s.active().replace(0, 0, "second");
        s.panes.split_to(0, Axis::Vertical);
        s.persist(&db)?;
        s.active().set_external_selection(2..5);
        s.close_folder()?;
        assert!(weak.upgrade().is_none());
        s.persist(&db)?;
        let mut s = Session::open_locked(&db, vec![], |_| {})?;
        s.open_folder(dir.path())?;
        assert_eq!(s.panes.tabs(), &[1, 0]);
        assert_eq!(s.active().external_selection(), 2..5);
        assert_eq!(s.active().buffer.text(), "chapter");
        s.active().key(K::Char('u'));
        assert_eq!(s.active().buffer.text(), "");
        Ok(())
    }

    #[test]
    fn failed_close_keeps_the_project_live() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("session.sqlite");
        let mut s = Session::open_locked(&db, vec![dir.path().to_owned()], |_| {})?;
        s.new_scratch();
        s.active().replace(0, 0, "in progress");
        rename(&db, dir.path().join("offline"))?;
        assert!(s.close_folder().is_err());
        assert!(s.project_root().is_some());
        assert_eq!(s.active().buffer.text(), "in progress");
        assert_eq!(s.all_tabs().count(), 1);
        Ok(())
    }

    #[test]
    fn closed_scratch_returns_to_its_own_project() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("session.sqlite");
        let mut s = Session::open_locked(&db, vec![dir.path().to_owned()], |_| {})?;
        s.new_scratch();
        s.active().replace(0, 0, "別案");
        s.close_tab(&db, LastTab::NewScratch)?;
        s.close_folder()?;
        s.persist(&db)?;
        let mut s = Session::open_locked(&db, vec![], |_| {})?;
        assert!(s.reopen_closed_tab()?);
        assert_eq!(s.project_root(), Some(dir.path()));
        assert_eq!(s.active().buffer.text(), "別案");
        Ok(())
    }

    #[test]
    fn failed_open_preserves_focus_and_last_file_returns_to_project() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("session.sqlite");
        let root = dir.path().join("project");
        create_dir(&root)?;
        let mut s = Session::open_locked(&db, vec![root.clone()], |_| {})?;
        let bad = dir.path().join("bad");
        write(&bad, [255])?;
        assert!(s.open_argument(bad).is_err());
        assert!(s.open_folder(dir.path()).is_err());
        let original = s.conversation_scope();
        s.new_scratch();
        s.active().replace(0, 0, "notes");
        s.save_as(dir.path().join("notes.txt").to_str().unwrap())?;
        assert_eq!(s.workspace_id(), &Files);
        s.close_tab(&db, LastTab::NewScratch)?;
        assert_eq!(s.conversation_scope(), original);
        assert_eq!(s.active().buffer.text(), "");
        Ok(())
    }
}
