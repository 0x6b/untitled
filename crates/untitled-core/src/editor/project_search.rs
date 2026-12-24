mod archive_search;

use std::{
    collections::HashMap,
    fmt::Write,
    fs::read_to_string,
    io::{Error, Result},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Receiver, TryRecvError, sync_channel},
    },
    thread::Builder,
    time::{Duration, Instant},
};

use archive_search::{archived, conversations};
use helix_core::Position;
use untitled_search::{Hit, Literal, scan};
use untitled_store::{chat, checkpoint};

use super::{
    PickerStatus,
    archive::{check_editor, read},
    revision_sqlite::decode_editor,
    session::{Session, WorkspaceId},
};
use crate::uri::{RevisionRef, Uri, document_label, quoted};

pub(super) const PAGE: usize = 32;

use std::{
    io::ErrorKind,
    iter::from_fn,
    sync::{Weak, mpsc::RecvTimeoutError},
    thread::scope,
};

use untitled_store::revision_uuid;
use untitled_workspace::{Project, Request, local_read};
pub(super) use untitled_workspace::{RemoteHit, RemotePage};
use uuid::Uuid;

use super::owner::{project_id, valid_path};

#[derive(Default)]
pub(super) struct RemoteSearch {
    pub pending: Option<String>,
    lifetime: Arc<()>,
    more: bool,
}

