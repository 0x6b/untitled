#[cfg(feature = "textlint")]
use std::io::Result;
use std::thread::spawn;

use rune::AppHandle;
use tokio::runtime::Builder;
use untitled_core::editor::{TextVersion, remote::manuscripts::Manuscripts};
#[cfg(feature = "textlint")]
use untitled_review::Finding;

use super::{super::cancel_form, *};

type Bases = HashMap<String, String>;

#[cfg(feature = "textlint")]
pub(super) struct Scan {
    reader: Manuscripts,
    open: HashMap<String, (String, Arc<String>)>,
}

#[cfg(feature = "textlint")]
type Results = (Vec<ProjectEdits<Finding>>, usize);

#[cfg(feature = "textlint")]
impl Scan {
    pub(super) fn new(reader: Manuscripts, session: &Session) -> Self {
        let open = session
            .tabs
            .iter()
            .filter_map(|ed| {
                let (name, base) = reader.binding(ed)?;
                Some((name.into(), (base.into(), ed.buffer.snapshot())))
            })
            .collect();
        Self { reader, open }
    }

    pub(super) fn run(mut self, run: &Weak<()>) -> Result<(Results, Option<(Manuscripts, Bases)>)> {
        let runtime = Builder::new_current_thread().build()?;
        let mut bases = Bases::new();
        let names = runtime.block_on(self.reader.files())?;
        let files = names.into_iter().take_while(|_| run.strong_count() != 0).map(|name| {
            let text = runtime.block_on(self.reader.read_text(&name)).ok().and_then(|doc| {
                let base = bases.entry(name.clone()).or_insert(doc.base);
                match self.open.remove(&name) {
                    Some((opened, text)) => {
                        (opened == *base && text.len() <= 2 * 1024 * 1024 && !text.contains('\0'))
                            .then_some(text)
                    }
                    None => Some(Arc::new(doc.text)),
                }
            });
            (PathBuf::from(name), text)
        });
        Ok((lint_project(files, run), Some((self.reader, bases))))
    }
}

pub(super) struct RemoteLint {
    pub(super) reader: Manuscripts,
    bases: Bases,
    handle: AppHandle<Workspace>,
    pub(super) visit: Option<(Arc<()>, DocumentId, TextVersion)>,
}

impl RemoteLint {
    #[cfg(feature = "textlint")]
    pub(super) fn new(reader: Manuscripts, bases: Bases, handle: AppHandle<Workspace>) -> Self {
        Self { reader, bases, handle, visit: None }
    }

    pub(super) fn matches(&self, file: &File, ed: &Editor) -> bool {
        self.reader.binding(ed).is_some_and(|(path, base)| {
            path == file.relative && self.bases.get(path).is_some_and(|b| b == base)
        })
    }

    pub(super) fn navigate(
        &mut self,
        files: &mut [File],
        session: &mut Session,
        reviews: &mut Reviews,
        start: usize,
        count: usize,
        forward: bool,
    ) {
        self.visit = None;
        if !self.reader.active(session) {
            return;
        }
        let len = files.len();
        for n in 0..count {
            let i = if forward { (start + n) % len } else { (start + len - n) % len };
            let file = &mut files[i];
            if file.pending(reviews).unwrap_or_default() == 0 {
                continue;
            }
            if let Some(index) = session
                .tabs
                .iter()
                .position(|e| self.reader.binding(e).is_some_and(|(path, _)| path == file.relative))
            {
                let ed = &mut session.tabs[index];
                if self.matches(file, ed) && file.matches(ed, reviews) {
                    session.panes.select(index);
                    file.attach(ed, reviews);
                    ed.set_mode(Mode::Normal);
                    if reviews.get_mut(ed.buffer.document_id()).unwrap().step_within(
                        forward,
                        true,
                        |range| ed.set_external_selection(range),
                    ) {
                        return;
                    }
                }
            } else if let State::Queued(text, _) = &file.state {
                // Fetch the current history only when visiting a closed manuscript. Never
                // install a stale snapshot or overwrite a tab opened during the request.
                let ed = session.active();
                let token = Arc::new(());
                let run = Arc::downgrade(&token);
                self.visit = Some((
                    token,
                    ed.buffer.document_id().clone(),
                    ed.buffer.text_version().clone(),
                ));
                let selection = ed.external_selection();
                let mode = ed.mode();
                let path = file.relative.clone();
                let snapshot = text.clone();
                let reader = self.reader.clone();
                let handle = self.handle.clone();
                ed.msg = format!("Checking {path} with owner…");
                spawn(move || {
                    let result = Builder::new_current_thread()
                        .build()
                        .and_then(|rt| rt.block_on(reader.read(&path)));
                    handle.update(move |s, tx| {
                        if run.strong_count() == 0 || s.composing() {
                            return;
                        }
                        let Some(project) = &mut s.project_lint else {
                            return;
                        };
                        let Some(remote) = &mut project.remote else {
                            return;
                        };
                        let Some((token, source, version)) = &remote.visit else {
                            return;
                        };
                        let session = s.session.get_mut();
                        if !run.ptr_eq(&Arc::downgrade(token))
                            || session.remote_manuscripts(&s.network).as_ref() != Some(&reader)
                        {
                            return;
                        }
                        let ed = session.active();
                        if ed.buffer.document_id() != source
                            || ed.buffer.text_version() != version
                            || ed.external_selection() != selection
                            || ed.mode() != mode
                            || ed.has_japanese_preedit()
                        {
                            return;
                        }
                        if !matches!(project.files[i].state, State::Queued(..)) {
                            return;
                        }
                        if !result.is_ok_and(|doc| {
                            doc.text() == snapshot.as_str()
                                && remote.bases.get(&path).is_some_and(|base| base == doc.base())
                                && doc.open(session).is_ok()
                        }) {
                            project.files[i].state = State::Stale;
                            session.active().msg =
                                format!("Skipped stale or unavailable review: {path}");
                        }
                        project.navigate(session, s.reviews.get_mut(), i, count - n, forward);
                        s.changed(tx);
                    });
                });
                return;
            }
            if let State::Open(id, _) = &file.state
                && let Some(mut review) = reviews.remove(id)
            {
                cancel_form(&mut review);
            }
            file.state = State::Stale;
            session.active().msg = format!("Skipped stale review: {}", file.relative);
        }
    }
}
