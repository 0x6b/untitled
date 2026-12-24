#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(all(all(test, unix), test))]
use std::os::unix::fs::symlink;
use std::{ffi::OsStr, path::MAIN_SEPARATOR};

#[cfg(unix)]
use fs::File;
#[cfg(test)]
use fs::create_dir;
#[cfg(all(all(test, unix), test))]
use fs::remove_dir;
#[cfg(test)]
use fs::write;
use ignore::gitignore::GitignoreBuilder;
use serde_json::to_vec;
use untitled_store::{has_binding, move_binding};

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

    pub(in crate::editor) fn project_completion_dir(&self, dir: &str) -> Option<PathBuf> {
        let root = self.workspace_root.as_ref()?;
        if dir.is_empty() {
            return (root.canonicalize().ok()? == *root).then(|| root.clone());
        }
        project_path(root, dir.strip_suffix('/')?, true).ok()
    }
}

fn source_text(path: &Path) -> Result<Arc<String>> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 || path.canonicalize()? != path {
        return Err(Error::other("Expected a regular Project text file up to 2 MiB"));
    }
    #[cfg(unix)]
    if MetadataExt::nlink(&meta) != 1 {
        return Err(Error::other("Cannot move a linked file"));
    }
    let text = fs::read_to_string(path)?;
    if text.contains('\0') {
        return Err(Error::other("Cannot move a binary file"));
    }
    Ok(Arc::new(text))
}

impl Session {
    pub fn prompt_file_command(&mut self, command: Builtin, relative: &str) {
        let name = match command {
            Builtin::Write => "w",
            Builtin::WriteQuit => "wq",
            _ => match command.file_command_name() {
                Some(name) => name,
                None => return,
            },
        };
        let e = self.active();
        e.finish_command();
        e.set_mode(Mode::Command);
        e.cmd = format!("{name} {relative}");
        if matches!(command, Builtin::RenameFile | Builtin::MoveFile)
            && let Some(file) = Path::new(relative).file_name()
        {
            let offset = if command == Builtin::RenameFile {
                Path::new(file).file_stem().map_or(0, OsStr::len)
            } else {
                0
            };
            e.prompt_cursor = Some(e.cmd.len() - file.len() + offset);
        }
    }

    pub(in crate::editor) fn file_command(&mut self, command: Builtin, arg: &str) -> Result<()> {
        let root = self.project_root().ok_or_else(|| Error::other("No active Project"))?;
        let path = arg.to_owned();
        let current = || {
            self.tabs
                .get(self.panes.active())
                .ok_or_else(|| Error::other("No document open"))
        };
        let operation = match command {
            Builtin::NewFile => FileOperation::Create { path, text: String::new() },
            Builtin::RenameFile | Builtin::MoveFile => {
                let tab = current()?;
                let from = tab
                    .path
                    .strip_prefix(root)
                    .ok()
                    .and_then(Path::to_str)
                    .ok_or_else(|| Error::other("Expected an open Project file"))?;
                FileOperation::Move {
                    from: from.replace(MAIN_SEPARATOR, "/"),
                    path,
                    text: tab.buffer.text.clone(),
                }
            }
            _ => unreachable!(),
        };
        let destination = root.join(arg);
        let pending = self.prepare_file_operation(operation)?;
        self.apply_file_operation(pending)?;
        if command == Builtin::NewFile {
            self.add(Some(destination))?;
        }
        Ok(())
    }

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
            && has_binding(db, &to)?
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
                persist_document(&checked.root.join(path), &text, None)
            }
            FileOperation::SaveScratch { path, .. } => {
                self.active().save_to(checked.root.join(path), true)
            }
            FileOperation::Move { from, path, .. } => self.move_document(
                &checked.root.join(from),
                &checked.root.join(path),
                checked.baseline.unwrap().as_bytes(),
            ),
        }
    }

    fn move_document(&mut self, from: &Path, to: &Path, original: &[u8]) -> Result<()> {
        if let Some(db) = &self.sqlite_history {
            let journal = journal_move(db, from, to, original)?;
            if let Err(err) = rename_exclusive(from, to) {
                fs::remove_file(journal)?;
                return Err(err);
            }
            if let Err(err) = relocate(db, from, to) {
                rename_exclusive(to, from).map_err(|rollback| {
                    Error::other(format!(
                        "History update failed ({err}); file left at {}: {rollback}",
                        to.display()
                    ))
                })?;
                fs::remove_file(journal)?;
                return Err(err);
            }
            // Both changes committed. Startup can retire a leftover journal.
            let _ = fs::remove_file(journal);
        } else {
            rename_exclusive(from, to)?;
        }
        for tab in self
            .tabs
            .iter_mut()
            .chain(&mut self.closed_tabs)
            .filter(|e| e.path == from)
        {
            to.clone_into(&mut tab.path);
        }
        Ok(())
    }
}

