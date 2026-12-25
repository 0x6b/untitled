//! Only saved overrides and user resources travel. Never serialize the live catalog.
use std::{collections::BTreeSet, io, sync::Mutex};

use untitled_sync::settings::{Settings, Version};
use uuid::Uuid;

use super::*;

pub(super) static LOCK: Mutex<()> = Mutex::new(());
const STATE: &str = ".ed-sync.json";
// The first shipped ED.md predates the current guidance. Do not export it as a user edit.
const ORIGINAL_ED: &str = "fcc69d40411a4ccf13fc45b475160923d2ebfa415be2c5ff227a2939e58c8ea8";

#[derive(Serialize, Deserialize)]
struct Replica {
    actor: Uuid,
    heads: Settings,
    // Disk may differ from every incoming head while a conflict is unresolved.
    disk: BTreeMap<String, String>,
}

fn hash(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_string()
}

fn valid(path: &str) -> Result<(), String> {
    if matches!(path, "ED.md" | "PREFERENCES.md") {
        return Ok(());
    }
    let Some((name, file)) = path.strip_prefix("skills/").and_then(|p| p.split_once('/')) else {
        return Err("Invalid Ed path".into());
    };
    validate_name(name)?;
    if file == "SKILL.md" {
        return Ok(());
    }
    if !(file.starts_with("references/") || file.starts_with("assets/"))
        || file.split('/').any(|s| {
            s.is_empty()
                || s.starts_with('.')
                || s.ends_with(['.', ' '])
                || s.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
                || s.contains(char::is_control)
        })
        || (name == "help" && HELP_REFERENCES.iter().any(|(p, _)| p.eq_ignore_ascii_case(file)))
    {
        return Err("Invalid Ed resource".into());
    }
    Ok(())
}

impl Replica {
    fn read(dir: &Path) -> Result<Self, String> {
        let path = dir.join(STATE);
        if !exists(&path)? {
            return Ok(Self {
                actor: Uuid::now_v7(),
                heads: Settings::new(),
                disk: BTreeMap::new(),
            });
        }
        serde_json::from_reader(regular_file(&path)?).map_err(|e| e.to_string())
    }

