use std::io::{Error, ErrorKind, Result};

use rmcp::{
    ClientLifecycleMode::Discover,
    ClientServiceExt, RoleClient,
    model::{
        CallToolRequestParams, CallToolResponse, ClientConfig, ClientRequest, ContentBlock,
        CustomRequest, ElicitationCapability, ServerCapabilities, ServerPeerInfo,
    },
    service::{RunningService, serve_directly},
    transport::Transport,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, from_str, to_value};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    Arguments, CommitReview,
    approval::{Display, preview},
    protocol::{CHANGED, VERSION, client_config},
    transport::transport,
};

/// rmcp requires an object even for tools with no parameters.
pub fn arguments(input: impl Serialize) -> Result<Arguments> {
    let Value::Object(args) = to_value(input)? else {
        return Err(ErrorKind::InvalidInput.into());
    };
    Ok(args)
}

pub enum Outbound {
    Tool(CallToolRequestParams),
    Local(CallToolRequestParams),
    Changed,
}

impl From<CallToolRequestParams> for Outbound {
    fn from(call: CallToolRequestParams) -> Self {
        Self::Tool(call)
    }
}

#[derive(Debug)]
pub enum Reply {
    Text(String),
    Review(CommitReview),
    Changed,
}

impl Reply {
    pub fn json<R: DeserializeOwned>(self) -> Result<R> {
        match self {
            Self::Text(text) => Ok(from_str(&text)?),
            Self::Changed => {
                Ok(R::deserialize(serde::de::value::UnitDeserializer::<serde_json::Error>::new())?)
            }
            Self::Review(_) => Err(ErrorKind::InvalidData.into()),
        }
    }

    pub fn review(self) -> Result<CommitReview> {
        match self {
            Self::Review(review) => Ok(review),
            _ => Err(ErrorKind::InvalidData.into()),
        }
    }
}

pub async fn client<F: Future<Output = Result<()>> + Send + 'static>(
    socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    request: impl Into<Outbound>,
    check: impl Fn() -> F + Clone + Send + 'static,
) -> Result<Reply> {
    call_tool(transport::<RoleClient, _>(socket, check), request).await
}

pub(super) fn direct_client(
    config: ClientConfig,
    wire: impl Transport<RoleClient, Error = Error> + 'static,
) -> RunningService<RoleClient, ClientConfig> {
    // Both endpoints are untitled. Pin the version in the editor greeting and
    // let rmcp attach the inline client metadata without a probe on every call.
    let peer = ServerPeerInfo::new(VERSION, ServerCapabilities::builder().enable_tools().build());
    serve_directly(config, wire, Some(peer))
}

pub(super) async fn call_tool(
    wire: impl Transport<RoleClient, Error = Error> + 'static,
    request: impl Into<Outbound>,
) -> Result<Reply> {
    let request = request.into();
    let mut config = client_config();
    let commit = matches!(&request, Outbound::Tool(call) if call.name == "commit");
    if commit {
        config.capabilities.elicitation =
            Some(ElicitationCapability::new().with_form(Default::default()));
    }
    let resuming = matches!(&request, Outbound::Tool(call) if call.request_state.is_some());
    let client = if resuming {
        // A fresh rmcp stream restarts IDs at zero. Discovery consumes that ID so
        // the continuation has a different JSON-RPC ID from the initial call.
        config
            .serve_with_lifecycle(wire, Discover { preferred_versions: vec![VERSION] })
            .await
            .map_err(Error::other)?
    } else {
        direct_client(config, wire)
    };
    let (Outbound::Tool(request) | Outbound::Local(request)) = request else {
        client
            .send_request(ClientRequest::CustomRequest(CustomRequest::new(CHANGED, None)))
            .await
            .map_err(Error::other)?;
        return Ok(Reply::Changed);
    };
    invoke(&client, request, commit).await
}

pub(super) async fn invoke(
    client: &RunningService<RoleClient, ClientConfig>,
    request: CallToolRequestParams,
    commit: bool,
) -> Result<Reply> {
    let initial_commit = commit && request.request_state.is_none();
    let result = match client
        .call_tool_once(request)
        .await
        .map_err(|e| Error::new(ErrorKind::ConnectionAborted, e))?
    {
        CallToolResponse::Complete(result) => result,
        CallToolResponse::InputRequired(input) if initial_commit => {
            return preview(input).map(Reply::Review);
        }
        _ => return Err(ErrorKind::Unsupported.into()),
    };
    let Some(ContentBlock::Text(text)) = result.content.into_iter().next() else {
        return Err(ErrorKind::InvalidData.into());
    };
    let text = text.text;
    if result.is_error == Some(true) {
        return Err(Error::other(text));
    }
    if commit {
        // A complete result is never an approval request.
        return Ok(Reply::Review(from_str::<Display>(&text)?.complete()));
    }
    Ok(Reply::Text(text))
}
