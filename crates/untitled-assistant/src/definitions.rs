//! A turn reads only its immutable snapshot. Tool arguments are never filesystem paths.
#[cfg(unix)]
use std::os::unix;
#[cfg(windows)]
use std::os::windows;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fmt::Write as _,
    fs::{self, File, create_dir_all, read_dir},
    io::{ErrorKind, Read, Write},
    path::{MAIN_SEPARATOR, Path, PathBuf},
    sync::{Arc, LazyLock},
};

use rmcp::{handler::server::wrapper::Parameters, model::Tool, tool};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
#[cfg(test)]
use serde_json::{Value, json};
use serde_json::{
    to_string,
    value::{RawValue, to_raw_value},
};
use serde_yaml_ng::from_str;
use tempfile::{NamedTempFile, tempdir_in};
use untitled_app::editor::session::absolute;
use untitled_store::chat::SkillUse;

use crate::{
    defaults::FILES,
    ed::{Source, ToolResult, tool_error},
};

pub mod sync;

pub fn builtin_file(path: &str) -> Option<&'static str> {
    FILES.iter().find_map(|&(name, body)| (name == path).then_some(body))
}

#[derive(Deserialize)]
struct Header {
    name: String,
    description: String,
    #[serde(rename = "argument-hint")]
    argument_hint: Option<String>,
}

struct Skill {
    local: bool,
    description: String,
    argument_hint: Option<String>,
    body: String,
    resources: BTreeMap<String, Cow<'static, str>>,
}

pub struct SkillFile {
    pub path: Option<PathBuf>,
    pub text: Cow<'static, str>,
}

#[derive(Serialize)]
struct Instructions<'a> {
    instructions: &'a str,
    resources: Vec<&'a String>,
}

#[derive(Serialize)]
struct Resource<'a> {
    text: Cow<'a, str>,
}

impl Skill {
    fn instructions(&self) -> Instructions<'_> {
        Instructions {
            instructions: &self.body,
            resources: self.resources.keys().collect(),
        }
    }
}

struct Catalog {
    guidance: String,
    skills: BTreeMap<String, Skill>,
}

pub struct Definitions {
    directory: PathBuf,
    catalog: Result<Arc<Catalog>, String>,
    updated: std::collections::BTreeSet<String>,
}

const HELP_REFERENCES: &[(&str, &str)] = &[
    ("references/README.md", include_str!("../../../README.md")),
    ("references/ED-HELP.md", include_str!("../../../docs/ED-HELP.md")),
    ("references/USAGE.md", include_str!("../../../docs/USAGE.md")),
    ("references/KEYMAP.md", include_str!("../../../docs/KEYMAP.md")),
];

#[derive(PartialEq)]
pub struct Restore {
    pub files: Vec<RestoreFile>,
    scope: Scope,
}

#[derive(Clone, PartialEq)]
enum Scope {
    Defaults,
    Body(String),
    Resource(String, String),
}

impl Restore {
    pub fn removes_resource(&self) -> bool {
        matches!(self.scope, Scope::Resource(..))
    }
}

#[derive(PartialEq)]
pub struct RestoreFile {
    pub path: PathBuf,
    pub relative: String,
    content: &'static str,
    previous: Option<Vec<u8>>,
}

impl RestoreFile {
    pub fn removes_override(&self) -> bool {
        self.relative == "ED.md" || self.relative.ends_with("/SKILL.md")
    }

    pub fn default_text(&self) -> &'static str {
        self.content
    }

    pub fn replaces_file(&self) -> bool {
        self.previous.is_some()
    }

    fn read(dir: &Path, relative: &str, content: &'static str) -> Result<Self, String> {
        let mut path = dir.to_owned();
        for part in Path::new(relative).parent().unwrap() {
            path.push(part);
            exists(&path)?; // Reject links in parent directories as well as the file itself.
        }
        let path = dir.join(relative);
        let previous = if exists(&path)? {
            let mut bytes = Vec::new();
            regular_file(&path)?
                .take(1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("{relative}: {e}"))?;
            if bytes.len() > 1024 * 1024 {
                return Err(format!("{relative} exceeds 1 MiB; move it aside before restoring"));
            }
            Some(bytes)
        } else {
            None
        };
        Ok(Self {
            path,
            relative: relative.to_owned(),
            content,
            previous,
        })
    }
}

impl Definitions {
    pub fn open(directory: PathBuf) -> Self {
        let _guard = sync::LOCK.lock().unwrap();
        let mut defs = Self::open_locked(directory);
        defs.check_builtins();
        defs
    }

    fn open_locked(directory: PathBuf) -> Self {
        let catalog = initialize(&directory).and_then(|()| load(&directory));
        Self { directory, catalog, updated: Default::default() }
    }

    pub fn root(&self) -> &Path {
        &self.directory
    }

    pub fn builtin_updated(&self, path: &str) -> bool {
        self.updated.contains(path)
    }

    pub fn directory(&self) -> Result<&Path, String> {
        if !exists(&self.directory)? || !self.directory.is_dir() {
            return Err(format!("{}: expected a directory", self.directory.display()));
        }
        Ok(&self.directory)
    }

    pub fn load_error(&self) -> Option<&str> {
        self.catalog.as_ref().err().map(String::as_str)
    }

