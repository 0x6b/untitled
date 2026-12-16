use super::{Arc, DocumentId, Editor, InputOrigin, Range, Rc, Review, Session};
use crate::review::Graphemes;
use lines::{Lines, Matches, Outline, SelectionPage, TextPage};
use std::{collections::HashMap, path::PathBuf};
use tools::{CreateScratch, Cursor, Find, GetOutline, ProposeEdits, ReadDocument};
mod history;
mod lines;
mod tools;
use serde_json::{Value, json};
use untitled_core::editor::{TrackedRanges, archive};

type ToolResult<T> = Result<T, &'static str>;

#[derive(serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Receipt {
    Proposed(usize),
    Created(String),
    Opened(String),
}

// Only the immutable snapshot crosses into the network worker.
pub(super) struct Target {
    document: DocumentId,
    scope: Rc<TrackedRanges>,
    snapshot: Arc<String>,
    original: Range<usize>,
}

struct Tab {
    title: String,
    kind: archive::Kind,
    text: Arc<String>,
}

pub(super) struct Document {
    text: Arc<String>,
    tabs: std::collections::BTreeMap<String, Tab>,
    selection: Range<usize>,
    current: Option<String>,
    history: PathBuf,
    thread: i64,
    acted: bool,
}

pub(super) enum Update {
    Text(String),
    Read(&'static str),
    Apply(Action),
}

pub(super) enum Action {
    Edits(Vec<(Range<usize>, String, String)>),
    Scratch(String),
    Open(String),
}

pub(super) fn label(editor: &Editor) -> String {
    let title = editor.title();
    if editor.external_selection().is_empty() {
        title
    } else {
        format!("Selection · {title}")
    }
}

impl Document {
    pub fn capture_tabs(session: &mut Session, history: PathBuf, thread: i64) -> (Target, Self) {
        let (target, mut doc) = Self::capture(session.active(), history, thread);
        doc.tabs = session
            .tabs
            .iter()
            .filter_map(|e| {
                let (kind, title) = archive::describe(e);
                Some((
                    e.persistent_document_id()?.to_owned(),
                    Tab {
                        kind,
                        title,
                        text: e.buffer.snapshot(),
                    },
                ))
            })
            .collect();
        (target, doc)
    }

    fn capture(editor: &mut Editor, history: PathBuf, thread: i64) -> (Target, Self) {
        let text = editor.buffer.snapshot();
        let selection = editor.external_selection();
        let scope = if selection.is_empty() {
            0..text.len()
        } else {
            selection.clone()
        };
        let target = Target {
            document: editor.buffer.document_id().clone(),
            original: scope.clone(),
            snapshot: text.clone(),
            scope: editor.buffer.track_ranges(vec![Some(scope)]),
        };
        (
            target,
            Self {
                text,
                tabs: Default::default(),
                selection,
                current: editor.persistent_document_id().map(str::to_owned),
                history,
                thread,
                acted: false,
            },
        )
    }

    fn scope(&self) -> Range<usize> {
        if self.selection.is_empty() {
            0..self.text.len()
        } else {
            self.selection.clone()
        }
    }

    fn invoke(
        &mut self,
        name: &str,
        args: &Value,
        apply: impl FnOnce(Action) -> ToolResult<Receipt>,
    ) -> Value {
        self.dispatch(name, args, apply)
            .unwrap_or_else(|error| json!({"error":error}))
    }

    fn read_selection(&self, args: Cursor) -> ToolResult<SelectionPage> {
        if self.selection.is_empty() {
            return Err("No selection. Use read_document.");
        }
        Lines::new(&self.text).selection(self.selection.clone(), args.cursor.unwrap_or_default())
    }

    fn read_document(&self, args: ReadDocument) -> ToolResult<TextPage> {
        let text = match args.document_id {
            None => &self.text,
            Some(id) => {
                &self
                    .tabs
                    .get(&id)
                    .ok_or("Tab not open; use read_revision for saved text")?
                    .text
            }
        };
        Lines::new(text).read(args.start_line, args.end_line)
    }

    fn get_outline(&self, args: GetOutline) -> ToolResult<Outline> {
        Lines::new(&self.text).outline(args.start_line)
    }

    fn find(&self, args: Find) -> ToolResult<Matches> {
        Lines::new(&self.text).find(args)
    }

    fn create_scratch(&self, args: CreateScratch) -> ToolResult<Action> {
        if args.text.trim().is_empty() {
            return Err("Empty draft");
        }
        Ok(Action::Scratch(args.text))
    }

