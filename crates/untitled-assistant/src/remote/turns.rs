//! The owner keeps the transcript. A client can resume reading a turn using
//! the same byte offset after a lost reply, without starting the model again.
use std::{
    collections::{BTreeMap, VecDeque},
    io::{Error, Result},
    path::{MAIN_SEPARATOR, Path, PathBuf},
    sync::{Arc, Mutex},
    thread::{Builder, sleep},
    time::{Duration, Instant},
};

use blake3::hash;
use dirs::config_dir;
use serde_json::{from_str, to_string};
use untitled_app::editor::{ProjectEdits, remote::manuscripts::Manuscripts};
use untitled_review::ChangeSet;
use untitled_store::chat::{self, Decision, Message, Role, Store, Thread};
use untitled_workspace::{
    Ed, EdFileReview, EdPartialReview, EdReply, EdRequest, EdSuggestion, EdUpdate,
};
use uuid::Uuid;

use crate::{
    definitions::Definitions,
    ed::{
        self, Action, Document, Receipt, ToolResult, messages, run_btw, suggest_title, web_prompt,
    },
};

static TURNS: Mutex<VecDeque<Arc<Turn>>> = Mutex::new(VecDeque::new());

struct Turn {
    id: Uuid,
    db: PathBuf,
    scope: String,
    peer: String,
    progress: Mutex<Progress>,
}

#[derive(Default)]
struct Progress {
    text: String,
    stopped: bool,
    finished: Option<Result<()>>,
    last_read: Option<Instant>,
}

fn previous(messages: &[Message]) -> Vec<(String, String)> {
    let mut budget = 256 * 1024;
    let mut pairs: Vec<_> = messages
        .rchunks_exact(2)
        .take(15)
        .map_while(|pair| {
            budget = usize::checked_sub(budget, pair[0].content.len() + pair[1].content.len())?;
            Some((pair[0].content.clone(), pair[1].content.clone()))
        })
        .collect();
    pairs.reverse();
    pairs
}

#[derive(Default)]
struct Proposals {
    changes: Vec<ChangeSet>,
    files: BTreeMap<String, (Arc<String>, ChangeSet)>,
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
struct Metadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<Vec<EdFileReview>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changes: Option<Vec<EdSuggestion>>,
}

fn suggestion(change: ChangeSet) -> EdSuggestion {
    EdSuggestion {
        item: 0,
        reason: change.reason,
        edits: change.edits,
    }
}

impl Proposals {
    fn project(&mut self, root: &Path, batch: Vec<ProjectEdits<ChangeSet>>) -> ToolResult<Receipt> {
        let count = batch.len();
        let edits = self.files.values().map(|(_, c)| c.edits.len()).sum::<usize>()
            + batch
                .iter()
                .flat_map(|f| &f.changes)
                .map(|c| c.edits.len())
                .sum::<usize>();
        if edits > 100 {
            return Err("Expected at most 100 project edits per turn");
        }
        let paths = batch
            .iter()
            .map(|file| {
                file.path
                    .strip_prefix(root)
                    .ok()
                    .and_then(Path::to_str)
                    .map(|s| s.replace(MAIN_SEPARATOR, "/"))
                    .filter(|s| Manuscripts::valid_path(s))
                    .ok_or("Expected a saved project Markdown file")
            })
            .collect::<ToolResult<Vec<_>>>()?;
        // A file can occur in several tool calls but has just one approval.
        for (path, file) in paths.into_iter().zip(batch) {
            let (_, group) = self
                .files
                .entry(path)
                .or_insert_with(|| (file.text, ChangeSet { reason: String::new(), edits: vec![] }));
            for change in file.changes {
                if !group.reason.is_empty() {
                    group.reason.push('\n');
                }
                group.reason.push_str(&change.reason);
                group.edits.extend(change.edits);
            }
        }
        Ok(Receipt::Proposed(count))
    }