    pub fn guidance_file(&self, name: &str) -> Result<SkillFile, String> {
        if !matches!(name, "ED.md" | "PREFERENCES.md") {
            return Err("Unknown guidance file".into());
        }
        let path = self.directory()?.join(name);
        let contents = if exists(&path)? {
            Cow::Owned(text(&path, &mut (1024 * 1024))?)
        } else {
            Cow::Borrowed(builtin_file(name).unwrap_or_default())
        };
        Ok(SkillFile { path: Some(path), text: contents })
    }

    pub fn reload(&mut self) -> Result<(), String> {
        let _guard = sync::LOCK.lock().unwrap();
        self.catalog = Ok(load(&self.directory)?);
        self.check_builtins();
        Ok(())
    }

    /// Never enumerate user files as restore targets.
    pub fn plan_restore(&self) -> Result<Restore, String> {
        self.restore_plan(Scope::Defaults)
    }

    pub fn plan_skill_restore(&self, name: &str) -> Result<Restore, String> {
        self.restore_plan(Scope::Body(format!("skills/{name}/SKILL.md")))
    }

    pub fn plan_remove_resource(&self, name: &str, resource: &str) -> Result<Restore, String> {
        self.restore_plan(Scope::Resource(name.to_owned(), resource.to_owned()))
    }

    fn restore_plan(&self, scope: Scope) -> Result<Restore, String> {
        let dir = absolute(self.directory()?).map_err(|e| e.to_string())?;
        if let Scope::Resource(name, resource) = &scope {
            let source = self.skill_file(name, Some(resource))?;
            let path = source.path.ok_or("Built-in manuals are read only")?;
            let file = RestoreFile::read(&dir, &format!("skills/{name}/{resource}"), "")?;
            if absolute(&path).map_err(|e| e.to_string())? != file.path || file.previous.is_none() {
                return Err("Reference changed. Run /ed reload.".into());
            }
            return Ok(Restore { files: vec![file], scope });
        }
        let mut files = Vec::new();
        for &(relative, content) in FILES {
            if matches!(&scope, Scope::Body(path) if path != relative) {
                continue;
            }
            let file = RestoreFile::read(&dir, relative, content)?;
            let expected = (!file.removes_override()).then_some(content.as_bytes());
            if file.previous.as_deref() != expected {
                files.push(file);
            }
        }
        files.sort_by_key(|f| !f.replaces_file());
        Ok(Restore { files, scope })
    }

    pub fn restore(&mut self, confirmed: &Restore) -> Result<(), String> {
        let _guard = sync::LOCK.lock().unwrap();
        if self.restore_plan(confirmed.scope.clone())? != *confirmed {
            return Err("Ed files changed. Review the changes again.".into());
        }
        self.apply_files(
            &confirmed.files,
            |file| {
                (!confirmed.removes_resource() && !file.removes_override()).then_some(file.content)
            },
            || Ok(()),
        )
    }

