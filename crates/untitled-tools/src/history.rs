use std::{cmp::Reverse, collections::HashSet, slice::from_ref};

use imara_diff::{Algorithm, BasicLineDiffPrinter, Diff, InternedInput};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::from_slice;
use untitled_core::editor::{
    Editor,
    archive::{Entry, Kind, describe, read, revisions, visit},
};
use untitled_core::uri::Uri;
use untitled_store::chat::{self, Role, Store, context, review_detail, search, search_lineage};

use super::{
    Action, Document, ToolResult,
    lines::{Lines, TextPage, excerpt},
    tools::*,
};

const UNAVAILABLE: &str = "Document or revision unavailable";
const PAGE: usize = 20;

#[derive(Serialize, JsonSchema)]
pub(super) struct ResearchInfo {
    research_id: i64,
    generation: i64,
    position: i64,
    attempt: i64,
    task: String,
    start: i64,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct ResearchReport {
    task: String,
    report: String,
    sources: Vec<String>,
    citations: Vec<Citation>,
    next_cursor: Option<i64>,
}

#[derive(Serialize, JsonSchema)]
struct Citation {
    url: String,
    title: String,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct ConversationPage {
    conversation_id: i64,
    side_conversation: bool,
    messages: Vec<PastMessage>,
}

#[derive(Serialize, JsonSchema)]
struct PastMessage {
    position: i64,
    review_item: Option<i64>,
    decision: Option<String>,
    #[schemars(with = "String")]
    role: Role,
    text: String,
    next_cursor: Option<i64>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct ConversationHit {
    uri: Option<String>,
    conversation_id: i64,
    side_conversation: bool,
    review_item: Option<i64>,
    decision: Option<String>,
    generation: Option<i64>,
    position: i64,
    #[schemars(with = "String")]
    role: Role,
    excerpt: String,
    truncated: bool,
}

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
    uri: String,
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
        Self { results, next_cursor }
    }

    pub(super) fn from_rows(rows: impl Iterator<Item = T>, cursor: Option<usize>) -> Self {
        let cursor = cursor.unwrap_or_default();
        Self::new(rows.skip(cursor).take(PAGE + 1).collect(), cursor, PAGE)
    }
}

fn midnight(date: Option<&str>) -> ToolResult<Option<i64>> {
    let Some(date) = date else { return Ok(None) };
    if date.len() != 10 {
        return Err("Expected YYYY-MM-DD");
    }
    format!("{date}T00:00:00Z")
        .parse::<Timestamp>()
        .map(|t| Some(t.as_millisecond()))
        .map_err(|_| "Invalid UTC date")
}

fn kinds(filter: Option<&[Kind]>) -> ToolResult<&[Kind]> {
    match filter {
        None => Ok(&[Kind::Saved, Kind::Scratch]),
        Some(kinds) if (1..=3).contains(&kinds.len()) => Ok(kinds),
        _ => Err("Use null or a list of saved, scratch, ghosttext"),
    }
}

impl Document {
    fn documents(&self) -> ToolResult<Vec<Entry>> {
        // A closed tab has no live workspace. Only a saved path still visible
        // in the Project can establish membership; never infer it from a title.
        let paths = self.project.as_ref().map(|p| p.files().collect::<HashSet<_>>());
        let entries = untitled_store::documents(&self.history, |doc| {
            let open = self.current.as_ref() == Some(&doc.id) || self.tabs.contains_key(&doc.id);
            if !open && paths.is_none() {
                return Ok(None);
            }
            let editor: Editor = from_slice(&doc.state)?;
            let (kind, title) = describe(&editor);
            if !open
                && !(kind == Kind::Saved
                    && paths.as_ref().is_some_and(|p| p.contains(&editor.path)))
            {
                return Ok(None);
            }
            Ok(Some(Entry {
                id: doc.id,
                title,
                kind,
                current: doc.current,
                updated_at: doc.updated_at,
                closed: !open,
            }))
        })
        .map_err(|_| UNAVAILABLE)?;
        let mut docs: Vec<_> = entries.into_iter().flatten().collect();
        docs.sort_by_key(|d| Reverse(d.updated_at));
        Ok(docs)
    }

    fn check_document(&self, id: &str) -> ToolResult<()> {
        if self.current.as_deref() == Some(id)
            || self.tabs.contains_key(id)
            || (self.project.is_some() && self.documents()?.iter().any(|doc| doc.id == id))
        {
            Ok(())
        } else {
            Err(UNAVAILABLE)
        }
    }

