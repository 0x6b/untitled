use blake3::hash;
use serde_json::to_vec;
use untitled_network::Reply;
pub(super) use untitled_workspace::CommitReview as Review;
use untitled_workspace::{
    CommitDecision, CommitReceipt as Status, CommitStatus, File, RepositoryReply,
};

use super::*;

// A restored intent may ask about a decision, but must never contain the
// single-use credential that could authorize the decision itself.
pub(super) fn digest(state: &str) -> String {
    hash(state.as_bytes()).to_string()
}

fn key(peer: &str, file: &File, receipt: &str) -> String {
    hash(&to_vec(&(peer, &file.project.project, &file.path, receipt)).unwrap()).to_string()
}

pub(super) fn approval_key(peer: &str, args: &CommitDecision) -> String {
    key(peer, &args.commit.file, &digest(&args.token))
}

impl Session {
    pub(super) fn commit_status(&self, peer: &str, args: &CommitStatus) -> Result<Status> {
        self.manuscript_target(&args.file, false)?;
        let key = key(peer, &args.file, &args.receipt);
        Ok(Status {
            confirmed: self.operations.committed.contains(&key),
            pending: self.network.commits.values().any(|(k, _)| k == &key),
        })
    }

    pub(super) fn finish_owner_commit(
        &mut self,
        network: &mut Network,
        key: String,
        reply: Reply,
        result: Result<RepositoryReply>,
    ) {
        let checkpoint = result.and_then(|value| {
            self.operations.committed.push_front(key);
            self.operations.committed.truncate(1024);
            let job = self.prepare_sqlite_checkpoint(self.sqlite_history.as_deref().unwrap())?;
            network.background_response(move || {
                job()?;
                Ok(Response::Repository(value))
            })
        });
        match checkpoint {
            Ok(id) => {
                self.network.commit_checkpoints.insert(id, reply);
            }
            Err(e) => reply.send(Err(e)),
        }
    }

    pub(super) fn finish_commit(&mut self, call: &Call, result: Result<Response>) -> bool {
        let checking = call.tool == Op::CommitStatus;
        let receipt = match &call.args {
            Args::Pending { recovery, .. } => recovery.receipt.clone(),
            Args::AnswerCommit { state, .. } => digest(state),
            _ => unreachable!(),
        };
        let Some(index) = self.operations.pending.iter().position(|i| {
            i.target == call.target
                && matches!(i.args.write, WriteKind::AnswerCommit)
                && receipt == i.args.receipt
        }) else {
            return false;
        };
        let message = match result {
            Err(e) if write_unconfirmed(&e) => None,
            Err(e) => Some(format!("Commit unconfirmed; check the owner repository: {e}")),
            Ok(Response::Review(review)) if !checking => Some(review.display),
            Ok(Response::CommitStatus(Status { confirmed: true, .. })) => {
                Some("Commit confirmed by owner".into())
            }
            Ok(Response::CommitStatus(Status { pending: true, .. })) => None,
            Ok(_) => Some("Commit unconfirmed; check the owner repository before retrying".into()),
        };
        if let Some(message) = message {
            self.operations.pending.remove(index);
            self.active().msg = message;
        } else {
            let status = self.operations.pending[index].verification().unwrap();
            if checking {
                self.network.unconfirmed.push(status);
            } else {
                self.network.queue.push_front(status);
            }
            self.active().msg = "Checking commit with owner…".into();
        }
        true
    }
}
