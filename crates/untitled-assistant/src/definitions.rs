//! A turn reads only its immutable snapshot. Tool arguments are never filesystem paths.
#[cfg(unix)]
use std::os::unix;
#[cfg(windows)]
use std::os::windows;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fmt::Write as _,
    fs::{File, create_dir_all, read_dir},
    io::{ErrorKind, Read, Write},
    path::{MAIN_SEPARATOR, Path, PathBuf},
    sync::Arc,
};

use serde::Deserialize;
use serde_json::{Value, json};
use serde_yaml_ng::from_str;
use tempfile::NamedTempFile;
use untitled_core::editor::session::absolute;
use untitled_openai::function;

#[derive(Deserialize)]
struct Header {
    name: String,
    description: String,
    #[serde(rename = "argument-hint")]
    argument_hint: Option<String>,
}

struct Skill {
    description: String,
    argument_hint: Option<String>,
    body: String,
    resources: BTreeMap<String, Cow<'static, str>>,
}

pub struct SkillFile {
    pub path: Option<PathBuf>,
    pub text: Cow<'static, str>,
}

impl Skill {
    fn instructions(&self) -> Value {
        json!({"instructions":self.body, "resources":self.resources.keys().collect::<Vec<_>>()})
    }
}

struct Catalog {
    guidance: String,
    skills: BTreeMap<String, Skill>,
}

pub struct Definitions {
    directory: PathBuf,
    catalog: Result<Arc<Catalog>, String>,
}

const DEFAULT_ED: &str = include_str!("defaults/ED.md");

#[derive(PartialEq)]
pub struct Restore {
    pub path: PathBuf,
    previous: Option<Vec<u8>>,
}

impl Restore {
    pub fn replaces_file(&self) -> bool {
        self.previous.is_some()
    }
}

impl Definitions {
    pub fn open(directory: PathBuf) -> Self {
        let catalog = initialize(&directory).and_then(|()| load(&directory));
        Self { directory, catalog }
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

    pub fn reload(&mut self) -> Result<(), String> {
        self.catalog = Ok(load(&self.directory)?);
        Ok(())
    }

    /// ED.md is currently the only bundled definition. Never enumerate user files as targets.
    pub fn plan_restore(&self) -> Result<Restore, String> {
        let path = self.directory()?.join("ED.md");
        let previous = if exists(&path)? {
            let mut bytes = Vec::new();
            regular_file(&path)?
                .take(1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if bytes.len() > 1024 * 1024 {
                return Err("ED.md exceeds 1 MiB; move it aside before restoring".into());
            }
            Some(bytes)
        } else {
            None
        };
        Ok(Restore {
            path: absolute(&path).map_err(|e| e.to_string())?,
            previous,
        })
    }

    pub fn restore(&mut self, confirmed: &Restore) -> Result<(), String> {
        let catalog = load_with_guidance(self.directory()?, DEFAULT_ED.into())?;
        let error = |e| format!("ED.md: {e}");
        let mut staged = NamedTempFile::new_in(&self.directory).map_err(error)?;
        staged.write_all(DEFAULT_ED.as_bytes()).map_err(error)?;
        if self.plan_restore()? != *confirmed {
            return Err("ED.md changed. Run /ed restore-defaults again.".into());
        }
        if confirmed.replaces_file() {
            staged.persist(&confirmed.path)
        } else {
            staged.persist_noclobber(&confirmed.path)
        }
        .map_err(|e| error(e.error))?;
        self.catalog = Ok(catalog);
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

    pub fn turn(&self, manual: Option<&str>) -> Result<Turn, String> {
        let catalog = self.catalog.clone()?;
        if let Some(name) = manual
            && !catalog.skills.contains_key(name)
        {
            return Err(format!("Unknown skill ${name}. See /ed skills."));
        }
        Ok(Turn { catalog, active: manual.map(str::to_owned) })
    }
}

#[derive(Clone)]
pub struct Turn {
    catalog: Arc<Catalog>,
    active: Option<String>,
}

impl PartialEq for Turn {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.catalog, &other.catalog) && self.active == other.active
    }
}

impl Turn {
    pub(crate) fn prepare(&self, tools: &mut Value) -> String {
        let mut guidance = self.catalog.guidance.clone();
        if self.catalog.skills.is_empty() {
            return guidance;
        }
        let tools = tools.as_array_mut().unwrap();
        if let Some(name) = &self.active {
            let skill = self.catalog.skills[name].instructions();
            write!(guidance, "\n\nUse ${name} for this request: {skill}").unwrap();
        } else {
            let skills: BTreeMap<_, _> = self
                .catalog
                .skills
                .iter()
                .map(|(name, skill)| (name, &skill.description))
                .collect();
            write!(guidance, "\n\nAvailable skills: {}", json!(skills)).unwrap();
            tools.push(function(
                "use_skill",
                "When a skill matches the current request, activate it once and follow the returned instructions. Only one skill per request.",
                json!({"type":"object", "properties":{"name":{"type":"string"}}}),
            ));
        }
        tools.push(function(
            "read_skill_resource",
            "Read a reference or template listed by the active skill. Pass the exact relative path.",
            json!({"type":"object", "properties":{"path":{"type":"string"}}}),
        ));
        guidance
    }