// Keep the scan cursor and live buffers private to one picker. Each MCP call
// pulls one bounded page; closing the picker releases a blocked scanner.
fn local_scan(
    root: &Path,
    query: &str,
    paths: &HashMap<PathBuf, Arc<String>>,
    stop: &AtomicBool,
    mut send: impl FnMut(Hit) -> bool,
) -> Result<()> {
    let args = untitled_workspace::Search {
        project: Project { project: project_id(root) },
        query: query.into(),
        offset: None,
        picker: None,
        cancel: None,
    };
    scope(|scope| {
        let (tx, rx) = sync_channel(PAGE);
        let mut start = Some(tx);
        loop {
            let (done, rows) = local_read("search", &args, |input| {
                let Request::Search(input) = input else {
                    return Err(ErrorKind::InvalidData.into());
                };
                if let Some(tx) = start.take() {
                    Builder::new().spawn_scoped(scope, move || {
                        let result =
                            scan(root, &input.query, paths, stop, |hit| tx.send(Ok(hit)).is_ok());
                        if let Err(err) = result {
                            let _ = tx.send(Err(err));
                        }
                    })?;
                }
                // Return sparse hits promptly even on a slow filesystem.
                let mut page = Vec::new();
                let mut done = false;
                let first = rx.recv().ok();
                let end = Instant::now() + Duration::from_millis(1);
                let rest = from_fn(|| match rx.recv_timeout(end - Instant::now()) {
                    Ok(hit) => Some(hit),
                    Err(err) => {
                        done = err == RecvTimeoutError::Disconnected;
                        None
                    }
                });
                for hit in first.into_iter().chain(rest).take(PAGE) {
                    let Hit { path, line, column, snippet, highlight } = hit?;
                    page.push((path.as_os_str().to_owned(), line, column, snippet, highlight));
                }
                Ok((done, page))
            })?;
            for (path, line, column, snippet, highlight) in rows {
                let path = PathBuf::from(path).into();
                if !send(Hit { path, line, column, snippet, highlight }) {
                    return Ok(());
                }
            }
            if done || stop.load(Relaxed) {
                return Ok(());
            }
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchFilter {
    All,
    Files,
    Scratch,
    AllScratch,
    History,
    Chat,
}

impl SearchFilter {
    pub(super) fn cycle(self, backwards: bool) -> Self {
        use SearchFilter::*;
        const ORDER: [SearchFilter; 6] = [All, Files, Scratch, AllScratch, History, Chat];
        let index = ORDER.iter().position(|&filter| filter == self).unwrap();
        let step = if backwards { ORDER.len() - 1 } else { 1 };
        ORDER[(index + step) % ORDER.len()]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchSource {
    Tabs,
    Files,
    Scratch,
    History,
    Chat,
}

struct Scope {
    db: PathBuf,
    project: Option<PathBuf>,
    workspace: String,
    open: HashMap<String, Arc<String>>,
    closed: HashMap<String, String>,
    all_scratch: bool,
}

#[derive(Clone)]
pub(super) enum Target {
    File,
    Remote(String, usize),
    Live(Option<String>, usize, Arc<String>),
    Closed(String),
    Revision(String, i64),
    Chat(i64, usize),
}

#[derive(Clone)]
pub(super) struct Entry {
    pub hit: Hit,
    pub target: Target,
}

struct Preview {
    text: String,
    line: usize,
    messages: Vec<chat::Excerpt>,
}

fn stale() -> Error {
    Error::other("Match changed; search again")
}

fn revalidate<'a>(hit: &Hit, literal: &Literal, text: &'a str) -> Result<(&'a str, Position)> {
    let line = text.lines().nth(hit.line).ok_or_else(stale)?;
    let range = literal.find(line).ok_or_else(stale)?;
    let current = Hit::matched(hit.path.clone(), hit.line, line, range);
    if current.snippet != hit.snippet {
        return Err(stale());
    }
    Ok((line, Position::new(hit.line, current.column)))
}

impl Entry {
    pub fn link(&self, session: &mut Session, permanent: bool, quote: bool) -> Result<String> {
        let query = session.active().cmd.clone();
        let db = session
            .sqlite_history
            .as_deref()
            .ok_or_else(|| Error::other("No history"));
        let (base, path, text) = match &self.target {
            Target::Remote(preview, focus) => {
                let path = self.hit.path.as_ref();
                let name = path.to_str().filter(|p| valid_path(p)).ok_or_else(stale)?;
                let WorkspaceId::Remote { project, .. } = session.workspace_id() else {
                    return Err(stale());
                };
                let line = self.hit.line + 1;
                let content = preview.lines().nth(*focus - 1).ok_or_else(stale)?;
                let mut uri =
                    Uri::Project(project.get(..24).ok_or_else(stale)?.into(), path.to_owned());
                if permanent {
                    if let Some(i) =
                        session.tabs.iter().position(|e| e.remote_file_path() == Some(name))
                    {
                        let e = &session.tabs[i];
                        revalidate(&self.hit, &Literal::new(&query)?, e.buffer.text())?;
                        if !quote || e.can_permalink() {
                            uri = session.tab_uri(i, true)?;
                        }
                    } else if !quote {
                        return Err(Error::other(
                            "Open the file and search again to create a permalink",
                        ));
                    }
                }
                let label =
                    document_label(path.file_name().and_then(|s| s.to_str()), "", Some(line));
                let link = Uri::Lines(Box::new(uri), line, line).markdown(&label);
                return Ok(if quote { quoted(&link, content) } else { link });
            }
            Target::Chat(id, pos) => {
                let title = chat::link_title(db?, *id)?;
                let link = Uri::Chat(*id, Some(*pos)).markdown(&format!("Ed › {title}"));
                return Ok(if quote { quoted(&link, &self.hit.snippet) } else { link });
            }
            Target::Live(id, index, snapshot) => {
                let index = match id {
                    Some(id) => session
                        .all_tabs()
                        .position(|ed| ed.persistent_document_id() == Some(id))
                        .ok_or_else(stale)?,
                    None => *index,
                };
                let ed = session.all_tabs().nth(index).ok_or_else(stale)?;
                if ed.buffer.text() != snapshot.as_str() {
                    return Err(stale());
                }
                let path = ed.path.clone();
                let uri = session.tab_uri(index, permanent && (!quote || ed.can_permalink()))?;
                (uri, path, snapshot.clone())
            }
            Target::File => {
                let path = self.hit.path.as_ref();
                if permanent && !quote {
                    return Err(Error::other(
                        "Open the file and search again to create a permalink",
                    ));
                }
                let uri = if quote
                    && let Some(root) = session.project_root()
                    && let Ok(relative) = path.strip_prefix(root)
                {
                    Uri::project(root, relative)
                } else {
                    Uri::File(path.to_owned())
                };
                (uri, path.to_owned(), Arc::new(read_to_string(path)?))
            }
            Target::Closed(id) | Target::Revision(id, _) => {
                let db = db?.to_owned();
                let doc = checkpoint(&db, id)?;
                let editor = decode_editor(&doc.state)?;
                check_editor(&editor)?;
                let rev = match self.target {
                    Target::Revision(_, rev) => rev,
                    _ => doc.current,
                };
                let live = session.all_tabs().position(|ed| {
                    ed.persistent_document_id() == Some(id)
                        && ed.buffer.revisions.as_ref().is_some_and(|j| j.current == rev)
                });
                let uri = match (permanent, live) {
                    (false, _) => Uri::Doc(id.clone(), None),
                    (true, Some(index)) => session.tab_uri(index, true)?,
                    (true, None) => {
                        let uuid = revision_uuid(&db, id, rev)?;
                        Uri::Doc(id.clone(), Some(RevisionRef::Uuid(uuid)))
                    }
                };
                let text = read(&db, id, rev)?;
                (uri, editor.path, Arc::new(text))
            }
        };
        let (content, _) = revalidate(&self.hit, &Literal::new(&query)?, &text)?;
        let line = self.hit.line + 1;
        let name = path.file_name().map(|s| s.to_string_lossy());
        let label = document_label(name.as_deref(), &text, Some(line));
        let link = Uri::Lines(Box::new(base), line, line).markdown(&label);
        Ok(if quote { quoted(&link, content) } else { link })
    }

    fn matched(
        label: PathBuf,
        target: Target,
        line: usize,
        content: &str,
        at: Range<usize>,
    ) -> Self {
        Self {
            hit: Hit::matched(label.into(), line, content, at),
            target,
        }
    }

    fn preview(&self, db: &Path) -> Result<Preview> {
        let text = match &self.target {
            Target::Remote(..) => unreachable!("remote pages include previews"),
            Target::Live(_, _, text) => text.clone(),
            Target::File => Arc::new(read_to_string(&self.hit.path)?),
            Target::Closed(id) => decode_editor(&checkpoint(db, id)?.state)?.buffer.snapshot(),
            Target::Revision(id, rev) => Arc::new(read(db, id, *rev)?),
            Target::Chat(thread, position) => {
                let mut text = String::new();
                let mut line = 1;
                let mut messages = chat::context(db, None, *thread, *position as i64, 2, 0, 8192)?;
                for item in &mut messages {
                    if item.position == *position as i64 {
                        line = text.lines().count() + 1;
                        let matched = &self.hit.snippet[self.hit.highlight.clone()];
                        if let Some(at) = item.text.find(matched) {
                            line += item.text[..at].matches('\n').count();
                        } else if item.truncated {
                            item.text = format!("…{}…", self.hit.snippet);
                        }
                    }
                    let role = if item.role == chat::Role::User { "You" } else { "Ed" };
                    writeln!(text, "{role}: {}", item.text).unwrap();
                }
                return Ok(Preview { text, line, messages });
            }
        };
        let start = self.hit.line.saturating_sub(8);
        let lines = text.lines().skip(start).take(17).collect::<Vec<_>>();
        Ok(Preview {
            text: lines.join("\n"),
            line: self.hit.line - start + 1,
            messages: Vec::new(),
        })
    }

    pub fn open(self, session: &mut Session, query: &str) -> Result<()> {
        let literal = Literal::new(query)?;
        let locate = |text: &str| revalidate(&self.hit, &literal, text).map(|(_, pos)| pos);
        match self.target {
            Target::Remote(..) => {
                return session.remote_read(
                    session.workspace_id().clone(),
                    self.hit.path.to_str().ok_or_else(stale)?,
                    self.hit.line + 1,
                );
            }
            Target::File => {
                let path = self.hit.path.as_ref();
                if let Some(tab) = session.all_tabs().find(|e| e.path == path) {
                    locate(tab.buffer.text())?;
                } else {
                    locate(&read_to_string(path)?)?;
                }
                session.add(Some(path.to_owned()))?;
            }
            Target::Live(Some(id), _, _) | Target::Closed(id) => {
                if let Some(tab) =
                    session.all_tabs().find(|e| e.persistent_document_id() == Some(&id))
                {
                    locate(tab.buffer.text())?;
                }
                session.follow_document(&id)?;
                session.open_archived(&id)?;
            }
            Target::Live(None, index, text) => {
                if !session
                    .tabs
                    .get(index)
                    .is_some_and(|e| Arc::ptr_eq(&text, &e.buffer.text))
                {
                    return Err(stale());
                }
                session.panes.select(index);
            }
            Target::Revision(id, revision) => {
                let text =
                    read(session.sqlite_history.as_deref().ok_or_else(stale)?, &id, revision)?;
                locate(&text)?;
                session.prepare_scratch();
                session.add(None)?;
                session.active().replace_with_origin(0, 0, &text, None);
            }
            Target::Chat(..) => unreachable!("conversation navigation is handled by the frontend"),
        }
        let editor = session.active();
        editor.jump_to_position(locate(editor.buffer.text())?);
        Ok(())
    }
}

struct Stream {
    source: SearchSource,
    rx: Receiver<Result<Entry>>,
    remaining: usize,
}

#[derive(Default)]
pub(super) struct Workers {
    stop: Arc<AtomicBool>,
    streams: Vec<Stream>,
    failed: Vec<SearchSource>,
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Workers {
    fn spawn(
        &mut self,
        source: SearchSource,
        run: impl FnOnce(&AtomicBool, &mut dyn FnMut(Entry) -> bool) -> Result<()> + Send + 'static,
    ) {
        let (tx, rx) = sync_channel(PAGE);
        let stop = self.stop.clone();
        if Builder::new()
            .spawn(move || {
                if let Err(err) = run(&stop, &mut |entry| tx.send(Ok(entry)).is_ok()) {
                    let _ = tx.send(Err(err));
                }
            })
            .is_ok()
        {
            self.streams.push(Stream { source, rx, remaining: PAGE });
        } else {
            self.failed.push(source);
        }
    }
}

pub(super) struct Previous {
    pub workspace: WorkspaceId,
    pub query: String,
    pub selected: usize,
    pub search: Box<Search>,
}

impl Previous {
    pub fn remote_position(
        &self,
        workspace: &WorkspaceId,
        path: &str,
        line: usize,
        text: &str,
    ) -> Result<Position> {
        let entry = self.search.results.get(self.selected).ok_or_else(stale)?;
        if &self.workspace != workspace
            || entry.hit.path.as_ref() != Path::new(path)
            || entry.hit.line + 1 != line
            || !matches!(entry.target, Target::Remote(..))
        {
            return Err(stale());
        }
        revalidate(&entry.hit, &Literal::new(&self.query)?, text).map(|(_, pos)| pos)
    }
}

pub(super) struct Search {
    pub root: PathBuf,
    pub remote: Option<RemoteSearch>,
    pub request: Option<(String, i64, usize)>,
    pub filter: SearchFilter,
    pub results: Vec<Entry>,
    pub preview: bool,
    pub results_focused: bool,
    pub expanded: bool,
    due: Option<Instant>,
    empty: bool,
    workers: Workers,
    db: PathBuf,
    requested: Option<usize>,
    loading: Option<Receiver<Result<Preview>>>,
    context: Option<Preview>,
}

impl Search {
    pub fn show_message(&mut self, db: PathBuf, id: i64, pos: usize, text: &str) {
        self.db = db;
        self.filter = SearchFilter::Chat;
        self.empty = false;
        self.results_focused = true;
        self.expanded = true;
        self.results.push(Entry::matched(
            format!("Chat · #{id} · message {}", pos + 1).into(),
            Target::Chat(id, pos),
            0,
            text,
            0..0,
        ));
    }

    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            remote: None,
            request: None,
            filter: SearchFilter::All,
            results: vec![],
            preview: true,
            results_focused: false,
            expanded: false,
            due: None,
            empty: true,
            workers: Workers::default(),
            db: PathBuf::new(),
            requested: None,
            loading: None,
            context: None,
        }
    }

    pub fn query(&mut self, text: &str) {
        // Each query owns its receivers. Dropping them also releases blocked senders.
        if let Some(remote) = &mut self.remote {
            *remote = RemoteSearch::default();
        }
        self.workers = Workers::default();
        self.results.clear();
        self.requested = None;
        self.loading = None;
        self.context = None;
        self.results_focused = false;
        self.expanded = false;
        self.empty = text.is_empty();
        self.due = (!self.empty).then(|| Instant::now() + Duration::from_millis(85));
    }

    pub fn ready(&self) -> bool {
        self.due.is_some_and(|due| Instant::now() >= due)
    }

    pub fn start(&self, session: &Session, query: &str) -> Workers {
        let mut workers = Workers::default();
        use SearchFilter::*;
        let all_scratch = self.filter == AllScratch;
        let files = matches!(self.filter, All | Files);
        let scratch = matches!(self.filter, All | Scratch | AllScratch);
        let mut live = vec![];
        let mut paths = HashMap::new();
        let mut indices = HashMap::new();
        let mut open = HashMap::new();
        for (i, e) in session.tabs.iter().enumerate() {
            if check_editor(e).is_err() {
                continue;
            }
            if let Some(id) = e.persistent_document_id() {
                open.insert(id.to_owned(), e.buffer.snapshot());
            }
            if !e.path.as_os_str().is_empty() && files {
                paths.insert(e.path.clone(), e.buffer.snapshot());
                indices.insert(e.path.clone(), (i, e.persistent_document_id().map(str::to_owned)));
            }
            if (e.path.as_os_str().is_empty() && scratch)
                || (!e.path.as_os_str().is_empty() && files && !e.path.starts_with(&self.root))
            {
                live.push((session.workspace_name(), i, e));
            }
        }
        if all_scratch {
            for w in &session.parked {
                for (i, e) in w.tabs.iter().enumerate() {
                    if e.path.as_os_str().is_empty()
                        && check_editor(e).is_ok()
                        && e.persistent_document_id().is_some()
                    {
                        live.push((w.id.label(), i, e));
                    }
                }
            }
        }
        if !live.is_empty() {
            let tabs: Vec<_> = live
                .into_iter()
                .map(|(workspace, i, e)| {
                    let label: Arc<Path> = if e.path.as_os_str().is_empty() {
                        let first = e
                            .buffer
                            .text()
                            .lines()
                            .map(str::trim)
                            .find(|l| !l.is_empty())
                            .unwrap_or_default()
                            .chars()
                            .take(36)
                            .collect::<String>();
                        PathBuf::from(format!("{workspace} · {} {first}", e.title())).into()
                    } else {
                        e.path.as_path().into()
                    };
                    (label, e.persistent_document_id().map(str::to_owned), i, e.buffer.snapshot())
                })
                .collect();
            let q = query.to_owned();
            workers.spawn(SearchSource::Tabs, move |stop, send| {
                let literal = Literal::new(&q)?;
                for (label, id, i, text) in tabs {
                    for (line, l) in text.lines().enumerate() {
                        if stop.load(Relaxed) {
                            return Ok(());
                        }
                        if let Some(at) = literal.find(l)
                            && !send(Entry {
                                hit: Hit::matched(label.clone(), line, l, at),
                                target: Target::Live(id.clone(), i, text.clone()),
                            })
                        {
                            return Ok(());
                        }
                    }
                }
                Ok(())
            });
        }
        if files {
            let root = self.root.clone();
            let q = query.to_owned();
            workers.spawn(SearchSource::Files, move |stop, send| {
                local_scan(&root, &q, &paths, stop, |hit| {
                    let path = hit.path.as_ref();
                    let target = if let Some(text) = paths.get(path) {
                        let (index, id) = &indices[path];
                        Target::Live(id.clone(), *index, text.clone())
                    } else {
                        Target::File
                    };
                    send(Entry { hit, target })
                })
            });
        }
        let Some(db) = session.sqlite_history.clone() else { return workers };
        let mut closed: HashMap<_, _> = session
            .closed_ids
            .iter()
            .filter_map(|id| {
                let root = session.closed_projects.get(id);
                let owner = root.cloned().map_or(WorkspaceId::Scratch, WorkspaceId::Project);
                (all_scratch || !session.workspace_enabled() || &owner == session.workspace_id())
                    .then(|| (id.clone(), owner.label()))
            })
            .collect();
        if all_scratch {
            for w in &session.parked {
                for tab in &w.saved {
                    if tab.path.as_os_str().is_empty() {
                        closed.insert(tab.id.clone(), w.id.label());
                    }
                }
            }
        }
        let scope = Arc::new(Scope {
            db,
            project: session.project_root().map(PathBuf::from),
            workspace: session.workspace_name(),
            open,
            closed,
            all_scratch,
        });
        let excluded = self.request.as_ref().and_then(|(original, thread, position)| {
            (original == query).then_some((*thread, *position))
        });
        if scratch {
            let scope = scope.clone();
            let q = query.to_owned();
            workers.spawn(SearchSource::Scratch, move |stop, send| {
                archived(&scope, &q, false, stop, send)
            });
        }
        if matches!(self.filter, All | History) {
            let scope = scope.clone();
            let q = query.to_owned();
            workers.spawn(SearchSource::History, move |stop, send| {
                archived(&scope, &q, true, stop, send)
            });
        }
        if matches!(self.filter, All | Chat) {
            let q = query.to_owned();
            workers.spawn(SearchSource::Chat, move |stop, send| {
                conversations(&scope, &q, excluded, stop, send)
            });
        }
        workers
    }

    fn near_end(&self, selected: usize) -> bool {
        selected + 8 >= self.results.len()
    }

    pub fn request_page(&mut self, selected: usize) -> Option<(String, Weak<()>)> {
        let ready = self.ready();
        let near = self.near_end(selected);
        let remote = self.remote.as_mut()?;
        if !(ready || near && remote.more) {
            return None;
        }
        self.due = None;
        remote.more = false;
        let token = Uuid::now_v7().to_string();
        remote.pending = Some(token.clone());
        Some((token, Arc::downgrade(&remote.lifetime)))
    }

    pub fn receive_page(&mut self, page: Result<RemotePage>) {
        let remote = self.remote.as_mut().unwrap();
        remote.pending = None;
        let Ok(page) = page else {
            self.workers.failed.push(SearchSource::Files);
            return;
        };
        if page.hits.len() > PAGE
            || (page.more && page.hits.is_empty())
            || page.hits.iter().any(|h| {
                h.snippet.get(h.highlight.clone()).is_none()
                    || h.path.contains(char::is_control)
                    || h.line >= 2 * 1024 * 1024
                    || h.column >= 2 * 1024 * 1024
                    || !(1..=17).contains(&h.focus)
            })
        {
            self.workers.failed.push(SearchSource::Files);
            return;
        }
        remote.more = page.more;
        self.results.extend(page.hits.into_iter().map(|h| Entry {
            hit: Hit {
                path: PathBuf::from(h.path).into(),
                line: h.line,
                column: h.column,
                snippet: h.snippet,
                highlight: h.highlight,
            },
            target: Target::Remote(h.preview, h.focus),
        }));
    }

    pub fn running(&self, selected: usize) -> bool {
        if let Some(remote) = &self.remote {
            return self.due.is_some()
                || remote.pending.is_some()
                || (remote.more && self.near_end(selected));
        }
        self.due.is_some()
            || self
                .workers
                .streams
                .iter()
                .any(|s| s.remaining > 0 || self.near_end(selected))
            || (self.preview
                && selected < self.results.len()
                && (self.requested != Some(selected) || self.loading.is_some()))
    }

    pub fn status(&self) -> PickerStatus {
        if !self.workers.failed.is_empty() {
            PickerStatus::Incomplete
        } else if self.due.is_some()
            || !self.workers.streams.is_empty()
            || self.remote.as_ref().is_some_and(|r| r.pending.is_some() || r.more)
        {
            PickerStatus::Searching
        } else if self.empty {
            PickerStatus::EmptyQuery
        } else {
            PickerStatus::NoLines
        }
    }

    pub fn progress(&self) -> SearchProgress<'_> {
        SearchProgress {
            matches: self.results.len(),
            status: self.status(),
            streams: &self.workers.streams,
            remote: self
                .remote
                .as_ref()
                .filter(|r| r.pending.is_some() || r.more)
                .map(|r| r.more),
            failed: &self.workers.failed,
        }
    }

    pub fn context(&self, selected: usize) -> Option<(&str, &str, usize)> {
        if self.preview
            && let Entry { hit, target: Target::Remote(text, line) } = self.results.get(selected)?
        {
            return Some((hit.path.to_str()?, text, *line));
        }
        if !self.preview || self.requested != Some(selected) {
            return None;
        }
        let Preview { text, line, .. } = self.context.as_ref()?;
        let label = self.results[selected].hit.path.as_ref();
        let title = label.strip_prefix(&self.root).unwrap_or(label);
        Some((title.to_str().unwrap_or("Preview"), text, *line))
    }

    pub fn messages(&self, selected: usize) -> Option<&[chat::Excerpt]> {
        self.context(selected)?;
        let messages = &self.context.as_ref()?.messages;
        (!messages.is_empty()).then_some(messages)
    }

    pub fn poll(&mut self, selected: usize, start: Option<(Workers, PathBuf)>) -> bool {
        let mut changed = start.is_some();
        if let Some((workers, db)) = start {
            self.due = None;
            self.workers = workers;
            self.db = db;
        }
        let more = self.near_end(selected);
        self.workers.streams.retain_mut(|s| {
            if more && s.remaining == 0 {
                s.remaining = PAGE;
            }
            while s.remaining > 0 {
                match s.rx.try_recv() {
                    Ok(Ok(hit)) => {
                        self.results.push(hit);
                        s.remaining -= 1;
                        changed = true;
                    }
                    Err(TryRecvError::Empty) => break,
                    other => {
                        if let Ok(Err(_)) = other {
                            self.workers.failed.push(s.source);
                        }
                        changed = true;
                        return false;
                    }
                }
            }
            true
        });
        if self.preview
            && self.loading.is_none()
            && self.requested != Some(selected)
            && let Some(entry) = self.results.get(selected).cloned()
        {
            self.requested = Some(selected);
            self.context = None;
            let db = self.db.clone();
            let (tx, rx) = sync_channel(1);
            self.loading = Some(rx);
            let _ = Builder::new().spawn(move || {
                let _ = tx.send(entry.preview(&db));
            });
        }
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return changed,
                Ok(Ok(value)) => self.context = Some(value),
                _ => {
                    self.context = Some(Preview {
                        text: "Preview unavailable".into(),
                        line: 1,
                        messages: Vec::new(),
                    });
                }
            }
            self.loading = None;
            changed = true;
        }
        changed
    }
}

pub struct SearchProgress<'a> {
    pub matches: usize,
    pub status: PickerStatus,
    remote: Option<bool>,
    streams: &'a [Stream],
    pub failed: &'a [SearchSource],
}

