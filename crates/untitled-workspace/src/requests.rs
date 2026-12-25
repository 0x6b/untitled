use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use rmcp::model::ElicitationAction;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, de};
use untitled_sync::{History as Graph, HistoryPage, Snapshot, Transfer};
use uuid::Uuid;

use crate::Arguments;

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Project {
    /// Local project ID returned by `projects` on this device.
    pub project: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Files {
    #[serde(flatten)]
    pub project: Project,
    /// Include visible folders with a trailing slash for the desktop Explorer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folders: Option<bool>,
    /// Include saved file timestamps and version control flags alongside paths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct File {
    #[serde(flatten)]
    pub project: Project,
    /// Project-relative Markdown path or draft ID returned by `files`.
    pub path: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Read {
    pub project: String,
    pub path: String,
    /// Return null for an unchanged base or a file with unsaved owner edits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known: Option<String>,
    /// Omit revision history for read-only scans.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_only: Option<bool>,
    /// Read only the first 8 KiB of a saved Markdown file without opening it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Vec<String>>")]
    pub heads: Option<Vec<Uuid>>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Search {
    #[serde(flatten)]
    pub project: Project,
    /// Nonempty literal substring, matched without regard to case.
    #[schemars(length(min = 1))]
    pub query: String,
    /// Skip this many matches and return a structured smart-case picker page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Draft {
    pub path: String,
    pub base: String,
}

// rmcp has already parsed the argument object. Consume it directly instead of
// feeding a serialized copy through the raw JSON response decoder.
fn snapshot(fields: Arguments) -> Result<Snapshot<Graph>, serde_json::Error> {
    if fields.contains_key("transfer") {
        Transfer::deserialize(fields).map(Snapshot::Paged)
    } else {
        Graph::deserialize(fields).map(Snapshot::Inline)
    }
}

fn optional_history<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Snapshot<Graph>>, D::Error> {
    Option::<Arguments>::deserialize(de)?
        .map(snapshot)
        .transpose()
        .map_err(de::Error::custom)
}

fn history<'de, D: Deserializer<'de>>(de: D) -> Result<Snapshot<Graph>, D::Error> {
    snapshot(Arguments::deserialize(de)?).map_err(de::Error::custom)
}

/// The local editor binds the native path and manuscript to one synchronous call.
#[derive(Deserialize, Serialize, JsonSchema)]
pub struct LocalSave {
    #[serde(flatten)]
    pub file: File,
    #[serde(deserialize_with = "Option::deserialize")]
    pub base: Option<String>,
    pub ticket: u64,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Save {
    #[serde(flatten)]
    pub file: File,
    /// Complete manuscript, not a patch.
    pub text: String,
    /// Copy `base` from `read`. Pass null only to create a new file.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(schema_with = "save_base")]
    pub base: Option<String>,
    /// Matching revision graph from the editor. Omit for a plain text save.
    #[serde(
        default,
        deserialize_with = "optional_history",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<Arguments>")]
    pub history: Option<Snapshot<Graph>>,
    /// Name this project draft on first save, preserving its journal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<Draft>,
    /// Unique save attempt ID. A subsequent read can confirm a lost reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String>,
}

// Missing is invalid; explicit null is the create operation.
fn save_base(generator: &mut SchemaGenerator) -> Schema {
    Option::<String>::json_schema(generator)
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct History {
    #[serde(flatten)]
    pub file: File,
    /// Unmodified base from `read`.
    pub base: String,
    /// Editor-generated revision graph, including its branches.
    #[serde(deserialize_with = "history")]
    #[schemars(with = "Arguments")]
    pub history: Snapshot<Graph>,
    /// Only for draft:<UUID>.md. Empty base initializes a new project draft.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_text: Option<String>,
}

#[derive(Default, Deserialize, Serialize, JsonSchema)]
pub struct EdSettings {
    pub known: Option<String>,
}

#[derive(Default, Deserialize, Serialize, JsonSchema)]
pub struct Scratch {
    /// Last merged digest from this peer. Omit for the first sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<std::collections::BTreeMap<String, Vec<String>>>")]
    pub inventory: Option<BTreeMap<Uuid, Vec<Uuid>>>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Ed {
    #[serde(flatten)]
    pub file: File,
    pub turn: String,
    #[serde(flatten)]
    pub request: EdRequest,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema)]
pub struct EdClient {
    pub terminal: bool,
    pub os: ClientOs,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ClientOs {
    Linux,
    MacOS,
    Windows,
    #[serde(other)]
    Other,
}

impl EdClient {
    pub fn current(terminal: bool) -> Self {
        let os = match std::env::consts::OS {
            "linux" => ClientOs::Linux,
            "macos" => ClientOs::MacOS,
            "windows" => ClientOs::Windows,
            _ => ClientOs::Other,
        };
        Self { terminal, os }
    }
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum EdRequest {
    Skills,
    Suggest {
        thread: i64,
    },
    Rename {
        thread: i64,
        title: String,
        page: u32,
    },
    Browse {
        query: String,
        page: u32,
        thread: Option<i64>,
    },
    Side {
        prompt: String,
        thread: i64,
        fork: bool,
    },
    Start {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<EdClient>,
        prompt: String,
        text: Arc<String>,
        selections: Vec<[usize; 2]>,
        fresh: bool,
        thread: Option<i64>,
    },
    Resume {
        digest: String,
        selected: Option<[i64; 2]>,
    },
    History {
        query: String,
        page: u32,
    },
    Read {
        offset: usize,
    },
    Stop,
    Decide {
        item: usize,
        accepted: bool,
    },
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Commit {
    #[serde(flatten)]
    pub file: File,
    /// Proposed commit message.
    pub message: String,
}

#[derive(Serialize)]
pub struct Review {
    #[serde(flatten)]
    pub commit: Commit,
    pub preview_only: bool,
}

#[derive(Serialize)]
pub struct CommitDecision {
    #[serde(flatten)]
    pub commit: Commit,
    pub token: String,
    pub decision: ElicitationAction,
}

impl CommitDecision {
    pub fn accepted(&self) -> bool {
        matches!(self.decision, ElicitationAction::Accept)
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct CommitStatus {
    #[serde(flatten)]
    pub file: File,
    /// Digest of the original review state, never an approval token.
    pub receipt: String,
}

/// Only the private turn catalog accepts a tool name chosen at runtime.
#[derive(Serialize)]
#[serde(untagged)]
pub enum Request {
    Projects {},
    Files(Files),
    Read(Read),
    Search(Search),
    Save(Save),
    LocalSave(LocalSave),
    LocalHistory(LocalHistory),
    Versions(Versions),
    Revision(Revision),
    Create(CreateFile),
    Move(MoveFile),
    Image(File),
    PasteImage(PasteImage),
    History(History),
    HistoryPage(HistoryPage),
    Scratch(Scratch),
    Ime {},
    EdSettings(EdSettings),
    Ed(Ed),
    CommitStatus(CommitStatus),
    Commit(CommitDecision),
    Review(Review),
    Turn(#[serde(skip)] String, Arguments),
}

impl Request {
    pub fn history_mut(&mut self) -> Option<&mut Snapshot<Graph>> {
        match self {
            Self::History(args) => Some(&mut args.history),
            Self::Save(args) => args.history.as_mut(),
            _ => None,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Projects {} => "projects",
            Self::Files(_) => "files",
            Self::Read(_) => "read",
            Self::Search(_) => "search",
            Self::LocalSave(_) | Self::Save(_) => "save",
            Self::LocalHistory(_) | Self::History(_) => "history",
            Self::Versions(_) => "versions",
            Self::Revision(_) => "revision",
            Self::Create(_) => "create",
            Self::Move(_) => "move",
            Self::Image(_) => "image",
            Self::PasteImage(_) => "paste_image",
            Self::HistoryPage(_) => "history_page",
            Self::Scratch(_) => "scratch",
            Self::Ime {} => "ime",
            Self::EdSettings(_) => "ed_settings",
            Self::Ed(_) => "ed",
            Self::CommitStatus(_) => "commit_status",
            Self::Commit(_) => "commit",
            Self::Review(_) => "review",
            Self::Turn(name, _) => name,
        }
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(extend("type" = "object"))]
pub enum LocalHistory {
    Checkpoint { ticket: u64 },
    Rows { document: String },
    Revision { document: String, revision: i64 },
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct CreateFile {
    #[serde(flatten)]
    pub file: File,
    pub receipt: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct MoveFile {
    #[serde(flatten)]
    pub operation: CreateFile,
    /// Unmodified base from read.
    pub base: String,
    /// Unused project-relative Markdown path.
    pub destination: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct PasteImage {
    #[serde(flatten)]
    pub file: File,
    /// Base64-encoded PNG, at most 8 MiB decoded. Empty for a labeled copy.
    pub png: String,
    /// Previous upload filename. Reuse only if the bytes still match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reuse: Option<String>,
    /// Timestamp and sanitized alt text for a new, labeled copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stem: Option<String>,
    /// BLAKE3 of the original PNG, required for a labeled copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Versions {
    pub project: String,
    #[serde(default)]
    pub skip: HashMap<String, usize>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Revision {
    #[serde(flatten)]
    pub file: File,
    pub id: String,
    pub parent: bool,
}
