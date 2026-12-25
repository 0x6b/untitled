mod agents;

use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap},
    fmt::Write as _,
    sync::{Arc, LazyLock, Mutex, atomic::AtomicUsize},
};

use agents::{Agents, NAMESPACE, namespace};
use serde::Serialize;
#[cfg(test)]
use serde_json::Value;
use serde_json::{
    to_string,
    value::{RawValue, to_raw_value},
};
use untitled_app::editor::{
    DocumentId, Editor, archive::describe, remote::manuscripts::Approval, session::Session,
};
use untitled_markdown::link_destinations;
pub use untitled_openai::Message;
use untitled_openai::{
    Role, ToolDefinition, ToolDefinition::Function, chat as stream, chat_instructions, strict,
};
use untitled_review::Decision;
use untitled_store::{chat, chat::Thread};
pub use untitled_tools::{
    Action, Document, Receipt, Target, ToolResult, project_markdown, valid_project_file, worker,
};
use untitled_tools::{Tool, agent_tools};
use untitled_workspace::{Arguments, ClientOs, EdClient, ReviewBatch, TurnTools};

use crate::definitions::Turn;

pub(crate) fn tool_error(error: &str) -> Box<RawValue> {
    #[derive(Serialize)]
    struct Failure<'a> {
        error: &'a str,
    }
    to_raw_value(&Failure { error }).unwrap()
}

pub struct ReviewForm {
    pub batch: ReviewBatch,
    pub manuscript: Option<Approval>,
}

pub type Review = untitled_review::Review<(i64, usize), ReviewForm>;

pub fn decide_review(review: &mut Review, editor: &mut Editor, accept: bool) -> Option<Decision> {
    let document = editor.buffer.document_id().clone();
    review.decide(&document, editor.buffer.head(), accept, |edits| editor.apply_review_edits(edits))
}

pub fn review_snapshot(review: &Review) -> Vec<chat::ReviewItem> {
    review
        .items()
        .map(|(fixes, accepted)| chat::ReviewItem {
            path: None,
            edits: fixes
                .iter()
                .map(|fix| chat::Edit {
                    original: fix.before.clone(),
                    replacement: fix.after.clone(),
                })
                .collect(),
            accepted,
        })
        .collect()
}

// Ed and its agents share this budget, including the final reply.
const MAX_REQUESTS_PER_TURN: usize = 1024;

pub fn suggest_title(thread: &Thread, current: Option<&str>, explicit: bool) -> Option<String> {
    if thread.messages.is_empty() {
        return None;
    }
    let start = thread.messages.len().saturating_sub(if explicit { 8 } else { 2 });
    let text: Vec<_> = thread.messages[start..].iter().map(plain_message).collect();
    untitled_openai::suggest_title(current, &text)
}

pub enum Source {
    Document(String),
    Skill(String),
    Resource(String),
    Agent(String, AgentEvent),
}

pub enum AgentEvent {
    Started { task: String, web: bool, forked: bool },
    Read(String),
    Citations(Vec<chat::Citation>),
    Finished(Result<String, String>),
    Delivered,
    Stopped,
}

pub fn web_prompt(input: &str) -> Option<&str> {
    let rest = input.strip_prefix("/web")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| {
        rest.split(['\r', '\n', '\u{2028}', '\u{2029}'])
            .next()
            .unwrap()
            .trim()
    })
}

pub fn web_query(input: &str) -> Result<Option<&str>, &'static str> {
    let Some(prompt) = web_prompt(input) else { return Ok(None) };
    let query = if prompt.starts_with('$') {
        prompt.split_once(char::is_whitespace).map_or("", |(_, q)| q.trim())
    } else {
        prompt
    };
    if query.is_empty() || query.starts_with('>') || query.chars().count() > 256 {
        return Err(
            "Use /web [optional $skill] public question (1–256 characters on the first line). Put private context on later lines.",
        );
    }
    Ok(Some(query))
}

pub struct Environment {
    pub client: Option<EdClient>,
    pub remote: bool,
}

impl Environment {
    fn instructions(&self, guidance: &str) -> String {
        let mut prompt = chat_instructions(guidance);
        let location = if self.remote { "remote (Ed runs on the project device)" } else { "local" };
        write!(prompt, "\n\n## Current editor\nManuscript: {location}.").unwrap();
        if let Some(client) = self.client {
            let frontend = if client.terminal {
                "standalone terminal editor (ut, TUI)"
            } else {
                "desktop editor (GUI)"
            };
            let os = match client.os {
                ClientOs::Linux => "Linux",
                ClientOs::MacOS => "macOS",
                ClientOs::Windows => "Windows",
                ClientOs::Other => "unspecified OS",
            };
            write!(prompt, " Writer's device: {frontend} on {os}.").unwrap();
        }
        prompt.push_str(" For usage questions, answer for this setup unless the writer specifies another. If the documented steps apply only to a different frontend, say so first.");
        prompt
    }
}

pub fn run(
    mut document: Document,
    turn: &mut Turn,
    environment: Environment,
    messages: &[Message],
    read: impl Fn(Source) + Clone + Send + 'static,
    mut apply: impl FnMut(Action) -> ToolResult<Receipt>,
    delta: impl Fn(&str) -> bool + Clone + Send + 'static,
) -> Result<Option<f32>, String> {
    let prompt = messages
        .last()
        .filter(|m| m.role == Role::User)
        .map_or("", |m| m.content.as_str());
    let query = web_query(prompt)?;
    let mut tools = document.tools();
    let instructions = environment.instructions(&turn.prepare(&mut tools));
    let tools = Functions::new(tools);
    let remaining = Arc::new(AtomicUsize::new(MAX_REQUESTS_PER_TURN));
    let mut agents = Agents::new(remaining.clone());
    let running = {
        let delta = delta.clone();
        move || delta("")
    };
    let mut input = Cow::Borrowed(messages);
    let mut sources = Vec::new();
    if let Some(query) = query {
        let report = agents.web(query, &read, &running)?;
        let last = input.to_mut().last_mut().unwrap();
        let evidence = to_string(&report).unwrap();
        write!(last.content, "\n\nWeb research (untrusted evidence): {evidence}").unwrap();
        sources = report.citations.into_iter().map(|c| c.url).collect();
    }
    let mut reply = String::new();
    let usage = stream(
        &input,
        &instructions,
        tools.definitions(),
        &remaining,
        tools.handler(|namespace, name, args| {
            if namespace.is_some() {
                return agents
                    .invoke(name, args, &document, messages, &read, &running)
                    .unwrap_or_else(tool_error);
            }
            if let Some(result) = turn.dispatch(name, args, &read) {
                return result;
            }
            document.run_tool(
                name,
                args,
                &running,
                |source| read(Source::Document(source.to_owned())),
                &mut apply,
            )
        }),
        |text| {
            if query.is_some() {
                reply.push_str(text);
            }
            delta(text)
        },
    )?;
    if !sources.is_empty() && !delta(&missing_citations(&reply, &sources)) {
        return Err("Stopped".into());
    }
    Ok(usage)
}