    fn finish(self, text: &str, message: &mut Message) -> Metadata {
        if !self.files.is_empty() {
            let files: Vec<_> = self
                .files
                .into_iter()
                .enumerate()
                .map(|(item, (path, (snapshot, change)))| {
                    message.review.push(chat::ReviewItem {
                        path: Some(path.clone()),
                        accepted: None,
                        edits: review_edits(&snapshot, &change).collect(),
                    });
                    EdFileReview {
                        item,
                        path,
                        digest: hash(snapshot.as_bytes()).to_string(),
                        change: suggestion(change),
                    }
                })
                .collect();
            return Metadata { files: Some(files), ..Default::default() };
        }
        message.review = self
            .changes
            .iter()
            .map(|set| chat::ReviewItem {
                path: None,
                accepted: None,
                edits: review_edits(text, set).collect(),
            })
            .collect();
        let changes: Vec<_> = self.changes.into_iter().map(suggestion).collect();
        Metadata {
            digest: Some(hash(text.as_bytes()).to_string()),
            changes: Some(changes),
            files: None,
        }
    }
}

fn review_edits(text: &str, change: &ChangeSet) -> impl Iterator<Item = chat::Edit> {
    change.edits.iter().map(|(range, after)| chat::Edit {
        original: text[range.clone()].to_owned(),
        replacement: after.clone(),
    })
}

impl Turn {
    fn delta(&self, chunk: &str) -> bool {
        let mut p = self.progress.lock().unwrap();
        if p.stopped
            || p.last_read.is_some_and(|at| at.elapsed() > Duration::from_secs(120))
            || p.text.len() + chunk.len() > 2 * 1024 * 1024
        {
            return false;
        }
        p.text.push_str(chunk);
        true
    }

    fn read(&self, offset: usize) -> Result<EdReply> {
        // Coalesce fast token bursts without holding the registry or a network task.
        if offset != 0 || self.progress.lock().unwrap().finished.is_none() {
            sleep(Duration::from_millis(120));
        }
        let mut p = self.progress.lock().unwrap();
        p.last_read = Some(Instant::now());
        if p.stopped {
            return Err(Error::other("Ed stopped"));
        }
        if let Some(result) = &p.finished {
            result
                .as_ref()
                .map_err(|_| Error::other("Ed failed. Check settings on the owner device."))?;
            drop(p);
            // The cached stream must not replay items already answered on another device.
            return completed(
                &self.db,
                &self.scope,
                &self.peer,
                self.id,
                &EdRequest::Read { offset },
            )?
            .ok_or_else(|| Error::other("Missing Ed turn"));
        }
        let delta = p
            .text
            .get(offset..)
            .ok_or_else(|| Error::other("Invalid Ed cursor"))?;
        let update = EdUpdate {
            delta: delta.into(),
            offset: Some(p.text.len()),
            ..Default::default()
        };
        drop(p);
        Ok(EdReply::Update(Box::new(update)))
    }

