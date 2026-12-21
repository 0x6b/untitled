use ignore::gitignore::GitignoreBuilder;

use super::*;

#[derive(Clone, Debug)]
pub enum FileOperation {
    Create { path: String, text: String },
    Move { from: String, path: String, text: Arc<String> },
    SaveScratch { path: String, text: Arc<String> },
}

pub struct PendingFileOperation {
    root: PathBuf,
    operation: FileOperation,
    document: Option<DocumentId>,
    baseline: Option<Arc<String>>,
}

impl PendingFileOperation {
    pub fn operation(&self) -> &FileOperation {
        &self.operation
    }
}

fn project_path(root: &Path, relative: &str, directory: bool) -> Result<PathBuf> {
    let mut path = root.to_owned();
    if relative.contains([':', '\\'])
        || relative.contains(char::is_control)
        || relative
            .split('/')
            .any(|p| p.is_empty() || p.starts_with('.') || p.ends_with([' ', '.']))
        || root.canonicalize()? != root
    {
        return Err(Error::other("Expected a visible Project-relative path"));
    }
    let target = root.join(relative);
    for part in relative.split('/') {
        let mut rules = GitignoreBuilder::new(&path);
        for name in [".gitignore", ".ignore"] {
            let file = path.join(name);
            if file.try_exists()?
                && !file.is_symlink()
                && let Some(err) = rules.add(file)
            {
                return Err(Error::other(err));
            }
        }
        if rules
            .build()
            .map_err(Error::other)?
            .matched_path_or_any_parents(&target, directory)
            .is_ignore()
        {
            return Err(Error::other("Ignored Project path"));
        }
        path.push(part);
        if (directory || path != target)
            && (path.is_symlink() || path.canonicalize()? != path || !path.is_dir())
        {
            return Err(Error::other("Expected an existing Project directory without links"));
        }
    }
    Ok(target)
}

impl Editor {
    fn is_project_scratch(&self) -> bool {
        self.path.as_os_str().is_empty()
            && self.ghosttext_source.is_none()
            && !self.ghosttext_connected
    }
}

fn source_text(path: &Path) -> Result<Arc<String>> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 || path.canonicalize()? != path {
        return Err(Error::other("Expected a regular Project text file up to 2 MiB"));
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
        return Err(Error::other("Cannot move a linked file"));
    }
    let text = fs::read_to_string(path)?;
    if text.contains('\0') {
        return Err(Error::other("Cannot move a binary file"));
    }
    Ok(Arc::new(text))
}

impl Session {
    pub fn prepare_file_operation(&self, operation: FileOperation) -> Result<PendingFileOperation> {
        let root = self.project_root().ok_or_else(|| Error::other("No active Project"))?;
        let (path, text) = match &operation {
            FileOperation::Create { path, text } => (path, text),
            FileOperation::Move { path, text, .. } | FileOperation::SaveScratch { path, text } => {
                (path, text.as_ref())
            }
        };
        if text.contains('\0') || text.len() > 2 * 1024 * 1024 {
            return Err(Error::other("Expected Project text up to 2 MiB"));
        }
        let to = project_path(root, path, false)?;
        let parked = |path: &Path| {
            self.parked.iter().any(|w| {
                w.saved.iter().any(|t| t.path == path) || w.tabs.iter().any(|t| t.path == path)
            })
        };
        if to.try_exists()?
            || to.is_symlink()
            || parked(&to)
            || self.tabs.iter().any(|e| e.path == to)
        {
            return Err(Error::other("Destination already exists or is open"));
        }
        if let Some(db) = &self.sqlite_history
            && untitled_store::has_binding(db, &to)?
        {
            return Err(Error::other("Destination already has history"));
        }
        let stale = || Error::other("Source changed; request a new proposal");
        let (tab, baseline) = match &operation {
            FileOperation::Create { .. } => (None, None),
            FileOperation::SaveScratch { .. } => {
                let tab = self.tabs.get(self.panes.active()).ok_or_else(stale)?;
                if !tab.is_project_scratch() || *tab.buffer.text != *text {
                    return Err(stale());
                }
                (Some(tab), None)
            }
            FileOperation::Move { from, .. } => {
                let from = project_path(root, from, false)?;
                let disk = source_text(&from)?;
                let tab = self.tabs.iter().find(|e| e.path == from);
                if parked(&from)
                    || tab.is_some_and(|e| e.buffer.baseline.as_ref() != Some(&disk))
                    || tab.map_or(&disk, |e| &e.buffer.text).as_ref() != text
                {
                    return Err(stale());
                }
                (tab, Some(disk))
            }
        };
        Ok(PendingFileOperation {
            root: root.to_owned(),
            operation,
            baseline,
            document: tab.map(|e| e.buffer.document_id().clone()),
        })
    }

    pub fn apply_file_operation(&mut self, pending: PendingFileOperation) -> Result<()> {
        if self.project_root() != Some(&pending.root) {
            return Err(Error::other("Project changed"));
        }
        // Drain older autosaves before moving a binding, including the first
        // checkpoint of a newly opened document. This never saves dirty text to disk.
        if matches!(pending.operation, FileOperation::Move { .. })
            && let Some(db) = &self.sqlite_history
        {
            self.persist(db)?;
        }
        let checked = self.prepare_file_operation(pending.operation)?;
        if checked.document != pending.document || checked.baseline != pending.baseline {
            return Err(Error::other("Source changed; request a new proposal"));
        }
        match checked.operation {
            FileOperation::Create { path, text } => {
                persist_document(&checked.root.join(path), &text, false)
            }
            FileOperation::SaveScratch { path, .. } => {
                self.active().save_to(checked.root.join(path))
            }
            FileOperation::Move { from, path, .. } => {
                self.move_document(&checked.root.join(from), &checked.root.join(path))
            }
        }
    }

