use std::{collections::BTreeMap, ops::Range, time::SystemTime};

use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
pub struct CommitReceipt {
    pub confirmed: bool,
    pub pending: bool,
}

#[derive(Debug, Deserialize)]
pub struct Moved {
    pub base: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Listing {
    pub id: String,
    pub name: String,
    pub recent: bool,
    pub root: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectText {
    pub text: String,
    pub base: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ExplorerMetadata {
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub changed: bool,
    pub staged: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ExplorerTree {
    pub paths: Vec<String>,
    pub metadata: BTreeMap<String, ExplorerMetadata>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct VersionPage {
    pub rows: Vec<VersionRow>,
    pub more: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct VersionRow {
    pub path: String,
    pub id: String,
    pub label: String,
    pub summary: String,
    pub time: i64,
    pub blob: Option<Vec<u8>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Text {
    pub text: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct RemotePage {
    pub hits: Vec<RemoteHit>,
    pub more: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RemoteHit {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub snippet: String,
    pub highlight: Range<usize>,
    pub preview: String,
    pub focus: usize,
}

#[derive(Debug, Serialize)]
pub struct RepositoryReply {
    pub display: String,
    #[serde(skip_serializing)]
    pub token: Option<String>,
}
