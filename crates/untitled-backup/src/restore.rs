//! The external editor lock covers planning, switching and recovery. A published
//! journal means roll back; unlinking it commits all the directory switches.
#[cfg(unix)]
use std::fs::Permissions;
use std::{
    collections::BTreeMap,
    fs::{File, Metadata, create_dir_all, read_dir, remove_dir, remove_file, symlink_metadata},
    io::{Error, ErrorKind, Result, Write},
    path::{Component, Path, PathBuf},
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{from_reader, to_writer};
use tempfile::{Builder, NamedTempFile, TempDir};
use uuid::Uuid;

use super::{
    archive::{Contents, allowed},
    command::Roots,
};

const JOURNAL: &str = ".untitled-restore.json";
const ROLES: [&str; 3] = ["state", "data", "config"];

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    roots: [PathBuf; 3],
    existing: Vec<PathBuf>,
    stamp: String,
    id: u128,
}

fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn directory(path: &Path) -> Result<bool> {
    let Some(m) = metadata(path)? else {
        return Ok(false);
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err(Error::other("Restore path contains a reparse point"));
        }
    }
    if !m.is_dir() {
        return Err(Error::other(format!("Not a real directory: {}", path.display())));
    }
    Ok(true)
}

fn layout(roots: &Roots) -> Result<[PathBuf; 3]> {
    let paths = [roots.state.clone(), roots.data.clone(), roots.config.clone()];
    for path in &paths {
        if !path.is_absolute()
            || path.file_name().is_none_or(|n| n != "untitled")
            || path.components().any(|c| c == Component::ParentDir)
            || paths.iter().any(|p| p != path && path.starts_with(p))
        {
            return Err(Error::other(format!("Unsafe restore root: {}", path.display())));
        }
        for ancestor in path.ancestors() {
            directory(ancestor)?;
        }
    }
    Ok(paths)
}

impl Plan {
    pub fn new(roots: &Roots) -> Result<Self> {
        let roots = layout(roots)?;
        let mut existing = Vec::new();
        for path in &roots {
            if directory(path)? && !existing.contains(path) {
                existing.push(path.clone());
            }
        }
        let plan = Self {
            roots,
            existing,
            stamp: Timestamp::now().strftime("%Y%m%dT%H%M%S%9fZ").to_string(),
            id: Uuid::new_v4().as_u128(),
        };
        plan.check()?;
        Ok(plan)
    }

    pub fn paths(&self) -> Vec<(PathBuf, Option<PathBuf>)> {
        self.roots
            .iter()
            .enumerate()
            .filter(|(i, path)| !self.roots[..*i].contains(path))
            .map(|(_, path)| {
                let retired = self.existing.contains(path).then(|| {
                    path.with_file_name(format!("untitled.before-restore-{}", self.stamp))
                });
                (path.clone(), retired)
            })
            .collect()
    }

    fn journal(&self) -> PathBuf {
        self.roots[0].with_file_name(JOURNAL)
    }

    fn token(&self) -> String {
        format!(".untitled-restore-{:032x}", self.id)
    }

    fn check(&self) -> Result<()> {
        if metadata(&self.journal())?.is_some() {
            return Err(Error::other("Pending restore journal"));
        }
        self.check_roots()
    }

    fn check_roots(&self) -> Result<()> {
        for (path, retired) in self.paths() {
            for ancestor in path.ancestors().skip(1) {
                directory(ancestor)?;
            }
            if directory(&path)? != retired.is_some() {
                return Err(Error::other("Restore roots changed since confirmation"));
            }
            if let Some(old) = retired
                && metadata(&old)?.is_some()
            {
                return Err(Error::new(ErrorKind::AlreadyExists, old.display().to_string()));
            }
        }
        Ok(())
    }

    pub fn apply(self, contents: &Contents) -> Result<()> {
        self.check()?;
        let stages = self.stage(&contents.files)?;
        // The journal now owns cleanup. A temporary name can be reused after a rename.
        for stage in stages {
            let _ = stage.keep();
        }
        self.commit()
    }

