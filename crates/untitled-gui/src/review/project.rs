mod remote;

#[cfg(feature = "textlint")]
use std::thread::spawn;
use std::{
    collections::HashMap,
    fs,
    mem::take,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};
#[cfg(feature = "textlint")]
use std::{collections::HashSet, fmt::Write as _};

use untitled_app::editor::{DocumentId, Editor, Mode, session::Session};
#[cfg(feature = "textlint")]
use untitled_assistant::ed::project_markdown;
use untitled_assistant::ed::valid_project_file;
use untitled_review::{ProjectEdits, Proposal};

use super::{Review, cancel_form, open_form};
#[cfg(feature = "textlint")]
use crate::textlint::lint_project;
use crate::{Workspace, failure, sync};

type Message = (i64, usize);
type Reviews = HashMap<DocumentId, Review>;

pub struct ProjectReview {
    root: PathBuf,
    remote: Option<remote::RemoteLint>,
    files: Vec<File>,
    origin: Option<(DocumentId, usize)>,
}

struct File {
    relative: String,
    path: PathBuf,
    state: State,
}

struct Pending {
    message: Option<Message>,
    changes: Vec<(usize, Proposal)>,
}

enum State {
    Queued(Arc<String>, Pending),
    Open(DocumentId, Weak<()>),
    Done,
    Stale,
}

impl File {
    fn pending(&self, reviews: &Reviews) -> Option<usize> {
        match &self.state {
            State::Queued(_, pending) => Some(pending.changes.len()),
            State::Open(id, token) => reviews
                .get(id)
                .filter(|r| token.ptr_eq(&r.token()))
                .map(Review::pending_count),
            State::Done => Some(0),
            State::Stale => None,
        }
    }

    fn matches(&self, ed: &Editor, reviews: &Reviews) -> bool {
        let id = ed.buffer.document_id();
        match &self.state {
            State::Queued(text, _) => {
                ed.buffer.text() == text.as_str() && !reviews.get(id).is_some_and(Review::busy)
            }
            State::Open(document, _) => document == id && self.pending(reviews).is_some(),
            State::Done | State::Stale => false,
        }
    }

    fn attach(&mut self, ed: &mut Editor, reviews: &mut Reviews) {
        let State::Queued(_, pending) = &mut self.state else { return };
        let mut review =
            Review::indexed_proposal(&mut ed.buffer, take(&mut pending.changes), pending.message);
        if let Err(err) = open_form(&mut review) {
            ed.msg = format!("Cannot open review: {err}");
        }
        let id = ed.buffer.document_id().clone();
        self.state = State::Open(id.clone(), review.token());
        reviews.insert(id, review);
    }

    fn visit(&mut self, session: &mut Session, reviews: &mut Reviews, forward: bool) -> bool {
        let panes = session.panes;
        if let Some(index) = session.tabs.iter().position(|ed| ed.path == self.path) {
            session.panes.select(index);
        } else {
            // Do not leave an extra tab behind for an already stale disk snapshot.
            let State::Queued(text, _) = &self.state else { return false };
            if fs::read_to_string(&self.path).as_ref().ok() != Some(text.as_ref())
                || session.add(Some(self.path.clone())).is_err()
            {
                return false;
            }
        }
        let ed = session.active();
        if ed.path != self.path || !self.matches(ed, reviews) || !disk_matches(ed) {
            session.panes = panes;
            return false;
        }
        self.attach(ed, reviews);
        ed.set_mode(Mode::Normal);
        reviews
            .get_mut(ed.buffer.document_id())
            .unwrap()
            .step_within(forward, true, |range| ed.set_external_selection(range))
    }
}

// Dirty drafts can legitimately differ from the disk snapshot. Ask the editor
// about conflicts without reloading a clean buffer underneath tracked ranges.
fn disk_matches(ed: &mut Editor) -> bool {
    if ed.buffer.is_dirty() {
        ed.sync_with_disk(false).is_ok() && !ed.disk_conflict
    } else {
        fs::read_to_string(&ed.path).is_ok_and(|text| text == ed.buffer.text())
    }
}

fn save_before_leaving(ed: &mut Editor, root: &Path) -> bool {
    if !ed.buffer.is_dirty() || ed.path.as_os_str().is_empty() {
        return true;
    }
    if ed.has_japanese_preedit()
        || !ed.path.starts_with(root)
        || ed.path.canonicalize().as_ref().ok() != Some(&ed.path)
    {
        ed.msg = "Cannot safely save this file. Review paused.".into();
        return false;
    }
    if sync([&mut *ed], true, failure).failed {
        return false;
    }
    if ed.buffer.is_dirty() {
        ed.msg = "File changed on disk. Review paused; changes not saved.".into();
        return false;
    }
    true
}

impl ProjectReview {
    pub(crate) fn cancel_navigation(&mut self) {
        if let Some(remote) = &mut self.remote {
            remote.visit = None;
        }
    }

