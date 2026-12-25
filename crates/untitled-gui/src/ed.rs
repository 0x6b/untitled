#[cfg(test)]
use std::mem::replace;
#[cfg(test)]
use std::process;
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
use futures::executor::block_on;
#[cfg(test)]
use jj_lib::workspace;
#[cfg(test)]
use rune::Env;
#[cfg(test)]
use rune::Key;
#[cfg(test)]
use rune::KeyEvent;
#[cfg(test)]
use rune::Mods;
#[cfg(test)]
use rune::Runtime;
#[cfg(test)]
use rune::WheelEvent;
use rune::{AppHandle, Tx};
#[cfg(test)]
use tempfile::tempdir;
use untitled_app::editor::{DocumentId, repository, session::Session};
use untitled_assistant::{
    conversations,
    definitions::Turn,
    ed::{self, Action, Document, Receipt, Source, Target, ToolResult},
};
use untitled_network::Network;
use untitled_store::chat::{Edit, Message, ReviewItem, Role, SkillUse, Store};

#[cfg(test)]
use crate::GuiCommand;
#[cfg(test)]
use crate::Mode;
#[cfg(test)]
use crate::tests::editor;
#[cfg(test)]
use crate::{Panel, app};
use crate::{
    Workspace,
    chat::{agents::Research, file::FileProposal, git::Commit},
    review::{ProjectReview, Review, open_form},
};

enum Update {
    Text(String),
    Read(Source),
    Apply(Action),
}

fn run(
    tools: Option<(Document, Turn)>,
    messages: &[ed::Message],
    tx: &async_channel::Sender<Update>,
    confirmations: &mpsc::Receiver<ToolResult<Receipt>>,
) -> Result<Option<f32>, String> {
    // A cancelled research worker must not keep the reply channel open.
    let reads = tx.downgrade();
    let reply = tx.downgrade();
    let delta = move |text: &str| {
        reply.upgrade().is_some_and(|tx| {
            !tx.is_closed()
                && (text.is_empty() || tx.try_send(Update::Text(text.to_owned())).is_ok())
        })
    };
    let Some((document, mut turn)) = tools else {
        return ed::run_btw(messages, delta);
    };
    ed::run(
        document,
        &mut turn,
        ed::Environment {
            client: Some(untitled_workspace::EdClient::current(false)),
            remote: false,
        },
        messages,
        move |source| {
            if let Some(tx) = reads.upgrade() {
                let _ = tx.try_send(Update::Read(source));
            }
        },
        |action| {
            tx.try_send(Update::Apply(action)).map_err(|_| "Stopped")?;
            confirmations.recv().map_err(|_| "Stopped")?
        },
        delta,
    )
}

pub type Conversation = conversations::Conversation<Request, ChatView>;
pub type Conversations = conversations::Conversations<Request, ChatView>;

#[derive(Default)]
pub struct ChatView {
    pub sent_selection: bool,
    pub sources: Vec<String>,
    pub research: HashMap<usize, Research>,
    pub commit: Option<Commit>,
    pub file: Option<FileProposal>,
}

impl ChatView {
    pub fn confirming(&self) -> bool {
        self.commit.is_some() || self.file.is_some()
    }
}

pub struct Request {
    target: Option<Target>,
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
        let can_focus = self.panels.ed && self.chat_focused && self.chat.can_leave_prompt(id);
        let can_search =
            can_focus && self.chat.prompt().is_some_and(|p| p.buffer.text().is_empty());
        let Some((chat, store)) = self.chat.conversation(id) else {
            return;
        };
        if !matches(chat, token) {
            return;
        }
        let applied = updates.iter().any(|u| matches!(u, Update::Apply(_)));
        let focus = receive(
            chat,
            updates,
            self.session.get_mut(),
            self.reviews.get_mut(),
            &mut self.project_reviews,
            store,
            can_search,
        );
        if focus && can_focus {
            self.focus_editor(tx);
        }
        if applied {
            self.changed(tx);
        }
    }
}

pub fn stop(chat: &mut Conversation, store: &mut Store) {
    chat.view.commit = None;
    chat.view.file = None;
    if let Some(request) = chat.request.take() {
        finish_research(chat, request.message.1 - 1, store);
        chat.notice = "Stopped".into();
    }
}

fn finish_research(chat: &mut Conversation, position: usize, store: &mut Store) {
    if let Some(records) = chat.thread.research.get_mut(&position)
        && Research::stop(records)
    {
        chat.mark_research(position);
        chat.persist(store);
    }
}

pub fn start(
    chat: &mut Conversation,
    turn: Option<Turn>,
    session: &mut Session,
    network: &Network,
    db: &Path,
    handle: AppHandle<Workspace>,
) {
    let id = chat.thread.id;
    let messages = ed::request_messages(&chat.thread, session);
    chat.view.sent_selection =
        turn.is_some() && session.active().external_selections().next().is_some();
    let count = chat.thread.messages.len();
    let position = count - 1;
    let records = chat.thread.research.get(&position).map_or(&[][..], Vec::as_slice);
    chat.view.research.insert(position, Research::next_attempt(records));
    chat.view.sources.clear();
    chat.notice.clear();
    let (target, tools) = turn
        .map(|turn| {
            let (target, doc) = Document::capture_tabs(session, db.to_owned(), id);
            let doc = doc.with_network_report(session.network_report(network));
            (target, (doc, turn))
        })
        .unzip();
    let (tx, rx) = unbounded();
    let (confirm, confirmations) = channel();
    let token = Arc::new(());
    chat.request = Some(Request {
        target,
        document: session.active().buffer.document_id().clone(),
        message: (id, count),
        receipt: false,
        confirm,
        receiver: rx.clone(),
        token: token.clone(),
    });
    // Keep the target and tracked ranges on the UI thread. Batch stream updates so
    // the UI only needs to save and lay out Markdown once per batch.
    spawn(move || {
        let worker = spawn(move || run(tools, &messages, &tx, &confirmations));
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
                && matches(chat, &token)
            {
                let request = chat.request.take().unwrap();
                finish_research(chat, request.message.1 - 1, store);
                if chat.view.commit.as_ref().is_some_and(Commit::waiting) {
                    chat.view.commit = None;
                }
                match result {
                    Err(error) => chat.notice = error,
                    Ok(usage) => {
                        if !request.receipt
                            && !chat.unsaved
                            && !chat.awaiting_reply()
                            && store.claim_initial_title(id).unwrap_or(false)
                        {
                            s.chat.name_after_reply(id, s.handle.clone());
                        }
                        s.chat.record_usage(id, usage);
                    }
                }
                s.changed(tx);
            }
        });
    });
}