    fn save(&self, dir: &Path) -> Result<(), String> {
        let mut tmp = NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut tmp, self).map_err(|e| e.to_string())?;
        tmp.persist(dir.join(STATE)).map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn conflict(heads: &[Version]) -> bool {
    heads.windows(2).any(|v| v[0].text != v[1].text)
}

pub fn exchange(dir: &Path, incoming: Option<Settings>) -> io::Result<(Settings, bool, usize)> {
    let _guard = LOCK.lock().unwrap();
    reconcile(dir, incoming, None).map_err(io::Error::other)
}

fn reconcile(
    dir: &Path,
    incoming: Option<Settings>,
    resolve: Option<&str>,
) -> Result<(Settings, bool, usize), String> {
    let mut defs = Definitions::open_locked(dir.to_owned());
    let catalog = defs.catalog.as_ref().map_err(Clone::clone)?;
    // Snapshot the same absolute paths that apply_files rechecks before writing.
    let dir = &absolute(dir).map_err(|e| e.to_string())?;
    let mut state = Replica::read(dir)?;
    let mut paths = BTreeSet::from(["ED.md".to_owned(), "PREFERENCES.md".to_owned()]);
    for (name, skill) in &catalog.skills {
        if skill.local {
            paths.insert(format!("skills/{name}/SKILL.md"));
        }
        for (file, value) in &skill.resources {
            if matches!(value, Cow::Owned(_)) && !file.split('/').any(|s| s.starts_with('.')) {
                paths.insert(format!("skills/{name}/{file}"));
            }
        }
    }
    paths.extend(state.disk.keys().cloned());
    paths.extend(state.heads.keys().cloned());
    let incoming = incoming.unwrap_or_default();
    paths.extend(incoming.keys().cloned());
    let mut names = BTreeSet::new();
    let mut originals = BTreeMap::new();
    let mut changed = false;
    for path in paths {
        valid(&path)?;
        if !names.insert(path.to_lowercase()) {
            return Err("Ed paths differ only in case".into());
        }
        let file = RestoreFile::read(dir, &path, "")?;
        let saved = file
            .previous
            .as_deref()
            .map(std::str::from_utf8)
            .transpose()
            .map_err(|e| e.to_string())?;
        let stamp = saved.map(hash);
        let builtin = builtin_file(&path);
        let resolving = resolve == Some(&path);
        if stamp.as_ref() != state.disk.get(&path) || resolving {
            // Old installations wrote bundled files verbatim. They are not new user edits.
            if !state.heads.contains_key(&path)
                && !state.disk.contains_key(&path)
                && let Some(stamp) = &stamp
                && (saved == builtin || (path == "ED.md" && stamp == ORIGINAL_ED))
            {
                state.disk.insert(path.clone(), stamp.clone());
            } else {
                let heads = state.heads.entry(path.clone()).or_default();
                let base = heads
                    .iter()
                    .filter(|h| h.text.is_some())
                    .find_map(|h| h.builtin.clone())
                    .or_else(|| builtin.map(hash));
                if conflict(heads) && !resolving {
                    // Saving a draft of a resolution must not silently discard unseen versions.
                    let parents: Vec<_> = heads
                        .iter()
                        .filter(|h| h.text.as_deref().map(hash).as_ref() == state.disk.get(&path))
                        .cloned()
                        .collect();
                    Version::edit(Uuid::now_v7(), &parents, saved.map(str::to_owned), base)
                        .merge(heads)?;
                } else {
                    let next = Version::edit(state.actor, heads, saved.map(str::to_owned), base);
                    *heads = vec![next];
                }
                state.disk.remove(&path);
                if let Some(stamp) = stamp {
                    state.disk.insert(path.clone(), stamp);
                }
            }
            changed = true;
        }
        originals.insert(path, file);
    }
    for (path, versions) in incoming {
        if versions.is_empty() || versions.len() > 128 {
            return Err("Invalid Ed heads".into());
        }
        let heads = state.heads.entry(path).or_default();
        let old = heads.clone();
        for version in versions {
            if version.text.as_ref().is_some_and(|t| t.len() > 1024 * 1024 || t.contains('\0')) {
                return Err("Invalid Ed content".into());
            }
            version.merge(heads)?;
        }
        changed |= *heads != old;
    }
    let mut updates = Vec::new();
    let mut conflicts = 0;
    for (path, heads) in &state.heads {
        if conflict(heads) {
            conflicts += 1;
            continue;
        }
        let file = originals.get(path).ok_or("Missing Ed path")?;
        if heads.is_empty() {
            return Err("Missing Ed revision".into());
        }
        let text = heads[0].text.as_deref();
        if file.previous.as_deref() != text.map(str::as_bytes) {
            state.disk.remove(path);
            if let Some(text) = text {
                state.disk.insert(path.clone(), hash(text));
            }
            updates.push(originals.remove(path).unwrap());
        }
    }
    if !updates.is_empty() {
        // Validate the complete candidate before touching any live file.
        let staging = tempdir_in(dir).map_err(|e| e.to_string())?;
        for (path, bytes) in originals
            .iter()
            .filter_map(|(p, f)| f.previous.as_deref().map(|b| (p, b)))
            .chain(updates.iter().filter_map(|f| {
                state.heads[&f.relative][0].text.as_ref().map(|t| (&f.relative, t.as_bytes()))
            }))
        {
            let target = staging.path().join(path);
            create_dir_all(target.parent().unwrap()).map_err(|e| e.to_string())?;
            fs::write(target, bytes).map_err(|e| e.to_string())?;
        }
        load(staging.path())?;
        defs.apply_files(
            &updates,
            |file| state.heads[&file.relative][0].text.as_deref(),
            || state.save(dir),
        )?;
    } else if changed {
        state.save(dir)?;
    }
    Ok((state.heads, !updates.is_empty(), conflicts))
}

impl Definitions {
    pub(super) fn check_builtins(&mut self) {
        self.updated.clear();
        if let Ok(dir) = self.directory()
            && let Ok(state) = Replica::read(dir)
        {
            for (path, heads) in state.heads {
                if let Some(content) = builtin_file(&path)
                    && self.directory.join(&path).is_file()
                    && heads.iter().any(|v| v.builtin.as_ref().is_some_and(|h| h != &hash(content)))
                {
                    self.updated.insert(path);
                }
            }
        }
    }

