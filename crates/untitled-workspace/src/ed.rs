use std::{
    io::{ErrorKind, Result},
    ops::Range,
};

use serde::{Deserialize, Serialize};

use super::RepositoryReply;

pub type EdSkill = (String, String, Option<String>);
pub type EdRow = (i64, i64, String, String);

/// The existing MCP result shapes have no discriminator. An empty list decodes
/// as a page; the originating skills request disambiguates it. Null confirms a
/// decision or stop, or means no title was suggested.
#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum EdReply {
    Update(Box<EdUpdate>),
    Page(Vec<EdRow>),
    Skills(Vec<EdSkill>),
    Title(String),
    Empty,
}

pub enum AssistantReply {
    Ed(EdReply),
    Repository(RepositoryReply),
}

impl AssistantReply {
    pub fn ed(self) -> Result<EdReply> {
        match self {
            Self::Ed(reply) => Ok(reply),
            Self::Repository(_) => Err(ErrorKind::InvalidData.into()),
        }
    }

    pub fn repository(self) -> Result<RepositoryReply> {
        match self {
            Self::Repository(reply) => Ok(reply),
            Self::Ed(_) => Err(ErrorKind::InvalidData.into()),
        }
    }
}

/// Stream and history replies. An absent proposal list is distinct from an empty one.
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct EdUpdate {
    pub delta: String,
    pub done: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<Vec<(String, String)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<[i64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<EdRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial: Option<EdPartialReview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<EdFileReview>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<EdSuggestion>>,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub struct EdFileReview {
    pub path: String,
    pub digest: String,
    pub item: usize,
    #[serde(flatten)]
    pub change: EdSuggestion,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub struct EdSuggestion {
    /// Assigned by the reviewer from the original list position or file item.
    #[serde(skip)]
    pub item: usize,
    pub reason: String,
    pub edits: Vec<(Range<usize>, String)>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct EdPartialReview {
    pub digest: String,
    pub changes: Vec<EdSuggestion>,
    pub decisions: Vec<Option<bool>>,
    pub originals: Vec<String>,
}

#[test]
fn ed_replies_preserve_untagged_wire_shapes() {
    for wire in [
        r#"{"delta":"春","done":false,"offset":3}"#,
        r#"{"delta":"","done":true,"changes":[]}"#,
        r#"{"delta":"","done":true,"files":[{"path":"a.md","digest":"abc","item":2,"reason":"edit","edits":[]}]}"#,
        r#"[[17,1,"春","夏"]]"#,
        r#"[["season","Choose season",null]]"#,
        r#""春""#,
        "[]",
        "null",
    ] {
        let reply: EdReply = serde_json::from_str(wire).unwrap();
        assert_eq!(serde_json::to_string(&reply).unwrap(), wire);
    }
    assert!(serde_json::from_str::<EdReply>(r#"{"delta":"missing done"}"#).is_err());
}