    fn move_document(&mut self, from: &Path, to: &Path) -> Result<()> {
        rename_exclusive(from, to)?;
        if let Some(db) = &self.sqlite_history
            && let Err(err) = untitled_store::move_binding(db, from, to, |state| {
                let mut editor = decode_editor(state)?;
                if editor.path != from {
                    return Err(Error::other("Document path changed"));
                }
                editor.path = to.to_owned();
                Ok(serde_json::to_vec(&CheckpointKind::Sqlite.capture(&editor))?)
            })
        {
            rename_exclusive(to, from).map_err(|rollback| {
                Error::other(format!(
                    "History update failed ({err}); file left at {}: {rollback}",
                    to.display()
                ))
            })?;
            return Err(err);
        }
        for tab in self.tabs.iter_mut().chain(&mut self.closed_tabs).filter(|e| e.path == from) {
            tab.path = to.to_owned();
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_exclusive(from: &Path, to: &Path) -> Result<()> {
    use rustix::fs::{Mode, OFlags, RenameFlags, open, openat, renameat_with};
    // Resolve canonical absolute parents one directory at a time so a link
    // substituted after validation cannot redirect the rename or its rollback.
    let parent = |path: &Path| {
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY;
        let dir = open("/", flags, Mode::empty())?;
        path.parent()
            .unwrap()
            .iter()
            .skip(1)
            .try_fold(dir, |dir, part| openat(dir, part, flags, Mode::empty()))
    };
    Ok(renameat_with(
        parent(from)?,
        from.file_name().unwrap(),
        parent(to)?,
        to.file_name().unwrap(),
        RenameFlags::NOREPLACE,
    )?)
}

#[cfg(windows)]
fn rename_exclusive(from: &Path, to: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileW(from: *const u16, to: *const u16) -> i32;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    if unsafe { MoveFileW(wide(from).as_ptr(), wide(to).as_ptr()) } == 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn rename_exclusive(_: &Path, _: &Path) -> Result<()> {
    Err(Error::other("Exclusive rename unavailable on this platform"))
}

#[test]
fn failed_history_update_restores_source_without_overwriting() -> Result<()> {
    let root = temp_project()?;
    let from = root.path().join("old.md");
    let to = root.path().join("new.md");
    fs::write(&from, "original")?;
    let mut s = Session::restore(&root.path().join("session.sqlite"))?;
    s.open_folder(root.path())?;
    s.add(Some(from.clone()))?;
    s.sqlite_history = Some(root.path().join("missing.sqlite"));
    assert!(s.move_document(&from, &to).is_err());
    assert_eq!(s.active().path, from);
    assert_eq!(fs::read_to_string(&from)?, "original");
    assert!(!to.exists());
    fs::write(&to, "occupied")?;
    assert!(rename_exclusive(&from, &to).is_err());
    assert_eq!(fs::read_to_string(&to)?, "occupied");
    assert_eq!(fs::read_to_string(&from)?, "original");
    Ok(())
}

#[test]
fn file_operations_recheck_project_paths_and_contents() -> Result<()> {
    let root = temp_project()?;
    let mut s = Session::default();
    let create = |path: &str| FileOperation::Create { path: path.into(), text: "雨".into() };
    assert!(s.prepare_file_operation(create("new.md")).is_err());
    s.open_folder(root.path())?;
    fs::create_dir(root.path().join("notes"))?;
    fs::write(root.path().join(".gitignore"), "*.tmp\n")?;
    for path in [
        "../out",
        "/out",
        "C:/out",
        "notes/../out",
        "notes/hidden.tmp",
        ".git/config",
        "missing/new",
    ] {
        assert!(s.prepare_file_operation(create(path)).is_err(), "{path}");
    }
    let file = root.path().join("notes/file.md");
    let pending = s.prepare_file_operation(create("notes/file.md"))?;
    fs::write(&file, "other")?;
    assert!(s.apply_file_operation(pending).is_err());
    assert_eq!(fs::read_to_string(&file)?, "other");
    let pending = s.prepare_file_operation(FileOperation::Move {
        from: "notes/file.md".into(),
        path: "move.md".into(),
        text: Arc::new("other".into()),
    })?;
    fs::write(&file, "external change")?;
    assert!(s.apply_file_operation(pending).is_err());
    assert!(!root.path().join("move.md").exists());
    let pending = s.prepare_file_operation(create("new.md"))?;
    let other = temp_project()?;
    s.open_folder(other.path())?;
    assert!(s.apply_file_operation(pending).is_err());
    assert!(!other.path().join("new.md").exists());
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn replaced_parent_cannot_redirect_an_approved_file() -> Result<()> {
    let root = temp_project()?;
    let outside = tempdir()?;
    let mut s = Session::default();
    s.open_folder(root.path())?;
    let parent = root.path().join("notes");
    fs::create_dir(&parent)?;
    let pending = s.prepare_file_operation(FileOperation::Create {
        path: "notes/file.md".into(),
        text: "text".into(),
    })?;
    fs::remove_dir(&parent)?;
    std::os::unix::fs::symlink(outside.path(), parent)?;
    assert!(s.apply_file_operation(pending).is_err());
    assert!(!outside.path().join("file.md").exists());
    Ok(())
}
