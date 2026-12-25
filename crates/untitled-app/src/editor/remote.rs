//! Remote tabs deliberately have no local filesystem path. Their journal and
//! unconfirmed edits use the ordinary session checkpoint, even while offline.
use std::{
    collections::{HashMap, VecDeque},
    fmt::Write as _,
    io::{Error, ErrorKind, Result},
    sync::OnceLock,
    time::{Duration, Instant},
};

#[cfg(test)]
use serde_json::{Value, from_value, json};
use untitled_network::{Event, Network, Response};
use untitled_workspace::{Arguments, Output, arguments};

mod apply;
mod args;
use args::{Args, Open, ProjectInput};
mod changes;
mod commits;
pub(super) mod conflict;
mod files;
pub mod history;
pub(super) mod image;
mod inbound;
pub mod manuscripts;
mod operation;
use operation::Op;
mod outbound;
mod responses;
mod save;
mod status;
pub use files::{ExplorerMetadata, ProjectImages};
pub use status::{NetworkAction, NetworkReport};
#[cfg(test)]
mod tests;

use super::{
    session::{Session, WorkspaceId, WorkspaceId::Remote},
    *,
};

mod turns;
pub use turns::{OwnerReview, Suggestion};
use untitled_workspace::{AssistantReply, EdReply};
type Assistant =
    fn(&Path, &Path, &Path, &str, untitled_workspace::Request) -> Result<AssistantReply>;
static ASSISTANT: OnceLock<Assistant> = OnceLock::new();

use untitled_sync::settings::Settings;
type Exchange = fn(&Path, Option<Settings>) -> Result<(Settings, bool, usize)>;
static ED_SYNC: OnceLock<Exchange> = OnceLock::new();

fn settings_digest(settings: &Settings) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(settings)?).to_string())
}

pub fn register_ed_sync(exchange: Exchange) {
    let _ = ED_SYNC.set(exchange);
}

pub struct SessionIdentity<'a>(pub &'a Path);

impl IdentityStore for SessionIdentity<'_> {
    fn load(&self) -> Result<Option<Vec<u8>>> {
        device_identity(self.0)
    }

    fn save(&self, identity: Option<Vec<u8>>) -> Result<()> {
        untitled_store::save_device_identity(self.0, identity)
    }
}

pub fn register_assistant(handler: Assistant) {
    let _ = ASSISTANT.set(handler);
}

fn connection_interrupted(error: &Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::ConnectionAborted
            | ErrorKind::ConnectionReset
            | ErrorKind::BrokenPipe
            | ErrorKind::UnexpectedEof
            | ErrorKind::WouldBlock
            | ErrorKind::TimedOut
            | ErrorKind::NotConnected
    )
}

