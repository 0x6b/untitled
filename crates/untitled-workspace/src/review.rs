//! Private, in-process elicitation for one document. The tracked edits stay in
//! the editor. Only their original proposal IDs cross the JSON-RPC boundary.
use std::{
    collections::{BTreeMap, HashSet},
    io::{self, Error, ErrorKind},
    result,
    sync::Mutex,
};

use rmcp::{
    ErrorData, RoleClient, RoleServer, ServerHandler, ServiceExt,
    handler::server::tool::{InputResponses, RequestState},
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ClientConfig, ElicitRequest,
        ElicitRequestParams, ElicitationCapability, ElicitationSchema, EnumSchema, InputRequest,
        InputRequiredResult, ServerCapabilities, ServerConfig, ServerPeerInfo,
    },
    service::{RequestContext, RunningService, serve_directly},
    tool, tool_handler, tool_router,
};
use serde::{Deserialize, Serialize};
use serde_json::to_value;
use tokio::{
    io::duplex,
    join,
    runtime::{Builder, Runtime},
};
use uuid::Uuid;

use crate::protocol::{Answer, VERSION, client_config};

struct Pending {
    // A diagnostic without a fix can only be declined.
    items: BTreeMap<String, bool>,
    state: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    accepted: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    declined: Vec<String>,
}

fn invalid() -> ErrorData {
    ErrorData::invalid_params("Invalid or stale review answer", None)
}

impl Pending {
    fn answer(&mut self, answer: Answer<Selection>) -> result::Result<(), ErrorData> {
        match answer {
            Answer::Cancel | Answer::Decline => self.items.clear(),
            Answer::Accept(selection) => {
                if selection.accepted.is_empty() && selection.declined.is_empty() {
                    return Err(invalid());
                }
                // Validate the whole answer before consuming even one ID.
                let mut remaining = self.items.clone();
                for id in selection.accepted {
                    if remaining.remove(&id) != Some(true) {
                        return Err(invalid());
                    }
                }
                for id in selection.declined {
                    if remaining.remove(&id).is_none() {
                        return Err(invalid());
                    }
                }
                self.items = remaining;
            }
        }
        Ok(())
    }
}

struct Reviewer(Mutex<Pending>);

#[tool_router]
impl Reviewer {
    /// Ask the writer about pending changes in this document.
    #[tool]
    async fn review(
        &self,
        context: RequestContext<RoleServer>,
        RequestState(state): RequestState,
        InputResponses(responses): InputResponses,
    ) -> result::Result<CallToolResponse, ErrorData> {
        let mut pending = self.0.lock().unwrap();
        if !context
            .client_capabilities()
            .and_then(|c| c.elicitation)
            .is_some_and(|e| e.supports_form())
            || state != pending.state
            || pending.items.is_empty()
        {
            return Err(invalid());
        }
        match (state, responses) {
            (None, None) => (),
            (Some(_), Some(answers)) if answers.len() == 1 => {
                pending.answer(Answer::parse(&answers, "review").ok_or_else(invalid)?)?;
            }
            _ => return Err(invalid()),
        }
        if pending.items.is_empty() {
            return Ok(CallToolResult::success(vec![]).into());
        }
        let options = |fixes_only: bool| {
            let ids: Vec<_> = pending
                .items
                .iter()
                .filter(|(_, fix)| !fixes_only || **fix)
                .map(|(id, _)| id.clone())
                .collect();
            EnumSchema::builder(ids).multiselect().build()
        };
        let mut schema =
            ElicitationSchema::builder().optional_enum_schema("declined", options(false));
        if pending.items.values().any(|fix| *fix) {
            schema = schema.optional_enum_schema("accepted", options(true));
        }
        let form = ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: "Review the marked changes in this document.".into(),
            requested_schema: schema.build().map_err(|_| invalid())?,
        };
        pending.state = Some(Uuid::new_v4().to_string());
        let request = InputRequest::Elicitation(ElicitRequest::new(form));
        Ok(InputRequiredResult::new(
            Some([("review".into(), request)].into()),
            pending.state.clone(),
        )
        .into())
    }
}

#[tool_handler]
impl ServerHandler for Reviewer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(VERSION)
    }
}

/// One private duplex pair per active form, with no listener or worker thread.
/// Keeping the pair gives every partial response a fresh rmcp request ID.
pub struct ReviewBatch {
    client: RunningService<RoleClient, ClientConfig>,
    server: RunningService<RoleServer, Reviewer>,
    runtime: Runtime,
    state: Option<String>,
}