    pub fn conflicts(&self) -> Result<String, String> {
        let state = Replica::read(self.directory()?)?;
        let mut report = String::new();
        for (path, heads) in state.heads.iter().filter(|(_, h)| conflict(h)) {
            writeln!(report, "# {path}\n\nSave your merged file, then run /ed resolve {path}")
                .unwrap();
            for (i, version) in heads.iter().enumerate() {
                writeln!(
                    report,
                    "\n## Version {}\n\n{}\n",
                    i + 1,
                    version.text.as_deref().unwrap_or("(deleted)")
                )
                .unwrap();
            }
        }
        Ok(report)
    }

    pub fn resolve(&mut self, path: &str) -> Result<usize, String> {
        let _guard = LOCK.lock().unwrap();
        let dir = self.directory()?;
        if !Replica::read(dir)?.heads.get(path).is_some_and(|h| conflict(h)) {
            return Err("No such Ed conflict".into());
        }
        let (_, _, remaining) = reconcile(dir, None, Some(path))?;
        drop(_guard);
        self.reload()?;
        Ok(remaining)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{read_to_string, remove_file, write};

    use super::*;

    #[test]
    fn relay_keeps_concurrent_edits_and_remembers_resolved_deletions() {
        let dir = tempfile::tempdir().unwrap();
        // Exercise a noncanonical relay path even on systems without Windows path prefixes.
        let [a, b, relay] = ["a", "b", "a/../relay"].map(|p| dir.path().join(p));
        let snapshot = |root: &Path| exchange(root, None).unwrap().0;
        assert!(snapshot(&a).is_empty());
        write(a.join("ED.md"), "Shared policy").unwrap();
        write(a.join("PREFERENCES.md"), "short").unwrap();
        write(a.join("private.txt"), "private").unwrap();
        let glossary = "skills/translate/references/terms.md";
        create_dir_all(a.join("skills/translate/references")).unwrap();
        write(a.join(glossary), "cat").unwrap();
        let original = snapshot(&a);
        assert_eq!(original.len(), 3);
        exchange(&relay, Some(original.clone())).unwrap();
        exchange(&b, Some(snapshot(&relay))).unwrap();
        assert_eq!(read_to_string(b.join(glossary)).unwrap(), "cat");
        assert!(!b.join("skills/translate/SKILL.md").exists());
        let mut defs = Definitions::open(b.clone());
        let old = defs.turn(None).unwrap();
        remove_file(a.join("ED.md")).unwrap();
        write(a.join(glossary), "猫").unwrap();
        write(b.join("ED.md"), "other policy").unwrap();
        write(b.join("PREFERENCES.md"), "long").unwrap();
        let (_, changed, conflicts) = exchange(&b, Some(snapshot(&a))).unwrap();
        assert!(changed && conflicts == 1);
        assert_eq!(read_to_string(b.join("ED.md")).unwrap(), "other policy");
        assert_eq!(read_to_string(b.join(glossary)).unwrap(), "猫");
        assert!(defs.conflicts().unwrap().contains("(deleted)"));
        exchange(&relay, Some(snapshot(&b))).unwrap();
        exchange(&a, Some(snapshot(&relay))).unwrap();
        assert!(!a.join("ED.md").exists());
        assert_eq!(read_to_string(a.join("PREFERENCES.md")).unwrap(), "long");
        Definitions::open(a.clone()).resolve("ED.md").unwrap();
        exchange(&b, Some(snapshot(&a))).unwrap();
        exchange(&b, Some(original)).unwrap();
        assert!(!b.join("ED.md").exists());
        assert!(defs.conflicts().unwrap().is_empty());
        defs.reload().unwrap();
        assert!(old.prepare(&mut vec![]).starts_with("Shared policy"));
        assert!(
            defs.turn(None)
                .unwrap()
                .prepare(&mut vec![])
                .starts_with(builtin_file("ED.md").unwrap())
        );
    }

    #[test]
    fn invalid_batches_never_publish_partial_settings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ed");
        let actor = Uuid::now_v7();
        let version = |s: &str| vec![Version::edit(actor, &[], Some(s.into()), None)];
        for path in [
            "../escape",
            "skills/x/references/../../escape",
            "skills/x/SKILL.md",
            "skills/help/references/USAGE.md",
        ] {
            let batch = Settings::from([
                ("ED.md".into(), version("replacement")),
                (path.into(), version("invalid")),
            ]);
            assert!(exchange(&root, Some(batch)).is_err());
            assert!(!root.join("ED.md").exists());
        }
        write(root.join("ED.md"), builtin_file("ED.md").unwrap()).unwrap();
        assert!(exchange(&root, None).unwrap().0.is_empty());
    }
}
