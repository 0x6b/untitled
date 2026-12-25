use blake3::hash;
use commits::Review;
use untitled_network::Response;
use untitled_sync::{History, HistoryAck};
use untitled_workspace::{ExplorerTree, ProjectText as OwnerCopy};

use super::*;

fn verified(call: &Call, reply: &Response) -> bool {
    matches!(reply, Response::Document(Some(doc)) if doc.receipt.as_deref() == Some(&call.args.recovery().receipt))
}

impl Session {
    pub(super) fn receive_projects(&mut self, peer: &str, rows: Vec<Listing>) -> bool {
        let changed = self.network.list(peer, rows);
        // The peer can reconnect before it restores this project.
        let projects = &self.network.projects;
        for pending in self
            .network
            .unconfirmed
            .extract_if(.., |c| c.peer == peer && projects.iter().any(|p| p.id == c.target))
        {
            self.network.queue.push_front(pending);
        }
        changed
    }

    pub(super) fn finish_call(&mut self, call: Call, result: Result<Response>) -> bool {
        if call.tool == Op::Preview {
            let source = match &result {
                Ok(Response::Preview(text)) => Some(text.text.as_str()),
                _ => None,
            };
            return self.finish_preview(&call, source);
        }
        if call.tool == Op::CommitStatus
            || (call.tool == Op::AnswerCommit && call.args.approved() && !call.local_assistant())
        {
            return self.finish_commit(&call, result);
        }
        if call.tool == Op::CancelSearch {
            return false;
        }
        if call.tool == Op::PasteImage {
            return self.finish_remote_image(
                call,
                result.and_then(|r| match r {
                    Response::ImageName(name) => Ok(name),
                    _ => Err(ErrorKind::InvalidData.into()),
                }),
            );
        }
        if call.tool == Op::Ed {
            return self.finish_manuscript(
                call,
                result.and_then(|r| match r {
                    Response::Ed(update) => Ok(update),
                    _ => Err(ErrorKind::InvalidData.into()),
                }),
            );
        }
        if call.tool == Op::Commit
            && let Some(reply) = call
                .source
                .as_ref()
                .and_then(|id| self.network.sidebar_reviews.remove(id))
        {
            return reply
                .send(result.and_then(|r| match r {
                    Response::Review(review) => OwnerReview::from_call(self, call, review),
                    _ => Err(ErrorKind::InvalidData.into()),
                }))
                .is_ok();
        }
        if call.tool == Op::Search {
            let Some(search) = self.pending_search(call.source.as_deref().unwrap()) else {
                return false;
            };
            search.receive_page(result.and_then(|r| match r {
                Response::Search(page) => Ok(page),
                _ => Err(ErrorKind::InvalidData.into()),
            }));
            return true;
        }
        self.finish_delivery(call, result)
    }

