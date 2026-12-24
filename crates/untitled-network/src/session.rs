use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
};

use crate::{events::Requests, exchange::Call};

pub(super) const CAPACITY: usize = 8;

#[derive(Default)]
pub(super) struct Session {
    pub(super) peers: Vec<(String, String)>,
    pub(super) calls: Option<mpsc::Sender<Call>>,
    pub(super) runtime: Option<Handle>,
}

pub(super) struct Worker {
    pub(super) session: watch::Sender<Session>,
    pub(super) requests: Requests,
}

impl Worker {
    pub(super) fn publish(&self, session: Session) {
        // Every discovery cycle refreshes the catalog, but only a change
        // to the peer snapshot needs to enqueue a Peers event.
        self.session.send_if_modified(|current| {
            let changed = current.peers != session.peers;
            *current = session;
            changed
        });
        self.requests.wake.wake_by_ref();
    }
}