fn relocate(db: &Path, from: &Path, to: &Path) -> Result<()> {
    move_binding(db, from, to, |state| {
        let mut editor = decode_editor(state)?;
        if editor.path != from {
            return Err(Error::other("Document path changed"));
        }
        to.clone_into(&mut editor.path);
        Ok(to_vec(&CheckpointKind::Sqlite.capture(&editor))?)
    })
}

#[derive(Serialize, Deserialize)]
struct MoveJournal {
    from: PathBuf,
    to: PathBuf,
    digest: [u8; 32],
}

fn journal_move(db: &Path, from: &Path, to: &Path, original: &[u8]) -> Result<PathBuf> {
    let path = db.with_extension("move.json");
    let entry = MoveJournal {
        from: from.into(),
        to: to.into(),
        digest: hash(original).into(),
    };
    stage_json(&path, &entry)?.persist_noclobber(&path)?;
    #[cfg(unix)]
    File::open(path.parent().unwrap())?.sync_all()?;
    Ok(path)
}

// Replay only the SQLite half. Never rename a user's files based on a journal.
pub(super) fn recover_move(db: &Path) -> Result<()> {
    let path = db.with_extension("move.json");
    let Some(MoveJournal { from, to, digest }) = load(&path)? else { return Ok(()) };
    if has_binding(db, &from)? {
        let moved = !from.try_exists()?;
        let current = if moved { &to } else { &from };
        if from.is_symlink()
            || !source_text(current).is_ok_and(|text| hash(text.as_bytes()).as_bytes() == &digest)
        {
            return Err(Error::other(format!(
                "Cannot verify interrupted move from {} to {}; check {}",
                from.display(),
                to.display(),
                path.display()
            )));
        }
        if moved {
            relocate(db, &from, &to)?;
        }
    }
    fs::remove_file(path)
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
fn project_file_commands_create_move_and_save_in_place() -> Result<()> {
    let root = temp_project()?;
    create_dir(root.path().join("notes"))?;
    let mut s = Session::default();
    s.open_folder(root.path())?;
    assert!(s.tabs.is_empty());
    s.prompt_file_command(Builtin::NewFile, "notes/第一 章.md");
    s.submit_command(&mut Vec::new(), |_| unreachable!());
    let first = root.path().join("notes/第一 章.md");
    assert_eq!(s.active().path, first);
    assert_eq!(fs::read_to_string(&first)?, "");
    let id = s.active().buffer.document_id().clone();
    for key in [K::Char('i'), K::Char('雨'), K::Esc] {
        s.active().key(key);
    }
    for (command, path) in
        [(Builtin::RenameFile, "notes/second.md"), (Builtin::MoveFile, "third.md")]
    {
        let old = s.active().path.clone();
        s.builtin(command, path);
        assert!(!old.exists());
        assert_eq!(s.active().path, root.path().join(path));
        assert_eq!(fs::read_to_string(&s.active().path)?, "");
        assert!(s.active().buffer.document_id() == &id);
        assert_eq!(s.active().buffer.text.as_str(), "雨");
        assert!(s.active().buffer.dirty);
    }
    s.builtin(Builtin::NewInProject, "");
    s.active().key(K::Char('雪'));
    s.active().key(K::Esc);
    s.builtin(Builtin::Write, "notes/draft.md");
    assert_eq!(s.tabs.len(), 2);
    assert_eq!(s.active().path, root.path().join("notes/draft.md"));
    assert_eq!(fs::read_to_string(&s.active().path)?, "雪\n");
    assert!(!s.active().buffer.dirty);
    Ok(())
}

#[test]
fn project_file_prompts_complete_only_visible_project_paths() -> Result<()> {
    let root = temp_project()?;
    create_dir(root.path().join("notes"))?;
    write(root.path().join("notes/猫.md"), "")?;
    write(root.path().join("notes/猫.tmp"), "")?;
    write(root.path().join(".gitignore"), "*.tmp\n")?;
    let mut s = Session::default();
    s.open_folder(root.path())?;
    for name in ["new-file", "rename-file", "move-file"] {
        let (command, arg) = Builtin::parse(name).unwrap();
        s.builtin(command, arg);
        let e = s.active();
        assert!(e.mode() == Mode::Command);
        assert_eq!(e.cmd, format!("{name} "));
        assert!(e.japanese_prompt());
        e.key(K::Tab);
        assert_eq!(e.cmd, format!("{name} notes/"));
        e.key(K::Tab);
        assert_eq!(e.cmd, format!("{name} notes/猫.md"));
        assert_eq!(Builtin::parse(&e.cmd), Some((command, "notes/猫.md")));
    }
    s.prompt_file_command(Builtin::NewFile, "../");
    s.active().key(K::Tab);
    assert_eq!(s.active().cmd, "new-file ../");
    Ok(())
}

#[test]
fn project_file_commands_reject_wrong_source_and_unsafe_paths() -> Result<()> {
    let root = temp_project()?;
    let mut s = Session::default();
    s.new_scratch();
    s.builtin(Builtin::NewFile, "other.md");
    assert_eq!(s.active().msg, "No active Project");
    s.open_folder(root.path())?;
    s.builtin(Builtin::MoveFile, "other.md");
    assert_eq!(s.active().msg, "No document open");
    s.new_scratch();
    s.builtin(Builtin::MoveFile, "other.md");
    assert_eq!(s.active().msg, "Expected an open Project file");
    s.builtin(Builtin::NewFile, "../other.md");
    assert_eq!(s.active().msg, "Expected a visible Project-relative path");
    write(root.path().join("file.md"), "text")?;
    s.builtin(Builtin::NewFile, "file.md");
    assert_eq!(s.active().msg, "Destination already exists or is open");
    assert!(!root.path().join("other.md").exists());
    assert_eq!(fs::read_to_string(root.path().join("file.md"))?, "text");
    Ok(())
}

#[test]
fn failed_history_update_restores_source_without_overwriting() -> Result<()> {
    let root = temp_project()?;
    let from = root.path().join("old.md");
    let to = root.path().join("new.md");
    write(&from, "original")?;
    let mut s = Session::restore(&root.path().join("session.sqlite"))?;
    s.open_folder(root.path())?;
    s.add(Some(from.clone()))?;
    s.sqlite_history = Some(root.path().join("missing.sqlite"));
    assert!(s.move_document(&from, &to, b"original").is_err());
    assert_eq!(s.active().path, from);
    assert_eq!(fs::read_to_string(&from)?, "original");
    assert!(!to.exists());
    write(&to, "occupied")?;
    assert!(rename_exclusive(&from, &to).is_err());
    assert_eq!(fs::read_to_string(&to)?, "occupied");
    assert_eq!(fs::read_to_string(&from)?, "original");
    Ok(())
}

#[test]
fn interrupted_move_reconciles_history_without_replacing_external_edits() -> Result<()> {
    let root = temp_project()?;
    let db = root.path().join("session.sqlite");
    let from = root.path().join("old.md");
    let to = root.path().join("new.md");
    write(&from, "original")?;
    let mut s = Session::restore(&db)?;
    s.open_folder(root.path())?;
    s.add(Some(from.clone()))?;
    assert!(s.active().apply_review_edits(&[(0..8, "original", "draft original")]));
    s.persist(&db)?;
    drop(s);
    let journal = journal_move(&db, &from, &to, b"original")?;
    assert_eq!(Session::restore(&db)?.active().path, from);
    assert!(!journal.exists());
    journal_move(&db, &from, &to, b"original")?;
    rename_exclusive(&from, &to)?;
    write(&from, "unrelated")?;
    assert!(Session::restore(&db).is_err());
    assert_eq!(fs::read_to_string(&from)?, "unrelated");
    remove_file(&from)?;
    write(&to, "external")?;
    assert!(Session::restore(&db).is_err());
    assert!(journal.exists() && has_binding(&db, &from)?);
    assert_eq!(fs::read_to_string(&to)?, "external");
    write(&to, "original")?;
    let mut restored = Session::restore(&db)?;
    assert_eq!(restored.active().path, to);
    assert_eq!(restored.active().buffer.text(), "draft original");
    assert!(restored.active().buffer.is_dirty());
    assert!(!journal.exists() && !has_binding(&db, &from)?);
    journal_move(&db, &from, &to, b"original")?;
    assert_eq!(Session::restore(&db)?.active().path, to);
    assert!(!journal.exists());
    Ok(())
}

#[test]
fn file_operations_recheck_project_paths_and_contents() -> Result<()> {
    let root = temp_project()?;
    let mut s = Session::default();
    let create = |path: &str| FileOperation::Create { path: path.into(), text: "雨".into() };
    assert!(s.prepare_file_operation(create("new.md")).is_err());
    s.open_folder(root.path())?;
    create_dir(root.path().join("notes"))?;
    write(root.path().join(".gitignore"), "*.tmp\n")?;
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
    write(&file, "other")?;
    assert!(s.apply_file_operation(pending).is_err());
    assert_eq!(fs::read_to_string(&file)?, "other");
    let pending = s.prepare_file_operation(FileOperation::Move {
        from: "notes/file.md".into(),
        path: "move.md".into(),
        text: Arc::new("other".into()),
    })?;
    write(&file, "external change")?;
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
    create_dir(&parent)?;
    let pending = s.prepare_file_operation(FileOperation::Create {
        path: "notes/file.md".into(),
        text: "text".into(),
    })?;
    remove_dir(&parent)?;
    symlink(outside.path(), parent)?;
    assert!(s.apply_file_operation(pending).is_err());
    assert!(!outside.path().join("file.md").exists());
    Ok(())
}