    fn stage(&self, files: &BTreeMap<String, Vec<u8>>) -> Result<Vec<TempDir>> {
        let mut stages = Vec::new();
        for (root, _) in self.paths() {
            let parent = root.parent().unwrap();
            create_dir_all(parent)?;
            let mut builder = Builder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(Permissions::from_mode(0o700));
            }
            let stage = builder.prefix(&self.token()).rand_bytes(0).tempdir_in(parent)?;
            File::create_new(stage.path().join(self.token()))?.sync_all()?;
            stages.push(stage);
        }
        // Publish before the first plaintext byte, not just before switching roots.
        self.publish()?;
        if let Err(error) = self.write_files(files, &stages).and_then(|()| self.check_roots()) {
            for stage in stages {
                stage.close()?;
            }
            remove_file(self.journal())?;
            return Err(error);
        }
        Ok(stages)
    }

    fn write_files(&self, files: &BTreeMap<String, Vec<u8>>, stages: &[TempDir]) -> Result<()> {
        sync_parent(&self.journal())?;
        for (key, bytes) in files {
            let invalid = || Error::other(format!("Unsafe restore entry: {key}"));
            let (role, name) = key.split_once('/').ok_or_else(invalid)?;
            let i = ROLES.iter().position(|r| *r == role).ok_or_else(invalid)?;
            let stage = self.roots[i].with_file_name(self.token());
            let name = if key == "config/ed/" { "ed" } else { name };
            if name.contains(['\\', ':', '\0'])
                || name.split('/').any(|p| matches!(p, "" | "." | ".."))
            {
                return Err(invalid());
            }
            let target = stage.join(name);
            if key == "config/ed/" {
                create_dir_all(target)?;
            } else {
                create_dir_all(target.parent().unwrap())?;
                let mut file = File::create_new(target)?;
                file.write_all(bytes)?;
                file.sync_all()?;
            }
        }
        for stage in stages {
            sync_parent(&stage.path().join(self.token()))?;
        }
        Ok(())
    }

    fn publish(&self) -> Result<()> {
        let path = self.journal();
        let mut file = NamedTempFile::new_in(path.parent().unwrap())?;
        to_writer(&mut file, self)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
        Ok(())
    }

    fn switch(&self) -> Result<()> {
        for (root, retired) in self.paths() {
            if let Some(old) = retired {
                rename(&root, &old)?;
            }
            rename(&root.with_file_name(self.token()), &root)?;
            sync_parent(&root)?;
        }
        remove_file(self.journal())
    }

    fn commit(&self) -> Result<()> {
        if let Err(error) = self.switch() {
            self.rollback().map_err(|e| {
                Error::other(format!("Restore failed ({error}); rollback pending: {e}"))
            })?;
            return Err(error);
        }
        // Commit is definitive. A leftover marker is harmless, but keep markers
        // until the journal unlink is durable in case it reappears after a crash.
        if sync_parent(&self.journal()).is_ok() {
            for (root, _) in self.paths() {
                let _ = remove_file(root.join(self.token()));
            }
        }
        Ok(())
    }

    fn rollback(&self) -> Result<()> {
        // Restore all originals before removing any staging data.
        let restore = |root: PathBuf, retired: Option<PathBuf>| -> Result<()> {
            let present = directory(&root)?;
            let installed =
                present && metadata(&root.join(self.token()))?.is_some_and(|m| m.is_file());
            let moved = retired.as_deref().map(directory).transpose()?.unwrap_or(false);
            if (retired.is_some() && !moved) != (present && !installed) {
                return Err(Error::other(format!("Ambiguous restore state: {}", root.display())));
            }
            if installed {
                rename(&root, &root.with_file_name(self.token()))?;
            }
            if moved {
                rename(retired.as_ref().unwrap(), &root)?;
            }
            sync_parent(&root)
        };
        // A blocked rename in one parent must not prevent recovery in another.
        let mut failure = None;
        for (root, retired) in self.paths().into_iter().rev() {
            if let Err(e) = restore(root, retired) {
                failure.get_or_insert(e);
            }
        }
        if let Some(e) = failure {
            return Err(e);
        }
        for (root, _) in self.paths() {
            let stage = root.with_file_name(self.token());
            let marker = stage.join(self.token());
            if !directory(&stage)?
                || !metadata(&marker)?.is_some_and(|m| m.is_file() && m.len() == 0)
            {
                continue;
            }
            // Leave the ownership marker until last so interrupted cleanup can resume.
            self.clean_stage(&root, &stage, &marker, "")?;
            remove_file(marker)?;
            remove_dir(stage)?;
            sync_parent(&root)?;
        }
        remove_file(self.journal())
    }

    fn clean_stage(&self, root: &Path, dir: &Path, marker: &Path, prefix: &str) -> Result<()> {
        for entry in read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path == marker {
                continue;
            }
            let unexpected =
                || Error::other(format!("Unexpected restore entry: {}", path.display()));
            let name = entry.file_name().into_string().map_err(|_| unexpected())?;
            let relative = format!("{prefix}{name}");
            let kind = entry.file_type()?;
            if kind.is_dir()
                && root == self.roots[2]
                && (relative == "ed" || relative.starts_with("ed/"))
                && directory(&path)?
            {
                self.clean_stage(root, &path, marker, &format!("{relative}/"))?;
                remove_dir(path)?;
            } else if kind.is_file()
                && self
                    .roots
                    .iter()
                    .zip(ROLES)
                    .any(|(base, role)| base == root && allowed(&format!("{role}/{relative}")))
            {
                remove_file(path)?;
            } else {
                return Err(unexpected());
            }
        }
        Ok(())
    }
}

pub(crate) fn recover(roots: &Roots) -> Result<()> {
    let journal = roots.state.with_file_name(JOURNAL);
    let Some(m) = metadata(&journal)? else {
        return Ok(());
    };
    if !m.is_file() || m.len() > 256 * 1024 {
        return Err(Error::other("Invalid restore journal"));
    }
    let paths = layout(roots)?;
    let plan: Plan = from_reader(File::open(journal)?)?;
    if plan.roots != paths
        || plan.existing.iter().any(|p| !paths.contains(p))
        || plan.stamp.len() != 25
        || !plan
            .stamp
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'T' | b'Z'))
    {
        return Err(Error::other("Restore journal does not match editor directories"));
    }
    Plan { roots: paths, ..plan }.rollback()
}

fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path.parent().unwrap())?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

// std::fs::rename can silently overwrite an empty directory on Unix.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename(from: &Path, to: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    Ok(renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn rename(from: &Path, to: &Path) -> Result<()> {
    if metadata(to)?.is_some() {
        return Err(Error::new(ErrorKind::AlreadyExists, to.display().to_string()));
    }
    std::fs::rename(from, to)
}

#[cfg(test)]
mod tests;