    pub(super) fn for_review<'a>(
        review: &Review,
        projects: &'a mut HashMap<Message, Self>,
        lint: &'a mut Option<Self>,
    ) -> Option<&'a mut Self> {
        if let Some(message) = review.context {
            return projects.get_mut(&message);
        }
        lint.as_mut().filter(|project| project.owns(review))
    }

    fn owns(&self, review: &Review) -> bool {
        let current = review.token();
        self.files
            .iter()
            .any(|file| matches!(&file.state, State::Open(_, token) if token.ptr_eq(&current)))
    }

    fn cancel(self, reviews: &mut Reviews) {
        for file in self.files {
            if let State::Open(id, token) = file.state
                && reviews.get(&id).is_some_and(|r| token.ptr_eq(&r.token()))
            {
                cancel_form(&mut reviews.remove(&id).unwrap());
            }
        }
    }

    pub(crate) fn attach_lint(&mut self, ed: &mut Editor, reviews: &mut Reviews) {
        let path = match &self.remote {
            Some(remote) => {
                let Some((name, _)) = remote.reader.binding(ed) else { return };
                Path::new(name)
            }
            None => &ed.path,
        };
        let Ok(i) = self.files.binary_search_by(|f| f.path.as_path().cmp(path)) else { return };
        let file = &mut self.files[i];
        if matches!(file.state, State::Queued(..)) {
            let current = match &self.remote {
                Some(remote) => remote.matches(file, ed),
                None => disk_matches(ed),
            };
            if current && file.matches(ed, reviews) {
                file.attach(ed, reviews);
            } else {
                file.state = State::Stale;
                ed.msg = "Skipped changed or busy file. Run :lint-project again.".into();
            }
        }
    }

    pub fn queued_paths(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().filter_map(|file| match &file.state {
            State::Queued(_, _) => Some(file.path.as_path()),
            _ => None,
        })
    }

    pub fn origin(&self, session: &Session) -> Option<String> {
        let (id, _) = self.origin.as_ref()?;
        let ed = session.tabs.iter().find(|ed| ed.buffer.document_id() == id)?;
        Some(
            ed.path
                .strip_prefix(&self.root)
                .map_or_else(|_| ed.title(), |path| path.display().to_string()),
        )
    }

    pub fn pending(&self, reviews: &Reviews) -> bool {
        self.files
            .iter()
            .any(|file| file.pending(reviews).is_some_and(|n| n > 0))
    }

    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            remote: None,
            files: Vec::new(),
            origin: None,
        }
    }

    pub fn append(
        &mut self,
        message: Option<Message>,
        files: Vec<ProjectEdits<impl Into<Proposal>>>,
        mut offset: usize,
    ) {
        for ProjectEdits { path, text, changes } in files {
            let start = offset;
            offset += changes.len();
            let Ok(relative) = path.strip_prefix(&self.root) else { continue };
            let relative = relative.to_string_lossy().into_owned();
            let indexed = (start..offset).zip(changes.into_iter().map(Into::into));
            match self.files.binary_search_by(|file| file.path.cmp(&path)) {
                Ok(i) => {
                    if let State::Queued(original, previous) = &mut self.files[i].state
                        && *original == text
                    {
                        previous.changes.extend(indexed);
                    } else {
                        self.files[i].state = State::Stale;
                    }
                }
                Err(i) => self.files.insert(
                    i,
                    File {
                        relative,
                        path,
                        state: State::Queued(text, Pending { message, changes: indexed.collect() }),
                    },
                ),
            }
        }
    }

    pub fn progress(&self, reviews: &Reviews) -> Vec<(String, usize, bool)> {
        self.files
            .iter()
            .map(|file| {
                let count = file.pending(reviews);
                (file.relative.clone(), count.unwrap_or_default(), count.is_none())
            })
            .collect()
    }

    // A move preserves the document and its tracked ranges. A save-as creates a
    // new document and must never inherit proposals for the original.
    fn follow_moves(&mut self, session: &Session) {
        if self.remote.is_some() {
            return;
        }
        let mut changed = false;
        for file in &mut self.files {
            if let State::Open(id, _) = &file.state
                && let Some(ed) = session.tabs.iter().find(|ed| ed.buffer.document_id() == id)
                && file.path != ed.path
                && let Ok(relative) = ed.path.strip_prefix(&self.root)
            {
                file.relative = relative.to_string_lossy().into_owned();
                file.path.clone_from(&ed.path);
                changed = true;
            }
        }
        if changed {
            self.files.sort_by(|a, b| a.path.cmp(&b.path));
        }
    }

    pub(super) fn check_active(&mut self, session: &mut Session, review: &Review) -> bool {
        if let Some(remote) = &self.remote {
            let Some(file) = self.files.iter_mut().find(|file| {
                matches!(&file.state, State::Open(_, token) if token.ptr_eq(&review.token()))
            }) else { return false };
            return remote.reader.active(session) && remote.matches(file, session.active());
        }
        self.follow_moves(session);
        let ed = session.active();
        let Some(file) = self.files.iter_mut().find(|file| file.path == ed.path) else {
            return false;
        };
        if matches!(&file.state, State::Open(_, token) if token.ptr_eq(&review.token()))
            && ed.project_root(Path::new("")) == self.root
            && valid_project_file(&self.root, &file.path)
            && disk_matches(ed)
        {
            return true;
        }
        file.state = State::Stale;
        false
    }

    fn navigate(
        &mut self,
        session: &mut Session,
        reviews: &mut Reviews,
        start: usize,
        count: usize,
        forward: bool,
    ) {
        if let Some(remote) = &mut self.remote {
            remote.navigate(&mut self.files, session, reviews, start, count, forward);
            return;
        }
        if session.project_root() != Some(&self.root) {
            return;
        }
        let ed = session.active();
        let origin = (ed.buffer.document_id().clone(), ed.buffer.head());
        let has_tab = !session.tabs.is_empty();
        let len = self.files.len();
        for n in 0..count {
            let i = if forward { (start + n) % len } else { (start + len - n) % len };
            let file = &mut self.files[i];
            if file.pending(reviews).unwrap_or_default() == 0 {
                continue;
            }
            if valid_project_file(&self.root, &file.path) {
                let ed = session.active();
                if ed.path != file.path && !save_before_leaving(ed, &self.root) {
                    return;
                }
                if file.visit(session, reviews, forward) {
                    if has_tab {
                        self.origin.get_or_insert(origin);
                    }
                    return;
                }
            }
            if let State::Open(id, _) = &file.state {
                reviews.remove(id);
            }
            file.state = State::Stale;
            session.active().msg = format!("Skipped stale review: {}", file.relative);
        }
    }

    pub(super) fn visit(
        &mut self,
        session: &mut Session,
        reviews: &mut Reviews,
        path: Option<&str>,
        forward: bool,
    ) {
        // A chat link may still carry the path shown before the move.
        let target = path
            .and_then(|name| self.files.iter().find(|file| file.relative == name))
            .and_then(|file| match &file.state {
                State::Open(id, _) => Some(id.clone()),
                _ => None,
            });
        self.follow_moves(session);
        let (start, count) = if let Some(path) = path {
            let Some(i) = self.files.iter().position(|file| match &target {
                Some(id) => matches!(&file.state, State::Open(open, _) if open == id),
                None => file.relative == path,
            }) else {
                return;
            };
            (i, 1)
        } else {
            let len = self.files.len();
            (if forward { 0 } else { len.saturating_sub(1) }, len)
        };
        self.navigate(session, reviews, start, count, forward);
    }

    pub(super) fn step(&mut self, session: &mut Session, reviews: &mut Reviews, forward: bool) {
        self.cancel_navigation();
        let ed = session.active();
        let Some(i) = self.files.iter().position(|file| {
            if self.remote.is_some() {
                matches!(&file.state, State::Open(id, _) if id == ed.buffer.document_id())
            } else {
                file.path == ed.path
            }
        }) else {
            return;
        };
        let review = reviews.get_mut(ed.buffer.document_id()).unwrap();
        if !review.busy() {
            self.files[i].state = State::Done;
        } else if matches!(self.files[i].state, State::Stale)
            || self.remote.as_ref().is_some_and(|r| !r.matches(&self.files[i], ed))
        {
            self.files[i].state = State::Stale;
            reviews.remove(ed.buffer.document_id());
            ed.msg = "File changed. Project review skipped.".into();
        } else if review.step_within(forward, false, |range| ed.set_external_selection(range)) {
            return;
        }
        let len = self.files.len();
        let start = if forward { i + 1 } else { i + len - 1 };
        self.navigate(session, reviews, start, len, forward);
    }
}

