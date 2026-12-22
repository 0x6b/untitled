mod markdown;
mod process;
#[cfg(test)]
mod tests;

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use globset::{GlobBuilder, GlobMatcher};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Document, ToolResult};
pub use process::worker;

const TIMEOUT: Duration = Duration::from_secs(30);
const READ_LIMIT: usize = 16 * 1024 * 1024;
const OUTPUT_LIMIT: usize = 32 * 1024;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Javascript {
    code: String,
}

#[derive(Deserialize)]
struct Output {
    result: Value,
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
    fn request(&mut self, args: Value, deadline: Instant) -> ToolResult<Value> {
        if let Some(pattern) = args["glob"].as_str() {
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
            return Ok(json!(paths));
        }
        let key = args.get("read").ok_or("Invalid read")?;
        let text = if key.is_null() {
            let text = self.doc.active.text.clone();
            self.remaining =
                self.remaining.checked_sub(text.len()).ok_or("Read limit exceeded (16 MiB)")?;
            text
        } else {
            let name = key.as_str().ok_or("Invalid file name")?;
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
        };
        self.read.insert(key.as_str().map(str::to_owned), text.clone());
        Ok(json!(text.as_str()))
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
    ) -> Value {
        self.script(args, running).unwrap_or_else(|e| json!({"error":e}))
    }

    fn script(
        &mut self,
        args: &Value,
        running: impl Fn() -> bool,
    ) -> Result<Value, String> {
        let deadline = Instant::now() + TIMEOUT;
        let Javascript { code } =
            Javascript::deserialize(args).map_err(|_| "Invalid JavaScript arguments")?;
        if code.len() > 65536 {
            return Err("Too much code".into());
        }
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
        let input = json!({
            "code": code, "path": path, "selections": selections,
            "types": markdown::types(), "project": self.project.is_some()
        });
        let mut sources = Sources {
            doc: self,
            files: BTreeMap::new(),
            read: BTreeMap::new(),
            remaining: READ_LIMIT,
        };
        let Output { result } = process::execute(input, &mut sources, deadline, &running)?;
        let read = sources
            .read
            .keys()
            .map(|key| key.as_deref().or(path.as_deref()).unwrap_or("tab text"))
            .collect::<Vec<_>>();
        let response = json!({
            "result": result, "read": read,
        });
        if response.to_string().len() > OUTPUT_LIMIT {
            return Err("Output exceeds 32 KiB; return a smaller summary".into());
        }
        if !running() || Instant::now() >= deadline {
            return Err("Stopped or timed out".into());
        }
        Ok(response)
    }
}