    fn apply_files<'a>(
        &mut self,
        files: &[RestoreFile],
        contents: impl Fn(&RestoreFile) -> Option<&'a str>,
        commit: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        // Keep backups outside skills/ so the normal loader can validate the full result.
        let dir = absolute(self.directory()?).map_err(|e| e.to_string())?;
        let mut applied = Vec::new();
        let mut created = Vec::new();
        let result = (|| {
            for file in files {
                let error = |e| format!("{}: {e}", file.relative);
                let stage = |bytes: &[u8]| {
                    let mut temp = NamedTempFile::new_in(&dir).map_err(error)?;
                    temp.write_all(bytes).map_err(error)?;
                    Ok::<_, String>(temp)
                };
                let backup = file.previous.as_deref().map(stage).transpose()?;
                let staged = contents(file).map(|s| stage(s.as_bytes())).transpose()?;
                let mut parent = dir.clone();
                for part in Path::new(&file.relative).parent().unwrap() {
                    parent.push(part);
                    if !exists(&parent)? {
                        fs::create_dir(&parent).map_err(error)?;
                        created.push(parent.clone());
                    }
                }
                if RestoreFile::read(&dir, &file.relative, file.content)? != *file {
                    return Err(format!("{} changed. Review the changes again.", file.relative));
                }
                if let Some(staged) = staged {
                    if file.replaces_file() {
                        staged.persist(&file.path)
                    } else {
                        staged.persist_noclobber(&file.path)
                    }
                    .map_err(|e| error(e.error))?;
                } else {
                    fs::remove_file(&file.path).map_err(error)?;
                }
                applied.push((&file.path, backup));
            }
            let catalog = load(&dir)?;
            commit()?;
            self.catalog = Ok(catalog);
            self.check_builtins();
            Ok::<_, String>(())
        })();
        if let Err(error) = result {
            let mut failures = Vec::new();
            for (path, backup) in applied.into_iter().rev() {
                let reverted = match backup {
                    Some(temp) => temp.persist(path).map(drop).map_err(|e| e.error),
                    None => fs::remove_file(path),
                };
                if let Err(e) = reverted {
                    failures.push(format!("{}: {e}", path.display()));
                }
            }
            for path in created.into_iter().rev() {
                let _ = fs::remove_dir(path);
            }
            if failures.is_empty() {
                return Err(error);
            }
            return Err(format!("{error}. Could not roll back: {}", failures.join(", ")));
        }
        Ok(())
    }

    /// History is not a filesystem authority. Resolve only current catalog entries and
    /// check every path component again in case a link replaced it since reload.
    pub fn skill_file(&self, name: &str, resource: Option<&str>) -> Result<SkillFile, String> {
        let skill = self
            .catalog
            .as_ref()
            .map_err(Clone::clone)?
            .skills
            .get(name)
            .ok_or_else(|| format!("Skill ${name} is no longer loaded"))?;
        let file = match resource {
            None if !skill.local => {
                return Ok(SkillFile {
                    path: None,
                    text: Cow::Borrowed(self.builtin(name).ok_or("Unknown built-in skill")?),
                });
            }
            None => "SKILL.md",
            Some(path) => match skill.resources.get(path) {
                Some(Cow::Borrowed(source)) => {
                    return Ok(SkillFile { path: None, text: Cow::Borrowed(source) });
                }
                Some(Cow::Owned(_)) => path,
                None => return Err("Resource is no longer listed".into()),
            },
        };
        let mut path = self.directory()?.to_owned();
        for part in ["skills", name].into_iter().chain(file.split('/')) {
            path.push(part);
            if !exists(&path)? {
                return Err(format!("{}: file not found", path.display()));
            }
        }
        let text = text(&path, &mut (1024 * 1024))?;
        Ok(SkillFile { path: Some(path), text: Cow::Owned(text) })
    }

    pub fn skill_descriptions(&self) -> impl Iterator<Item = (&str, &str, Option<&str>)> {
        self.catalog.iter().flat_map(|c| &c.skills).map(|(name, skill)| {
            (name.as_str(), skill.description.as_str(), skill.argument_hint.as_deref())
        })
    }

    pub fn builtin(&self, name: &str) -> Option<&'static str> {
        FILES.iter().find_map(|&(path, body)| {
            (path.strip_prefix("skills/")?.strip_suffix("/SKILL.md")? == name).then_some(body)
        })
    }

    pub fn local_body(&self, name: &str) -> bool {
        self.catalog
            .as_ref()
            .is_ok_and(|c| c.skills.get(name).is_some_and(|s| s.local))
    }

    pub fn resources(&self, name: &str) -> impl Iterator<Item = (&str, bool)> {
        self.catalog.iter().filter_map(|c| c.skills.get(name)).flat_map(|s| {
            s.resources
                .iter()
                .map(|(path, text)| (path.as_str(), matches!(text, Cow::Borrowed(_))))
        })
    }

    /// Prepare a new editor tab without installing anything in the live catalog.
    pub fn new_file(&self, name: &str, reference: Option<&str>) -> Result<SkillFile, String> {
        let catalog = self.catalog.as_ref().map_err(Clone::clone)?;
        let skill = catalog.skills.get(name);
        let (file, contents) = if let Some(filename) = reference {
            let skill = skill.ok_or("Unknown skill")?;
            if filename.is_empty()
                || filename.starts_with('.')
                || filename.ends_with(['.', ' '])
                || filename.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
                || filename.contains(char::is_control)
            {
                return Err("Enter a file name without a directory".into());
            }
            let file = format!("references/{filename}");
            if skill.resources.keys().any(|p| p.eq_ignore_ascii_case(&file)) {
                return Err("Reference already exists".into());
            }
            (file, Cow::Borrowed(""))
        } else {
            validate_name(name)?;
            match skill {
                Some(s) if s.local => return Err("Skill already exists".into()),
                Some(_) => ("SKILL.md".into(), self.skill_file(name, None)?.text),
                None => (
                    "SKILL.md".into(),
                    Cow::Owned(format!(
                        "---\nname: {name}\ndescription: Describe when to use this skill\n---\n\nWrite instructions here.\n"
                    )),
                ),
            }
        };
        let mut path = self.directory()?.join("skills");
        for component in [name, file.as_str()].into_iter().flat_map(|s| s.split('/')) {
            if !exists(&path)? {
                fs::create_dir(&path).map_err(|e| e.to_string())?;
            }
            path.push(component);
        }
        if exists(&path)? {
            return Err("File already exists. Run /ed reload.".into());
        }
        Ok(SkillFile { path: Some(path), text: contents })
    }

    pub fn turn(&self, manual: Option<&str>) -> Result<Turn, String> {
        let catalog = self.catalog.clone()?;
        if let Some(name) = manual
            && !catalog.skills.contains_key(name)
        {
            return Err(format!("Unknown skill ${name}. See /ed skills."));
        }
        let active = manual.map(|name| SkillUse {
            name: name.to_owned(),
            automatic: false,
            resources: Vec::new(),
        });
        Ok(Turn { catalog, active })
    }
}

#[derive(Clone)]
pub struct Turn {
    catalog: Arc<Catalog>,
    pub(crate) active: Option<SkillUse>,
}

