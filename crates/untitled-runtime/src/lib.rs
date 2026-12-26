//! The synchronous entry point owns the runtimes. Worker threads can only borrow handles.

use std::{
    io::{ErrorKind, Result},
    sync::{Arc, Mutex, Weak},
    thread::{self, JoinHandle},
};

use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::oneshot;

struct Tailscale {
    stop: oneshot::Sender<()>,
    worker: JoinHandle<()>,
}

#[derive(Default)]
struct Services {
    tailscale: Mutex<Option<Tailscale>>,
    network: Mutex<Option<Runtime>>,
    database: Mutex<Option<Runtime>>,
}

// Store and local MCP calls also originate on ordinary threads without a Tokio context.
// Keep ownership in main, not in a static Runtime or in a thread-local client.
static ACTIVE: Mutex<Weak<Services>> = Mutex::new(Weak::new());

#[must_use]
pub struct Runtimes(Arc<Services>);

impl Runtimes {
    pub fn start() -> Result<Self> {
        let mut active = ACTIVE.lock().unwrap();
        if active.upgrade().is_some() {
            return Err(ErrorKind::AlreadyExists.into());
        }
        let services = Arc::new(Services::default());
        *active = Arc::downgrade(&services);
        Ok(Self(services))
    }
}

impl Drop for Runtimes {
    fn drop(&mut self) {
        // Stop accepting work before joining, without holding a lock the worker may need.
        *ACTIVE.lock().unwrap() = Weak::new();
        let worker = self.0.tailscale.lock().unwrap().take();
        if let Some(Tailscale { stop, worker }) = worker {
            let _ = stop.send(());
            let _ = worker.join();
        }
    }
}

fn with_services<T>(f: impl FnOnce(&Services) -> Result<T>) -> Result<T> {
    let active = ACTIVE.lock().unwrap();
    if let Some(services) = active.upgrade() {
        return f(&services);
    }
    drop(active);
    #[cfg(all(feature = "test-support", not(test)))]
    {
        // The Rust test harness has no application main. Each test thread owns its fixtures.
        thread_local! { static TEST: Services = Services::default(); }
        TEST.with(f)
    }
    #[cfg(any(not(feature = "test-support"), test))]
    Err(std::io::Error::other("Editor runtimes are not running"))
}

fn handle(slot: &Mutex<Option<Runtime>>, name: &str) -> Result<Handle> {
    let mut slot = slot.lock().unwrap();
    if let Some(runtime) = slot.as_ref() {
        return Ok(runtime.handle().clone());
    }
    let runtime =
        Builder::new_multi_thread().worker_threads(1).thread_name(name).enable_all().build()?;
    Ok(slot.insert(runtime).handle().clone())
}

pub fn network() -> Result<Handle> {
    with_services(|s| handle(&s.network, "editor-io"))
}

pub fn database() -> Result<Handle> {
    with_services(|s| handle(&s.database, "editor-database"))
}

pub fn tailscale() -> Result<Runtime> {
    Builder::new_current_thread().enable_all().build()
}

pub fn start_tailscale(work: impl FnOnce(oneshot::Receiver<()>) + Send + 'static) -> Result<()> {
    with_services(|s| {
        let mut slot = s.tailscale.lock().unwrap();
        let (stop, stopped) = oneshot::channel();
        let (send, previous) = oneshot::channel::<Option<Tailscale>>();
        let worker = thread::Builder::new().name("editor-network".into()).spawn(move || {
            if let Ok(Some(Tailscale { stop, worker })) = previous.blocking_recv() {
                let _ = stop.send(());
                let _ = worker.join();
            }
            work(stopped);
        })?;
        let _ = send.send(slot.replace(Tailscale { stop, worker }));
        Ok(())
    })
}

#[test]
fn application_owns_distinct_workers_and_joins_reconnections() -> Result<()> {
    use std::{sync::mpsc::channel, time::Duration};

    let owner = Runtimes::start()?;
    assert!(Runtimes::start().is_err());
    let io = network()?;
    let db = database()?;
    let other = thread::spawn(|| (network().unwrap().id(), database().unwrap().id()));
    assert_eq!(other.join().unwrap(), (io.id(), db.id()));
    let (ready, entered) = channel();
    let (release, wait) = channel();
    db.spawn(async move {
        ready.send(()).unwrap();
        let _ = wait.recv();
    });
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let (send, receive) = channel();
    io.spawn(async move { send.send(()).unwrap() });
    receive.recv_timeout(Duration::from_secs(5)).unwrap();
    release.send(()).unwrap();

    let (send, receive) = channel();
    let first = send.clone();
    start_tailscale(move |stop| {
        stop.blocking_recv().unwrap();
        first.send(1).unwrap();
    })?;
    start_tailscale(move |stop| {
        stop.blocking_recv().unwrap();
        send.send(2).unwrap();
    })?;
    drop(owner);
    assert_eq!(receive.try_iter().collect::<Vec<_>>(), [1, 2]);
    assert!(network().is_err());
    assert!(database().is_err());
    Ok(())
}