    pub(crate) fn invoke(&mut self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "use_skill" => {
                if self.active.is_some() {
                    return Some(json!({"error":"A skill is already active"}));
                }
                let name = args["name"].as_str().unwrap_or_default();
                let Some(skill) = self.catalog.skills.get(name) else {
                    return Some(json!({"error":"Unknown skill"}));
                };
                self.active = Some(name.to_owned());
                Some(skill.instructions())
            }
            "read_skill_resource" => {
                let path = args["path"].as_str().unwrap_or_default();
                let text = self
                    .active
                    .as_ref()
                    .and_then(|n| self.catalog.skills[n].resources.get(path));
                Some(match text {
                    Some(text) => json!({"text":text}),
                    None => json!({"error":"Resource not listed for the active skill"}),
                })
            }
            _ => None,
        }
    }
}

fn initialize(dir: &Path) -> Result<(), String> {
    if exists(dir)? {
        return Ok(());
    }
    create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join("ED.md");
    File::create_new(&path)
        .and_then(|mut f| f.write_all(DEFAULT_ED.as_bytes()))
        .map_err(|e| format!("{}: {e}", path.display()))?;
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
            files.insert(relative.replace(MAIN_SEPARATOR, "/"), Cow::Owned(text(&path, remaining)?));
        }
    }
    Ok(())
}

fn parse(markdown: &str) -> Result<(Header, &str), String> {
    let (yaml, body) = markdown
        .strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---\n"))
        .ok_or("expected YAML front matter and skill instructions")?;
    let header: Header = from_str(yaml).map_err(|e| e.to_string())?;
    let name = &header.name;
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
    if header.description.trim().is_empty()
        || header.description.chars().count() > 1024
        || body.trim().is_empty()
    {
        return Err("expected a description (1–1024 characters) and instructions".into());
    }
    Ok((header, body))
}

fn load(dir: &Path) -> Result<Arc<Catalog>, String> {
    exists(dir)?;
    let guidance = text(&dir.join("ED.md"), &mut (1024 * 1024))?;
    load_with_guidance(dir, guidance)
}

fn load_with_guidance(dir: &Path, mut guidance: String) -> Result<Arc<Catalog>, String> {
    let mut remaining = 1024 * 1024 - guidance.len() as u64;
    if guidance.trim().is_empty() {
        return Err(format!("{}: empty ED.md", dir.display()));
    }
    let preferences = dir.join("PREFERENCES.md");
    if exists(&preferences)? {
        guidance.push_str("\n\nWriter's preferences:\n");
        guidance.push_str(&text(&preferences, &mut remaining)?);
    }
    let mut skills = BTreeMap::new();
    for root in entries(&dir.join("skills"))? {
        if !exists(&root)? || !root.is_dir() {
            continue;
        }
        let path = root.join("SKILL.md");
        let markdown = text(&path, &mut remaining)?.replace("\r\n", "\n");
        let (header, body) = parse(&markdown).map_err(|e| format!("{}: {e}", path.display()))?;
        if root.file_name().unwrap() != header.name.as_str() {
            return Err(format!("{}: name must match directory", path.display()));
        }
        let mut files = BTreeMap::new();
        for folder in ["references", "assets"] {
            resources(&root, &root.join(folder), &mut files, &mut remaining)?;
        }
        skills.insert(
            header.name,
            Skill {
                description: header.description,
                argument_hint: header
                    .argument_hint
                    .map(|hint| hint.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|hint| !hint.is_empty()),
                body: body.to_owned(),
                resources: files,
            },
        );
    }
    Ok(Arc::new(Catalog { guidance, skills }))
}

#[cfg(test)]
mod tests {
    #[cfg(all(test, unix))]
    use std::fs::hard_link;
    #[cfg(test)]
    use std::fs::remove_file;
    #[cfg(all(test, unix))]
    use std::fs::rename;
    use std::fs::{create_dir_all, write};