fn matches(chat: &Conversation, token: &Arc<()>) -> bool {
    chat.request.as_ref().is_some_and(|r| Arc::ptr_eq(&r.token, token))
}

fn receive(
    chat: &mut Conversation,
    updates: Vec<Update>,
    session: &mut Session,
    reviews: &mut HashMap<DocumentId, Review>,
    projects: &mut HashMap<(i64, usize), ProjectReview>,
    store: &mut Store,
    can_search: bool,
) -> bool {
    let mut changed = false;
    let mut focus_editor = false;
    for update in updates {
        let awaiting_reply = chat.awaiting_reply();
        let request = chat.request.as_mut().unwrap();
        match update {
            Update::Read(Source::Agent(id, event)) => {
                let position = request.message.1 - 1;
                let records = chat.thread.research.entry(position).or_default();
                chat.view
                    .research
                    .entry(position)
                    .or_default()
                    .update(records, id, event);
                chat.mark_research(position);
                changed = true;
            }
            Update::Read(Source::Document(source)) => {
                if !chat.view.sources.contains(&source) {
                    chat.view.sources.push(source);
                }
            }
            Update::Apply(Action::ShowSearch(query)) => {
                let editor = session.active();
                let result = if can_search
                    && editor.mode().is_editing()
                    && !editor.has_japanese_preedit()
                    && request.target.as_ref().is_some_and(|t| t.matches_tab(editor))
                {
                    let (thread, count) = request.message;
                    session
                        .show_search(&query, thread, count - 1)
                        .map(|()| Receipt::Searching)
                        .map_err(|_| "Could not open Search")
                } else {
                    Err("Search not opened. Return to the original tab and chat first.")
                };
                focus_editor |= result.is_ok();
                let _ = request.confirm.send(result);
            }
            Update::Apply(Action::FileOperation(operation)) => {
                let original = request.target.as_ref().is_some_and(|t| {
                    t.project_root() == session.project_root() && t.matches_tab(session.active())
                });
                if !original || chat.view.confirming() {
                    let _ = request.confirm.send(Err("Return to the original project and tab"));
                    continue;
                }
                let result = match FileProposal::prepare(session, operation) {
                    Ok(proposal) => {
                        chat.view.file = Some(proposal);
                        Ok(Receipt::Pending)
                    }
                    Err(error) => {
                        chat.notice = error.to_string();
                        Err("File operation unavailable; see local notice")
                    }
                };
                let _ = request.confirm.send(result);
            }
            Update::Apply(Action::VcsDiff) => {
                let editor = session.active();
                if !request.target.as_ref().is_some_and(|t| t.matches_tab(editor))
                    || chat.view.confirming()
                {
                    let _ = request.confirm.send(Err("Return to the original tab and try again"));
                    continue;
                }
                match Commit::start(session, Some(request.confirm.clone())) {
                    Ok(commit) => {
                        if commit.waiting() {
                            chat.view.sources.push("VCS diff".into());
                        }
                        chat.view.commit = Some(commit);
                    }
                    Err(error) => {
                        chat.notice = error.to_string();
                        let _ = request.confirm.send(Err(
                            if matches!(error, repository::Error::Unchanged) {
                                "No changes from the version control baseline"
                            } else {
                                "Diff unavailable; see local notice"
                            },
                        ));
                    }
                }
            }
            Update::Apply(Action::CommitMessage(message)) => {
                let result = chat
                    .view
                    .commit
                    .as_mut()
                    .filter(|c| c.waiting())
                    .ok_or("First request a VCS diff this turn")
                    .map(|commit| {
                        commit.suggest(&message);
                        Receipt::Pending
                    });
                let _ = request.confirm.send(result);
            }
            Update::Read(Source::Skill(name)) => {
                chat.thread.messages[request.message.1 - 1].skill =
                    Some(SkillUse { name, automatic: true, resources: Vec::new() });
                changed = true;
            }
            Update::Read(Source::Resource(path)) => {
                if let Some(skill) = &mut chat.thread.messages[request.message.1 - 1].skill
                    && !skill.resources.contains(&path)
                {
                    skill.resources.push(path);
                    changed = true;
                }
            }
            Update::Apply(Action::ProjectEdits(files)) => {
                let key = request.message;
                let Some(root) = session.project_root().filter(|root| {
                    request.target.as_ref().and_then(Target::project_root) == Some(*root)
                        && files.iter().all(|f| f.path.starts_with(root))
                }) else {
                    let _ = request
                        .confirm
                        .send(Err("Return to the original project and try again"));
                    continue;
                };
                if session.tabs.iter().any(|e| {
                    files.iter().any(|f| f.path == e.path)
                        && reviews.get(e.buffer.document_id()).is_some_and(Review::busy)
                }) {
                    let _ = request
                        .confirm
                        .send(Err("A target has an unfinished Review. Retry without that file."));
                    continue;
                }
                if awaiting_reply {
                    chat.thread
                        .messages
                        .push(Message::new(Role::Assistant, "Sent suggestions to Project Review."));
                    request.receipt = true;
                }
                let items = &mut chat.thread.messages[key.1].review;
                let offset = items.len();
                for file in &files {
                    let path = file.path.strip_prefix(root).unwrap().display().to_string();
                    items.extend(file.changes.iter().map(|set| {
                        ReviewItem {
                            path: Some(path.clone()),
                            edits: set
                                .edits
                                .iter()
                                .map(|(range, after)| Edit {
                                    original: file.text[range.clone()].to_owned(),
                                    replacement: after.clone(),
                                })
                                .collect(),
                            accepted: None,
                        }
                    }));
                }
                projects
                    .entry(key)
                    .or_insert_with(|| ProjectReview::new(root.to_owned()))
                    .append(Some(key), files, offset);
                let _ = request.confirm.send(Ok(Receipt::Proposed(items.len() - offset)));
                changed = true;
            }
            Update::Apply(action) => {
                let result = request.target.as_ref().ok_or("No edit target").and_then(|target| {
                    ed::apply(action, target, session, reviews, request.message)
                });
                let _ = request.confirm.send(result.map(|(value, title)| {
                    let notice = match &value {
                        Receipt::Diff(_) | Receipt::Pending | Receipt::Searching => unreachable!(),
                        Receipt::Opened(_) => format!("Opened {title}"),
                        Receipt::Created(_) => format!("Created {title}"),
                        Receipt::Proposed(_) => format!("Review in {title} · Alt+n"),
                    };
                    let proposal = matches!(value, Receipt::Proposed(_));
                    focus_editor |=
                        proposal && session.active().buffer.document_id() == &request.document;
                    // Retain a message for review feedback if stopped after applying.
                    if awaiting_reply {
                        let content = if proposal {
                            "Sent suggestions to Review.".into()
                        } else {
                            notice.clone()
                        };
                        chat.thread.messages.push(Message::new(Role::Assistant, content));
                        request.receipt = true;
                        changed = true;
                    }
                    if proposal {
                        let review = reviews.get_mut(&request.document).unwrap();
                        if let Err(err) = open_form(review) {
                            session.active().msg = format!("Cannot open review: {err}");
                        }
                        chat.thread.messages[request.message.1].review =
                            ed::review_snapshot(review);
                        changed = true;
                    }
                    chat.notice = notice;
                    value
                }));
            }
            Update::Text(text) => {
                if awaiting_reply {
                    chat.thread.messages.push(Message::new(Role::Assistant, text));
                } else {
                    let content = &mut chat.thread.messages.last_mut().unwrap().content;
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
        chat.persist(store);
    }
    focus_editor
}

#[test]
fn agent_spinners_finish_independently_of_ed() {
    use ed::AgentEvent::{Finished, Started};

    let dir = tempdir().unwrap();
    let mut rt = editor("draft");
    let token = Arc::new(());
    let mut id = 0;
    let agent = |name: &str, event| Update::Read(Source::Agent(name.into(), event));
    rt.update(|s, tx| {
        s.file = dir.path().join("session.sqlite");
        s.toggle(Panel::Ed, tx);
        let (chat, store) = s.chat.conversation(0).unwrap();
        chat.thread.messages.push(Message::new(Role::User, "照合して"));
        chat.view.research.insert(0, Research::next_attempt(&[]));
        chat.persist(store);
        id = chat.thread.id;
        let session = s.session.get_mut();
        chat.request = Some(Request {
            target: Some(Document::capture_tabs(session, s.file.clone(), id).0),
            document: session.active().buffer.document_id().clone(),
            message: (id, 1),
            receipt: false,
            confirm: channel().0,
            receiver: unbounded().1,
            token: token.clone(),
        });
        s.ed_updates(
            id,
            &token,
            vec![
                agent("1", Started { task: "日付".into(), web: false, forked: true }),
                agent("2", Started { task: "色".into(), web: false, forked: false }),
            ],
            tx,
        );
        tx.instant();
    });
    for (count, updates) in [
        (2, vec![]),
        (1, vec![agent("2", Finished(Ok("青".into())))]),
        (
            0,
            vec![
                agent("1", Finished(Ok("五月".into()))),
                agent("1", ed::AgentEvent::Delivered),
                Update::Text("結果".into()),
            ],
        ),
    ] {
        rt.update(|s, tx| {
            s.ed_updates(id, &token, updates, tx);
            tx.instant();
        });
        rt.frame(0.02);
        assert_eq!(
            rt.elements()
                .iter()
                .filter(|e| e.key.as_deref() == Some("agent-spinner"))
                .count(),
            count
        );
        let (x, y) = rt.find("ed-spinner").unwrap();
        let (px, py) = rt.find("prompt").unwrap();
        assert!(px < x && x < rt.find("chat-usage").unwrap().0 && (py - y).abs() < 1.);
    }
    rt.update(|s, tx| {
        let (chat, store) = s.chat.conversation(id).unwrap();
        stop(chat, store);
        let saved = store.load(id).unwrap();
        let records = &saved.research[&0];
        assert_eq!(records.len(), 2);
        assert!(records[0].forked && records[0].delivered);
        assert!(!records[1].delivered);
        assert_eq!(
            ed::messages(&saved)
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            ["照合して", "結果"]
        );
        *chat = Conversation::resume(saved);
        tx.instant();
    });
    rt.frame(0.02);
    assert!(rt.find("ed-spinner").is_none());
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
            target: Some(Document::capture_tabs(session, s.file.clone(), id).0),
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
fn file_proposals_require_local_approval_on_the_original_tab() {
    use std::fs;

    use rune::{Key, KeyEvent, PhysicalKeyCode};
    use serde_json::json;

    use crate::{K, Mode, Mods};

    let alt = |rt: &mut Runtime<Workspace>, key| {
        if cfg!(target_os = "macos") {
            let (physical, text) = match key {
                'a' => (PhysicalKeyCode::KeyA, "å"),
                'd' => (PhysicalKeyCode::KeyD, "∂"),
                _ => unreachable!(),
            };
            rt.key_with(
                KeyEvent { key: Key::Text(text.into()), mods: rune::Mods::ALT },
                physical,
                Some(key),
            );
        } else {
            rt.key(KeyEvent { key: Key::Command(key), mods: rune::Mods::ALT });
        }
        rt.frame(0.3);
    };
    for case in
        ["create", "decline", "other tab", "move", "save_scratch", "chat decline", "editor decline"]
    {
        let dir = tempdir().unwrap();
        let db = dir.path().join("session.sqlite");
        let root = dir.path().join("Book");
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let source = root.join("draft.md");
        let target = root.join("chapter.md");
        let draft = "# A rainy morning\n";
        let preview = "# Chapter one\n\nIt rained all morning.\n".repeat(if case == "decline" {
            25
        } else {
            1
        });
        let mut session = Session::restore(&db).unwrap();
        session.open_folder(&root).unwrap();
        if case == "save_scratch" {
            session.new_scratch();
            session.active().replace(0, 0, draft);
        } else {
            fs::write(&source, draft).unwrap();
            session.add(Some(source.clone())).unwrap();
        }
        let mut rt = app(session, db, None).headless_runtime((1120., 640.), Env::new(false, 1.));
        let s = &mut rt.state;
        s.toggle(Panel::Ed, &mut Tx::default());
        let (chat, store) = s.chat.conversation(0).unwrap();
        chat.thread
            .messages
            .push(Message::new(Role::User, "Prepare chapter.md"));
        chat.persist(store);
        let id = chat.thread.id;
        let session = s.session.get_mut();
        let (tab, mut doc) = Document::capture_tabs(session, s.file.clone(), id);
        let (confirm, replies) = channel();
        let token = Arc::new(());
        chat.request = Some(Request {
            target: Some(tab),
            document: session.active().buffer.document_id().clone(),
            message: (id, 1),
            receipt: false,
            confirm,
            receiver: unbounded().1,
            token: token.clone(),
        });
        let next = "Check the opening paragraph";
        s.chat_paste(next);
        let mut args = json!({
            "path":"chapter.md", "operation":"create", "file_id":null, "text":null
        });
        let (button, expected) = match case {
            "move" => {
                let read = doc.invoke(
                    "read_project_file",
                    &json!({"path":"draft.md"}),
                    |_| unreachable!(),
                );
                args["operation"] = json!(case);
                args["file_id"] = read["file_id"].clone();
                ("Move file", "From: draft.md")
            }
            "save_scratch" => {
                args["operation"] = json!(case);
                ("Save scratch", draft)
            }
            _ => {
                args["text"] = json!(preview);
                (if case == "decline" { "Decline" } else { "Create file" }, preview.as_str())
            }
        };
        let result = doc.invoke("propose_file_operations", &args, |action| {
            rt.update(|s, tx| s.ed_updates(id, &token, vec![Update::Apply(action)], tx));
            replies.try_recv().unwrap()
        });
        assert_eq!(result, "pending", "{case}");
        rt.update(|s, tx| {
            let reply = Update::Text("Please review the proposal below.".into());
            s.ed_updates(id, &token, vec![reply], tx);
            s.chat.conversation(id).unwrap().0.request.take();
            s.chat_paste("unrelated");
            s.chat_key(K::Enter, Mods::CONTROL, tx);
            assert_eq!(s.chat.conversation(id).unwrap().0.thread.draft, next);
            if case == "other tab" {
                s.session.get_mut().new_scratch();
            }
            s.changed(tx);
        });
        rt.frame(0.3);
        assert!(!target.exists());
        assert_eq!(source.exists(), case != "save_scratch");
        for value in ["Prepare chapter.md", next, "To: chapter.md", expected] {
            assert!(
                rt.elements().iter().any(|e| e.text.as_deref() == Some(value)),
                "{case}: {value}"
            );
        }
        let [_, history, _, h] = rt.presented(&format!("history-{id}")).unwrap().0;
        let [_, card, _, height] = rt.presented("file-proposal").unwrap().0;
        let [_, prompt, _, _] = rt.presented("prompt").unwrap().0;
        assert!(h > 0. && history + h <= card && card + height <= prompt);
        assert!(rt.find("prompt-caret").is_none() && rt.state.chat.prompt().is_none());
        if case == "decline" {
            let (x, y) = rt.find("file-preview").unwrap();
            rt.wheel_event(WheelEvent::new(0., -140.).at(x, y));
            rt.frame(0.3);
            assert!(rt.scroll_offset_f64("file-preview").unwrap().1 > 0.);
            assert_eq!(rt.presented("file-proposal").unwrap().0[1], card);
        }
        match case {
            "move" | "chat decline" => {
                assert!(rt.state.chat_focused);
                rt.repeat_key(KeyEvent { key: Key::Command('a'), mods: rune::Mods::ALT });
                rt.frame(0.3);
                assert!(rt.find("Decline").is_some());
                alt(&mut rt, if case == "move" { 'a' } else { 'd' });
            }
            "save_scratch" | "editor decline" => {
                rt.update(|s, tx| {
                    s.focus_editor(tx);
                    s.session.get_mut().active().set_mode(Mode::Normal);
                    s.changed(tx);
                });
                rt.frame(0.3);
                if case == "editor decline" {
                    rt.set_viewport((360., 640.), 1.);
                    rt.frame(0.3);
                    assert!(rt.state.panels.ed && rt.find("Decline").is_none());
                    alt(&mut rt, 'a');
                    assert!(!target.exists());
                    rt.update(|s, tx| {
                        s.panels.reset();
                        s.session.get_mut().active().set_mode(Mode::Insert);
                        s.changed(tx);
                    });
                    rt.set_viewport((1120., 640.), 1.);
                    rt.frame(0.3);
                    alt(&mut rt, 'd');
                    assert!(rt.find("Decline").is_some());
                    rt.update(|s, _| s.session.get_mut().active().set_mode(Mode::Normal));
                }
                alt(&mut rt, if case == "save_scratch" { 'a' } else { 'd' });
            }
            _ => {
                let (x, y) = rt.find(button).unwrap();
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.3);
            }
        }
        assert!(rt.find("Decline").is_none());
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), next);
        assert_eq!(source.exists(), !matches!(case, "save_scratch" | "move"));
        match case {
            "decline" | "chat decline" | "editor decline" | "other tab" => {
                assert!(!target.exists());
            }
            "create" => assert_eq!(fs::read_to_string(target).unwrap(), preview),
            _ => assert_eq!(fs::read_to_string(target).unwrap(), draft),
        }
    }
}

#[test]
fn git_shares_saved_diff_but_waits_for_commit_approval() {
    check_commit_approval(false, false);
    check_commit_approval(true, false);
}

#[test]
fn jj_shares_one_diff_but_confirms_the_entire_change() {
    use std::{env, process::Command};

    if env::var_os("UNTITLED_ED_JJ_TEST").is_none() {
        assert!(
            Command::new(env::current_exe().unwrap())
                .args(["jj_shares_one_diff_but_confirms_the_entire_change", "--nocapture"])
                .env("UNTITLED_ED_JJ_TEST", "1")
                .env("JJ_CONFIG", "")
                .env("JJ_USER", "Private Writer")
                .env("JJ_EMAIL", "local@example.org")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    check_commit_approval(false, true);
    check_commit_approval(true, true);
}

#[cfg(test)]
fn check_commit_approval(dirty: bool, jj: bool) {
    use std::fs;

    use serde_json::json;

    use crate::{K, Mods};

    let dir = untitled_vcs::test_support::git_tempdir();
    let root = dir.path();
    let git = |args: &[&str]| {
        let result = process::Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.join("absent"))
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{args:?}");
        String::from_utf8(result.stdout).unwrap()
    };
    let path = root.join("chapter.md");
    git(&["init", "-b", "main", "--template="]);
    git(&["config", "user.name", "Private Writer"]);
    git(&["config", "user.email", "local@example.org"]);
    git(&["config", "commit.gpgSign", "false"]);
    fs::write(&path, "old\n").unwrap();
    if jj {
        use jj_lib::{config::StackedConfig, ref_name::WorkspaceName, settings::UserSettings};
        let settings =
            UserSettings::from_config_and_home_dir(StackedConfig::with_defaults(), None).unwrap();
        block_on(workspace::Workspace::init_external_git(
            &settings,
            root,
            WorkspaceName::DEFAULT,
            &root.join(".git"),
        ))
        .unwrap();
        let mut session = Session::default();
        session.add(Some(path.clone())).unwrap();
        let pending = session.prepare_commit().unwrap();
        assert!(matches!(pending.proposal(), Some(repository::Review::Jj(_))));
        pending.record(&mut session, "first").unwrap();
        fs::write(root.join("private.md"), "not sent\n").unwrap();
    } else {
        git(&["add", "chapter.md"]);
        git(&["commit", "-m", "first"]);
    }
    if !dirty {
        fs::write(&path, "new\n").unwrap();
    }
    let state = tempdir().unwrap();
    let file = state.path().join("session.sqlite");
    let mut session = Session::restore(&file).unwrap();
    session.add(Some(path.clone())).unwrap();
    let mut rt = app(session, file, None).headless_runtime((1280., 820.), Env::new(false, 1.));
    let token = Arc::new(());
    let (confirm, replies) = channel();
    let s = &mut rt.state;
    let tx = &mut Tx::default();
    s.toggle(Panel::Ed, tx);
    s.changed(tx);
    let editor = s.session.get_mut().active();
    if dirty {
        editor.apply_format("new\n");
    }
    editor.set_external_selection(0..1);
    let (chat, store) = s.chat.conversation(0).unwrap();
    chat.thread.messages.push(Message::new(Role::User, "commit"));
    chat.persist(store);
    let id = chat.thread.id;
    let session = s.session.get_mut();
    let (target, mut doc) = Document::capture_tabs(session, s.file.clone(), id);
    chat.request = Some(Request {
        target: Some(target),
        document: session.active().buffer.document_id().clone(),
        message: (id, 1),
        receipt: false,
        confirm,
        receiver: unbounded().1,
        token: token.clone(),
    });
    assert!(
        doc.invoke("read_vcs_diff", &json!({"path":"other"}), |_| panic!())
            .get("error")
            .is_some()
    );
    let premature = doc.invoke("propose_commit", &json!({"message":"Subject"}), |action| {
        rt.update(|s, tx| s.ed_updates(id, &token, vec![Update::Apply(action)], tx));
        replies.try_recv().unwrap()
    });
    assert!(premature.get("error").is_some());
    rt.update(|s, tx| s.ed_updates(id, &token, vec![Update::Apply(Action::VcsDiff)], tx));
    let click = |rt: &mut Runtime<Workspace>, label| {
        rt.frame(0.1);
        let (x, y) = rt.find(label).unwrap_or_else(|| panic!("missing {label}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
    };
    if dirty {
        assert_eq!(fs::read_to_string(&path).unwrap(), "old\n");
        assert!(replies.try_recv().is_err());
        click(&mut rt, "Save and view diff");
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
    let diff = doc.invoke("read_vcs_diff", &json!({}), |_| replies.try_recv().unwrap());
    assert_eq!(diff, json!({"diff":"@@ -1,1 +1,1 @@\n-old\n+new\n"}));
    let result = doc.invoke("propose_commit", &json!({"message":"Subject"}), |action| {
        rt.update(|s, tx| s.ed_updates(id, &token, vec![Update::Apply(action)], tx));
        replies.try_recv().unwrap()
    });
    assert_eq!(result, "pending");
    rt.update(|s, tx| {
        s.chat_paste(" edited");
        s.chat_key(K::Enter, Mods::CONTROL, tx);
        let (chat, _) = s.chat.conversation(id).unwrap();
        assert!(chat.thread.draft.is_empty());
        assert_eq!(chat.thread.messages.len(), 1);
    });
    assert_eq!(git(&["log", "-1", "--format=%s"]), "first\n");
    click(&mut rt, "Commit");
    let (chat, _) = rt.state.chat.conversation(id).unwrap();
    assert_eq!(chat.notice, if jj { "Committed 2 files." } else { "Committed 1 file." });
    assert_eq!(git(&["log", "-1", "--format=%s"]), "Subject edited\n");
    if jj {
        assert_eq!(git(&["show", "HEAD:private.md"]), "not sent\n");
    }
}

#[test]
fn automatic_skill_and_late_resource_link_to_the_original_request() {
    use std::fs::{create_dir_all, write};

    use untitled_assistant::definitions::Definitions;

    let dir = tempdir().unwrap();
    let root = dir.path().join("skills/check");
    create_dir_all(root.join("references")).unwrap();
    write(dir.path().join("ED.md"), "guidance").unwrap();
    write(root.join("SKILL.md"), "---\nname: check\ndescription: test\n---\nbody").unwrap();
    let resource = "references/style.md";
    write(root.join(resource), "| 例 |\r\n|---|\r\n| **first** |\r\n| `second` |").unwrap();
    let mut rt = editor("draft");
    rt.update(|s, tx| {
        s.file = dir.path().join("session.sqlite");
        s.definitions = Some(Definitions::open(dir.path().to_owned()));
        s.toggle(Panel::Ed, tx);
        let (chat, store) = s.chat.conversation(0).unwrap();
        chat.thread.messages.push(Message::new(Role::User, "check this"));
        chat.persist(store);
        let id = chat.thread.id;
        let session = s.session.get_mut();
        let token = Arc::new(());
        chat.request = Some(Request {
            target: Some(Document::capture_tabs(session, s.file.clone(), id).0),
            document: session.active().buffer.document_id().clone(),
            message: (id, 1),
            receipt: false,
            confirm: channel().0,
            receiver: unbounded().1,
            token: token.clone(),
        });
        s.ed_updates(
            id,
            &token,
            vec![
                Update::Read(Source::Skill("check".into())),
                Update::Text(format!(
                    "[first]({resource}#L3) [second]({resource}#L4) [unread](references/other.md#L1) [zero]({resource}#L0)"
                )),
            ],
            tx,
        );
        for _ in 0..2 {
            s.ed_updates(id, &token, vec![Update::Read(Source::Resource(resource.into()))], tx);
        }
        let (chat, store) = s.chat.conversation(id).unwrap();
        stop(chat, store);
        let saved = store.load(id).unwrap();
        let skill = saved.messages[0].skill.as_ref().unwrap();
        assert!(skill.automatic);
        assert_eq!(skill.resources, [resource]);
        assert!(saved.messages[1].skill.is_none());
        s.chat_paste("次の質問");
        tx.instant();
    });
    rt.frame(0.05);
    rt.frame(0.3);
    assert!(rt.find_by_role("link", "Skill: $check · Auto").is_ok());
    assert!(rt.find("sources").is_none());
    let elements = rt.elements();
    let size = |label: &str| {
        let element = elements.iter().find(|e| e.text.as_deref() == Some(label)).unwrap();
        element.text_style.as_ref().unwrap().size
    };
    assert!(size("Skill: $check · Auto") < size("check this"));
    assert_eq!(size("Read: references/style.md:3"), size("Skill: $check · Auto"));
    assert!(rt.find_by_role("link", "unread").is_err());
    assert!(rt.find_by_role("link", "zero").is_err());
    rt.click_by_role("link", "Read: references/style.md:3");
    rt.frame(0.05);
    assert!(rt.find("ed-reference").unwrap().0 > rt.find("editor").unwrap().0);
    let (_, first) = rt.find("cited-line").unwrap();
    rt.click_by_role("link", "second");
    rt.frame(0.05);
    assert!(rt.find("cited-line").unwrap().1 > first);
    assert_eq!(rt.state.session.get_mut().active().buffer.text(), "draft");
    assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "次の質問");
    assert_eq!(rt.state.session.get_mut().tabs.len(), 1);
    let (x, y) = rt.find("close-preview").unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.05);
    assert!(rt.find("ed-reference").is_none());
    assert!(rt.find_by_role("link", "first").is_ok());
}

#[test]
fn project_review_from_file_reads_to_inline_decisions() {
    use std::fs;

    use serde_json::json;

    let dir = tempdir().unwrap();
    let db = dir.path().join("session.sqlite");
    let root = dir.path().join("Book");
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let first = root.join("01.md");
    let second = root.join("02.md");
    fs::write(&first, "# 登録手順\n\n新しいユーザを登録します。\n").unwrap();
    fs::write(&second, "# アカウント設定\n\nユーザの情報を変更できます。\n").unwrap();
    let mut session = Session::restore(&db).unwrap();
    session.open_folder(&root).unwrap();
    session.add(Some(first.clone())).unwrap();
    let mut rt = app(session, db, None)
        .headless_runtime((1120., 640.), Env { system_dark: false, scale: 1. });
    let prompt = "全章の「ユーザ」を「ユーザー」に統一して。";
    rt.update(|s, tx| {
        s.toggle(Panel::Ed, tx);
        s.chat.prompt_mut().unwrap().replace(0, 0, prompt);
        s.changed(tx);
    });
    let click = |rt: &mut Runtime<Workspace>, key| {
        rt.frame(0.3);
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.3);
    };
    let s = &mut rt.state;
    s.chat.prompt_mut().unwrap().replace(0, prompt.len(), "");
    let (chat, store) = s.chat.conversation(0).unwrap();
    chat.thread.messages.push(Message::new(Role::User, prompt));
    chat.thread.targets.insert(0, "01.md".into());
    chat.persist(store);
    let id = chat.thread.id;
    let (target, mut doc) = Document::capture_tabs(s.session.get_mut(), s.file.clone(), id);
    let (confirm, replies) = channel();
    let token = Arc::new(());
    chat.request = Some(Request {
        target: Some(target),
        document: s.session.get_mut().active().buffer.document_id().clone(),
        message: (id, 1),
        receipt: false,
        confirm,
        receiver: unbounded().1,
        token: token.clone(),
    });
    for path in ["02.md", "01.md"] {
        let read = doc.invoke("read_project_file", &json!({"path":path}), |_| unreachable!());
        let args = json!({"files":[{"file_id":read["file_id"],"changes":[{
            "reason":"本文の表記を「ユーザー」に統一します。",
            "edits":[{"operation":"replace","original":"ユーザ","replacement":"ユーザー"}]
        }]}]});
        let response = doc.invoke("propose_multi_file_edits", &args, |action| {
            rt.update(|s, tx| s.ed_updates(id, &token, vec![Update::Apply(action)], tx));
            replies.try_recv().unwrap()
        });
        assert_eq!(response, json!({"proposed":1}));
    }
    rt.update(|s, tx| {
        s.ed_updates(
            id,
            &token,
            vec![Update::Text("2 つの章で表記の統一を提案しました。".into())],
            tx,
        );
        s.chat.conversation(id).unwrap().0.request.take();
        s.changed(tx);
    });
    assert!(!rt.state.session.get_mut().tabs.iter().any(|ed| ed.path == second));
    let alt = |rt: &mut Runtime<Workspace>, key| {
        rt.key(KeyEvent {
            key: Key::Command(key),
            mods: Mods { alt: true, ..Mods::NONE },
        });
        rt.frame(0.2);
    };
    rt.update(|s, tx| {
        s.focus_editor(tx);
        s.session.get_mut().active().set_mode(Mode::Normal);
        s.changed(tx);
    });
    alt(&mut rt, 'n');
    assert_eq!(rt.state.session.get_mut().active().path, first);
    assert!(rt.find("floating-review").is_some());
    click(&mut rt, "review-file-1-02.md");
    assert_eq!(rt.state.session.get_mut().active().path, second);
    click(&mut rt, "review-file-1-01.md");
    assert_eq!(rt.state.session.get_mut().active().path, first);
    alt(&mut rt, 'n');
    assert_eq!(rt.state.session.get_mut().active().path, second);
    rt.update(|s, tx| s.toggle(Panel::Preview, tx));
    alt(&mut rt, 'p');
    assert_eq!(rt.state.session.get_mut().active().path, first);
    alt(&mut rt, 'a');
    assert_eq!(rt.state.session.get_mut().active().path, second);
    assert!(rt.state.session.get_mut().active().reading);
    assert!(rt.find("decline").is_some());
    alt(&mut rt, 'd');
    assert!(rt.find("decline").is_none());
    let (_, store) = rt.state.chat.conversation(id).unwrap();
    let saved = store.load(id).unwrap();
    let items = &saved.messages[1].review;
    assert_eq!((items[0].path.as_deref(), items[0].accepted), (Some("02.md"), Some(false)));
    assert_eq!((items[1].path.as_deref(), items[1].accepted), (Some("01.md"), Some(true)));
    assert!(fs::read_to_string(&first).unwrap().contains("ユーザーを"));
    assert!(fs::read_to_string(&second).unwrap().contains("ユーザの"));
    click(&mut rt, "review-return-1");
    assert_eq!(rt.state.session.get_mut().active().path, first);
}

#[test]
fn proposals_and_search_respect_the_focused_prompt() {
    use serde_json::json;

    use crate::{K, Mods};

    for case in [
        "prompt",
        "show search",
        "search during draft",
        "japanese",
        "reading",
        "other tab",
        "project tab",
        "parked project",
        "stale text",
    ] {
        let dir = tempdir().unwrap();
        let file = dir.path().join("session.sqlite");
        let mut session = Session::restore(&file).unwrap();
        session.new_scratch();
        if matches!(case, "project tab" | "parked project") {
            session.open_folder(dir.path()).unwrap();
            session.new_scratch();
        }
        session.active().replace(0, 0, "朝は雨");
        session.active().set_external_selection(0..0);
        let mut rt = app(session, file, None)
            .headless_runtime((900., 540.), Env { system_dark: false, scale: 1. });
        let s = &mut rt.state;
        let tx = &mut Tx::default();
        s.toggle(Panel::Ed, tx);
        let (chat, store) = s.chat.conversation(0).unwrap();
        chat.thread.messages.push(Message::new(Role::User, "直して"));
        if s.session.get_mut().project_root().is_some() {
            chat.thread.targets.insert(0, s.session.get_mut().active().title());
        }
        chat.persist(store);
        let id = chat.thread.id;
        let session = s.session.get_mut();
        let (target, mut doc) = Document::capture_tabs(session, s.file.clone(), id);
        let (confirm, replies) = channel();
        let token = Arc::new(());
        chat.request = Some(Request {
            target: Some(target),
            document: session.active().buffer.document_id().clone(),
            message: (id, 1),
            receipt: false,
            confirm,
            receiver: unbounded().1,
            token: token.clone(),
        });
        if case != "prompt" {
            s.ed_updates(id, &token, vec![Update::Text("確認中".into())], tx);
        }
        assert!(s.chat_focused);
        match case {
            "show search" | "search during draft" => {
                let read = doc.invoke(
                    "search",
                    &json!({"query":"雨", "source":"tabs"}),
                    |_| unreachable!(),
                );
                assert!(read["tabs"]["results"].is_array());
                assert!(!s.session.get_mut().active().global_search());
                if case == "search during draft" {
                    s.chat_paste("pending");
                }
                let result = doc.invoke(
                    "search",
                    &json!({"query":"雨", "source":"panel", "cursor":null}),
                    |action| {
                        s.ed_updates(id, &token, vec![Update::Apply(action)], tx);
                        replies.try_recv().unwrap()
                    },
                );
                let ed = s.session.get_mut().active();
                if case == "show search" {
                    assert_eq!(result, json!("searching"));
                    assert!(ed.global_search());
                    assert_eq!(ed.cmd, "雨");
                    assert!(!s.chat_focused);
                } else {
                    assert!(result["error"].is_string());
                    assert!(!ed.global_search());
                    assert!(s.chat_focused);
                    assert_eq!(s.chat.prompt().unwrap().buffer.text(), "pending");
                }
                continue;
            }
            "japanese" => {
                s.chat_key(K::F(2), Mods::NONE, tx);
                s.chat_key(K::Char('k'), Mods::NONE, tx);
            }
            "reading" => {
                s.chat_key(K::Tab, Mods::NONE, tx);
            }
            "other tab" => s.session.get_mut().new_scratch(),
            "project tab" => {
                s.session.get_mut().new_scratch();
                s.chat_follow();
                s.chat_paste("next request");
            }
            "parked project" => {
                s.close_project(false, tx);
                assert!(s.session.get_mut().project_root().is_some());
                assert!(s.session.get_mut().active().msg.contains("switch workspaces"));
                s.session.get_mut().select_workspace(0).unwrap();
                s.chat_follow();
            }
            "prompt" => (),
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
        if matches!(case, "project tab" | "parked project") {
            let (chat, store) = s.chat.conversation(id).unwrap();
            stop(chat, store);
            let saved = store.load(id).unwrap();
            assert_eq!(saved.target(1), Some(saved.targets[&0].as_str()));
            assert!(s.session.get_mut().active().buffer.text().is_empty());
            if case == "project tab" {
                assert_eq!(s.chat.prompt().unwrap().buffer.text(), "next request");
                s.chat
                    .prompt_mut()
                    .unwrap()
                    .replace(0, "next request".len(), "/handoff");
                s.chat_command(GuiCommand::SendChat, tx);
                assert!(s.chat.conversation(id).unwrap().0.notice.contains("Finish Review"));
                s.close_project(false, tx);
                assert!(s.session.get_mut().project_root().is_some());
                assert!(s.session.get_mut().active().msg.contains("Finish Ed or Review"));
            }
        }
        if case == "prompt" {
            let (chat, store) = s.chat.conversation(id).unwrap();
            stop(chat, store);
            let saved = store.load(id).unwrap();
            assert_eq!(saved.messages[1].content, "Sent suggestions to Review.");
            assert_eq!(saved.messages[1].review[0].edits[0].original, "雨");
            s.chat_command(GuiCommand::NewChat, tx);
            // Simulate a failed decision write while another conversation is selected.
            let (_, store) = s.chat.conversation(0).unwrap();
            let original = replace(store, Store::open(Path::new(":memory:")).unwrap());
            s.decide_review(true);
            assert_eq!(s.session.get_mut().active().buffer.text(), "朝は晴れ");
            assert!(!s.chat_flush());
            *s.chat.conversation(0).unwrap().1 = original;
            assert!(s.chat_flush());
            assert_eq!(s.session.get_mut().active().buffer.text(), "朝は晴れ");
            let (_, store) = s.chat.conversation(0).unwrap();
            assert_eq!(store.load(id).unwrap().messages[1].review[0].accepted, Some(true));
        }
    }
}
