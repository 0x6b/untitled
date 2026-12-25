//! Owner jobs and outbound calls share one network request ID space. Only the
//! editor thread can apply the result of a worker to a live document.
use std::sync::mpsc::channel;

use untitled_network::Response;
use untitled_sync::{Drafts, ScratchReply, Snapshot, Upload};

use super::*;

impl Session {
    pub(super) fn handle_response(
        &mut self,
        network: &mut Network,
        id: u64,
        result: Result<Response>,
    ) -> bool {
        if let Some((peer, mut request, reply)) = self.network.uploads.remove(&id) {
            if self.network.enabled != Some(true) || reply.is_closed() {
                return false;
            }
            match result {
                Ok(Response::Restored(history)) => {
                    *request.history_mut().expect("pending history upload") =
                        Snapshot::Inline(history);
                    return self.dispatch_request(network, peer, request, reply);
                }
                Ok(_) => reply.send(Err(ErrorKind::InvalidData.into())),
                Err(e) => reply.send(Err(e)),
            }
            return false;
        }
        if let Some(save) = self.network.saves.remove(&id) {
            return save.finish(self, network, result);
        }
        if let Some((guard, receiver)) = self.network.scratch_jobs.remove(&id) {
            let Some(call) = self.network.pending.remove(&id) else { return false };
            let applied = result.and_then(|reply| {
                let Response::ScratchMerged(digest) = reply else {
                    return Err(ErrorKind::InvalidData.into());
                };
                let plan = receiver.try_recv().map_err(Error::other)?;
                let changed = self.apply_scratch(&guard, plan)?;
                self.network.scratch_ack.insert(call.peer.clone(), digest);
                Ok(changed)
            });
            self.network.activity.record(call.peer, Op::Scratch, &applied);
            return applied.unwrap_or(false);
        }
        if let Some(call) = self.network.pending.remove(&id) {
            return match result {
                Ok(Response::Scratch(reply)) => self.receive_scratch(network, call, reply),
                Ok(Response::EdSettings(Some(settings))) => {
                    let started = self.ed_exchange().and_then(|(dir, exchange)| {
                        if self.all_tabs().any(|ed| (ed.buffer.is_dirty() || ed.has_japanese_preedit())
                            && ed.path.strip_prefix(&dir).ok().is_some_and(|p| settings.contains_key(&p.to_string_lossy().replace('\\', "/")))) {
                            return Err(ErrorKind::WouldBlock.into());
                        }
                        network.background_response(move || {
                            let digest = settings_digest(&settings)?;
                            let (_, changed, conflicts) = exchange(&dir, Some(settings))?;
                            Ok(Response::EdMerged(digest, changed, conflicts))
                        })
                    });
                    self.track_merge(call, Op::EdMerge, started)
                }
                Ok(Response::Ime(snapshot)) => {
                    let started = self.ime_exchange(Some(snapshot)).and_then(|job| {
                        network.background_response(move || {
                            job().map(|(_, changed)| Response::ImeMerged(changed))
                        })
                    });
                    self.track_merge(call, Op::ImeMerge, started)
                }
                result => self.finish_call(call, result),
            };
        }
        let repository = |response| match response {
            Response::Repository(reply) => Ok(reply),
            _ => Err(ErrorKind::InvalidData.into()),
        };
        if let Some((key, reply)) = self.network.commits.remove(&id) {
            self.finish_owner_commit(network, key, reply, result.and_then(repository));
        } else if let Some(reply) = self.network.commit_checkpoints.remove(&id) {
            reply.send(result.and_then(repository).map(Output::Repository));
        } else if let Some((peer, args, reply)) = self.network.checks.remove(&id) {
            // Revalidate the path and current buffer only if the immutable
            // snapshot differed from the peer's base.
            match result {
                Ok(Response::DiskChanged(true)) if !reply.is_closed() => {
                    self.dispatch_read(args, &peer, reply);
                    return true;
                }
                Ok(Response::DiskChanged(_)) => reply.send(Output::json(())),
                Ok(_) => reply.send(Err(ErrorKind::InvalidData.into())),
                Err(e) => reply.send(Err(e)),
            }
        }
        false
    }

    fn receive_scratch(
        &mut self,
        network: &mut Network,
        call: Call,
        result: Option<ScratchReply>,
    ) -> bool {
        // Only full sync responses need a merge. A digest hit or a request for
        // inventory completes immediately, without starting a blocking worker.
        let started = match result {
            None => {
                self.network.activity.record(call.peer, Op::Scratch, &Ok(false));
                return false;
            }
            Some(ScratchReply::Changed { .. }) => {
                let inventory = (|| {
                    let mut pull = Call::background_for(&call.peer, Op::Scratch, Args::Empty {});
                    let prepare = self.scratch_request()?;
                    pull.prepare = Some(Prepare::Upload(Box::new(move || {
                        Ok(Upload::new(arguments(prepare()?)?))
                    })));
                    self.network.queue.push_back(pull);
                    Ok(())
                })();
                return match inventory {
                    Ok(()) => false,
                    Err(e) => self.finish_call(call, Err(e)),
                };
            }
            Some(ScratchReply::Delta { digest, drafts }) => {
                self.start_scratch_merge(network, digest, drafts)
            }
        };
        self.track_merge(call, Op::Scratch, started)
    }

    fn track_merge(&mut self, call: Call, tool: Op, started: Result<u64>) -> bool {
        match started {
            Ok(id) => {
                self.network.pending.insert(id, Call { tool, ..call });
                false
            }
            Err(e) => self.finish_call(call, Err(e)),
        }
    }

    fn start_scratch_merge(
        &mut self,
        network: &mut Network,
        digest: String,
        drafts: Drafts,
    ) -> Result<u64> {
        let (guard, job) = self.prepare_scratch_merge(drafts)?;
        let (send, receive) = channel();
        let id = network.background_response(move || {
            send.send(job()?).map_err(|_| ErrorKind::ConnectionAborted)?;
            Ok(Response::ScratchMerged(digest))
        })?;
        self.network.scratch_jobs.insert(id, (guard, receive));
        Ok(id)
    }
}
