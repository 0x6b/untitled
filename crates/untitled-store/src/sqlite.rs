//! Toasty 0.12 drops pooled connections on background tasks, not necessarily
//! when the last Db drops. Keep the synchronous owner alive until they finish.
use std::{
    borrow::Cow,
    convert::Infallible,
    io::{self, Error, ErrorKind},
    path::Path,
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::Duration,
};

use async_trait::async_trait;
use toasty_core::{
    Result,
    driver::{Capability, ConnectContext, Connection, Driver, ExecResponse, Operation},
    schema::{
        Schema,
        db::{AppliedMigration, Migration},
    },
};
use toasty_driver_sqlite::Sqlite;
use tokio::{
    runtime::{Handle, RuntimeFlavor},
    task::block_in_place,
};

// Fields drop in declaration order: release the sender only AFTER SQLite.
#[derive(Debug)]
pub(super) struct Tracked<T> {
    inner: T,
    live: Sender<Infallible>,
}

#[async_trait]
impl Driver for Tracked<Sqlite> {
    fn url(&self) -> Cow<'_, str> {
        self.inner.url()
    }

    fn capability(&self) -> &'static Capability {
        self.inner.capability()
    }

    async fn connect(&self, cx: &ConnectContext) -> Result<Box<dyn Connection>> {
        let inner = self.inner.connect(cx).await?;
        Ok(Box::new(Tracked { inner, live: self.live.clone() }))
    }

    fn max_connections(&self) -> Option<usize> {
        self.inner.max_connections()
    }

    async fn reset_db(&self) -> Result<()> {
        self.inner.reset_db().await
    }
}

#[async_trait]
impl Connection for Tracked<Box<dyn Connection>> {
    async fn exec(&mut self, schema: &Arc<Schema>, plan: Operation) -> Result<ExecResponse> {
        self.inner.exec(schema, plan).await
    }

    fn is_valid(&self) -> bool {
        self.inner.is_valid()
    }

    async fn ping(&mut self) -> Result<()> {
        self.inner.ping().await
    }

    async fn push_schema(&mut self, schema: &Schema) -> Result<()> {
        self.inner.push_schema(schema).await
    }

    async fn applied_migrations(&mut self) -> Result<Vec<AppliedMigration>> {
        self.inner.applied_migrations().await
    }

    async fn apply_migration(&mut self, id: u64, name: &str, migration: &Migration) -> Result<()> {
        self.inner.apply_migration(id, name, migration).await
    }
}

// A store may be called on a Tokio blocking worker. Yield a multithreaded
// worker before entering the DB handle; a current-thread task cannot do that.
fn blocking<T>(work: impl FnOnce() -> T) -> io::Result<T> {
    if Handle::try_current().is_ok_and(|h| h.runtime_flavor() == RuntimeFlavor::CurrentThread) {
        return Err(Error::other("SQLite requires a synchronous worker"));
    }
    Ok(block_in_place(work))
}

/// Must follow Db in the owning store so the pool can shut down first.
pub(super) struct Guard {
    handle: Handle,
    closed: Option<Mutex<Receiver<Infallible>>>,
}

impl Guard {
    pub(super) fn open<T>(
        path: &Path,
        work: impl AsyncFnOnce(Tracked<Sqlite>) -> io::Result<T>,
    ) -> io::Result<(T, Self)> {
        let handle = untitled_runtime::database()?;
        let (live, closed) = channel();
        let guard = Self { handle, closed: Some(Mutex::new(closed)) };
        // Move the only initial sender into the driver. No sender stays in
        // this stack frame while we wait, even if initialization failed.
        let driver = Tracked { inner: Sqlite::open(path), live };
        let result = blocking(|| guard.handle.block_on(work(driver)))?;
        match result {
            Ok(value) => Ok((value, guard)),
            Err(err) => guard.finish(Err(err)),
        }
    }

    pub(super) fn block_on<T>(&self, future: impl Future<Output = Result<T>>) -> Result<T> {
        blocking(|| self.handle.block_on(future)).map_err(toasty::Error::connection_pool)?
    }

    pub(super) fn finish<T>(mut self, result: io::Result<T>) -> io::Result<T> {
        if let Err(close) = self.wait() {
            return Err(match result {
                Err(err) => Error::new(close.kind(), format!("{err}; {close}")),
                Ok(_) => close,
            });
        }
        result
    }

    fn wait(&mut self) -> io::Result<()> {
        let Some(closed) = self.closed.take() else { return Ok(()) };
        let closed = closed.into_inner().unwrap();
        // Even if a store was moved into a current-thread runtime, the
        // independent DB worker can still release its connections.
        let wait = || closed.recv_timeout(Duration::from_secs(10));
        let result = match Handle::try_current() {
            Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => block_in_place(wait),
            _ => wait(),
        };
        match result {
            Err(RecvTimeoutError::Disconnected) => Ok(()),
            Err(RecvTimeoutError::Timeout) => {
                Err(Error::new(ErrorKind::TimedOut, "Could not confirm SQLite close"))
            }
            Ok(never) => match never {},
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Err(err) = self.wait() {
            eprintln!("SQLite shutdown failed: {err}");
        }
    }
}

pub(super) fn run<T>(
    path: &Path,
    work: impl AsyncFnOnce(Tracked<Sqlite>) -> io::Result<T>,
) -> io::Result<T> {
    let (value, guard) = Guard::open(path, work)?;
    guard.finish(Ok(value))
}
