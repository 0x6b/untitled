pub mod javascript;

use std::{
    collections::BTreeMap,
    iter::once,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    slice::from_ref,
    sync::Arc,
};

use dunce::simplified;
use serde::Serialize;
#[cfg(test)]
use serde_json::{Value, json};
use unicode_segmentation::GraphemeCursor;
use untitled_app::{
    editor::{
        DocumentId, Editor, TrackedRanges,
        archive::{Kind, describe},
        remote::NetworkReport,
        session::{FileOperation, Session},
    },
    uri::Uri,
};
use untitled_review::{ChangeSet, ProjectEdits};

use super::{
    history::{ConversationHit, ConversationPage, HistoryHit},
    lines::{Lines, Matches, Outline, SelectionPage, TextPage, excerpt},
    project::{Project, ProjectFile},
    tools::{
        self, CreateScratch, Cursor, Find, GetOutline, Page, ProposeEdits, ReadConversation,
        ReadDocument, ReadProjectFile, ReadUri, Scope, Search, SearchConversations, SearchHistory,
        SearchProject, SearchSource, Tool,
    },
};

pub type ToolResult<T> = Result<T, &'static str>;

#[derive(Serialize)]
pub(super) struct Failure<'a> {
    pub error: &'a str,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum UriPage {
    Text(TextPage),
    Conversation(ConversationPage),
}

#[derive(Serialize)]
struct TabHit<'a> {
    uri: Option<String>,
    document_id: Option<&'a str>,
    title: &'a str,
    kind: Kind,
    line: usize,
    excerpt: &'a str,
}

#[derive(Serialize)]
#[serde(untagged)]
enum SearchPage<T> {
    Hits(Page<T>),
    Failed(Failure<'static>),
}

impl<T> From<ToolResult<Page<T>>> for SearchPage<T> {
    fn from(result: ToolResult<Page<T>>) -> Self {
        match result {
            Ok(page) => Self::Hits(page),
            Err(error) => Self::Failed(Failure { error }),
        }
    }
}

#[derive(Default, Serialize)]
pub(super) struct SearchResults<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    tabs: Option<Page<TabHit<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<SearchPage<ProjectFile>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    history: Option<SearchPage<HistoryHit>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    conversations: Option<SearchPage<ConversationHit>>,
}

impl SearchResults<'_> {
    pub(super) fn source(&self) -> Option<&'static str> {
        if self.tabs.is_some() {
            return Some(if self.history.is_some() { "search" } else { "tab search" });
        }
        if matches!(self.project, Some(SearchPage::Hits(_))) {
            return Some("project search");
        }
        if matches!(self.history, Some(SearchPage::Hits(_))) {
            return Some("history");
        }
        matches!(self.conversations, Some(SearchPage::Hits(_))).then_some("past chats")
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Receipt {
    Diff(String),
    Searching,
    Pending,
    Proposed(usize),
    Created(String),
    Opened(String),
}

// Only the immutable snapshot crosses into the network worker.
pub struct Target {
    document: DocumentId,
    path: PathBuf,
    project: Option<PathBuf>,
    scopes: Rc<TrackedRanges>,
    snapshot: Arc<String>,
    original: Arc<[Range<usize>]>,
}

impl Target {
    pub fn project_root(&self) -> Option<&Path> {
        self.project.as_deref()
    }

    pub fn matches_tab(&self, editor: &Editor) -> bool {
        self.document == *editor.buffer.document_id() && self.path == editor.path
    }
}

#[derive(Clone)]
pub(super) struct Tab {
    pub(super) title: String,
    pub(super) kind: Kind,
    text: Arc<String>,
}

#[derive(Clone)]
pub struct Document {
    active: Tab,
    pub(super) network: Option<NetworkReport>,
    manuscript_only: bool,
    path: PathBuf,
    pub(super) tabs: BTreeMap<String, Tab>,
    pub(super) project: Option<Project>,
    pub(super) chat_scope: Option<String>,
    pub(super) legacy_chat: bool,
    scopes: Arc<[Range<usize>]>,
    selected: bool,
    pub(super) current: Option<String>,
    pub(super) history: PathBuf,
    pub(super) thread: i64,
    pub(super) acted: bool,
}

pub struct ProposedEdit {
    scope: usize,
    range: Range<usize>,
    replacement: String,
    set: usize,
}

pub enum Action {
    VcsDiff,
    ShowSearch(String),
    CommitMessage(String),
    Edits { edits: Vec<ProposedEdit>, reasons: Vec<String> },
    ProjectEdits(Vec<ProjectEdits>),
    FileOperation(FileOperation),
    Scratch(String),
    Open(String),
}

impl Document {
    /// A workspace request can read the supplied manuscript and its project,
    /// never the owner's other tabs, private history or local automation tools.
    pub fn manuscript(
        root: &Path,
        path: &Path,
        text: String,
        mut scopes: Vec<Range<usize>>,
    ) -> ToolResult<Self> {
        let selected = !scopes.is_empty();
        if !selected {
            scopes.push(0..text.len());
        } else if scopes.iter().any(|r| r.is_empty() || text.get(r.clone()).is_none())
            || scopes.array_windows().any(|[a, b]| a.end > b.start)
        {
            return Err("Invalid manuscript selection");
        }
        let text = Arc::new(text);
        let saved = path.is_absolute() && root.is_absolute() && path.starts_with(root);
        Ok(Self {
            manuscript_only: true,
            network: None,
            active: Tab {
                title: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                kind: if saved { Kind::Saved } else { Kind::Scratch },
                text: text.clone(),
            },
            path: path.into(),
            project: saved.then(|| Project {
                root: root.into(),
                open: [(path.to_owned(), text)].into(),
                review: Default::default(),
            }),
            tabs: Default::default(),
            chat_scope: None,
            legacy_chat: false,
            scopes: scopes.into(),
            selected,
            current: None,
            history: PathBuf::new(),
            thread: 0,
            acted: false,
        })
    }

    pub fn manuscript_changes(&self, action: Action) -> ToolResult<Vec<ChangeSet>> {
        let Action::Edits { edits, reasons } = action else {
            return Err("Only changes to this manuscript can be proposed");
        };
        let scopes: Vec<_> = self.scopes.iter().cloned().map(Some).collect();
        collect_changes(&self.active.text, &scopes, edits, reasons)
    }

    pub fn tools(&self) -> Vec<Tool> {
        let mut tools = tools::tools(self.selected);
        if self.network.is_none() {
            tools.retain(|tool| tool.name != "read_network_status");
        }
        if self.manuscript_only {
            tools.retain(|tool| {
                matches!(
                    tool.name.as_ref(),
                    "read_document"
                        | "read_selection"
                        | "get_outline"
                        | "find"
                        | "search_project"
                        | "read_project_file"
                        | "propose_edits"
                ) || (!self.selected && tool.name == "propose_multi_file_edits")
            });
        }
        if self.project.is_none() {
            tools.retain(|tool| {
                !matches!(
                    tool.name.as_ref(),
                    "search_project"
                        | "read_project_file"
                        | "propose_multi_file_edits"
                        | "propose_file_operations"
                )
            });
        } else {
            for tool in &mut tools {
                let scope = match (tool.name.as_ref(), self.manuscript_only) {
                    ("read_project_file", true) => {
                        "Only the active manuscript includes unsaved edits. Other files come from disk."
                    }
                    ("read_project_file", false) => "Open tabs include unsaved text at send time.",
                    ("propose_multi_file_edits", true) => {
                        "Use saved Markdown files only, up to 100 edits per turn across all batches. Review combines each file's edits into one decision. `{proposed:count}` counts files in this batch."
                    }
                    ("propose_multi_file_edits", false) => {
                        "Submit up to 100 edits per call. Group edits only when they must be accepted together. `{proposed:count}` counts pending change sets in this batch."
                    }
                    _ => continue,
                };
                if let Some(description) = &mut tool.description {
                    *description = format!("{description} {scope}").into();
                }
            }
        }
        tools
    }