impl PartialEq for Turn {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.catalog, &other.catalog) && self.active == other.active
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UseSkill {
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadSkillResource {
    path: String,
}

impl Turn {
    pub(crate) fn prepare(&self, tools: &mut Vec<Tool>) -> String {
        let mut guidance = self.catalog.guidance.clone();
        if self.catalog.skills.is_empty() {
            return guidance;
        }
        if let Some(SkillUse { name, .. }) = &self.active {
            let skill = to_string(&self.catalog.skills[name].instructions()).unwrap();
            write!(guidance, "\n\nUse ${name} for this request: {skill}").unwrap();
        } else {
            let skills: BTreeMap<_, _> = self
                .catalog
                .skills
                .iter()
                .map(|(name, skill)| (name, &skill.description))
                .collect();
            write!(guidance, "\n\nAvailable skills: {}", to_string(&skills).unwrap()).unwrap();
            static USE: LazyLock<Tool> = LazyLock::new(Turn::use_skill_tool_attr);
            tools.push(USE.clone());
        }
        static READ: LazyLock<Tool> = LazyLock::new(Turn::read_skill_resource_tool_attr);
        tools.push(READ.clone());
        guidance
    }

    #[doc = include_str!("definitions/use_skill.md")]
    #[tool]
    fn use_skill(
        &mut self,
        Parameters(UseSkill { name }): Parameters<UseSkill>,
    ) -> ToolResult<Instructions<'_>> {
        if self.active.is_some() {
            return Err("A skill is already active");
        }
        let skill = self.catalog.skills.get(&name).ok_or("Unknown skill")?;
        self.active = Some(SkillUse { name, automatic: true, resources: Vec::new() });
        Ok(skill.instructions())
    }

    #[doc = include_str!("definitions/read_skill_resource.md")]
    #[tool(annotations(read_only_hint = true))]
    fn read_skill_resource(
        &mut self,
        Parameters(ReadSkillResource { path }): Parameters<ReadSkillResource>,
    ) -> ToolResult<Resource<'_>> {
        let Some(active) = &mut self.active else {
            return Err("Resource not listed for the active skill");
        };
        let Some(text) = self.catalog.skills[&active.name].resources.get(&path) else {
            return Err("Resource not listed for the active skill");
        };
        if !active.resources.contains(&path) {
            active.resources.push(path);
        }
        if let Cow::Borrowed(text) = text {
            let mut numbered = String::new();
            for (i, line) in text.lines().enumerate() {
                writeln!(numbered, "{}: {line}", i + 1).unwrap();
            }
            return Ok(Resource { text: Cow::Owned(numbered) });
        }
        Ok(Resource { text: Cow::Borrowed(text) })
    }

    pub(crate) fn dispatch<'de>(
        &mut self,
        name: &str,
        args: impl Deserializer<'de>,
        read: impl FnOnce(Source),
    ) -> Option<Box<RawValue>> {
        let invalid = |_| "Invalid skill arguments";
        let result = match name {
            "use_skill" => UseSkill::deserialize(args).map_err(invalid).and_then(|input| {
                let source = Source::Skill(input.name.clone());
                let instructions = self.use_skill(Parameters(input))?;
                read(source);
                Ok(to_raw_value(&instructions).unwrap())
            }),
            "read_skill_resource" => ReadSkillResource::deserialize(args)
                .map_err(invalid)
                .and_then(|input| {
                    let source = Source::Resource(input.path.clone());
                    let resource = self.read_skill_resource(Parameters(input))?;
                    read(source);
                    Ok(to_raw_value(&resource).unwrap())
                }),
            _ => return None,
        };
        Some(result.unwrap_or_else(tool_error))
    }

    #[cfg(test)]
    fn invoke(&mut self, name: &str, args: &Value, read: impl FnOnce(Source)) -> Option<Value> {
        self.dispatch(name, args, read).map(|reply| json!(reply))
    }
}

fn initialize(dir: &Path) -> Result<(), String> {
    if exists(dir)? {
        return Ok(());
    }
    let error = |e| format!("{}: {e}", dir.display());
    let parent = dir.parent().unwrap();
    create_dir_all(parent).map_err(error)?;
    let staged = tempdir_in(parent).map_err(error)?;
    for &(relative, content) in FILES {
        if relative == "ED.md" || relative.ends_with("/SKILL.md") {
            continue;
        }
        let path = staged.path().join(relative);
        create_dir_all(path.parent().unwrap()).map_err(error)?;
        fs::write(path, content).map_err(error)?;
    }
    if !exists(dir)? {
        fs::rename(staged.path(), dir).map_err(error)?;
    }
    Ok(())
}

