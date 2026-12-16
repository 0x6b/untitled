use super::{
    Action, Document, Lines, ToolResult,
    lines::{TextPage, excerpt},
    tools::*,
};
use imara_diff::{Algorithm, BasicLineDiffPrinter, Diff, InternedInput};
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::HashSet;
use untitled_core::editor::archive::{self, Kind};

const UNAVAILABLE: &str = "Document or revision unavailable";
const PAGE: usize = 20;

#[derive(Serialize, JsonSchema)]
pub(super) struct DocumentInfo {
    document_id: String,
    title: String,
    #[schemars(with = "String")]
    kind: Kind,
    current: Option<i64>,
    closed: bool,
    active: bool,
    updated_at: Option<i64>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct HistoryHit {
    document_id: String,
    title: String,
    #[schemars(with = "String")]
    kind: Kind,
    revision: i64,
    updated_at: i64,
    line: usize,
    excerpt: String,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct RevisionInfo {
    revision: i64,
    parent: i64,
    updated_at: i64,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct RevisionDiff {
    diff: String,
    truncated: bool,
}

impl<T> Page<T> {
    fn new(mut results: Vec<T>, cursor: usize, limit: usize) -> Self {
        let next_cursor = (results.len() > limit).then(|| cursor + limit);
        results.truncate(limit);
        Self {
            results,
            next_cursor,
        }
    }

    fn from_rows(rows: impl Iterator<Item = T>, cursor: Option<usize>) -> Self {
        let cursor = cursor.unwrap_or_default();
        Self::new(rows.skip(cursor).take(PAGE + 1).collect(), cursor, PAGE)
    }
}

fn midnight(date: Option<String>) -> ToolResult<Option<i64>> {
    let Some(date) = date else { return Ok(None) };
    if date.len() != 10 {
        return Err("Expected YYYY-MM-DD");
    }
    format!("{date}T00:00:00Z")
        .parse::<jiff::Timestamp>()
        .map(|t| Some(t.as_millisecond()))
        .map_err(|_| "Invalid UTC date")
}

fn kinds(filter: Option<Vec<Kind>>) -> ToolResult<Vec<Kind>> {
    match filter {
        None => Ok(vec![Kind::Saved, Kind::Scratch]),
        Some(kinds) if (1..=3).contains(&kinds.len()) => Ok(kinds),
        _ => Err("Use null or a list of saved, scratch, ghosttext"),
    }
}

impl Document {
    pub(super) fn search_history(&self, args: SearchHistory) -> ToolResult<Page<HistoryHit>> {
        let kinds = kinds(args.kinds)?;
        let query = args.query.as_str();
        if query.is_empty() {
            return Err("Missing query");
        }
        let since = midnight(args.since)?.unwrap_or(i64::MIN);
        let until = midnight(args.until)?.map_or(i64::MAX, |t| t + 86_400_000);
        if since >= until {
            return Err("Invalid date range");
        }
        let cursor = args.cursor.unwrap_or_default();
        let mut results = Vec::new();
        let mut skip = cursor;
        for doc in archive::documents(&self.history).map_err(|_| UNAVAILABLE)? {
            if !kinds.contains(&doc.kind)
                || args.document_id.as_ref().is_some_and(|id| id != &doc.id)
            {
                continue;
            }
            let mut seen = HashSet::new();
            archive::visit(&self.history, &doc.id, |revision, updated_at, text| {
                if !(since..until).contains(&updated_at) {
                    return true;
                }
                for (index, line) in text.lines().enumerate() {
                    let Some(at) = line.find(query) else { continue };
                    if seen.contains(line) {
                        continue;
                    }
                    seen.insert(line.to_owned());
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    results.push(HistoryHit {
                        document_id: doc.id.clone(),
                        title: doc.title.clone(),
                        kind: doc.kind,
                        revision,
                        updated_at,
                        line: index + 1,
                        excerpt: excerpt(line, at, query.len()).into(),
                    });
                    if results.len() > PAGE {
                        return false;
                    }
                }
                true
            })
            .map_err(|_| UNAVAILABLE)?;
            if results.len() > PAGE {
                break;
            }
        }
        Ok(Page::new(results, cursor, PAGE))
    }

    pub(super) fn list_documents(&self, args: Cursor) -> ToolResult<Page<DocumentInfo>> {
        let docs = archive::documents(&self.history).map_err(|_| UNAVAILABLE)?;
        let open = self.tabs.iter().map(|(id, tab)| {
            let saved = docs.iter().find(|d| &d.id == id);
            DocumentInfo {
                document_id: id.clone(),
                title: tab.title.clone(),
                kind: tab.kind,
                current: saved.map(|d| d.current),
                closed: false,
                active: self.current.as_ref() == Some(id),
                updated_at: saved.map(|d| d.updated_at),
            }
        });
        let closed = docs
            .iter()
            .filter(|d| !self.tabs.contains_key(&d.id))
            .map(|d| DocumentInfo {
                document_id: d.id.clone(),
                title: d.title.clone(),
                kind: d.kind,
                current: Some(d.current),
                closed: true,
                active: false,
                updated_at: Some(d.updated_at),
            });
        Ok(Page::from_rows(open.chain(closed), args.cursor))
    }

    pub(super) fn list_revisions(&self, args: ListRevisions) -> ToolResult<Page<RevisionInfo>> {
        let id = args
            .document_id
            .as_ref()
            .or(self.current.as_ref())
            .ok_or(UNAVAILABLE)?;
        let rows = archive::revisions(&self.history, id).map_err(|_| UNAVAILABLE)?;
        Ok(Page::from_rows(
            rows.into_iter()
                .map(|(revision, parent, updated_at)| RevisionInfo {
                    revision,
                    parent,
                    updated_at,
                }),
            args.cursor,
        ))
    }

    fn revision(&self, id: Option<&str>, revision: i64) -> ToolResult<String> {
        let id = id.or(self.current.as_deref()).ok_or(UNAVAILABLE)?;
        archive::read(&self.history, id, revision).map_err(|_| UNAVAILABLE)
    }

    pub(super) fn read_revision(&self, args: ReadRevision) -> ToolResult<TextPage> {
        let text = self.revision(args.document_id.as_deref(), args.revision)?;
        Lines::new(&text).read(args.start_line, args.end_line)
    }

    pub(super) fn diff_revisions(&self, args: DiffRevisions) -> ToolResult<RevisionDiff> {
        let id = args.document_id.as_deref();
        let before = self.revision(id, args.from)?;
        let after = self.revision(id, args.to)?;
        let input = InternedInput::new(before.as_str(), after.as_str());
        let mut diff = Diff::compute(Algorithm::Histogram, &input);
        diff.postprocess_lines(&input);
        let mut diff = diff
            .unified_diff(
                &BasicLineDiffPrinter(&input.interner),
                Default::default(),
                &input,
            )
            .to_string();
        let end = diff.floor_char_boundary(32 * 1024);
        let truncated = end < diff.len();
        diff.truncate(end);
        Ok(RevisionDiff { diff, truncated })
    }

    pub(super) fn restore_revision(&self, args: RestoreRevision) -> ToolResult<Action> {
        Ok(Action::Scratch(
            self.revision(args.document_id.as_deref(), args.revision)?,
        ))
    }

    pub(super) fn open_document(&self, args: OpenDocument) -> ToolResult<Action> {
        let doc = archive::documents(&self.history)
            .map_err(|_| UNAVAILABLE)?
            .into_iter()
            .find(|d| d.id == args.document_id)
            .ok_or(UNAVAILABLE)?;
        if doc.kind == Kind::GhostText {
            return Ok(Action::Scratch(self.revision(Some(&doc.id), doc.current)?));
        }
        Ok(Action::Open(doc.id))
    }
}
