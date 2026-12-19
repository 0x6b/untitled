use std::collections::HashMap;

use serde_json::Value;
use untitled_core::editor::{DocumentId, session::Session};
pub use untitled_openai::Message;
use untitled_openai::{ChatUsage, chat as stream, function};
use untitled_store::{chat, chat::Thread};
use untitled_tools::Tool;
pub use untitled_tools::{Action, Document, Receipt, Target, ToolResult};

use crate::{definitions::Turn, review::Review};

pub fn suggest_title(mut thread: Thread, current: Option<&str>, explicit: bool) -> Option<String> {
    if thread.messages.is_empty() {
        return None;
    }
    let start = thread.messages.len().saturating_sub(if explicit { 8 } else { 2 });
    thread.messages.drain(..start);
    untitled_openai::suggest_title(current, &messages(&thread, None))
}

pub fn run(
    mut document: Document,
    mut turn: Turn,
    messages: &[Message],
    mut read: impl FnMut(String),
    mut apply: impl FnMut(Action) -> ToolResult<Receipt>,
    delta: impl FnMut(&str) -> bool,
) -> Result<(), String> {
    let mut tools = functions(&document);
    let instructions = turn.prepare(&mut tools);
    stream(
        messages,
        &instructions,
        tools,
        |name, args| {
            if let Some(result) = turn.invoke(name, args) {
                if result.get("error").is_none() {
                    read(if name == "use_skill" {
                        format!("/{} (auto)", args["name"].as_str().unwrap())
                    } else {
                        args["path"].as_str().unwrap().to_owned()
                    });
                }
                return result;
            }
            if let Some(source) = read_source(&document, name, args) {
                read(source.into());
            }
            document.invoke(name, args, &mut apply)
        },
        delta,
    )
}

fn functions(document: &Document) -> Value {
    definitions(document.tools())
}

pub fn chat_usage(selected: bool, turn: &Turn) -> Option<ChatUsage> {
    let mut tools = definitions(untitled_tools::tools(selected));
    let local = turn.prepare(&mut tools);
    ChatUsage::new(&tools, &local)
}

fn definitions(tools: Vec<Tool>) -> Value {
    tools
        .into_iter()
        .map(|tool| function(tool.name, &tool.description, tool.input_schema))
        .collect()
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

pub fn messages(thread: &Thread, review: Option<&Review>) -> Vec<Message> {
    let mut messages = thread.messages.clone();
    if let Some((position, feedback)) = review.and_then(|r| r.feedback_context(thread.id))
        && let Some(message) = messages.get_mut(position)
    {
        message.content.push_str("\n\nWriter's decisions in Review: ");
        message.content.push_str(&feedback);
    }
    messages
        .into_iter()
        .map(|m| Message {
            role: match m.role {
                chat::Role::User => untitled_openai::Role::User,
                chat::Role::Assistant => untitled_openai::Role::Assistant,
            },
            content: m.content,
        })
        .collect()
}

fn read_source(document: &Document, name: &str, args: &Value) -> Option<&'static str> {
    Some(match name {
        "read_selection" => "selection",
        "read_document"
            if !args["document_id"].is_null()
                && args["document_id"].as_str() != document.current_id() =>
        {
            "other tabs"
        }
        "read_document" => "tab text",
        "get_outline" => "outline",
        "find" => "matches",
        "search_conversations" if args["scope"] == "lineage" => "prior chats in this handoff",
        "read_conversation" if args["lineage"] == true => "prior chats in this handoff",
        "search_conversations" | "read_conversation" => "past chats",
        "list_documents" | "search_history" | "list_revisions" | "read_revision"
        | "diff_revisions" | "restore_revision" | "open_document" => "history",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crossterm::event::KeyCode;
    use serde_json::{from_str, json};
    use tempfile::tempdir;
    use untitled_core::editor::{Editor, Mode};
    #[cfg(test)]
    use untitled_store::chat::Store;

    use super::*;

    fn call(doc: &mut Document, name: &str, args: &Value) -> Value {
        doc.invoke(name, args, |_| panic!("unexpected action for {name}"))
    }

    #[test]
    fn openai_functions_use_strict_schemas() {
        let (_, doc) = Document::capture_tabs(&mut draft(), PathBuf::new(), 1);
        let functions = functions(&doc);
        let functions = functions.as_array().unwrap();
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
        let result = doc.invoke("propose_edits", &json!({"changes":[before,after]}), |action| {
            apply(action, &target, &mut session, &mut reviews, (1, 1)).map(|r| r.0)
        });
        assert_eq!(result, json!({"proposed":2}));
        let editor = session.active();
        let review = reviews.get_mut(editor.buffer.document_id()).unwrap();
        assert_eq!(review.marks(), [(6..6, true), (9..9, false)]);
        review.step(editor, true);
        review.decide(editor, true);
        assert_eq!(editor.buffer.text(), "雨と雨。");
        review.step(editor, true);
        review.decide(editor, true);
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
        review.step(editor, true);
        review.decide(editor, true);
        review.step(editor, true);
        review.decide(editor, false);
        assert_eq!(editor.buffer.text(), "雨と霧");
        assert_eq!(review.feedback(1).unwrap().1, "Accepted: 1 · Declined: 1");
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
        review.decide(editor, true);
        assert_eq!(editor.buffer.text(), "朝は雨、夜は雪が降った。\n\n明日は晴。");
        review.step(editor, true);
        review.decide(editor, false);
        let (_, feedback) = review.feedback_context(1).unwrap();
        let (summary, changes) = feedback.split_once('\n').unwrap();
        assert_eq!(summary, "Accepted: 1 · Declined: 1");
        let changes: Value = from_str(changes).unwrap();
        assert_eq!(changes[0]["edits"].as_array().unwrap().len(), 2);
        assert_eq!(changes[1]["decision"], "declined");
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
                untitled_tools::ChangeSet {
                    reason: "両端".into(),
                    edits: vec![(0..3, "午前".into()), (8..11, "午後".into())],
                },
                untitled_tools::ChangeSet {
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
        review.step(&mut editor, true);
        review.decide(&mut editor, true);
        assert_eq!(editor.buffer.text(), "朝\n正午\n晩");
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
        review.step(editor, true);
        review.decide(editor, true);
        assert_eq!(editor.buffer.text(), "春の雨と雪");
        assert_eq!(review.feedback(1).unwrap().1, "Accepted: 1 · Declined: 0");
        editor.key_with_register(KeyCode::Char('u'), &mut Vec::new());
        assert_eq!(editor.buffer.text(), "春の雨と雨");
        let other = reviews.get_mut(&other_id).unwrap();
        assert!(!other.visible && other.busy());
        other.step(session.active(), true);
        other.decide(session.active(), false);
        assert_eq!(other.feedback(2).unwrap().1, "Accepted: 0 · Declined: 1");
        assert!(other.feedback(1).is_none());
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
        let first = call(&mut doc, name, &args);
        assert_eq!(first["next_cursor"], 10);
        assert_eq!(first["results"][0]["conversation_id"], other.id);
        assert_eq!(first["results"][0]["position"], 9);
        let ghost_hits =
            call(&mut doc, name, &json!({"query":"雨","scope":"all","kinds":["ghosttext"]}));
        assert_eq!(ghost_hits["results"][0]["conversation_id"], ghost.id);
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
