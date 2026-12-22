use std::{
    collections::HashMap,
    fs,
    mem::take,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

use untitled_assistant::{
    ed::{ProjectEdits, valid_project_file},
    review::{Proposal, Review},
};
use untitled_core::editor::{DocumentId, Editor, Mode, session::Session};

use crate::{Workspace, failure, sync};

type Message = (i64, usize);
type Reviews = HashMap<DocumentId, Review>;

pub struct ProjectReview {
    root: PathBuf,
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
            State::Open(id, token) => {
                reviews.get(id).filter(|r| token.ptr_eq(&r.token())).map(Review::pending_count)
            }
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
        let review =
            Review::indexed_proposal(&mut ed.buffer, take(&mut pending.changes), pending.message);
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
        reviews.get_mut(ed.buffer.document_id()).unwrap().step_within(ed, forward, true)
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
    pub(super) fn for_review<'a>(
        review: &Review,
        projects: &'a mut HashMap<Message, Self>,
        lint: &'a mut Option<Self>,
    ) -> Option<&'a mut Self> {
        if let Some(message) = review.message() {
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

    pub(crate) fn attach_lint(&mut self, ed: &mut Editor, reviews: &mut Reviews) {
        let Ok(i) = self.files.binary_search_by(|f| f.path.cmp(&ed.path)) else { return };
        let file = &mut self.files[i];
        if matches!(file.state, State::Queued(..)) {
            if file.matches(ed, reviews) && disk_matches(ed) {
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
        Some(ed.path.strip_prefix(&self.root).map_or_else(
            |_| ed.title(),
            |path| path.display().to_string(),
        ))
    }

    pub fn pending(&self, reviews: &Reviews) -> bool {
        self.files.iter().any(|file| file.pending(reviews).is_some_and(|n| n > 0))
    }

    pub fn new(root: PathBuf) -> Self {
        Self { root, files: Vec::new(), origin: None }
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

    pub(super) fn check_active(&mut self, ed: &mut Editor, review: &Review) -> bool {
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
        let (start, count) = if let Some(path) = path {
            let Some(i) = self.files.iter().position(|file| file.relative == path) else {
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
        let ed = session.active();
        let Some(i) = self.files.iter().position(|file| file.path == ed.path) else { return };
        let review = reviews.get_mut(ed.buffer.document_id()).unwrap();
        if !review.busy() {
            self.files[i].state = State::Done;
        } else if matches!(self.files[i].state, State::Stale) {
            reviews.remove(ed.buffer.document_id());
            ed.msg = "File changed. Project review skipped.".into();
        } else if review.step_within(ed, forward, false) {
            return;
        }
        let len = self.files.len();
        let start = if forward { i + 1 } else { i + len - 1 };
        self.navigate(session, reviews, start, len, forward);
    }
}

impl Workspace {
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
    use rune::Env;
    use untitled_assistant::review::ChangeSet;
    use untitled_core::{editor::named::GuiCommand, test_support::temp_project};

    use super::*;

    fn proposal(root: &Path, name: &str, at: usize) -> ProjectEdits {
        ProjectEdits {
            path: root.join(name),
            text: Arc::new("abcdefgh\n".into()),
            changes: vec![ChangeSet { reason: name.into(), edits: vec![(at..at + 1, "X".into())] }],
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
        let mut rt =
            crate::app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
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
        let decision = review.decide(ed, false).unwrap();
        assert_eq!((decision.thread, decision.position, decision.item), (12, 3, 2));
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
    fn save_conflict_stops_navigation_and_return() {
        let dir = temp_project().unwrap();
        let root = dir.path();
        let db = root.join("session.sqlite");
        for name in ["a.txt", "b.txt"] {
            fs::write(root.join(name), "abcdefgh\n").unwrap();
        }
        let mut session = Session::open_locked(&db, vec![root.into()], |_| {}).unwrap();
        session.add(Some(root.join("a.txt"))).unwrap();
        let mut rt =
            crate::app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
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
        let lint = Review::start_lint(&mut ed.buffer);
        let token = lint.token();
        let mut rt =
            crate::app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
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
        std::os::unix::fs::symlink(root.join("c.txt"), root.join("b.txt")).unwrap();
        s.visit_project_review((1, 1), None, true);
        assert_eq!(s.session.get_mut().active().title(), "c.txt");
        assert!(token.ptr_eq(&s.reviews.get_mut()[&id].token()));
        assert_eq!(
            s.project_reviews[&(1, 1)].progress(s.reviews.get_mut()),
            [("a.txt".into(), 0, true), ("b.txt".into(), 0, true), ("c.txt".into(), 1, false),]
        );
    }
}
