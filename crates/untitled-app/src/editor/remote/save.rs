//! Keep the unpersisted file and typed revision
//! state on a private channel, never on the wire or in a serialized checkpoint.
use std::sync::mpsc::{Receiver, channel};

use owner::ReadRequest;
use untitled_network::{Reply, Response};
use untitled_workspace::Save;

use super::*;
use crate::editor::owner::save::{Guard, Staged};

struct Receipt {
    project: String,
    path: String,
    receipt: Option<String>,
}

pub(super) struct Pending {
    peer: String,
    args: Receipt,
    reply: Reply,
    read: Option<(ReadRequest, Reply)>,
    stage: Stage,
}

enum Stage {
    Staging(Guard, Receiver<Staged>),
    Publishing(Option<(String, String)>),
}

impl Session {
    pub(super) fn start_owner_save(
        &mut self,
        network: &mut Network,
        peer: String,
        mut args: Save,
        reply: Reply,
    ) {
        if reply.is_closed() {
            return;
        }
        let receipt = Receipt {
            project: args.file.project.project.clone(),
            path: args.file.path.clone(),
            receipt: args.receipt.take(),
        };
        if self.network.saves.values().any(|s| s.matches(&peer, &receipt.project, &receipt.path)) {
            return reply.send(Err(Error::other("Save already in progress")));
        }
        let result = self.prepare_owner_save(args).and_then(|(guard, work)| {
            let (send, receive) = channel();
            let id = network.background_response(move || {
                send.send(work()?).map_err(|_| ErrorKind::ConnectionAborted)?;
                Ok(Response::Staged)
            })?;
            Ok((id, guard, receive))
        });
        match result {
            Ok((id, guard, receive)) => {
                self.network.saves.insert(
                    id,
                    Pending {
                        peer,
                        args: receipt,
                        reply,
                        read: None,
                        stage: Stage::Staging(guard, receive),
                    },
                );
            }
            Err(err) => reply.send(Err(err)),
        }
    }
}

impl Pending {
    pub(super) fn matches(&self, peer: &str, project: &str, path: &str) -> bool {
        self.peer == peer && self.args.project == project && self.args.path == path
    }

    // A timeout can race the checkpoint. Don't answer verification from an
    // intermediate version, before its receipt can be published.
    pub(super) fn defer_read(&mut self, args: ReadRequest, reply: Reply) {
        if let Some((_, old)) = self.read.replace((args, reply)) {
            old.send(Err(Error::other("Verification superseded")));
        }
    }