impl Workspace {
    pub(super) fn cancel_review(&mut self) {
        let editor = self.session.get_mut().active();
        let reviews = self.reviews.get_mut();
        let Some(mut review) = reviews.remove(editor.buffer.document_id()) else {
            #[cfg(feature = "textlint")]
            if self.lint_run.take().is_some() {
                editor.msg = "Project check cancelled".into();
                return;
            }
            if let Some(project) = self.project_lint.take_if(|p| p.remote.is_some()) {
                project.cancel(reviews);
                editor.msg = "Project review cancelled".into();
                return;
            }
            editor.msg = "No review for this document".into();
            return;
        };
        cancel_form(&mut review);
        let project = match review.context {
            Some(message)
                if self.project_reviews.get(&message).is_some_and(|p| p.owns(&review)) =>
            {
                self.project_reviews.remove(&message)
            }
            None => self.project_lint.take_if(|p| p.owns(&review)),
            _ => None,
        };
        if let Some(project) = project {
            project.cancel(reviews);
            editor.msg = "Project review cancelled".into();
        } else {
            editor.msg = "Review cancelled".into();
        }
    }

    #[cfg(feature = "textlint")]
    pub(super) fn start_project_lint(&mut self) {
        use untitled_app::editor::{is_markdown, session::WorkspaceId};

        let session = self.session.get_mut();
        let workspace = session.workspace_id().clone();
        let (root, remote) = match &workspace {
            WorkspaceId::Project(root) => (root.clone(), None),
            WorkspaceId::Remote { .. } => {
                let Some(reader) = session.remote_manuscripts(&self.network) else {
                    session.active().msg = "Project offline; cannot check owner files".into();
                    return;
                };
                (PathBuf::new(), Some(remote::Scan::new(reader, session)))
            }
            _ => {
                session.active().msg = "Open a project folder before running :lint-project".into();
                return;
            }
        };
        let open = session
            .tabs
            .iter()
            .filter(|ed| is_markdown(&ed.path))
            .map(|ed| (ed.path.clone(), ed.buffer.snapshot()))
            .collect();
        let origin = session.active().persistent_document_id().map(str::to_owned);
        let selection = session.active().external_selection();
        session.active().msg = "Checking project Markdown…".into();
        let run = Arc::downgrade(self.lint_run.insert(Arc::new(())));
        let handle = self.handle.clone();
        spawn(move || {
            let result = if let Some(scan) = remote {
                scan.run(&run)
            } else {
                let files = project_markdown(root.clone(), open);
                Ok((lint_project(files, &run), None))
            };
            handle.update(move |s, tx| {
                let session = s.session.get_mut();
                if run.strong_count() == 0 || session.workspace_id() != &workspace {
                    return;
                }
                s.lint_run = None;
                let mut project = ProjectReview::new(root);
                let ((mut results, mut skipped), remote) = match result {
                    Ok(result) => result,
                    Err(err) => {
                        session.active().msg = format!("Cannot check owner files: {err}");
                        s.changed(tx);
                        return;
                    }
                };
                if let Some((reader, bases)) = remote {
                    if session.remote_manuscripts(&s.network).as_ref() != Some(&reader) {
                        session.active().msg = "Project disconnected; check cancelled".into();
                        s.changed(tx);
                        return;
                    }
                    project.remote = Some(remote::RemoteLint::new(reader, bases, s.handle.clone()));
                }
                let reviews = s.reviews.get_mut();
                if let Some(previous) = s.project_lint.take() {
                    previous.cancel(reviews);
                }
                let reserved: HashSet<_> = s
                    .project_reviews
                    .values()
                    .flat_map(ProjectReview::queued_paths)
                    .collect();
                let total = results.len();
                results.retain(|file| !reserved.contains(file.path.as_path()));
                skipped += total - results.len();
                project.append(None, results, 0);
                for ed in &mut session.tabs {
                    project.attach_lint(ed, reviews);
                }
                let mut count = 0;
                for file in &project.files {
                    match file.pending(reviews) {
                        Some(n) => count += n,
                        None => skipped += 1,
                    }
                }
                let ed = session.active();
                if ed.persistent_document_id() == origin.as_deref()
                    && ed.external_selection() == selection
                    && ed.mode() == Mode::Normal
                    && s.preedit.is_empty()
                    && !ed.has_japanese_preedit()
                    && let Some(review) = reviews.get_mut(ed.buffer.document_id())
                    && project.owns(review)
                {
                    review.step(true, |range| ed.set_external_selection(range));
                }
                ed.msg = if count == 0 {
                    "No project lint findings".into()
                } else {
                    format!("Project lint: {count} · Alt+n/p to navigate")
                };
                if skipped > 0 {
                    let _ = write!(ed.msg, " · {skipped} skipped");
                }
                s.project_lint = (count > 0).then_some(project);
                s.changed(tx);
            });
        });
    }

