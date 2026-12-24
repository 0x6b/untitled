mod markdown;
mod process;
#[cfg(test)]
mod tests;

use std::{
    collections::BTreeMap,
    ops::Range,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use globset::{GlobBuilder, GlobMatcher};
use imara_diff::{Algorithm, Diff, InternedInput};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::json;
use serde_json::{Value, to_string, to_value};
use unicode_segmentation::GraphemeCursor;

use super::{
    Action, Document, Failure, ProjectEdits, ProposedEdit, Receipt, ToolResult, collect_changes,
};
pub use process::worker;

const TIMEOUT: Duration = Duration::from_secs(30);
const READ_LIMIT: usize = 16 * 1024 * 1024;
const OUTPUT_LIMIT: usize = 32 * 1024;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Javascript {
    code: String,
    /// null for analysis, [] for edits in the current tab or its selections, or relative globs for explicitly requested Project edits only.
    targets: Option<Vec<String>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
enum Topic {
    Ranges,
    Markdown,
    Project,
    Review,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reference {
    #[schemars(length(min = 1, max = 4))]
    topics: Vec<Topic>,
}

#[derive(Default, Serialize)]
pub(crate) struct ApiReference {
    #[serde(skip_serializing_if = "Option::is_none")]
    ranges: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    types: Option<markdown::Types>,
    #[serde(skip_serializing_if = "Option::is_none")]
    markdown: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review: Option<&'static str>,
}

impl Reference {
    pub(crate) fn read(self) -> ApiReference {
        let mut result = ApiReference::default();
        for topic in self.topics {
            match topic {
                Topic::Ranges => result.ranges = Some(include_str!("javascript/ranges.d.ts")),
                Topic::Markdown => {
                    result.types = Some(markdown::types());
                    result.markdown = Some(markdown::reference());
                }
                Topic::Project => result.project = Some(include_str!("javascript/project.d.ts")),
                Topic::Review => result.review = Some(include_str!("javascript/review.d.ts")),
            }
        }
        result
    }
}

#[derive(Deserialize)]
struct Edit {
    key: Option<String>,
    start: usize,
    end: usize,
    text: String,
    reason: String,
    group: Option<u32>,
}

#[derive(Serialize)]
struct Input<'a> {
    code: String,
    path: Option<&'a str>,
    selections: Vec<[usize; 2]>,
    types: markdown::Types,
    project: bool,
}

#[derive(Deserialize)]
struct Output {
    result: Value,
    edits: Vec<Edit>,
}

#[derive(Serialize)]
struct ScriptResult<'a> {
    result: Value,
    read: Vec<&'a str>,
    proposed: ProposalCounts,
}

#[derive(Serialize)]
struct ProposalCounts {
    files: usize,
    edits: usize,
    change_sets: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Request {
    Glob(String),
    Read(Option<String>),
}

fn glob(pattern: &str) -> ToolResult<GlobMatcher> {
    if pattern.len() > 512 {
        return Err("Glob too long");
    }
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|_| "Invalid Project glob")
}

// The worker never supplies a filesystem path to open. Resolve its keys only
// against the Project walk, and retain the same snapshots for later tools.
struct Sources<'a> {
    doc: &'a mut Document,
    files: BTreeMap<String, PathBuf>,
    read: BTreeMap<Option<String>, Arc<String>>,
    remaining: usize,
}