    fn run(self: &Arc<Self>, root: &Path, path: &Path, args: Ed) -> Result<()> {
        let mut store = Store::open(&self.db)?;
        if let EdRequest::Side { prompt, thread, fork } = args.request {
            let mut history = side_thread(&store, &self.scope, thread, fork)?;
            history.messages.push(Message::new(Role::User, prompt));
            run_btw(&messages(&history), |chunk| self.delta(chunk)).map_err(Error::other)?;
            let answer = self.progress.lock().unwrap();
            if answer.stopped {
                return Err(Error::other("Stopped"));
            }
            history.messages.push(Message::new(Role::Assistant, &answer.text));
            drop(answer);
            return store.save_turn(
                &mut history,
                &self.id.to_string(),
                &self.peer,
                r#"{"changes":[]}"#,
            );
        }
        let EdRequest::Start { client, prompt, text, selections, fresh, thread } = args.request
        else {
            return Err(Error::other("Expected a new Ed turn"));
        };
        let project = selections.is_empty() && root.is_absolute() && path.starts_with(root);
        let scopes = selections.into_iter().map(|[a, b]| a..b).collect();
        let doc = Document::manuscript(root, path, text.clone(), scopes).map_err(Error::other)?;
        let skill = web_prompt(&prompt)
            .unwrap_or(&prompt)
            .strip_prefix('$')
            .and_then(|s| s.split_whitespace().next());
        let mut turn = definitions()?
            .turn(skill)
            .map_err(|_| Error::other("Ed skill unavailable"))?;
        let latest = if fresh {
            None
        } else if let Some(id) = thread {
            let history = store.load(id)?;
            if history.document.as_ref() != Some(&self.scope) || history.btw.is_some() {
                return Err(Error::other("Wrong manuscript"));
            }
            Some(history)
        } else {
            match store.latest(Some(&self.scope))? {
                Some(Thread { btw: Some(side), .. }) => Some(store.load(side.parent)?),
                latest => latest,
            }
        };
        let mut history = latest.unwrap_or_else(|| Thread {
            document: Some(self.scope.clone()),
            ..Default::default()
        });
        history.targets.insert(history.messages.len(), args.file.path);
        history.messages.push(Message::new(Role::User, prompt));
        let stream = self.clone();
        let mut proposals = Proposals::default();
        ed::run(
            doc.clone(),
            &mut turn,
            ed::Environment { client, remote: self.peer != "local" },
            &messages(&history),
            |_| {},
            |action| {
                if project && let Action::ProjectEdits(batch) = action {
                    return proposals.project(root, batch);
                }
                proposals.changes = doc.manuscript_changes(action)?;
                Ok(Receipt::Proposed(proposals.changes.len()))
            },
            move |delta| stream.delta(delta),
        )
        .map_err(Error::other)?;
        let answer = self.progress.lock().unwrap();
        if answer.stopped {
            return Err(Error::other("Stopped"));
        }
        let mut message = Message::new(Role::Assistant, &answer.text);
        drop(answer);
        let metadata = proposals.finish(&text, &mut message);
        history.messages.last_mut().unwrap().skill = turn.active;
        history.messages.push(message);
        store.save_turn(&mut history, &self.id.to_string(), &self.peer, &to_string(&metadata)?)
    }
}

fn side_thread(store: &Store, scope: &str, thread: i64, fork: bool) -> Result<Thread> {
    let history = store.load(thread)?;
    if history.document.as_deref() != Some(scope)
        || history.btw.is_some() == fork
        || history.messages.len() < 2
    {
        return Err(Error::other("Invalid side conversation"));
    }
    if !fork {
        return Ok(history);
    }
    Ok(Thread {
        document: Some(scope.into()),
        btw: Some(chat::Aside::fork(&history)),
        ..Default::default()
    })
}

