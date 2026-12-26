use std::sync::mpsc::{Receiver, channel};

use blake3::hash;
use commits::Review;
use manuscripts::Approval;
pub use untitled_workspace::EdSuggestion as Suggestion;
use untitled_workspace::{
    Ed, EdFileReview as FileReview, EdPartialReview as PartialReview, EdRequest,
    EdUpdate as Update, File, Project, ReviewBatch,
};
use uuid::Uuid;

use super::*;

mod review;
mod stream;

pub(super) struct Conversation {
    target: WorkspaceId,
    document: String,
    messages: Vec<(String, String)>,
    thread: Option<i64>,
    parent: Option<[i64; 2]>,
    fresh: bool,
    waiting: Option<(Stream, Vec<Suggestion>)>,
    project: Option<ProjectReview>,
}

struct ProjectReview {
    turn: Uuid,
    origin: String,
    sidebar: bool,
    files: Vec<FileReview>,
}

fn ed_args(target: &WorkspaceId, path: &str, turn: String, request: EdRequest) -> Args {
    let project = match target {
        Remote { project, .. } => project.clone(),
        _ => "local".into(),
    };
    Args::Ed(Ed {
        file: File { project: Project { project }, path: path.into() },
        turn,
        request,
    })
}

fn checked(mut file: FileReview, text: &str) -> Result<Suggestion> {
    if hash(text.as_bytes()).to_string() != file.digest {
        return Err(Error::other("Draft differs from the reviewed text; proposal skipped"));
    }
    file.change.item = file.item;
    file.change.reason = format!("{} · {}", file.path, file.change.reason);
    Ok(file.change)
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Feedback {
    target: WorkspaceId,
    turn: String,
    path: String,
    item: usize,
    accepted: bool,
}

impl Feedback {
    fn arguments(&self) -> Args {
        ed_args(
            &self.target,
            &self.path,
            self.turn.clone(),
            EdRequest::Decide { item: self.item, accepted: self.accepted },
        )
    }

    pub(super) fn call(&self) -> Option<Call> {
        let Remote { peer, .. } = &self.target else { return None };
        Some(Call {
            target: self.target.clone(),
            ..Call::background_for(peer, Op::Ed, self.arguments())
        })
    }
}

pub(super) struct Stream {
    id: Uuid,
    local_path: PathBuf,
    path: String,
    target: WorkspaceId,
    document: String,
    original: Arc<String>,
    prompt: String,
    reply: String,
    sidebar: bool,
    allow_project: bool,
}

pub(super) struct Batch {
    approval: Approval,
    changes: Vec<Suggestion>,
    next: usize,
    form: ReviewBatch,
}

pub struct OwnerReview {
    pub display: String,
    call: Call,
    state: Option<String>,
}

impl OwnerReview {
    pub(super) fn from_call(session: &Session, call: Call, value: Review) -> Result<Self> {
        let Review { display, state } = value;
        let review = Self { display, state, call };
        review.check(session)?;
        Ok(review)
    }

    fn check(&self, session: &Session) -> Result<()> {
        if session.workspace_id() == &self.call.target
            && let Some(ed) = session.tabs.get(session.panes.active())
            && ed.persistent_document_id() == self.call.source.as_deref()
            && ed.current_revision() == self.call.revision
            && !ed.buffer.dirty
            && ed
                .context
                .remote
                .as_ref()
                .is_some_and(|b| b.workspace == self.call.target && self.call.args.path() == b.path)
        {
            return Ok(());
        }
        Err(Error::other("Manuscript changed; review again"))
    }

    pub fn ready(&self) -> bool {
        self.state.is_some()
    }

    pub fn answer(self, session: &mut Session, accept: bool) -> Result<()> {
        self.check(session)?;
        let state = self.state.ok_or_else(|| Error::other("Preview only"))?;
        let decision = if accept { ElicitationAction::Accept } else { ElicitationAction::Cancel };
        let Args::Commit { path, message } = self.call.args else {
            return Err(Error::other("Invalid commit review"));
        };
        session.request(
            self.call.target,
            Op::AnswerCommit,
            Args::AnswerCommit { path, message, state, decision },
        )
    }
}

impl Session {
    pub fn owner_review(&mut self, message: &str) -> Result<Receiver<Result<OwnerReview>>> {
        if !matches!(self.workspace_id(), Remote { .. }) || message.trim().is_empty() {
            return Err(Error::other("Enter a commit message"));
        }
        let document = self
            .active()
            .persistent_document_id()
            .ok_or_else(|| Error::other("No manuscript"))?
            .to_owned();
        self.proposal_command(Builtin::Review, message)?;
        let (tx, rx) = channel();
        self.network.sidebar_reviews.insert(document, tx);
        Ok(rx)
    }

    pub fn manuscript_thread(&self) -> Option<i64> {
        self.conversation()?.thread
    }

    pub fn manuscript_aside(&self) -> bool {
        self.conversation().is_some_and(|c| c.parent.is_some())
    }

    // A lookup is not a generation. Only the latest open sidebar screen can receive it.
    pub fn manuscript_lookup(
        &mut self,
        search: Option<(&str, u32, bool)>,
    ) -> Result<Receiver<Result<EdReply>>> {
        let request = if let Some((query, page, all)) = search {
            let thread = if all {
                None
            } else {
                Some(self.manuscript_thread().ok_or_else(|| {
                    Error::other("Resume a chat or press Tab to search all chats")
                })?)
            };
            EdRequest::Browse { query: query.into(), page, thread }
        } else {
            EdRequest::Skills
        };
        self.sidebar_request(request)
    }

    pub fn suggest_manuscript_title(&mut self, thread: i64) -> Result<Receiver<Result<EdReply>>> {
        self.sidebar_request(EdRequest::Suggest { thread })
    }

    pub fn rename_manuscript_thread(
        &mut self,
        thread: i64,
        title: &str,
        page: u32,
    ) -> Result<Receiver<Result<EdReply>>> {
        self.sidebar_request(EdRequest::Rename { thread, title: title.into(), page })
    }

    fn sidebar_request(&mut self, request: EdRequest) -> Result<Receiver<Result<EdReply>>> {
        let target = self.workspace_id().clone();
        let Remote { peer, .. } = &target else {
            return Err(Error::other("Not a remote manuscript"));
        };
        let binding = self
            .tabs
            .get(self.panes.active())
            .and_then(|ed| ed.context.remote.as_ref())
            .filter(|b| {
                b.workspace == target && self.network.projects.iter().any(|p| p.id == target)
            })
            .ok_or_else(|| Error::other("Manuscript unavailable"))?;
        let id = Uuid::now_v7();
        let args = ed_args(&target, &binding.path, id.to_string(), request);
        let (tx, rx) = channel();
        if let Some((previous, _)) = self.network.sidebar_lookup.replace((id, tx)) {
            // A newer screen supersedes the response, not an accepted write.
            let previous = previous.to_string();
            self.network.queue.retain(|c| {
                c.args.ed().is_none_or(|ed| {
                    matches!(ed.request, EdRequest::Rename { .. }) || ed.turn != previous
                })
            });
        }
        self.network.queue.push_back(Call {
            target: target.clone(),
            ..Call::background_for(peer, Op::Ed, args)
        });
        Ok(rx)
    }

    pub(super) fn ask_manuscript(
        &mut self,
        target: WorkspaceId,
        path: String,
        prompt: &str,
    ) -> Result<()> {
        if self.network.turn.is_some() {
            return Err(Error::other("Ed is running; use :cancel to stop"));
        }
        let ed = self.active();
        let document = ed
            .persistent_document_id()
            .ok_or_else(|| Error::other("No manuscript identity"))?
            .to_owned();
        let selections: Vec<_> = ed.external_selections().map(|r| [r.start, r.end]).collect();
        let original = ed.buffer.snapshot();
        let local_path = ed.path.clone();
        let id = Uuid::now_v7();
        let fresh = self.conversation().is_some_and(|c| c.fresh);
        let thread = self.conversation().and_then(|c| c.thread);
        let parent = self.conversation().and_then(|c| c.parent);
        let (cmd, arg) = prompt
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((prompt.trim(), ""));
        let allow_project =
            cmd == "/resume" || (selections.is_empty() && !matches!(cmd, "/history" | "/search"));
        let request = match cmd {
            "/resume" | "/back" => {
                if self
                    .operations
                    .feedback
                    .iter()
                    .any(|f| f.target == target && f.path == path)
                {
                    return Err(Error::other(
                        "Wait for Ed to confirm your decisions before resuming",
                    ));
                }
                let selected = if cmd == "/back" {
                    Some(
                        parent
                            .filter(|_| arg.is_empty())
                            .ok_or_else(|| Error::other("Use /back in a side conversation"))?,
                    )
                } else if arg.is_empty() {
                    None
                } else {
                    let (t, p) = arg
                        .trim()
                        .split_once(':')
                        .ok_or_else(|| Error::other("Use /resume THREAD:POSITION"))?;
                    Some([
                        t.parse::<i64>().map_err(Error::other)?,
                        p.parse().map_err(Error::other)?,
                    ])
                };
                EdRequest::Resume {
                    selected,
                    digest: hash(original.as_bytes()).to_string(),
                }
            }
            "/history" | "/search" => {
                let (page, query) = if cmd == "/history" && !arg.is_empty() {
                    let (page, query) =
                        arg.trim().split_once(char::is_whitespace).unwrap_or((arg.trim(), ""));
                    (page.parse::<u32>().map_err(Error::other)?.saturating_sub(1), query)
                } else {
                    (0, arg.trim())
                };
                EdRequest::History { query: query.into(), page }
            }
            _ if cmd == "/btw" || parent.is_some() => {
                let fork = cmd == "/btw";
                let question = if fork { arg.trim() } else { prompt.trim() };
                if question.is_empty() || (fork && parent.is_some()) {
                    return Err(Error::other("Use /btw QUESTION in the main conversation"));
                }
                let thread = thread
                    .ok_or_else(|| Error::other("Ask or resume a main conversation first"))?;
                EdRequest::Side { prompt: question.into(), thread, fork }
            }
            _ => EdRequest::Start {
                client: Some(untitled_workspace::EdClient::current(self.terminal)),
                text: original.clone(),
                selections,
                prompt: prompt.into(),
                fresh,
                thread,
            },
        };
        let args = ed_args(&target, &path, id.to_string(), request);
        self.request(target.clone(), Op::Ed, args)?;
        self.focus_conversation(target.clone(), document.clone(), false);
        self.network.turn = Some(Stream {
            id,
            local_path,
            path,
            target,
            document,
            original,
            prompt: prompt.into(),
            reply: String::new(),
            sidebar: false,
            allow_project,
        });
        Ok(())
    }

    pub fn ask_from_sidebar(&mut self, prompt: &str) -> Result<()> {
        self.proposal_command(Builtin::Ask, prompt)?;
        if let Some(turn) = &mut self.network.turn {
            turn.sidebar = true;
        }
        Ok(())
    }

    fn focus_conversation(&mut self, target: WorkspaceId, document: String, fresh: bool) {
        let conversations = &mut self.network.conversations;
        let previous = conversations
            .iter()
            .position(|c| c.target == target && c.document == document)
            .and_then(|i| conversations.remove(i));
        if let Some(previous) = previous.filter(|_| !fresh) {
            conversations.push_front(previous);
        } else {
            conversations.push_front(Conversation {
                target,
                document,
                messages: vec![],
                thread: None,
                parent: None,
                fresh,
                waiting: None,
                project: None,
            });
        }
        // Older replies are still available from the owner's chat database.
        conversations.truncate(8);
    }

    fn conversation(&self) -> Option<&Conversation> {
        let ed = self.tabs.get(self.panes.active())?;
        self.network.conversations.iter().find(|c| {
            c.target == *self.workspace_id() && ed.persistent_document_id() == Some(&c.document)
        })
    }

    pub fn manuscript_messages(&self) -> impl Iterator<Item = (&str, &str)> {
        self.conversation().into_iter().flat_map(|c| {
            c.messages.iter().map(|(q, a)| (q.as_str(), a.as_str())).chain(
                self.network
                    .turn
                    .iter()
                    .filter(|t| t.document == c.document && t.target == c.target)
                    .map(|t| (t.prompt.as_str(), t.reply.as_str())),
            )
        })
    }

    pub fn new_manuscript_conversation(&mut self) -> Result<()> {
        if self.network.turn.is_some() {
            return Err(Error::other("Finish the current request first"));
        }
        let document = self
            .active()
            .persistent_document_id()
            .ok_or_else(|| Error::other("No manuscript"))?
            .to_owned();
        self.focus_conversation(self.workspace_id().clone(), document, true);
        Ok(())
    }

    pub fn manuscript_running(&self) -> bool {
        self.network.turn.as_ref().is_some_and(|turn| {
            self.workspace_id() == &turn.target
                && self
                    .tabs
                    .get(self.panes.active())
                    .and_then(Editor::persistent_document_id)
                    == Some(&turn.document)
        })
    }

    pub fn stop_manuscript(&mut self) -> Result<()> {
        let Some(turn) = self.network.turn.take() else { return Ok(()) };
        let id = turn.id.to_string();
        let queued = self.network.queue.iter().any(|c| {
            c.args.ed().is_some_and(|ed| {
                ed.turn == id
                    && matches!(ed.request, EdRequest::Start { .. } | EdRequest::Side { .. })
            })
        });
        self.network
            .queue
            .retain(|c| c.args.ed().is_none_or(|ed| ed.turn != id));
        self.network
            .unconfirmed
            .retain(|c| c.args.ed().is_none_or(|ed| ed.turn != id));
        if !queued {
            let args = ed_args(&turn.target, &turn.path, id, EdRequest::Stop);
            self.request_at(turn.target, Op::Ed, args, turn.local_path)?;
        }
        self.active().msg = "Ed stopped".into();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
