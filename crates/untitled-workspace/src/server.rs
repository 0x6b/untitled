use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::{self, Error, ErrorKind},
    sync::{Arc, LazyLock},
};

use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::{
        router::tool::ToolRouter,
        tool::{InputResponses, RequestState},
        wrapper::Parameters,
    },
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, CustomRequest,
        CustomResult, ErrorCode, ProtocolVersion, ResultType, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use serde::Serialize;
use serde_json::{to_string, to_value};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{
        mpsc,
        oneshot::{self, channel},
    },
};
use untitled_sync::HistoryPage;

use crate::{
    Arguments, RepositoryReply,
    approval::{decision, offer, resume},
    protocol::{CHANGED, VERSION, info},
    requests::{
        Commit, CommitDecision, CommitStatus, CreateFile, Ed, EdSettings, File, Files, History,
        LocalHistory, MoveFile, PasteImage, Read, Request,
        Request::{Ime, Projects},
        Review, Revision, Save, Scratch, Search, Versions,
    },
    transport::transport,
};

pub(super) struct Workspace {
    pub peer: String,
    pub requests: Arc<dyn Requests>,
    pub router: Arc<ToolRouter<Workspace>>,
}

impl Workspace {
    async fn invoke(&self, request: Request) -> io::Result<Output> {
        let (tx, rx) = channel();
        self.requests.send(Event::Request {
            peer: self.peer.clone(),
            request: Box::new(request),
            reply: tx,
        })?;
        rx.await.map_err(|_| Error::other("Editor unavailable"))?
    }

    pub(super) async fn dispatch(&self, request: Request) -> CallToolResult {
        Self::result(self.invoke(request).await)
    }

    fn result(result: io::Result<Output>) -> CallToolResult {
        // Keep one JSON text block: sending the graph again as structuredContent
        // would halve the effective frame budget for manuscript histories.
        match result {
            Ok(Output::Json(text)) => CallToolResult::success(vec![ContentBlock::text(text)]),
            Ok(Output::Repository(result)) => CallToolResult::success(vec![
                ContentBlock::json(result).expect("serializable display string"),
            ]),
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
        }
    }
}

#[tool_router(router = shared, vis = "pub(super)")]
impl Workspace {
    #[doc = include_str!("tools/projects.md")]
    #[tool(annotations(read_only_hint = true))]
    async fn projects(&self) -> CallToolResult {
        self.dispatch(Projects {}).await
    }

    #[doc = include_str!("tools/files.md")]
    #[tool(annotations(read_only_hint = true))]
    async fn files(&self, Parameters(input): Parameters<Files>) -> CallToolResult {
        self.dispatch(Request::Files(input)).await
    }

    #[doc = include_str!("tools/read.md")]
    #[tool(annotations(read_only_hint = true))]
    async fn read(&self, Parameters(input): Parameters<Read>) -> CallToolResult {
        self.dispatch(Request::Read(input)).await
    }

    #[doc = include_str!("tools/search.md")]
    #[tool(annotations(read_only_hint = true))]
    async fn search(&self, Parameters(input): Parameters<Search>) -> CallToolResult {
        self.dispatch(Request::Search(input)).await
    }
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
#[schemars(extend("type" = "object"))]
enum EditorSave {
    Bound(crate::LocalSave),
    Inline(Save),
}

#[tool_router(router = local, vis = "pub(super)")]
impl Workspace {
    /// Save a manuscript bound to this editor call or supplied inline.
    #[tool(name = "save", annotations(read_only_hint = false, destructive_hint = true))]
    async fn local_save(&self, Parameters(input): Parameters<EditorSave>) -> CallToolResult {
        self.dispatch(match input {
            EditorSave::Bound(save) => Request::LocalSave(save),
            EditorSave::Inline(save) => Request::Save(save),
        })
        .await
    }