    pub fn visit_project_review(&mut self, message: Message, path: Option<&str>, forward: bool) {
        let Some(project) = self.project_reviews.get_mut(&message) else { return };
        project.visit(self.session.get_mut(), self.reviews.get_mut(), path, forward);
        if self.terminal.get_mut().visible() {
            self.toggle_terminal();
        }
    }

    pub fn return_from_review(&mut self, message: Message) {
        let Some(project) = self.project_reviews.get_mut(&message) else { return };
        let Some((id, at)) = &project.origin else { return };
        let session = self.session.get_mut();
        if session.project_root() != Some(&project.root) {
            return;
        }
        let Some(index) = session.tabs.iter().position(|ed| ed.buffer.document_id() == id) else {
            session.active().msg = "Original tab is no longer open".into();
            return;
        };
        if session.panes.active() != index && !save_before_leaving(session.active(), &project.root)
        {
            return;
        }
        session.panes.select(index);
        let ed = session.active();
        let at = ed.buffer.text().floor_char_boundary(*at);
        ed.set_external_selection(at..at);
        project.origin = None;
    }
}

#[cfg(test)]
mod tests {
    #[cfg(all(test, unix))]
    use std::os::unix::fs::symlink;
    #[cfg(all(feature = "textlint", test))]
    use std::thread::sleep;
    #[cfg(all(feature = "textlint", test))]
    use std::time;

    #[cfg(all(feature = "textlint", test))]
    use crossterm::event;
    use rune::Env;
    #[cfg(test)]
    use untitled_app::editor::named;
    use untitled_app::{editor::named::GuiCommand, test_support::temp_project};
    #[cfg(test)]
    use untitled_assistant::ed::decide_review;
    use untitled_review::ChangeSet;
    #[cfg(test)]
    use untitled_workspace::ReviewBatch;

    use super::*;
    #[cfg(test)]
    use crate::app;
    #[cfg(all(feature = "textlint", test))]
    use crate::tests::editor;