    pub(super) fn search_history(&self, args: &SearchHistory) -> ToolResult<Page<HistoryHit>> {
        let kinds = kinds(args.kinds.as_deref())?;
        let query = args.query.as_str();
        if query.is_empty() {
            return Err("Missing query");
        }
        let since = midnight(args.since.as_deref())?.unwrap_or(i64::MIN);
        let until = midnight(args.until.as_deref())?.map_or(i64::MAX, |t| t + 86_400_000);
        if since >= until {
            return Err("Invalid date range");
        }
        let cursor = args.cursor.unwrap_or_default();
        let mut results = Vec::new();
        let mut skip = cursor;
        for doc in self.documents()? {
            if !kinds.contains(&doc.kind)
                || args.document_id.as_ref().is_some_and(|id| id != &doc.id)
            {
                continue;
            }
            let mut seen = HashSet::new();
            visit(&self.history, &doc.id, |revision, updated_at, text| {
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
                    let base = Uri::Doc(doc.id.clone(), Some(revision));
                    results.push(HistoryHit {
                        uri: Uri::Lines(Box::new(base), index + 1, index + 1).to_string(),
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

    fn research_scope(&self) -> ToolResult<Option<&str>> {
        if self.chat_scope.is_none() && !self.legacy_chat {
            return Err("No conversation scope");
        }
        Ok(self.chat_scope.as_deref())
    }

    pub(super) fn list_research(&self, args: &Cursor) -> ToolResult<Page<ResearchInfo>> {
        let cursor = args.cursor.unwrap_or_default();
        let rows = chat::list_research(
            &self.history,
            self.thread,
            self.research_scope()?,
            cursor.try_into().map_err(|_| "Invalid cursor")?,
            PAGE as i64 + 1,
        )
        .map_err(|_| "Cannot list saved research")?
        .into_iter()
        .map(|r| ResearchInfo {
            research_id: r.research_id,
            generation: r.generation,
            position: r.position,
            attempt: r.attempt,
            task: r.task,
            start: r.start,
        })
        .collect();
        Ok(Page::new(rows, cursor, PAGE))
    }

    pub(super) fn read_research(&self, args: &ReadResearch) -> ToolResult<ResearchReport> {
        const SIZE: i64 = 8192;
        const MISSING: &str = "Saved report unavailable; use list_research for available IDs";
        let cursor = args.cursor.unwrap_or_default();
        if cursor < 0 || args.research_id < 1 {
            return Err("Expected a positive research_id and a nonnegative cursor");
        }
        let page = chat::read_research(
            &self.history,
            self.thread,
            self.research_scope()?,
            args.research_id,
            cursor,
            SIZE,
        )
        .map_err(|_| MISSING)?
        .ok_or(MISSING)?;
        Ok(ResearchReport {
            task: page.task,
            report: page.report,
            sources: page.sources,
            citations: page
                .citations
                .into_iter()
                .map(|c| Citation { url: c.url, title: c.title })
                .collect(),
            next_cursor: page.truncated.then(|| cursor + SIZE),
        })
    }

    // Handoffs inherit the parent's immutable document key. Check it even
    // for direct reads that did not come from search_conversations.
    fn check_chat(&self, id: i64) -> ToolResult<()> {
        let path = chat::path(&self.history);
        if (self.chat_scope.is_some() || self.legacy_chat)
            && path.is_file()
            && Store::open(&path)
                .and_then(|store| store.load(id))
                .is_ok_and(|thread| thread.document == self.chat_scope)
        {
            Ok(())
        } else {
            Err("Conversation unavailable")
        }
    }

    pub(super) fn search_conversations(
        &self,
        args: &SearchConversations,
    ) -> ToolResult<Page<ConversationHit>> {
        let query = args.query.as_str();
        check_search_query(query)?;
        let cursor = args.cursor.unwrap_or_default();
        if cursor < 0 {
            return Err("Invalid cursor");
        }
        const LIMIT: usize = 10;
        let rows = if matches!(args.scope, Scope::Lineage) {
            self.check_chat(self.thread)?;
            search_lineage(&self.history, self.thread, query, cursor, LIMIT as i64 + 1)
        } else {
            let scope = self.chat_scope.as_ref().ok_or("No conversation scope")?;
            let kinds = kinds(args.kinds.as_deref())?;
            if self.project.is_none()
                && !self.tabs.get(scope).is_some_and(|t| kinds.contains(&t.kind))
            {
                return Ok(Page::new(Vec::new(), 0, LIMIT));
            }
            search(&self.history, self.thread, from_ref(scope), query, cursor, LIMIT as i64 + 1)
        }
        .map_err(|_| "Cannot search past chats")?
        .into_iter()
        .map(|row| ConversationHit {
            uri: row.generation.is_none().then(|| {
                Uri::Chat(row.conversation_id, Some(row.position as usize)).to_string()
            }),
            conversation_id: row.conversation_id,
            side_conversation: row.side_conversation,
            review_item: row.review_item,
            decision: row.decision,
            generation: row.generation,
            position: row.position,
            role: row.role,
            excerpt: row.text,
            truncated: row.truncated,
        })
        .collect();
        Ok(Page::new(rows, cursor as usize, LIMIT))
    }

    pub(super) fn read_conversation(
        &self,
        args: &ReadConversation,
    ) -> ToolResult<ConversationPage> {
        let id = args.conversation_id;
        let lineage = args.lineage.unwrap_or_default().then_some(self.thread);
        if id <= 0 || (id == self.thread && lineage.is_none()) {
            return Err("Expected a past conversation ID");
        }
        if args.position < 0 {
            return Err("Invalid position");
        }
        if !(0..=5).contains(&args.context) {
            return Err("Expected context from 0 to 5");
        }
        let cursor = args.cursor.unwrap_or_default();
        if cursor < 0 {
            return Err("Invalid cursor");
        }
        const SIZE: i64 = 8192;
        const MISSING: &str = "Past message unavailable; search_conversations again";
        self.check_chat(id)?;
        let radius = if cursor == 0 { args.context } else { 0 };
        let rows = if let Some(item) = args.review_item {
            if lineage.is_none() || item < 1 {
                return Err("Use lineage: true and a positive review_item");
            }
            review_detail(&self.history, self.thread, id, args.position, item, cursor, SIZE)
        } else {
            context(&self.history, lineage, id, args.position, radius, cursor, SIZE)
        }
        .map_err(|_| MISSING)?;
        if !rows.iter().any(|row| row.position == args.position) {
            return Err(MISSING);
        }
        let side_conversation = rows[0].side_conversation;
        let messages = rows
            .into_iter()
            .map(|row| PastMessage {
                position: row.position,
                review_item: row.review_item,
                decision: row.decision,
                role: row.role,
                text: row.text,
                next_cursor: row.truncated.then(|| cursor + SIZE),
            })
            .collect();
        Ok(ConversationPage { conversation_id: id, side_conversation, messages })
    }

    pub(super) fn list_documents(&self, args: &Cursor) -> ToolResult<Page<DocumentInfo>> {
        let docs = self.documents()?;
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

    pub(super) fn list_revisions(&self, args: &ListRevisions) -> ToolResult<Page<RevisionInfo>> {
        let id = args
            .document_id
            .as_ref()
            .or(self.current.as_ref())
            .ok_or(UNAVAILABLE)?;
        self.check_document(id)?;
        let rows = revisions(&self.history, id).map_err(|_| UNAVAILABLE)?;
        Ok(Page::from_rows(
            rows.into_iter().map(|(revision, parent, updated_at)| RevisionInfo {
                revision,
                parent,
                updated_at,
            }),
            args.cursor,
        ))
    }

    fn revision(&self, id: Option<&str>, revision: i64) -> ToolResult<String> {
        let id = id.or(self.current.as_deref()).ok_or(UNAVAILABLE)?;
        self.check_document(id)?;
        read(&self.history, id, revision).map_err(|_| UNAVAILABLE)
    }

    pub(super) fn read_revision(&self, args: &ReadRevision) -> ToolResult<TextPage> {
        let text = self.revision(args.document_id.as_deref(), args.revision)?;
        Lines::new(&text).read(args.start_line, args.end_line)
    }

    pub(super) fn diff_revisions(&self, args: &DiffRevisions) -> ToolResult<RevisionDiff> {
        let id = args.document_id.as_deref();
        let before = self.revision(id, args.from)?;
        let after = self.revision(id, args.to)?;
        let input = InternedInput::new(before.as_str(), after.as_str());
        let mut diff = Diff::compute(Algorithm::Histogram, &input);
        diff.postprocess_lines(&input);
        let mut diff = diff
            .unified_diff(&BasicLineDiffPrinter(&input.interner), Default::default(), &input)
            .to_string();
        let end = diff.floor_char_boundary(32 * 1024);
        let truncated = end < diff.len();
        diff.truncate(end);
        Ok(RevisionDiff { diff, truncated })
    }

    pub(super) fn restore_revision(
        &self,
        RestoreRevision { document_id, revision }: RestoreRevision,
    ) -> ToolResult<Action> {
        Ok(Action::Scratch(self.revision(document_id.as_deref(), revision)?))
    }

    pub(super) fn open_document(&self, args: OpenDocument) -> ToolResult<Action> {
        let doc = self
            .documents()?
            .into_iter()
            .find(|d| d.id == args.document_id)
            .ok_or(UNAVAILABLE)?;
        if doc.kind == Kind::GhostText {
            return Ok(Action::Scratch(self.revision(Some(&doc.id), doc.current)?));
        }
        Ok(Action::Open(args.document_id))
    }
}
