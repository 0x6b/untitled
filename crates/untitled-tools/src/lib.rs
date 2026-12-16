//! Capture a turn on the editor thread, dispatch tools on its snapshot, and
//! return actions to the editor thread for validation against the live session.
mod history;
mod lines;
mod tools;

use lines::{Lines, Matches, Outline, SelectionPage, TextPage};
use serde_json::{Value, json};
use std::{ops::Range, path::PathBuf, rc::Rc, sync::Arc};
pub use tools::Tool;
use tools::{CreateScratch, Cursor, Find, GetOutline, ProposeEdits, ReadDocument};
use unicode_segmentation::GraphemeCursor;
use untitled_core::editor::{
    DocumentId, Editor, InputOrigin, TrackedRanges, session::Session,
};
use std::collections::BTreeMap;
use untitled_core::editor::archive::Kind;
use untitled_core::editor::archive::describe;


pub type ToolResult<T> = Result<T, &'static str>;

#[derive(serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Receipt {
    Proposed(usize),
    Created(String),
    Opened(String),
}

// Only the immutable snapshot crosses into the network worker.
pub struct Target {
    document: DocumentId,
    scope: Rc<TrackedRanges>,
    snapshot: Arc<String>,
    original: Range<usize>,
}

struct Tab {
    title: String,
    kind: Kind,
    text: Arc<String>,
}

pub struct Document {
    text: Arc<String>,
    tabs: BTreeMap<String, Tab>,
    selection: Range<usize>,
    current: Option<String>,
    history: PathBuf,
    thread: i64,
    acted: bool,
}

pub enum Action {
    Edits(Vec<(Range<usize>, String, String)>),
    Scratch(String),
    Open(String),
}

impl Document {
    pub fn tools(&self) -> Vec<Tool> {
        tools::tools(!self.selection.is_empty())
    }

    pub fn current_id(&self) -> Option<&str> {
        self.current.as_deref()
    }

    pub fn capture_tabs(session: &mut Session, history: PathBuf, thread: i64) -> (Target, Self) {
        let (target, mut doc) = Self::capture(session.active(), history, thread);
        doc.tabs = session
            .tabs
            .iter()
            .filter_map(|e| {
                let (kind, title) = describe(e);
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

    pub fn capture(editor: &mut Editor, history: PathBuf, thread: i64) -> (Target, Self) {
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

    pub fn invoke(
        &mut self,
        name: &str,
        args: &Value,
        apply: impl FnOnce(Action) -> ToolResult<Receipt>,
    ) -> Value {
        self.dispatch(name, args, apply)
            .unwrap_or_else(|error| json!({"error":error}))
    }

    fn read_selection(&self, args: &Cursor) -> ToolResult<SelectionPage> {
        if self.selection.is_empty() {
            return Err("No selection. Use read_document.");
        }
        Lines::new(&self.text).selection(self.selection.clone(), args.cursor.unwrap_or_default())
    }

    fn read_document(&self, args: &ReadDocument) -> ToolResult<TextPage> {
        let text = match &args.document_id {
            None => &self.text,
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

    fn get_outline(&self, args: &GetOutline) -> ToolResult<Outline> {
        Lines::new(&self.text).outline(args.start_line)
    }

    fn find(&self, args: &Find) -> ToolResult<Matches> {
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
}

impl Action {
    /// Use the target captured with this turn. The host receives absolute byte
    /// ranges for review; proposing edits never changes the buffer directly.
    pub fn apply(
        self,
        target: &Target,
        session: &mut Session,
        propose: impl FnOnce(&mut Editor, Vec<(Range<usize>, String, String)>) -> ToolResult<()>,
    ) -> ToolResult<Receipt> {
        match self {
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
            Action::Scratch(text) => {
                let panes = session.panes;
                session
                    .add(None)
                    .map_err(|_| "Could not create a scratch tab.")?;
                let editor = session.active();
                editor.replace_with_origin(0, 0, &text, Some(InputOrigin::Review));
                let title = editor.title();
                session.panes = panes;
                Ok(Receipt::Created(title))
            }
            Action::Edits(mut edits) => {
                let Some(editor) = session
                    .tabs
                    .iter_mut()
                    .find(|e| *e.buffer.document_id() == target.document)
                else {
                    return Err("Tab closed. No edit proposed.");
                };
                let scope = target.scope.borrow()[0].clone();
                let text = editor.buffer.text();
                let Some(scope) = scope.filter(|r| {
                    text.get(r.clone()) == Some(&target.snapshot[target.original.clone()])
                }) else {
                    return Err("Text changed. A new turn is needed to read the updated draft.");
                };
                let boundary =
                    |at| GraphemeCursor::new(at, text.len(), true).is_boundary(text, 0) == Ok(true);
                for (range, _, _) in &mut edits {
                    if text[scope.clone()].get(range.clone()).is_none() {
                        return Err("Outside selection");
                    }
                    *range = scope.start + range.start..scope.start + range.end;
                    if !boundary(range.start) || !boundary(range.end) {
                        return Err("Edit would split a character. Include the full grapheme.");
                    }
                }
                let count = edits.len();
                propose(editor, edits)?;
                Ok(Receipt::Proposed(count))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(test)]
    use std::fs::write;
    #[cfg(test)]
    use tempfile::tempdir;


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
    fn proposal_cannot_split_a_combining_character() {
        let mut session = Session::default();
        session.add(None).unwrap();
        session.active().replace(0, 0, "か\u{3099}");
        let (target, mut doc) = Document::capture_tabs(&mut session, PathBuf::new(), 1);
        let args = json!({"edits":[{"operation":"replace","original":"か","replacement":"き","reason":"修正"}]});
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
    fn read_another_tab_at_send_time_without_changing_the_edit_target() {
        let dir = tempdir().unwrap();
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
        assert!(doc.tools().iter().any(|t| t.name == "search_history"));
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
            |action| action.apply(&target, &mut session, |_, _| panic!()),
        );
        assert_eq!(result["created"], session.tabs.last().unwrap().title());
        assert!(session.active().buffer.text().starts_with('風'));
        assert_eq!(session.tabs.last().unwrap().buffer.text(), text);
        let copy = session.tabs.last().unwrap();
        assert!(!copy.ghosttext_connected && copy.ghosttext_source.is_none());
    }
}