fn exists(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        #[cfg(windows)]
        Ok(m) if windows::fs::MetadataExt::file_attributes(&m) & 0x400 != 0 => {
            Err(format!("{}: reparse points are not allowed", path.display()))
        }
        Ok(m) if m.is_symlink() => Err(format!("{}: links are not allowed", path.display())),
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn regular_file(path: &Path) -> Result<File, String> {
    let error = |e| format!("{}: {e}", path.display());
    let meta = path.symlink_metadata().map_err(error)?;
    if !meta.is_file() {
        return Err(format!("{}: expected a regular file", path.display()));
    }
    #[cfg(unix)]
    if unix::fs::MetadataExt::nlink(&meta) != 1 {
        return Err(format!("{}: hard links are not allowed", path.display()));
    }
    File::open(path).map_err(error)
}

fn text(path: &Path, remaining: &mut u64) -> Result<String, String> {
    let mut value = String::new();
    let len = regular_file(path)?
        .take(*remaining + 1)
        .read_to_string(&mut value)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    *remaining = remaining
        .checked_sub(len as u64)
        .ok_or_else(|| format!("{}: Ed definitions exceed 1 MiB", path.display()))?;
    if value.contains('\0') {
        return Err(format!("{}: expected UTF-8 text", path.display()));
    }
    Ok(value)
}

fn entries(dir: &Path) -> Result<Vec<PathBuf>, String> {
    if !exists(dir)? {
        return Ok(Vec::new());
    }
    let error = |e| format!("{}: {e}", dir.display());
    read_dir(dir)
        .map_err(error)?
        .map(|e| e.map(|e| e.path()).map_err(error))
        .collect()
}

fn resources(
    root: &Path,
    dir: &Path,
    files: &mut BTreeMap<String, Cow<'static, str>>,
    remaining: &mut u64,
) -> Result<(), String> {
    for path in entries(dir)? {
        let meta = path
            .symlink_metadata()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.is_dir() {
            resources(root, &path, files, remaining)?;
        } else {
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .ok_or_else(|| format!("{}: invalid filename", path.display()))?;
            files
                .insert(relative.replace(MAIN_SEPARATOR, "/"), Cow::Owned(text(&path, remaining)?));
        }
    }
    Ok(())
}

fn parse(markdown: &str) -> Result<(String, Skill), String> {
    let markdown = markdown.replace("\r\n", "\n");
    let (yaml, body) = markdown
        .strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---\n"))
        .ok_or("expected YAML front matter and skill instructions")?;
    let header: Header = from_str(yaml).map_err(|e| e.to_string())?;
    let name = &header.name;
    validate_name(name)?;
    if header.description.trim().is_empty()
        || header.description.chars().count() > 1024
        || body.trim().is_empty()
    {
        return Err("expected a description (1–1024 characters) and instructions".into());
    }
    Ok((
        header.name,
        Skill {
            local: true,
            description: header.description,
            argument_hint: header
                .argument_hint
                .map(|hint| hint.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|hint| !hint.is_empty()),
            body: body.to_owned(),
            resources: BTreeMap::new(),
        },
    ))
}

fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 64
        || name.starts_with('-')
        || name.ends_with('-')
        || name.contains("--")
        || !name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return Err(format!("invalid skill name: {name}"));
    }
    Ok(())
}