    pub(super) fn finish_delivery(&mut self, mut call: Call, result: Result<Response>) -> bool {
        if matches!(call.tool, Op::Save | Op::Create | Op::Move | Op::Verify)
            && result.as_ref().is_err_and(write_unconfirmed)
        {
            // Never submit the write twice, even if the owner formatted the text.
            if call.tool != Op::Verify {
                call.tool = Op::Verify;
                self.network.queue.push_front(call);
            } else {
                self.network.unconfirmed.push(call);
            }
            self.active().msg = "Operation unconfirmed; local edits kept".into();
            return true;
        }
        if matches!(call.tool, Op::Save | Op::Create | Op::Move | Op::Verify) {
            let recovery = call.args.recovery();
            self.operations.pending.retain(|p| recovery.receipt != p.args.receipt);
            if (result.is_err()
                || (call.tool == Op::Verify && result.as_ref().is_ok_and(|v| !verified(&call, v))))
                && let Some(id) = &call.source
                && let Some(binding) = self
                    .all_tabs_mut()
                    .find(|e| e.persistent_document_id() == Some(id))
                    .and_then(|e| e.context.remote.as_mut())
                && binding.workspace == call.target
                && binding.path == recovery.path
            {
                binding.needs_check = true;
            }
        }
        let approved = call.args.approved();
        let failed_save = call.tool == Op::Save
            && result.is_err()
            && matches!(call.args.recovery().write, WriteKind::Save { base: Some(_), .. });
        let background = call.background();
        let tool = call.tool.refresh_tool();
        let sync = matches!(tool, Op::Scratch | Op::Ime | Op::Projects | Op::EdSettings)
            .then(|| (call.peer.clone(), tool));
        let deferred = matches!(call.tool, Op::Save | Op::Move | Op::Verify)
            .then(|| {
                call.source.as_ref().and_then(|key| {
                    self.network
                        .save_after_write
                        .remove(key)
                        .map(|version| (key.clone(), version))
                })
            })
            .flatten();
        let result =
            result
                .and_then(|value| self.apply_delivery(call, value))
                .and_then(|changed| {
                    if let Some((key, version)) = deferred {
                        let id = self
                            .all_tabs()
                            .find(|e| {
                                e.persistent_document_id() == Some(&key)
                                    && version.ptr_eq(&Arc::downgrade(e.buffer.shared_text()))
                            })
                            .map(|e| e.buffer.document_id().clone());
                        if let Some(id) = id {
                            self.autosave_remote(&id)?;
                        }
                    }
                    Ok(changed)
                });
        if let Some((peer, tool)) = sync {
            self.network.activity.record(peer, tool, &result);
        }
        match result {
            Ok(changed) => changed,
            Err(_) if background => false,
            Err(err) if failed_save => {
                self.active().msg = format!("Workspace: {err} · :compare-owner to review");
                true
            }
            Err(err) if approved => {
                self.active().msg =
                    format!("Commit unconfirmed; check the owner repository: {err}");
                true
            }
            Err(err) => {
                self.active().msg = format!("Workspace: {err}");
                true
            }
        }
    }

    #[cfg(test)]
    pub(super) fn receive(&mut self, call: Call, value: Value) -> Result<bool> {
        let reply = match call.tool {
            Op::Read | Op::Reload | Op::Verify | Op::Save => Response::Document(from_value(value)?),
            Op::History => Response::History(from_value(value)?),
            Op::Projects => Response::Projects(from_value(value)?),
            _ => unreachable!(),
        };
        self.apply_delivery(call, reply)
    }

    fn apply_delivery(&mut self, mut call: Call, reply: Response) -> Result<bool> {
        if call.tool == Op::Verify {
            if !verified(&call, &reply) {
                if let Response::Document(Some(doc)) = reply {
                    return self.review_owner(&call, doc.text, doc.base);
                }
                return Err(Error::other(
                    "Operation unconfirmed; check owner files. Local edits kept",
                ));
            }
            call.tool = match call.args.recovery().write {
                WriteKind::Move { .. } => Op::Move,
                WriteKind::Create => Op::Create,
                WriteKind::Save { .. } => Op::Save,
                WriteKind::AnswerCommit => unreachable!(),
            };
        }
        if let Response::Document(doc) = reply {
            if call.tool == Op::Reload {
                return self.refresh_tab(call, doc);
            }
            let doc = doc.ok_or(ErrorKind::InvalidData)?;
            return match call.tool {
                Op::Save => self.confirm_save(call, doc),
                Op::Move => self.confirm_move(&call, &doc.base),
                Op::Read | Op::Create => self.open_received(call, doc),
                _ => Err(ErrorKind::InvalidData.into()),
            };
        }
        if let Response::History(ack) = reply {
            return self.acknowledge_history(call, ack);
        }
        match (call.tool, reply) {
            (Op::Compare | Op::ReloadFile, Response::Copy(OwnerCopy { text, base })) => {
                return self.review_owner(&call, text, base);
            }
            (Op::Notify, Response::Done) => return Ok(false),
            (Op::EdSettings, Response::EdSettings(None)) => return Ok(false),
            (Op::EdMerge, Response::EdMerged(digest, changed, conflicts)) => {
                self.network.ed_ack.insert(call.peer, digest);
                self.network.ed_changed |= changed;
                let notify = self.network.ed_conflicts != conflicts;
                self.network.ed_conflicts = conflicts;
                if notify && conflicts > 0 {
                    self.active().msg = format!("Ed: {conflicts} conflicts · /ed conflicts to review");
                }
                return Ok(changed || notify);
            }
            (Op::Complete, Response::Paths(rows)) => {
                let Args::Complete { prompt, backward } = call.args else { unreachable!() };
                if self.workspace_id() != &call.target {
                    return Ok(false);
                }
                let e = self.active();
                if e.mode() != Mode::Command
                    || e.persistent_document_id() != call.source.as_deref()
                    || e.cmd != prompt
                    || e.has_japanese_preedit()
                {
                    return Ok(false);
                }
                e.msg.clear();
                e.start_completion(&[], backward, Some(&rows));
                return Ok(true);
            }
            (Op::AnswerCommit, Response::Review(review)) => {
                self.active().msg = review.display;
                return Ok(true);
            }
            (Op::Move, Response::Moved(moved)) => {
                return self.confirm_move(&call, &moved.base);
            }
            (Op::Relist, Response::Tree(tree)) => return Ok(self.refresh_listing(call, tree)),
            (Op::Relist, Response::Paths(paths)) => {
                let tree = ExplorerTree { paths, metadata: Default::default() };
                return Ok(self.refresh_listing(call, tree));
            }
            (Op::Projects, Response::Projects(rows)) => {
                return Ok(self.receive_projects(&call.peer, rows));
            }
            (Op::ImeMerge, Response::ImeMerged(changed)) => {
                return Ok(changed);
            }
            (Op::Files, Response::Paths(paths)) => {
                self.check_selection(&call)?;
                self.remote_picker(call.target, paths);
            }
            (Op::Commit, Response::Review(review)) => {
                self.check_selection(&call)?;
                return self.show_commit(call, review);
            }
            _ => return Err(Error::other("Unknown response")),
        }
        Ok(true)
    }