fn write_unconfirmed(error: &Error) -> bool {
    connection_interrupted(error) || error.kind() == ErrorKind::NotFound
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Binding {
    pub path: String,
    pub workspace: WorkspaceId,
    base: String,
    #[serde(default)]
    shared: Vec<uuid::Uuid>,
    #[serde(default)]
    needs_check: bool,
}

impl Binding {
    fn read_heads(&self) -> Vec<uuid::Uuid> {
        self.shared.iter().take(2048).copied().collect()
    }

    pub(super) fn is_draft(&self) -> bool {
        self.path.starts_with("draft:")
    }
}

pub use untitled_presentation::RemoteStatus;

#[derive(Clone, PartialEq)]
pub(super) struct Project {
    pub id: WorkspaceId,
    pub recent: bool,
    root: Option<String>,
}

use std::{
    collections::{BTreeMap, HashSet},
    path::MAIN_SEPARATOR,
    sync::{Weak, mpsc, mpsc::Sender},
};

use owner::{ReadRequest, SearchSlot, valid_path};
use replica::{ScratchGuard, ScratchPlan};
use turns::Batch;
use untitled_network::IdentityStore;
use untitled_store::device_identity;
pub(super) use untitled_sync::Document;
use untitled_sync::Pages;
pub(super) use untitled_workspace::{DraftBase, Listing};

enum Prepare {
    Local(Box<dyn FnOnce() -> Result<Response> + Send>),
    Payload(Box<dyn FnOnce() -> Result<Arguments> + Send>),
    Upload(Box<dyn FnOnce() -> Result<untitled_sync::Upload> + Send>),
}

struct Call {
    peer: String,
    tool: Op,
    args: Args,
    prepare: Option<Prepare>,
    target: WorkspaceId,
    source: Option<String>,
    revision: Option<i64>,
}

impl Call {
    fn local_assistant(&self) -> bool {
        !matches!(self.target, Remote { .. })
            && matches!(self.tool, Op::Ed | Op::Commit | Op::AnswerCommit)
    }

    fn background_for(peer: &str, tool: Op, args: Args) -> Self {
        Self {
            peer: peer.into(),
            tool,
            args,
            prepare: None,
            target: WorkspaceId::Scratch,
            source: None,
            revision: None,
        }
    }

    fn background(&self) -> bool {
        matches!(
            self.tool,
            Op::Projects
                | Op::Scratch
                | Op::Ime
                | Op::ImeMerge
                | Op::EdSettings
                | Op::EdMerge
                | Op::History
                | Op::Notify
                | Op::Reload
                | Op::Relist
                | Op::Preview
        )
    }

    fn bulk_sync(&self) -> bool {
        matches!(
            self.tool,
            Op::Scratch | Op::History | Op::Reload | Op::Ime | Op::ImeMerge | Op::EdSettings | Op::EdMerge
        )
    }
}

impl<T> Session<T> {
    pub(super) fn detach_identity(&mut self) {
        self.operations.detach();
        self.sharing = None;
    }
}

impl State {
    fn next_call(&mut self, slots: usize) -> Option<Call> {
        if slots == 0 || self.queue.is_empty() {
            return None;
        }
        // Limit simultaneous graph transfers and merges. Keep the last two
        // slots free for explicit actions and incoming owner work.
        let bulk = self.pending.values().filter(|call| call.bulk_sync()).count();
        let index = self.queue.iter().position(|call| {
            if slots <= 2 {
                !call.background() || call.tool == Op::Preview
            } else {
                bulk < 2 || !call.bulk_sync()
            }
        })?;
        self.queue.remove(index)
    }
}

struct Proposal {
    document: String,
    revision: Option<i64>,
    target: WorkspaceId,
    path: String,
    action: ProposalAction,
}

enum ProposalAction {
    Edit(Box<Batch>),
    Commit { message: String, state: String },
}

// Only store the information needed for read-back. Never deserialize a write
// request or duplicate the manuscript and its revision graph in workspace JSON.
#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Operations {
    receipts: VecDeque<(String, String)>,
    #[serde(default)]
    committed: VecDeque<String>,
    pending: Vec<Intent>,
    #[serde(default)]
    feedback: Vec<turns::Feedback>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    logout_notices: VecDeque<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Intent {
    target: WorkspaceId,
    source: Option<String>,
    revision: Option<i64>,
    args: Recovery,
}

#[derive(Clone, Serialize, Deserialize)]
struct Recovery {
    project: String,
    path: String,
    receipt: String,
    #[serde(flatten)]
    write: WriteKind,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum WriteKind {
    Save {
        base: Option<String>,
        digest: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        original: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        draft: Option<DraftBase>,
    },
    Move {
        base: String,
        destination: String,
    },
    Create,
    AnswerCommit,
}

impl Intent {
    fn verification(&self) -> Option<Call> {
        let Remote { peer, .. } = &self.target else { return None };
        let tool = match self.args.write {
            WriteKind::AnswerCommit => Op::CommitStatus,
            _ => Op::Verify,
        };
        Some(Call {
            target: self.target.clone(),
            source: self.source.clone(),
            revision: self.revision,
            ..Call::background_for(
                peer,
                tool,
                Args::Pending { recovery: self.args.clone(), close: false },
            )
        })
    }
}

#[derive(Default)]
pub(super) struct State {
    ed_changed: bool,
    ed_conflicts: usize,
    pub projects: Vec<Project>,
    explorer: Option<(WorkspaceId, std::sync::Arc<[String]>)>,
    explorer_generation: i64,
    explorer_metadata: BTreeMap<String, ExplorerMetadata>,
    preview_generation: i64,
    preview: Option<(String, Arc<str>)>,
    pub(super) searches: HashMap<String, (String, SearchSlot)>,
    pickers: HashMap<String, (Weak<()>, args::Search)>,
    peers: Vec<(String, String)>,
    changes: Option<changes::Changes>,
    refresh: Option<Instant>,
    enabled: Option<bool>,
    queue: VecDeque<Call>,
    pending: HashMap<u64, Call>,
    save_after_write: HashMap<String, Weak<String>>,
    saved_tabs: VecDeque<String>,
    pub(super) pages: Pages,
    uploads: HashMap<u64, (String, untitled_workspace::Request, untitled_network::Reply)>,
    checks: HashMap<u64, (String, ReadRequest, untitled_network::Reply)>,
    saves: HashMap<u64, save::Pending>,
    commits: HashMap<u64, (String, untitled_network::Reply)>,
    commit_checkpoints: HashMap<u64, untitled_network::Reply>,
    unconfirmed: Vec<Call>,
    history_ack: HashMap<String, i64>,
    scratch_ack: HashMap<String, String>,
    ed_ack: HashMap<String, String>,
    activity: status::Activity,
    pub(super) scratch_generation: u64,
    scratch_jobs: HashMap<u64, (ScratchGuard, mpsc::Receiver<ScratchPlan>)>,
    proposal: Option<Proposal>,
    sidebar_reviews: HashMap<String, Sender<Result<OwnerReview>>>,
    sidebar_lookup: Option<(uuid::Uuid, Sender<Result<EdReply>>)>,
    turn: Option<turns::Stream>,
    conversations: VecDeque<turns::Conversation>,
    pub confirm_login: bool,
}

impl State {
    pub fn project_label(&self, id: &WorkspaceId, peer: &str, closed: Option<bool>) -> String {
        let Some(project) = self.projects.iter().find(|p| &p.id == id) else {
            return if closed == Some(true) {
                format!("Recent · Offline · {peer}")
            } else {
                format!("Offline · {peer}")
            };
        };
        let group = if closed.unwrap_or(project.recent) { "Recent" } else { "Open" };
        let label = self
            .peers
            .iter()
            .find(|(key, _)| key == peer)
            .map_or(peer, |(_, name)| name);
        format!("{group} · {label}")
    }

    fn list(&mut self, peer: &str, rows: Vec<Listing>) -> bool {
        let old = self.projects.clone();
        self.projects
            .retain(|p| !matches!(&p.id, Remote{peer:key,..} if key==peer));
        for row in rows {
            if row.id.is_empty() || row.name.is_empty() || row.name.chars().any(char::is_control) {
                continue;
            }
            let id = Remote { peer: peer.into(), project: row.id, name: row.name };
            if !self.projects.iter().any(|p| p.id == id) {
                self.projects.push(Project { id, recent: row.recent, root: row.root });
            }
        }
        self.projects.sort_by_key(|p| {
            (
                p.id.label(),
                self.peers
                    .iter()
                    .position(|(key, _)| matches!(&p.id,Remote{peer,..} if peer==key)),
            )
        });
        self.projects != old
    }
}

impl WorkspaceContext {
    fn refresh_reader(&mut self, network: &Network) -> bool {
        let reader = match &self.remote {
            Some(Binding { workspace: Remote { peer, .. }, .. }) => network.image_reader(peer),
            _ => None,
        };
        let changed = self.image_reader != reader;
        self.image_reader = reader;
        changed
    }
}

impl Session {
    fn workspace_assistant(
        &self,
        root: PathBuf,
        path: PathBuf,
    ) -> Result<
        impl FnOnce(&str, untitled_workspace::Request) -> Result<AssistantReply>
        + Send
        + 'static
        + use<>,
    > {
        let handler = ASSISTANT.get().ok_or_else(|| Error::other("Ed unavailable"))?;
        let db = self
            .sqlite_history
            .clone()
            .ok_or_else(|| Error::other("Session unavailable"))?;
        Ok(move |peer: &str, input| handler(&db, &root, &path, peer, input))
    }

    pub fn remote_status(&self, editor: &Editor) -> Option<RemoteStatus> {
        let id = editor.persistent_document_id()?;
        if let Some(intent) = self
            .operations
            .pending
            .iter()
            .find(|i| i.source.as_deref() == Some(id))
        {
            let writing =
                self.network
                    .queue
                    .iter()
                    .chain(self.network.pending.values())
                    .any(|call| {
                        matches!(call.tool, Op::Save | Op::Create | Op::Move)
                            && call.args.recovery().receipt == intent.args.receipt
                    });
            return Some(if writing { RemoteStatus::Saving } else { RemoteStatus::Unconfirmed });
        }
        let binding = editor.context.remote.as_ref()?;
        if binding.needs_check {
            return Some(RemoteStatus::NeedsCheck);
        }
        (!self.network.projects.iter().any(|p| p.id == binding.workspace))
            .then_some(RemoteStatus::Offline)
    }

    fn device_fingerprint(&self) -> Option<String> {
        let key = device_identity(self.sqlite_history.as_deref()?).ok()??;
        Some(blake3::hash(&key).to_hex().to_string())
    }

    pub fn sharing_enabled(&self) -> bool {
        self.sharing.is_some() && self.sharing == self.device_fingerprint()
    }

    pub const SHARING_SCOPE: &'static str = "Open + Recent projects, Scratch, IME learned sentences and dictionary entries, and Ed settings (peers can change AI instructions automatically)";

    pub fn take_ed_change(&mut self) -> bool {
        std::mem::take(&mut self.network.ed_changed)
    }

    pub fn ed_resolved(&mut self, remaining: usize) {
        self.network.ed_conflicts = remaining;
        self.network.refresh = None;
    }

    fn ed_exchange(&self) -> Result<(PathBuf, Exchange)> {
        if self.network.enabled != Some(true) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let root = self
            .skills_root
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_owned)
            .or_else(|| dirs::config_dir().map(|p| p.join("untitled/ed")))
            .ok_or_else(|| Error::other("No Ed directory"))?;
        Ok((root, *ED_SYNC.get().ok_or(ErrorKind::Unsupported)?))
    }

    pub fn login_network(&mut self, network: &mut Network, db: &Path) {
        if !self.sharing_enabled() && !self.network.confirm_login {
            self.network.confirm_login = true;
            self.active().msg = format!("Repeat :login-network to share {}", Self::SHARING_SCOPE);
            return;
        }
        self.confirm_network_login(network, db);
    }

    pub fn confirm_network_login(&mut self, network: &mut Network, db: &Path) {
        self.active().msg = network.login(&SessionIdentity(db));
        self.enable_sharing();
    }

    pub(super) fn enable_sharing(&mut self) {
        self.network.confirm_login = false;
        self.sharing = self.device_fingerprint();
        self.network.enabled = Some(self.sharing.is_some());
    }

    pub fn logout_network(&mut self, network: &mut Network, db: &Path) {
        self.network = State::default();
        self.detach_identity();
        self.active().msg = network.logout(&SessionIdentity(db));
        if let Err(err) = self.persist(db) {
            write!(self.active().msg, " Could not checkpoint logout: {err}").unwrap();
        }
    }

    fn initialize_sharing(&mut self) -> bool {
        if self.network.enabled.is_none() {
            let valid = self.sharing_enabled();
            if !valid {
                self.detach_identity();
                self.network.unconfirmed.clear();
            }
            self.network.enabled = Some(valid);
        }
        self.network.enabled == Some(true)
    }

    pub fn poll_network(&mut self, network: &mut Network) -> bool {
        if let Some(ime) = &mut self.ime {
            ime.poll();
        }
        let sharing = self.initialize_sharing();
        let mut changed = false;
        let mut invalidated = HashSet::new();
        for _ in 0..16 {
            let event = if sharing { network.poll() } else { network.poll_response() };
            let Some(event) = event else { break };
            match event {
                Event::Changed(peer) => {
                    invalidated.insert(peer);
                }
                Event::Peers(peers) => changed |= self.network.replace_peers(peers),
                Event::Request { peer, request, reply } => {
                    changed |= self.handle_request(network, peer, *request, reply);
                }
                Event::Response { id, result } => {
                    changed |= self.handle_response(network, id, result);
                }
            }
        }
        if sharing {
            changed |= self.refresh_network(network, &invalidated);
        }
        changed |= self.dispatch_calls(network);
        self.publish_status(network);
        self.present_manuscript() || changed
    }

    fn refresh_network(&mut self, network: &mut Network, invalidated: &HashSet<String>) -> bool {
        self.watch_changes(network);
        let periodic = self
            .network
            .refresh
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(10));
        if periodic {
            self.network.refresh = Some(Instant::now());
            self.queue_history();
        }
        if periodic || !invalidated.is_empty() {
            for (peer, _) in self.network.peers.clone() {
                if periodic || invalidated.contains(&peer) {
                    self.refresh_peer(&peer);
                }
            }
        }
        let mut changed = false;
        self.send_image_label();
        for (peer, (_, mut args)) in self
            .network
            .pickers
            .extract_if(|_, (life, _)| life.strong_count() == 0)
        {
            args.cancel = Some(true);
            self.network.queue.push_front(Call::background_for(
                &peer,
                Op::CancelSearch,
                Args::Search(args),
            ));
        }
        for editor in &mut self.tabs {
            changed |= editor.context.refresh_reader(network);
        }
        changed
    }

    pub(super) fn restore_operations(&mut self) {
        self.network
            .unconfirmed
            .extend(self.operations.pending.iter().filter_map(Intent::verification));
        self.network
            .unconfirmed
            .extend(self.operations.feedback.iter().filter_map(turns::Feedback::call));
    }

    pub(super) fn bind_remote_draft(&mut self) {
        if let workspace @ Remote { .. } = self.workspace_id().clone() {
            let e = self.active();
            let id = e
                .persistent_document_id()
                .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
            e.context.remote = Some(Binding {
                workspace,
                path: format!("draft:{id}.md"),
                base: String::new(),
                shared: Vec::new(),
                needs_check: false,
            });
        }
    }

    fn queue_history(&mut self) {
        let mut queue = Vec::new();
        for editor in self.all_tabs() {
            let Some(binding) = &editor.context.remote else { continue };
            let Remote { peer, project, .. } = &binding.workspace else { continue };
            let Some(id) = editor.persistent_document_id() else { continue };
            let publish = if binding.is_draft() {
                // Undoing back to empty still publishes a branch and redo path.
                editor.buffer.revisions.as_ref().is_some_and(|j| j.last > 0)
                    && (editor.buffer.dirty || editor.buffer.baseline.is_none())
            } else {
                editor.buffer.dirty && editor.mode() != Mode::Insert
            };
            if !publish
                || editor.has_japanese_preedit()
                || !self.network.projects.iter().any(|p| p.id == binding.workspace)
                || self.network.history_ack.get(id).copied() == editor.current_revision()
                || self
                    .network
                    .pending
                    .values()
                    .chain(&self.network.queue)
                    .any(|c| c.source.as_deref() == Some(id))
            {
                continue;
            }
            if let Ok(history) = editor.prepare_revision_snapshot(binding.shared.clone()) {
                let args = Args::History {
                    path: binding.path.clone(),
                    base: binding.base.clone(),
                };
                let project = project.clone();
                let draft = binding.is_draft().then(|| editor.buffer.snapshot());
                queue.push(Call {
                    peer: peer.clone(),
                    tool: Op::History,
                    target: binding.workspace.clone(),
                    source: Some(id.to_owned()),
                    revision: editor.current_revision(),
                    args: args.clone(),
                    prepare: Some(Prepare::Upload(Box::new(move || {
                        #[derive(Serialize)]
                        struct Upload {
                            #[serde(flatten)]
                            args: Args,
                            #[serde(skip_serializing_if = "Option::is_none")]
                            draft_text: Option<Arc<String>>,
                        }
                        let input = Upload { args, draft_text: draft };
                        let args = arguments(ProjectInput { project: &project, input })?;
                        untitled_sync::Upload::new(args).with_history(history()?)
                    }))),
                });
            }
        }
        self.network.queue.extend(queue);
    }

    pub(super) fn search_project(&mut self, query: &str) {
        if matches!(self.workspace_id(), Remote { .. })
            && !self.network.projects.iter().any(|p| &p.id == self.workspace_id())
        {
            self.active().msg = "Project offline; edits kept locally".into();
        } else if let Err(err) = self.start_global_search() {
            self.active().msg = err.to_string();
        } else if !query.is_empty() {
            let ed = self.active();
            ed.prompt_replace(0..ed.cmd.len(), query);
        }
    }

    pub(super) fn queue_search(
        &mut self,
        token: String,
        lifetime: Weak<()>,
        query: String,
        offset: usize,
    ) {
        let target = self.workspace_id().clone();
        let Remote { peer, project, .. } = &target else { return };
        let args = args::Search {
            project: project.clone(),
            query,
            offset,
            picker: token.clone(),
            cancel: None,
        };
        self.network.pickers.insert(peer.clone(), (lifetime, args.clone()));
        // Search belongs to a picker generation, not a document revision. A new
        // query need not wait for the previous page's round trip.
        self.network.queue.push_front(Call {
            source: Some(token),
            ..Call::background_for(peer, Op::Search, Args::Search(args))
        });
    }

    pub(super) fn document_command(&mut self, command: Builtin, arg: &str) -> Option<Result<()>> {
        use Builtin::*;
        if command == Write
            && let Some(path) = arg.strip_prefix("@/")
        {
            if self.workspace_id() != &WorkspaceId::Scratch
                || self.active().ghosttext_source.is_some()
                || path.is_empty()
            {
                return Some(Err(Error::other("Use :w @/chapter.md in Scratch")));
            }
            self.export_picker(path);
            return Some(Ok(()));
        }
        if !matches!(command, Ask | Review | Accept | Commit | Decline | Cancel) {
            if matches!(self.workspace_id(), Remote { .. }) {
                match command {
                    Open => return Some(self.remote_read(self.workspace_id().clone(), arg, 0)),
                    NewFile | RenameFile | MoveFile if !arg.is_empty() => {
                        return Some(self.remote_file_command(command, arg));
                    }
                    _ => (),
                }
            }
            if !matches!(command, Write | WriteQuit) {
                return None;
            }
            let binding = self.active().context.remote.clone()?;
            if binding.is_draft() && arg.is_empty() {
                self.prompt_file_command(command, "");
                return Some(Ok(()));
            }
            let create = !arg.is_empty() && arg != binding.path;
            let path = if create { arg } else { &binding.path };
            if !valid_path(path) {
                return Some(Err(Error::other("Expected a project-relative Markdown path")));
            }
            if create && self.tabs.iter().any(|e| e.remote_file_path() == Some(path)) {
                return Some(Err(Error::other("Destination already open")));
            }
            let base = (!create).then_some(binding.base);
            return Some(self.save_remote(binding.workspace, path, base, command));
        }
        Some(self.proposal_command(command, arg))
    }

    pub fn proposal_command(&mut self, command: Builtin, arg: &str) -> Result<()> {
        use Builtin::*;
        if self.tabs.is_empty() {
            return Err(Error::other("No document open"));
        }
        let target = self.workspace_id().clone();
        let ed = self.active();
        let path = match (&target, &ed.context.remote) {
            (Remote { .. }, Some(binding)) if binding.workspace == target => binding.path.clone(),
            (Remote { .. }, _) | (_, Some(_)) => {
                return Err(Error::other("Document owner changed"));
            }
            _ => ed
                .project_relative_path()
                .map_or_else(|| ed.title(), |p| p.to_string_lossy().replace(MAIN_SEPARATOR, "/")),
        };
        match command {
            Ask | Review if arg.trim().is_empty() => {
                ed.finish_command();
                ed.set_mode(Mode::Command);
                ed.cmd = if command == Ask { "ask " } else { "review " }.into();
                Ok(())
            }
            Ask => self.ask_manuscript(target, path, arg),
            Review if ed.context.remote.is_none() && ed.path.as_os_str().is_empty() => {
                Err(Error::other("Save the manuscript to a file before review"))
            }
            Review if !ed.buffer.dirty => {
                self.request(target, Op::Commit, Args::Commit { path, message: arg.into() })
            }
            Review => Err(Error::other("Save the manuscript before review")),
            Cancel if self.network.turn.is_some() => self.stop_manuscript(),
            Accept | Commit | Decline | Cancel => {
                let Some(proposal) = self.network.proposal.take() else {
                    return Err(Error::other("Review a proposal first"));
                };
                if proposal.target != target
                    || proposal.path != path
                    || self.active().persistent_document_id() != Some(&proposal.document)
                {
                    self.network.proposal = Some(proposal);
                    return Err(Error::other("No matching proposal"));
                }
                if (matches!(command, Accept | Commit)
                    || command == Decline && matches!(proposal.action, ProposalAction::Edit(_)))
                    && self.active().current_revision() != proposal.revision
                {
                    return Err(Error::other("Document changed; review again"));
                }
                match (&proposal.action, command) {
                    (ProposalAction::Edit(_), Accept | Decline | Cancel) => {
                        self.answer_manuscript(proposal, command)?;
                        if command == Accept && arg == "all" {
                            while let Some(next) = self.network.proposal.take() {
                                self.active().close_picker();
                                self.answer_manuscript(next, Accept)?;
                            }
                        }
                        Ok(())
                    }
                    (ProposalAction::Commit { message, state }, Commit | Decline | Cancel) => {
                        let decision = match command {
                            Decline => "decline",
                            Cancel => "cancel",
                            _ if self.active().buffer.dirty => {
                                return Err(Error::other("Save and review again"));
                            }
                            _ => "accept",
                        };
                        self.request(
                            target,
                            Op::AnswerCommit,
                            Args::AnswerCommit {
                                path,
                                message: message.clone(),
                                state: state.clone(),
                                decision: decision.into(),
                            },
                        )
                    }
                    _ => {
                        self.network.proposal = Some(proposal);
                        Err(Error::other("No matching proposal"))
                    }
                }
            }
            _ => Err(Error::other("Expected a proposal command")),
        }
    }

    pub(super) fn request_completion(&mut self, backward: bool) {
        let target = self.workspace_id().clone();
        if let Some((id, rows)) = &self.network.explorer
            && *id == target
            && !rows.is_empty()
        {
            let rows = rows.clone();
            self.active().start_completion(&[], backward, Some(&rows));
        } else if !self.network.projects.iter().any(|p| p.id == target) {
            let rows = self.cached_remote_files(&target);
            self.active().start_completion(&[], backward, Some(&rows));
        } else {
            let args = Args::Complete { prompt: self.active().cmd.clone(), backward };
            if let Err(err) = self.request(target, Op::Complete, args) {
                self.active().msg = err.to_string();
            }
        }
    }

    pub(super) fn browse_remote(&mut self, id: WorkspaceId) -> Result<()> {
        if self.parked.iter().any(|w| w.id == id && !w.tabs.is_empty()) {
            self.switch_to_workspace(id.clone());
        }
        if self.network.projects.iter().any(|p| p.id == id) {
            return self.request(id, Op::Files, Args::Files {});
        }
        let paths = self.cached_remote_files(&id);
        if paths.is_empty() {
            return Err(Error::other("Project offline; no cached files"));
        }
        self.remote_picker(id, paths);
        self.active().msg = "Offline · cached files".into();
        Ok(())
    }

    fn select_cached_file(&mut self, id: &WorkspaceId, path: &str) -> Result<bool> {
        let matches = |b: &Binding| &b.workspace == id && b.path == path;
        if let Some(index) = self
            .tabs
            .iter()
            .position(|e| e.context.remote.as_ref().is_some_and(matches))
        {
            self.panes.select(index);
        } else if let Some(key) = self
            .closed_ids
            .iter()
            .rev()
            .find(|key| {
                self.closed_remote
                    .get(*key)
                    .is_some_and(|(w, p)| w == id && p == path)
            })
            .cloned()
        {
            self.open_archived(&key)?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    pub(super) fn remote_read(&mut self, id: WorkspaceId, path: &str, line: usize) -> Result<()> {
        if !self.select_cached_file(&id, path)? {
            return self.request(id, Op::Read, Args::read(path, Open::Line(line)));
        }
        if !self.network.projects.iter().any(|p| p.id == id) {
            self.active().msg = "Offline · cached copy".into();
        } else if self.active().buffer.dirty {
            self.active().msg = "Local changes kept".into();
        } else {
            return self.request(id, Op::Read, Args::read(path, Open::Line(line)));
        }
        Ok(())
    }

    pub(crate) fn autosave_remote(&mut self, id: &DocumentId) -> Result<bool> {
        let Some(e) = self.all_tabs().find(|e| e.buffer.document_id() == id) else {
            return Ok(false);
        };
        let Some(binding) = &e.context.remote else { return Ok(false) };
        if !e.buffer.dirty || e.has_japanese_preedit() || !valid_path(&binding.path) {
            return Ok(false);
        }
        match self.remote_status(e) {
            Some(RemoteStatus::Saving) => {
                let key = e.persistent_document_id().unwrap().to_owned();
                let version = Arc::downgrade(e.buffer.shared_text());
                self.network.save_after_write.insert(key, version);
                return Ok(false);
            }
            Some(_) => return Ok(false),
            None => (),
        }
        let args = Args::Save {
            path: binding.path.clone(),
            base: Some(binding.base.clone()),
            close: false,
        };
        self.request_for(binding.workspace.clone(), Op::Save, args, PathBuf::new(), Some(id))?;
        Ok(true)
    }

    pub(super) fn save_remote(
        &mut self,
        target: WorkspaceId,
        path: &str,
        base: Option<String>,
        command: Builtin,
    ) -> Result<()> {
        let args = Args::Save {
            path: path.into(),
            base,
            close: command == Builtin::WriteQuit,
        };
        self.request(target, Op::Save, args)
    }

    pub fn take_saved_tab(&mut self) -> Option<usize> {
        while let Some(id) = self.network.saved_tabs.pop_front() {
            if let Some(index) = self.tabs.iter().position(|e| {
                e.persistent_document_id() == Some(&id)
                    && !e.buffer.dirty
                    && !e.has_japanese_preedit()
                    && e.mode().is_editing()
            }) {
                return Some(index);
            }
        }
        None
    }
}