fn empty_tree(dir: &Path) -> Result<bool, String> {
    for path in entries(dir)? {
        if !exists(&path)? || !path.is_dir() || !empty_tree(&path)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn load(dir: &Path) -> Result<Arc<Catalog>, String> {
    exists(dir)?;
    let mut remaining = 1024 * 1024;
    let policy = dir.join("ED.md");
    let mut guidance = if exists(&policy)? {
        text(&policy, &mut remaining)?
    } else {
        builtin_file("ED.md").unwrap().to_owned()
    };
    if guidance.trim().is_empty() {
        return Err(format!("{}: empty ED.md", dir.display()));
    }
    let preferences = dir.join("PREFERENCES.md");
    if exists(&preferences)? {
        guidance.push_str("\n\nWriter's preferences:\n");
        guidance.push_str(&text(&preferences, &mut remaining)?);
    }
    let mut skills = BTreeMap::new();
    for &(path, body) in FILES {
        if path.ends_with("/SKILL.md") {
            let (name, mut skill) = parse(body)?;
            skill.local = false;
            skills.insert(name, skill);
        }
    }
    for root in entries(&dir.join("skills"))? {
        if !exists(&root)? || !root.is_dir() {
            continue;
        }
        let path = root.join("SKILL.md");
        let folder = root.file_name().unwrap().to_str().ok_or("Invalid skill directory")?;
        if exists(&path)? {
            let markdown = text(&path, &mut remaining)?;
            let (name, skill) = parse(&markdown).map_err(|e| format!("{}: {e}", path.display()))?;
            if folder != name {
                return Err(format!("{}: name must match directory", path.display()));
            }
            skills.insert(name, skill);
        } else if !skills.contains_key(folder) && empty_tree(&root)? {
            continue;
        }
        let skill = skills
            .get_mut(folder)
            .ok_or_else(|| format!("{}: missing SKILL.md", root.display()))?;
        for folder in ["references", "assets"] {
            resources(&root, &root.join(folder), &mut skill.resources, &mut remaining)?;
        }
    }
    if let Some(help) = skills.get_mut("help") {
        for &(file, source) in HELP_REFERENCES {
            if help.resources.insert(file.into(), Cow::Borrowed(source)).is_some() {
                return Err(format!(
                    "{}: reserved for untitled help",
                    dir.join("skills/help").join(file).display()
                ));
            }
        }
    }
    Ok(Arc::new(Catalog { guidance, skills }))
}

#[cfg(test)]
mod tests {
    #[cfg(all(test, unix))]
    use std::fs::hard_link;
    #[cfg(test)]
    use std::fs::remove_dir_all;
    #[cfg(test)]
    use std::fs::remove_file;
    #[cfg(all(test, unix))]
    use std::fs::rename;
    use std::fs::{create_dir_all, write};

    use untitled_app::test_support::tempdir;

    use super::*;

    fn fixture(dir: &Path) -> PathBuf {
        let root = dir.join("skills/tighten");
        create_dir_all(root.join("references/ja")).unwrap();
        create_dir_all(root.join("assets")).unwrap();
        write(dir.join("ED.md"), "editorial policy").unwrap();
        write(dir.join("PREFERENCES.md"), "個人設定").unwrap();
        write(
            root.join("SKILL.md"),
            "---\r\nname: tighten\r\nargument-hint: '[目標の文字数]'\r\ndescription: >-\r\n  文章を短くする\r\n---\r\n手順本文",
        )
        .unwrap();
        write(root.join("references/ja/例.md"), "初版").unwrap();
        write(root.join("assets/template.txt"), "素材").unwrap();
        root
    }

    #[test]
    fn only_first_start_seeds_the_directory() {
        let temp = tempdir().unwrap();
        let dir = temp.path().join("ed");
        let mut defs = Definitions::open(dir.clone());
        assert!(defs.turn(None).is_ok());
        assert!(defs.plan_restore().unwrap().files.is_empty());
        for name in ["help", "logic", "tighten", "translate", "verify", "consistency", "yomiyasu"] {
            assert!(defs.turn(Some(name)).is_ok());
            let path = dir.join("skills").join(name).join("SKILL.md");
            assert!(!path.exists());
            assert!(defs.skill_file(name, None).unwrap().path.is_none());
        }
        let mut turn = defs.turn(None).unwrap();
        let skill = turn.invoke("use_skill", &json!({"name":"yomiyasu"}), |_| {}).unwrap();
        assert_eq!(skill["resources"], json!([]));
        assert!(!dir.join("skills/yomiyasu/references").exists());
        fs::remove_dir_all(dir.join("skills")).unwrap();
        let path = dir.join("ED.md");
        write(&path, "custom").unwrap();
        let reopened = Definitions::open(dir.clone());
        let mut tools = Vec::new();
        assert!(reopened.turn(None).unwrap().prepare(&mut tools).starts_with("custom"));
        assert!(reopened.turn(Some("logic")).is_ok());
        remove_file(&path).unwrap();
        defs.reload().unwrap();
        assert!(Definitions::open(dir).turn(None).is_ok());
        assert!(!path.exists());
    }

    #[test]
    fn help_uses_the_saved_definition_and_bundled_references() {
        const DEFAULT_HELP: &str = include_str!("defaults/help/SKILL.md");
        let temp = tempdir().unwrap();
        let dir = temp.path().join("ed");
        let mut defs = Definitions::open(dir.clone());
        let root = dir.join("skills/help");
        let path = root.join("SKILL.md");
        let template = defs.new_file("help", None).unwrap();
        assert_eq!(template.text, DEFAULT_HELP);
        assert_eq!(template.path.as_ref(), Some(&path));
        assert!(!path.exists());
        assert!(!root.join("references").exists());
        for &(file, source) in HELP_REFERENCES {
            let preview = defs.skill_file("help", Some(file)).unwrap();
            assert!(preview.path.is_none());
            assert_eq!(preview.text, source);
        }
        let mut auto = defs.turn(None).unwrap();
        let prompt = auto.prepare(&mut Vec::new());
        assert!(prompt.contains("\"help\""));
        assert!(!prompt.contains("references/USAGE.md"));
        let read = |turn: &mut Turn| {
            turn.invoke("read_skill_resource", &json!({"path":"references/USAGE.md"}), |_| {})
                .unwrap()
        };
        assert!(read(&mut auto)["error"].is_string());
        let help = auto.invoke("use_skill", &json!({"name":"help"}), |_| {}).unwrap();
        assert!(help["instructions"].as_str().unwrap().contains("read_skill_resource"));
        let manual = defs.turn(Some("help")).unwrap().prepare(&mut Vec::new());
        assert!(manual.contains("references/KEYMAP.md") && !manual.contains(":toggle-preview"));
        assert!(defs.skill_file("help", Some("references/../ED.md")).is_err());

        write(&path, "---\nname: help\ndescription: custom\n---\nlocal instructions").unwrap();
        defs.reload().unwrap();
        assert_eq!(defs.skill_file("help", None).unwrap().path, Some(path));
        let mut edited = Definitions::open(dir.clone()).turn(Some("help")).unwrap();
        assert!(edited.prepare(&mut Vec::new()).contains("local instructions"));
        let plan = defs.plan_restore().unwrap();
        assert_eq!(plan.files.len(), 1);
        assert_eq!(plan.files[0].relative, "skills/help/SKILL.md");
        assert!(plan.files[0].replaces_file());
        defs.restore(&plan).unwrap();
        assert!(!root.join("SKILL.md").exists());
        assert_eq!(defs.skill_file("help", None).unwrap().text, DEFAULT_HELP);
        assert!(!root.join("references").exists());
        let response = read(&mut auto);
        assert_eq!(read(&mut edited), response);
        let numbered = response["text"].as_str().unwrap();
        let original = include_str!("../../../docs/USAGE.md");
        assert_eq!(numbered.lines().count(), original.lines().count());
        for (i, (row, source)) in numbered.lines().zip(original.lines()).enumerate() {
            assert_eq!(row, format!("{}: {source}", i + 1));
        }
        let references = root.join("references");
        create_dir_all(&references).unwrap();
        let stale = references.join("USAGE.md");
        write(&stale, "stale").unwrap();
        assert!(defs.reload().unwrap_err().contains(stale.to_str().unwrap()));
        assert_eq!(read(&mut defs.turn(Some("help")).unwrap()), response);
        remove_dir_all(&root).unwrap();
        defs.reload().unwrap();
        assert!(defs.turn(Some("help")).is_ok());
        let reopened = Definitions::open(dir);
        assert!(!root.exists());
        assert!(reopened.turn(Some("logic")).is_ok());
        assert!(reopened.plan_restore().unwrap().files.is_empty());
        assert_eq!(read(&mut reopened.turn(Some("help")).unwrap()), response);
        assert!(!root.join("references").exists());
    }

    #[test]
    fn reference_only_overlays_and_named_restore_keep_other_files() {
        let temp = tempdir().unwrap();
        let mut defs = Definitions::open(temp.path().join("ed"));
        assert!(defs.new_file("../escape", None).is_err());
        assert!(defs.new_file("help", Some("usage.md")).is_err());
        assert!(defs.new_file("logic", Some("../SKILL.md")).is_err());
        let reference = defs.new_file("logic", Some("用語.md")).unwrap().path.unwrap();
        write(&reference, "user terms").unwrap();
        let other = defs.new_file("my-review", None).unwrap();
        write(other.path.unwrap(), other.text.as_bytes()).unwrap();
        defs.reload().unwrap();
        assert!(defs.turn(Some("my-review")).is_ok());
        assert!(!defs.local_body("logic"));
        assert!(
            defs.turn(Some("logic"))
                .unwrap()
                .prepare(&mut Vec::new())
                .contains("references/用語.md")
        );
        for name in ["logic", "verify"] {
            let file = defs.new_file(name, None).unwrap();
            write(file.path.unwrap(), format!("{}\ncustom", file.text)).unwrap();
        }
        defs.reload().unwrap();
        let plan = defs.plan_skill_restore("logic").unwrap();
        defs.restore(&plan).unwrap();
        assert!(defs.local_body("verify") && !defs.local_body("logic"));
        assert_eq!(
            defs.skill_file("logic", Some("references/用語.md")).unwrap().text,
            "user terms"
        );
        assert!(defs.plan_remove_resource("help", "references/USAGE.md").is_err());
        let removal = defs.plan_remove_resource("logic", "references/用語.md").unwrap();
        write(&reference, "external change").unwrap();
        assert!(defs.restore(&removal).is_err());
        let removal = defs.plan_remove_resource("logic", "references/用語.md").unwrap();
        defs.restore(&removal).unwrap();
        assert!(!reference.exists());
        assert!(defs.turn(Some("logic")).is_ok());
    }

    #[test]
    fn restoring_yomiyasu_preserves_local_references() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("ed");
        let mut defs = Definitions::open(root.clone());
        let skill = root.join("skills/yomiyasu");
        create_dir_all(skill.join("references")).unwrap();
        write(skill.join("references/audience.md"), "custom guide").unwrap();
        write(skill.join("SKILL.md"), "---\nname: yomiyasu\ndescription: local\n---\nold").unwrap();
        defs.reload().unwrap();
        let mut old = defs.turn(None).unwrap();
        let plan = defs.plan_restore().unwrap();
        assert_eq!(plan.files.len(), 1);
        assert_eq!(plan.files[0].relative, "skills/yomiyasu/SKILL.md");
        defs.restore(&plan).unwrap();
        let args = json!({"name":"yomiyasu"});
        assert_eq!(old.invoke("use_skill", &args, |_| {}).unwrap()["instructions"], "old");
        let mut next = defs.turn(None).unwrap();
        assert_ne!(next.invoke("use_skill", &args, |_| {}).unwrap()["instructions"], "old");
        let path = json!({"path":"references/audience.md"});
        let resource = next.invoke("read_skill_resource", &path, |_| {}).unwrap();
        assert_eq!(resource["text"], "custom guide");
    }

    #[test]
    fn activation_is_scoped_to_one_turn_and_one_snapshot() {
        let temp = tempdir().unwrap();
        let root = fixture(temp.path());
        let mut defs = Definitions::open(temp.path().to_owned());
        assert_eq!(
            defs.skill_descriptions().find(|(name, _, _)| *name == "tighten"),
            Some(("tighten", "文章を短くする", Some("[目標の文字数]")))
        );
        let mut auto = defs.turn(None).unwrap();
        let mut tools = Vec::new();
        let prompt = auto.prepare(&mut tools);
        assert!(prompt.contains("個人設定") && prompt.contains("文章を短くする"));
        assert!(!prompt.contains("目標の文字数"));
        assert!(!prompt.contains("手順本文") && !prompt.contains("初版"));
        assert_eq!(tools[0].name, "use_skill");
        assert_eq!(tools[0].input_schema["required"], json!(["name"]));
        let read = |turn: &mut Turn, path: &str| {
            turn.invoke("read_skill_resource", &json!({"path":path}), |_| {})
                .unwrap()
        };
        let path = "references/ja/例.md";
        assert!(read(&mut auto, path)["error"].is_string());
        let args = json!({"name":"tighten"});
        assert_eq!(auto.invoke("use_skill", &args, |_| {}).unwrap()["instructions"], "手順本文");
        assert_eq!(read(&mut auto, "assets/template.txt")["text"], "素材");
        assert_eq!(read(&mut auto, "assets/template.txt")["text"], "素材");
        for invalid in [
            "/etc/passwd",
            "../ED.md",
            "assets/../SKILL.md",
            "scripts/run",
            "references\\ja\\例.md",
        ] {
            assert!(read(&mut auto, invalid)["error"].is_string());
        }
        let used = auto.active.as_ref().unwrap();
        assert!(used.automatic);
        assert_eq!(used.resources, ["assets/template.txt"]);
        write(root.join(path), [0xff]).unwrap();
        write(temp.path().join("PREFERENCES.md"), "new preference").unwrap();
        assert!(defs.reload().unwrap_err().contains("例.md"));
        let mut manual = defs.turn(Some("tighten")).unwrap();
        assert!(!manual.active.as_ref().unwrap().automatic);
        let mut tools = Vec::new();
        let prompt = manual.prepare(&mut tools);
        assert!(
            prompt.contains("個人設定") && prompt.contains("手順本文") && prompt.contains(path)
        );
        assert!(prompt.contains("$tighten"));
        assert!(!prompt.contains("目標の文字数"));
        assert!(!prompt.contains("初版"));
        assert_eq!(tools[0].name, "read_skill_resource");
        assert_eq!(tools[0].input_schema["required"], json!(["path"]));
        assert!(manual.invoke("use_skill", &args, |_| panic!()).unwrap()["error"].is_string());
        write(root.join(path), "新版").unwrap();
        defs.reload().unwrap();
        assert_eq!(read(&mut auto, path)["text"], "初版");
        assert_eq!(read(&mut manual, path)["text"], "初版");
        assert_eq!(read(&mut defs.turn(Some("tighten")).unwrap(), path)["text"], "新版");
        assert!(defs.turn(Some("tight")).is_err());
    }

    #[test]
    fn restore_checks_the_preview_and_only_writes_bundled_paths() {
        use std::fs::read_to_string;
        const DEFAULT_ED: &str = include_str!("defaults/ED.md");
        let temp = tempdir().unwrap();
        let root = fixture(temp.path());
        let path = temp.path().join("ED.md");
        let extra = temp.path().join("custom.md");
        write(&extra, "private").unwrap();
        let mut defs = Definitions::open(temp.path().to_owned());
        let old = defs.turn(None).unwrap();
        let plan = defs.plan_restore().unwrap();
        assert!(
            plan.files
                .iter()
                .any(|f| f.relative == "skills/tighten/SKILL.md" && f.replaces_file())
        );
        assert!(defs.turn(Some("logic")).is_ok());
        write(&path, "external").unwrap();
        assert!(defs.restore(&plan).is_err());
        assert_eq!(read_to_string(&path).unwrap(), "external");
        let plan = defs.plan_restore().unwrap();
        let resource = root.join("assets/template.txt");
        write(&resource, [0xff]).unwrap();
        assert!(defs.restore(&plan).is_err());
        assert!(!temp.path().join("skills/logic").exists());
        assert!(read_to_string(root.join("SKILL.md")).unwrap().contains("手順本文"));
        assert_eq!(read_to_string(&path).unwrap(), "external");
        assert!(
            defs.turn(None)
                .unwrap()
                .prepare(&mut Vec::new())
                .starts_with("editorial policy")
        );
        write(&resource, "template").unwrap();
        defs.restore(&plan).unwrap();
        assert!(!path.exists());
        assert!(old.prepare(&mut Vec::new()).starts_with("editorial policy"));
        let restored = defs.turn(Some("tighten")).unwrap().prepare(&mut Vec::new());
        assert!(restored.starts_with(DEFAULT_ED) && restored.contains("個人設定"));
        assert!(defs.turn(Some("logic")).is_ok());
        assert!(!restored.contains("手順本文"));
        assert_eq!(read_to_string(extra).unwrap(), "private");
        assert_eq!(read_to_string(resource).unwrap(), "template");
        assert!(defs.plan_restore().unwrap().files.is_empty());
    }

    #[test]
    fn invalid_or_mismatched_skill_names_report_the_file() {
        let temp = tempdir().unwrap();
        let root = fixture(temp.path());
        for name in ["ed", "search", "handoff", "other", "bad--name"] {
            write(
                root.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: test\n---\nbody"),
            )
            .unwrap();
            let defs = Definitions::open(temp.path().to_owned());
            assert!(defs.load_error().unwrap().contains("SKILL.md"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_to_files_and_directories_never_enter_the_catalog() {
        use std::os::unix::fs::symlink;
        let temp = tempdir().unwrap();
        let root = fixture(temp.path());
        let mut defs = Definitions::open(temp.path().to_owned());
        let resource = "assets/template.txt";
        assert_eq!(
            defs.skill_file("tighten", Some(resource)).unwrap().path,
            Some(root.join(resource))
        );
        assert!(defs.skill_file("tighten", Some("../../ED.md")).is_err());
        assert!(defs.skill_file("..", None).is_err());
        let moved = root.join("moved");
        rename(root.join("assets"), &moved).unwrap();
        symlink(&moved, root.join("assets")).unwrap();
        assert!(defs.skill_file("tighten", Some(resource)).is_err());
        remove_file(root.join("assets")).unwrap();
        rename(&moved, root.join("assets")).unwrap();
        let plan = defs.plan_restore().unwrap();
        let outside = tempdir().unwrap();
        let redirected = temp.path().join("skills/yomiyasu");
        symlink(outside.path(), &redirected).unwrap();
        assert!(defs.restore(&plan).is_err());
        assert!(read_dir(outside.path()).unwrap().next().is_none());
        remove_file(redirected).unwrap();
        let ed = temp.path().join("ED.md");
        remove_file(&ed).unwrap();
        symlink(root.join("SKILL.md"), &ed).unwrap();
        assert!(defs.restore(&plan).is_err());
        remove_file(&ed).unwrap();
        write(&ed, "original").unwrap();
        let link = root.join("assets/link");
        for target in [temp.path().join("ED.md"), temp.path().to_owned()] {
            symlink(target, &link).unwrap();
            assert!(defs.reload().unwrap_err().contains("assets/link"));
            remove_file(&link).unwrap();
        }
        write(outside.path().join("other"), "outside").unwrap();
        hard_link(outside.path().join("other"), &link).unwrap();
        assert!(defs.reload().unwrap_err().contains("hard links"));
    }
}