impl ReviewBatch {
    pub fn open(items: impl Iterator<Item = (usize, bool)>) -> io::Result<Self> {
        let items = items.map(|(id, fix)| (id.to_string(), fix)).collect();
        let server = Reviewer(Mutex::new(Pending { items, state: None }));
        let mut config = client_config();
        config.capabilities.elicitation =
            Some(ElicitationCapability::new().with_form(Default::default()));
        let runtime = Builder::new_current_thread().enable_time().build()?;
        let (a, b) = duplex(8192);
        let (client, first, server) = runtime.block_on(async {
            let peer = ServerPeerInfo::new(VERSION, server.get_info().capabilities);
            let client = serve_directly(config, a, Some(peer));
            let (first, server) =
                join!(client.call_tool_once(CallToolRequestParams::new("review")), server.serve(b));
            (client, first, server)
        });
        Ok(Self {
            client,
            server: server.map_err(Error::other)?,
            runtime,
            state: Self::continuation(first.map_err(Error::other)?)?,
        })
    }

    fn continuation(response: CallToolResponse) -> io::Result<Option<String>> {
        Ok(match response {
            CallToolResponse::Complete(result) if result.is_error != Some(true) => None,
            CallToolResponse::InputRequired(input)
                if matches!(
                    input.input_requests.as_ref().and_then(|r| r.get("review")),
                    Some(InputRequest::Elicitation(request)) if matches!(request.params, ElicitRequestParams::FormElicitationParams { .. })
                ) =>
            {
                Some(input.request_state.ok_or(ErrorKind::InvalidData)?)
            }
            _ => return Err(ErrorKind::InvalidData.into()),
        })
    }

    fn call(&mut self, answer: impl Serialize) -> io::Result<()> {
        let call = CallToolRequestParams::new("review")
            .with_request_state(self.state.clone().ok_or(ErrorKind::InvalidInput)?)
            .with_input_responses([("review".into(), to_value(answer)?)].into());
        let result = self
            .runtime
            .block_on(self.client.call_tool_once(call))
            .map_err(Error::other)?;
        self.state = Self::continuation(result)?;
        Ok(())
    }

    pub fn decide(
        &mut self,
        item: usize,
        accept: bool,
        live: impl Iterator<Item = usize>,
    ) -> io::Result<()> {
        // Editing a marked range invalidates a suggestion without declining it.
        let live: HashSet<_> = live.map(|id| id.to_string()).collect();
        self.server
            .service()
            .0
            .lock()
            .unwrap()
            .items
            .retain(|id, _| live.contains(id));
        let mut selection = Selection::default();
        if accept {
            selection.accepted.push(item.to_string());
        } else {
            selection.declined.push(item.to_string());
        }
        self.call(Answer::Accept(selection))
    }

    pub fn cancel(mut self) -> io::Result<()> {
        self.call(Answer::<Selection>::Cancel)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::io::Result;
    #[cfg(test)]
    use std::mem::replace;

    use serde_json::json;

    use super::*;

    #[test]
    fn partial_answers_rotate_state_without_consuming_unanswered_items() -> Result<()> {
        let mut batch =
            ReviewBatch::open([(8, true), (3, false), (11, true), (15, true)].into_iter())?;
        let first = batch.state.clone();
        assert!(batch.call(json!({"action":"cancel","content":null})).is_err());
        for content in [
            json!({}),
            json!([["8"], []]),
            json!({"accepted":["8"],"declined":["8"]}),
            json!({"accepted":["8","8"],"declined":[]}),
            json!({"accepted":["3"],"declined":[]}),
            json!({"accepted":[],"declined":["99"]}),
        ] {
            assert!(batch.call(json!({"action":"accept","content":content})).is_err());
            assert_eq!(batch.state, first);
        }
        batch.call(json!({"action":"accept","content":{"accepted":["8"],"declined":["3"]}}))?;
        assert_ne!(first, batch.state);
        let current = replace(&mut batch.state, first);
        assert!(batch.call(json!({"action":"cancel"})).is_err());
        batch.state = current;
        assert!(batch.decide(8, true, [8, 11, 15].into_iter()).is_err());
        batch.decide(15, false, [11, 15].into_iter())?;
        assert!(batch.state.is_some());
        batch.cancel()
    }

    #[test]
    fn diagnostic_only_form_can_decline_without_a_fix() -> Result<()> {
        let mut batch = ReviewBatch::open([(9, false)].into_iter())?;
        assert!(batch.decide(9, true, [9].into_iter()).is_err());
        batch.decide(9, false, [9].into_iter())?;
        assert!(batch.state.is_none());
        Ok(())
    }

    #[test]
    fn invalidation_is_not_a_decision() -> Result<()> {
        let mut batch = ReviewBatch::open([(0, true), (1, false)].into_iter())?;
        batch.decide(1, false, [1].into_iter())?;
        assert!(batch.state.is_none());
        assert!(batch.cancel().is_err());
        Ok(())
    }
}