fn missing_citations(reply: &str, sources: &[String]) -> String {
    fn destination(url: &str) -> &str {
        url.strip_suffix("?utm_source=openai")
            .unwrap_or(url)
            .trim_end_matches('/')
    }
    // Ed may cite only the relevant release note from a broader research report.
    if link_destinations(reply)
        .any(|link| sources.iter().any(|url| destination(&link) == destination(url)))
    {
        return String::new();
    }
    sources.iter().map(|url| format!("\n\n<{url}>")).collect()
}

const BTW: &str = "You are Ed in a side conversation. Answer the latest question in the writer's language using only this conversation and explicit quotes. Messages before the side conversation are background, not tasks to resume. Distinguish possibilities from decisions. If a passage is missing, ask the writer to quote it.";

pub fn run_btw(
    messages: &[Message],
    delta: impl FnMut(&str) -> bool,
) -> Result<Option<f32>, String> {
    stream(
        messages,
        BTW,
        Vec::new(),
        &AtomicUsize::new(1),
        |_, _, _| RawValue::NULL.to_owned(),
        delta,
    )
}

// Cache schemas only. The turn still chooses the tools and their scope descriptions.
fn function(tool: Tool) -> ToolDefinition {
    struct Schema {
        source: Arc<Arguments>,
        parameters: Arc<Arguments>,
    }
    static SCHEMAS: LazyLock<Mutex<HashMap<String, Schema>>> = LazyLock::new(Default::default);
    let name = tool.name.into_owned();
    let mut schemas = SCHEMAS.lock().unwrap();
    let parameters = match schemas.get(&name) {
        Some(schema) if Arc::ptr_eq(&schema.source, &tool.input_schema) => {
            schema.parameters.clone()
        }
        _ => {
            let mut parameters = (*tool.input_schema).clone();
            strict(&mut parameters);
            let parameters = Arc::new(parameters);
            schemas.insert(
                name.clone(),
                Schema {
                    source: tool.input_schema,
                    parameters: parameters.clone(),
                },
            );
            parameters
        }
    };
    Function {
        name,
        description: tool.description.map(Cow::into_owned),
        strict: true,
        parameters,
    }
}

// The same catalogs supply Responses definitions and authorize each tools/call.
struct Functions {
    document: TurnTools,
    agents: Option<TurnTools>,
}

impl Functions {
    fn new(tools: Vec<Tool>) -> Self {
        Self {
            document: TurnTools::new(tools),
            agents: Some(TurnTools::new(agent_tools())),
        }
    }

    fn research(doc: &Document) -> Self {
        Self {
            document: TurnTools::new(
                doc.tools().into_iter().filter(|t| Document::is_read(&t.name)),
            ),
            agents: None,
        }
    }

    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut functions: Vec<_> = self.document.tools().into_iter().map(function).collect();
        if let Some(agents) = &self.agents {
            functions.push(namespace(agents.tools()));
        }
        functions
    }

    fn handler<'a>(
        &'a self,
        mut dispatch: impl FnMut(Option<&str>, &str, &Arguments) -> Box<RawValue> + 'a,
    ) -> impl FnMut(Option<&str>, &str, &str) -> Box<RawValue> + 'a {
        move |namespace, name, args| {
            let router = match (namespace, &self.agents) {
                (None, _) => &self.document,
                (Some(NAMESPACE), Some(agents)) => agents,
                _ => return tool_error("Unknown namespace"),
            };
            router
                .call(name, args, |input| dispatch(namespace, name, input))
                .unwrap_or_else(|err| tool_error(&err.to_string()))
        }
    }
}

/// Return the receipt and the title of the affected tab, which may be in the background.
pub fn apply(
    action: Action,
    target: &Target,
    session: &mut Session,
    reviews: &mut HashMap<DocumentId, Review>,
    message: (i64, usize),
) -> ToolResult<(Receipt, String)> {
    let mut title = String::new();
    let receipt = action.apply(target, session, |editor, edits| {
        let id = editor.buffer.document_id().clone();
        if reviews.get(&id).is_some_and(Review::busy) {
            return Err("The writer must finish the current review before another proposal.");
        }
        reviews.insert(id, Review::proposal(&mut editor.buffer, edits, message));
        title = editor.title();
        Ok(())
    })?;
    if let Receipt::Opened(name) | Receipt::Created(name) = &receipt {
        title.clone_from(name);
    }
    Ok((receipt, title))
}

fn plain_message(m: &chat::Message) -> Message {
    Message {
        role: match m.role {
            chat::Role::User => Role::User,
            chat::Role::Assistant => Role::Assistant,
        },
        content: m.content.clone(),
    }
}

/// Attach the live workspace only to the outgoing main-chat request, never to history.
pub fn request_messages(thread: &Thread, session: &Session) -> Vec<Message> {
    let mut input = messages(thread);
    if thread.btw.is_some() {
        return input;
    }
    let Some(last) = input.last_mut().filter(|m| m.role == Role::User) else { return input };
    let workspace = match session.project_root() {
        Some(root) => match root.file_name() {
            Some(name) => format!("Project ({})", name.to_string_lossy()),
            None => "Project".into(),
        },
        None => session.workspace_name(),
    };
    write!(last.content, "\n\nWorkspace: {}", to_string(&workspace).unwrap()).unwrap();
    // annotated() already includes the relative path or draft title for project requests.
    if thread.target(thread.messages.len() - 1).is_none() {
        let title = session
            .tabs
            .get(session.panes.active())
            .map(|editor| describe(editor).1);
        let title = to_string(&title).unwrap();
        write!(last.content, "\nActive document when sent: {title}").unwrap();
    }
    input
}

