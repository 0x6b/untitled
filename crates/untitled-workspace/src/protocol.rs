use rmcp::model::{ClientConfig, Implementation, InputResponses, ProtocolVersion};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", content = "content", rename_all = "lowercase")]
pub(super) enum Answer<T> {
    Accept(T),
    Decline,
    Cancel,
}

impl<T: DeserializeOwned> Answer<T> {
    pub(super) fn parse(responses: &InputResponses, key: &str) -> Option<Self> {
        let response = responses.get(key)?;
        // Serde also accepts null for unit variants and arrays for structs.
        // MCP form content must be an object or be omitted entirely.
        response.get("action")?.as_str()?;
        if response.get("content").is_some_and(|content| !content.is_object()) {
            return None;
        }
        Self::deserialize(response).ok()
    }
}

pub(super) const VERSION: ProtocolVersion = ProtocolVersion::V_2026_07_28;

pub(super) fn info() -> Implementation {
    Implementation::new("untitled", env!("CARGO_PKG_VERSION"))
}

pub(super) fn client_config() -> ClientConfig {
    ClientConfig::new(Default::default(), info()).with_protocol_version(VERSION)
}

// rmcp drops standalone notifications before the first request. Acknowledge
// invalidations as an extension request on their own authenticated stream.
pub(super) const CHANGED: &str = "untitled/workspace_changed";