    use tempfile::tempdir;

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
        let path = dir.join("ED.md");
        write(&path, "custom").unwrap();
        assert_eq!(
            Definitions::open(dir.clone())
                .turn(None)
                .unwrap()
                .prepare(&mut json!([])),
            "custom"
        );
        remove_file(&path).unwrap();
        assert!(defs.reload().unwrap_err().contains("ED.md"));
        assert!(Definitions::open(dir).turn(None).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn activation_is_scoped_to_one_turn_and_one_snapshot() {
        let temp = tempdir().unwrap();
        let root = fixture(temp.path());
        let mut defs = Definitions::open(temp.path().to_owned());
        assert_eq!(
            defs.skill_descriptions().next(),
            Some(("tighten", "文章を短くする", Some("[目標の文字数]")))
        );
        let mut auto = defs.turn(None).unwrap();
        let mut tools = json!([]);
        let prompt = auto.prepare(&mut tools);
        assert!(prompt.contains("個人設定") && prompt.contains("文章を短くする"));
        assert!(!prompt.contains("目標の文字数"));
        assert!(!prompt.contains("手順本文") && !prompt.contains("初版"));
        assert_eq!(tools[0]["name"], "use_skill");
        let read = |turn: &mut Turn, path: &str| {
            turn.invoke("read_skill_resource", &json!({"path":path})).unwrap()
        };
        let path = "references/ja/例.md";
        assert!(read(&mut auto, path)["error"].is_string());
        let args = json!({"name":"tighten"});
        assert_eq!(auto.invoke("use_skill", &args).unwrap()["instructions"], "手順本文");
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
        write(root.join(path), [0xff]).unwrap();
        write(temp.path().join("PREFERENCES.md"), "new preference").unwrap();
        assert!(defs.reload().unwrap_err().contains("例.md"));
        let mut manual = defs.turn(Some("tighten")).unwrap();
        let mut tools = json!([]);
        let prompt = manual.prepare(&mut tools);
        assert!(
            prompt.contains("個人設定") && prompt.contains("手順本文") && prompt.contains(path)
        );
        assert!(prompt.contains("$tighten"));
        assert!(!prompt.contains("目標の文字数"));
        assert!(!prompt.contains("初版"));
        assert_eq!(tools[0]["name"], "read_skill_resource");
        assert!(manual.invoke("use_skill", &args).unwrap()["error"].is_string());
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
        let temp = tempdir().unwrap();
        let root = fixture(temp.path());
        let path = temp.path().join("ED.md");
        let extra = temp.path().join("custom.md");
        write(&extra, "private").unwrap();
        let mut defs = Definitions::open(temp.path().to_owned());
        let old = defs.turn(None).unwrap();
        let plan = defs.plan_restore().unwrap();
        assert!(plan.replaces_file());
        write(&path, "external").unwrap();
        assert!(defs.restore(&plan).is_err());
        assert_eq!(read_to_string(&path).unwrap(), "external");
        let plan = defs.plan_restore().unwrap();
        let resource = root.join("assets/template.txt");
        write(&resource, [0xff]).unwrap();
        assert!(defs.restore(&plan).is_err());
        assert_eq!(read_to_string(&path).unwrap(), "external");
        assert!(
            defs.turn(None)
                .unwrap()
                .prepare(&mut json!([]))
                .starts_with("editorial policy")
        );
        write(&resource, "template").unwrap();
        defs.restore(&plan).unwrap();
        assert_eq!(read_to_string(&path).unwrap(), DEFAULT_ED);
        assert!(old.prepare(&mut json!([])).starts_with("editorial policy"));
        let restored = defs.turn(Some("tighten")).unwrap().prepare(&mut json!([]));
        assert!(restored.starts_with(DEFAULT_ED) && restored.contains("個人設定"));
        assert_eq!(read_to_string(extra).unwrap(), "private");
        assert_eq!(read_to_string(resource).unwrap(), "template");
        remove_file(&path).unwrap();
        let create = defs.plan_restore().unwrap();
        assert!(!create.replaces_file());
        write(&path, "new file").unwrap();
        assert!(defs.restore(&create).is_err());
        remove_file(&path).unwrap();
        defs.restore(&create).unwrap();
        assert_eq!(read_to_string(path).unwrap(), DEFAULT_ED);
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
        let outside = tempdir().unwrap();
        write(outside.path().join("other"), "outside").unwrap();
        hard_link(outside.path().join("other"), &link).unwrap();
        assert!(defs.reload().unwrap_err().contains("hard links"));
    }
}
