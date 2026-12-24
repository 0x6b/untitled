use rmcp::handler::server::tool::schema_for_input;
pub use rmcp::model::Tool;
use schemars::{JsonSchema, Schema, SchemaGenerator, generate::SchemaSettings};
use serde::{Deserialize, Serialize};
#[cfg(any(any(test, feature = "test-support"), test))]
use serde_json::from_str;
#[cfg(test)]
use serde_json::json;
use serde_json::{
    Value, to_value,
    value::{RawValue, to_raw_value},
};
use untitled_core::editor::{archive::Kind, remote::NetworkReport};

use super::{
    Action, Document, Receipt, ToolResult,
    history::*,
    lines::*,
    project::{ProjectFile, ProjectPage},
    turn::{
        Failure,
        javascript::{Javascript, Reference},
    },
};

const DOCUMENT: &str = "Document UUID from list_documents, or null for the current tab.";
const LINE: &str = "1-based document line; null leaves this bound open.";
const CURSOR: &str = "null for the first page, otherwise next_cursor from the same query.";
const REVISION: &str = "Revision number returned by a history tool.";
const KINDS: &str = "Use null for saved files and scratch drafts. List specific kinds to narrow the search or include ghosttext when the writer asks for it.";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CommitMessage {
    message: String,
}

impl Document {
    fn read_network_status(&self, _: &NoArgs) -> ToolResult<NetworkReport> {
        self.network
            .clone()
            .ok_or("Network status requires a local editor session")
    }