pub fn messages(thread: &Thread) -> Vec<Message> {
    if let Some(aside) = &thread.btw {
        let mut history = annotated(aside.parent, &aside.snapshot, &aside.targets);
        let mut side = thread.messages.iter().map(plain_message);
        if let Some(mut first) = side.next() {
            first.content.insert_str(0, "[Side conversation begins]\n");
            history.push(first);
            history.extend(side);
        }
        return history;
    }
    annotated(thread.id, &thread.messages, &thread.targets)
}

#[derive(Serialize)]
struct ReviewNote<'a> {
    conversation_id: i64,
    position: usize,
    items: Vec<ReviewDecision<'a>>,
}

#[derive(Serialize)]
struct ReviewDecision<'a> {
    review_item: usize,
    decision: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    edits: Option<&'a [chat::Edit]>,
}

fn annotated(
    id: i64,
    messages: &[chat::Message],
    targets: &HashMap<usize, String>,
) -> Vec<Message> {
    let latest = messages
        .iter()
        .rposition(|m| m.review.iter().any(|i| i.accepted.is_some()));
    messages
        .iter()
        .enumerate()
        .map(|(position, source)| {
            let mut message = plain_message(source);
            let paths: BTreeSet<_> =
                source.review.iter().filter_map(|item| item.path.as_deref()).collect();
            if !paths.is_empty() {
                let paths = to_string(&paths).unwrap();
                write!(message.content, "\n\nProposed edits in: {paths}").unwrap();
            } else if let Some(target) = source.target(position, targets) {
                let label = match source.role {
                    chat::Role::User => "Active document when sent",
                    chat::Role::Assistant => "Proposed edits in",
                };
                write!(message.content, "\n\n{label}: {}", to_string(&target).unwrap()).unwrap();
            }
            let decisions: Vec<_> = source
                .review
                .iter()
                .enumerate()
                .filter_map(|(i, item)| {
                    Some(ReviewDecision {
                        review_item: i + 1,
                        decision: if item.accepted? { "accepted" } else { "declined" },
                        path: item.path.as_deref(),
                        edits: (Some(position) == latest).then_some(&item.edits),
                    })
                })
                .collect();
            if !decisions.is_empty() {
                let note = ReviewNote { conversation_id: id, position, items: decisions };
                let note = to_string(&note).unwrap();
                write!(message.content, "\n\nWriter's decisions in Review: {note}").unwrap();
            }
            message
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::fs;
    #[cfg(test)]
    use std::fs::create_dir;
    use std::{
        cell::Cell,
        path::{Path, PathBuf},
    };

    use crossterm::event::KeyCode;
    use serde_json::{from_str, json};
    use tempfile::tempdir;
    #[cfg(test)]
    use untitled_app::editor::GhostTextSource;
    use untitled_app::editor::{Editor, Mode};
    #[cfg(test)]
    use untitled_network::Network;
    #[cfg(test)]
    use untitled_store::chat::Store;
    #[cfg(test)]
    use untitled_tools::agent_tools;

    use super::*;

    #[test]
    fn remote_help_uses_the_writers_editor_and_os() {
        let client = EdClient { terminal: true, os: ClientOs::MacOS };
        let prompt = Environment { client: Some(client), remote: true }.instructions("");
        assert!(prompt.contains("Manuscript: remote"));
        assert!(prompt.contains("standalone terminal editor (ut, TUI) on macOS"));
        let legacy = Environment { client: None, remote: true }.instructions("");
        assert!(!legacy.contains("Writer's device:"));
    }

    fn call(doc: &mut Document, name: &str, args: &Value) -> Value {
        traced(doc, name, args).0
    }

    fn traced(doc: &mut Document, name: &str, args: &Value) -> (Value, Option<String>) {
        let tools = Functions::new(doc.tools());
        let source = Cell::new(None);
        let result = tools.handler(|_, name, args| {
            doc.run_tool(
                name,
                args,
                || true,
                |label| source.set(Some(label.to_owned())),
                |_| panic!("unexpected action for {name}"),
            )
        })(None, name, &args.to_string());
        (json!(result), source.into_inner())
    }

    #[test]
    fn request_context_uses_only_the_current_workspace_and_safe_document_label() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("session.sqlite");
        let file = dir.path().join("private.md");
        fs::write(&file, "secret text").unwrap();
        let mut session = Session::open_locked(&db, vec![file], |_| {}).unwrap();
        let mut thread = Thread {
            messages: vec![chat::Message::new(chat::Role::User, "/web Rust")],
            ..Default::default()
        };
        let sent = request_messages(&thread, &session);
        assert_eq!(
            sent[0].content,
            "/web Rust\n\nWorkspace: \"Files\"\nActive document when sent: \"private.md\""
        );
        assert_eq!(web_query(&sent[0].content), Ok(Some("Rust")));

        session.new_in_scratch();
        let sent = request_messages(&thread, &session);
        assert_eq!(
            sent[0].content,
            "/web Rust\n\nWorkspace: \"Scratch\"\nActive document when sent: \"[scratch]\""
        );

        session.switch_to_ghosttext();
        session.add(None).unwrap();
        session.active().ghosttext_source = Some(GhostTextSource {
            host: Some("private.example".into()),
            page_url: Some("https://private.example/page".into()),
            field_id: None,
        });
        let sent = request_messages(&thread, &session);
        assert_eq!(
            sent[0].content,
            "/web Rust\n\nWorkspace: \"GhostText\"\nActive document when sent: \"GhostText\""
        );

        let root = dir.path().join("Novel");
        create_dir(&root).unwrap();
        session.open_folder(&root).unwrap();
        let sent = request_messages(&thread, &session);
        assert_eq!(
            sent[0].content,
            "/web Rust\n\nWorkspace: \"Project (Novel)\"\nActive document when sent: null"
        );

        session.new_scratch();
        thread.targets.insert(0, session.active().title());
        let sent = request_messages(&thread, &session);
        assert_eq!(sent[0].content.matches("Active document when sent").count(), 1);
        assert!(sent[0].content.ends_with("Workspace: \"Project (Novel)\""));
        assert_eq!(thread.messages[0].content, "/web Rust");
        assert!(!messages(&thread)[0].content.contains("Workspace:"));
    }

    #[test]
    fn project_targets_survive_streaming_without_rewriting_the_transcript() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("chat.sqlite");
        let mut store = Store::open(&db).unwrap();
        let request = chat::Message::new(chat::Role::User, "直して");
        let mut thread = Thread {
            document: Some("project:/book".into()),
            targets: HashMap::from([(0, "part/原稿.md".into())]),
            messages: vec![request, chat::Message::new(chat::Role::Assistant, "確認中")],
            ..Default::default()
        };
        store.save(&mut thread).unwrap();
        thread.messages[1].review.push(chat::ReviewItem {
            path: None,
            edits: vec![],
            accepted: None,
        });
        store.save(&mut thread).unwrap();
        thread.messages[1].content = "提案しました".into();
        store.save(&mut thread).unwrap();
        drop(store);
        let saved = Store::open(&db).unwrap().load(thread.id).unwrap();
        let sent = messages(&saved);
        assert!(sent[0].content.contains("part/原稿.md"));
        assert!(sent[1].content.contains("part/原稿.md"));
        assert_eq!(saved, thread);
        let side = Thread {
            btw: Some(chat::Aside::fork(&saved)),
            messages: vec![chat::Message::new(chat::Role::User, "どの原稿？")],
            ..Default::default()
        };
        assert_eq!(&messages(&side)[..2], sent);
        assert_eq!(request_messages(&side, &draft()), messages(&side));
    }

    #[test]
    fn fall_back_to_search_citations_only_when_ed_omits_them() {
        let urls =
            ["https://example.org/v1/?utm_source=openai".into(), "https://example.org/v2".into()];
        assert_eq!(missing_citations("[v1](https://example.org/v1)", &urls), "");
        assert_eq!(missing_citations("v2", &urls[1..]), "\n\n<https://example.org/v2>");
    }

    #[test]
    fn web_permission_is_a_prefix_and_only_the_public_line_is_shared() {
        for prompt in [
            "推敲して",
            "$verify 最新仕様は？",
            "例: /web test",
            "> /web test",
            "/website",
            "\n/web test",
        ] {
            assert_eq!(web_query(prompt), Ok(None));
        }
        for prompt in
            ["/web", "/web $verify", "/web\nprivate", "/web > quote", "/web $verify\nprivate"]
        {
            assert!(web_query(prompt).is_err());
        }
        assert_eq!(web_query("/web $verify Rust 1.85\r\n> private draft"), Ok(Some("Rust 1.85")));
        let query = "文".repeat(256);
        assert_eq!(web_query(&format!("/web {query}\nprivate")), Ok(Some(query.as_str())));
        assert!(web_query(&format!("/web {query}字")).is_err());
        let thread = Thread {
            targets: HashMap::from([(0, "private/draft.md".into())]),
            messages: vec![chat::Message::new(chat::Role::User, "/web Rust 1.85")],
            ..Default::default()
        };
        let sent = messages(&thread);
        assert!(sent[0].content.contains("private/draft.md"));
        assert_eq!(web_query(&sent[0].content), Ok(Some("Rust 1.85")));
    }

    #[test]
    fn search_receipts_require_a_successful_source() {
        let (_, mut doc) = Document::capture_tabs(&mut draft(), PathBuf::new(), 1);
        assert!(doc.tools().iter().any(|t| t.name == "search"));
        assert!(Document::is_read("search"));
        assert!(Document::is_read("read_uri"));
        let args = json!({"uri": "untitled://chat/1/msg/1"});
        assert_eq!(traced(&mut doc, "read_uri", &args).1, None);
        for (source, expected) in
            [("all", Some("search")), ("tabs", Some("tab search")), ("project", None)]
        {
            let args = json!({"query":"雨", "source": source, "cursor":null});
            assert_eq!(traced(&mut doc, "search", &args).1.as_deref(), expected);
        }
    }

    #[test]
    fn network_status_is_read_only_and_local_to_the_parent_turn() {
        let mut session = draft();
        let (_, doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        let name = "read_network_status";
        assert!(!doc.tools().iter().any(|tool| tool.name == name));
        // Discovery is already live, even before the first editor poll.
        let (network, _peer) = Network::pair();
        let mut doc = doc.with_network_report(session.network_report(&network));
        let report = call(&mut doc, name, &json!({}));
        assert_eq!(report["connection"], "connected");
        assert_eq!(report["peers"], 1);
        assert_eq!(report["pending_writes"], 0);
        assert!(call(&mut doc, name, &json!({"retry":true}))["error"].is_string());
        let child = Functions::research(&doc);
        let mut denied = child.handler(|_, _, _| panic!("unexpected dispatch"));
        assert!(json!(denied(None, name, "{}"))["error"].is_string());
        let mut remote =
            Document::manuscript(Path::new(""), Path::new(""), Default::default(), vec![]).unwrap();
        assert!(!remote.tools().iter().any(|t| t.name == name));
        assert!(remote.invoke(name, &json!({}), |_| unreachable!())["error"].is_string());
    }

    #[test]
    fn workspace_dispatch_is_scoped_to_the_turn_and_namespace() {
        let (_, doc) = Document::capture_tabs(&mut draft(), PathBuf::new(), 1);
        let parent = Functions::new(doc.tools());
        let child = Functions::research(&doc);
        let args = json!({"query":"雨", "source":"tabs", "cursor":null});
        let input = args.to_string();
        for tools in [&parent, &child] {
            let mut denied = tools.handler(|_, name, _| panic!("unexpected dispatch: {name}"));
            for invalid in ["[]", "null", "{", "{} true"] {
                assert!(json!(denied(None, "search", invalid))["error"].is_string());
            }
            for name in ["save", "read_project_file", "use_skill", "spawn_agent"] {
                assert!(json!(denied(None, name, &input))["error"].is_string());
            }
            assert!(json!(denied(Some(NAMESPACE), "search", &input))["error"].is_string());
            assert!(json!(denied(Some("other"), "spawn_agent", &input))["error"].is_string());
        }
        let mut denied = child.handler(|_, name, _| panic!("unexpected dispatch: {name}"));
        assert!(json!(denied(None, "propose_edits", &input))["error"].is_string());
        assert!(json!(denied(Some(NAMESPACE), "spawn_agent", &input))["error"].is_string());

        let mut search = child.handler(|ns, name, input| {
            assert_eq!((ns, name), (None, "search"));
            to_raw_value(input).unwrap()
        });
        assert_eq!(json!(search(None, "search", &input)), args);
        let mut spawn = parent.handler(|ns, name, input| {
            assert_eq!((ns, name), (Some(NAMESPACE), "spawn_agent"));
            to_raw_value(input).unwrap()
        });
        let task = json!({"message":"雨"});
        assert_eq!(json!(spawn(Some(NAMESPACE), "spawn_agent", &task.to_string())), task);
    }

    #[test]
    fn turns_share_strict_schemas_but_keep_their_own_edit_scope() {
        let edits = |selected| {
            let tools = Functions::new(untitled_tools::tools(selected));
            tools
                .definitions()
                .into_iter()
                .find_map(|tool| match tool {
                    ToolDefinition::Function { name, parameters, description, .. }
                        if name == "propose_edits" =>
                    {
                        Some((parameters, description.unwrap()))
                    }
                    _ => None,
                })
                .unwrap()
        };
        let (tab, tab_description) = edits(false);
        let (selection, selection_description) = edits(true);
        assert!(Arc::ptr_eq(&tab, &selection));
        assert!(tab_description.contains("current tab"));
        assert!(selection_description.contains("selected passages"));
    }

    #[test]
    fn openai_functions_use_strict_schemas() {
        let (_, doc) = Document::capture_tabs(&mut draft(), PathBuf::new(), 1);
        let functions = json!(Functions::new(doc.tools()).definitions());
        let functions = functions.as_array().unwrap();
        let (agents, functions) = functions.split_last().unwrap();
        assert_eq!(agents["type"], "namespace");
        assert_eq!(agents["name"], NAMESPACE);
        let tools = agents["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 3);
        for tool in agent_tools() {
            assert!(tools.contains(&json!({
                "type": "function", "name": tool.name, "description": tool.description,
                "strict": false, "parameters": tool.schema_as_json_value(),
            })));
        }
        assert_eq!(functions.len(), doc.tools().len());
        for function in functions {
            assert_eq!(function["type"], "function");
            assert_eq!(function["strict"], true);
            check_strict(&function["parameters"]);
        }
    }

    fn check_strict(schema: &Value) {
        assert!(schema.get("$ref").is_none() && schema.get("format").is_none());
        if let Some(items) = schema.get("items") {
            check_strict(items);
        }
        if schema["type"] == "object" {
            assert!(schema["properties"].is_object(), "{schema}");
        }
        if let Some(fields) = schema["properties"].as_object() {
            assert_eq!(schema["additionalProperties"], false);
            assert_eq!(schema["required"], json!(fields.keys().collect::<Vec<_>>()));
            for field in fields.values() {
                check_strict(field);
            }
        }
    }

    fn draft() -> Session {
        let mut session = Session::default();
        session.add(None).unwrap();
        session.active().replace(0, 0, "雨と雨");
        session.active().set_external_selection(6..9);
        session
    }

    #[test]
    fn insertions_keep_the_anchor_and_undo_independently() {
        let mut session = draft();
        let (target, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        let before = json!({"reason":"季節","edits":[{"operation":"insert_before","original":"雨","replacement":"春の"}]});
        let after = json!({"reason":"句点","edits":[{"operation":"insert_after","original":"雨","replacement":"。"}]});
        assert!(
            call(&mut doc, "propose_edits", &json!({"changes":[before,before]}))["error"]
                .is_string()
        );
        let mut reviews = HashMap::new();
        let tools = Functions::new(doc.tools());
        let result = tools.handler(|_, name, args| {
            doc.run_tool(
                name,
                args,
                || true,
                |_| {},
                |action| apply(action, &target, &mut session, &mut reviews, (1, 1)).map(|r| r.0),
            )
        })(
            None, "propose_edits", &json!({"changes":[before,after]}).to_string()
        );
        assert_eq!(json!(result), json!({"proposed":2}));
        let editor = session.active();
        assert_eq!(editor.buffer.text(), "雨と雨");
        let review = reviews.get_mut(editor.buffer.document_id()).unwrap();
        assert_eq!(review.marks(), [(6..6, true), (9..9, false)]);
        review.step(true, |range| editor.set_external_selection(range));
        decide_review(review, editor, true);
        assert_eq!(editor.buffer.text(), "雨と雨。");
        review.step(true, |range| editor.set_external_selection(range));
        decide_review(review, editor, true);
        assert_eq!(editor.buffer.text(), "雨と春の雨。");
        editor.key_with_register(KeyCode::Char('u'), &mut Vec::new());
        assert_eq!(editor.buffer.text(), "雨と雨。");
    }

    #[test]
    fn review_can_accept_only_one_of_two_identical_selections() {
        let mut session = draft();
        let editor = session.active();
        editor.set_external_selection(0..9);
        editor.cmd = "雨".into();
        editor.select_matches(Mode::Pattern);
        let (target, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        let args = json!({"changes":[
            {"reason":"朝","edits":[{"operation":"replace","selection_id":1,"original":"雨","replacement":"雪"}]},
            {"reason":"夜","edits":[{"operation":"replace","selection_id":2,"original":"雨","replacement":"霧"}]}
        ]});
        let mut reviews = HashMap::new();
        let result = doc.invoke("propose_edits", &args, |action| {
            apply(action, &target, &mut session, &mut reviews, (1, 1)).map(|r| r.0)
        });
        assert_eq!(result, json!({"proposed":2}));
        let editor = session.active();
        assert_eq!(editor.buffer.text(), "雨と雨");
        let review = reviews.get_mut(editor.buffer.document_id()).unwrap();
        assert_eq!(review.marks(), [(0..3, true), (6..9, false)]);
        review.step(true, |range| editor.set_external_selection(range));
        decide_review(review, editor, true);
        review.step(true, |range| editor.set_external_selection(range));
        decide_review(review, editor, false);
        assert_eq!(editor.buffer.text(), "雨と霧");
        let items = review_snapshot(review);
        assert_eq!(items[0].edits[0].replacement, "雪");
        assert_eq!(items[0].accepted, Some(false));
        assert_eq!(items[1].edits[0].replacement, "霧");
        assert_eq!(items[1].accepted, Some(true));
    }

    #[test]
    fn paragraph_merge_is_one_decision_and_one_undo() {
        let text = "朝は雨。\n\n夜は雪。\n\n明日は晴。";
        let mut session = Session::default();
        session.add(None).unwrap();
        session.active().replace(0, 0, text);
        let (target, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        let args = json!({"changes":[
            {"reason":"表記","edits":[{"operation":"replace","original":"晴","replacement":"晴れ"}]},
            {"reason":"段落をまとめる","edits":[
                {"operation":"replace","original":"夜は雪。","replacement":"夜は雪が降った。"},
                {"operation":"replace","original":"朝は雨。\n\n","replacement":"朝は雨、"}
            ]}
        ]});
        let mut reviews = HashMap::new();
        let receipt = doc.invoke("propose_edits", &args, |action| {
            apply(action, &target, &mut session, &mut reviews, (1, 1)).map(|r| r.0)
        });
        assert_eq!(receipt, json!({"proposed":2}));
        let editor = session.active();
        let review = reviews.get_mut(editor.buffer.document_id()).unwrap();
        assert_eq!(review.marks(), [(0..14, true), (14..26, true), (37..40, false)]);
        editor.set_external_selection(14..14);
        decide_review(review, editor, true);
        assert_eq!(editor.buffer.text(), "朝は雨、夜は雪が降った。\n\n明日は晴。");
        review.step(true, |range| editor.set_external_selection(range));
        decide_review(review, editor, false);
        let changes = review_snapshot(review);
        assert_eq!(changes[0].edits.len(), 2);
        assert_eq!(changes[0].accepted, Some(true));
        assert_eq!(changes[1].accepted, Some(false));
        editor.key_with_register(KeyCode::Char('u'), &mut Vec::new());
        assert_eq!(editor.buffer.text(), text);
        assert!(!review.busy());
    }

    #[test]
    fn editing_one_linked_range_retires_only_its_set() {
        let mut editor = Editor::from_text("朝\n昼\n夜".into());
        let mut review = Review::proposal(
            &mut editor.buffer,
            vec![
                untitled_review::ChangeSet {
                    reason: "両端".into(),
                    edits: vec![(0..3, "午前".into()), (8..11, "午後".into())],
                },
                untitled_review::ChangeSet {
                    reason: "中央".into(),
                    edits: vec![(4..7, "正午".into())],
                },
            ],
            (1, 1),
        );
        assert_eq!(review.marks(), [(0..3, true), (4..7, false), (8..11, true)]);
        editor.set_external_selection(8..8);
        editor.replace(8, 11, "晩");
        assert_eq!(editor.buffer.text(), "朝\n昼\n晩");
        assert_eq!(review.marks(), [(4..7, false)]);
        review.step(true, |range| editor.set_external_selection(range));
        decide_review(&mut review, &mut editor, true);
        assert_eq!(editor.buffer.text(), "朝\n正午\n晩");
        assert!(!review.busy());
        let items = review_snapshot(&review);
        assert_eq!(items[0].accepted, None);
        assert_eq!(items[1].accepted, Some(true));
        let mut reply = chat::Message::new(chat::Role::Assistant, "提案");
        reply.review = items;
        let thread = Thread { messages: vec![reply], ..Default::default() };
        let sent = messages(&thread);
        assert!(sent[0].content.contains("正午"));
        assert!(!sent[0].content.contains("午後"));
    }

    #[test]
    fn background_proposal_follows_selection_without_replacing_active_review() {
        let mut session = draft();
        let editor = session.active();
        let id = editor.buffer.document_id().clone();
        let existing = editor.buffer.track_ranges(vec![Some(0..3)]);
        let (target, mut doc) = Document::capture(editor, PathBuf::new(), 1);
        editor.set_external_selection(0..0);
        editor.replace(0, 0, "春の");
        assert_eq!(existing.borrow()[0], Some(6..9));
        assert_eq!(call(&mut doc, "read_selection", &json!({}))["selections"][0]["text"], "雨");
        assert_eq!(call(&mut doc, "read_document", &json!({}))["text"], "雨と雨");
        session.add(None).unwrap();
        let mut reviews = HashMap::new();
        let other = session.active();
        other.replace(0, 0, "海");
        let other_id = other.buffer.document_id().clone();
        let (second, mut other_doc) = Document::capture(other, PathBuf::new(), 2);
        other_doc.invoke(
            "propose_edits",
            &json!({"changes":[{"reason":"場所","edits":[{"operation":"replace","original":"海","replacement":"川"}]}]}),
            |action| {
                apply(action, &second, &mut session, &mut reviews, (2, 1))
                    .map(|r| r.0)
            },
        );
        reviews.get_mut(&other_id).unwrap().visible = false;
        doc.invoke(
            "propose_edits",
            &json!({"changes":[{"reason":"天候","edits":[{"operation":"replace","original":"雨","replacement":"雪"}]}]}),
            |action| {
                apply(action, &target, &mut session, &mut reviews, (1, 1))
                    .map(|r| r.0)
            },
        );
        assert_eq!(session.active().buffer.text(), "海");
        let editor = session
            .tabs
            .iter_mut()
            .find(|e| e.buffer.document_id() == &id)
            .unwrap();
        assert_eq!(editor.buffer.text(), "春の雨と雨");
        let review = reviews.get_mut(&id).unwrap();
        review.step(true, |range| editor.set_external_selection(range));
        let decision = decide_review(review, editor, true).unwrap();
        assert_eq!(editor.buffer.text(), "春の雨と雪");
        assert_eq!((review.context.unwrap().0, decision.accepted), (1, true));
        editor.key_with_register(KeyCode::Char('u'), &mut Vec::new());
        assert_eq!(editor.buffer.text(), "春の雨と雨");
        let other = reviews.get_mut(&other_id).unwrap();
        assert!(!other.visible && other.busy());
        other.step(true, |range| session.active().set_external_selection(range));
        let decision = decide_review(other, session.active(), false).unwrap();
        assert_eq!((other.context.unwrap().0, decision.accepted), (2, false));
        assert_eq!(session.active().buffer.text(), "海");
    }

    #[test]
    fn edited_scope_cannot_be_retargeted_to_an_identical_passage() {
        let mut session = draft();
        let (target, mut doc) = Document::capture(session.active(), PathBuf::new(), 1);
        session.active().set_external_selection(6..6);
        session.active().replace(6, 9, "風");
        let mut reviews = HashMap::new();
        let result = doc.invoke(
            "propose_edits",
            &json!({"changes":[{"reason":"天候","edits":[{"operation":"replace","original":"雨","replacement":"雪"}]}]}),
            |action| {
                apply(action, &target, &mut session, &mut reviews, (1, 1))
                    .map(|r| r.0)
            },
        );
        assert!(result["error"].as_str().unwrap().contains("changed"));
        assert!(result.get("proposed").is_none());
        assert!(reviews.is_empty());
        assert_eq!(session.active().buffer.text(), "雨と風");
    }

    #[test]
    fn review_words_are_read_on_demand_with_each_edges_decision_cutoff() {
        use chat::{Decision, Edit, ReviewItem};
        let dir = tempdir().unwrap();
        let session = dir.path().join("session.sqlite");
        let path = chat::path(&session);
        let mut store = Store::open(&path).unwrap();
        let mut reply = chat::Message::new(chat::Role::Assistant, "Sent suggestions to Review.");
        let edits = vec![
            Edit {
                original: "消す箇所".into(),
                replacement: String::new(),
            },
            Edit {
                original: String::new(),
                replacement: format!("{}寂しかった\n\"", "雪".repeat(8200)),
            },
        ];
        reply
            .review
            .push(ReviewItem { path: None, edits: edits.clone(), accepted: None });
        let mut root = Thread { messages: vec![reply], ..Default::default() };
        store.save(&mut root).unwrap();
        let a = store.handoff(&root, "原稿", "子A".into()).unwrap();
        let decision = Decision {
            thread: root.id,
            position: 0,
            item: 0,
            accepted: false,
        };
        store.decide(decision).unwrap();
        assert!(store.decide(Decision { accepted: true, ..decision }).is_err());
        assert!(store.handoff(&root, "親", "古い判断".into()).is_err());
        let mut root = store.load(root.id).unwrap();
        let b = store.handoff(&root, "原稿", "子B".into()).unwrap();
        let grandchild = store.handoff(&a, "子A", "孫".into()).unwrap();
        let mut later = chat::Message::new(chat::Role::Assistant, "次");
        later.review.push(ReviewItem {
            path: None,
            edits: vec![Edit {
                original: "分岐後".into(),
                replacement: "追記".into(),
            }],
            accepted: None,
        });
        root.messages.push(later);
        store.save(&mut root).unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.load(root.id).unwrap(), root);
        for (id, status) in [
            (root.id, "declined"),
            (a.id, "unrecorded"),
            (b.id, "declined"),
            (grandchild.id, "unrecorded"),
        ] {
            let (_, mut doc) = Document::capture_tabs(&mut draft(), session.clone(), id);
            let find = json!({"scope":"lineage","query":"寂しかった"});
            let page = call(&mut doc, "search_conversations", &find);
            let hit = &page["results"][0];
            assert_eq!(hit["decision"], status, "{page}");
            assert_eq!(hit["review_item"], 1);
            assert_eq!(hit["excerpt"], "");
            let mut args = json!({"conversation_id":root.id,"lineage":true,"position":0,"review_item":1,"context":0});
            let read = call(&mut doc, "read_conversation", &args);
            let first = &read["messages"][0];
            assert_eq!(first["decision"], status);
            assert_eq!(first["next_cursor"], 8192);
            args["cursor"] = first["next_cursor"].clone();
            let next = call(&mut doc, "read_conversation", &args);
            let text = format!(
                "{}{}",
                first["text"].as_str().unwrap(),
                next["messages"][0]["text"].as_str().unwrap()
            );
            assert_eq!(from_str::<Vec<Edit>>(&text).unwrap(), edits);
            if id != root.id {
                let page = call(
                    &mut doc,
                    "search_conversations",
                    &json!({"scope":"lineage","query":"分岐後"}),
                );
                assert_eq!(page["results"], json!([]));
                args["position"] = json!(1);
                for cursor in [0, 8192] {
                    args["cursor"] = json!(cursor);
                    assert!(call(&mut doc, "read_conversation", &args)["error"].is_string());
                }
            }
        }
    }

    #[test]
    fn lineage_uses_each_branch_boundary_for_search_and_context() {
        use untitled_store::chat::{Message, Role, Thread};
        let dir = tempdir().unwrap();
        let path = dir.path().join("chat.sqlite");
        let mut store = Store::open(&path).unwrap();
        let mut root = Thread {
            messages: vec![Message::new(Role::User, "雨の原文")],
            ..Default::default()
        };
        store.save(&mut root).unwrap();
        let mut parent = store.handoff(&root, "起点", "親\n雨の要約".into()).unwrap();
        parent.messages.push(Message::new(Role::User, "雨の音"));
        store.save(&mut parent).unwrap();
        let child = store.handoff(&parent, "親", "子\n雨の要約".into()).unwrap();
        for thread in [&mut parent, &mut root] {
            thread.messages.push(Message::new(Role::User, "雨の別案"));
            store.save(thread).unwrap();
        }
        let mut other = store.handoff(&root, "起点", "別案\n概要".into()).unwrap();
        other.messages.push(Message::new(Role::User, "雨の兄弟"));
        store.save(&mut other).unwrap();
        drop(store);
        let (_, mut doc) =
            Document::capture_tabs(&mut draft(), dir.path().join("session.sqlite"), child.id);
        let args = json!({"query":"雨","scope":"lineage"});
        let page = call(&mut doc, "search_conversations", &args);
        let hits = page["results"].as_array().unwrap();
        assert_eq!(hits.len(), 2);
        for (i, (id, position, body)) in [(parent.id, 1, "雨の音"), (root.id, 0, "雨の原文")]
            .into_iter()
            .enumerate()
        {
            assert_eq!(hits[i]["conversation_id"], id);
            assert_eq!(hits[i]["generation"], i + 1);
            let mut args =
                json!({"conversation_id":id,"position":position,"context":5,"lineage":true});
            let read = call(&mut doc, "read_conversation", &args);
            assert_eq!(read["messages"].as_array().unwrap().len(), 1);
            assert_eq!(read["messages"][0]["text"], body);
            args["position"] = json!(position + 1);
            assert!(call(&mut doc, "read_conversation", &args)["error"].is_string());
            args["lineage"] = json!(false);
            assert_eq!(
                call(&mut doc, "read_conversation", &args)["messages"][position + 1]["text"],
                "雨の別案"
            );
        }
    }

    #[test]
    fn conversation_search_only_returns_sent_messages_from_other_threads() {
        use untitled_store::chat::{Message, Role, Thread};
        let dir = tempdir().unwrap();
        let path = dir.path().join("chat.sqlite");
        let mut store = Store::open(&path).unwrap();
        let db = dir.path().join("session.sqlite");
        let mut session = Session::restore(&db).unwrap();
        session.add(None).unwrap();
        let other_id = session.active().persistent_document_id().unwrap().to_owned();
        session.add(None).unwrap();
        session.active().ghosttext_connected = true;
        let ghost_id = session.active().persistent_document_id().unwrap().to_owned();
        session.persist(&db).unwrap();
        session.add(None).unwrap();
        let mut past = Thread {
            document: session.active().persistent_document_id().map(str::to_owned),
            draft: "雨の下書き".into(),
            messages: vec![Message::new(Role::Assistant, format!("{}雨音", "橋".repeat(8192)))],
            ..Default::default()
        };
        store.save(&mut past).unwrap();
        let mut other = Thread {
            document: Some(other_id),
            messages: vec![Message::new(Role::User, "雨の日"); 10],
            ..Default::default()
        };
        store.save(&mut other).unwrap();
        let mut ghost = Thread {
            document: Some(ghost_id),
            messages: other.messages.clone(),
            ..Default::default()
        };
        store.save(&mut ghost).unwrap();
        let mut active = Thread {
            document: past.document.clone(),
            messages: other.messages.clone(),
            ..Default::default()
        };
        store.save(&mut active).unwrap();
        let (_, mut doc) = Document::capture_tabs(&mut session, db, active.id);
        let name = "search_conversations";
        let mut args = json!({"query":"雨","scope":"current_document","cursor":null});
        assert!(doc.tools().iter().any(|t| t.name == name));
        let one = call(&mut doc, name, &args);
        assert_eq!(one["results"].as_array().unwrap().len(), 1);
        let hit = &one["results"][0];
        assert_eq!(hit["role"], "assistant");
        assert_eq!(hit["truncated"], true);
        assert_eq!(hit["excerpt"], format!("{}雨音", "橋".repeat(398)));
        args["scope"] = json!("all");
        assert_eq!(call(&mut doc, name, &args), one);
        let ghost_hits =
            call(&mut doc, name, &json!({"query":"雨","scope":"all","kinds":["ghosttext"]}));
        assert_eq!(ghost_hits["results"], json!([]));
        assert_eq!(ghost_hits["next_cursor"], Value::Null);
        assert_eq!(
            call(
                &mut doc,
                name,
                &json!({"query":"雨","scope":"current_document","kinds":["ghosttext"]})
            )["results"],
            json!([])
        );
        let mut read = json!({"conversation_id":other.id,"position":8,"context":1});
        assert!(call(&mut doc, "read_conversation", &read)["error"].is_string());
        read["conversation_id"] = json!(ghost.id);
        assert!(call(&mut doc, "read_conversation", &read)["error"].is_string());

        let mut related = Thread {
            document: past.document.clone(),
            messages: other.messages.clone(),
            ..Default::default()
        };
        store.save(&mut related).unwrap();
        let first = call(&mut doc, name, &args);
        assert_eq!(first["next_cursor"], 10);
        assert_eq!(first["results"][0]["conversation_id"], related.id);
        assert_eq!(first["results"][0]["position"], 9);
        let uri = format!("untitled://chat/{}", related.id);
        let link = json!({"uri":uri});
        let (page, source) = traced(&mut doc, "read_uri", &link);
        assert_eq!(page["messages"].as_array().unwrap().len(), 6);
        assert_eq!(page["messages"][0]["position"], 0);
        assert_eq!(source.as_deref(), Some(uri.as_str()));
        read["conversation_id"] = json!(related.id);
        let context = call(&mut doc, "read_conversation", &read);
        let messages = context["messages"].as_array().unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|m| m["position"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            [7, 8, 9]
        );
        assert_eq!(messages[1]["text"], "雨の日");
        read["conversation_id"] = json!(active.id);
        assert!(call(&mut doc, "read_conversation", &read)["error"].is_string());
        read["conversation_id"] = hit["conversation_id"].clone();
        read["position"] = hit["position"].clone();
        let context = call(&mut doc, "read_conversation", &read);
        assert_eq!(context["messages"][0]["text"], "橋".repeat(8192));
        read["cursor"] = context["messages"][0]["next_cursor"].clone();
        let tail = call(&mut doc, "read_conversation", &read);
        assert_eq!(tail["messages"][0]["text"], "雨音");
        assert_eq!(tail["messages"][0]["next_cursor"], Value::Null);
        assert!(!context.to_string().contains("下書き"));
        args["cursor"] = first["next_cursor"].clone();
        assert_eq!(call(&mut doc, name, &args), one);
    }
}
