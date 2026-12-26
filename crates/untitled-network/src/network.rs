mod calls;
mod login;
#[cfg(any(test, feature = "test-support"))]
mod mesh;
mod readers;
#[cfg(test)]
mod tests;

use std::{
    io::{ErrorKind, Result},
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Wake, Waker},
    thread::Builder,
};

pub use login::IdentityStore;
pub use readers::{ImageReader, ProjectReader};
use tokio::{
    sync::{Semaphore, mpsc, oneshot, oneshot::error::TryRecvError, watch},
    task::unconstrained,
};

use crate::{
    Event, Response,
    events::{Requests, run_job},
    exchange::Sender,
    session::{CAPACITY, Session},
};

type Callback = Arc<dyn Fn() + Send + Sync>;

// Only Network owns the callback. A disconnected worker or unfinished job
// must not keep the editor alive. Never invoke user code under the lock.
struct Notify(Weak<Mutex<Option<Callback>>>);

impl Wake for Notify {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let callback = self.0.upgrade().and_then(|slot| slot.lock().unwrap().clone());
        if let Some(callback) = callback {
            callback();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Off,
    Connecting,
    LookingForPeers,
    Connected,
}

/// The editor owns the only receiver. Dropping it cancels registration and listening.
pub struct Network {
    status: watch::Receiver<String>,
    session: watch::Receiver<Option<Session>>,
    requests: mpsc::Receiver<Event>,
    waiting: Arc<Semaphore>,
    pending: Vec<(u64, oneshot::Receiver<Result<Response>>)>,
    next_id: u64,
    callback: Arc<Mutex<Option<Callback>>>,
    wake: Waker,
}

impl Network {
    fn request_channel(&mut self) -> Requests {
        let (tx, rx) = mpsc::channel(CAPACITY);
        self.requests = rx;
        Requests {
            tx,
            wake: self.wake.clone(),
            waiting: self.waiting.clone(),
        }
    }

    fn disconnected() -> Self {
        let mut session = watch::channel(None).1;
        session.mark_changed();
        let callback = Arc::new(Mutex::new(None));
        Self {
            wake: Waker::from(Arc::new(Notify(Arc::downgrade(&callback)))),
            callback,
            status: watch::channel("Network off".into()).1,
            session,
            requests: mpsc::channel(CAPACITY).1,
            waiting: Arc::new(Semaphore::new(CAPACITY)),
            pending: Vec::new(),
            next_id: 1,
        }
    }

    /// Replace the UI callback. Post a nonblocking update that drains `poll`
    /// until None. The callback may run on any thread. It also fires immediately
    /// on registration and each discovery cycle, even without a new event.
    pub fn set_waker(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        let previous = self.callback.lock().unwrap().replace(Arc::new(wake));
        drop(previous);
        self.wake.wake_by_ref();
    }

    pub fn waker(&self) -> Waker {
        self.wake.clone()
    }

    /// Nonblocking. Discard requests whose session or reply deadline has expired.
    pub fn poll(&mut self) -> Option<Event> {
        if self.session.borrow().has_changed() {
            let session = self.session.borrow_and_update();
            return Some(Event::Peers(session.as_ref().map_or_else(Vec::new, |s| s.peers.clone())));
        }
        if let Some(event) = self.poll_response() {
            return Some(event);
        }
        while let Ok(event) = self.requests.try_recv() {
            if matches!(&event, Event::Changed(_))
                || matches!(&event, Event::Request { reply, .. } if !reply.is_closed())
            {
                return Some(event);
            }
        }
        None
    }

    /// Drain local work without enabling peer discovery or serving any requests.
    pub fn poll_response(&mut self) -> Option<Event> {
        for (index, (id, rx)) in self.pending.iter_mut().enumerate() {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => continue,
                Err(_) => Err(ErrorKind::NotConnected.into()),
            };
            let id = *id;
            self.pending.swap_remove(index);
            return Some(Event::Response { id, result });
        }
        None
    }

    // Take all handles for one operation from the same login, even during reconnect.
    fn with_peer<T>(&self, peer: &str, select: impl FnOnce(&Session) -> T) -> Result<T> {
        let session = self.session.borrow();
        let session = session.as_ref().ok_or(ErrorKind::NotConnected)?;
        if !session.peers.iter().any(|(id, _)| id == peer) {
            return Err(ErrorKind::NotFound.into());
        }
        Ok(select(session))
    }

    /// Schedule local blocking work on the connected network runtime. Shares
    /// call IDs and pending capacity with `call`; completion is a Response.
    pub fn background_response(
        &mut self,
        work: impl FnOnce() -> Result<Response> + Send + 'static,
    ) -> Result<u64> {
        let runtime = self.session.borrow().as_ref().ok_or(ErrorKind::NotConnected)?.runtime.clone();
        let waiting = self.waiting.clone();
        self.submit(|response| {
            run_job(&runtime, waiting, response, work);
            Ok(())
        })
    }

    /// Local MCP runs its own runtime and does not require a tailnet login.
    pub fn local_response(
        &mut self,
        work: impl FnOnce() -> Result<Response> + Send + 'static,
    ) -> Result<u64> {
        self.submit(|response| {
            Builder::new().spawn(move || {
                if !response.is_closed() {
                    let _ = response.send(work());
                }
            })?;
            Ok(())
        })
    }

    /// Calls and local workers share this editor's response slots.
    pub fn available_slots(&self) -> usize {
        CAPACITY - self.pending.len()
    }

    fn submit(&mut self, start: impl FnOnce(Sender<Response>) -> Result<()>) -> Result<u64> {
        if self.available_slots() == 0 {
            return Err(ErrorKind::WouldBlock.into());
        }
        let id = self.next_id;
        let (response, mut rx) = oneshot::channel();
        // Arm before handing the sender to another thread. This also wakes
        // on cancellation if a connection drops without sending a result.
        let _ = Pin::new(&mut unconstrained(&mut rx)).poll(&mut Context::from_waker(&self.wake));
        self.pending.push((id, rx));
        if let Err(error) = start(response) {
            self.pending.pop();
            return Err(error);
        }
        self.next_id += 1;
        Ok(id)
    }

    pub fn status(&self) -> String {
        self.status.borrow().clone()
    }

    pub fn connection(&self) -> Connection {
        self.connection_summary().0
    }

    pub fn connection_summary(&self) -> (Connection, usize) {
        let session = self.session.borrow();
        if self.session.has_changed().is_err() {
            (Connection::Off, 0)
        } else {
            match session.as_ref() {
                None => (Connection::Connecting, 0),
                Some(s) if s.peers.is_empty() => (Connection::LookingForPeers, 0),
                Some(s) => (Connection::Connected, s.peers.len()),
            }
        }
    }
}
