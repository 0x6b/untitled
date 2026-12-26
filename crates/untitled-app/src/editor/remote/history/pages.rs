use std::future::ready;

use untitled_sync::{Pages, Upload};

use super::*;

pub(in crate::editor::remote) fn call(
    pages: Pages,
    network: &mut Network,
    call: &mut Call,
) -> Result<u64> {
    let tool = call.tool.method();
    match call.prepare.take() {
        Some(Prepare::Upload(job)) => {
            // Preparing an upload can commit a local checkpoint. Only the transfer
            // belongs to the current Tailscale session.
            let runtime = untitled_runtime::network()?;
            network.history_call(&call.peer, pages, tool, async move {
                runtime.spawn_blocking(job).await?
            })
        }
        None => {
            let upload = Upload::new(call.arguments()?);
            network.history_call(&call.peer, pages, tool, ready(Ok(upload)))
        }
        _ => Err(ErrorKind::InvalidInput.into()),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::future::ready;
    use std::{cell::Cell, collections::BTreeMap};

    #[cfg(test)]
    use tokio::runtime::Builder;
    use untitled_sync::{PAGE_BYTES, PageReply, ScratchReply, Snapshot};
    use untitled_workspace::{HistoryPage, PageOperation};

    use super::*;
    use crate::test_support::tempdir;

    #[test]
    fn interrupted_scratch_resumes_without_merging_a_prefix() -> Result<()> {
        let dir = tempdir()?;
        let mut sender = Session::restore(&dir.path().join("sender.sqlite"))?;
        let db = dir.path().join("receiver.sqlite");
        let mut receiver = Session::restore(&db)?;
        receiver.persist(&db)?;
        sender.add(None)?;
        for revision in 0..2100 {
            let editor = sender.active();
            editor.replace(0, editor.buffer.text().len(), &format!("revision {revision}"));
        }
        for i in 0..32 {
            sender.add(None)?;
            sender
                .active()
                .replace(0, 0, &format!("draft {i}\n{}", "春".repeat(8192)));
        }
        let texts = |session: &Session| {
            session
                .all_tabs()
                .map(|e| {
                    (e.persistent_document_id().unwrap().to_owned(), e.buffer.text().to_owned())
                })
                .collect::<BTreeMap<_, _>>()
        };
        let expected = sender.scratch_snapshot()?;
        let drafts = expected["drafts"].as_object().unwrap();
        assert_eq!(drafts.len(), 33);
        assert!(drafts.values().any(|h| h["nodes"].as_array().unwrap().len() == 2100));
        let before = receiver.scratch_snapshot()?;
        let server = sender.network.pages.clone();
        let client = Pages::default();
        let delta = sender.scratch_response(receiver.scratch_request()?()?)?()?;
        let json = server.snapshot_json("A", delta)?;
        let Snapshot::Paged(manifest) = serde_json::from_str::<Snapshot<ScratchReply>>(&json)?
        else {
            panic!("expected a paged delta");
        };
        let count = Cell::new(0);
        let get = |digest: String, offset| {
            let request = || HistoryPage {
                digest: digest.clone(),
                offset,
                request: PageOperation::Get,
            };
            assert!(server.serve_page("B", request()).is_err());
            let n = count.get();
            count.set(n + 1);
            if n == 3 {
                return Err(ErrorKind::TimedOut.into());
            }
            if n == 4 {
                assert_eq!(offset, 3 * PAGE_BYTES);
            }
            let PageReply::Get(page) = server.serve_page("A", request())? else { unreachable!() };
            Ok(page)
        };
        let runtime = Builder::new_current_thread().build()?;
        let pull = |receiver: &mut Session| -> Result<bool> {
            let reply = runtime.block_on(client.resolve(
                "owner",
                Snapshot::Paged(manifest.clone()),
                |digest, offset| ready(get(digest, offset)),
            ))?;
            let ScratchReply::Delta { drafts, .. } = reply else { panic!("expected drafts") };
            let (guard, work) = receiver.prepare_scratch_merge(drafts)?;
            receiver.apply_scratch(&guard, work()?)
        };
        assert_eq!(pull(&mut receiver).unwrap_err().kind(), ErrorKind::TimedOut);
        assert_eq!(receiver.scratch_snapshot()?, before);
        drop(receiver);
        let mut receiver = Session::restore(&db)?;
        assert_eq!(receiver.scratch_snapshot()?, before);
        assert!(pull(&mut receiver)?);
        receiver.persist(&db)?;
        drop(receiver);
        let receiver = Session::restore(&db)?;
        assert_eq!(texts(&receiver), texts(&sender));
        // Compare every revision UUID and parent edge, not just the visible heads.
        assert_eq!(receiver.scratch_snapshot()?, expected);
        Ok(())
    }
}