fn completed(
    db: &Path,
    scope: &str,
    peer: &str,
    id: Uuid,
    request: &EdRequest,
) -> Result<Option<EdReply>> {
    let mut store = Store::open(db)?;
    let (digest, selected) = match request {
        EdRequest::Resume { digest, selected } => (Some(digest), *selected),
        _ => (None, None),
    };
    if selected.is_some_and(|[t, p]| t <= 0 || p <= 0) {
        return Err(Error::other("Invalid Ed selection"));
    }
    let Some((thread, position, metadata)) =
        store.manuscript_turn(scope, &id.to_string(), peer, digest.is_some(), selected)?
    else {
        return Ok(None);
    };
    if let EdRequest::Decide { item, accepted } = *request {
        store.decide(Decision { thread, position, item, accepted })?;
        return Ok(Some(EdReply::Empty));
    }
    if matches!(request, EdRequest::Stop) {
        return Ok(Some(EdReply::Empty));
    }
    let history = store.load(thread)?;
    let messages = &history.messages;
    let answer = messages
        .get(position)
        .filter(|_| position > 0)
        .ok_or_else(|| Error::other("Invalid Ed turn"))?;
    let offset = if let EdRequest::Read { offset } = *request { offset } else { 0 };
    let delta = answer
        .content
        .get(offset..)
        .ok_or_else(|| Error::other("Invalid Ed cursor"))?;
    let metadata: Metadata = from_str(&metadata)?;
    let mut result = EdUpdate {
        done: true,
        delta: delta.into(),
        offset: Some(answer.content.len()),
        prompt: Some(messages[position - 1].content.clone()),
        previous: Some(previous(&messages[..position - 1])),
        thread: Some(thread),
        parent: history
            .btw
            .as_ref()
            .map(|side| [side.parent, side.snapshot.len().saturating_sub(1) as i64]),
        ..Default::default()
    };
    if let Some(mut files) = metadata.files {
        // Never expose these as active-document changes to older clients.
        files.retain(|file| {
            answer
                .review
                .get(file.item)
                .is_some_and(|r| r.accepted.is_none() && r.path.as_ref() == Some(&file.path))
        });
        result.files = Some(files);
    } else if answer.review.iter().any(|item| item.accepted.is_some()) {
        if answer.review.iter().any(|item| item.accepted.is_none()) {
            // Keep this separate from `changes`: older clients must never enumerate
            // a filtered list or apply offsets from before an accepted edit.
            let decisions: Vec<_> = answer.review.iter().map(|item| item.accepted).collect();
            let originals: Vec<_> = answer
                .review
                .iter()
                .filter(|item| item.accepted == Some(true))
                .flat_map(|item| item.edits.iter().map(|e| e.original.clone()))
                .collect();
            result.partial = Some(EdPartialReview {
                digest: metadata.digest.ok_or_else(|| Error::other("Missing review digest"))?,
                changes: metadata
                    .changes
                    .ok_or_else(|| Error::other("Missing review changes"))?,
                decisions,
                originals,
            });
        }
    } else if digest.is_none() || digest == metadata.digest.as_ref() {
        result.changes = metadata.changes;
    }
    Ok(Some(EdReply::Update(Box::new(result))))
}

fn definitions() -> Result<Definitions> {
    let config = config_dir().ok_or_else(|| Error::other("No Ed directory"))?;
    Ok(Definitions::open(config.join("untitled/ed")))
}