impl SearchProgress<'_> {
    /// A paused source resumes when the selection approaches the last loaded row.
    pub fn pending(&self) -> impl Iterator<Item = (SearchSource, bool)> {
        self.streams
            .iter()
            .map(|s| (s.source, s.remaining == 0))
            .chain(self.remote.map(|paused| (SearchSource::Files, paused)))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::fs::create_dir;
    #[cfg(test)]
    use std::fs::write;
    use std::thread::sleep;

    use super::*;
    use crate::{
        editor::{K, KeyModifiers, named::ClipboardRequest, session::LastTab},
        test_support::tempdir,
    };

    #[test]
    fn local_search_pages_live_unicode_hits_and_stops_on_close() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("原稿.md");
        write(&path, "stale")?;
        let paths = HashMap::from([(path.clone(), Arc::new("春の猫\n".repeat(257)))]);
        for limit in [1, 257] {
            let mut count = 0;
            local_scan(dir.path(), "猫", &paths, &AtomicBool::new(false), |hit| {
                assert_eq!(hit.path.as_ref(), path);
                assert_eq!((hit.line, hit.column), (count, 2));
                assert_eq!(&hit.snippet[hit.highlight], "猫");
                count += 1;
                count < limit
            })?;
            assert_eq!(count, limit);
        }
        Ok(())
    }

    fn finish(session: &mut Session) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.project_search_running() {
            assert!(Instant::now() < deadline);
            session.poll_project_search();
            sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn paging_keeps_selection_and_filter_change_discards_queued_rows() -> Result<()> {
        let dir = tempdir()?;
        let mut s = Session::default();
        s.add(Some(dir.path().join("new.md")))?;
        write(dir.path().join("big.md"), "rain\n".repeat(100))?;
        s.new_scratch();
        s.active().replace(0, 0, "rain in a note");
        s.panes.select(0);
        s.start_global_search()?;
        s.active().cycle_search_filter(false);
        s.active().prompt_replace(0..0, "rain");
        finish(&mut s);
        assert_eq!(s.active().picker_page().unwrap().count, PAGE);
        assert!(s.active().select_picker_row(PAGE - 1));
        finish(&mut s);
        let page = s.active().picker_page().unwrap();
        assert_eq!((page.count, page.selected), (2 * PAGE, PAGE - 1));
        s.active().cycle_search_filter(false);
        assert!(s.active().search_preview().is_none());
        finish(&mut s);
        assert_eq!(s.active().picker_page().unwrap().count, 1);
        assert_eq!(s.active().search_preview().unwrap().1, "rain in a note");
        s.workspace_picker_key(K::Enter);
        assert_eq!(s.active().buffer.text(), "rain in a note");
        Ok(())
    }

    #[test]
    fn search_quotes_the_full_matched_line_and_pins_live_drafts() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("session.sqlite");
        let mut s = Session::open_locked(&db, vec![dir.path().to_owned()], |_| {})?;
        s.new_scratch();
        let line = format!("{}rain fell", "猫".repeat(140));
        s.active().replace(0, 0, &format!("# 草稿\n## 天気\n{line}"));
        let id = s.active().persistent_document_id().unwrap().to_owned();
        s.active().cmd = "global-search rain".into();
        s.submit_command(&mut vec![], |_| unreachable!());
        finish(&mut s);
        let uuid = s.active().buffer.undo.back().unwrap().uuid;
        let link = format!("[草稿 › 天気](untitled://doc/{id}/rev/{uuid}#L3)");
        assert!(s.active().select_picker_row(0));
        let live = format!("[草稿 › 天気](untitled://doc/{id}#L3)");
        for (key, expected) in [('y', live), ('Y', link.clone())] {
            let mut copied = None;
            s.editor_key(K::Char(key), KeyModifiers::NONE, &mut vec![], |request| {
                let ClipboardRequest::WriteText(text) = request else {
                    panic!("expected plain text");
                };
                copied = Some(text);
                Ok(String::new())
            });
            assert_eq!(copied, Some(expected));
            assert_eq!(s.active().msg, "Copied to clipboard");
        }
        assert_eq!(s.search_quote()?, format!("{link}\n\n> {line}"));
        Ok(())
    }

    #[test]
    fn ed_search_skips_only_the_request_for_the_original_query() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("session.sqlite");
        let mut s = Session::open_locked(&db, vec![dir.path().to_owned()], |_| {})?;
        let mut store = chat::Store::open(&chat::path(&db))?;
        let mut thread = chat::Thread {
            document: Some(format!("project:{}", dir.path().display())),
            messages: vec![chat::Message::new(chat::Role::User, "find rain"); 2],
            ..Default::default()
        };
        store.save(&mut thread)?;
        let id = thread.id;
        thread.id = 0;
        store.save(&mut thread)?;
        s.show_search("rain", id, 1)?;
        s.active().cycle_search_filter(true);
        finish(&mut s);
        assert_eq!(s.active().picker_page().unwrap().count, 3);
        s.active().prompt_replace(0..4, "find");
        finish(&mut s);
        assert_eq!(s.active().picker_page().unwrap().count, 4);
        Ok(())
    }

    #[test]
    fn history_opens_as_copy_and_all_scratch_returns_to_owner() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("session.sqlite");
        let project = dir.path().join("Novel");
        create_dir(&project)?;
        let mut s = Session::open_locked(&db, vec![project.clone()], |_| {})?;
        s.new_scratch();
        s.active().replace(0, 0, "old rain");
        let uuid = s.active().buffer.undo.back().unwrap().uuid;
        s.active().key(K::Esc);
        s.active().key(K::Char('i'));
        s.active().replace(0, 3, "new");
        assert_eq!(s.active().buffer.text(), "new rain");
        s.close_tab(&db, LastTab::NewScratch)?;
        s.start_global_search()?;
        s.active().cycle_search_filter(true);
        s.active().cycle_search_filter(true);
        s.active().prompt_replace(0..0, "rain");
        finish(&mut s);
        let ed = s.active();
        assert_eq!(ed.search_preview().map(|p| p.1), Some("old rain"));
        let link = s.search_link(true)?;
        assert!(link.ends_with(&format!("/rev/{uuid}#L1)")));
        assert!(!s.search_link(false)?.contains("/rev/"));
        assert_eq!(s.search_quote()?, format!("{link}\n\n> old rain"));
        let uri = link.split_once("](").unwrap().1.trim_end_matches(')');
        s.workspace_picker_key(K::Enter);
        assert_eq!(s.active().buffer.text(), "old rain");
        let original = s.active().document_uri();
        s.open_destination(uri)?;
        assert_ne!(s.active().document_uri(), original);
        assert_eq!(s.active().buffer.text(), "old rain");
        assert!(s.active().path.as_os_str().is_empty());
        assert_eq!(s.project_root(), Some(project.as_path()));
        s.close_folder()?;
        s.start_global_search()?;
        for _ in 0..3 {
            s.active().cycle_search_filter(false);
        }
        s.active().prompt_replace(0..0, "new rain");
        finish(&mut s);
        assert_eq!(s.active().search_filter(), SearchFilter::AllScratch);
        assert_eq!(s.active().cmd, "new rain");
        assert_eq!(s.active().picker_page().unwrap().count, 1);
        s.workspace_picker_key(K::Enter);
        assert_eq!(s.project_root(), Some(project.as_path()));
        assert_eq!(s.active().buffer.text(), "new rain");
        Ok(())
    }

    #[test]
    fn pending_history_does_not_block_other_sources_or_erase_them_on_failure() -> Result<()> {
        let (tx, rx) = sync_channel(1);
        let mut workers = Workers::default();
        workers
            .streams
            .push(Stream { source: SearchSource::History, rx, remaining: PAGE });
        let mut search = Search::new(PathBuf::new());
        search.query("rain");
        let text = Arc::new(String::from("rain"));
        let entry =
            Entry::matched("note".into(), Target::Live(None, 0, text.clone()), 0, "rain", 0..4);
        let mut s = Session::default();
        s.add(None)?;
        s.active().buffer.text = text;
        let (notes, rx) = sync_channel(1);
        notes.send(Ok(entry)).unwrap();
        drop(notes);
        workers
            .streams
            .push(Stream { source: SearchSource::Tabs, rx, remaining: PAGE });
        search.poll(0, Some((workers, PathBuf::new())));
        assert!(search.progress().pending().eq([(SearchSource::History, false)]));
        search.results[0].clone().open(&mut s, "rain")?;
        tx.send(Err(Error::other("unavailable"))).unwrap();
        search.poll(0, None);
        assert_eq!(search.results.len(), 1);
        assert_eq!(search.progress().failed, [SearchSource::History]);
        Ok(())
    }
}