    #[test]
    #[cfg(feature = "textlint")]
    fn remote_project_lint_uses_live_manuscripts_skips_stale_and_never_saves() {
        use untitled_network::Network;

        let dir = temp_project().unwrap();
        let root = dir.path().join("Book");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.md"), "# Draft\n").unwrap();
        fs::write(root.join("b.md"), "三回試します。\n").unwrap();
        fs::write(root.join("c.md"), "").unwrap();
        fs::write(root.join("d.txt"), "三回試します。\n").unwrap();
        let db = dir.path().join("client.sqlite");
        let mut client = Session::open_locked(&db, vec![], |_| {}).unwrap();
        let mut owner =
            Session::open_locked(&dir.path().join("owner.sqlite"), vec![root.clone()], |_| {})
                .unwrap();
        owner.add(Some(root.join("c.md"))).unwrap();
        owner.active().replace(0, 0, "四回試します。\n");
        let (mut net, mut peer) = Network::pair();
        client.enable_test_peer();
        owner.enable_test_peer();
        let deadline = time::Instant::now() + time::Duration::from_secs(20);
        let mut wait = |client: &mut Session, ready: fn(&mut Session) -> bool| {
            while !ready(client) {
                assert!(time::Instant::now() < deadline, "{}", client.active().msg);
                owner.poll_network(&mut peer);
                client.poll_network(&mut net);
                sleep(time::Duration::from_millis(2));
            }
        };
        wait(&mut client, |s| s.workspace_choices().len() > 1);
        client.select_workspace(1).unwrap();
        wait(&mut client, |s| s.active().select_picker_row(0));
        client.workspace_key(event::KeyCode::Enter, event::KeyModifiers::NONE);
        wait(&mut client, |s| s.active().buffer.text() == "# Draft\n");
        let mut rt = app(client, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
        rt.state.network = net;
        rt.frame(0.);
        let ed = rt.state.session.get_mut().active();
        ed.replace(0, 0, "三回試します。\n\n");
        ed.set_mode(Mode::Normal);
        let id = ed.buffer.document_id().clone();
        rt.state.review_command(GuiCommand::LintProject);
        rt.state.review_command(GuiCommand::StopLint);
        rt.state.review_command(GuiCommand::LintProject);
        while rt.state.lint_run.is_some() {
            assert!(time::Instant::now() < deadline);
            owner.poll_network(&mut peer);
            rt.drain_headless_handle_updates();
            sleep(time::Duration::from_millis(2));
        }
        let s = &mut rt.state;
        assert_eq!(s.session.get_mut().tabs.len(), 1);
        assert_eq!(
            s.project_lint.as_ref().unwrap().queued_paths().collect::<Vec<_>>(),
            [Path::new("b.md"), Path::new("c.md")]
        );
        assert!(s.reviews.get_mut()[&id].batch.is_some());
        fs::write(root.join("b.md"), "updated\n").unwrap();
        s.review_command(GuiCommand::NextReview);
        while rt.state.session.get_mut().tabs.len() == 1 {
            assert!(time::Instant::now() < deadline, "{}", rt.state.session.get_mut().active().msg);
            owner.poll_network(&mut peer);
            rt.drain_headless_handle_updates();
            sleep(time::Duration::from_millis(2));
        }
        let s = &mut rt.state;
        assert_eq!(s.session.get_mut().active().buffer.text(), "四回試します。\n");
        s.review_command(GuiCommand::PreviousReview);
        assert!(s.session.get_mut().active().buffer.document_id() == &id);
        s.decide_review(true);
        assert!(s.session.get_mut().tabs[0].buffer.text().contains('3'));
        assert_eq!(s.session.get_mut().active().buffer.text(), "四回試します。\n");
        s.review_command(GuiCommand::CancelReview);
        assert!(s.project_lint.is_none());
        assert_eq!(fs::read_to_string(root.join("a.md")).unwrap(), "# Draft\n");
        assert_eq!(fs::read_to_string(root.join("b.md")).unwrap(), "updated\n");
        assert_eq!(fs::read_to_string(root.join("c.md")).unwrap(), "");
    }

    fn proposal(root: &Path, name: &str, at: usize) -> ProjectEdits {
        ProjectEdits {
            path: root.join(name),
            text: Arc::new("abcdefgh\n".into()),
            changes: vec![ChangeSet {
                reason: name.into(),
                edits: vec![(at..at + 1, "X".into())],
            }],
        }
    }

    #[test]
    #[cfg(feature = "textlint")]
    fn project_lint_tracks_unsaved_text_and_visits_only_pending_files() {
        use std::time::Instant;

        let dir = temp_project().unwrap();
        let root = dir.path().join("Book");
        fs::create_dir(&root).unwrap();
        let db = dir.path().join("session.sqlite");
        let draft = root.join("a.md");
        let stale = root.join("b.md");
        let chapter = root.join("notes/c.MARKDOWN");
        fs::create_dir(root.join("notes")).unwrap();
        fs::write(&draft, "# Draft\n").unwrap();
        fs::write(root.join(".gitignore"), "ignored.md\n").unwrap();
        for path in [&chapter, &stale, &root.join("ignored.md"), &root.join("other.txt")] {
            fs::write(path, "次に四回試します。\n").unwrap();
        }
        let mut session = Session::open_locked(&db, vec![root], |_| {}).unwrap();
        session.add(Some(draft.clone())).unwrap();
        let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
        rt.frame(0.);
        let ed = rt.state.session.get_mut().active();
        let end = ed.buffer.text().len();
        ed.replace(end, end, "\n三回試します。\n");
        ed.set_mode(Mode::Normal);
        rt.state.review_command(GuiCommand::LintProject);
        let deadline = Instant::now() + time::Duration::from_secs(10);
        while rt.state.lint_run.is_some() {
            assert!(Instant::now() < deadline);
            sleep(time::Duration::from_millis(10));
            rt.drain_headless_handle_updates();
            rt.frame(0.02);
        }
        let s = &mut rt.state;
        let project = s.project_lint.as_ref().unwrap();
        assert_eq!(project.queued_paths().collect::<Vec<_>>(), [&stale, &chapter]);
        assert_eq!(s.session.get_mut().tabs.len(), 1);
        assert_eq!(fs::read_to_string(&draft).unwrap(), "# Draft\n");
        fs::write(&stale, "changed").unwrap();
        s.review_command(GuiCommand::NextReview);
        assert_eq!(s.session.get_mut().active().path, chapter);
        assert_eq!(s.session.get_mut().tabs.len(), 2);
        s.review_command(GuiCommand::PreviousReview);
        assert_eq!(s.session.get_mut().active().path, draft);
        s.decide_review(true);
        assert_eq!(s.session.get_mut().active().path, chapter);
        assert!(fs::read_to_string(&draft).unwrap().contains('3'));
        s.decide_review(false);
        assert!(!s.project_lint.as_ref().unwrap().pending(s.reviews.get_mut()));
        assert_eq!(fs::read_to_string(&chapter).unwrap(), "次に四回試します。\n");
        assert_eq!(fs::read_to_string(&stale).unwrap(), "changed");
    }

    #[test]
    #[cfg(feature = "textlint")]
    fn stop_lint_invalidates_the_buffer_worker_and_allows_a_fresh_run() {
        use std::time::Instant;

        let mut rt = editor("三回試します。\n");
        let s = &mut rt.state;
        let id = s.session.get_mut().active().buffer.document_id().clone();
        s.review_command(GuiCommand::Lint);
        let first = s.reviews.get_mut()[&id].token();
        s.review_command(GuiCommand::StopLint);
        assert!(first.upgrade().is_none());
        s.review_command(GuiCommand::Lint);
        let deadline = Instant::now() + time::Duration::from_secs(10);
        while rt.state.reviews.get_mut()[&id].pending_count() == 0 {
            assert!(Instant::now() < deadline);
            sleep(time::Duration::from_millis(10));
            rt.drain_headless_handle_updates();
        }
        rt.frame(0.2);
        assert!(rt.find("floating-review").is_some());
        rt.update(|s, tx| {
            s.review_command(GuiCommand::StopLint);
            s.changed(tx);
        });
        rt.frame(0.2);
        assert!(rt.find("floating-review").is_none());
        assert!(rt.state.reviews.get_mut().is_empty());
    }

    #[test]
    #[cfg(feature = "textlint")]
    fn stop_lint_clears_open_and_queued_findings_but_keeps_ed_and_accepted_text() {
        use rune::{Key, KeyEvent, Mods};

        let dir = temp_project().unwrap();
        let root = dir.path();
        let db = root.join("session.sqlite");
        for name in ["a.md", "b.md", "c.md", "d.md"] {
            fs::write(root.join(name), "abcdefgh\n").unwrap();
        }
        let mut session = Session::open_locked(&db, vec![root.into()], |_| {}).unwrap();
        session.add(Some(root.join("a.md"))).unwrap();
        let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
        rt.frame(0.);
        let s = &mut rt.state;
        let message = (12, 3);
        let mut ed_project = ProjectReview::new(root.into());
        ed_project.append(
            Some(message),
            vec![proposal(root, "a.md", 1), proposal(root, "b.md", 2)],
            0,
        );
        s.project_reviews.insert(message, ed_project);
        s.visit_project_review(message, None, true);
        s.review_command(GuiCommand::Lint);

        s.session.get_mut().add(Some(root.join("c.md"))).unwrap();
        let mut lint = ProjectReview::new(root.into());
        lint.append(
            None,
            vec![proposal(root, "c.md", 0), proposal(root, "c.md", 5), proposal(root, "d.md", 0)],
            0,
        );
        let ed = s.session.get_mut().active();
        lint.attach_lint(ed, s.reviews.get_mut());
        let id = ed.buffer.document_id().clone();
        s.project_lint = Some(lint);
        s.review_command(GuiCommand::NextReview);
        s.decide_review(true);
        assert_eq!(s.reviews.get_mut()[&id].pending_count(), 1);
        assert_eq!(s.project_lint.as_ref().unwrap().queued_paths().count(), 1);
        s.review_command(GuiCommand::LintProject);
        let run = Arc::downgrade(s.lint_run.as_ref().unwrap());
        for key in [Key::Text(":stop-lint".into()), Key::Enter] {
            rt.key(KeyEvent { key, mods: Mods::NONE });
        }
        rt.frame(0.2);
        let s = &mut rt.state;
        assert!(run.upgrade().is_none());
        assert!(s.project_lint.is_none());
        assert!(!s.reviews.get_mut().contains_key(&id));
        assert_eq!(s.session.get_mut().active().buffer.text(), "Xbcdefgh\n");
        assert_eq!(fs::read_to_string(root.join("c.md")).unwrap(), "abcdefgh\n");
        assert_eq!(
            s.project_reviews[&message].progress(s.reviews.get_mut()),
            [("a.md".into(), 1, false), ("b.md".into(), 1, false)]
        );
    }

    #[test]
    fn cancel_review_keeps_applied_edits_and_only_drops_the_current_batch() {
        use rune::{Key, KeyEvent, Mods};

        for message in [Some((12, 3)), None] {
            let dir = temp_project().unwrap();
            let root = dir.path();
            let db = root.join("session.sqlite");
            for name in ["a.md", "b.md", "c.md"] {
                fs::write(root.join(name), "abcdefgh\n").unwrap();
            }
            let mut session = Session::open_locked(&db, vec![root.into()], |_| {}).unwrap();
            session.add(Some(root.join("c.md"))).unwrap();
            let other = session.active().buffer.document_id().clone();
            let unrelated = Review::start(&mut session.active().buffer);
            session.add(Some(root.join("a.md"))).unwrap();
            let id = session.active().buffer.document_id().clone();
            let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
            rt.frame(0.);
            let s = &mut rt.state;
            s.reviews.get_mut().insert(other.clone(), unrelated);
            let mut project = ProjectReview::new(root.into());
            project.append(
                message,
                vec![
                    proposal(root, "a.md", 0),
                    proposal(root, "a.md", 5),
                    proposal(root, "b.md", 0),
                ],
                0,
            );
            project.visit(s.session.get_mut(), s.reviews.get_mut(), None, true);
            if let Some(key) = message {
                s.project_reviews.insert(key, project);
            } else {
                s.project_lint = Some(project);
            }
            // A mismatched form cannot authorize an edit, even on the original tab.
            let review = s.reviews.get_mut().get_mut(&id).unwrap();
            assert!(review.batch.is_some());
            review.batch.as_mut().unwrap().batch =
                ReviewBatch::open([(99, true)].into_iter()).unwrap();
            s.decide_review(true);
            assert_eq!(s.session.get_mut().active().buffer.text(), "abcdefgh\n");
            assert_eq!(s.reviews.get_mut()[&id].pending_count(), 2);
            s.decide_review(true);
            s.review_command(GuiCommand::ToggleReview);
            assert!(s.reviews.get_mut()[&id].batch.is_some());
            assert_eq!(s.reviews.get_mut()[&id].pending_count(), 1);
            for key in [Key::Text(":cancel-review".into()), Key::Enter] {
                rt.key(KeyEvent { key, mods: Mods::NONE });
            }
            rt.frame(0.2);
            let s = &mut rt.state;
            assert!(s.project_reviews.is_empty() && s.project_lint.is_none());
            assert!(!s.reviews.get_mut().contains_key(&id));
            assert!(s.reviews.get_mut()[&other].busy());
            assert_eq!(s.session.get_mut().active().buffer.text(), "Xbcdefgh\n");
            assert_eq!(fs::read_to_string(root.join("a.md")).unwrap(), "abcdefgh\n");
        }
    }

    #[test]
    fn project_steps_wrap_in_path_order_and_decisions_keep_tool_order() {
        let dir = temp_project().unwrap();
        let root = dir.path();
        let db = root.join("session.sqlite");
        for name in ["origin.txt", "a.txt", "b.txt", "c.txt"] {
            fs::write(root.join(name), "abcdefgh\n").unwrap();
        }
        let mut session = Session::open_locked(&db, vec![root.into()], |_| {}).unwrap();
        session.add(Some(root.join("origin.txt"))).unwrap();
        session.active().set_external_selection(4..4);
        let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
        let s = &mut rt.state;
        let message = (12, 3);
        let mut project = ProjectReview::new(root.into());
        project.append(
            Some(message),
            vec![proposal(root, "c.txt", 2), proposal(root, "a.txt", 6)],
            0,
        );
        project.append(
            Some(message),
            vec![proposal(root, "a.txt", 1), proposal(root, "b.txt", 4)],
            2,
        );
        s.project_reviews.insert(message, project);
        fs::write(root.join("b.txt"), "changed").unwrap();
        s.visit_project_review(message, None, true);
        assert_eq!(s.session.get_mut().tabs.len(), 2);
        let position = |s: &mut Workspace| {
            let ed = s.session.get_mut().active();
            (ed.title(), ed.buffer.head())
        };
        assert_eq!(position(s), ("a.txt".into(), 1));
        s.review_command(GuiCommand::PreviousReview);
        assert_eq!(position(s), ("c.txt".into(), 2));
        s.review_command(GuiCommand::NextReview);
        assert_eq!(position(s), ("a.txt".into(), 1));
        let ed = s.session.get_mut().active();
        let review = s.reviews.get_mut().get_mut(ed.buffer.document_id()).unwrap();
        let decision = decide_review(review, ed, false).unwrap();
        assert_eq!((review.context, decision.item), (Some((12, 3)), 2));
        s.review_command(GuiCommand::NextReview);
        assert_eq!(position(s), ("a.txt".into(), 6));
        s.decide_review(true);
        assert_eq!(position(s), ("c.txt".into(), 2));
        assert_eq!(s.session.get_mut().tabs.len(), 3);
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "abcdefXh\n");
        assert_eq!(
            s.project_reviews[&message].progress(s.reviews.get_mut()),
            [("a.txt".into(), 0, false), ("b.txt".into(), 0, true), ("c.txt".into(), 1, false),]
        );
        s.decide_review(false);
        assert_eq!(position(s), ("c.txt".into(), 2));
        s.return_from_review(message);
        assert_eq!(position(s), ("origin.txt".into(), 4));
    }

