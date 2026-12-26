use std::{fs::read_to_string, mem::replace};

use blake3::hash;
use commits::digest;
use untitled_sync::Upload;
use untitled_workspace::{local_assistant, local_ed};
use uuid::Uuid;

use super::*;

impl Session {
    pub(super) fn dispatch_calls(&mut self, network: &mut Network) -> bool {
        let mut changed = false;
        while let Some(mut call) = self.network.next_call(network.available_slots()) {
            if call.tool == Op::Search
                && self.pending_search(call.source.as_deref().unwrap()).is_none()
            {
                continue;
            }
            match call.dispatch(&self.network.pages, network) {
                Ok(id) => {
                    self.network.pending.insert(id, call);
                }
                Err(e) => changed |= self.finish_call(call, Err(e)),
            }
        }
        changed
    }

    pub(super) fn request(&mut self, target: WorkspaceId, tool: Op, args: Args) -> Result<()> {
        let path = self.active().path.clone();
        self.request_at(target, tool, args, path)
    }

    pub(super) fn request_at(
        &mut self,
        target: WorkspaceId,
        tool: Op,
        args: Args,
        path: PathBuf,
    ) -> Result<()> {
        self.request_for(target, tool, args, path, None)
    }

    fn request_editor(&mut self, leaving: Option<&DocumentId>) -> Result<&Editor> {
        match leaving {
            Some(id) => self
                .all_tabs()
                .find(|e| e.buffer.document_id() == id)
                .ok_or_else(|| Error::other("Document closed")),
            None => Ok(self.active()),
        }
    }