    /// List local revision rows, read a revision, or commit a prepared session checkpoint.
    #[tool(name = "history")]
    async fn local_history(&self, Parameters(input): Parameters<LocalHistory>) -> CallToolResult {
        self.dispatch(Request::LocalHistory(input)).await
    }
}

#[tool_router(router = peers, vis = "pub(super)")]
impl Workspace {
    #[doc = include_str!("tools/save.md")]
    #[tool(annotations(read_only_hint = false, destructive_hint = true))]
    async fn save(&self, Parameters(input): Parameters<Save>) -> CallToolResult {
        self.dispatch(Request::Save(input)).await
    }

    /// List Git or jj versions of visible project manuscripts.
    #[tool(annotations(read_only_hint = true))]
    async fn versions(&self, Parameters(input): Parameters<Versions>) -> CallToolResult {
        self.dispatch(Request::Versions(input)).await
    }

    /// Read a listed version or its parent at the same manuscript path.
    #[tool(annotations(read_only_hint = true))]
    async fn revision(&self, Parameters(input): Parameters<Revision>) -> CallToolResult {
        self.dispatch(Request::Revision(input)).await
    }

    /// Create an empty Markdown file without overwriting existing files or history.
    #[tool(annotations(read_only_hint = false, destructive_hint = false))]
    async fn create(&self, Parameters(input): Parameters<CreateFile>) -> CallToolResult {
        self.dispatch(Request::Create(input)).await
    }

    /// Rename a saved Markdown file within its project, retaining its history.
    #[tool(name = "move", annotations(read_only_hint = false, destructive_hint = true))]
    async fn move_file(&self, Parameters(input): Parameters<MoveFile>) -> CallToolResult {
        self.dispatch(Request::Move(input)).await
    }

    /// Read a visible project PNG, JPEG, WebP or GIF up to 8 MiB as base64.
    #[tool(annotations(read_only_hint = true))]
    async fn image(&self, Parameters(input): Parameters<File>) -> CallToolResult {
        self.dispatch(Request::Image(input)).await
    }

    /// Store a new PNG beside a saved Markdown manuscript in images/ and return its filename.
    #[tool(annotations(read_only_hint = false, destructive_hint = false))]
    async fn paste_image(&self, Parameters(input): Parameters<PasteImage>) -> CallToolResult {
        self.dispatch(Request::PasteImage(input)).await
    }

    #[doc = include_str!("tools/history.md")]
    #[tool(annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true))]
    async fn history(&self, Parameters(input): Parameters<History>) -> CallToolResult {
        self.dispatch(Request::History(input)).await
    }

    /// Fetch or stage one immutable history page. Staging never edits a document.
    #[tool(annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true))]
    async fn history_page(&self, Parameters(input): Parameters<HistoryPage>) -> CallToolResult {
        self.dispatch(Request::HistoryPage(input)).await
    }

    #[doc = include_str!("tools/scratch.md")]
    #[tool(annotations(read_only_hint = true))]
    async fn scratch(&self, Parameters(input): Parameters<Scratch>) -> CallToolResult {
        self.dispatch(Request::Scratch(input)).await
    }

    #[doc = include_str!("tools/ime.md")]
    #[tool(annotations(read_only_hint = true))]
    async fn ime(&self) -> CallToolResult {
        self.dispatch(Ime {}).await
    }

    /// Fetch saved Ed settings and their revision clocks from a consenting peer.
    #[tool(annotations(read_only_hint = true))]
    async fn ed_settings(&self, Parameters(input): Parameters<EdSettings>) -> CallToolResult {
        self.dispatch(Request::EdSettings(input)).await
    }

    #[doc = include_str!("tools/ed.md")]
    #[tool(annotations(read_only_hint = false, open_world_hint = true))]
    async fn ed(&self, Parameters(input): Parameters<Ed>) -> CallToolResult {
        self.dispatch(Request::Ed(input)).await
    }

    #[doc = include_str!("tools/commit_status.md")]
    #[tool(annotations(read_only_hint = true))]
    async fn commit_status(&self, Parameters(input): Parameters<CommitStatus>) -> CallToolResult {
        self.dispatch(Request::CommitStatus(input)).await
    }

