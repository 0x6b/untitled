use std::{
    cell::Cell,
    io::{Error, ErrorKind, Result},
    sync::{Arc, LazyLock, Mutex},
};

use rmcp::{
    RoleClient, RoleServer, ServiceExt,
    handler::server::router::tool::{ToolRoute, ToolRouter},
    model::{ClientConfig, Tool},
    service::{RunningService, ServiceRole},
    transport::{Transport, async_rw::AsyncRwTransport},
};
use serde::Serialize;
use serde_json::{from_str, value::RawValue};
use tokio::{
    io::{DuplexStream, duplex, split},
    join, pin,
    runtime::{Builder, Runtime},
    select, spawn,
    sync::{mpsc, mpsc::Receiver, oneshot, oneshot::Sender},
};

use crate::{
    Arguments, CommitReview, EdReply, Event, Outbound, Output, Reply, RepositoryReply, Request,
    Requests,
    client::{call_tool, direct_client, invoke},
    protocol::client_config,
    server::{ROUTER, Workspace, request, tool_request},
};

static LOCAL: LazyLock<Arc<ToolRouter<Workspace>>> =
    LazyLock::new(|| Arc::new(Workspace::shared() + Workspace::local()));

/// A private Workspace catalog bound to one Ed turn. Never merge these routes
/// with the editor or peer catalogs: even `search` has different semantics.
pub struct TurnTools(Arc<ToolRouter<Workspace>>);

impl TurnTools {
    pub fn new(tools: impl IntoIterator<Item = Tool>) -> Self {
        let mut router = ToolRouter::<Workspace>::new();
        for tool in tools {
            router.add_route(ToolRoute::<Workspace>::new_dyn(tool, |ctx| {
                Box::pin(async move {
                    let args = ctx.arguments.unwrap_or_default();
                    Ok(ctx
                        .service
                        .dispatch(Request::Turn(ctx.name.into_owned(), args))
                        .await
                        .into())
                })
            }));
        }
        Self(Arc::new(router))
    }

    pub fn tools(&self) -> Vec<Tool> {
        self.0.list_all()
    }

    pub fn call(
        &self,
        name: &str,
        args: &str,
        handle: impl FnOnce(&Arguments) -> Box<RawValue>,
    ) -> Result<Box<RawValue>> {
        let args = from_str::<Arguments>(args).map_err(|_| ErrorKind::InvalidInput)?;
        let call = Outbound::Local(tool_request(&self.0, name, args)?);
        local_exchange(&self.0, name, call, |request| {
            let Request::Turn(_, args) = request else {
                return Err(ErrorKind::InvalidData.into());
            };
            Output::json(handle(&args))
        })?
        .json()
    }
}

/// Run a local picker request on its calling thread. The handler can borrow an
/// editor snapshot; neither it nor the channel is accessible to network peers.
pub fn local_read<A: Serialize, R>(
    name: &str,
    arguments: A,
    handle: impl FnOnce(Request) -> Result<R>,
) -> Result<R> {
    if !matches!(name, "projects" | "files" | "search") {
        return Err(ErrorKind::PermissionDenied.into());
    }
    local_typed(name, arguments, handle)
}

/// Only the local editor can bind a document or a prepared checkpoint to a call.
pub fn local_document<A: Serialize, R>(
    name: &str,
    arguments: A,
    handle: impl FnOnce(Request) -> Result<R>,
) -> Result<R> {
    if !matches!(name, "read" | "save" | "history") {
        return Err(ErrorKind::PermissionDenied.into());
    }
    local_typed(name, arguments, handle)
}

fn local_typed<A: Serialize, R>(
    name: &str,
    arguments: A,
    handle: impl FnOnce(Request) -> Result<R>,
) -> Result<R> {
    let call = tool_request(&LOCAL, name, crate::arguments(arguments)?)?;
    // Only LOCAL has a fixed catalog without turn or approval state. Take the
    // pair out while busy so nested calls cannot consume the outer response.
    thread_local! {
        static CONNECTION: Cell<Option<LocalConnection>> = const { Cell::new(None) };
    }
    let mut connection = match CONNECTION.take() {
        Some(connection) => connection,
        None => LocalConnection::new()?,
    };
    // Only the acknowledgement crosses the private wire. Keep the native result
    // scoped to this call until the matching exchange has completed.
    let mut result = None;
    dispatch_local(
        &connection.runtime,
        name,
        invoke(&connection.client, call, false),
        connection.events.recv(),
        |args| {
            result = Some(handle(args)?);
            Output::json(())
        },
    )?
    .json::<()>()?;
    // An incomplete exchange may still have a reply in flight. Cache only successes.
    CONNECTION.set(Some(connection));
    result.ok_or_else(|| ErrorKind::InvalidData.into())
}