    fn propose_commit(&self, args: CommitMessage) -> ToolResult<Action> {
        if args.message.trim().is_empty() || args.message.chars().any(char::is_control) {
            return Err("Expected a one-line subject");
        }
        Ok(Action::CommitMessage(args.message))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadDocument {
    #[schemars(description = DOCUMENT)]
    pub document_id: Option<String>,
    #[schemars(description = LINE, range(min = 1))]
    pub start_line: Option<usize>,
    #[schemars(description = LINE, range(min = 1))]
    pub end_line: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadUri {
    pub uri: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    #[schemars(length(min = 1, max = 256))]
    pub query: String,
    /// Use all for discovery, or select one source to narrow or continue.
    #[serde(default)]
    #[schemars(!default)]
    pub source: SearchSource,
    #[schemars(description = CURSOR)]
    pub cursor: Option<usize>,
}

pub(super) fn check_search_query(query: &str) -> ToolResult<()> {
    if query.trim().is_empty() || query.contains('\0') || query.chars().count() > 256 {
        return Err("Expected 1 to 256 characters");
    }
    Ok(())
}

#[derive(Default, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub(super) enum SearchSource {
    #[default]
    All,
    Panel,
    Tabs,
    Project,
    History,
    Conversations,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchProject {
    pub query: Option<String>,
    #[schemars(description = CURSOR)]
    pub cursor: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadProjectFile {
    pub path: String,
    #[schemars(description = LINE, range(min = 1))]
    pub start_line: Option<usize>,
    #[schemars(description = LINE, range(min = 1))]
    pub end_line: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub(super) enum FileOperationKind {
    Create,
    Move,
    SaveScratch,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ProposeFileOperations {
    pub operation: FileOperationKind,
    /// New destination relative to the Project root, e.g. chapters/intro.md.
    pub path: String,
    /// Move only: source file_id from read_project_file this turn. Otherwise null.
    pub file_id: Option<String>,
    /// Create only: complete contents of the new file. Otherwise null.
    pub text: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Cursor {
    #[schemars(description = CURSOR)]
    pub cursor: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct GetOutline {
    #[schemars(description = LINE, range(min = 1))]
    pub start_line: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Find {
    pub query: String,
    #[schemars(description = LINE, range(min = 1))]
    pub start_line: Option<usize>,
    #[schemars(range(max = 5))]
    pub context: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub(super) enum Operation {
    Replace,
    InsertBefore,
    InsertAfter,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub(super) struct Edit {
    pub operation: Operation,
    /// Copy selection_id for selection edits. Use null for file edits.
    #[schemars(range(min = 1))]
    pub selection_id: Option<usize>,
    #[schemars(description = LINE, range(min = 1))]
    pub start_line: Option<usize>,
    #[schemars(description = LINE, range(min = 1))]
    pub end_line: Option<usize>,
    /// One line or part of it. Include trailing line breaks only to remove or change them.
    #[schemars(regex(pattern = r"^[^\r\n]*[\r\n]*$"))]
    pub original: String,
    pub replacement: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub(super) struct ChangeSet {
    pub reason: String,
    #[schemars(length(min = 1, max = 100))]
    pub edits: Vec<Edit>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ProposeEdits {
    #[schemars(length(min = 1, max = 100))]
    pub changes: Vec<ChangeSet>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ProposeMultiFileEdits {
    #[schemars(length(min = 1, max = 100))]
    pub files: Vec<FileChanges>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub(super) struct FileChanges {
    /// Copy from read_project_file in this turn. List each file once per batch.
    pub file_id: String,
    #[schemars(length(min = 1, max = 100))]
    pub changes: Vec<ChangeSet>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateScratch {
    pub text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenDocument {
    pub document_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ListRevisions {
    #[schemars(description = DOCUMENT)]
    pub document_id: Option<String>,
    #[schemars(description = CURSOR)]
    pub cursor: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadRevision {
    #[schemars(description = DOCUMENT)]
    pub document_id: Option<String>,
    #[schemars(description = REVISION, range(min = 0))]
    pub revision: i64,
    #[schemars(description = LINE, range(min = 1))]
    pub start_line: Option<usize>,
    #[schemars(description = LINE, range(min = 1))]
    pub end_line: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RestoreRevision {
    #[schemars(description = DOCUMENT)]
    pub document_id: Option<String>,
    #[schemars(description = REVISION, range(min = 0))]
    pub revision: i64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DiffRevisions {
    #[schemars(description = DOCUMENT)]
    pub document_id: Option<String>,
    #[schemars(description = REVISION, range(min = 0))]
    pub from: i64,
    #[schemars(description = REVISION, range(min = 0))]
    pub to: i64,
}

// Keep the editor's archive independent of GUI schema generation.
fn kinds_schema(generator: &mut SchemaGenerator) -> Schema {
    let mut schema = generator.subschema_for::<Option<Vec<String>>>();
    schema.as_object_mut().unwrap()["items"]["enum"] =
        to_value([Kind::Saved, Kind::Scratch, Kind::GhostText]).unwrap();
    schema
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchHistory {
    pub query: String,
    #[schemars(description = KINDS, schema_with = "kinds_schema", length(min = 1, max = 3))]
    pub kinds: Option<Vec<Kind>>,
    /// Restrict to a UUID, or null for all documents of the selected kinds.
    pub document_id: Option<String>,
    /// Inclusive UTC date YYYY-MM-DD or null.
    pub since: Option<String>,
    /// Inclusive UTC date YYYY-MM-DD or null.
    pub until: Option<String>,
    #[schemars(description = CURSOR)]
    pub cursor: Option<usize>,
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub(super) enum Scope {
    CurrentDocument,
    All,
    Lineage,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchConversations {
    #[schemars(length(min = 1, max = 256))]
    pub query: String,
    pub scope: Scope,
    #[schemars(description = KINDS, schema_with = "kinds_schema", length(min = 1, max = 3))]
    pub kinds: Option<Vec<Kind>>,
    #[schemars(description = CURSOR, range(min = 0))]
    pub cursor: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadResearch {
    /// Saved report ID from list_research, not a live agent ID.
    #[schemars(range(min = 1))]
    pub research_id: i64,
    #[schemars(description = CURSOR, range(min = 0))]
    pub cursor: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadConversation {
    pub lineage: Option<bool>,
    #[schemars(range(min = 1))]
    pub review_item: Option<i64>,
    #[schemars(range(min = 1))]
    pub conversation_id: i64,
    #[schemars(range(min = 0))]
    pub position: i64,
    #[schemars(range(min = 0, max = 5))]
    pub context: i64,
    #[schemars(description = CURSOR, range(min = 0))]
    pub cursor: Option<i64>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Page<T> {
    pub results: Vec<T>,
    pub next_cursor: Option<usize>,
}

fn output_schema<T: JsonSchema>() -> Value {
    SchemaSettings::default()
        .for_serialize()
        .with(|s| {
            s.meta_schema = None;
            s.inline_subschemas = true;
        })
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value()
}

// Responses API has no output_schema for functions. Show the field names in prose.
fn shape(schema: &Value) -> String {
    if let Some(items) = schema.get("items") {
        return format!("[{}]", shape(items));
    }
    let Some(fields) = schema["properties"].as_object() else {
        return String::new();
    };
    let fields = fields
        .iter()
        .map(|(name, child)| {
            let nested = shape(child);
            if nested.is_empty() { name.clone() } else { format!("{name}:{nested}") }
        })
        .collect::<Vec<_>>();
    format!("{{{}}}", fields.join(","))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnAgent {
    /// Initial plain-text task for the new agent. Use either message or items.
    pub message: Option<String>,
    /// Structured text input instead of message.
    pub items: Option<Vec<AgentItem>>,
    /// Both roles research the manuscript and history without editing.
    #[serde(rename = "agent_type")]
    _agent_type: Option<AgentType>,
    /// True forks the current thread history into the new agent; false or omitted starts with only
    /// the initial prompt.
    #[serde(default)]
    pub fork_context: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
enum AgentType {
    Default,
    Explorer,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
#[schemars(inline)]
pub enum AgentItem {
    Text { text: String },
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitAgent {
    /// Agent ids to wait on. Pass multiple ids to wait for whichever finishes first.
    pub targets: Vec<String>,
    /// Timeout in milliseconds. Defaults to 30000, min 10000, max 3600000.
    pub timeout_ms: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloseAgent {
    /// Agent id to close.
    pub target: String,
}

// Ed calls these tools on its turn snapshot. Sharing the MCP definition does
// not register a handler on the peer router or grant a child agent access.
macro_rules! definition {
    ($name:ident($input:ty) $(-> $output:ty)?, $selected:expr) => {{
        static TEMPLATE: std::sync::LazyLock<Tool> = std::sync::LazyLock::new(|| {
            let tool = Tool::new(
                stringify!($name),
                include_str!(concat!("tools/", stringify!($name), ".md")).trim(),
                schema_for_input::<$input>().expect("object tool input"),
            );
            $(let tool = with_output::<$output>(tool);)?
            tool
        });
        let mut tool = TEMPLATE.clone();
        if let Some(description) = &mut tool.description && description.contains("{scope}") {
            let scope = if $selected { "selected passages" } else { "current tab" };
            *description = description.replace("{scope}", scope).into();
        }
        tool
    }};
}

fn with_output<T: JsonSchema>(mut tool: Tool) -> Tool {
    let schema = output_schema::<T>();
    if let Some(description) = &mut tool.description {
        *description = description.replace("{output}", &shape(&schema)).into();
    }
    if schema["type"] == "object"
        && let Value::Object(fields) = schema
    {
        tool.output_schema = Some(fields.into());
    }
    tool
}

pub fn agent_tools() -> [Tool; 3] {
    [
        definition!(spawn_agent(SpawnAgent), false),
        definition!(wait_agent(WaitAgent), false),
        definition!(close_agent(CloseAgent), false),
    ]
}

pub(super) fn encode(output: impl Serialize) -> ToolResult<Box<RawValue>> {
    to_raw_value(&output).map_err(|_| "Invalid tool response")
}

impl Document {
    #[cfg(any(test, feature = "test-support"))]
    pub fn invoke(
        &mut self,
        name: &str,
        args: &Value,
        apply: impl FnOnce(Action) -> ToolResult<Receipt>,
    ) -> Value {
        let Some(args) = args.as_object() else {
            return serde_json::json!({"error":"Expected a JSON object"});
        };
        from_str(self.run_tool(name, args, || true, |_| {}, apply).get()).unwrap()
    }

    #[cfg(test)]
    pub(crate) fn dispatch(
        &mut self,
        name: &str,
        args: &Value,
        apply: impl FnOnce(Action) -> ToolResult<Receipt>,
    ) -> ToolResult<Value> {
        self.execute(
            name,
            args.as_object().ok_or("Expected a JSON object")?,
            || true,
            |_| {},
            apply,
        )
        .map(|reply| from_str(reply.get()).unwrap())
    }

    pub fn run_tool(
        &mut self,
        name: &str,
        args: &rmcp::model::JsonObject,
        running: impl Fn() -> bool,
        read: impl Fn(&str),
        apply: impl FnOnce(Action) -> ToolResult<Receipt>,
    ) -> Box<RawValue> {
        self.execute(name, args, running, read, apply)
            .unwrap_or_else(|error| to_raw_value(&Failure { error }).unwrap())
    }
}

macro_rules! tools {
    (reads($doc:ident, $request:ident, $page:ident) { $( $read:ident($input:ty) $(-> $output:ty)? $(=> $source:expr)?, )* }
     actions { $( $action:ident($args:ty) $(=> $label:literal)?, )* }) => {
        pub fn tools(selected: bool) -> Vec<Tool> {
            let mut tools = vec![
                definition!(read_vcs_diff(NoArgs), selected),
                definition!(propose_multi_file_edits(ProposeMultiFileEdits), false),
                definition!(run_javascript(Javascript), selected),
                definition!(read_javascript_api(Reference), selected),
                definition!(search(Search), selected),
                $(definition!($read($input) $(-> $output)?, selected),)*
                $(definition!($action($args), selected),)*
            ];
            if !selected {
                tools.retain(|tool| tool.name != "read_selection");
            }
            tools
        }

        impl Document {
            pub fn is_read(name: &str) -> bool {
                // This allowlist controls both child tool discovery and execution.
                !matches!(name, "list_research" | "read_research" | "read_network_status") && matches!(name, "search" | $(stringify!($read))|*)
            }

            fn execute(
                &mut self,
                name: &str,
                args: &rmcp::model::JsonObject,
                running: impl Fn() -> bool,
                read: impl Fn(&str),
                apply: impl FnOnce(Action) -> ToolResult<Receipt>,
            ) -> ToolResult<Box<RawValue>> {
                let invalid = |_| "Invalid arguments. Check the tool's field names, types and allowed values.";
                let $doc = self;
                match name {
                    "read_javascript_api" => {
                        let response = encode(Reference::deserialize(args).map_err(invalid)?.read())?;
                        read("JavaScript API");
                        Ok(response)
                    },
                    "run_javascript" => $doc.script(args, running, read, apply).or_else(|error| encode(Failure { error: &error })),
                    "propose_multi_file_edits" => {
                        let batch = ProposeMultiFileEdits::deserialize(args).map_err(invalid)?;
                        encode($doc.propose_multi_file_edits(batch, apply)?)
                    },
                    "search" => {
                        let search = Search::deserialize(args).map_err(invalid)?;
                        if search.source != SearchSource::Panel {
                            let results = $doc.search(&search)?;
                            let response = encode(&results)?;
                            if let Some(source) = results.source() { read(source); }
                            return Ok(response);
                        }
                        check_search_query(&search.query)?;
                        if search.cursor.is_some() || search.query.chars().any(char::is_control) {
                            return Err("Use a single-line query and null cursor for the Search panel");
                        }
                        if $doc.acted { return Err("An action already completed this turn"); }
                        let receipt = apply(Action::ShowSearch(search.query))?;
                        $doc.acted = true;
                        encode(receipt)
                    },
                    "read_vcs_diff" => {
                        NoArgs::deserialize(args).map_err(invalid)?;
                        if $doc.acted { return Err("An action already completed this turn"); }
                        encode(apply(Action::VcsDiff)?)
                    },
                    $(stringify!($read) => {
                        let $request = <$input>::deserialize(args).map_err(invalid)?;
                        let $page $(: $output)? = $doc.$read(&$request)?;
                        let response = encode(&$page)?;
                        $(read($source);)?
                        Ok(response)
                    },)*
                    $(stringify!($action) => {
                        if $doc.acted { return Err("One action already completed this turn"); }
                        let action = $doc.$action(<$args>::deserialize(args).map_err(invalid)?)?;
                        let receipt = apply(action)?;
                        $doc.acted = true;
                        let response = encode(receipt)?;
                        $(read($label);)?
                        Ok(response)
                    },)*
                    _ => Err("Unknown tool"),
                }
            }
        }
    };
}

tools! {
    reads(doc, args, page) {
        read_network_status(NoArgs) -> NetworkReport,
        read_document(ReadDocument) -> TextPage => {
            if args.document_id.is_some() && args.document_id.as_deref() != doc.current_id() {
                "other tabs"
            } else {
                "tab text"
            }
        },
        read_uri(ReadUri) => {
            if args.uri.starts_with("file:") { "Project file" } else { args.uri.as_str() }
        },
        search_project(SearchProject) -> Page<ProjectFile> => "project search",
        read_project_file(ReadProjectFile) -> ProjectPage => args.path.as_str(),
        read_selection(Cursor) -> SelectionPage => "selection",
        get_outline(GetOutline) -> Outline => "outline",
        find(Find) -> Matches => "matches",
        list_documents(Cursor) -> Page<DocumentInfo> => "history",
        search_history(SearchHistory) -> Page<HistoryHit> => "history",
        list_revisions(ListRevisions) -> Page<RevisionInfo> => "history",
        read_revision(ReadRevision) -> TextPage => "history",
        diff_revisions(DiffRevisions) -> RevisionDiff => "history",
        search_conversations(SearchConversations) -> Page<ConversationHit> => {
            if matches!(args.scope, Scope::Lineage) { "chat & Review history" } else { "past chats" }
        },
        read_conversation(ReadConversation) -> ConversationPage => {
            if args.lineage == Some(true) { "chat & Review history" } else { "past chats" }
        },
        list_research(Cursor) -> Page<ResearchInfo> => "research history",
        read_research(ReadResearch) -> ResearchReport => page.task.as_str(),
    }
    actions {
        propose_commit(CommitMessage),
        propose_file_operations(ProposeFileOperations),
        propose_edits(ProposeEdits),
        create_scratch(CreateScratch),
        restore_revision(RestoreRevision) => "history",
        open_document(OpenDocument) => "history",
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::fs::read_dir;

    use super::*;

    #[test]
    fn descriptions_match_the_registered_tools() {
        let all = tools(true);
        let mut names = Vec::new();
        for tool in all.iter().chain(&agent_tools()) {
            let description = tool.description.as_deref().unwrap();
            assert!(
                !description.is_empty()
                    && !description.contains("{scope}")
                    && !description.contains("{output}")
            );
            names.push(tool.name.clone());
        }
        let mut files: Vec<_> = read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/tools"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter_map(|name| name.strip_suffix(".md").map(str::to_owned))
            .collect();
        names.sort_unstable();
        files.sort_unstable();
        assert_eq!(names, files);
        assert!(
            all.iter().any(|t| {
                t.description.as_deref().unwrap().contains("in the selected passages")
            })
        );
        let unselected = tools(false);
        assert!(
            unselected.iter().any(|t| t
                .description
                .as_deref()
                .unwrap()
                .contains("in the current tab"))
        );
        assert!(!unselected.iter().any(|t| t.name == "read_selection"));
    }

    #[test]
    fn schemas_keep_nullable_bounds_enums_and_page_shapes() {
        let all = tools(true);
        let tool = |name: &str| all.iter().find(|t| t.name == name).unwrap();
        let changes = &tool("propose_edits").input_schema["properties"]["changes"];
        assert_eq!(changes["minItems"], 1);
        assert_eq!(changes["maxItems"], 100);
        let edits = &changes["items"]["properties"]["edits"];
        assert_eq!(edits["minItems"], 1);
        assert_eq!(edits["maxItems"], 100);
        let edit = &edits["items"]["properties"];
        assert_eq!(edit["original"]["pattern"], r"^[^\r\n]*[\r\n]*$");
        assert_eq!(edit["operation"]["enum"], json!(["replace", "insert_before", "insert_after"]));
        assert_eq!(edit["start_line"]["type"], json!(["integer", "null"]));
        assert_eq!(edit["start_line"]["minimum"], 1);
        for name in ["search_conversations", "search_history"] {
            let kinds = &tool(name).input_schema["properties"]["kinds"];
            assert_eq!(kinds["type"], json!(["array", "null"]));
            assert_eq!(kinds["items"]["enum"], json!(["saved", "scratch", "ghosttext"]));
            assert_eq!(kinds["minItems"], 1, "{kinds}");
            assert_eq!(kinds["maxItems"], 3);
        }
        let description = tool("find").description.as_deref().unwrap();
        assert!(tool("find").output_schema.as_ref().unwrap()["properties"]["matches"].is_object());
        assert!(
            description.contains("matches:[{line,text,truncated}]")
                && description.contains("next_line"),
            "{description}"
        );
    }
}
