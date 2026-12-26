#[cfg(test)]
use std::env::var;
#[cfg(test)]
use std::process::exit;

use blake3::hash;
use commits::approval_key;
use owner::ReadRequest;
use serde_json::to_vec;
use untitled_network::Reply;
use untitled_sync::Snapshot;
use untitled_workspace::Request;

use super::*;

fn receipt_key(peer: &str, project: &str, path: &str, base: &str) -> Result<String> {
    Ok(hash(&to_vec(&(peer, project, path, base))?).to_string())
}

fn run<T: Serialize>(reply: Reply, job: Result<impl FnOnce() -> Result<T> + Send + 'static>) {
    match job {
        Ok(job) => reply.run_json(job),
        Err(e) => reply.send(Err(e)),
    }
}

impl Session {
    fn reply_snapshot<T: Serialize>(
        &self,
        peer: String,
        reply: Reply,
        job: Result<impl FnOnce() -> Result<T> + Send + 'static>,
    ) {
        match job {
            Ok(job) => {
                let pages = self.network.pages.clone();
                reply.run(move || pages.snapshot_json(&peer, job()?).map(Output::Json));
            }
            Err(e) => reply.send(Err(e)),
        }
    }

    pub(super) fn handle_request(
        &mut self,
        network: &mut Network,
        peer: String,
        mut request: Request,
        reply: Reply,
    ) -> bool {
        if let Some(Snapshot::Paged(reference)) = request.history_mut() {
            let reference = reference.clone();
            let pages = self.network.pages.clone();
            let sender = peer.clone();
            match network.background_response(move || {
                pages
                    .restore_history(&sender, &reference)
                    .map(untitled_network::Response::Restored)
            }) {
                Ok(id) => {
                    self.network.uploads.insert(id, (peer, request, reply));
                }
                Err(e) => reply.send(Err(e)),
            }
            return false;
        }
        self.dispatch_request(network, peer, request, reply)
    }

    pub(super) fn dispatch_request(
        &mut self,
        network: &mut Network,
        peer: String,
        request: Request,
        reply: Reply,
    ) -> bool {
        match request {
            Request::HistoryPage(args) => {
                let pages = self.network.pages.clone();
                reply.run_json(move || pages.serve_page(&peer, args));
            }
            Request::Scratch(args) => self.reply_snapshot(peer, reply, self.scratch_response(args)),
            Request::EdSettings(args) => run(reply, self.ed_exchange().map(|(dir, exchange)| {
                move || {
                    let (settings, _, _) = exchange(&dir, None)?;
                    Ok((args.known != Some(settings_digest(&settings)?)).then_some(settings))
                }
            })),
            Request::Ime {} => run(
                reply,
                self.ime_exchange(None)
                    .map(|job| move || job().map(|(state, _)| state)),
            ),
            Request::Read(args) if args.preview == Some(true) => {
                run(reply, self.prepare_preview(args));
            }
            Request::Read(args) => return self.start_read(network, peer, args, reply),
            Request::Save(args) => self.start_owner_save(network, peer, args, reply),
            Request::Versions(_) | Request::Revision(_) => {
                run(reply, self.prepare_versions(request));
            }
            Request::Image(_) | Request::PasteImage(_) => run(reply, self.prepare_image(request)),
            Request::Search(args) if args.cancel == Some(true) => {
                if self
                    .network
                    .searches
                    .get(&peer)
                    .is_some_and(|(id, _)| args.picker.as_ref() == Some(id))
                {
                    self.network.searches.remove(&peer);
                }
                reply.send(Output::json(()));
            }
            Request::Files(_) | Request::Search(_) => {
                let job = self.prepare_peer_listing(&peer, request);
                let changed = job.is_ok();
                match job {
                    Ok(job) => reply.run_json(job),
                    Err(e) => reply.send(Err(e)),
                }
                return changed;
            }
            Request::LocalHistory(_) | Request::LocalSave(_) | Request::Turn(..) => {
                reply.send(Err(ErrorKind::PermissionDenied.into()));
            }
            Request::CommitStatus(args) => {
                reply.send(self.commit_status(&peer, &args).and_then(Output::json));
            }
            Request::Ed(_) | Request::Review(_) | Request::Commit(_) => {
                self.start_assistant(network, peer, request, reply);
            }
            Request::Projects {} => {
                let projects = self.owner_projects();
                reply.run_json(move || Ok(projects));
            }
            Request::Create(_) | Request::Move(_) => {
                let result = self.owner_file_operation(&peer, &request);
                let changed = result.is_ok();
                reply.send(result.and_then(Output::json));
                return changed;
            }
            Request::History(args) => {
                let draft = args.draft_text.is_some();
                let result = self.owner_history(args);
                let changed = draft && result.is_ok();
                self.reply_snapshot(peer, reply, Ok(move || result));
                return changed;
            }
        }
        false
    }