    fn propose_edits(&self, args: ProposeEdits) -> ToolResult<Action> {
        if !(1..=50).contains(&args.edits.len()) {
            return Err("Expected 1 to 50 edits");
        }
        let lines = Lines::new(&self.text);
        let scope = self.scope();
        let mut edits = Vec::new();
        for item in args.edits {
            let range = lines.locate(&item, &scope)?;
            if self.text[scope.clone()][range.clone()] == item.replacement {
                return Err("Unchanged passage");
            }
            edits.push((range, item.replacement, item.reason));
        }
        edits.sort_by_key(|e| e.0.start);
        if edits
            .windows(2)
            .any(|pair| pair[0].0.end > pair[1].0.start || pair[0].0.start == pair[1].0.start)
        {
            return Err("Overlapping changes");
        }
        Ok(Action::Edits(edits))
    }

    pub fn run(
        mut self,
        messages: &[untitled_openai::Message],
        tx: async_channel::Sender<Update>,
        confirmations: std::sync::mpsc::Receiver<ToolResult<Receipt>>,
    ) -> Result<(), String> {
        untitled_openai::chat(
            messages,
            tools::tools(!self.selection.is_empty()),
            |name, args| {
                let source = match name {
                    "read_selection" => "selection",
                    "read_document"
                        if !args["document_id"].is_null()
                            && args["document_id"].as_str() != self.current.as_deref() =>
                    {
                        "other tabs"
                    }
                    "read_document" => "tab text",
                    "get_outline" => "outline",
                    "find" => "matches",
                    "search_conversations" | "read_conversation" => "past chats",
                    "list_documents" | "search_history" | "list_revisions" | "read_revision"
                    | "diff_revisions" | "restore_revision" | "open_document" => "history",
                    _ => "",
                };
                if !source.is_empty() {
                    let _ = tx.try_send(Update::Read(source));
                }
                self.invoke(name, args, |action| {
                    tx.try_send(Update::Apply(action)).map_err(|_| "Stopped")?;
                    confirmations.recv().map_err(|_| "Stopped")?
                })
            },
            |text| {
                if text.is_empty() {
                    !tx.is_closed()
                } else {
                    tx.try_send(Update::Text(text.to_owned())).is_ok()
                }
            },
        )
    }
}

impl Action {
    pub fn apply(
        self,
        target: &Target,
        session: &mut Session,
        reviews: &mut HashMap<DocumentId, Review>,
        message: (i64, usize),
    ) -> ToolResult<(Receipt, String)> {
        match self {
            Action::Open(id) => {
                let panes = session.panes;
                let result = session.open_archived(&id).map(|_| {
                    let editor = session.active();
                    let title = editor.title();
                    if editor.persistent_document_id() == Some(&id) {
                        (Receipt::Opened(title.clone()), format!("Opened {title}"))
                    } else {
                        (Receipt::Created(title.clone()), format!("Created {title}"))
                    }
                });
                session.panes = panes;
                result.map_err(|_| "Could not reopen this document.")
            }
            Action::Scratch(text) => {
                let panes = session.panes;
                session
                    .add(None)
                    .map_err(|_| "Could not create a scratch tab.")?;
                let editor = session.active();
                editor.replace_with_origin(0, 0, &text, Some(InputOrigin::Review));
                let title = editor.title();
                session.panes = panes;
                Ok((Receipt::Created(title.clone()), format!("Created {title}")))
            }
            Action::Edits(mut edits) => {
                let Some(editor) = session
                    .tabs
                    .iter_mut()
                    .find(|e| *e.buffer.document_id() == target.document)
                else {
                    return Err("Tab closed. No edit proposed.");
                };
                if reviews.get(&target.document).is_some_and(Review::busy) {
                    return Err(
                        "The writer must finish the current review before another proposal.",
                    );
                }
                let scope = target.scope.borrow()[0].clone();
                let text = editor.buffer.text();
                let Some(scope) = scope.filter(|r| {
                    text.get(r.clone()) == Some(&target.snapshot[target.original.clone()])
                }) else {
                    return Err("Text changed. A new turn is needed to read the updated draft.");
                };
                let boundaries = Graphemes::new(text);
                for (range, _, _) in &mut edits {
                    *range = scope.start + range.start..scope.start + range.end;
                    if boundaries.exact(range.clone()).is_none() {
                        return Err("Edit would split a character. Include the full grapheme.");
                    }
                }
                let count = edits.len();
                reviews.insert(
                    target.document.clone(),
                    Review::proposal(&mut editor.buffer, edits, message),
                );
                Ok((
                    Receipt::Proposed(count),
                    format!("Review in {} · Esc then Alt+n", editor.title()),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyCode;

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

    #[test]
    fn invalid_arguments_never_reach_the_gui_or_consume_the_action() {
        let mut session = draft();
        let (_, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        let edit = json!({"operation":"replace", "original":"雨", "replacement":"雪",
            "start_line":null, "end_line":null, "reason":"天候"});
        for (key, value) in [
            ("operation", json!("overwrite")),
            ("extra", json!(true)),
            ("start_line", json!("1")),
        ] {
            let mut invalid = edit.clone();
            invalid[key] = value;
            assert!(doc.call("propose_edits", &json!({"edits":[invalid]}))["error"].is_string());
        }
        let args = json!({"edits":[edit]});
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
    fn insertions_keep_the_anchor_and_undo_independently() {
        let mut session = draft();
        let (target, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        let before = json!({"operation":"insert_before","original":"雨","replacement":"春の","reason":"季節"});
        let after =
            json!({"operation":"insert_after","original":"雨","replacement":"。","reason":"句点"});
        assert!(doc.call("propose_edits", &json!({"edits":[before,before]}))["error"].is_string());
        let mut reviews = HashMap::new();
        let result = doc.invoke(
            "propose_edits",
            &json!({"edits":[before,after]}),
            |action| {
                action
                    .apply(&target, &mut session, &mut reviews, (1, 1))
                    .map(|r| r.0)
            },
        );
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
    fn read_another_tab_at_send_time_without_changing_the_edit_target() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("session.sqlite");
        let mut session = Session::restore(&db).unwrap();
        session.add(None).unwrap();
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
        assert_eq!(
            doc.call("read_document", &json!({"document_id":null}))["text"],
            "現稿"
        );
        assert!(doc.call("read_document", &json!({"document_id":"missing"}))["error"].is_string());
        assert!(
            doc.call(
                "propose_edits",
                &json!({"edits":[{"operation":"replace","original":"別案","replacement":"差替","reason":"推敲"}]})
            )["error"]
                .is_string()
        );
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
        assert_eq!(doc.call("read_selection", &json!({}))["text"], "雨");
        assert_eq!(doc.call("read_document", &json!({}))["text"], "雨と雨");
        session.add(None).unwrap();
        let mut reviews = HashMap::new();
        let other = session.active();
        other.replace(0, 0, "海");
        let other_id = other.buffer.document_id().clone();
        let (second, mut other_doc) = Document::capture(other, PathBuf::new(), 2);
        other_doc.invoke(
            "propose_edits",
            &json!({"edits":[{"operation":"replace","original":"海","replacement":"川","reason":"場所"}]}),
            |action| {
                action
                    .apply(&second, &mut session, &mut reviews, (2, 1))
                    .map(|r| r.0)
            },
        );
        reviews.get_mut(&other_id).unwrap().visible = false;
        doc.invoke(
            "propose_edits",
            &json!({"edits":[{"operation":"replace","original":"雨","replacement":"雪","reason":"天候"}]}),
            |action| {
                action
                    .apply(&target, &mut session, &mut reviews, (1, 1))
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
            &json!({"edits":[{"operation":"replace","original":"雨","replacement":"雪","reason":"天候"}]}),
            |action| {
                action
                    .apply(&target, &mut session, &mut reviews, (1, 1))
                    .map(|r| r.0)
            },
        );
        assert!(result["error"].as_str().unwrap().contains("changed"));
        assert!(result.get("proposed").is_none());
        assert!(reviews.is_empty());
        assert_eq!(session.active().buffer.text(), "雨と風");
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
                &json!({"edits":[{"operation":"replace","original":"雨","replacement":"雪","reason":"天候"}]})
            )["error"]
                .is_string()
        );
        let result = doc.invoke("create_scratch", &json!({"text":"別案"}), |action| {
            action
                .apply(&target, &mut session, &mut HashMap::new(), (1, 1))
                .map(|r| r.0)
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
    fn batch_is_atomic_and_line_bounds_disambiguate() {
        let mut editor = Editor::from_text("雨\n雨\n雪".into());
        let (_, mut doc) = Document::capture(&mut editor, PathBuf::new(), 1);
        let rain = json!({"operation":"replace","original":"雨","replacement":"霧","start_line":2,"end_line":2,"reason":"朝"});
        let snow = json!({"operation":"replace","original":"雪","replacement":"霜","reason":"朝"});
        assert!(doc.call("propose_edits", &json!({"edits":[rain,rain]}))["error"].is_string());
        let result = doc.invoke("propose_edits", &json!({"edits":[snow,rain]}), |action| {
            let Action::Edits(edits) = action else {
                panic!()
            };
            assert_eq!(edits[0].0, 4..7);
            assert_eq!(edits[1].0, 8..11);
            Ok(Receipt::Proposed(edits.len()))
        });
        assert_eq!(result["proposed"], 2);
    }

    #[test]
    fn conversation_search_only_returns_sent_messages_from_other_threads() {
        use super::super::chat_store::{Store, Thread};
        use untitled_openai::{Message, Role};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.sqlite");
        let mut store = Store::open(&path).unwrap();
        let db = dir.path().join("session.sqlite");
        let mut session = Session::restore(&db).unwrap();
        session.add(None).unwrap();
        let other_id = session
            .active()
            .persistent_document_id()
            .unwrap()
            .to_owned();
        session.add(None).unwrap();
        session.active().ghosttext_connected = true;
        let ghost_id = session
            .active()
            .persistent_document_id()
            .unwrap()
            .to_owned();
        session.persist(&db).unwrap();
        session.add(None).unwrap();
        let mut past = Thread {
            document: session.active().persistent_document_id().map(str::to_owned),
            draft: "雨の下書き".into(),
            messages: vec![Message {
                role: Role::Assistant,
                content: format!("{}雨音", "橋".repeat(8192)),
            }],
            ..Default::default()
        };
        store.save(&mut past).unwrap();
        let mut other = Thread {
            document: Some(other_id),
            messages: vec![
                Message {
                    role: Role::User,
                    content: "雨の日".into()
                };
                10
            ],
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
        assert!(tools::tools(false).to_string().contains(name));
        let one = doc.call(name, &args);
        assert_eq!(one["results"].as_array().unwrap().len(), 1);
        let hit = &one["results"][0];
        assert_eq!(hit["role"], "assistant");
        assert_eq!(hit["truncated"], true);
        assert_eq!(hit["excerpt"], format!("{}雨音", "橋".repeat(398)));
        args["scope"] = json!("all");
        let first = doc.call(name, &args);
        assert_eq!(first["next_cursor"], 10);
        assert_eq!(first["results"][0]["conversation_id"], other.id);
        assert_eq!(first["results"][0]["position"], 9);
        let ghost_hits = doc.call(
            name,
            &json!({"query":"雨","scope":"all","kinds":["ghosttext"]}),
        );
        assert_eq!(ghost_hits["results"][0]["conversation_id"], ghost.id);
        assert_eq!(ghost_hits["next_cursor"], Value::Null);
        assert_eq!(
            doc.call(
                name,
                &json!({"query":"雨","scope":"current_document","kinds":["ghosttext"]})
            )["results"],
            json!([])
        );
        let mut read = json!({"conversation_id":other.id,"position":8,"context":1});
        let context = doc.call("read_conversation", &read);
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
        assert!(doc.call("read_conversation", &read)["error"].is_string());
        read["conversation_id"] = hit["conversation_id"].clone();
        read["position"] = hit["position"].clone();
        let context = doc.call("read_conversation", &read);
        assert_eq!(context["messages"][0]["text"], "橋".repeat(8192));
        read["cursor"] = context["messages"][0]["next_cursor"].clone();
        let tail = doc.call("read_conversation", &read);
        assert_eq!(tail["messages"][0]["text"], "雨音");
        assert_eq!(tail["messages"][0]["next_cursor"], Value::Null);
        assert!(!context.to_string().contains("下書き"));
        args["cursor"] = first["next_cursor"].clone();
        assert_eq!(doc.call(name, &args), one);
    }

    #[test]
    fn ghosttext_history_is_searchable_and_opens_as_an_independent_copy() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("session.sqlite");
        let mut session = Session::restore(&db).unwrap();
        let file = dir.path().join("GhostText");
        std::fs::write(&file, "").unwrap();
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
        let mut kinds = defaults["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["kind"].as_str().unwrap())
            .collect::<Vec<_>>();
        kinds.sort_unstable();
        assert_eq!(kinds, ["saved", "scratch"]);
        assert_eq!(
            doc.call("search_history", &json!({"query":"雨","kinds":["saved"]}))["results"][0]["excerpt"],
            "雨の原稿"
        );
        assert!(doc.call("search_history", &json!({"query":"雨","kinds":[]}))["error"].is_string());
        let mut query = json!({"query":"雨","kinds":["ghosttext"]});
        assert!(tools::tools(false).to_string().contains("search_history"));
        let hits = doc.call("search_history", &query);
        assert_eq!(hits["next_cursor"], 20, "{hits}");
        let hit = &hits["results"][0];
        assert_eq!(hit["kind"], "ghosttext");
        assert_eq!(
            doc.call(
                "search_history",
                &json!({"query":"雨","document_id":hit["document_id"]})
            )["results"],
            json!([])
        );
        query["cursor"] = hits["next_cursor"].clone();
        assert_eq!(
            doc.call("search_history", &query)["results"][0]["excerpt"],
            "雨21"
        );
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
        let result = doc.invoke(
            "open_document",
            &json!({"document_id":hit["document_id"]}),
            |action| {
                action
                    .apply(&target, &mut session, &mut HashMap::new(), (1, 1))
                    .map(|r| r.0)
            },
        );
        assert_eq!(result["created"], session.tabs.last().unwrap().title());
        assert!(session.active().buffer.text().starts_with('風'));
        assert_eq!(session.tabs.last().unwrap().buffer.text(), text);
        let copy = session.tabs.last().unwrap();
        assert!(!copy.ghosttext_connected && copy.ghosttext_source.is_none());
    }
}