    pub(super) fn finish(
        mut self,
        session: &mut Session,
        network: &mut Network,
        result: Result<Response>,
    ) -> bool {
        let mut changed = false;
        let result = match self.stage {
            Stage::Staging(guard, receive) => {
                let mut recorded = None;
                let submitted = result.and_then(|response| {
                    let Response::Staged = response else {
                        return Err(ErrorKind::InvalidData.into());
                    };
                    if self.reply.is_closed() {
                        return Err(ErrorKind::ConnectionAborted.into());
                    }
                    let staged = receive.try_recv().map_err(Error::other)?;
                    let response = guard.commit(session, staged)?;
                    changed = true;
                    recorded = session.record_receipt(
                        &self.peer,
                        "save",
                        &self.args.project,
                        &self.args.path,
                        self.args.receipt.as_deref(),
                        &response.base,
                    )?;
                    let checkpoint = session
                        .prepare_sqlite_checkpoint(session.sqlite_history.as_deref().unwrap())?;
                    let pages = session.network.pages.clone();
                    let peer = self.peer.clone();
                    network.background_response(move || {
                        checkpoint()?;
                        // A failed transfer cannot undo an already durable receipt.
                        Ok(Response::Published(
                            pages.snapshot(&peer, response).and_then(Output::json),
                        ))
                    })
                });
                match submitted {
                    Ok(id) => {
                        self.stage = Stage::Publishing(recorded);
                        session.network.saves.insert(id, self);
                        return true;
                    }
                    Err(e) => {
                        session.discard_receipt(recorded);
                        Err(e)
                    }
                }
            }
            Stage::Publishing(recorded) => match result {
                Ok(Response::Published(output)) => output,
                other => {
                    session.discard_receipt(recorded);
                    other.and_then(|_| Err(ErrorKind::InvalidData.into()))
                }
            },
        };
        self.reply.send(result);
        if let Some((args, reply)) = self.read
            && !reply.is_closed()
        {
            session.dispatch_read(args, &self.peer, reply);
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::future::ready;
    use std::{fs, thread::sleep};

    #[cfg(test)]
    use untitled_sync::Upload;

    use super::*;
    use crate::test_support::temp_project;

    #[test]
    fn failed_reply_after_checkpoint_keeps_the_save_verifiable() -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        let db = root.join("session.sqlite");
        let mut s = Session::open_locked(&db, vec![root.into()], |_| {})?;
        let project = owner::project_id(root);
        let (mut client, mut owner) = Network::pair();
        let args = json!({"project":project, "path":"a.md", "base":null,
            "text":"saved\n", "receipt":"attempt"});
        let upload = Upload::new(arguments(args)?);
        client.history_call("B", Default::default(), "save", ready(Ok(upload)))?;
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < Duration::from_secs(5));
            match owner.poll() {
                Some(Event::Request { peer, request, reply }) => {
                    s.handle_request(&mut owner, peer, *request, reply);
                }
                Some(Event::Response { id, result: Ok(Response::Published(Ok(_))) }) => {
                    let failed = Response::Published(Err(Error::other("could not spool reply")));
                    s.handle_response(&mut owner, id, Ok(failed));
                    break;
                }
                Some(Event::Response { id, result }) => {
                    s.handle_response(&mut owner, id, result);
                }
                _ => sleep(Duration::from_millis(1)),
            }
        }
        let read = json!({"project":project, "path":"a.md"});
        assert_eq!(s.serve_project_for(Some("A"), "read", &read)?["receipt"], "attempt");
        assert_eq!(fs::read(root.join("a.md"))?, b"saved\n");
        Ok(())
    }

    #[test]
    fn failed_checkpoint_only_removes_its_own_receipt() -> Result<()> {
        let mut s = Session::default();
        let failed = s.record_receipt("A", "save", "p", "a.md", Some("same"), "v")?;
        s.record_receipt("B", "save", "p", "a.md", Some("same"), "v")?;
        s.record_receipt("A", "save", "p", "b.md", Some("same"), "v")?;
        s.discard_receipt(failed);
        assert_eq!(s.read_receipt("A", "p", "a.md", "v")?, None);
        assert_eq!(s.read_receipt("B", "p", "a.md", "v")?.as_deref(), Some("same"));
        assert_eq!(s.read_receipt("A", "p", "b.md", "v")?.as_deref(), Some("same"));
        Ok(())
    }

    #[test]
    fn save_timeout_verifies_receipt_without_replaying_write() -> Result<()> {
        let mut s = Session::default();
        s.new_scratch();
        let recovery = from_value(json!({"kind":"save", "project":"p", "path":"a.md",
            "receipt":"attempt", "digest":"hash", "original":"old.md"}))?;
        let mut save =
            Call::background_for("peer", Op::Save, Args::Pending { recovery, close: true });
        save.target = Remote { peer: "peer".into(), project: "p".into(), name: "book".into() };
        s.finish_call(save, Err(ErrorKind::TimedOut.into()));
        let verify = s.network.queue.pop_front().unwrap();
        assert_eq!(verify.tool, Op::Verify);
        s.finish_call(verify, Err(ErrorKind::ConnectionReset.into()));
        assert!(s.network.queue.is_empty());
        s.receive(Call::background_for("peer", Op::Projects, Args::Empty {}), json!([]))?;
        assert_eq!(s.network.unconfirmed.len(), 1);
        let projects = Call::background_for("peer", Op::Projects, Args::Empty {});
        s.receive(projects, json!([{"name":"book","id":"p","recent":false}]))?;
        let retry = s.network.queue.pop_front().unwrap();
        assert_eq!(retry.tool, Op::Verify);
        assert_eq!(retry.args.recovery().receipt, "attempt");
        assert_eq!(retry.wire()?, json!({"project":"p", "path":"a.md"}));
        assert!(s.receive(retry, json!({"receipt":"other"})).is_err());
        assert!(s.network.queue.is_empty());
        Ok(())
    }

    #[test]
    #[ignore = "manual owner poll + keystroke latency measurement"]
    fn large_save_input_latency() -> Result<()> {
        for kib in [512, 1536] {
            let dir = temp_project()?;
            let root = dir.path();
            let db = root.join("session.sqlite");
            let mut s = Session::open_locked(&db, vec![root.into()], |_| {})?;
            s.persist(&db)?;
            s.new_scratch();
            s.active().set_mode(Mode::Insert);
            let (mut client, mut owner) = Network::pair();
            s.network.enabled = Some(true);
            s.network.refresh = Some(Instant::now());
            let text = ("x".repeat(126) + "\n\n").repeat(kib * 8);
            let mut args = json!({"project":owner::project_id(root), "path":"sync.md", "base":null, "text":text});
            let start = Instant::now();
            s.serve_project("save", &args)?;
            let sync = start.elapsed();
            args["path"] = json!("async.md");
            // Include the ordinary edit case with a full incoming history,
            // as well as exporting a previously unnamed draft.
            if kib == 1536 {
                let mut before = text.clone();
                before.replace_range(..1, "y");
                fs::write(root.join("async.md"), before)?;
                let mut original = s.serve_project("read", &args)?;
                let mut peer = Editor::default();
                peer.set_journal(Some(Journal::new(&db)));
                peer.merge_revisions(original["history"].take())?;
                peer.apply_format(&text);
                args["history"] = peer.revision_snapshot()?;
                args["base"] = original["base"].take();
            }
            let Value::Object(mut args) = args else { unreachable!() };
            let history = args.remove("history");
            let mut upload = Upload::new(args);
            if let Some(history) = history {
                upload = upload.with_history(history)?;
            }
            let id = client.history_call("B", Default::default(), "save", ready(Ok(upload)))?;
            let mut samples = vec![];
            let start = Instant::now();
            loop {
                let key = Instant::now();
                s.poll_network(&mut owner);
                s.active().key(K::Char('x'));
                samples.push(key.elapsed());
                if let Some(Event::Response { id: response, result }) = client.poll()
                    && id == response
                {
                    result?;
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(60));
                sleep(Duration::from_millis(5));
            }
            samples.sort();
            eprintln!(
                "{kib} KiB sync={sync:?} pair={:?} keys={} p95={:?} max={:?}",
                start.elapsed(),
                samples.len(),
                samples[samples.len() * 95 / 100],
                samples.last().unwrap()
            );
            assert_eq!(s.active().buffer.text().len(), samples.len());
            assert_eq!(fs::read(root.join("async.md"))?, fs::read(root.join("sync.md"))?);
        }
        Ok(())
    }
}