    pub fn current_id(&self) -> Option<&str> {
        self.current.as_deref()
    }

    pub fn with_network_report(mut self, report: NetworkReport) -> Self {
        self.network = Some(report);
        self
    }

    pub fn capture_tabs(session: &mut Session, history: PathBuf, thread: i64) -> (Target, Self) {
        let (mut target, mut doc) = Self::capture(session.active(), history, thread);
        target.project = session.project_root().map(PathBuf::from);
        doc.chat_scope = session.conversation_scope();
        doc.legacy_chat = !session.workspace_enabled();
        doc.project = session.project_root().map(|root| Project {
            root: root.to_owned(),
            review: Default::default(),
            open: session
                .tabs
                .iter()
                .filter(|e| e.path.starts_with(root))
                .map(|e| (e.path.clone(), e.buffer.snapshot()))
                .collect(),
        });
        doc.tabs = session
            .tabs
            .iter()
            .filter(|e| {
                target.matches_tab(e)
                    || doc.project.as_ref().is_some_and(|project| {
                        e.path.as_os_str().is_empty() || e.path.starts_with(&project.root)
                    })
            })
            .filter_map(|e| {
                let (kind, title) = describe(e);
                Some((
                    e.persistent_document_id()?.to_owned(),
                    Tab { kind, title, text: e.buffer.snapshot() },
                ))
            })
            .collect();
        (target, doc)
    }

    pub fn capture(editor: &mut Editor, history: PathBuf, thread: i64) -> (Target, Self) {
        let text = editor.buffer.snapshot();
        let mut ranges: Vec<_> = editor.external_selections().collect();
        let selected = !ranges.is_empty();
        if !selected {
            ranges.push(0..text.len());
        }
        let scopes: Arc<[_]> = ranges.into();
        let (kind, title) = describe(editor);
        let target = Target {
            document: editor.buffer.document_id().clone(),
            path: editor.path.clone(),
            project: None,
            original: scopes.clone(),
            snapshot: text.clone(),
            scopes: editor.buffer.track_ranges(scopes.iter().cloned().map(Some).collect()),
        };
        (
            target,
            Self {
                manuscript_only: false,
                network: None,
                active: Tab { kind, title, text },
                path: editor.path.clone(),
                tabs: Default::default(),
                project: None,
                chat_scope: editor.persistent_document_id().map(str::to_owned),
                legacy_chat: false,
                scopes,
                selected,
                current: editor.persistent_document_id().map(str::to_owned),
                history,
                thread,
                acted: false,
            },
        )
    }

    pub(super) fn read_selection(&self, args: &Cursor) -> ToolResult<SelectionPage> {
        if !self.selected {
            return Err("No selection. Use read_document.");
        }
        Lines::new(&self.active.text).selection(&self.scopes, args.cursor.unwrap_or_default())
    }

    pub(super) fn read_document(&self, args: &ReadDocument) -> ToolResult<TextPage> {
        let text = match &args.document_id {
            None => &self.active.text,
            Some(id) => {
                &self
                    .tabs
                    .get(id)
                    .ok_or("Tab not open; use read_revision for saved text")?
                    .text
            }
        };
        Lines::new(text).read(args.start_line, args.end_line)
    }

    pub(super) fn read_uri(&self, args: &ReadUri) -> ToolResult<UriPage> {
        let uri = args.uri.parse::<Uri>().map_err(|_| "Invalid source URI")?;
        let (source, start_line, end_line) = match uri {
            Uri::Lines(base, first, last) => (*base, Some(first), Some(last)),
            source => (source, None, None),
        };
        let page = match source {
            Uri::Doc(id, None) => self.read_document(&ReadDocument {
                document_id: (self.current.as_ref() != Some(&id)).then_some(id),
                start_line,
                end_line,
            })?,
            Uri::Doc(id, Some(revision)) => {
                let text = self.revision(Some(&id), revision)?;
                Lines::new(&text).read(start_line, end_line)?
            }
            Uri::File(_) | Uri::Project(..) => {
                let project = self.project.as_ref().ok_or("No active Project")?;
                let path = match &source {
                    // File URLs omit the Windows verbatim prefix on canonical drive paths.
                    Uri::File(file) => file.strip_prefix(simplified(&project.root)).ok(),
                    Uri::Project(key, path) if *key == Uri::project_key(&project.root) => {
                        Some(path.as_path())
                    }
                    _ => None,
                }
                .and_then(|p| p.to_str())
                .ok_or("Project text unavailable; use a path from search_project")?;
                self.project_page(&ReadProjectFile { path: path.into(), start_line, end_line })?
                    .2
            }
            Uri::Chat(conversation_id, position) => {
                let page = self.read_conversation(&ReadConversation {
                    conversation_id,
                    position: position.unwrap_or(0).try_into().map_err(|_| "Invalid position")?,
                    context: if position.is_some() { 0 } else { 5 },
                    lineage: None,
                    review_item: None,
                    cursor: None,
                })?;
                return Ok(UriPage::Conversation(page));
            }
            Uri::Lines(..) => return Err("Invalid source URI"),
        };
        Ok(UriPage::Text(page))
    }

    pub(super) fn get_outline(&self, args: &GetOutline) -> ToolResult<Outline> {
        Lines::new(&self.active.text).outline(args.start_line)
    }

    pub(super) fn find(&self, args: &Find) -> ToolResult<Matches> {
        Lines::new(&self.active.text).find(args)
    }

