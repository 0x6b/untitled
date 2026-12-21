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
use crate::uri::{Uri, document_label, quoted};

const PAGE: usize = 32;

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
    File(PathBuf),
    Live(Option<String>, usize, Arc<String>),
    Closed(String),
    Revision(String, i64),
    Chat(i64, usize),
}

#[derive(Clone)]
pub(super) struct Entry {
    pub label: PathBuf,
    pub target: Target,
    pub line: usize,
    pub column: usize,
    pub snippet: String,
    pub highlight: Range<usize>,
}

struct Preview {
    text: String,
    line: usize,
    messages: Vec<chat::Excerpt>,
}

impl Entry {
    pub fn link(&self, session: &mut Session, permanent: bool, quote: bool) -> Result<String> {
        let stale = || Error::other("Match changed; search again");
        let query = session.active().cmd.clone();
        let db = session
            .sqlite_history
            .as_deref()
            .ok_or_else(|| Error::other("No history"));
        let (base, path, text) = match &self.target {
            Target::Chat(id, pos) => {
                let title = chat::link_title(db?, *id)?;
                let link = Uri::Chat(*id, Some(*pos)).markdown(&format!("Ed › {title}"));
                return Ok(if quote { quoted(&link, &self.snippet) } else { link });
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
            Target::File(path) => {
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
                    Uri::File(path.clone())
                };
                (uri, path.clone(), Arc::new(read_to_string(path)?))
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
                        && ed.buffer.journal.as_ref().is_some_and(|j| j.current == rev)
                });
                if permanent && let Some(index) = live {
                    session.tab_uri(index, true)?;
                }
                let text = read(&db, id, rev)?;
                (Uri::Doc(id.clone(), permanent.then_some(rev)), editor.path, Arc::new(text))
            }
        };
        let content = text.lines().nth(self.line).ok_or_else(stale)?;
        let at = Literal::new(&query)?.find(content).ok_or_else(stale)?;
        if Hit::matched(Arc::from(self.label.as_path()), self.line, content, at).snippet
            != self.snippet
        {
            return Err(stale());
        }
        let line = self.line + 1;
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
        let hit = Hit::matched(Arc::from(label.as_path()), line, content, at);
        Self {
            label,
            target,
            line,
            column: hit.column,
            snippet: hit.snippet,
            highlight: hit.highlight,
        }
    }

    fn preview(&self, db: &Path) -> Result<Preview> {
        let text = match &self.target {
            Target::Live(_, _, text) => text.clone(),
            Target::File(path) => Arc::new(read_to_string(path)?),
            Target::Closed(id) => decode_editor(&checkpoint(db, id)?.state)?.buffer.snapshot(),
            Target::Revision(id, rev) => Arc::new(read(db, id, *rev)?),
            Target::Chat(thread, position) => {
                let mut text = String::new();
                let mut line = 1;
                let mut messages = chat::context(db, None, *thread, *position as i64, 2, 0, 8192)?;
                for item in &mut messages {
                    if item.position == *position as i64 {
                        line = text.lines().count() + 1;
                        let matched = &self.snippet[self.highlight.clone()];
                        if let Some(at) = item.text.find(matched) {
                            line += item.text[..at].matches('\n').count();
                        } else if item.truncated {
                            item.text = format!("…{}…", self.snippet);
                        }
                    }
                    let role = if item.role == chat::Role::User { "You" } else { "Ed" };
                    writeln!(text, "{role}: {}", item.text).unwrap();
                }
                return Ok(Preview { text, line, messages });
            }
        };
        let start = self.line.saturating_sub(8);
        let lines = text.lines().skip(start).take(17).collect::<Vec<_>>();
        Ok(Preview {
            text: lines.join("\n"),
            line: self.line - start + 1,
            messages: Vec::new(),
        })
    }

    pub fn open(self, session: &mut Session, query: &str) -> Result<()> {
        let stale = || Error::other("Match changed; search again");
        let literal = Literal::new(query)?;
        let locate = |text: &str| {
            let line = text.lines().nth(self.line).ok_or_else(stale)?;
            let range = literal.find(line).ok_or_else(stale)?;
            let hit = Hit::matched(Arc::from(self.label.as_path()), self.line, line, range);
            if hit.snippet != self.snippet {
                return Err(stale());
            }
            Ok(Position::new(self.line, hit.column))
        };
        match self.target {
            Target::File(path) => {
                if let Some(tab) = session.all_tabs().find(|e| e.path == path) {
                    locate(tab.buffer.text())?;
                } else {
                    locate(&read_to_string(&path)?)?;
                }
                session.add(Some(path))?;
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

pub(super) struct Search {
    pub root: PathBuf,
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
                    let first = e
                        .buffer
                        .text()
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("")
                        .trim()
                        .chars()
                        .take(36)
                        .collect::<String>();
                    let label = if e.path.as_os_str().is_empty() {
                        PathBuf::from(format!("{workspace} · {} {first}", e.title()))
                    } else {
                        e.path.clone()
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
                            && !send(Entry::matched(
                                label.clone(),
                                Target::Live(id.clone(), i, text.clone()),
                                line,
                                l,
                                at,
                            ))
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
                scan(&root, &q, &paths, stop, |hit| {
                    let path = hit.path.to_path_buf();
                    let target = if let Some(text) = paths.get(&path) {
                        let (index, id) = &indices[&path];
                        Target::Live(id.clone(), *index, text.clone())
                    } else {
                        Target::File(path.clone())
                    };
                    send(Entry {
                        label: path,
                        target,
                        line: hit.line,
                        column: hit.column,
                        snippet: hit.snippet,
                        highlight: hit.highlight,
                    })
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

    pub fn running(&self, selected: usize) -> bool {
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
        } else if self.due.is_some() || !self.workers.streams.is_empty() {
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
            failed: &self.workers.failed,
        }
    }

    pub fn context(&self, selected: usize) -> Option<(&str, &str, usize)> {
        if !self.preview || self.requested != Some(selected) {
            return None;
        }
        let Preview { text, line, .. } = self.context.as_ref()?;
        let label = &self.results[selected].label;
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
    streams: &'a [Stream],
    pub failed: &'a [SearchSource],
}

impl SearchProgress<'_> {
    /// A paused source resumes when the selection approaches the last loaded row.
    pub fn pending(&self) -> impl Iterator<Item = (SearchSource, bool)> {
        self.streams.iter().map(|s| (s.source, s.remaining == 0))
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
        s.start_global_search()?;
        s.active().prompt_replace(0..0, "rain");
        finish(&mut s);
        let link = format!("[草稿 › 天気](untitled://doc/{id}/rev/1#L3)");
        assert!(s.active().select_picker_row(0));
        for (key, expected) in [('y', link.replace("/rev/1", "")), ('Y', link.clone())] {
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
        assert!(link.ends_with("/rev/1#L1)"));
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
