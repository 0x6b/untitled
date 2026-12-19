use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, mpsc,
        mpsc::{Sender, channel},
    },
    thread::{sleep, spawn},
    time::Duration,
};

use async_channel::{Receiver, unbounded};
#[cfg(test)]
use rune::Env;
use rune::{AppHandle, Tx};
#[cfg(test)]
use tempfile::tempdir;
use untitled_assistant::{definitions::Turn, ed, review::Review};
use untitled_core::editor::{DocumentId, session::Session};
use untitled_store::chat::{Message, Role, Store, Thread};
use untitled_tools::{Action, Document, Receipt, Target, ToolResult};

use crate::Workspace;
#[cfg(test)]
use crate::tests::editor;
#[cfg(test)]
use crate::{Panel, app};

enum Update {
    Text(String),
    Read(String),
    Apply(Action),
}

fn run(
    mut document: Document,
    mut turn: Turn,
    messages: &[untitled_openai::Message],
    tx: &async_channel::Sender<Update>,
    confirmations: &mpsc::Receiver<ToolResult<Receipt>>,
) -> Result<(), String> {
    let mut tools = ed::functions(&document);
    let instructions = turn.prepare(&mut tools);
    untitled_openai::chat(
        messages,
        &instructions,
        tools,
        |name, args| {
            if let Some(result) = turn.invoke(name, args) {
                if result.get("error").is_none() {
                    let source = if name == "use_skill" {
                        format!("/{} (auto)", args["name"].as_str().unwrap())
                    } else {
                        args["path"].as_str().unwrap().to_owned()
                    };
                    let _ = tx.try_send(Update::Read(source));
                }
                return result;
            }
            if let Some(source) = ed::read_source(&document, name, args) {
                let _ = tx.try_send(Update::Read(source.into()));
            }
            document.invoke(name, args, |action| {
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

#[derive(Default)]
pub struct Conversation {
    pub thread: Thread,
    pub sent_selection: bool,
    pub sources: Vec<String>,
    pub notice: String,
    pub unsaved: bool,
    request: Option<Request>,
}

struct Request {
    target: Target,
    document: DocumentId,
    message: (i64, usize),
    receipt: bool,
    confirm: Sender<ToolResult<Receipt>>,
    receiver: Receiver<Update>,
    token: Arc<()>,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.receiver.close();
    }
}

impl Workspace {
    fn ed_updates(&mut self, id: i64, token: &Arc<()>, updates: Vec<Update>, tx: &mut Tx) {
        let Some((chat, store)) = self.chat.conversation(id) else {
            return;
        };
        if !chat.matches(token) {
            return;
        }
        let applied = updates.iter().any(|u| matches!(u, Update::Apply(_)));
        let proposed = chat.receive(updates, self.session.get_mut(), self.reviews.get_mut(), store);
        if proposed
            && self.panels.ed
            && self.chat_focused
            && self.preedit.is_empty()
            && self.chat.can_leave_prompt(id)
        {
            self.focus_editor(tx);
        }
        if applied {
            self.changed(tx);
        }
    }
}

impl Conversation {
    pub fn resume(thread: Thread) -> Self {
        Self { thread, ..Self::default() }
    }

    pub fn running(&self) -> bool {
        self.request.is_some()
    }

    pub fn stop(&mut self) {
        if self.request.take().is_some() {
            self.notice = "Stopped".into();
        }
    }

    pub fn awaiting_reply(&self) -> bool {
        self.thread.messages.last().is_some_and(|m| m.role == Role::User)
    }

    pub fn persist(&mut self, store: &mut Store) {
        self.unsaved = store.save(&mut self.thread).is_err();
    }

    pub fn start(
        &mut self,
        turn: Turn,
        session: &mut Session,
        db: &Path,
        review: Option<&Review>,
        handle: AppHandle<Workspace>,
    ) {
        let id = self.thread.id;
        let messages = ed::messages(&self.thread, review);
        self.sent_selection = session.active().external_selections().next().is_some();
        self.sources.clear();
        self.notice.clear();
        let (target, document) = Document::capture_tabs(session, db.to_owned(), id);
        let (tx, rx) = unbounded();
        let (confirm, confirmations) = channel();
        let token = Arc::new(());
        self.request = Some(Request {
            target,
            document: session.active().buffer.document_id().clone(),
            message: (id, messages.len()),
            receipt: false,
            confirm,
            receiver: rx.clone(),
            token: token.clone(),
        });
        // Keep the target and tracked ranges on the UI thread. Batch stream updates so
        // the UI only needs to save and lay out Markdown once per batch.
        spawn(move || {
            let worker = spawn(move || run(document, turn, &messages, &tx, &confirmations));
            while let Ok(first) = rx.recv_blocking() {
                sleep(Duration::from_millis(40));
                let mut updates = vec![first];
                while let Ok(update) = rx.try_recv() {
                    updates.push(update);
                }
                let token = token.clone();
                handle.update(move |s, tx| s.ed_updates(id, &token, updates, tx));
            }
            let result = worker.join().unwrap_or_else(|_| Err("Ed worker stopped".into()));
            handle.update(move |s, tx| {
                if let Some((chat, store)) = s.chat.conversation(id)
                    && chat.matches(&token)
                {
                    let request = chat.request.take().unwrap();
                    if let Err(error) = result {
                        chat.notice = error;
                    } else if !request.receipt
                        && !chat.unsaved
                        && !chat.awaiting_reply()
                        && store.claim_initial_title(id).unwrap_or(false)
                    {
                        s.chat.name_after_reply(id, s.handle.clone());
                    }
                    s.changed(tx);
                }
            });
        });
    }

    fn matches(&self, token: &Arc<()>) -> bool {
        self.request.as_ref().is_some_and(|r| Arc::ptr_eq(&r.token, token))
    }

    fn receive(
        &mut self,
        updates: Vec<Update>,
        session: &mut Session,
        reviews: &mut HashMap<DocumentId, Review>,
        store: &mut Store,
    ) -> bool {
        let mut changed = false;
        let mut proposed_here = false;
        for update in updates {
            let awaiting_reply = self.awaiting_reply();
            let request = self.request.as_mut().unwrap();
            match update {
                Update::Read(source) => {
                    if !self.sources.contains(&source) {
                        self.sources.push(source);
                    }
                }
                Update::Apply(action) => {
                    let result =
                        ed::apply(action, &request.target, session, reviews, request.message);
                    let _ = request.confirm.send(result.map(|(value, title)| {
                        let notice = match &value {
                            Receipt::Opened(_) => format!("Opened {title}"),
                            Receipt::Created(_) => format!("Created {title}"),
                            Receipt::Proposed(_) => format!("Review in {title} · Alt+n"),
                        };
                        let proposal = matches!(value, Receipt::Proposed(_));
                        proposed_here |=
                            proposal && session.active().buffer.document_id() == &request.document;
                        // Retain a message for review feedback if stopped after applying.
                        if awaiting_reply {
                            let content = if proposal {
                                "Sent suggestions to Review.".into()
                            } else {
                                notice.clone()
                            };
                            self.thread.messages.push(Message::new(Role::Assistant, content));
                            request.receipt = true;
                            changed = true;
                        }
                        self.notice = notice;
                        value
                    }));
                }
                Update::Text(text) => {
                    if awaiting_reply {
                        self.thread.messages.push(Message::new(Role::Assistant, text));
                    } else {
                        let content = &mut self.thread.messages.last_mut().unwrap().content;
                        if request.receipt {
                            content.clear();
                            request.receipt = false;
                        }
                        content.push_str(&text);
                    }
                    changed = true;
                }
            }
        }
        if changed {
            self.persist(store);
        }
        proposed_here
    }
}

#[test]
fn streaming_reply_completes_an_alert_without_formatting_the_prompt() {
    let dir = tempdir().unwrap();
    let mut rt = editor("draft");
    let token = Arc::new(());
    let mut id = 0;
    rt.update(|s, tx| {
        s.file = dir.path().join("session.sqlite");
        s.toggle(Panel::Ed, tx);
        let (chat, store) = s.chat.conversation(0).unwrap();
        chat.thread.messages.push(Message::new(Role::User, "**literal**"));
        chat.persist(store);
        id = chat.thread.id;
        let session = s.session.get_mut();
        chat.request = Some(Request {
            target: Document::capture_tabs(session, s.file.clone(), id).0,
            document: session.active().buffer.document_id().clone(),
            message: (id, 1),
            receipt: false,
            confirm: channel().0,
            receiver: unbounded().1,
            token: token.clone(),
        });
        s.ed_updates(id, &token, vec![Update::Text("> [!Ti".into())], tx);
        tx.instant();
    });
    rt.frame(0.02);
    assert!(!rt.elements().iter().any(|e| e.text.as_deref() == Some("Tip")));
    rt.update(|s, tx| {
        let rest = "p]\n> body\n\n![diagram](https://example.invalid/chart.png)";
        s.ed_updates(id, &token, vec![Update::Text(rest.into())], tx);
        tx.instant();
    });
    rt.frame(0.02);
    for label in ["**literal**", "Tip", "diagram"] {
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(label)), "{label}");
    }
}

#[test]
fn only_a_proposal_for_the_focused_prompt_returns_to_the_editor() {
    use serde_json::json;

    use crate::{K, Mods};

    for case in [
        "prompt",
        "preedit",
        #[cfg(feature = "ime")]
        "japanese",
        "reading",
        "other tab",
        "stale text",
    ] {
        let dir = tempdir().unwrap();
        let file = dir.path().join("session.sqlite");
        let mut session = Session::restore(&file).unwrap();
        session.new_scratch();
        session.active().replace(0, 0, "朝は雨");
        session.active().set_external_selection(0..0);
        let mut rt = app(session, file, None)
            .headless_runtime((900., 540.), Env { system_dark: false, scale: 1. });
        let s = &mut rt.state;
        let tx = &mut Tx::default();
        s.toggle(Panel::Ed, tx);
        let (chat, store) = s.chat.conversation(0).unwrap();
        chat.thread.messages.push(Message::new(Role::User, "直して"));
        chat.persist(store);
        let id = chat.thread.id;
        let session = s.session.get_mut();
        let (target, mut doc) = Document::capture_tabs(session, s.file.clone(), id);
        let (confirm, replies) = channel();
        let token = Arc::new(());
        chat.request = Some(Request {
            target,
            document: session.active().buffer.document_id().clone(),
            message: (id, 1),
            receipt: false,
            confirm,
            receiver: unbounded().1,
            token: token.clone(),
        });
        s.ed_updates(id, &token, vec![Update::Text("確認中".into())], tx);
        assert!(s.chat_focused);
        match case {
            "preedit" => s.preedit = "入力中".into(),
            "japanese" => {
                s.chat_key(K::F(2), Mods::NONE, tx);
                s.chat_key(K::Char('k'), Mods::NONE, tx);
            }
            "reading" => {
                s.chat_key(K::Tab, Mods::NONE, tx);
            }
            "other tab" => s.session.get_mut().new_scratch(),
            "stale text" => {
                s.session.get_mut().active().replace(6, 9, "雪");
            }
            _ => {
                s.ed_updates(id, &token, vec![Update::Apply(Action::Scratch("別稿".into()))], tx);
                assert!(matches!(replies.try_recv().unwrap(), Ok(Receipt::Created(_))));
                assert!(s.chat_focused);
            }
        }
        let args = json!({"changes":[{"reason":"天気","edits":[
            {"operation":"replace","original":"雨","replacement":"晴れ"}
        ]}]});
        let result = doc.invoke("propose_edits", &args, |action| {
            s.ed_updates(id, &token, vec![Update::Apply(action)], tx);
            replies.try_recv().unwrap()
        });
        if case == "stale text" {
            assert!(result["error"].is_string());
        } else {
            assert_eq!(result, json!({"proposed":1}), "{case}");
        }
        assert_eq!(s.chat_focused, case != "prompt", "{case}");
        assert!(s.panels.ed);
        assert!(s.chat.conversation(id).unwrap().0.running());
    }
}