impl Sources<'_> {
    fn request(&mut self, args: Request, deadline: Instant) -> ToolResult<String> {
        let key = match args {
            Request::Read(key) => key,
            Request::Glob(pattern) => return self.glob_paths(&pattern, deadline),
        };
        let text = if let Some(name) = key.as_deref() {
            let project = self.doc.project.as_mut().ok_or("No active Project")?;
            if let Some(path) = self.files.get(name) {
                project.open[path].clone()
            } else {
                let path = project
                    .files()
                    .find(|p| relative(&project.root, p).as_deref() == Some(name))
                    .ok_or("Project file unavailable")?;
                let text = project.text(&path).ok_or("Project text unavailable")?;
                self.remaining =
                    self.remaining.checked_sub(text.len()).ok_or("Read limit exceeded (16 MiB)")?;
                project.open.insert(path.clone(), text.clone());
                self.files.insert(name.into(), path);
                text
            }
        } else {
            let text = self.doc.active.text.clone();
            self.remaining =
                self.remaining.checked_sub(text.len()).ok_or("Read limit exceeded (16 MiB)")?;
            text
        };
        self.read.insert(key, text.clone());
        Ok(to_string(text.as_str()).unwrap())
    }

    fn glob_paths(&mut self, pattern: &str, deadline: Instant) -> ToolResult<String> {
        let matcher = glob(pattern)?;
        let project = self.doc.project.as_mut().ok_or("No active Project")?;
        let mut paths = Vec::new();
        let mut snapshots = Vec::new();
        for file in project.files() {
            if Instant::now() >= deadline {
                return Err("JavaScript timed out");
            }
            let key = relative(&project.root, &file).unwrap();
            if matcher.is_match(&key)
                && let Some(text) = project.text(&file)
            {
                if paths.len() >= 4096 {
                    return Err("Too many Project files; narrow the glob");
                }
                if !self.files.contains_key(&key) {
                    self.remaining = self
                        .remaining
                        .checked_sub(text.len())
                        .ok_or("Read limit exceeded (16 MiB); narrow the glob")?;
                    snapshots.push((file.clone(), text));
                }
                self.files.insert(key.clone(), file);
                paths.push(key);
            }
        }
        project.open.extend(snapshots);
        Ok(to_string(&paths).unwrap())
    }
}

fn relative(root: &std::path::Path, path: &std::path::Path) -> Option<String> {
    Some(path.strip_prefix(root).ok()?.to_str()?.replace(std::path::MAIN_SEPARATOR, "/"))
}

impl Document {
    pub fn javascript(
        &mut self,
        args: &Value,
        running: impl Fn() -> bool,
        apply: impl FnOnce(Action) -> ToolResult<Receipt>,
    ) -> Value {
        self.script(args, running, apply)
            .unwrap_or_else(|error| to_value(Failure { error: &error }).unwrap())
    }

    fn script(
        &mut self,
        args: &Value,
        running: impl Fn() -> bool,
        apply: impl FnOnce(Action) -> ToolResult<Receipt>,
    ) -> Result<Value, String> {
        let deadline = Instant::now() + TIMEOUT;
        let Javascript { code, targets } =
            Javascript::deserialize(args).map_err(|_| "Invalid JavaScript arguments")?;
        let patterns = targets.as_deref().unwrap_or_default();
        if patterns.len() > 100 || code.len() > 65536 {
            return Err("Too many targets or too much code".into());
        }
        let allowed = patterns.iter().map(|p| glob(p)).collect::<ToolResult<Vec<_>>>()?;
        let path = self.project.as_ref().and_then(|p| relative(&p.root, &self.path));
        let mut selections = Vec::new();
        if self.selected {
            let (mut byte, mut units) = (0, 0);
            for r in self.scopes.iter() {
                units += self.active.text[byte..r.start].encode_utf16().count();
                let start = units;
                units += self.active.text[r.clone()].encode_utf16().count();
                selections.push([start, units]);
                byte = r.end;
            }
        }
        let input = Input {
            code,
            path: path.as_deref(),
            selections,
            types: markdown::types(),
            project: self.project.is_some(),
        };
        let mut sources = Sources {
            doc: self,
            files: BTreeMap::new(),
            read: BTreeMap::new(),
            remaining: READ_LIMIT,
        };
        let Output { result, edits } = process::execute(input, &mut sources, deadline, &running)?;
        let read = sources
            .read
            .keys()
            .map(|key| key.as_deref().or(path.as_deref()).unwrap_or("tab text"))
            .collect::<Vec<_>>();
        if !edits.is_empty() && targets.is_none() {
            return Err("Read-only invocation".into());
        }
        if edits.len() > 100 {
            return Err("At most 100 edits per batch".into());
        }
        let mut by_file = BTreeMap::new();
        let mut groups = BTreeMap::new();
        for edit in edits {
            if let Some(id) = edit.group
                && groups.insert(id, edit.key.clone()).is_some_and(|key| key != edit.key)
            {
                return Err("Groups cannot span files".into());
            }
            by_file.entry(edit.key.clone()).or_insert_with(Vec::new).push(edit);
        }
        let mut batch = Vec::new();
        let mut local = None;
        let mut count = 0;
        let mut sets = 0;
        for (key, items) in by_file {
            let text = sources.read.get(&key).ok_or("Unread target")?;
            let whole = 0..text.len();
            let scopes =
                if key.is_none() { &*sources.doc.scopes } else { std::slice::from_ref(&whole) };
            let (edits, reasons) = prepare(text, scopes, items)?;
            count += edits.len();
            if count > 100 {
                return Err("At most 100 edits per batch".into());
            }
            sets += reasons.len();
            match key {
                None if allowed.is_empty() => local = Some(Action::Edits { edits, reasons }),
                Some(name) if allowed.iter().any(|m| m.is_match(&name)) => {
                    let changes = collect_changes(text, &[Some(whole)], edits, reasons)?;
                    batch.push(ProjectEdits {
                        path: sources.files[&name].clone(),
                        text: text.clone(),
                        changes,
                    });
                }
                _ => {
                    return Err("Outside declared targets. Use current for local edits or project.files for Project edits".into());
                }
            }
        }
        let response = to_value(ScriptResult {
            result,
            read,
            proposed: ProposalCounts {
                files: batch.len() + usize::from(local.is_some()),
                edits: count,
                change_sets: sets,
            },
        })
        .unwrap();
        if response.to_string().len() > OUTPUT_LIMIT {
            return Err("Output exceeds 32 KiB; return a smaller summary".into());
        }
        if !running() || Instant::now() >= deadline {
            return Err("Stopped or timed out".into());
        }
        if let Some(action) = local {
            if self.acted {
                return Err("An action already completed this turn".into());
            }
            apply(action)?;
            self.acted = true;
        } else if !batch.is_empty() {
            self.submit_project(batch, apply)?;
        }
        Ok(response)
    }
}