    fn acknowledge_history(&mut self, call: Call, ack: HistoryAck) -> Result<bool> {
        let Args::History { path, base: previous } = call.args else { unreachable!() };
        let (base, heads) = match ack {
            HistoryAck::File(heads) => (None, heads),
            HistoryAck::Draft { base, heads } => (Some(base), heads),
        };
        if let (Some(id), Some(revision)) = (call.source, call.revision) {
            let binding = self
                .all_tabs_mut()
                .find(|e| e.persistent_document_id() == Some(&id))
                .and_then(|e| e.context.remote.as_mut());
            if let Some(b) = binding
                && b.workspace == call.target
                && b.base == previous
                && b.path == path
            {
                let draft = base.is_some();
                if let Some(base) = base {
                    b.base = base;
                }
                b.shared = heads;
                self.network.history_ack.insert(id, revision);
                return Ok(draft);
            }
        }
        Ok(false)
    }

    fn check_selection(&mut self, call: &Call) -> Result<()> {
        if self.active().persistent_document_id() != call.source.as_deref()
            || self.active().current_revision() != call.revision
            || !self.active().mode().is_editing()
        {
            return Err(Error::other("Selection changed; repeat the request"));
        }
        Ok(())
    }

    fn open_received(&mut self, call: Call, doc: Document) -> Result<bool> {
        self.check_selection(&call)?;
        let path = call.args.path().to_owned();
        let open = match &call.args {
            Args::Read { open, .. } => open,
            _ => &Open::Line(0),
        };
        let position = match open {
            Open::Line(line) if *line > 0 => Some(
                self.previous_search
                    .as_ref()
                    .ok_or_else(|| Error::other("Search closed"))?
                    .remote_position(&call.target, &path, *line, &doc.text)?,
            ),
            _ => None,
        };
        let binding = Binding {
            workspace: call.target.clone(),
            path,
            base: doc.base,
            shared: Vec::new(),
            needs_check: false,
        };
        let existing = self
            .all_tabs()
            .find(|e| {
                e.context
                    .remote
                    .as_ref()
                    .is_some_and(|r| r.workspace == binding.workspace && r.path == binding.path)
            })
            .and_then(|e| e.persistent_document_id())
            .map(str::to_owned);
        if let Some(id) = existing {
            self.switch_to_workspace(call.target);
            self.panes.select(
                self.tabs
                    .iter()
                    .position(|e| e.persistent_document_id() == Some(&id))
                    .ok_or_else(|| Error::other("Document moved"))?,
            );
            if self.active().buffer.dirty {
                return Err(Error::other("Local changes kept"));
            }
            self.active().install_remote(binding, doc.history, &doc.text)?;
        } else {
            let mut e = Editor::default();
            e.set_journal(self.sqlite_history.as_deref().map(Journal::new));
            e.install_remote(binding, doc.history, &doc.text)?;
            self.switch_to_workspace(call.target);
            self.add_recovered_tab(e);
        }
        if let Some(position) = position {
            self.active().jump_to_position(position);
        }
        match open {
            Open::Lines(first, last) => self.active().select_linked_lines(*first, *last)?,
            Open::Fragment(Some(fragment)) => self.active().jump_to_fragment(fragment)?,
            Open::Move { rename } => {
                let command = if *rename { Builtin::RenameFile } else { Builtin::MoveFile };
                self.prompt_file_command(command, call.args.path());
            }
            _ => (),
        }
        Ok(true)
    }