    fn start_assistant(
        &mut self,
        network: &mut Network,
        peer: String,
        request: Request,
        reply: Reply,
    ) {
        use untitled_workspace::EdRequest;
        let target = match &request {
            Request::Ed(args) => self.manuscript_target(
                &args.file,
                !matches!(
                    args.request,
                    EdRequest::Read { .. } | EdRequest::Stop | EdRequest::Decide { .. }
                ),
            ),
            Request::Review(args) => self.review_target(&args.commit.file),
            Request::Commit(args) => self.review_target(&args.commit.file),
            _ => unreachable!(),
        };
        let handler = match target.and_then(|(root, path)| self.workspace_assistant(root, path)) {
            Ok(handler) => handler,
            Err(e) => return reply.send(Err(e)),
        };
        let key = match &request {
            Request::Commit(args) if args.accepted() => Some(approval_key(&peer, args)),
            _ => None,
        };
        if matches!(request, Request::Ed(_)) {
            return reply.run_json(move || handler(&peer, request)?.ed());
        }
        let work = move || handler(&peer, request)?.repository();
        if let Some(key) = key {
            match network.background_response(move || work().map(Response::Repository)) {
                Ok(id) => {
                    self.network.commits.insert(id, (key, reply));
                }
                Err(e) => reply.send(Err(e)),
            }
        } else {
            reply.run(move || work().map(Output::Repository));
        }
    }

    fn start_read(
        &mut self,
        network: &mut Network,
        peer: String,
        arguments: ReadRequest,
        reply: Reply,
    ) -> bool {
        if arguments.known.is_none()
            && let Some(save) = self
                .network
                .saves
                .values_mut()
                .find(|s| s.matches(&peer, &arguments.project, &arguments.path))
        {
            save.defer_read(arguments, reply);
            return false;
        }
        if let Some(check) = self.prepare_disk_check(&arguments) {
            match network.background_response(move || check().map(Response::DiskChanged)) {
                Ok(id) => {
                    self.network.checks.insert(id, (peer, arguments, reply));
                }
                Err(e) => reply.send(Err(e)),
            }
            return false;
        }
        self.dispatch_read(arguments, &peer, reply);
        true
    }

    pub(in crate::editor) fn discard_receipt(&mut self, recorded: Option<(String, String)>) {
        if let Some(recorded) = recorded {
            self.operations.receipts.retain(|entry| *entry != recorded);
        }
    }

    pub(super) fn dispatch_read(&mut self, args: ReadRequest, peer: &str, reply: Reply) {
        let text_only = args.text_only == Some(true);
        let job = self.prepare_owner_read(args, Some(peer));
        if text_only {
            run(reply, job);
        } else {
            self.reply_snapshot(peer.to_owned(), reply, job);
        }
    }

    // Only the saving peer may confirm a write, and only while the owner still
    // has the resulting version.
    pub(in crate::editor) fn read_receipt(
        &self,
        peer: &str,
        project: &str,
        path: &str,
        base: &str,
    ) -> Result<Option<String>> {
        let key = receipt_key(peer, project, path, base)?;
        Ok(self
            .operations
            .receipts
            .iter()
            .find(|(k, _)| k == &key)
            .map(|(_, id)| id.clone()))
    }

    pub(in crate::editor) fn record_receipt(
        &mut self,
        peer: &str,
        name: &str,
        project: &str,
        path: &str,
        receipt: Option<&str>,
        base: &str,
    ) -> Result<Option<(String, String)>> {
        debug_assert!(matches!(name, "save" | "create" | "move"));
        #[cfg(test)]
        if var("UNTITLED_TEST_STOP_BEFORE_RECEIPT").as_deref() == Ok(name) {
            exit(81);
        }
        let key = receipt_key(peer, project, path, base)?;
        let receipts = &mut self.operations.receipts;
        receipts.retain(|(k, _)| *k != key);
        let recorded = receipt.filter(|s| s.len() <= 64).map(|id| (key, id.to_owned()));
        if let Some(entry) = &recorded {
            receipts.push_front(entry.clone());
            receipts.truncate(1024);
        }
        Ok(recorded)
    }
}
