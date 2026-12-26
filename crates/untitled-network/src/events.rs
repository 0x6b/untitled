use std::{
    io::{Error, Result},
    sync::Arc,
    task::Waker,
};

use serde::Serialize;
use tokio::{
    runtime::Handle,
    select,
    sync::{Semaphore, mpsc, oneshot},
    task::spawn_blocking,
};
use untitled_sync::{Document, History, HistoryAck, ScratchReply, ime::Snapshot};
use untitled_workspace as rpc;
use untitled_workspace::{
    CommitReceipt, CommitReview, EdReply, ExplorerTree, Listing, Moved, Output, ProjectText,
    RemotePage, RepositoryReply, Request, Text,
};

pub enum Event {
    /// A complete snapshot of (stable node ID, display label), excluding this editor.
    Peers(Vec<(String, String)>),
    /// Invalidation only. Re-read through the authenticated, scoped tools.
    Changed(String),
    Request {
        peer: String,
        request: Box<Request>,
        reply: Reply,
    },
    Response {
        id: u64,
        result: Result<Response>,
    },
}

#[derive(Debug)]
pub enum Response {
    Document(Option<Document>),
    History(HistoryAck),
    Scratch(Option<ScratchReply>),
    ScratchMerged(String),
    Staged,
    Published(Result<Output>),
    Restored(History),
    Ed(EdReply),
    Projects(Vec<Listing>),
    Tree(ExplorerTree),
    Search(RemotePage),
    Ime(Snapshot),
    EdSettings(Option<untitled_sync::settings::Settings>),
    EdMerged(String, bool, usize),
    Paths(Vec<String>),
    Preview(Text),
    Copy(ProjectText),
    Moved(Moved),
    ImageName(String),
    Review(CommitReview),
    CommitStatus(CommitReceipt),
    Repository(RepositoryReply),
    DiskChanged(bool),
    ImeMerged(bool),
    Done,
}

pub struct Reply {
    response: oneshot::Sender<Result<Output>>,
    runtime: Handle,
    waiting: Arc<Semaphore>,
}

impl Reply {
    pub(super) fn new(
        response: oneshot::Sender<Result<Output>>,
        waiting: &Arc<Semaphore>,
        runtime: Handle,
    ) -> Self {
        Self {
            response,
            runtime,
            waiting: waiting.clone(),
        }
    }

    pub fn send(self, result: Result<Output>) {
        let _ = self.response.send(result);
    }

    pub fn is_closed(&self) -> bool {
        self.response.is_closed()
    }

    /// Run blocking owner work off the editor and network threads. A job that
    /// has already started cannot be interrupted by logout or a timeout.
    pub fn run(self, work: impl FnOnce() -> Result<Output> + Send + 'static) {
        run_job(&self.runtime, self.waiting, self.response, work);
    }

    pub fn run_json<T: Serialize>(self, work: impl FnOnce() -> Result<T> + Send + 'static) {
        run_job(&self.runtime, self.waiting, self.response, move || Output::json(work()?));
    }
}

pub(super) fn run_job<T: Send + 'static>(
    runtime: &Handle,
    waiting: Arc<Semaphore>,
    mut response: oneshot::Sender<Result<T>>,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) {
    // Bound running work even across timeouts and network restarts.
    static JOBS: Semaphore = Semaphore::const_new(4);
    if response.is_closed() {
        return;
    }
    let Ok(slot) = waiting.try_acquire_owned() else {
        let _ = response.send(Err(Error::other("Editor busy")));
        return;
    };
    runtime.spawn(async move {
        let permit = select! {
            biased;
            () = response.closed() => return,
            permit = JOBS.acquire() => permit.unwrap(),
        };
        drop(slot);
        spawn_blocking(move || {
            let _permit = permit;
            if !response.is_closed() {
                let _ = response.send(work());
            }
        });
    });
}

#[derive(Clone)]
pub(crate) struct Requests {
    pub(super) tx: mpsc::Sender<Event>,
    pub(super) wake: Waker,
    pub(super) waiting: Arc<Semaphore>,
}

impl rpc::Requests for Requests {
    fn send(&self, event: rpc::Event) -> Result<()> {
        let event = match event {
            rpc::Event::Changed(peer) => Event::Changed(peer),
            rpc::Event::Request { peer, request, reply } => Event::Request {
                peer,
                request,
                reply: Reply::new(reply, &self.waiting, untitled_runtime::network()?),
            },
        };
        self.tx.try_send(event).map_err(|_| Error::other("Editor busy"))?;
        self.wake.wake_by_ref();
        Ok(())
    }
}