    fn search_tabs(&self, query: &str, cursor: Option<usize>) -> Page<TabHit<'_>> {
        // The active snapshot is readable even without a persistent document ID.
        let others = self.tabs.iter().filter_map(|(id, tab)| {
            (Some(id) != self.current.as_ref()).then_some((Some(id.as_str()), tab))
        });
        let rows = once((None, &self.active))
            .chain(others)
            .filter(|(_, tab)| tab.kind != Kind::GhostText)
            .flat_map(|(id, tab)| {
                tab.text.lines().enumerate().filter_map(move |(i, line)| {
                    let at = line.find(query)?;
                    Some(TabHit {
                        uri: id.or(self.current.as_deref()).map(|id| {
                            Uri::Lines(Box::new(Uri::Doc(id.into(), None)), i + 1, i + 1)
                                .to_string()
                        }),
                        document_id: id,
                        title: &tab.title,
                        kind: tab.kind,
                        line: i + 1,
                        excerpt: excerpt(line, at, query.len()),
                    })
                })
            });
        Page::from_rows(rows, cursor)
    }

    pub(super) fn search(&self, args: &Search) -> ToolResult<SearchResults<'_>> {
        let query = &args.query;
        tools::check_search_query(query)?;
        let cursor = args.cursor;
        let all = args.source == SearchSource::All;
        if all && cursor.is_some() {
            return Err("Select one source to continue with its next_cursor");
        }
        let mut groups = SearchResults::default();
        if all || args.source == SearchSource::Tabs {
            groups.tabs = Some(self.search_tabs(query, cursor));
        }
        if (all && self.project.is_some()) || args.source == SearchSource::Project {
            let request = SearchProject { query: Some(query.clone()), cursor };
            groups.project = Some(self.search_project(&request).into());
        }
        if all || args.source == SearchSource::History {
            let request = SearchHistory {
                query: query.clone(),
                kinds: None,
                document_id: None,
                since: None,
                until: None,
                cursor,
            };
            groups.history = Some(self.search_history(&request).into());
        }
        if all || args.source == SearchSource::Conversations {
            let request = SearchConversations {
                query: query.clone(),
                scope: Scope::All,
                kinds: None,
                cursor: cursor.map(i64::try_from).transpose().map_err(|_| "Invalid cursor")?,
            };
            groups.conversations = Some(self.search_conversations(&request).into());
        }
        Ok(groups)
    }

    pub(super) fn propose_file_operations(
        &self,
        args: tools::ProposeFileOperations,
    ) -> ToolResult<Action> {
        use tools::FileOperationKind::{Create, Move, SaveScratch};

        let project = self.project.as_ref().ok_or("No active Project")?;
        let path = args.path;
        let operation = match (args.operation, args.file_id, args.text) {
            (Create, None, Some(text)) => FileOperation::Create { path, text },
            (Move, Some(id), None) => {
                let source = project.review.path(&id)?;
                let from = source
                    .strip_prefix(&project.root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                #[cfg(windows)]
                let from = from.replace('\\', "/");
                FileOperation::Move { from, path, text: project.open[source].clone() }
            }
            (SaveScratch, None, None) => {
                if !matches!(self.active.kind, Kind::Scratch) {
                    return Err("Only the current Project scratch tab can be saved");
                }
                FileOperation::SaveScratch { path, text: self.active.text.clone() }
            }
            (Create, ..) => return Err("Create requires text and null file_id"),
            (Move, ..) => return Err("Move requires file_id and null text"),
            (SaveScratch, ..) => return Err("Save scratch requires null file_id and null text"),
        };
        Ok(Action::FileOperation(operation))
    }

    pub(super) fn create_scratch(&self, args: CreateScratch) -> ToolResult<Action> {
        if args.text.trim().is_empty() {
            return Err("Empty draft");
        }
        Ok(Action::Scratch(args.text))
    }

    pub(super) fn propose_edits(&self, args: ProposeEdits) -> ToolResult<Action> {
        let (edits, reasons) =
            Self::prepare_edits(&self.active.text, &self.scopes, self.selected, args)?;
        Ok(Action::Edits { edits, reasons })
    }

    fn prepare_edits(
        text: &str,
        scopes: &[Range<usize>],
        selected: bool,
        args: ProposeEdits,
    ) -> ToolResult<(Vec<ProposedEdit>, Vec<String>)> {
        if args.changes.is_empty()
            || args.changes.iter().any(|c| c.edits.is_empty())
            || args.changes.iter().map(|c| c.edits.len()).sum::<usize>() > 100
        {
            return Err("Expected nonempty change sets with 1 to 100 edits in total");
        }
        let lines = Lines::new(text);
        let mut edits = Vec::new();
        let mut reasons = Vec::new();
        for (set, change) in args.changes.into_iter().enumerate() {
            reasons.push(change.reason);
            for item in change.edits {
                if item.original.trim_end_matches(['\r', '\n']).contains(['\r', '\n']) {
                    return Err("Use a separate edit for each original line");
                }
                let index = match item.selection_id {
                    Some(id) if selected && (1..=scopes.len()).contains(&id) => id - 1,
                    None if scopes.len() == 1 => 0,
                    _ if !selected => return Err("Use null selection_id without a selection"),
                    _ => {
                        return Err(
                            "Use a selection_id from read_selection, or null without a selection",
                        );
                    }
                };
                let scope = &scopes[index];
                let range = lines.locate(&item, scope)?;
                if text[scope.clone()][range.clone()] == item.replacement {
                    return Err("Unchanged passage");
                }
                edits.push(ProposedEdit {
                    scope: index,
                    range,
                    replacement: item.replacement,
                    set,
                });
            }
        }
        edits.sort_by_key(|e| (e.scope, e.range.start));
        if edits.array_windows().any(|[a, b]| {
            a.scope == b.scope && (a.range.end > b.range.start || a.range.start == b.range.start)
        }) {
            return Err("Overlapping changes");
        }
        Ok((edits, reasons))
    }

    pub(super) fn project_changes(text: &str, args: ProposeEdits) -> ToolResult<Vec<ChangeSet>> {
        let scope = 0..text.len();
        let (edits, reasons) = Self::prepare_edits(text, from_ref(&scope), false, args)?;
        collect_changes(text, &[Some(scope)], edits, reasons)
    }
}

impl Action {
    /// Use the target captured with this turn. The host receives absolute byte
    /// ranges for review; proposing edits never changes the buffer directly.
    pub fn apply(
        self,
        target: &Target,
        session: &mut Session,
        propose: impl FnOnce(&mut Editor, Vec<ChangeSet>) -> ToolResult<()>,
    ) -> ToolResult<Receipt> {
        if matches!(self, Action::Scratch(_) | Action::Open(_))
            && (target.project.as_deref() != session.project_root()
                || !session.tabs.iter().any(|editor| target.matches_tab(editor)))
        {
            return Err("Original tab is no longer in the active workspace.");
        }
        match self {
            Action::ProjectEdits(_) => Err("Project review requires the graphical editor"),
            Action::FileOperation(_) => Err("File confirmation requires the graphical editor"),
            Action::ShowSearch(_) => Err("The Search panel requires a focused chat"),
            Action::VcsDiff | Action::CommitMessage(_) => Err("Commit confirmation is unavailable"),
            Action::Open(id) => {
                let panes = session.panes;
                let result = session.open_archived(&id).map(|()| {
                    let editor = session.active();
                    let title = editor.title();
                    if editor.persistent_document_id() == Some(&id) {
                        Receipt::Opened(title)
                    } else {
                        Receipt::Created(title)
                    }
                });
                session.panes = panes;
                result.map_err(|_| "Could not reopen this document.")
            }
            Action::Scratch(text) => Ok(Receipt::Created(session.background_scratch(&text))),
            Action::Edits { edits, reasons } => {
                let Some(editor) = session
                    .all_tabs_mut()
                    .find(|e| *e.buffer.document_id() == target.document)
                else {
                    return Err("Tab closed. No edit proposed.");
                };
                let scopes = target.scopes.borrow();
                let text = editor.buffer.text();
                if scopes.iter().zip(target.original.iter()).any(|(live, original)| {
                    live.as_ref().and_then(|r| text.get(r.clone()))
                        != Some(&target.snapshot[original.clone()])
                }) {
                    return Err("Text changed. A new turn is needed to read the updated draft.");
                }
                let proposal = collect_changes(text, &scopes, edits, reasons)?;
                drop(scopes);
                let count = proposal.len();
                propose(editor, proposal)?;
                Ok(Receipt::Proposed(count))
            }
        }
    }
}