    #[test]
    fn review_follows_a_renamed_document_across_tabs() {
        let dir = temp_project().unwrap();
        let root = dir.path();
        let db = root.join("session.sqlite");
        for name in ["a.md", "b.md"] {
            fs::write(root.join(name), "abcdefgh\n").unwrap();
        }
        let session = Session::open_locked(&db, vec![root.into()], |_| {}).unwrap();
        let mut project = ProjectReview::new(root.into());
        project.append(None, vec![proposal(root, "a.md", 1), proposal(root, "b.md", 2)], 0);
        let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
        let s = &mut rt.state;
        s.project_lint = Some(project);
        s.review_command(GuiCommand::NextReview);
        s.session.get_mut().builtin(named::Builtin::RenameFile, "z.md");
        assert_eq!(s.session.get_mut().active().path, root.join("z.md"));
        fs::write(root.join("a.md"), "unrelated\n").unwrap();
        s.review_command(GuiCommand::NextReview);
        assert_eq!(s.session.get_mut().active().path, root.join("b.md"));
        s.decide_review(false);
        assert_eq!(s.session.get_mut().active().path, root.join("z.md"));
        s.session.get_mut().builtin(named::Builtin::RenameFile, "c.md");
        s.decide_review(true);
        assert_eq!(s.session.get_mut().active().buffer.text(), "aXcdefgh\n");
        assert_eq!(fs::read_to_string(root.join("a.md")).unwrap(), "unrelated\n");
        assert!(!s.project_lint.as_ref().unwrap().pending(s.reviews.get_mut()));
    }

