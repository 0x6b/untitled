use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::replica::History;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Drafts {
    pub drafts: BTreeMap<Uuid, History>,
    pub retired: BTreeMap<String, Vec<Uuid>>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged, try_from = "ScratchFields")]
pub enum ScratchReply {
    Changed { changed: bool },
    Delta { digest: String, drafts: Drafts },
}

// Decode the graph once rather than buffering all nodes to try each variant.
#[derive(Deserialize)]
struct ScratchFields {
    changed: Option<bool>,
    digest: Option<String>,
    drafts: Option<Drafts>,
}

impl TryFrom<ScratchFields> for ScratchReply {
    type Error = &'static str;
    fn try_from(fields: ScratchFields) -> Result<Self, Self::Error> {
        match (fields.changed, fields.digest, fields.drafts) {
            (Some(true), None, None) => Ok(Self::Changed { changed: true }),
            (None, Some(digest), Some(drafts)) => Ok(Self::Delta { digest, drafts }),
            _ => Err("Invalid Scratch response"),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Document {
    pub text: String,
    pub base: String,
    pub history: History,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HistoryAck {
    File(Vec<Uuid>),
    Draft { base: String, heads: Vec<Uuid> },
}