pub(super) fn request(
    db: &Path,
    root: &Path,
    path: &Path,
    peer: &str,
    args: Ed,
) -> Result<EdReply> {
    let id = Uuid::parse_str(&args.turn).map_err(Error::other)?;
    let scope = format!("manuscript:{}", to_string(&(root, path, &args.file.path))?);
    let db = chat::path(db);
    match &args.request {
        EdRequest::Skills => {
            let definitions = definitions()?;
            // Only public completion metadata, never instructions, resources or configuration.
            let skills = definitions
                .skill_descriptions()
                .map(|(name, description, hint)| {
                    (name.into(), description.into(), hint.map(String::from))
                })
                .collect();
            return Ok(EdReply::Skills(skills));
        }
        EdRequest::Suggest { thread } => {
            let (current, context) = Store::open(&db)?.manuscript_title_context(&scope, *thread)?;
            return Ok(suggest_title(&context, Some(&current), true)
                .map_or(EdReply::Empty, EdReply::Title));
        }
        EdRequest::Rename { thread, page, title } => {
            let mut store = Store::open(&db)?;
            if !store.rename_manuscript_thread(&scope, *thread, title)? {
                return Err(Error::other("Conversation unavailable"));
            }
            return Ok(EdReply::Page(store.manuscript_page(&scope, "", *page, None, true)?));
        }
        EdRequest::Browse { query, page, thread } => {
            return Ok(EdReply::Page(Store::open(&db)?.manuscript_page(
                &scope,
                query,
                *page,
                *thread,
                query.is_empty(),
            )?));
        }
        EdRequest::History { query, page } => {
            let hits = Store::open(&db)?.manuscript_history(&scope, query, *page)?;
            return Ok(EdReply::Update(Box::new(EdUpdate {
                done: true,
                history: Some(hits),
                ..Default::default()
            })));
        }
        _ => {}
    }
    let turns = TURNS.lock().unwrap();
    let same = |t: &Turn| t.db == db && t.scope == scope;
    if !matches!(args.request, EdRequest::Decide { .. })
        && let Some(t) = turns
            .iter()
            .find(|t| t.id == id && same(t) && t.peer == peer)
            .cloned()
    {
        drop(turns);
        return match args.request {
            EdRequest::Stop => {
                t.progress.lock().unwrap().stopped = true;
                Ok(EdReply::Empty)
            }
            EdRequest::Read { offset } => t.read(offset),
            EdRequest::Start { .. } | EdRequest::Side { .. } => t.read(0),
            _ => Err(Error::other("Unknown turn operation")),
        };
    }
    drop(turns);
    if let Some(response) = completed(&db, &scope, peer, id, &args.request)? {
        return Ok(response);
    }
    if !matches!(&args.request, EdRequest::Start { prompt, .. } | EdRequest::Side { prompt, .. } if !prompt.trim().is_empty())
    {
        return Err(Error::other("No matching Ed turn"));
    }
    let mut turns = TURNS.lock().unwrap();
    if turns.iter().any(|t| t.id == id) {
        return Err(Error::other("Duplicate Ed turn"));
    }
    let active = |t: &Turn| t.progress.lock().unwrap().finished.is_none();
    if turns.iter().any(|t| same(t) && active(t)) || turns.iter().filter(|t| active(t)).count() >= 4
    {
        return Err(Error::other("Ed busy"));
    }
    if turns.len() >= 32 {
        let at = turns.iter().position(|t| !active(t)).unwrap();
        turns.remove(at);
    }
    let turn = Arc::new(Turn {
        id,
        db,
        scope,
        peer: peer.into(),
        progress: Mutex::new(Progress {
            last_read: Some(Instant::now()),
            ..Default::default()
        }),
    });
    let worker = turn.clone();
    let (root, path) = (root.to_owned(), path.to_owned());
    Builder::new().spawn(move || {
        let result = worker.run(&root, &path, args);
        worker.progress.lock().unwrap().finished = Some(result);
    })?;
    turns.push_back(turn.clone());
    drop(turns);
    turn.read(0)
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::fs::write;

    #[cfg(test)]
    use serde_json::to_string;
    use serde_json::{Value, from_value, json};
    #[cfg(test)]
    use tempfile::tempdir;
    use untitled_workspace::{EdRow, Request};

    use super::*;
    #[cfg(test)]
    use crate::ed::Action;

    // Decode the wire fixtures before dispatching the typed request.
    fn request(
        db: &Path,
        root: &Path,
        path: &Path,
        peer: &str,
        mut args: Value,
    ) -> Result<EdReply> {
        args["project"] = json!("book");
        super::super::handle(db, root, path, peer, Request::Ed(from_value(args)?))?.ed()
    }

    fn update(reply: EdReply) -> EdUpdate {
        let EdReply::Update(value) = reply else { panic!("expected stream update") };
        *value
    }

    fn page(reply: EdReply) -> Vec<EdRow> {
        let EdReply::Page(rows) = reply else { panic!("expected history page") };
        rows
    }

    #[test]
    fn side_conversation_resumes_at_its_parent_without_modifying_it() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("chat.sqlite");
        let mut store = Store::open(&db)?;
        let mut main = Thread {
            document: Some("book".into()),
            messages: vec![
                Message::new(Role::User, "question"),
                Message::new(Role::Assistant, "answer"),
            ],
            ..Default::default()
        };
        store.save_turn(&mut main, &Uuid::now_v7().to_string(), "A", "{}")?;
        assert!(side_thread(&store, "other", main.id, true).is_err());
        let mut side = side_thread(&store, "book", main.id, true)?;
        side.messages =
            vec![Message::new(Role::User, "aside"), Message::new(Role::Assistant, "note")];
        store.save_turn(&mut side, &Uuid::now_v7().to_string(), "A", "{}")?;
        assert!(side_thread(&store, "book", side.id, true).is_err());
        assert_eq!(side_thread(&store, "book", side.id, false)?.messages.len(), 2);
        let resume = |selected| {
            completed(
                &db,
                "book",
                "B",
                Uuid::now_v7(),
                &EdRequest::Resume { selected: Some(selected), digest: String::new() },
            )
        };
        let reply = update(resume([side.id, 1])?.unwrap());
        assert_eq!(reply.delta, "note");
        assert_eq!(update(resume(reply.parent.unwrap())?.unwrap()).delta, "answer");
        assert_eq!(store.load(main.id)?.messages.len(), 2);
        Ok(())
    }

    #[test]
    fn project_review_uses_issued_snapshots_and_resumes_only_unanswered_files() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        let path = root.join("a.md");
        write(&path, "saved")?;
        write(root.join("b.md"), "winter")?;
        write(root.join("notes.txt"), "notes")?;
        let propose = "propose_multi_file_edits";
        let manuscript = |scopes| {
            Document::manuscript(&root, &path, Arc::new("spring day".into()), scopes).unwrap()
        };
        let mut doc = manuscript(vec![]);
        assert!(doc.tools().iter().any(|t| t.name == propose));
        assert!(
            manuscript(std::iter::once(0..6).collect())
                .tools()
                .iter()
                .all(|t| t.name != propose)
        );
        for denied in ["propose_file_operations", "run_javascript", "read_conversation"] {
            assert!(doc.tools().iter().all(|t| t.name != denied));
        }
        let mut read = |name: &str| {
            doc.invoke("read_project_file", &json!({"path":name}), |_| unreachable!())["file_id"]
                .clone()
        };
        let (a, b, notes) = (read("a.md"), read("b.md"), read("notes.txt"));
        let file = |id: &Value, before: &str| json!({"file_id":id,"changes":[{"reason":"season","edits":[{"operation":"replace","original":before,"replacement":"summer"}]}]});
        let mut proposals = Proposals::default();
        let mut submit = |files| {
            doc.invoke(propose, &json!({"files":files}), |action| {
                let Action::ProjectEdits(batch) = action else { panic!() };
                proposals.project(&root, batch)
            })
        };
        assert!(submit(vec![file(&a, "spring"), file(&notes, "notes")])["error"].is_string());
        assert_eq!(submit(vec![file(&b, "winter"), file(&a, "spring")])["proposed"], 2);
        assert_eq!(submit(vec![file(&a, "day")])["proposed"], 1);
        let mut answer = Message::new(Role::Assistant, "two files");
        let metadata = proposals.finish("spring day", &mut answer);
        assert_eq!(answer.review.len(), 2);
        assert_eq!(answer.review[0].edits.len(), 2);
        assert_eq!(answer.review[0].edits[0].original, "spring");
        assert_eq!(answer.review[1].path.as_deref(), Some("b.md"));
        let serialized = to_string(&metadata)?;
        assert!(!serialized.contains(root.to_str().unwrap()));
        let mut history = Thread {
            document: Some(format!("manuscript:{}", json!([root, path, "a.md"]))),
            messages: vec![Message::new(Role::User, "edit both"), answer],
            ..Default::default()
        };
        let db = root.join("session.sqlite");
        let turn = Uuid::now_v7();
        Store::open(&chat::path(&db))?.save_turn(
            &mut history,
            &turn.to_string(),
            "A",
            &serialized,
        )?;
        request(
            &db,
            &root,
            &path,
            "A",
            json!({"operation":"decide","path":"a.md","turn":turn,"item":0,"accepted":true}),
        )?;
        let handle = Uuid::now_v7();
        let resume = json!({"operation":"resume","path":"a.md","turn":handle,"digest":"changed"});
        let reply = update(request(&db, &root, &path, "B", resume.clone())?);
        assert!(reply.changes.is_none() && reply.partial.is_none());
        assert_eq!(reply.files.unwrap(), metadata.files.unwrap()[1..]);
        request(
            &db,
            &root,
            &path,
            "B",
            json!({"operation":"decide","path":"a.md","turn":handle,"item":1,"accepted":false}),
        )?;
        assert!(
            update(request(&db, &root, &path, "B", resume)?)
                .files
                .unwrap()
                .is_empty()
        );
        assert_eq!(std::fs::read_to_string(path)?, "saved");
        assert_eq!(std::fs::read_to_string(root.join("b.md"))?, "winter");
        Ok(())
    }

    #[test]
    fn resume_after_restart_scopes_feedback_and_checks_the_draft() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path();
        let db = root.join("session.sqlite");
        let path = root.join("a.md");
        let id = Uuid::now_v7();
        let mut answer = Message::new(Role::Assistant, "春夏");
        answer.review.push(chat::ReviewItem {
            path: None,
            accepted: None,
            edits: vec![chat::Edit { original: "春".into(), replacement: "夏".into() }],
        });
        let mut history = Thread {
            document: Some(format!("manuscript:{}", json!([root, path, "a.md"]))),
            messages: vec![Message::new(Role::User, "季節"), answer],
            ..Default::default()
        };
        let metadata = json!({"digest":"same","changes":[{"reason":"季節","edits":[[{"start":0,"end":3},"夏"]]}]});
        Store::open(&chat::path(&db))?.save_turn(
            &mut history,
            &id.to_string(),
            "A",
            &metadata.to_string(),
        )?;
        let read = json!({"operation":"read","path":"a.md","turn":id,"offset":3});
        assert_eq!(update(request(&db, root, &path, "A", read.clone())?).delta, "夏");
        assert!(request(&db, root, &path, "B", read).is_err());
        let handle = Uuid::now_v7();
        let mut resume =
            json!({"operation":"resume","path":"a.md","turn":handle,"digest":"different"});
        assert!(
            update(request(&db, root, &path, "B", resume.clone())?)
                .changes
                .is_none()
        );
        resume["digest"] = json!("same");
        let changes = update(request(&db, root, &path, "B", resume.clone())?)
            .changes
            .unwrap();
        assert_eq!(
            changes,
            [EdSuggestion {
                item: 0,
                reason: "季節".into(),
                edits: vec![(0..3, "夏".into())]
            }]
        );
        let mut decision =
            json!({"operation":"decide","turn":handle,"path":"a.md","item":0,"accepted":true});
        for _ in 0..2 {
            request(&db, root, &path, "B", decision.clone())?;
        }
        decision["accepted"] = json!(false);
        assert!(request(&db, root, &path, "B", decision).is_err());
        assert!(update(request(&db, root, &path, "B", resume)?).changes.is_none());
        let saved = Store::open(&chat::path(&db))?.load(history.id)?;
        assert_eq!(saved.messages.len(), 2);
        assert_eq!(saved.decision_count(), 1);
        let mut answer = saved.messages[1].clone();
        answer.review.push(answer.review[0].clone());
        history.messages.push(Message::new(Role::User, "次"));
        history.messages.push(answer);
        let next = Uuid::now_v7();
        let mut metadata = metadata;
        metadata["changes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"reason":"句点","edits":[[{"start":3,"end":3},"。"]]}));
        Store::open(&chat::path(&db))?.save_turn(
            &mut history,
            &next.to_string(),
            "A",
            &metadata.to_string(),
        )?;
        request(
            &db,
            root,
            &path,
            "A",
            json!({"operation":"decide","turn":next,"path":"a.md","item":0,"accepted":true}),
        )?;
        let search = json!({"operation":"history","path":"a.md","turn":Uuid::now_v7(),"page":0,"query":"次"});
        let hits = update(request(&db, root, &path, "B", search)?).history.unwrap();
        assert_eq!(hits, [(history.id, 3, "次".into(), "春夏".into())]);
        let mut browse =
            json!({"operation":"browse","path":"a.md","turn":Uuid::now_v7(),"page":0,"query":""});
        assert_eq!(page(request(&db, root, &path, "B", browse.clone())?), hits);
        let mut rename = json!({"operation":"rename","path":"a.md","turn":Uuid::now_v7(),
            "page":0,"thread":history.id,"title":" 春の話 "});
        assert!(request(&db, root, &root.join("other.md"), "B", rename.clone()).is_err());
        let mut draft = Thread {
            document: history.document.clone(),
            draft: "未完".into(),
            ..Default::default()
        };
        Store::open(&chat::path(&db))?.save(&mut draft)?;
        let mut suggest = json!({"operation":"suggest","path":"a.md","turn":Uuid::now_v7(),
            "thread":history.id});
        assert!(request(&db, root, &root.join("other.md"), "B", suggest.clone()).is_err());
        suggest["thread"] = json!(draft.id);
        assert!(request(&db, root, &path, "B", suggest).is_err());
        rename["thread"] = json!(draft.id);
        assert!(request(&db, root, &path, "B", rename.clone()).is_err());
        rename["thread"] = json!(history.id);
        let renamed = [(history.id, 3, "春の話".to_owned(), "春夏".to_owned())];
        assert_eq!(page(request(&db, root, &path, "B", rename)?), renamed);
        assert_eq!(page(request(&db, root, &path, "B", browse.clone())?), renamed);
        browse["query"] = json!("季節");
        browse["thread"] = json!(history.id);
        assert_eq!(
            page(request(&db, root, &path, "B", browse.clone())?),
            [(history.id, 1, "季節".into(), "春夏".into())]
        );
        assert!(page(request(&db, root, &root.join("other.md"), "B", browse.clone())?).is_empty());
        browse["thread"] = json!(history.id + 1);
        assert!(page(request(&db, root, &path, "B", browse)?).is_empty());
        let handle = Uuid::now_v7();
        let resume = json!({"operation":"resume","path":"a.md","turn":handle,"selected":[history.id,3],"digest":"changed"});
        let reply = update(request(&db, root, &path, "B", resume.clone())?);
        assert!(reply.changes.is_none());
        let partial = reply.partial.unwrap();
        assert_eq!(partial.decisions, [Some(true), None]);
        assert_eq!(partial.originals, ["春"]);
        request(
            &db,
            root,
            &path,
            "B",
            json!({"operation":"decide","turn":handle,"path":"a.md","item":1,"accepted":false}),
        )?;
        assert!(update(request(&db, root, &path, "B", resume)?).partial.is_none());
        let saved = Store::open(&chat::path(&db))?.load(history.id)?;
        assert_eq!(saved.messages[3].review[1].accepted, Some(false));
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn replay_is_scoped_to_the_peer_and_uses_utf8_byte_offsets() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path();
        let db = root.join("session.sqlite");
        let path = root.join("a.md");
        let id = Uuid::new_v4();
        let turn = Arc::new(Turn {
            id,
            db: chat::path(&db),
            peer: "A".into(),
            scope: format!("manuscript:{}", json!([root, path, "a.md"])),
            progress: Mutex::default(),
        });
        assert!(turn.delta("春"));
        assert_eq!(update(turn.read(0)?).offset, Some(3));
        turn.progress.lock().unwrap().last_read = Some(Instant::now() - Duration::from_secs(121));
        assert!(!turn.delta("遅延"));
        assert_eq!(update(turn.read(0)?).delta, "春");
        assert!(turn.delta("夏"));
        TURNS.lock().unwrap().push_back(turn.clone());
        let read = json!({"operation":"read","turn":id,"path":"a.md","offset":3});
        assert!(request(&db, root, &path, "B", read.clone()).is_err());
        assert!(turn.read(1).is_err());
        for _ in 0..2 {
            assert_eq!(update(request(&db, root, &path, "A", read.clone())?).delta, "夏");
        }
        request(&db, root, &path, "A", json!({"operation":"stop","turn":id,"path":"a.md"}))?;
        assert!(!turn.delta("秋"));
        TURNS.lock().unwrap().retain(|t| t.id != id);
        Ok(())
    }
}