fn collect_changes(
    text: &str,
    scopes: &[Option<Range<usize>>],
    edits: Vec<ProposedEdit>,
    reasons: Vec<String>,
) -> ToolResult<Vec<ChangeSet>> {
    let boundary = |at| GraphemeCursor::new(at, text.len(), true).is_boundary(text, 0) == Ok(true);
    let mut proposal: Vec<_> = reasons
        .into_iter()
        .map(|reason| ChangeSet { reason, edits: Vec::new() })
        .collect();
    let mut last_start = None;
    for ProposedEdit { scope, range, replacement, set } in edits {
        let scope = scopes
            .get(scope)
            .and_then(Option::as_ref)
            .ok_or("Outside selection")?;
        if text[scope.clone()].get(range.clone()).is_none() {
            return Err("Outside selection");
        }
        let range = scope.start + range.start..scope.start + range.end;
        if !boundary(range.start) || !boundary(range.end) {
            return Err("Edit would split a character. Include the full grapheme.");
        }
        // Removing a gap can bring two insertion points together.
        if last_start == Some(range.start) {
            return Err("Overlapping changes");
        }
        last_start = Some(range.start);
        proposal[set].edits.push((range, replacement));
    }
    proposal.sort_by_key(|change| change.edits[0].0.start);
    Ok(proposal)
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::fs::create_dir;
    #[cfg(test)]
    use std::fs::create_dir_all;
    #[cfg(test)]
    use std::fs::write;
    #[cfg(all(test, unix))]
    use std::os::unix::fs::symlink;
    #[cfg(test)]
    use std::path::MAIN_SEPARATOR_STR;
    #[cfg(test)]
    use std::path::Path;

    #[cfg(test)]
    use tempfile::tempdir;
    use untitled_app::editor::Mode;
    #[cfg(test)]
    use untitled_store::chat::path;
    #[cfg(test)]
    use untitled_store::revision_uuid;

    use super::*;

    impl Document {
        fn call(&mut self, name: &str, args: &Value) -> Value {
            self.invoke(name, args, |_| panic!("unexpected action for {name}"))
        }
    }

    fn draft() -> Session {
        let mut session = Session::default();
        session.add(None).unwrap();
        session.active().replace(0, 0, "雨と雨");
        session.active().set_external_selection(6..9);
        session
    }

    fn selected_matches() -> Session {
        let mut session = draft();
        let editor = session.active();
        editor.set_external_selection(0..9);
        editor.set_mode(Mode::Normal);
        editor.cmd = "雨".into();
        editor.select_matches(Mode::Pattern);
        session
    }

    #[test]
    fn main_chat_offers_vcs_tools_with_or_without_a_selection() {
        let mut session = draft();
        for range in [0..0, 0..3] {
            session.active().set_external_selection(range);
            let (_, doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
            let tools = doc.tools();
            assert!(tools.iter().any(|t| t.name == "read_vcs_diff"));
            assert!(tools.iter().any(|t| t.name == "propose_commit"));
        }
    }

    #[test]
    fn selections_exclude_gaps_and_track_identical_passages_independently() {
        let mut session = selected_matches();
        let (target, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        session.active().set_external_selection(3..3);
        session.active().replace(3, 6, "のち");
        assert_eq!(
            doc.call("read_selection", &json!({})),
            json!({
                "selections": [
                    {"selection_id":1,"start_line":1,"end_line":1,"text":"雨"},
                    {"selection_id":2,"start_line":1,"end_line":1,"text":"雨"}
                ], "next_cursor":null
            })
        );
        let first = json!({"reason":"朝","edits":[{"operation":"replace","selection_id":1,"original":"雨","replacement":"雪"}]});
        let second = json!({"reason":"夜","edits":[{"operation":"replace","selection_id":2,"original":"雨","replacement":"霧"}]});
        for (key, value) in [
            ("selection_id", Value::Null),
            ("selection_id", json!(3)),
            ("original", json!("と")),
            ("original", json!("雨と雨")),
        ] {
            let mut invalid = second.clone();
            invalid["edits"][0][key] = value;
            assert!(
                doc.call("propose_edits", &json!({"changes":[first,invalid]}))["error"].is_string()
            );
        }
        let args = json!({"changes":[second,first]});
        let result = doc.invoke("propose_edits", &args, |action| {
            action.apply(&target, &mut session, |editor, edits| {
                assert_eq!(editor.buffer.text(), "雨のち雨");
                assert_eq!(
                    edits,
                    [
                        ChangeSet {
                            reason: "朝".into(),
                            edits: vec![(0..3, "雪".into())]
                        },
                        ChangeSet {
                            reason: "夜".into(),
                            edits: vec![(9..12, "霧".into())]
                        },
                    ]
                );
                Ok(())
            })
        });
        assert_eq!(result, json!({"proposed":2}));
    }

    #[test]
    fn changing_another_selection_invalidates_the_turn() {
        let mut session = selected_matches();
        let editor = session.active();
        let (target, mut doc) = Document::capture(editor, PathBuf::new(), 1);
        editor.set_external_selection(3..3);
        editor.replace(6, 9, "風");
        assert_eq!(editor.buffer.text(), "雨と風");
        let args = json!({"changes":[{"reason":"朝","edits":[{"operation":"replace","selection_id":1,"original":"雨","replacement":"雪"}]}]});
        let result = doc.dispatch("propose_edits", &args, |action| {
            action.apply(&target, &mut session, |_, _| panic!("stale proposal"))
        });
        assert!(result.is_err_and(|error| error.contains("Text changed")));
    }

    #[test]
    fn proposal_cannot_split_a_combining_character() {
        let mut session = Session::default();
        session.add(None).unwrap();
        session.active().replace(0, 0, "か\u{3099}");
        let (target, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        let args = json!({"changes":[{"reason":"修正","edits":[{"operation":"replace","original":"か","replacement":"き"}]}]});
        let result = doc.dispatch("propose_edits", &args, |action| {
            action.apply(&target, &mut session, |_, _| panic!("invalid proposal"))
        });
        assert!(result.is_err_and(|error| error.contains("grapheme")));
    }

    #[test]
    fn invalid_arguments_never_reach_the_gui_or_consume_the_action() {
        let mut session = draft();
        let (_, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        let edit = json!({"operation":"replace", "original":"雨", "replacement":"雪",
            "start_line":null, "end_line":null});
        for (key, value) in
            [("operation", json!("overwrite")), ("extra", json!(true)), ("start_line", json!("1"))]
        {
            let mut invalid = edit.clone();
            invalid[key] = value;
            let args = json!({"changes":[{"reason":"天候","edits":[invalid]}]});
            assert!(doc.call("propose_edits", &args)["error"].is_string());
        }
        let args = json!({"changes":[{"reason":"天候","edits":[edit]}]});
        assert_eq!(
            doc.invoke("propose_edits", &args, |_| Err("Tab closed")),
            json!({"error":"Tab closed"})
        );
        assert_eq!(
            doc.invoke("propose_edits", &args, |_| Ok(Receipt::Proposed(1))),
            json!({"proposed":1})
        );
        assert!(doc.call("create_scratch", &json!({"text":"案"}))["error"].is_string());
    }

    #[test]
    fn unified_search_pages_project_and_scratch_snapshots_independently() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("session.sqlite");
        let mut session = Session::open_locked(&db, vec![], |_| {}).unwrap();
        let root = dir.path().join("project");
        create_dir(&root).unwrap();
        for i in 0..20 {
            write(root.join(format!("file{i}")), "晴").unwrap();
        }
        write(root.join("last"), "雨の日").unwrap();
        write(root.join(".hidden"), "雨の秘密").unwrap();
        session.open_folder(&root).unwrap();
        session.add(None).unwrap();
        session.active().replace(0, 0, &"雨\n".repeat(21));
        let id = session.active().persistent_document_id().unwrap().to_owned();
        session.persist(&db).unwrap();
        session.add(None).unwrap();
        session.active().ghosttext_connected = true;
        session.active().replace(0, 0, "雨の秘密");
        session.add(None).unwrap();
        session.active().replace(0, 0, "雨の今");
        let (_, mut doc) = Document::capture_tabs(&mut session, db, 1);
        session.active().replace(0, 3, "晴");
        let first = doc.call("search", &json!({"query":"雨"}));
        assert_eq!(first["tabs"]["results"][0]["excerpt"], "雨の今");
        assert_eq!(first["tabs"]["results"][1]["document_id"], id);
        assert_eq!(first["history"]["results"][0]["document_id"], id);
        let current = &first["tabs"]["results"][0]["uri"];
        assert_eq!(doc.call("read_uri", &json!({"uri":current}))["text"], "雨の今");
        let revision = &first["history"]["results"][0];
        let uuid = revision_uuid(&doc.history, &id, 1).unwrap();
        assert_eq!(revision["uri"], format!("untitled://doc/{id}/rev/{uuid}#L1"));
        assert_eq!(doc.call("read_uri", &json!({"uri":revision["uri"]}))["text"], "雨\n");
        let old = format!("untitled://doc/{id}/rev/1#L1");
        assert_eq!(doc.call("read_uri", &json!({"uri":old}))["text"], "雨\n");
        let range = format!("untitled://doc/{id}#L2-L3");
        assert_eq!(doc.call("read_uri", &json!({"uri":range}))["text"], "雨\n雨\n");
        assert_eq!(first["project"]["results"], json!([]));
        for source in ["tabs", "project"] {
            let cursor = &first[source]["next_cursor"];
            assert_eq!(cursor, 20);
            let page = doc.call("search", &json!({"query":"雨", "source":source, "cursor":cursor}));
            assert_eq!(page.as_object().unwrap().len(), 1);
            assert_eq!(page[source]["next_cursor"], Value::Null);
            let results = page[source]["results"].as_array().unwrap();
            if source == "tabs" {
                assert_eq!(results.len(), 2);
                assert_eq!(results[1]["line"], 21);
                assert_eq!(results[1]["uri"], format!("untitled://doc/{id}#L21"));
            } else {
                assert_eq!(results.len(), 1);
                assert_eq!(results[0]["path"], "last");
                assert!(!page.to_string().contains(root.to_str().unwrap()));
                let args = json!({"uri":results[0]["uri"]});
                assert_eq!(doc.call("read_uri", &args)["text"], "雨の日");
            }
        }
    }

    #[test]
    fn unified_search_preserves_live_hits_when_other_sources_fail() {
        let dir = tempdir().unwrap();
        let mut editor = Editor::from_text("雨".into());
        let (_, mut doc) = Document::capture(&mut editor, dir.path().into(), 1);
        let result = doc.call("search", &json!({"query":"雨"}));
        assert_eq!(result["tabs"]["results"][0]["excerpt"], "雨");
        assert!(result["history"]["error"].is_string());
        assert!(result["conversations"]["error"].is_string());
        assert!(result.get("project").is_none());
        for args in [json!({"query":" "}), json!({"query":"雨", "cursor":1})] {
            assert!(doc.call("search", &args)["error"].is_string());
        }
    }

    #[test]
    fn file_proposals_require_a_project_and_consume_one_action_only_on_delivery() {
        let name = "propose_file_operations";
        let create = json!({"operation":"create","path":"new.md","file_id":null,"text":"雨"});
        let (_, mut local) = Document::capture_tabs(&mut draft(), PathBuf::new(), 1);
        assert!(local.tools().iter().all(|t| t.name != name));
        assert!(local.call(name, &create)["error"].is_string());

        let dir = tempdir().unwrap();
        let mut session = Session::default();
        session.open_folder(dir.path()).unwrap();
        let (target, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        assert!(doc.tools().iter().any(|t| t.name == name));
        for invalid in [
            json!({"operation":"create","path":"new.md"}),
            json!({"operation":"create","path":"new.md","text":"x","file_id":"a"}),
            json!({"operation":"move","path":"new.md","file_id":"a"}),
            json!({"operation":"save_scratch","path":"new.md","text":"x"}),
            json!({"operations":[create,create]}),
        ] {
            assert!(doc.call(name, &invalid)["error"].is_string());
        }
        assert!(
            doc.dispatch(name, &create, |action| {
                action.apply(&target, &mut session, |_, _| unreachable!())
            })
            .is_err()
        );
        let result = doc.invoke(name, &create, |action| {
            let Action::FileOperation(FileOperation::Create { path, text }) = action else {
                panic!()
            };
            assert_eq!(path, "new.md");
            assert_eq!(text, "雨");
            Ok(Receipt::Pending)
        });
        assert_eq!(result, "pending");
        assert!(doc.call(name, &create)["error"].is_string());
        assert!(!dir.path().join("new.md").exists());
    }

    #[test]
    fn file_proposals_use_only_issued_move_sources_and_the_active_scratch_snapshot() {
        let name = "propose_file_operations";
        let dir = tempdir().unwrap();
        let source = dir.path().join("old.md");
        write(&source, "one\ntwo").unwrap();
        let mut session = Session::default();
        session.open_folder(dir.path()).unwrap();
        session.add(Some(source.clone())).unwrap();
        let (_, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        let save = json!({"operation":"save_scratch","path":"draft.md","file_id":null,"text":null});
        assert!(doc.call(name, &save)["error"].is_string());
        let read = doc.call("read_project_file", &json!({"path":"old.md","end_line":1}));
        let mut args =
            json!({"operation":"move","path":"new.md","file_id":read["file_id"],"text":null});
        session.active().replace(0, 3, "changed");
        let (_, mut next) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        assert!(next.call(name, &args)["error"].is_string());
        args["text"] = json!("substitute");
        assert!(doc.call(name, &args)["error"].is_string());
        args["text"] = Value::Null;
        let result = doc.invoke(name, &args, |action| {
            let Action::FileOperation(FileOperation::Move { from, path, text }) = action else {
                panic!()
            };
            assert_eq!(from, "old.md");
            assert_eq!(path, "new.md");
            assert_eq!(*text, "one\ntwo");
            Ok(Receipt::Pending)
        });
        assert_eq!(result, "pending");

        session.add(None).unwrap();
        session.active().replace(0, 0, "draft");
        let (_, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        session.active().replace(0, 5, "changed");
        session.active().ghosttext_connected = true;
        let (_, mut ghost) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        assert!(ghost.call(name, &save)["error"].is_string());
        let result = doc.invoke(name, &save, |action| {
            let Action::FileOperation(FileOperation::SaveScratch { path, text }) = action else {
                panic!()
            };
            assert_eq!(path, "draft.md");
            assert_eq!(*text, "draft");
            Ok(Receipt::Pending)
        });
        assert_eq!(result, "pending");
    }

    #[test]
    fn project_review_requires_issued_ids_and_commits_ranges_only_after_delivery() {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(root.join("a"), "e\u{301}雨\n雪").unwrap();
        write(root.join("b"), "風").unwrap();
        let mut session = Session::default();
        let propose = "propose_multi_file_edits";
        let (_, local) = Document::capture_tabs(&mut draft(), PathBuf::new(), 1);
        assert!(local.tools().iter().all(|t| t.name != propose));
        assert!(local.tools().iter().any(|t| t.name == "propose_edits"));
        session.open_folder(&root).unwrap();
        let (target, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        let read = "read_project_file";
        let path = json!({"path":"a"});
        let manuscript =
            Document::manuscript(&root, &root.join("a"), "draft".into(), vec![]).unwrap();
        for (document, limit, snapshot) in [
            (&manuscript, "100 edits per turn", "Only the active manuscript"),
            (&doc, "100 edits per call", "Open tabs"),
        ] {
            let tools = document.tools();
            for (name, expected) in [(propose, limit), (read, snapshot)] {
                let tool = tools.iter().find(|t| t.name == name).unwrap();
                assert!(tool.description.as_deref().unwrap().contains(expected));
            }
        }
        assert!(doc.tools().iter().any(|t| t.name == "propose_edits"));
        assert!(doc.call("propose_edits", &json!({"changes":[]}))["error"].is_string());
        let uri = Uri::project(&root, "a".as_ref()).to_string();
        assert!(doc.call("read_uri", &json!({"uri":uri})).get("file_id").is_none());
        let file = |id: &Value, original: &str| {
            json!({"file_id":id,"changes":[{
                "reason":"tone", "edits":[{"operation":"replace","original":original,"replacement":"晴"}]
            }]})
        };
        let a = doc.call(read, &path);
        let b = doc.call(read, &json!({"path":"b"}));
        let id = &a["file_id"];
        assert!(id.is_string());
        write(root.join("a"), "changed").unwrap();
        assert_eq!(doc.call(read, &path), a);
        let rain = file(id, "雨");
        let wind = file(&b["file_id"], "風");
        for bad in [file(&json!("a"), "雨"), file(id, "e"), rain.clone()] {
            assert!(doc.call(propose, &json!({"files":[rain,bad]}))["error"].is_string());
        }
        let batch = json!({"files":[rain,wind]});
        assert!(
            doc.dispatch(propose, &batch, |action| action.apply(
                &target,
                &mut session,
                |_, _| unreachable!()
            ))
            .is_err()
        );
        let receipt = doc.invoke(propose, &batch, |action| {
            let Action::ProjectEdits(files) = action else { panic!() };
            assert_eq!(files.len(), 2);
            assert_eq!(files[0].path, root.join("a"));
            assert_eq!(*files[0].text, "e\u{301}雨\n雪");
            assert_eq!(files[0].changes[0].edits, [(3..6, "晴".to_string())]);
            assert_eq!(files[1].path, root.join("b"));
            Ok(Receipt::Proposed(2))
        });
        assert_eq!(receipt, json!({"proposed":2}));
        assert!(doc.call(propose, &batch)["error"].is_string());
        let more = json!({"files":[file(id,"雪")]});
        assert_eq!(doc.invoke(propose, &more, |_| Ok(Receipt::Proposed(1))), json!({"proposed":1}));
    }

    #[test]
    fn project_search_and_read_share_filters_and_prefer_snapshots() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("project");
        let relative = PathBuf::from("notes").join("open");
        create_dir_all(root.join("notes")).unwrap();
        write(root.join(&relative), "disk").unwrap();
        write(root.join(".gitignore"), "ignored\n!.hidden\n").unwrap();
        write(root.join(".ignore"), "ignored2\n").unwrap();
        for name in ["ignored", "ignored2", ".hidden", "../external"] {
            write(root.join(name), "secret").unwrap();
        }
        write(root.join("binary"), b"secret\0").unwrap();
        write(root.join("invalid"), [0xff]).unwrap();
        write(root.join("big"), vec![b'x'; 2 * 1024 * 1024 + 1]).unwrap();
        #[cfg(unix)]
        symlink("../external", root.join("link")).unwrap();
        let mut session = Session::default();
        session.open_folder(&root).unwrap();
        let root = session.project_root().unwrap().to_owned();
        session.add(Some(root.join(&relative))).unwrap();
        session.active().set_mode(Mode::Insert);
        session.active().set_external_selection(0..4);
        session.active().replace(0, 4, "雨の日");
        let (_, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        assert!(doc.tools().iter().any(|tool| tool.name == "search_project"));
        session.active().replace(0, 3, "晴");
        write(root.join("unopened"), "一\n雨の夜\n三").unwrap();
        let count = session.tabs.len();
        assert_eq!(
            doc.call("search_project", &json!({"query":null}))["results"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let open = Uri::project(&root, &relative);
        let unopened = Uri::project(&root, "unopened".as_ref());
        let hits = doc.call("search_project", &json!({"query":"雨"}));
        assert_eq!(
            hits["results"],
            json!([
                {"path":relative, "line":1, "excerpt":"雨の日", "uri":format!("{open}#L1")},
                {"path":"unopened", "line":2, "excerpt":"雨の夜", "uri":format!("{unopened}#L2")}
            ])
        );
        let args = json!({"uri":hits["results"][0]["uri"]});
        assert_eq!(doc.call("read_uri", &args)["text"], "雨の日");
        let other = Uri::project(dir.path(), &relative).to_string();
        assert!(doc.call("read_uri", &json!({"uri":other}))["error"].is_string());
        assert_eq!(doc.call("read_project_file", &json!({"path":relative}))["text"], "雨の日");
        let file = Uri::File(root.join(&relative)).to_string();
        assert_eq!(doc.call("read_uri", &json!({"uri":file}))["text"], "雨の日");
        let line = Uri::Lines(Box::new(Uri::File(root.join("unopened"))), 2, 2).to_string();
        assert_eq!(doc.call("read_uri", &json!({"uri":line}))["text"], "雨の夜\n");
        for name in
            ["ignored", "ignored2", ".hidden", "../external", "binary", "invalid", "big", "link"]
        {
            for uri in [Uri::File(root.join(name)), Uri::project(&root, name.as_ref())] {
                let result = doc.call("read_uri", &json!({"uri":uri.to_string()}));
                assert!(result["error"].is_string(), "{name}");
            }
        }
        assert_eq!(
            doc.call("read_project_file", &json!({"path":"unopened","start_line":2,"end_line":2}))
                ["text"],
            "雨の夜\n"
        );
        assert!(crate::valid_project_file(&root, &root.join("unopened")));
        for name in [
            "ignored",
            "ignored2",
            ".hidden",
            "../external",
            "binary",
            "invalid",
            "big",
            "link",
            "notes/../unopened",
            root.join("unopened").to_str().unwrap(),
        ] {
            if !Path::new(name).is_absolute() {
                // Joining onto a verbatim Windows root would resolve `..` before validation.
                let mut candidate = root.clone();
                for part in name.split('/') {
                    candidate.as_mut_os_string().push(MAIN_SEPARATOR_STR);
                    candidate.as_mut_os_string().push(part);
                }
                assert!(!crate::valid_project_file(&root, &candidate), "{name}");
            }
            assert!(
                doc.call("read_project_file", &json!({"path":name}))["error"].is_string(),
                "{name}"
            );
        }
        assert_eq!(session.tabs.len(), count);
    }

    #[test]
    fn saved_research_is_parent_only_scoped_and_paginated() {
        use untitled_store::chat::{
            Citation, Message, ResearchOutcome, ResearchRecord, Role, Store, Thread,
        };
        let dir = tempdir().unwrap();
        let db = dir.path().join("session.sqlite");
        let mut session = Session::open_locked(&db, vec![], |_| {}).unwrap();
        let mut store = Store::open(&path(&db)).unwrap();
        let mut thread = Thread {
            document: session.conversation_scope(),
            messages: vec![Message::new(Role::User, "prompt")],
            ..Default::default()
        };
        let reports = (1..=21)
            .map(|attempt| ResearchRecord {
                attempt,
                id: format!("agent-{attempt}"),
                task: "investigate".into(),
                web: true,
                forked: false,
                start: 10,
                finish: Some(11),
                sources: vec!["source".into()],
                citations: vec![Citation {
                    title: "資料".into(),
                    url: "https://example.org".into(),
                }],
                outcome: ResearchOutcome::Report(format!("{}end", "雨".repeat(8192))),
                delivered: true,
            })
            .collect();
        thread.research.insert(0, reports);
        store.save_with_research(&mut thread, &[0]).unwrap();
        let (_, mut doc) = Document::capture_tabs(&mut session, db.clone(), thread.id);
        for name in ["list_research", "read_research"] {
            assert!(doc.tools().iter().any(|t| t.name == name));
            assert!(!Document::is_read(name));
        }
        let first = doc.call("list_research", &json!({}));
        assert_eq!(first["results"].as_array().unwrap().len(), 20);
        assert!(!first.to_string().contains(['雨', '資']));
        let last = doc.call("list_research", &json!({"cursor": first["next_cursor"]}));
        assert_eq!(last["results"].as_array().unwrap().len(), 1);
        assert!(last["next_cursor"].is_null());
        let mut args = json!({"research_id": last["results"][0]["research_id"]});
        let page = doc.call("read_research", &args);
        assert_eq!(page["task"], "investigate");
        assert_eq!(page["report"], "雨".repeat(8192));
        assert_eq!(page["sources"], json!(["source"]));
        assert_eq!(page["citations"], json!([{"title":"資料","url":"https://example.org"}]));
        args["cursor"] = page["next_cursor"].clone();
        let end = doc.call("read_research", &args);
        assert_eq!(end["report"], "end");
        assert!(end["next_cursor"].is_null());
        let mut other = Thread {
            document: thread.document.clone(),
            ..Default::default()
        };
        store.save(&mut other).unwrap();
        let (_, mut unrelated) = Document::capture_tabs(&mut session, db.clone(), other.id);
        assert!(unrelated.call("read_research", &args)["error"].is_string());
        session.add(None).unwrap();
        let (_, mut outside) = Document::capture_tabs(&mut session, db, thread.id);
        assert!(outside.call("read_research", &args)["error"].is_string());
    }

    #[test]
    fn guessed_document_and_chat_ids_cannot_escape_the_turn_scope() {
        use untitled_app::uri::RevisionRef;
        use untitled_store::chat::{Message, Role, Store, Thread};
        let dir = tempdir().unwrap();
        let db = dir.path().join("session.sqlite");
        let mut session = Session::open_locked(&db, vec![], |_| {}).unwrap();
        let mut store = Store::open(&path(&db)).unwrap();
        session.active().replace(0, 0, "secret");
        let outside = session.conversation_scope().unwrap();
        let mut foreign = Thread {
            document: Some(outside.clone()),
            messages: vec![Message::new(Role::User, "secret")],
            ..Default::default()
        };
        store.save(&mut foreign).unwrap();
        session.persist(&db).unwrap();
        let uuid = revision_uuid(&db, &outside, 1).unwrap();
        let root = dir.path().join("project");
        create_dir(&root).unwrap();
        for project in [false, true] {
            if project {
                session.open_folder(&root).unwrap();
            }
            session.add(None).unwrap();
            let mut past = Thread {
                document: session.conversation_scope(),
                messages: vec![Message::new(Role::User, "secret in scope")],
                ..Default::default()
            };
            store.save(&mut past).unwrap();
            let (_, mut doc) = Document::capture_tabs(&mut session, db.clone(), foreign.id);
            assert_eq!(doc.tools().iter().any(|t| t.name == "search_project"), project);
            if !project {
                assert!(doc.call("search_project", &json!({}))["error"].is_string());
            }
            let list = doc.call("list_documents", &json!({}));
            assert_eq!(list["results"].as_array().unwrap().len(), 1);
            assert_eq!(
                doc.call("search_history", &json!({"query":"secret"}))["results"],
                json!([])
            );
            for (name, args) in [
                ("read_document", json!({"document_id":outside})),
                ("open_document", json!({"document_id":outside})),
                ("list_revisions", json!({"document_id":outside})),
                ("read_revision", json!({"document_id":outside,"revision":1})),
                ("restore_revision", json!({"document_id":outside,"revision":1})),
                ("diff_revisions", json!({"document_id":outside,"from":0,"to":1})),
                ("search_conversations", json!({"query":"secret","scope":"lineage"})),
            ] {
                assert!(doc.call(name, &args)["error"].is_string(), "{name}");
            }
            let (_, mut doc) = Document::capture_tabs(&mut session, db.clone(), 999);
            let hits = doc.call("search_conversations", &json!({"query":"secret","scope":"all"}));
            assert_eq!(hits["results"].as_array().unwrap().len(), 1);
            assert_eq!(hits["results"][0]["conversation_id"], past.id);
            let unified = doc.call("search", &json!({"query":"secret"}));
            assert_eq!(unified["conversations"], hits);
            let uri = &hits["results"][0]["uri"];
            assert_eq!(uri, &format!("untitled://chat/{}/msg/1", past.id));
            let read = doc.call("read_uri", &json!({"uri":uri}));
            assert_eq!(read["messages"][0]["text"], "secret in scope");
            let chat = Uri::Chat(past.id, None).to_string();
            assert_eq!(doc.call("read_uri", &json!({"uri":chat})), read);
            for denied in [
                Uri::Doc(outside.clone(), None),
                Uri::Doc(outside.clone(), Some(RevisionRef::Local(1))),
                Uri::Doc(outside.clone(), Some(RevisionRef::Uuid(uuid))),
                Uri::Chat(foreign.id, Some(0)),
                Uri::Chat(foreign.id, None),
                Uri::File(db.clone()),
            ] {
                let result = doc.call("read_uri", &json!({"uri":denied.to_string()}));
                assert!(result["error"].is_string());
            }
            for source in ["tabs", "history"] {
                assert_eq!(unified[source], json!({"results":[], "next_cursor":null}));
            }
            let mut args = json!({"conversation_id":foreign.id,"position":0,"context":0});
            assert!(doc.call("read_conversation", &args)["error"].is_string());
            args["conversation_id"] = json!(past.id);
            assert_eq!(
                doc.call("read_conversation", &args)["messages"][0]["text"],
                "secret in scope"
            );
        }
    }

    #[test]
    fn proposals_follow_the_original_tab_but_scratch_actions_do_not_change_workspaces() {
        let dir = tempdir().unwrap();
        let mut session = draft();
        let (target, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        session.open_folder(dir.path()).unwrap();
        let count = session.tabs.len();
        assert!(
            Action::Scratch("案".into())
                .apply(&target, &mut session, |_, _| panic!())
                .is_err()
        );
        let args = json!({"changes":[{"reason":"朝","edits":[{"operation":"replace","selection_id":1,"original":"雨","replacement":"雪"}]}]});
        let result = doc.invoke("propose_edits", &args, |action| {
            action.apply(&target, &mut session, |editor, _| {
                assert!(target.matches_tab(editor));
                Ok(())
            })
        });
        assert_eq!(result, json!({"proposed":1}));
        assert_eq!(session.tabs.len(), count);
        assert!(session.project_root().is_some());
    }

    #[test]
    fn read_another_tab_at_send_time_without_changing_the_edit_target() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("session.sqlite");
        let mut session = Session::restore(&db).unwrap();
        session.open_folder(dir.path()).unwrap();
        session.new_scratch();
        let i = session.panes.active();
        session.active().replace(0, 0, "保存済み");
        session.persist(&db).unwrap();
        session.add(None).unwrap();
        session.active().replace(0, 0, "現稿");
        session.tabs[i].replace(0, 0, "別案\n未保存\n");
        let (_, mut doc) = Document::capture_tabs(&mut session, db, 1);
        session.tabs[i].replace(0, 0, "送信後\n");
        let list = doc.call("list_documents", &json!({}));
        let rows = list["results"].as_array().unwrap();
        assert_eq!(rows.len(), session.tabs.len());
        assert!(
            rows.iter()
                .any(|row| row["active"] == true && row["current"].is_null())
        );
        let tab = list["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| {
                row["active"] == false
                    && row["closed"] == false
                    && row["document_id"] == session.tabs[i].persistent_document_id().unwrap()
            })
            .unwrap();
        assert_eq!(
            doc.call(
                "read_document",
                &json!({"document_id":tab["document_id"],"start_line":2,"end_line":2})
            )["text"],
            "未保存\n"
        );
        assert_eq!(doc.call("read_document", &json!({"document_id":null}))["text"], "現稿");
        assert!(doc.call("read_document", &json!({"document_id":"missing"}))["error"].is_string());
        assert!(
            doc.call(
                "propose_edits",
                &json!({"changes":[{"reason":"推敲","edits":[{"operation":"replace","original":"別案","replacement":"差替"}]}]})
            )["error"]
                .is_string()
        );
    }

    #[test]
    fn ambiguous_edit_is_rejected_and_scratch_preserves_focus() {
        let mut session = draft();
        let panes = session.panes;
        session.active().set_external_selection(0..0);
        let (target, mut doc) = Document::capture(session.active(), PathBuf::new(), 1);
        assert!(
            doc.call(
                "propose_edits",
                &json!({"changes":[{"reason":"天候","edits":[{"operation":"replace","original":"雨","replacement":"雪"}]}]})
            )["error"]
                .is_string()
        );
        let result = doc.invoke("create_scratch", &json!({"text":"別案"}), |action| {
            action.apply(&target, &mut session, |_, _| panic!())
        });
        assert_eq!(result["created"], session.tabs.last().unwrap().title());
        assert!(doc.call("create_scratch", &json!({"text":"別案2"}))["error"].is_string());
        assert_eq!(session.panes, panes);
        assert_eq!(session.active().buffer.text(), "雨と雨");
        assert_eq!(session.tabs.last().unwrap().buffer.text(), "別案");
    }

    #[test]
    fn outline_excludes_fenced_examples() {
        let mut editor = Editor::from_text("# 雨\n\n```\n# code\n```\n\n春\n---\n".into());
        let (_, mut doc) = Document::capture(&mut editor, PathBuf::new(), 1);
        assert_eq!(
            doc.call("get_outline", &json!({}))["headings"],
            json!([{"line":1,"level":1,"text":"# 雨"},{"line":7,"level":2,"text":"春\n---"}])
        );
        assert_eq!(
            doc.call("find", &json!({"query":"雨","context":0}))["matches"],
            json!([{"line":1,"text":"# 雨\n","truncated":false}])
        );
    }

    #[test]
    fn proposals_require_line_edits_and_limit_the_whole_batch() {
        let text = (0..101).map(|i| format!("行{i}。\n")).collect::<String>();
        let mut editor = Editor::from_text(text);
        let (_, mut doc) = Document::capture(&mut editor, PathBuf::new(), 1);
        let edit =
            |original: &str| json!({"operation":"replace","original":original,"replacement":"新"});
        let mut changes: Vec<_> = (0..100)
            .map(|i| json!({"reason":"校正","edits":[edit(&format!("行{i}。"))]}))
            .collect();
        for invalid in
            [json!([]), json!([edit("行0。\n行1。")]), json!([edit("行0。"), edit("行100。")])]
        {
            let mut batch = changes.clone();
            batch[0]["edits"] = invalid;
            assert!(doc.call("propose_edits", &json!({"changes":batch}))["error"].is_string());
        }
        changes[0]["edits"] = json!([edit("行0。\n")]);
        let result = doc.invoke("propose_edits", &json!({"changes":changes}), |action| {
            let Action::Edits { reasons, .. } = action else { panic!() };
            Ok(Receipt::Proposed(reasons.len()))
        });
        assert_eq!(result["proposed"], 100);
    }

    #[test]
    fn batch_is_atomic_and_line_bounds_disambiguate() {
        let mut editor = Editor::from_text("雨\n雨\n雪".into());
        let (_, mut doc) = Document::capture(&mut editor, PathBuf::new(), 1);
        let rain = json!({"reason":"朝","edits":[{"operation":"replace","original":"雨","replacement":"霧","start_line":2,"end_line":2}]});
        let snow = json!({"reason":"朝","edits":[{"operation":"replace","original":"雪","replacement":"霜"}]});
        assert!(doc.call("propose_edits", &json!({"changes":[rain,rain]}))["error"].is_string());
        let result = doc.invoke("propose_edits", &json!({"changes":[snow,rain]}), |action| {
            let Action::Edits { edits, reasons } = action else { panic!() };
            assert_eq!(edits[0].range, 4..7);
            assert_eq!(edits[1].range, 8..11);
            Ok(Receipt::Proposed(reasons.len()))
        });
        assert_eq!(result["proposed"], 2);
    }

    #[test]
    fn ghosttext_history_is_searchable_and_opens_as_an_independent_copy() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("session.sqlite");
        let mut session = Session::restore(&db).unwrap();
        let file = dir.path().join("GhostText");
        write(&file, "").unwrap();
        session.add(Some(file)).unwrap();
        session.active().replace(0, 0, "雨の原稿");
        session.add(None).unwrap();
        session.active().replace(0, 0, "雨の下書き");
        session.add(None).unwrap();
        let text = (1..=21).map(|n| format!("雨{n}\n")).collect::<String>();
        session.active().ghosttext_connected = true;
        session.active().replace(0, 0, &text);
        session.persist(&db).unwrap();
        let (target, mut doc) = Document::capture(session.active(), db, 1);
        let defaults = doc.call("search_history", &json!({"query":"雨","kinds":null}));
        assert_eq!(defaults["results"], json!([]));
        assert_eq!(
            doc.call("search_history", &json!({"query":"雨","kinds":["saved"]}))["results"],
            json!([])
        );
        assert!(doc.call("search_history", &json!({"query":"雨","kinds":[]}))["error"].is_string());
        let mut query = json!({"query":"雨","kinds":["ghosttext"]});
        assert!(doc.tools().iter().any(|t| t.name == "search_history"));
        let hits = doc.call("search_history", &query);
        assert_eq!(hits["next_cursor"], 20, "{hits}");
        let hit = &hits["results"][0];
        assert_eq!(hit["kind"], "ghosttext");
        assert_eq!(
            doc.call("search_history", &json!({"query":"雨","document_id":hit["document_id"]}))["results"],
            json!([])
        );
        query["cursor"] = hits["next_cursor"].clone();
        assert_eq!(doc.call("search_history", &query)["results"][0]["excerpt"], "雨21");
        let revision = json!({"document_id":hit["document_id"],"revision":hit["revision"]});
        assert_eq!(doc.call("read_revision", &revision)["text"], text);
        assert_eq!(
            doc.call(
                "search_history",
                &json!({"query":"雨","kinds":["ghosttext","saved"],"until":"1970-01-01"})
            )["results"],
            json!([])
        );
        assert_eq!(hit["title"], "GhostText");
        session.active().replace(0, 3, "風");
        let result =
            doc.invoke("open_document", &json!({"document_id":hit["document_id"]}), |action| {
                action.apply(&target, &mut session, |_, _| panic!())
            });
        assert_eq!(result["created"], session.tabs.last().unwrap().title());
        assert!(session.active().buffer.text().starts_with('風'));
        assert_eq!(session.tabs.last().unwrap().buffer.text(), text);
        let copy = session.tabs.last().unwrap();
        assert!(!copy.ghosttext_connected && copy.ghosttext_source.is_none());
    }
}