    fn show_commit(&mut self, call: Call, review: Review) -> Result<bool> {
        let Args::Commit { path, message } = call.args else { unreachable!() };
        let Review { display, state } = review;
        let document = call.source.ok_or_else(|| Error::other("Document closed"))?;
        let owner = self
            .network
            .peers
            .iter()
            .find(|(id, _)| id == &call.peer)
            .map_or(call.peer.as_str(), |(_, name)| name.as_str());
        let preview = format!("{owner} · {path}\n{display}");
        let action = state.map(|state| ProposalAction::Commit { message, state });
        self.show_review(&preview);
        self.network.proposal = action.map(|action| Proposal {
            document,
            revision: call.revision,
            target: call.target,
            path,
            action,
        });
        Ok(true)
    }

    fn confirm_save(&mut self, call: Call, doc: Document) -> Result<bool> {
        let id = call.source.ok_or_else(|| Error::other("Missing document identity"))?;
        let Some(e) = self.all_tabs_mut().find(|e| e.persistent_document_id() == Some(&id)) else {
            return Ok(false);
        };
        let Args::Pending { recovery, close } = call.args else { unreachable!() };
        let WriteKind::Save { base, draft, original, digest } = recovery.write else {
            unreachable!()
        };
        let unchanged = e.current_revision() == call.revision
            && hash(e.buffer.text().as_bytes()).to_hex().as_str() == digest;
        if base.is_none() && draft.is_none() && original.is_none() {
            if unchanged && e.context.remote.is_none() && e.path.as_os_str().is_empty() {
                self.retire_scratch(&id)?;
                self.active().msg = "Saved on owner".into();
            } else {
                self.active().msg = "Saved earlier copy; newer draft kept".into();
            }
            return Ok(true);
        }
        let mut binding = e
            .context
            .remote
            .clone()
            .ok_or_else(|| Error::other("Remote binding changed"))?;
        if binding.workspace == call.target
            && (draft.is_some_and(|d| d.path == binding.path)
                || original.as_ref() == Some(&binding.path))
        {
            binding.path = recovery.path;
            binding.shared.clear();
        } else if binding.workspace != call.target
            || base.as_ref() != Some(&binding.base)
            || recovery.path != binding.path
        {
            return Err(Error::other("Save target changed"));
        }
        binding.base = doc.base;
        binding.needs_check = false;
        if unchanged {
            e.install_remote(binding, doc.history, &doc.text)?;
            e.msg = "Saved on owner".into();
            if close {
                self.network.saved_tabs.push_back(id);
            }
        } else {
            e.context.remote = Some(binding);
            e.buffer.baseline = Some(Arc::new(doc.text));
            e.buffer.dirty = true;
            e.msg = "Saved earlier revision; newer edits pending".into();
        }
        Ok(true)
    }
}

impl Editor {
    pub(super) fn install_remote(
        &mut self,
        mut binding: Binding,
        history: History,
        text: &str,
    ) -> Result<()> {
        binding.shared = self.adopt_peer_history(history, text)?;
        binding.needs_check = false;
        self.context.remote = Some(binding);
        self.buffer.baseline = Some(self.buffer.snapshot());
        self.buffer.dirty = false;
        self.mark_disk_revision();
        self.buffer.normalize();
        Ok(())
    }
}