    #[doc = include_str!("tools/commit.md")]
    #[tool(annotations(read_only_hint = false, idempotent_hint = false))]
    async fn commit(
        &self,
        Parameters(input): Parameters<Commit>,
        context: RequestContext<RoleServer>,
        RequestState(state): RequestState,
        InputResponses(responses): InputResponses,
    ) -> Result<CallToolResponse, ErrorData> {
        let can_ask = context
            .client_capabilities()
            .and_then(|c| c.elicitation)
            .is_some_and(|e| e.supports_form());
        if state.is_some() || responses.is_some() {
            let (true, Some(state), Some(responses)) = (can_ask, state, responses) else {
                return Err(ErrorData::invalid_params("Incomplete commit decision", None));
            };
            let args = CommitDecision {
                commit: input,
                token: state,
                decision: decision(&responses)?,
            };
            return Ok(self.dispatch(Request::Commit(args)).await.into());
        }
        let args = Review { commit: input, preview_only: !can_ask };
        let result = match self.invoke(Request::Review(args)).await {
            Ok(Output::Json(_)) => {
                return Err(ErrorData::internal_error("Missing commit preview", None));
            }
            Ok(Output::Repository(result)) => result,
            Err(error) => return Ok(Self::result(Err(error)).into()),
        };
        if can_ask && let Some(state) = result.token {
            return Ok(offer(state, &result.display).into());
        }
        Ok(CallToolResult::success(vec![ContentBlock::json(result)?]).into())
    }
}

#[tool_handler(router = self.router)]
impl ServerHandler for Workspace {
    async fn on_custom_request(
        &self,
        request: CustomRequest,
        _: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        if request.method != CHANGED || !Arc::ptr_eq(&self.router, &ROUTER) {
            return Err(ErrorData::new(ErrorCode::METHOD_NOT_FOUND, request.method, None));
        }
        self.requests
            .send(Event::Changed(self.peer.clone()))
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        let result = to_value(BTreeMap::from([("resultType", ResultType::COMPLETE)]))
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        Ok(CustomResult::new(result))
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(VERSION)
            .with_server_info(info())
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[VERSION])
    }
}

/// Work for the editor after MCP routing and argument validation.
pub enum Event {
    Changed(String),
    Request { peer: String, request: Box<Request>, reply: oneshot::Sender<io::Result<Output>> },
}

#[derive(Debug)]
pub enum Output {
    Json(String),
    Repository(RepositoryReply),
}

impl Output {
    pub fn json(result: impl Serialize) -> io::Result<Self> {
        Ok(Self::Json(to_string(&result)?))
    }
}

pub trait Requests: Send + Sync + 'static {
    fn send(&self, event: Event) -> io::Result<()>;
}

impl Requests for mpsc::Sender<Event> {
    fn send(&self, event: Event) -> io::Result<()> {
        self.try_send(event).map_err(|_| Error::other("Editor busy"))
    }
}

pub(super) static ROUTER: LazyLock<Arc<ToolRouter<Workspace>>> =
    LazyLock::new(|| Arc::new(Workspace::shared() + Workspace::peers()));

/// Validate outgoing calls against the same catalog the peer serves.
pub fn request(name: &str, arguments: Arguments) -> io::Result<CallToolRequestParams> {
    if name == "answer-commit" {
        return resume(tool_request(&ROUTER, "commit", arguments)?);
    }
    tool_request(&ROUTER, name, arguments)
}

pub(super) fn tool_request(
    router: &ToolRouter<Workspace>,
    name: &str,
    args: Arguments,
) -> io::Result<CallToolRequestParams> {
    if !router.has_route(name) {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(CallToolRequestParams::new(name.to_owned()).with_arguments(args))
}

pub async fn server<F: Future<Output = io::Result<()>> + Send + 'static>(
    socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    peer: &str,
    requests: &(impl Requests + Clone),
    check: impl Fn() -> F + Clone + Send + 'static,
) -> io::Result<()> {
    let workspace = Workspace {
        peer: peer.into(),
        requests: Arc::new(requests.clone()),
        router: ROUTER.clone(),
    };
    let server = workspace
        .serve(transport::<RoleServer, _>(socket, check))
        .await
        .map_err(Error::other)?;
    server.waiting().await.map_err(Error::other)?;
    Ok(())
}