fn prepare(
    text: &str,
    scopes: &[Range<usize>],
    mut items: Vec<Edit>,
) -> ToolResult<(Vec<ProposedEdit>, Vec<String>)> {
    let mut edits = Vec::new();
    let mut reasons = Vec::new();
    let mut groups = BTreeMap::new();
    items.sort_by_key(|e| e.start);
    if items.windows(2).any(|p| p[0].end > p[1].start || p[0].start == p[1].start) {
        return Err("Overlapping changes");
    }
    let (mut at, mut units) = (0, 0);
    let mut byte = |offset| {
        while units < offset {
            let c = text[at..].chars().next().ok_or("Outside document")?;
            units += c.len_utf16();
            at += c.len_utf8();
        }
        if units != offset
            || GraphemeCursor::new(at, text.len(), true).is_boundary(text, 0) != Ok(true)
        {
            return Err("Edit splits a character");
        }
        Ok(at)
    };
    for item in items {
        let range = byte(item.start)?..byte(item.end)?;
        let scope = scopes
            .iter()
            .position(|r| r.start <= range.start && r.end >= range.end)
            .ok_or("Outside selection")?;
        if item.reason.trim().is_empty()
            || item.reason.len() > 4096
            || text[range.clone()] == item.text
        {
            return Err("Expected a change with a short reason");
        }
        let mut add = |r: Range<usize>, replacement: &str| {
            let set = if let Some(id) = item.group {
                *groups.entry(id).or_insert(reasons.len())
            } else {
                reasons.len()
            };
            if set == reasons.len() {
                reasons.push(item.reason.clone());
            }
            let base = range.start - scopes[scope].start;
            edits.push(ProposedEdit {
                scope,
                range: base + r.start..base + r.end,
                replacement: replacement.into(),
                set,
            });
        };
        let original = &text[range.clone()];
        if !original.contains('\n') {
            add(0..original.len(), &item.text);
        } else {
            let mut input = InternedInput::default();
            input.update_before(original.split_inclusive('\n'));
            input.update_after(item.text.split_inclusive('\n'));
            let starts = |s: &str| {
                std::iter::once(0)
                    .chain(s.match_indices('\n').map(|(i, _)| i + 1))
                    .chain([s.len()])
                    .collect::<Vec<_>>()
            };
            let before = starts(original);
            let after = starts(&item.text);
            for h in Diff::compute(Algorithm::Histogram, &input).hunks().take(101) {
                add(
                    before[h.before.start as usize]..before[h.before.end as usize],
                    &item.text[after[h.after.start as usize]..after[h.after.end as usize]],
                );
            }
        }
    }
    Ok((edits, reasons))
}
