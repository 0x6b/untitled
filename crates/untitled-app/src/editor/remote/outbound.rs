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
        } else {
            let checkpoint = |session: &mut Session, args: &mut Args, write, receipt: String| {
                let db = session
                    .sqlite_history
                    .as_deref()
                    .ok_or_else(|| Error::other("Session unavailable"))?;
                let recovery =
                    Recovery { project: project.clone(), path: args.path().into(), receipt, write };
                let input = if args.approved() {
                    args.clone()
                } else {
                    let close = matches!(args, Args::Save { close: true, .. });
                    replace(args, Args::Pending { recovery: recovery.clone(), close })
                };
                session.operations.pending.push(Intent {
                    target: target.clone(),
                    source: source.clone(),
                    revision,
                    args: recovery,
                });
                match session.prepare_sqlite_checkpoint(db) {
                    Ok(job) => Ok((input, job)),
                    Err(e) => {
                        session.operations.pending.pop();
                        Err(e)
                    }
                }
            };
            match &args {
                Args::Save { base, .. } => {
                    // Preparing history seals the undo group. Only accepted saves may do so.
                    let ed = self.request_editor(leaving)?;
                    let text = ed.buffer.snapshot();
                    let (original, draft, history) = match &ed.context.remote {
                        None => (None, None, None),
                        Some(b) if base.is_some() => {
                            (None, None, Some(ed.prepare_revision_snapshot(b.shared.clone())?))
                        }
                        Some(b) => {
                            let history = Some(ed.prepare_revision_snapshot(Vec::new())?);
                            if b.is_draft() && b.workspace == target {
                                let draft =
                                    DraftBase { path: b.path.clone(), base: b.base.clone() };
                                (None, Some(draft), history)
                            } else {
                                (Some(b.path.clone()), None, history)
                            }
                        }
                    };
                    let write = WriteKind::Save {
                        base: base.clone(),
                        original,
                        draft: draft.clone(),
                        digest: hash(text.as_bytes()).to_string(),
                    };
                    let receipt = Uuid::now_v7().to_string();
                    let (input, persist) = checkpoint(self, &mut args, write, receipt.clone())?;
                    Some(Prepare::Upload(Box::new(move || {
                        #[derive(Serialize)]
                        struct Save {
                            project: String,
                            #[serde(flatten)]
                            input: Args,
                            receipt: String,
                            text: Arc<String>,
                            #[serde(skip_serializing_if = "Option::is_none")]
                            draft: Option<DraftBase>,
                        }
                        let mut upload =
                            Upload::new(arguments(Save { project, input, receipt, text, draft })?);
                        if let Some(history) = history {
                            upload = upload.with_history(history()?)?;
                        }
                        persist()?;
                        Ok(upload)
                    })))
                }
                Args::Create { .. } | Args::Move { .. } => {
                    let write = if let Args::Move { base, destination, .. } = &args {
                        WriteKind::Move { base: base.clone(), destination: destination.clone() }
                    } else {
                        WriteKind::Create
                    };
                    let receipt = Uuid::now_v7().to_string();
                    let (input, persist) = checkpoint(self, &mut args, write, receipt.clone())?;
                    Some(Prepare::Payload(Box::new(move || {
                        let mut payload = arguments(ProjectInput { project: &project, input })?;
                        payload.insert("receipt".into(), receipt.into());
                        persist()?;
                        Ok(payload)
                    })))
                }
                Args::AnswerCommit { state, .. } if args.approved() => {
                    let receipt = digest(state);
                    let (input, persist) =
                        checkpoint(self, &mut args, WriteKind::AnswerCommit, receipt)?;
                    Some(Prepare::Payload(Box::new(move || {
                        let payload = arguments(ProjectInput { project: &project, input })?;
                        persist()?;
                        Ok(payload)
                    })))
                }
                _ => None,
            }
        };
        if leaving.is_none()
            && !args
                .ed()
                .is_some_and(|ed| matches!(ed.request, untitled_workspace::EdRequest::Read { .. }))
        {
            self.active().msg = format!("Waiting for owner: {}…", tool.name());
        }
        self.network.queue.push_front(Call { peer, tool, args, prepare, target, source, revision });
        Ok(())
    }
}
