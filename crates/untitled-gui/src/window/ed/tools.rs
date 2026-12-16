use super::super::chat_store::{ConversationHit, ConversationPage};
use super::{Action, Document, Receipt, ToolResult, history::*, lines::*};
use schemars::{JsonSchema, Schema, SchemaGenerator, generate::SchemaSettings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use untitled_core::editor::archive::Kind;

const DOCUMENT: &str = "Document UUID from list_documents, or null for the current tab.";
const LINE: &str = "1-based document line; null leaves this bound open.";
const CURSOR: &str = "null for the first page, otherwise next_cursor from the same query.";
const REVISION: &str = "Revision number returned by a history tool.";
const KINDS: &str = "Use null for saved files and scratch drafts. List specific kinds to narrow the search or include ghosttext when the writer asks for it.";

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
pub(super) enum Operation {
    Replace,
    InsertBefore,
    InsertAfter,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    pub operation: Operation,
    #[schemars(description = LINE, range(min = 1))]
    pub start_line: Option<usize>,
    #[schemars(description = LINE, range(min = 1))]
    pub end_line: Option<usize>,
    pub original: String,
    pub replacement: String,
    pub reason: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ProposeEdits {
    #[schemars(length(min = 1, max = 50))]
    pub edits: Vec<Edit>,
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
        json!([Kind::Saved, Kind::Scratch, Kind::GhostText]);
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

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Scope {
    CurrentDocument,
    All,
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
pub(super) struct ReadConversation {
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

const DESCRIPTIONS: &str = include_str!("tools.md");

fn schema<T: JsonSchema>(settings: SchemaSettings) -> Value {
    settings
        .with(|s| {
            s.meta_schema = None;
            s.inline_subschemas = true;
        })
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value()
}

// Strict function calls require even nullable properties, including nested edits.
fn strict(schema: &mut Value) {
    if let Some(items) = schema.get_mut("items") {
        strict(items);
    }
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    object.remove("format");
    object.remove("title");
    if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
        for child in properties.values_mut() {
            strict(child);
        }
        let required = json!(properties.keys().collect::<Vec<_>>());
        object.insert("required".into(), required);
        object.insert("additionalProperties".into(), Value::Bool(false));
    }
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
            if nested.is_empty() {
                name.clone()
            } else {
                format!("{name}:{nested}")
            }
        })
        .collect::<Vec<_>>();
    format!("{{{}}}", fields.join(","))
}

fn definition<I: JsonSchema>(name: &str, selected: bool, output: &str) -> Value {
    let scope = if selected {
        "primary selection"
    } else {
        "current tab"
    };
    let description = DESCRIPTIONS
        .split("\n## ")
        .skip(1)
        .filter_map(|section| section.split_once('\n'))
        .find(|(heading, _)| heading.trim() == name)
        .unwrap_or_else(|| panic!("Missing tools.md section for {name}"))
        .1
        .trim()
        .replace("{scope}", scope)
        .replace("{output}", output);
    let mut parameters = schema::<I>(SchemaSettings::default());
    strict(&mut parameters);
    json!({"type":"function", "name":name, "description":description, "strict":true, "parameters":parameters})
}

macro_rules! tools {
    (reads { $( $read:ident($input:ty) -> $output:ty, )* }
     actions { $( $action:ident($args:ty), )* }) => {
        pub(super) fn tools(selected: bool) -> Value {
            let mut tools = vec![
                $(definition::<$input>(stringify!($read), selected, &shape(&schema::<$output>(SchemaSettings::default().for_serialize()))),)*
                $(definition::<$args>(stringify!($action), selected, ""),)*
            ];
            if !selected { tools.retain(|tool| tool["name"] != "read_selection"); }
            Value::Array(tools)
        }

        impl Document {
            pub(super) fn dispatch(&mut self, name: &str, args: &Value, apply: impl FnOnce(Action) -> ToolResult<Receipt>) -> ToolResult<Value> {
                if !args.is_object() { return Err("Expected a JSON object"); }
                let invalid = |_| "Invalid arguments. Check the tool's field names, types and allowed values.";
                match name {
                    $(stringify!($read) => {
                        let output: $output = self.$read(<$input>::deserialize(args).map_err(invalid)?)?;
                        Ok(json!(output))
                    },)*
                    $(stringify!($action) => {
                        if self.acted { return Err("One action already completed this turn"); }
                        let action = self.$action(<$args>::deserialize(args).map_err(invalid)?)?;
                        let receipt = apply(action)?;
                        self.acted = true;
                        Ok(json!(receipt))
                    },)*
                    _ => Err("Unknown tool"),
                }
            }
        }
    };
}

tools! {
    reads {
        read_document(ReadDocument) -> TextPage,
        read_selection(Cursor) -> SelectionPage,
        get_outline(GetOutline) -> Outline,
        find(Find) -> Matches,
        list_documents(Cursor) -> Page<DocumentInfo>,
        search_history(SearchHistory) -> Page<HistoryHit>,
        list_revisions(ListRevisions) -> Page<RevisionInfo>,
        read_revision(ReadRevision) -> TextPage,
        diff_revisions(DiffRevisions) -> RevisionDiff,
        search_conversations(SearchConversations) -> Page<ConversationHit>,
        read_conversation(ReadConversation) -> ConversationPage,
    }
    actions {
        propose_edits(ProposeEdits),
        create_scratch(CreateScratch),
        restore_revision(RestoreRevision),
        open_document(OpenDocument),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_strict(schema: &Value) {
        assert!(schema.get("$ref").is_none() && schema.get("format").is_none());
        if let Some(items) = schema.get("items") {
            check_strict(items);
        }
        if let Some(fields) = schema["properties"].as_object() {
            assert_eq!(schema["additionalProperties"], false);
            assert_eq!(schema["required"], json!(fields.keys().collect::<Vec<_>>()));
            for field in fields.values() {
                check_strict(field);
            }
        }
    }

    #[test]
    fn descriptions_match_the_registered_tools() {
        let all = tools(true);
        let mut names = Vec::new();
        for tool in all.as_array().unwrap() {
            let description = tool["description"].as_str().unwrap();
            assert!(
                !description.is_empty()
                    && !description.contains("{scope}")
                    && !description.contains("{output}")
            );
            assert_eq!(tool["strict"], true);
            check_strict(&tool["parameters"]);
            names.push(tool["name"].as_str().unwrap());
        }
        let mut headings: Vec<_> = DESCRIPTIONS
            .lines()
            .filter_map(|l| l.strip_prefix("## "))
            .collect();
        names.sort_unstable();
        headings.sort_unstable();
        assert_eq!(names, headings);
        assert!(all.to_string().contains("in the primary selection"));
        let unselected = tools(false);
        assert!(unselected.to_string().contains("in the current tab"));
        assert!(
            !unselected
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == "read_selection")
        );
    }

    #[test]
    fn schemas_keep_nullable_bounds_enums_and_page_shapes() {
        let all = tools(true);
        let tool = |name: &str| {
            all.as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == name)
                .unwrap()
        };
        let edits = &tool("propose_edits")["parameters"]["properties"]["edits"];
        assert_eq!(edits["minItems"], 1);
        assert_eq!(edits["maxItems"], 50);
        let edit = &edits["items"]["properties"];
        assert_eq!(
            edit["operation"]["enum"],
            json!(["replace", "insert_before", "insert_after"])
        );
        assert_eq!(edit["start_line"]["type"], json!(["integer", "null"]));
        assert_eq!(edit["start_line"]["minimum"], 1);
        for name in ["search_conversations", "search_history"] {
            let kinds = &tool(name)["parameters"]["properties"]["kinds"];
            assert_eq!(kinds["type"], json!(["array", "null"]));
            assert_eq!(
                kinds["items"]["enum"],
                json!(["saved", "scratch", "ghosttext"])
            );
            assert_eq!(kinds["minItems"], 1, "{kinds}");
            assert_eq!(kinds["maxItems"], 3);
        }
        let description = tool("find")["description"].as_str().unwrap();
        assert!(
            description.contains("matches:[{line,text,truncated}]")
                && description.contains("next_line"),
            "{description}"
        );
    }
}
