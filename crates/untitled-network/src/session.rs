use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
};

use crate::{events::Requests, exchange::Call};

pub(super) const CAPACITY: usize = 8;

pub(super) struct Session {
    pub(super) peers: Vec<(String, String)>,
    pub(super) calls: mpsc::Sender<Call>,
    pub(super) runtime: Handle,
}

pub(super) struct Worker {
    pub(super) session: watch::Sender<Option<Session>>,
    pub(super) requests: Requests,
}

impl Worker {
    pub(super) fn publish(&self, session: Option<Session>) {
        fn peers(state: &Option<Session>) -> &[(String, String)] {
            state.as_ref().map_or(&[], |s| &s.peers)
        }
        // Every discovery cycle refreshes the catalog, but only a change
        // to the peer snapshot needs to enqueue a Peers event.
        self.session.send_if_modified(|current| {
            let changed = peers(current) != peers(&session);
            *current = session;
            changed
        });
        self.requests.wake.wake_by_ref();
    }
}