struct LocalConnection {
    client: RunningService<RoleClient, ClientConfig>,
    events: Receiver<Event>,
    runtime: Runtime,
}

impl LocalConnection {
    fn new() -> Result<Self> {
        let runtime = Builder::new_current_thread().enable_time().build()?;
        let (tx, events) = mpsc::channel(1);
        let workspace = Workspace {
            peer: "local".into(),
            requests: Arc::new(tx),
            router: LOCAL.clone(),
        };
        let (a, b) = duplex(64 * 1024);
        let client = runtime.block_on(async move {
            // serve waits for the first request. The private runtime drives both
            // ends only during dispatch and drops the server with the client.
            spawn(async move {
                if let Ok(server) = workspace.serve(local_wire::<RoleServer>(b)).await {
                    let _ = server.waiting().await;
                }
            });
            direct_client(client_config(), local_wire::<RoleClient>(a))
        });
        Ok(Self { client, events, runtime })
    }
}

// Both ends are private. A large local document must not inherit the peer frame limit.
fn local_wire<R: ServiceRole>(socket: DuplexStream) -> impl Transport<R, Error = Error> {
    let (read, write) = split(socket);
    AsyncRwTransport::new(read, write).with_max_line_length(usize::MAX)
}

pub fn local_ed(
    arguments: Arguments,
    handle: impl FnOnce(Request) -> Result<EdReply>,
) -> Result<EdReply> {
    let call = Outbound::Tool(request("ed", arguments)?);
    local_exchange(&ROUTER, "ed", call, |args| Output::json(handle(args)?))?.json()
}

/// The writer can request a commit form. Ed's private catalog cannot.
pub fn local_assistant(
    name: &str,
    arguments: Arguments,
    handle: impl FnOnce(Request) -> Result<RepositoryReply>,
) -> Result<CommitReview> {
    let operation = match name {
        "commit" => "review",
        "answer-commit" => "commit",
        _ => return Err(ErrorKind::PermissionDenied.into()),
    };
    let call = Outbound::Tool(request(name, arguments)?);
    local_exchange(&ROUTER, operation, call, |args| handle(args).map(Output::Repository))?.review()
}

// rmcp shares the handler, but each local exchange dispatches exactly one call.
struct LocalRequest(Mutex<Option<Sender<Event>>>);

impl Requests for LocalRequest {
    fn send(&self, event: Event) -> Result<()> {
        let tx = self.0.lock().unwrap().take().ok_or(ErrorKind::InvalidData)?;
        tx.send(event).map_err(|_| ErrorKind::BrokenPipe.into())
    }
}

fn local_exchange(
    router: &Arc<ToolRouter<Workspace>>,
    name: &str,
    call: Outbound,
    handle: impl FnOnce(Request) -> Result<Output>,
) -> Result<Reply> {
    let (a, b) = duplex(64 * 1024);
    let (tx, rx) = oneshot::channel();
    let runtime = Builder::new_current_thread().enable_time().build()?;
    let workspace = Workspace {
        peer: "local".into(),
        requests: Arc::new(LocalRequest(Mutex::new(Some(tx)))),
        router: router.clone(),
    };
    let exchange = async {
        let (response, served) = join!(
            call_tool(local_wire::<RoleClient>(a), call),
            workspace.serve(local_wire::<RoleServer>(b)),
        );
        served.map_err(Error::other)?;
        response
    };
    dispatch_local(&runtime, name, exchange, async { rx.await.ok() }, handle)
}

fn dispatch_local(
    runtime: &Runtime,
    name: &str,
    exchange: impl Future<Output = Result<Reply>>,
    incoming: impl Future<Output = Option<Event>>,
    handle: impl FnOnce(Request) -> Result<Output>,
) -> Result<Reply> {
    pin!(exchange);
    // Leave the runtime before invoking the handler: SQLite drives its own runtime.
    let event = runtime.block_on(async {
        select! {
            result = &mut exchange => Err(result.err().unwrap_or_else(|| ErrorKind::InvalidData.into())),
            event = incoming => Ok(event),
        }
    })?;
    let Some(Event::Request { request, reply, .. }) = event else {
        return Err(ErrorKind::BrokenPipe.into());
    };
    if request.name() != name {
        return Err(ErrorKind::InvalidData.into());
    }
    // Preserve native filesystem errors. Never replay a write after dispatch.
    reply.send(Ok(handle(*request)?)).map_err(|_| ErrorKind::BrokenPipe)?;
    runtime.block_on(exchange)
}