    pub(super) fn request_for(
        &mut self,
        target: WorkspaceId,
        tool: Op,
        mut args: Args,
        path: PathBuf,
        leaving: Option<&DocumentId>,
    ) -> Result<()> {
        let (peer, project) = match &target {
            Remote { peer, project, .. } => {
                if !self.network.projects.iter().any(|p| p.id == target) {
                    return Err(Error::other("Project offline; edits kept locally"));
                }
                (peer.clone(), project.clone())
            }
            _ if matches!(tool, Op::Ed | Op::Commit | Op::AnswerCommit) => {
                ("local".into(), "local".into())
            }
            _ => return Err(Error::other("Choose a remote project")),
        };
        // Ed continuations belong to the originating turn, even with no active tab.
        let (source, revision) = if let Args::Ed(ed) = &mut args {
            ed.file.project.project.clone_from(&project);
            (None, None)
        } else {
            let ed = self.request_editor(leaving)?;
            (ed.persistent_document_id().map(str::to_owned), ed.current_revision())
        };
        if self
            .network
            .pending
            .values()
            .chain(&self.network.queue)
            .chain(&self.network.unconfirmed)
            .any(|c| {
                c.source == source
                    && ((c.tool == tool && tool != Op::Ed)
                        || (matches!(tool, Op::Save | Op::Move)
                            && matches!(c.tool, Op::Save | Op::Verify | Op::Move)))
            })
        {
            return Err(Error::other("Request already in progress"));
        }
        if let Args::Read { path, heads, .. } = &mut args
            && let Some(binding) = self
                .all_tabs()
                .filter_map(|e| e.context.remote.as_ref())
                .find(|b| b.workspace == target && *path == b.path)
        {
            *heads = Some(binding.read_heads());
        }
        let prepare = if !matches!(target, Remote { .. }) {
            let root = match &target {
                WorkspaceId::Project(root) => root.clone(),
                _ if tool != Op::Ed => path.parent().unwrap_or(Path::new("")).to_owned(),
                _ => PathBuf::new(),
            };
            let handler = self.workspace_assistant(root, path.clone())?;
            if let Args::Ed(ed) = &args {
                let payload = arguments(ed)?;
                Some(Prepare::Local(Box::new(move || {
                    local_ed(payload, |input| handler("local", input)?.ed()).map(Response::Ed)
                })))
            } else {
                let saved = self.active().buffer.snapshot();
                let payload = arguments(ProjectInput { project: &project, input: &args })?;
                Some(Prepare::Local(Box::new(move || {
                    if read_to_string(&path)? != *saved {
                        return Err(Error::other("File changed on disk; review again"));
                    }
                    local_assistant(tool.name(), payload, |input| {
                        handler("local", input)?.repository()
                    })
                    .map(Response::Review)
                })))
            }
        } else if matches!(tool, Op::Save | Op::Create | Op::Move) || args.approved() {
            // Preparing history seals the undo group. Only accepted saves may do so.
            let mut draft = None;
            let mut original = None;
            let mut text = None;
            let mut history = None;
            if let Args::Save { base, .. } = &args {
                let ed = self.request_editor(leaving)?;
                text = Some(ed.buffer.snapshot());
                if let Some(binding) = &ed.context.remote {
                    let known = if base.is_some() {
                        binding.shared.clone()
                    } else {
                        if binding.is_draft() && binding.workspace == target {
                            draft = Some(DraftBase {
                                path: binding.path.clone(),
                                base: binding.base.clone(),
                            });
                        } else {
                            original = Some(binding.path.clone());
                        }
                        Vec::new()
                    };
                    history = Some(ed.prepare_revision_snapshot(known)?);
                }
            }
            let db = self
                .sqlite_history
                .as_deref()
                .ok_or_else(|| Error::other("Session unavailable"))?;
            let write = match &args {
                Args::AnswerCommit { .. } => WriteKind::AnswerCommit,
                Args::Create { .. } => WriteKind::Create,
                Args::Move { base, destination, .. } => WriteKind::Move {
                    base: base.clone(),
                    destination: destination.clone(),
                },
                Args::Save { base, .. } => WriteKind::Save {
                    base: base.clone(),
                    original,
                    draft: draft.clone(),
                    digest: hash(text.as_ref().unwrap().as_bytes()).to_string(),
                },
                _ => unreachable!(),
            };
            let receipt = if let Args::AnswerCommit { state, .. } = &args {
                digest(state)
            } else {
                Uuid::now_v7().to_string()
            };
            let recovery = Recovery {
                project: project.clone(),
                path: args.path().into(),
                receipt: receipt.clone(),
                write,
            };
            self.operations.pending.push(Intent {
                target: target.clone(),
                source: source.clone(),
                revision,
                args: recovery.clone(),
            });
            let checkpoint = match self.prepare_sqlite_checkpoint(db) {
                Ok(job) => job,
                Err(e) => {
                    self.operations.pending.pop();
                    return Err(e);
                }
            };
            let input = if tool == Op::AnswerCommit {
                args.clone()
            } else {
                let close = matches!(args, Args::Save { close: true, .. });
                replace(&mut args, Args::Pending { recovery, close })
            };
            let payload = move || {
                #[derive(Serialize)]
                struct Write {
                    project: String,
                    #[serde(flatten)]
                    input: Args,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    receipt: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    text: Option<Arc<String>>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    draft: Option<DraftBase>,
                }
                arguments(Write {
                    project,
                    input,
                    receipt: (tool != Op::AnswerCommit).then_some(receipt),
                    text,
                    draft,
                })
            };
            if tool == Op::Save {
                Some(Prepare::Upload(Box::new(move || {
                    let mut upload = Upload::new(payload()?);
                    if let Some(history) = history {
                        upload = upload.with_history(history()?)?;
                    }
                    checkpoint()?;
                    Ok(upload)
                })))
            } else {
                Some(Prepare::Payload(Box::new(move || {
                    let args = payload()?;
                    checkpoint()?;
                    Ok(args)
                })))
            }
        } else {
            None
        };
        if leaving.is_none()
            && !args
                .ed()
                .is_some_and(|ed| matches!(ed.request, untitled_workspace::EdRequest::Read { .. }))
        {
            self.active().msg = format!("Waiting for owner: {}…", tool.name());
        }
        self.network.queue.push_front(Call {
            peer,
            tool,
            args,
            prepare,
            target,
            source,
            revision,
        });
        Ok(())
    }
}