    #[test]
    fn save_conflict_stops_navigation_and_return() {
        let dir = temp_project().unwrap();
        let root = dir.path();
        let db = root.join("session.sqlite");
        for name in ["a.txt", "b.txt"] {
            fs::write(root.join(name), "abcdefgh\n").unwrap();
        }
        let mut session = Session::open_locked(&db, vec![root.into()], |_| {}).unwrap();
        session.add(Some(root.join("a.txt"))).unwrap();
        let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
        let s = &mut rt.state;
        let message = (5, 1);
        let mut project = ProjectReview::new(root.into());
        project.append(
            Some(message),
            vec![proposal(root, "a.txt", 1), proposal(root, "b.txt", 2)],
            0,
        );
        s.project_reviews.insert(message, project);
        s.visit_project_review(message, Some("b.txt"), true);
        s.session.get_mut().active().replace(0, 0, "draft");
        fs::write(root.join("b.txt"), "external").unwrap();
        s.review_command(GuiCommand::NextReview);
        assert_eq!(s.session.get_mut().active().title(), "b.txt");
        s.return_from_review(message);
        assert_eq!(s.session.get_mut().active().buffer.text(), "draftabcdefgh\n");
        assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "external");
    }

    #[cfg(unix)]
    #[test]
    fn start_skips_busy_tabs_and_files_replaced_with_symlinks() {
        let dir = temp_project().unwrap();
        let root = dir.path();
        let db = root.join("session.sqlite");
        fs::write(root.join("a.txt"), "abcdefgh\n").unwrap();
        fs::write(root.join("c.txt"), "abcdefgh\n").unwrap();
        let mut session = Session::open_locked(&db, vec![root.into()], |_| {}).unwrap();
        session.add(Some(root.join("a.txt"))).unwrap();
        let ed = session.active();
        let id = ed.buffer.document_id().clone();
        let lint = Review::start(&mut ed.buffer);
        let token = lint.token();
        let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
        let s = &mut rt.state;
        s.reviews.get_mut().insert(id.clone(), lint);
        let mut project = ProjectReview::new(root.into());
        project.append(
            Some((1, 1)),
            vec![
                proposal(root, "a.txt", 1),
                proposal(root, "b.txt", 2),
                proposal(root, "c.txt", 3),
            ],
            0,
        );
        s.project_reviews.insert((1, 1), project);
        symlink(root.join("c.txt"), root.join("b.txt")).unwrap();
        s.visit_project_review((1, 1), None, true);
        assert_eq!(s.session.get_mut().active().title(), "c.txt");
        assert!(token.ptr_eq(&s.reviews.get_mut()[&id].token()));
        assert_eq!(
            s.project_reviews[&(1, 1)].progress(s.reviews.get_mut()),
            [("a.txt".into(), 0, true), ("b.txt".into(), 0, true), ("c.txt".into(), 1, false),]
        );
    }
}
