#[cfg(windows)]
use std::ffi::c_void;
#[cfg(test)]
use std::fs::{remove_file, write};
#[cfg(test)]
use std::path::MAIN_SEPARATOR;
#[cfg(windows)]
use std::ptr::null;
#[cfg(windows)]
use std::ptr::null_mut;
use std::{
    fs,
    fs::create_dir_all,
    io::{BufWriter, Error, ErrorKind, Result, Write},
    mem::{replace, take},
    path::Path,
    sync::Arc,
};

use blake3::hash;
use dirs::{cache_dir, data_local_dir, state_dir};
use serde::de::DeserializeOwned;
use serde_json::{from_str, to_writer};
#[cfg(unix)]
use tempfile::Builder;
use tempfile::NamedTempFile;
use untitled_ime::{USER_DICTIONARY_TEMPLATE, with_registered_word};

use super::{named::Outcome, *};
#[cfg(test)]
use crate::test_support::{temp_project, tempdir};
use crate::theme::Appearance;

mod checkpoint;
mod files;
mod save;
mod workspaces;
#[cfg(all(all(test, unix), test))]
use std::ffi;
#[cfg(test)]
use std::time;
use std::{
    cell::{Cell, OnceCell},
    collections::{BTreeMap, HashMap},
    sync::{
        Mutex,
        mpsc::{Receiver, Sender},
    },
};

pub use checkpoint::CheckpointSchedule;
use files::recover_move;
pub use files::{FileOperation, PendingFileOperation};
use ime::Input;
use named::{Builtin, SpaceCommand, TabCommand, WorkspaceCommand};
use owner::project_id;
use project_search::Previous;
use remote::{Binding, Operations, State};
use untitled_workspace::{File, LocalSave, Request, local_document};
use workspaces::Parked;
pub use workspaces::WorkspaceId;

use super::{
    archive::check_editor,
    headless::LiveStatus,
    revision_sqlite::{
        Journal, decode_editor, document_id, is_database, load_session, prepare_session,
        recover_document, reopen_file, save_session,
    },
};
#[cfg(windows)]
use crate::wsl::is_host;

fn disk(path: &Path) -> Result<Option<Arc<String>>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s.into())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// Bind the native path to this one call. Never reconstruct a filesystem path
// from the display name (which may not round-trip through UTF-8).
fn local_file(path: &Path) -> File {
    let parent = path.parent().unwrap_or(path);
    File {
        project: untitled_workspace::Project { project: project_id(parent) },
        path: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
    }
}

fn read_document(path: &Path) -> Result<String> {
    local_document("read", local_file(path), |_| fs::read_to_string(path))
}

pub fn absolute(path: &Path) -> Result<PathBuf> {
    let p = std::path::absolute(path)?;
    if let Ok(canonical) = p.canonicalize() {
        return Ok(canonical);
    }
    // Bind a new file to the same path it will have on the next open, even
    // when the caller used a symlink or a Windows short name for its parent.
    if let (Some(parent), Some(name)) = (p.parent(), p.file_name())
        && let Ok(parent) = parent.canonicalize()
    {
        return Ok(parent.join(name));
    }
    Ok(p)
}
fn stage_json(path: &Path, data: &impl Serialize) -> Result<NamedTempFile> {
    let dir = path.parent().unwrap();
    create_dir_all(dir)?;
    let mut f = NamedTempFile::new_in(dir)?;
    let mut writer = BufWriter::new(&mut f);
    to_writer(&mut writer, data)?;
    writer.flush()?;
    drop(writer);
    f.as_file().sync_all()?;
    Ok(f)
}
fn atomic(path: &Path, data: &impl Serialize) -> Result<()> {
    stage_json(path, data)?.persist(path)?;
    Ok(())
}
fn persist_document(path: &Path, text: &str, expected: Option<&String>) -> Result<()> {
    save_document(path, text, expected, |temp| commit_document(temp, path, expected))
}

pub(super) fn stage_remote_document(
    path: &Path,
    text: &str,
    expected: Option<&String>,
) -> Result<NamedTempFile> {
    save_document(path, text, expected, Ok)
}

fn save_document<T>(
    path: &Path,
    text: &str,
    expected: Option<&String>,
    finish: impl FnOnce(NamedTempFile) -> Result<T>,
) -> Result<T> {
    let base = expected.map(|original| hash(original.as_bytes()).to_string());
    thread_local! { static SEQUENCE: Cell<u64> = const { Cell::new(0) }; }
    let ticket = SEQUENCE.get().wrapping_add(1);
    SEQUENCE.set(ticket);
    let args = LocalSave { file: local_file(path), base: base.clone(), ticket };
    local_document("save", args, |input| {
        let Request::LocalSave(input) = input else {
            return Err(ErrorKind::InvalidData.into());
        };
        if input.ticket != ticket || input.base != base {
            return Err(Error::other("Save ticket or baseline changed"));
        }
        finish(stage_document(path, text, expected.is_some())?)
    })
}

fn stage_document(path: &Path, text: &str, existed: bool) -> Result<NamedTempFile> {
    let dir = path.parent().unwrap();
    #[cfg(unix)]
    let mut temp = if !existed {
        use std::os::unix::fs::PermissionsExt;
        Builder::new()
            .permissions(fs::Permissions::from_mode(0o666))
            .tempfile_in(dir)?
    } else {
        NamedTempFile::new_in(dir)?
    };
    #[cfg(not(unix))]
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(text.as_bytes())?;
    if existed {
        // Replacing a directory entry must not bypass a read-only document.
        let target = fs::OpenOptions::new().write(true).open(path)?;
        // Windows permissions replay file attributes, which some providers reject
        // and TempPath::keep resets anyway. ReplaceFileW preserves the ACL.
        #[cfg(windows)]
        drop(target);
        #[cfg(not(windows))]
        temp.as_file().set_permissions(target.metadata()?.permissions())?;
    }
    temp.as_file().sync_all()?;
    Ok(temp)
}

// The final check must observe edits made while staging. Compare bytes directly
// without allocating or decoding a second manuscript on the input thread.
pub(super) fn disk_matches(path: &Path, expected: &str) -> Result<bool> {
    use std::io::Read;
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let mut remaining = expected.as_bytes();
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = match file.read(&mut buffer) {
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            return Ok(remaining.is_empty());
        }
        let Some(rest) = remaining.strip_prefix(&buffer[..n]) else { return Ok(false) };
        remaining = rest;
    }
}

pub(super) fn commit_document(
    temp: NamedTempFile,
    path: &Path,
    expected: Option<&String>,
) -> Result<()> {
    if let Some(original) = expected {
        // Formatting and flushing the temporary file can outlast an external save.
        if !disk_matches(path, original)? {
            return Err(Error::other("File changed during save; buffer kept"));
        }
        #[cfg(windows)]
        replace_document(temp, path)?;
        #[cfg(not(windows))]
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(())
}

#[test]
fn final_check_rejects_shorter_longer_and_same_size_external_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("chapter.md");
    let prefix = "a".repeat(64 * 1024 - 1);
    let expected = format!("{prefix}春");
    for suffix in ["", "春\n", "夏"] {
        let external = format!("{prefix}{suffix}");
        fs::write(&path, &external)?;
        let temp = stage_document(&path, "new", true)?;
        assert!(commit_document(temp, &path, Some(&expected)).is_err());
        assert_eq!(fs::read_to_string(&path)?, external);
    }
    fs::write(&path, &expected)?;
    commit_document(stage_document(&path, "new", true)?, &path, Some(&expected))?;
    assert_eq!(fs::read_to_string(path)?, "new");
    Ok(())
}

#[test]
#[ignore = "manual save finalization latency measurement"]
fn document_commit_latency() -> Result<()> {
    use std::time::Instant;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("chapter.md");
    for kib in [512, 1536] {
        let text = "原稿です\n".repeat(kib * 1024 / 13);
        fs::write(&path, &text)?;
        let mut samples = Vec::new();
        for _ in 0..101 {
            let temp = stage_document(&path, &text, true)?;
            let start = Instant::now();
            commit_document(temp, &path, Some(&text))?;
            samples.push(start.elapsed());
        }
        samples.sort();
        eprintln!(
            "{kib} KiB final check + replace: median={:?} p95={:?}",
            samples[50], samples[95]
        );
    }
    Ok(())
}

#[cfg(windows)]
fn is_wsl_share(path: &Path) -> bool {
    use std::path::{Component, Prefix};

    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    match prefix.kind() {
        Prefix::UNC(host, _) | Prefix::VerbatimUNC(host, _) => host.to_str().is_some_and(is_host),
        _ => false,
    }
}

#[cfg(windows)]
fn replace_document(temp: NamedTempFile, path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReplaceFileW(
            target: *const u16,
            source: *const u16,
            backup: *const u16,
            flags: u32,
            exclude: *mut c_void,
            reserved: *mut c_void,
        ) -> i32;
    }
    // WSL's 9P shares reject ReplaceFileW (ERROR_NOT_SUPPORTED). Close the
    // staged file and use a same-directory MoveFileExW without deleting the target.
    if is_wsl_share(path) {
        temp.into_temp_path().persist(path)?;
        return Ok(());
    }
    // Unlike MoveFileEx, ReplaceFile keeps the existing document's ACL.
    let temp = temp.into_temp_path().keep()?; // clear FILE_ATTRIBUTE_TEMPORARY
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (target, source) = (wide(path), wide(&temp));
    if unsafe { ReplaceFileW(target.as_ptr(), source.as_ptr(), null(), 0, null_mut(), null_mut()) }
        == 0
    {
        let err = Error::last_os_error();
        let _ = fs::remove_file(temp);
        return Err(err);
    }
    Ok(())
}
fn load<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    disk(path)?.map(|s| from_str(&s).map_err(Error::other)).transpose()
}
fn cache_path(path: &Path, version: &str) -> Option<PathBuf> {
    // The optional JSON cache cannot represent a non-UTF-8 native path.
    path.to_str()?;
    Some(
        cache_dir()?
            .join("untitled")
            .join(version)
            .join(hash(path.as_os_str().as_encoded_bytes()).to_hex().as_str()),
    )
}
pub fn session_path() -> Result<PathBuf> {
    Ok(state_dir()
        .or_else(data_local_dir)
        .ok_or_else(|| Error::other("No user state directory"))?
        .join("untitled/session.sqlite"))
}
pub(super) fn user_dictionary_path() -> Result<PathBuf> {
    let dir = data_local_dir().ok_or_else(|| Error::other("No user data directory"))?;
    absolute(&dir.join("untitled/ime-dictionary.tsv"))
}
impl WorkspaceContext {
    fn activate(&mut self, workspace: Option<&WorkspaceId>) {
        let root = match workspace {
            Some(WorkspaceId::Project(path)) => Some(path),
            _ => None,
        };
        if self.root.as_ref() != root {
            self.root = root.cloned();
        }
    }
}

impl Editor {
    pub fn take_saved(&mut self) -> bool {
        take(&mut self.saved)
    }

    pub fn load_template(&mut self, text: &str) {
        if !self.buffer.is_dirty() && !self.path.as_os_str().is_empty() && !self.path.exists() {
            self.accept_disk_text(text);
            self.template = true;
            self.set_external_selection(0..0);
            self.msg.clear();
        }
    }

    fn disk_baseline(&self) -> Option<&Arc<String>> {
        self.buffer.baseline.as_ref().filter(|_| !self.template)
    }

    pub fn reload_from_disk(&mut self) {
        match read_document(&self.path) {
            Ok(text) => self.accept_disk_text(&text),
            Err(e) => self.msg = format!("Not reloaded: {e}"),
        }
    }
    pub fn sync_with_disk(&mut self, save_edits: bool) -> Result<bool> {
        if self.path.as_os_str().is_empty() {
            return Ok(false);
        }
        let current = disk(&self.path)?;
        if self.buffer.dirty {
            return self.sync_draft(current.as_deref(), save_edits);
        }
        let warning_changed = take(&mut self.disk_conflict);
        match current {
            Some(text) if Some(&text) != self.disk_baseline() => {
                self.accept_disk_text(&text);
                Ok(true)
            }
            None if self.disk_baseline().is_some() => {
                Err(Error::new(ErrorKind::NotFound, "File removed; buffer kept"))
            }
            _ => Ok(warning_changed),
        }
    }
    pub fn title(&self) -> String {
        if let Some(binding) = &self.context.remote
            && !binding.is_draft()
        {
            return binding.path.clone();
        }
        if let Some(source) = &self.ghosttext_source {
            return source
                .host
                .as_ref()
                .map_or_else(|| "👻".into(), |host| format!("👻{host}"));
        }
        self.path.file_name().map_or_else(
            || match self.context.scratch_number {
                0 | 1 => "[scratch]".into(),
                n => format!("[scratch {n}]"),
            },
            |s| s.to_string_lossy().into_owned(),
        )
    }
    pub fn changed_window_title(&self, previous: &mut Option<PathBuf>) -> Option<String> {
        if previous.as_ref() == Some(&self.path) {
            return None;
        }
        *previous = Some(self.path.clone());
        if self.path.as_os_str().is_empty() {
            return Some("Untitled".into());
        }
        let mut title = self.title();
        if let Some(parent) = self.path.parent() {
            title.push_str(" - ");
            title.push_str(&parent.file_name().unwrap_or(parent.as_os_str()).to_string_lossy());
        }
        // A terminal title is an OSC string: never emit control bytes from a path.
        Some(title.replace(char::is_control, "◆"))
    }
    pub fn cache(&self) -> Result<()> {
        if self.journal.is_some() {
            return Ok(());
        }
        if !self.buffer.dirty
            && !self.path.as_os_str().is_empty()
            && let Some(path) = cache_path(&self.path, "files-v2")
        {
            atomic(&path, self)?;
        }
        Ok(())
    }
    pub fn switch_to(&mut self, path: &Path) -> Result<()> {
        if path == self.path {
            return Ok(());
        }
        if self.buffer.dirty {
            return Err(Error::other("Unsaved changes: save with :w before opening another file"));
        }
        if self.journal.is_some() {
            return Err(Error::other("Use a new tab to keep the SQLite revision history"));
        }
        let next = open_file(path)?;
        self.cache()?;
        *self = next;
        Ok(())
    }
    pub(super) fn command_path(&self, arg: &str) -> PathBuf {
        match &self.context.root {
            Some(root) => root.join(arg),
            None => PathBuf::from(arg),
        }
    }
    pub(super) fn save_file(&mut self, arg: &str) -> Result<()> {
        let path = if !arg.is_empty() {
            absolute(&self.command_path(arg))?
        } else if self.path.as_os_str().is_empty() {
            return Err(Error::other("Use :w PATH to name this tab"));
        } else {
            self.path.clone()
        };
        let project = self.context.root.as_ref().is_some_and(|root| path.starts_with(root));
        self.save_to(path, project)
    }
}
pub fn open_file(path: &Path) -> Result<Editor> {
    open_document(path, true)
}
fn open_document(path: &Path, use_cache: bool) -> Result<Editor> {
    let path = absolute(path)?;
    let baseline = match read_document(&path) {
        Ok(text) => Some(Arc::new(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if use_cache
        && let Some(mut e) =
            cache_path(&path, "files-v2").and_then(|p| load::<Editor>(&p).ok().flatten())
        && e.path == path
        && !e.buffer.dirty
        && Some(e.buffer.shared_text()) == baseline.as_ref()
        && e.buffer.validate_history()
    {
        e.set_mode(Mode::Normal);
        e.buffer.normalize();
        return Ok(e);
    }
    Ok(Editor {
        buffer: Buffer::from_baseline(baseline),
        path,
        ..Default::default()
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileOrder {
    #[default]
    Name,
    Modified,
    Created,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplaySettings {
    pub file_browser_order: FileOrder,
    pub sidebar_width: Option<f32>,
    pub files_width: Option<f32>,
    pub terminal_height: Option<f32>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Session<T = Editor> {
    #[serde(skip)]
    pub terminal: bool,
    #[serde(skip)]
    pub(super) ime: Option<Box<Input>>,
    #[serde(skip)]
    pub(super) network: State,
    #[serde(skip)]
    pub(super) live_status: Option<LiveStatus>,
    #[serde(default)]
    pub(super) operations: Operations,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sharing: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(super) retired: BTreeMap<String, Vec<Uuid>>,
    #[serde(default)]
    pub last_scratch_number: usize,
    #[serde(default)]
    pub zoom_steps: i8,
    #[serde(default)]
    pub show_input_origins: bool,
    #[serde(default)]
    pub ime_decisions: bool,
    #[serde(default)]
    pub nes_enabled: bool,
    #[serde(flatten)]
    pub display: DisplaySettings,
    #[serde(default)]
    pub appearance: Appearance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) workspace: Option<WorkspaceId>,
    #[serde(skip)]
    pub(super) skills_root: Option<PathBuf>,
    #[serde(default = "Vec::new", skip_serializing_if = "Vec::is_empty")]
    pub(super) parked: Vec<Parked<T>>,
    pub tabs: Vec<T>,
    // Command line and pickers need input state even before a project has a document.
    #[serde(skip)]
    pub(super) project_prompt: Option<Box<T>>,
    #[serde(flatten)]
    pub panes: Panes,
    #[serde(skip)]
    pub(super) closed_tabs: Vec<T>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) closed_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub(super) closed_projects: HashMap<String, PathBuf>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub(super) closed_remote: HashMap<String, (WorkspaceId, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) remote_folders: Vec<(WorkspaceId, Vec<String>)>,
    #[serde(skip)]
    pub(super) previous_search: Option<Previous>,
    #[serde(skip)]
    pub(super) sqlite_history: Option<PathBuf>,
    #[serde(skip)]
    pub(super) sqlite_writer: (Cell<u64>, Arc<Mutex<u64>>),
    #[serde(skip)]
    pub(super) checkpoint_commits: OnceCell<(Sender<u64>, Receiver<u64>)>,
}

#[derive(Default, Serialize)]
pub(super) struct CheckpointTab {
    baseline: Option<Arc<String>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    baseline_is_text: bool,
    undo: VecDeque<Revision>,
    redo: VecDeque<Revision>,
    text: Arc<String>,
    #[serde(flatten)]
    pub(super) view: Arc<CheckpointView>,
    #[serde(flatten)]
    pub(super) position: TabPosition,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct TabPosition {
    spans: Spans,
    head: usize,
    top: usize,
}

impl TabPosition {
    pub(super) fn restore(self, editor: &mut Editor) {
        editor.buffer.spans = self.spans;
        editor.buffer.head = self.head;
        editor.top = self.top;
    }
}

#[derive(Default, PartialEq, Serialize)]
pub(super) struct CheckpointView {
    #[serde(skip_serializing_if = "Option::is_none")]
    remote: Option<Binding>,
    mode: Mode,
    path: PathBuf,
    scratch_number: usize,
    dirty: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    template: bool,
    cmd: String,
    msg: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ghosttext_source: Option<GhostTextSource>,
}
pub(super) enum CheckpointKind {
    Json,
    Sqlite,
}

impl CheckpointKind {
    pub(super) fn capture(&self, e: &Editor) -> CheckpointTab {
        let mut tab = CheckpointTab { text: e.buffer.snapshot(), ..Default::default() };
        let view = Arc::get_mut(&mut tab.view).unwrap();
        view.scratch_number = e.context.scratch_number;
        view.remote.clone_from(&e.context.remote);
        if e.ghosttext_connected {
            // Recover browser text as an unnamed draft without connection state.
            view.dirty = !tab.text.is_empty();
            if matches!(self, Self::Json) {
                return tab;
            }
        } else {
            tab.baseline.clone_from(&e.buffer.baseline);
            view.mode = e.mode();
            view.path.clone_from(&e.path);
            view.dirty = e.buffer.dirty;
            view.template = e.template;
            view.cmd.clone_from(&e.cmd);
            view.msg.clone_from(&e.msg);
            tab.position.top = e.top;
        }
        tab.position.spans.ranges.clone_from(&e.buffer.spans.ranges);
        tab.position.spans.primary = e.buffer.spans.primary;
        tab.position.head = e.buffer.head;
        match self {
            Self::Json => {
                tab.undo.clone_from(&e.buffer.undo);
                tab.redo.clone_from(&e.buffer.redo);
            }
            Self::Sqlite => {
                // Keep absent baselines (including new files) distinct from saved text.
                if tab.baseline.as_ref().is_some_and(|base| Arc::ptr_eq(base, &tab.text)) {
                    tab.baseline = None;
                    tab.baseline_is_text = true;
                }
                // Keep browser drafts identifiable even when no source metadata was supplied.
                view.ghosttext_source = e.ghosttext_source.clone().or_else(|| {
                    e.ghosttext_connected.then_some(GhostTextSource {
                        host: None,
                        page_url: None,
                        field_id: None,
                    })
                });
            }
        }
        tab
    }
}

impl Session {
    pub fn open(paths: Vec<PathBuf>, debug: fn(&'static str)) -> Result<(Self, PathBuf, fs::File)> {
        let (file, lock) = Self::lock()?;
        Ok((Self::open_locked(&file, paths, debug)?, file, lock))
    }
    pub fn lock() -> Result<(PathBuf, fs::File)> {
        let file = session_path()?;
        create_dir_all(file.parent().unwrap())?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(file.with_extension("lock"))?;
        lock.try_lock()
            .map_err(|err| Error::new(Error::from(err).kind(), "Cannot lock untitled session"))?;
        Ok((file, lock))
    }
    pub fn open_locked(file: &Path, paths: Vec<PathBuf>, debug: fn(&'static str)) -> Result<Self> {
        let mut session = Self::restore(file).map_err(|err| {
            Error::new(err.kind(), format!(
                "Cannot open session at {}: {err}. Back up the database and any sidecar files before attempting recovery or moving them aside.",
                file.display()
            ))
        })?;
        debug("session.restore_complete");
        session.live_status = Some(LiveStatus::new(file));
        session.enable_workspaces();
        for path in paths {
            session.open_argument(path)?;
        }
        if session.tabs.is_empty() && !session.has_explorer() {
            session.add(None)?;
            session.active().set_mode(Mode::Insert);
        }
        session.ime = Some(Box::new(Input::open(file, user_dictionary_path().ok())));
        Ok(session)
    }
    pub fn open_argument(&mut self, path: PathBuf) -> Result<()> {
        use helix_core::Position;

        let location = path.file_name().and_then(|name| {
            let (prefix, col) = name.to_str()?.rsplit_once(':')?;
            let (name, line) = prefix.rsplit_once(':')?;
            let index = |s: &str| {
                if !s.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                s.parse::<usize>().ok()?.checked_sub(1)
            };
            if name.is_empty() {
                return None;
            }
            Some((path.with_file_name(name), Position::new(index(line)?, index(col)?)))
        });
        let Some((file, coords)) = location.filter(|_| !path.exists()) else {
            return self.add(Some(path));
        };
        self.add(Some(file))?;
        self.active().jump_to_position(coords);
        Ok(())
    }
    // Capture only durable fields. Text and undo bodies share immutable Arcs;
    // The picker and the display index never leave the UI thread.
    fn stage_checkpoint(
        &self,
        path: PathBuf,
    ) -> impl FnOnce() -> Result<NamedTempFile> + Send + use<> {
        let tabs = self.all_tabs().map(|e| CheckpointKind::Json.capture(e)).collect();
        let snapshot = self.with_tabs(tabs);
        move || stage_json(&path, &snapshot)
    }
}
impl<T> Session<T> {
    pub(super) fn with_tabs<U>(&self, mut tabs: Vec<U>) -> Session<U> {
        let mut tail = tabs.split_off(self.tabs.len()).into_iter();
        Session {
            terminal: self.terminal,
            ime: None,
            network: Default::default(),
            live_status: None,
            operations: self.operations.clone(),
            sharing: self.sharing.clone(),
            retired: self.retired.clone(),
            workspace: self.workspace.clone(),
            skills_root: None,
            parked: self
                .parked
                .iter()
                .map(|w| Parked {
                    id: w.id.clone(),
                    panes: w.panes,
                    closed: w.closed,
                    saved: w.saved.clone(),
                    tabs: tail.by_ref().take(w.tabs.len()).collect(),
                })
                .collect(),
            last_scratch_number: self.last_scratch_number,
            tabs,
            project_prompt: None,
            zoom_steps: self.zoom_steps,
            show_input_origins: self.show_input_origins,
            ime_decisions: self.ime_decisions,
            nes_enabled: self.nes_enabled,
            display: self.display,
            appearance: self.appearance,
            panes: self.panes,
            closed_tabs: Vec::new(),
            closed_ids: self.closed_ids.clone(),
            closed_projects: self.closed_projects.clone(),
            closed_remote: self.closed_remote.clone(),
            remote_folders: self.remote_folders.clone(),
            previous_search: None,
            sqlite_history: self.sqlite_history.clone(),
            sqlite_writer: Default::default(),
            checkpoint_commits: Default::default(),
        }
    }
}
impl Session {
    pub fn workspace_key(&mut self, key: K, mods: KeyModifiers) -> Option<Outcome> {
        if matches!(key, K::Tab | K::BackTab)
            && (mods.is_empty() || mods == KeyModifiers::SHIFT)
            && self.complete_project_path(key == K::BackTab || mods == KeyModifiers::SHIFT)
        {
            return Some(Outcome::Done);
        }
        if self.tabs.is_empty() {
            if !self.has_explorer() {
                return Some(Outcome::Done);
            }
            if PrefixCommand::shortcut(key, mods) == Some(PrefixCommand::Builtin(Builtin::New)) {
                self.new_in_scratch();
                return Some(Outcome::Done);
            }
            let prompt = self.active();
            if prompt.mode() == Mode::Normal {
                let allowed = match prompt.pending() {
                    Pending::None => matches!(key, K::Char(' ' | ':')),
                    Pending::Space => matches!(
                        PrefixCommand::bound(Pending::Space, key),
                        Some(
                            PrefixCommand::Builtin(Builtin::New | Builtin::NewInProject)
                                | PrefixCommand::Workspace(
                                    WorkspaceCommand::Workspaces | WorkspaceCommand::GlobalSearch
                                )
                                | PrefixCommand::Editor(
                                    SpaceCommand::Files | SpaceCommand::CwdFiles
                                )
                        )
                    ),
                    _ => false,
                };
                if !mods.is_empty() || !allowed {
                    prompt.finish_command();
                    return Some(Outcome::Done);
                }
            }
        }
        if key == K::Char('r') && mods == KeyModifiers::CONTROL && self.restore_reviewed_copy() {
            return Some(Outcome::Done);
        }
        if matches!(key, K::Tab | K::BackTab)
            && (mods.is_empty() || mods == KeyModifiers::SHIFT)
            && self.active().global_search()
            && !self.active().has_japanese_preedit()
        {
            self.active()
                .cycle_search_filter(key == K::BackTab || mods == KeyModifiers::SHIFT);
            return Some(Outcome::Done);
        }
        self.window_key(key, mods).or_else(|| {
            if mods.is_empty() {
                self.workspace_picker_key(key).or_else(|| self.goto_tab(key))
            } else {
                self.picker_open(key, mods).then_some(Outcome::Done)
            }
        })
    }

    fn workspace_shortcut(&mut self, shortcut: PrefixCommand) -> Option<Outcome> {
        match shortcut {
            PrefixCommand::Workspace(command) => Some(self.run_workspace(command)),
            PrefixCommand::TabNumber(number) => {
                let Some(last) = self.tabs.len().checked_sub(1) else {
                    return Some(Outcome::Done);
                };
                if let Some(nav) = self.active().navigation() {
                    *nav = Navigation::default();
                }
                let index = if number == 9 { last } else { usize::from(number - 1).min(last) };
                Some(Outcome::Tab(TabCommand::SelectTab, index))
            }
            _ => None,
        }
    }

    fn window_key(&mut self, key: K, mods: KeyModifiers) -> Option<Outcome> {
        let shortcut = PrefixCommand::shortcut(key, mods);
        if let Some(outcome) = shortcut.and_then(|command| self.workspace_shortcut(command)) {
            return Some(outcome);
        }
        let e = self.active();
        let nav = e.navigation()?;
        if nav.pending == Pending::Window {
            nav.pending = Pending::None;
            e.msg.clear();
            if matches!(mods, KeyModifiers::NONE | KeyModifiers::CONTROL)
                || (mods == KeyModifiers::SHIFT && key == K::Char('+'))
            {
                match PrefixCommand::bound(Pending::Window, key) {
                    Some(PrefixCommand::Workspace(command)) => {
                        return Some(self.run_workspace(command));
                    }
                    Some(PrefixCommand::Builtin(command)) => {
                        return Some(self.builtin(command, ""));
                    }
                    _ => (),
                }
            }
            return Some(Outcome::Done);
        }
        if !matches!(nav.pending, Pending::None | Pending::Space) {
            return None;
        }
        if (mods == KeyModifiers::CONTROL && key == K::Char('w'))
            || (mods.is_empty()
                && PrefixCommand::bound(nav.pending, key) == Some(PrefixCommand::WindowMenu))
        {
            *nav = Navigation { pending: Pending::Window, count: 0 };
            e.msg.clear();
            return Some(Outcome::Done);
        }
        None
    }
    fn goto_tab(&mut self, key: K) -> Option<Outcome> {
        if self.active().pending() != Pending::Goto {
            return None;
        }
        let Some(PrefixCommand::Workspace(command)) = PrefixCommand::bound(Pending::Goto, key)
        else {
            return None;
        };
        Some(self.run_workspace(command))
    }
    fn picker_open(&mut self, key: K, mods: KeyModifiers) -> bool {
        if self.active().mode() != Mode::Files {
            return false;
        }
        let background = matches!((key, mods), (K::Enter, KeyModifiers::ALT));
        let split = matches!((key, mods), (K::Char('s' | 'v'), KeyModifiers::CONTROL));
        if !background && !split {
            return false;
        }
        let Some(path) = self.active().picked_path() else {
            return true;
        };
        if self.workspace_enabled() && self.destination(&path) != *self.workspace_id() {
            self.active().msg = "Use Enter to open in another workspace".into();
            return true;
        }
        let old = self.panes.active();
        let empty = self.tabs.is_empty();
        if let Err(err) = self.add(Some(path)) {
            self.active().msg = err.to_string();
            return true;
        }
        if empty {
            return true;
        }
        let target = self.panes.active();
        self.panes.select(old);
        if split {
            self.active().close_picker();
            self.panes.split_to(
                target,
                if key == K::Char('s') { Axis::Horizontal } else { Axis::Vertical },
            );
        }
        true
    }
    pub fn restore(path: &Path) -> Result<Self> {
        let mut s = if cfg!(test) && !is_database(path) {
            load(path)?.unwrap_or_default()
        } else {
            recover_move(path)?;
            load_session(path)?
        };
        if !s.all_tabs_mut().all(|e| e.buffer.validate_history())
            || !s.valid_workspaces()
            || (!s.tabs.is_empty() && s.panes.tabs().iter().any(|&p| p >= s.tabs.len()))
        {
            return Err(Error::other("Invalid session; original preserved"));
        }
        let mut number = s.last_scratch_number;
        let panes = s.panes;
        for (index, e) in s.all_tabs_mut().enumerate() {
            if !e.path.as_os_str().is_empty() {
                let current = disk(&e.path);
                if current.as_ref().map(Option::as_ref).ok() != Some(e.disk_baseline()) {
                    if !e.buffer.dirty
                        && let Ok(Some(text)) = current
                    {
                        let journal = e.journal.take();
                        let revisions = e.buffer.revisions.take();
                        *e = Editor {
                            path: e.path.clone(),
                            buffer: Buffer::from_baseline(Some(text)),
                            ..Default::default()
                        };
                        if let Some(journal) = journal {
                            e.start_disk_history(journal, revisions.unwrap());
                        }
                    } else if e.journal.is_some() {
                        // Keep the path owner unique and let the normal write guard
                        // reject overwriting a changed or removed source file.
                        e.disk_conflict = true;
                    } else {
                        let old = e.path.display().to_string();
                        e.path.clear();
                        e.context.scratch_number = 0;
                        e.buffer.baseline = None;
                        e.buffer.dirty = true;
                        e.msg = format!("Recovered from {old}; disk version changed");
                    }
                }
            }
            if e.path.as_os_str().is_empty() && e.context.scratch_number == 0 {
                number += 1;
                e.context.scratch_number = number;
            }
            e.set_mode(Mode::Normal);
            e.cmd.clear();
            // A validated single cursor needs only its block width. Leave the
            // background tab's Rope unbuilt until the first editing operation.
            let b = &mut e.buffer;
            if !panes.tabs().contains(&index)
                && let [(anchor, end)] = b.spans.ranges.as_slice()
                && *anchor == b.head
            {
                let next = b.head + b.text()[b.head..].graphemes(true).next().map_or(0, str::len);
                if *end == b.head || *end == next {
                    b.spans.ranges[0].1 = next;
                    continue;
                }
            }
            b.normalize();
        }
        s.last_scratch_number = number;
        s.restore_operations();
        Ok(s)
    }
    pub fn persist(&self, path: &Path) -> Result<()> {
        if !cfg!(test) || is_database(path) {
            return save_session(self, path, None);
        }
        if self.tabs.iter().any(|e| e.ghosttext_connected) {
            self.stage_checkpoint(path.to_owned())()?.persist(path)?;
            return Ok(());
        }
        atomic(path, self)
    }
    pub(super) fn prepare_sqlite_checkpoint(
        &self,
        path: &Path,
    ) -> Result<impl FnOnce() -> Result<()> + Send + use<>> {
        prepare_session(self, path, None)
    }
    pub(super) fn save_as(&mut self, arg: &str) -> Result<()> {
        let path = absolute(&self.active().command_path(arg))?;
        let from = &self.tabs[self.panes.active()].path;
        if *from != path
            && let Some(history) = &self.sqlite_history
        {
            if self.all_tabs().any(|tab| tab.path == path)
                || self.parked.iter().any(|w| w.saved.iter().any(|t| t.path == path))
            {
                return Err(Error::other("Destination already has an open tab"));
            }
            if !from.as_os_str().is_empty() {
                self.persist(history)?;
            }
        }
        let project = matches!(self.destination(&path), WorkspaceId::Project(_));
        self.active().save_to(path, project)?;
        self.route_saved_tab();
        Ok(())
    }
    pub fn active(&mut self) -> &mut Editor {
        let editor = if self.tabs.is_empty() && self.has_explorer() {
            self.project_prompt.get_or_insert_with(Default::default).as_mut()
        } else {
            &mut self.tabs[self.panes.active()]
        };
        editor.context.activate(self.workspace.as_ref());
        editor
    }
    pub(super) fn register_word(
        &mut self,
        path: &Path,
        reading: &str,
        spelling: &str,
    ) -> Result<()> {
        let tab = self.all_tabs_mut().find(|e| e.path == path);
        if tab.as_ref().is_some_and(|e| e.buffer.dirty) {
            return Err(Error::other("Save the user dictionary tab before registering"));
        }
        let current = disk(path)?;
        let text = current.as_deref().map_or(USER_DICTIONARY_TEMPLATE, String::as_str);
        let updated = with_registered_word(text, reading, spelling).map_err(ime::dictionary_error)?;
        if let Some(updated) = &updated {
            create_dir_all(path.parent().unwrap())?;
            persist_document(path, updated, current.as_deref())?;
            if let Some(tab) = tab {
                tab.accept_disk_text(updated);
            }
        }
        if let Some(ime) = &mut self.ime {
            ime.replace_dictionary(updated.as_deref().unwrap_or(text))?;
        }
        Ok(())
    }
    pub(super) fn open_user_dictionary(&mut self, path: PathBuf) -> Result<()> {
        if !path.exists() {
            let dir = path.parent().unwrap();
            create_dir_all(dir)?;
            let mut temp = NamedTempFile::new_in(dir)?;
            temp.write_all(USER_DICTIONARY_TEMPLATE.as_bytes())?;
            match temp.persist_noclobber(&path) {
                Ok(_) => {}
                Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err.error),
            }
        }
        self.add(Some(path))
    }
    pub fn add(&mut self, path: Option<PathBuf>) -> Result<()> {
        self.add_checked(path, None)
    }

    /// Reuse a live tab, reopen a bound file, or recover a draft. A missing
    /// file gets a separate scratch so saving cannot recreate the old path.
    pub fn open_archived(&mut self, id: &str) -> Result<()> {
        self.open_document_id(id, false)
    }

    /// Conversation navigation must never substitute a different scratch for a missing file.
    pub fn open_conversation_document(&mut self, id: &str) -> Result<()> {
        if let Some(path) = id.strip_prefix("project:") {
            return self.open_folder(Path::new(path));
        }
        self.follow_document(id)?;
        self.open_document_id(id, true)
    }

    fn open_document_id(&mut self, id: &str, from_chat: bool) -> Result<()> {
        // Only explicit navigation can select GhostText, just like reopening a closed tab.
        let check = |editor: &Editor| {
            if from_chat { Ok(()) } else { check_editor(editor) }
        };
        if let Some(index) = self.tabs.iter().position(|e| e.persistent_document_id() == Some(id)) {
            check(&self.tabs[index])?;
            self.panes.select(index);
            return Ok(());
        }
        let db = self
            .sqlite_history
            .as_deref()
            .ok_or_else(|| Error::other("No SQLite history"))?;
        let doc = untitled_store::checkpoint(db, id)?;
        let editor = decode_editor(&doc.state)?;
        check(&editor)?;
        if editor.path.as_os_str().is_empty() {
            let recovered = recover_document(db, id)?;
            check(&recovered)?;
            if let Some(binding) = &recovered.context.remote {
                self.switch_to_workspace(binding.workspace.clone());
            } else {
                self.restore_scratch_workspace(id)?;
            }
            self.add_recovered_tab(recovered);
            return Ok(());
        }
        match editor.path.metadata() {
            Err(error) if !from_chat && error.kind() == ErrorKind::NotFound => {
                self.add(None)?;
                self.active().replace_with_origin(0, 0, editor.buffer.text(), None);
                return Ok(());
            }
            Err(error) => return Err(error),
            Ok(meta) if !meta.is_file() => return Err(Error::other("Archived path is not a file")),
            Ok(_) => {}
        }
        if editor.path.canonicalize()? != editor.path {
            return Err(Error::other("Archived file binding changed"));
        }
        self.add_checked(Some(editor.path), Some(id))
    }

    fn add_checked(&mut self, path: Option<PathBuf>, expected_id: Option<&str>) -> Result<()> {
        let sqlite = self.sqlite_history.is_some();
        let idx = if let Some(path) = path {
            let path = absolute(&path)?;
            if path.is_dir() && expected_id.is_none() {
                return self.open_folder(&path);
            }
            self.resume_saved(&path, false)?;
            let existing = self
                .all_tabs()
                .find(|e| e.path == path)
                .map(Editor::persistent_document_id);
            if let Some(id) = existing {
                if expected_id.is_some() && id != expected_id {
                    return Err(Error::other("File is already open under a different identity"));
                }
                self.route_file(&path);
                self.tabs
                    .iter()
                    .position(|e| e.path == path)
                    .ok_or_else(|| Error::other("File belongs to another workspace"))?
            } else {
                let editor = open_document(&path, !sqlite)?;
                if expected_id.is_some() && editor.buffer.baseline.is_none() {
                    return Err(Error::new(ErrorKind::NotFound, "Archived file is missing"));
                }
                let editor = if let Some(db) = &self.sqlite_history {
                    reopen_file(db, editor)?
                } else {
                    editor
                };
                if expected_id.is_some() && editor.persistent_document_id() != expected_id {
                    return Err(Error::other("Archived file binding changed"));
                }
                self.route_file(&path);
                self.tabs.push(editor);
                self.tabs.len() - 1
            }
        } else {
            self.last_scratch_number += 1;
            self.tabs.push(Editor {
                journal: self.sqlite_history.as_deref().map(Journal::new),
                context: WorkspaceContext {
                    scratch_number: self.last_scratch_number,
                    ..Default::default()
                },
                buffer: self
                    .sqlite_history
                    .as_ref()
                    .map_or_else(Buffer::default, |_| Buffer::with_revisions(Revisions::default())),
                ..Default::default()
            });
            self.tabs.len() - 1
        };
        self.panes.select(idx);
        self.project_prompt = None;
        let editor = &self.tabs[idx];
        if !editor.path.as_os_str().is_empty() {
            self.closed_tabs.retain(|closed| closed.path != editor.path);
        }
        if let Some(id) = document_id(editor) {
            self.closed_ids.retain(|closed| closed != id);
        }
        Ok(())
    }
    pub fn reopen_closed_tab(&mut self) -> Result<bool> {
        if let Some(db) = &self.sqlite_history {
            use super::revision_sqlite::recover_document;
            let Some(id) = self.closed_ids.last().cloned() else {
                return Ok(false);
            };
            let editor = recover_document(db, &id)?;
            if let Some(binding) = &editor.context.remote {
                self.switch_to_workspace(binding.workspace.clone());
                self.add_recovered_tab(editor);
            } else if editor.path.as_os_str().is_empty() {
                self.restore_scratch_workspace(&id)?;
                self.add_recovered_tab(editor);
            } else {
                self.add(Some(editor.path))?;
            }
            return Ok(true);
        }
        let Some(closed) = self.closed_tabs.last() else {
            return Ok(false);
        };
        if closed.path.as_os_str().is_empty() {
            let mut editor = self.closed_tabs.pop().unwrap();
            editor.ghosttext_connected = false;
            editor.set_mode(Mode::Normal);
            self.add_recovered_tab(editor);
        } else {
            self.add(Some(closed.path.clone()))?;
        }
        Ok(true)
    }
    pub(super) fn add_recovered_tab(&mut self, mut editor: Editor) {
        self.project_prompt = None;
        if let Some(id) = document_id(&editor) {
            self.closed_ids.retain(|closed| closed != id);
            self.closed_projects.remove(id);
            self.closed_remote.remove(id);
        }
        self.last_scratch_number += 1;
        editor.context.scratch_number = self.last_scratch_number;
        self.panes.select(self.tabs.len());
        self.tabs.push(editor);
    }
    pub fn close_tab(&mut self, file: &Path, last: LastTab) -> Result<()> {
        self.close_tab_at(self.panes.active(), file, last)
    }
    pub fn close_tab_at(&mut self, index: usize, file: &Path, last: LastTab) -> Result<()> {
        self.tabs[index].cache()?;
        let panes = self.panes;
        let action = if matches!(
            self.workspace,
            Some(WorkspaceId::Files | WorkspaceId::GhostText | WorkspaceId::EdSkills | WorkspaceId::Remote { .. })
        ) {
            LastTab::Exit
        } else {
            last
        };
        let closed = self.close(index);
        PendingClose {
            index,
            panes,
            scratch_number: self.last_scratch_number,
            remaining: self.tabs.len(),
            archived: self.closed_ids.len(),
            closed: Some(closed),
            session: self,
        }
        .persist(file, action)?;
        if last == LastTab::NewScratch && self.tabs.is_empty() {
            self.leave_empty_workspace();
            if self.tabs.is_empty() && self.workspace_id() != &WorkspaceId::EdSkills {
                self.new_scratch();
            }
        }
        Ok(())
    }
    pub(super) fn close(&mut self, index: usize) -> Editor {
        let closed = self.tabs.remove(index);
        self.panes.closed(index, self.tabs.len());
        closed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastTab {
    Exit,
    NewScratch,
}

struct PendingClose<'a> {
    session: &'a mut Session,
    index: usize,
    panes: Panes,
    scratch_number: usize,
    remaining: usize,
    archived: usize,
    closed: Option<Editor>,
}

impl PendingClose<'_> {
    fn persist(mut self, file: &Path, last: LastTab) -> Result<()> {
        use super::revision_sqlite::{ClosedTab, document_id, is_database, save_session};

        let session = &mut *self.session;
        if session.tabs.is_empty() {
            if session.parked.is_empty() {
                session.last_scratch_number = 0;
            }
            if last == LastTab::NewScratch {
                session.add(None)?;
            }
        }
        if !cfg!(test) || is_database(file) {
            let tab = ClosedTab::new(self.closed.as_ref().unwrap());
            if let ClosedTab::Archive(editor) = &tab
                && let Some(id) = document_id(editor)
            {
                session.closed_ids.push(id.to_owned());
                if let Some(binding) = &editor.context.remote {
                    let location = (binding.workspace.clone(), binding.path.clone());
                    session.closed_remote.insert(id.to_owned(), location);
                }
                if editor.path.as_os_str().is_empty()
                    && let Some(root) = session.project_root()
                {
                    session.closed_projects.insert(id.to_owned(), root.to_owned());
                }
            }
            save_session(session, file, Some(tab))?;
            self.closed.take();
        } else {
            session.persist(file)?;
            session.closed_tabs.push(self.closed.take().unwrap());
        }
        Ok(())
    }
}

impl Drop for PendingClose<'_> {
    fn drop(&mut self) {
        let Some(closed) = self.closed.take() else {
            return;
        };
        for id in self.session.closed_ids.drain(self.archived..) {
            self.session.closed_projects.remove(&id);
            self.session.closed_remote.remove(&id);
        }
        self.session.tabs.truncate(self.remaining);
        self.session.tabs.insert(self.index, closed);
        self.session.last_scratch_number = self.scratch_number;
        self.session.panes = self.panes;
    }
}

#[test]
fn registering_a_word_preserves_dictionary_entries_and_unsaved_edits() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("ime-dictionary.tsv");
    let original = "# Keep this guide\nサイトウ\t齋藤\tsurname";
    write(&path, original)?;
    let path = absolute(&path)?;
    let mut s = Session::default();
    s.add(Some(path.clone()))?;
    s.register_word(&path, "さいとう", "齋藤")?;
    assert_eq!(fs::read_to_string(&path)?, original);
    s.active().replace(1, 1, " UNSAVED");
    let unsaved = s.active().buffer.snapshot();
    assert!(unsaved.contains("UNSAVED"));
    assert!(s.register_word(&path, "はるさわ", "晴沢").is_err());
    assert_eq!(fs::read_to_string(&path)?, original);
    assert_eq!(s.active().buffer.text(), unsaved.as_str());
    s.active().reload_from_disk();
    s.register_word(&path, "はるさわ", "晴沢")?;
    let expected = format!("{original}\nはるさわ\t晴沢\n");
    assert_eq!(fs::read_to_string(&path)?, expected);
    assert_eq!(s.active().buffer.text(), expected);
    Ok(())
}

#[test]
fn closing_last_draft_persists_a_fresh_buffer() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("session");
    let mut s = Session::default();
    s.add(None)?;
    s.add(None)?;
    s.panes.select(0);
    s.close_tab(&file, LastTab::NewScratch)?;
    assert_eq!(s.active().title(), "[scratch 2]");
    s.active().key(K::Char('i'));
    s.active().key(K::Char('猫'));
    s.persist(&file)?;
    s.close_tab(&file, LastTab::NewScratch)?;
    let mut restored = Session::restore(&file)?;
    assert_eq!(restored.tabs.len(), 1);
    assert_eq!(restored.active().title(), "[scratch]");
    assert!(restored.active().buffer.text().is_empty());
    assert!(restored.active().path.as_os_str().is_empty());
    restored.add(None)?;
    assert_eq!(restored.active().title(), "[scratch 2]");
    Ok(())
}

#[test]
fn reopens_closed_drafts_in_reverse_close_order_without_a_count_limit() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("session.json");
    let mut session = Session::default();
    let labels = ('a'..='z').collect::<Vec<_>>();
    for &label in &labels {
        session.add(None)?;
        session.active().key(K::Char('i'));
        session.active().key(K::Char(label));
        session.close_tab(&path, LastTab::Exit)?;
    }
    for label in labels.into_iter().rev() {
        assert!(session.reopen_closed_tab()?);
        assert_eq!(session.active().buffer.text(), label.to_string());
    }
    assert!(!session.reopen_closed_tab()?);
    assert!(!Session::restore(&path)?.reopen_closed_tab()?);
    Ok(())
}

#[test]
fn goto_tab_consumes_the_prefix_even_with_one_tab() -> Result<()> {
    let mut s = Session::default();
    s.add(None)?;
    for key in ['n', 'p'] {
        s.active().key(K::Char('g'));
        assert_eq!(s.workspace_key(K::Char(key), KeyModifiers::CONTROL), None);
        assert_eq!(
            s.workspace_key(K::Char(key), KeyModifiers::NONE),
            Some(Outcome::CycleTab { forward: key == 'n', count: 1 })
        );
        assert_eq!(s.panes.active(), 0);
        assert!(s.active().pending() == Pending::None);
    }
    Ok(())
}

#[test]
fn numbered_shortcuts_request_display_positions_without_switching_documents() -> Result<()> {
    use KeyModifiers as M;
    use named::TabCommand::SelectTab;

    let primary = if cfg!(target_os = "macos") { M::SUPER } else { M::CONTROL };
    let mut s = Session::default();
    for _ in 0..3 {
        s.add(None)?;
    }
    s.panes.split_to(0, Axis::Vertical);
    s.active().key(K::Char('i'));
    for mods in [M::NONE, M::ALT, primary | M::SHIFT, primary | M::ALT] {
        assert_eq!(s.workspace_key(K::Char('2'), mods), None);
    }
    assert_eq!(s.workspace_key(K::Char('0'), primary), None);
    for (key, index) in [('4', 2), ('2', 1), ('8', 2), ('1', 0), ('9', 2), ('1', 0)] {
        assert_eq!(s.workspace_key(K::Char(key), primary), Some(Outcome::Tab(SelectTab, index)));
        assert_eq!(s.panes.tabs(), &[2, 0]);
    }
    assert!(s.active().mode() == Mode::Insert);
    assert!(s.active().buffer.text().is_empty());

    for _ in 3..10 {
        s.add(None)?;
    }
    for (index, key) in ('1'..='8').enumerate() {
        assert_eq!(s.workspace_key(K::Char(key), primary), Some(Outcome::Tab(SelectTab, index)));
    }
    assert_eq!(s.workspace_key(K::Char('9'), primary), Some(Outcome::Tab(SelectTab, 9)));
    Ok(())
}

#[test]
fn closing_a_background_tab_preserves_the_active_tab() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("session");
    let mut s = Session::default();
    for _ in 0..3 {
        s.add(None)?;
    }
    s.close_tab_at(1, &file, LastTab::NewScratch)?;
    let mut restored = Session::restore(&file)?;
    assert_eq!(
        restored.tabs.iter().map(Editor::title).collect::<Vec<_>>(),
        ["[scratch]", "[scratch 3]"]
    );
    assert_eq!(restored.active().title(), "[scratch 3]");
    Ok(())
}

#[test]
fn ghosttext_checkpoints_restore_only_the_current_text_as_a_scratch() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("session");
    let mut s = Session::default();
    s.add(None)?;
    s.active().clipboard_paste("ordinary draft".into());
    s.add(None)?;
    s.panes = Panes::Single(0);
    s.panes.split_to(1, Axis::Vertical);
    let e = s.active();
    e.ghosttext_connected = true;
    e.ghosttext_source = Some(GhostTextSource {
        host: Some("browser.example".into()),
        page_url: Some("https://browser.example/path?mode=edit#draft".into()),
        field_id: None,
    });
    e.accept_disk_text("previous browser text");
    let text = "日本語\n👩‍💻 latest browser text\n";
    e.accept_disk_text(text);
    e.msg = "GhostText updated from browser".into();

    for staged in [true, false] {
        if staged {
            s.stage_checkpoint(file.clone())()?.persist(&file)?;
        } else {
            s.persist(&file)?;
        }
        let mut restored = Session::restore(&file)?;
        assert_eq!(restored.panes, s.panes);
        assert_eq!(restored.tabs[0].buffer.text(), "ordinary draft");
        let e = restored.active();
        assert_eq!(e.buffer.text(), text);
        assert_eq!(e.title(), "[scratch 2]");
        assert!(e.ghosttext_source.is_none());
        assert!(e.buffer.dirty && e.path.as_os_str().is_empty() && e.msg.is_empty());
        e.key(K::Char('u'));
        assert_eq!(e.buffer.text(), text);
        assert!(!fs::read_to_string(&file)?.contains("previous browser text"));
    }
    Ok(())
}

#[test]
fn command_line_location_reuses_tab_and_counts_graphemes() -> Result<()> {
    let dir = tempdir()?;
    let text = "first\r\n猫e\u{301}👩‍💻xyz";
    write(dir.path().join("draft.md"), text)?;
    let mut s = Session::default();
    s.open_argument(dir.path().join("draft.md:2:3"))?;
    assert_eq!(&text[s.active().buffer.head..], "👩‍💻xyz");
    s.open_argument(dir.path().join("draft.md:99:2"))?;
    assert_eq!(s.tabs.len(), 1);
    assert_eq!(&text[s.active().buffer.head..], "e\u{301}👩‍💻xyz");
    #[cfg(unix)]
    {
        let literal = dir.path().join("draft.md:2:3");
        write(&literal, "literal")?;
        s.open_argument(literal)?;
        assert_eq!(s.active().buffer.text(), "literal");
    }
    Ok(())
}

#[test]
fn project_search_updates_for_literal_queries_and_visits_live_text() -> Result<()> {
    use std::thread::sleep;

    let dir = temp_project()?;
    let path = |name| dir.path().join(name);
    write(path(".gitignore"), "ignored.md\n")?;
    write(path("first.md"), "[猫]")?;
    write(path("origin.md"), "nothing")?;
    write(path("ignored.md"), "[猫]")?;
    write(path("binary.md"), "\0[猫]")?;
    write(path("other.md"), "猫 without brackets")?;
    write(path("notes.md"), "old text\n")?;
    let mut s = Session::default();
    s.add(Some(path("notes.md")))?;
    s.active().key(K::Char('i'));
    s.active().clipboard_paste("one\ne\u{301}犬[猫]\n".into());
    s.active().key(K::Esc);
    s.add(Some(path("origin.md")))?;
    assert!(s.active().space_key(K::Char(' '), |_| unreachable!()));
    assert_eq!(s.workspace_picker_key(K::Char('/')), Some(Outcome::Done));
    s.active().clipboard_paste("other".into());
    assert!(s.project_search_running());
    s.active().prompt_replace(0..5, "[猫]");
    let deadline = time::Instant::now() + time::Duration::from_secs(5);
    while s.project_search_running() && time::Instant::now() < deadline {
        s.poll_project_search();
        sleep(time::Duration::from_millis(10));
    }
    assert!(!s.project_search_running());
    s.active().rows = 1;
    assert!(matches!(s.active().picker_page().unwrap().rows.as_slice(),
        [PickerRow::Search { path, line: 1, column: 1, snippet: "[猫]", .. }] if path.ends_with("first.md")));
    assert!(s.active().picker_nav(K::End));
    assert!(matches!(s.active().picker_page().unwrap().rows.as_slice(),
        [PickerRow::Search { path, line: 2, column: 3, snippet: "e\u{301}犬[猫]", .. }] if path.ends_with("notes.md")));
    assert_eq!(s.workspace_picker_key(K::Enter), Some(Outcome::Done));
    assert_eq!(s.tabs.len(), 2);
    let active = s.active();
    assert!(active.path.ends_with("notes.md"));
    assert!(active.buffer.text()[active.buffer.head..].starts_with("[猫]"));
    Ok(())
}

#[test]
fn open_link_at_uses_clicked_destination_without_selecting_it() -> Result<()> {
    let text = "先頭 [![猫](cat.png)](https://example.org/)";
    let mut s = Session::default();
    s.tabs.push(Editor::from_text(text.into()));
    let selection = s.active().buffer.primary_range();
    assert_eq!(s.active().link_at(text.find('猫').unwrap()), Some(("cat.png".into(), true)));
    let byte = text.find("https").unwrap();
    assert_eq!(s.active().link_at(byte), Some(("https://example.org/".into(), false)));
    assert_eq!(s.open_link_at(byte)?, Outcome::OpenExternal("https://example.org/".into()));
    assert!(s.open_link_at(0).is_err());
    assert_eq!(s.active().buffer.primary_range(), selection);
    Ok(())
}

#[test]
fn open_link_reuses_tabs_and_jumps_to_decoded_headings() -> Result<()> {
    let dir = tempdir()?;
    let source = dir.path().join("source.md");
    let notes = dir.path().join("Meeting Notes.MD");
    let title = "direction\n\n## 決定事項\n\nChosen.";
    write(&source, "[Go](Meeting%20Notes.MD#%E6%B1%BA%E5%AE%9A%E4%BA%8B%E9%A0%85)")?;
    write(&notes, title)?;
    let mut s = Session::default();
    s.add(Some(notes.clone()))?;
    s.add(Some(source))?;
    assert!(s.active().space_key(K::Char(' '), |_| unreachable!()));
    assert_eq!(s.workspace_picker_key(K::Char('o')), Some(Outcome::Done));
    assert_eq!(s.tabs.len(), 2);
    assert_eq!(s.active().path, notes);
    assert_eq!(s.active().buffer.head, title.find("##").unwrap());
    let mut external = Session::default();
    external
        .tabs
        .push(Editor::from_text("[site](https://example.org/a)".into()));
    assert!(external.active().space_key(K::Char(' '), |_| unreachable!()));
    assert_eq!(
        external.workspace_key(K::Char('o'), KeyModifiers::NONE),
        Some(Outcome::OpenExternal("https://example.org/a".into()))
    );
    Ok(())
}

#[test]
fn completed_buffer_command_switches_to_an_existing_draft() {
    let mut s = Session::default();
    s.add(None).unwrap();
    s.active().key(K::Char('i'));
    s.active().key(K::Char('猫'));
    s.active().key(K::Esc);
    s.add(None).unwrap();
    for c in ":uff".chars() {
        s.active().key(K::Char(c));
    }
    s.active().key(K::Tab);
    assert_eq!(s.active().cmd, "buffer-picker");
    assert_eq!(s.submit_command(&mut Vec::new(), |_| unreachable!()), named::Outcome::Done);
    s.active().clipboard_paste("[scratch]".into());
    assert_eq!(s.workspace_picker_key(K::Enter), Some(Outcome::Done));
    assert_eq!(s.active().buffer.text(), "猫");
    assert_eq!(s.tabs.len(), 2);
}

#[test]
fn command_completion_ranks_prefix_then_substring_then_fuzzy() {
    use named::GuiCommand;

    let mut e = Editor::default();
    for c in ":revie".chars() {
        e.key(K::Char(c));
    }
    let (names, selected) = e.palette_candidates(GuiCommand::NAMES);
    assert_eq!(
        &names[..6],
        &[
            "review",
            "cancel-review",
            "open-preview",
            "toggle-file-preview",
            "toggle-preview",
            "toggle-review",
        ]
    );
    assert_eq!(selected, None);
    assert!(e.completion_key(K::Tab, GuiCommand::NAMES));
    assert_eq!(e.cmd, "review");
    let (names, selected) = e.palette_candidates(GuiCommand::NAMES);
    assert_eq!(names[0], "review");
    assert_eq!(selected, Some(0));
    assert!(e.completion_key(K::Down, GuiCommand::NAMES));
    assert_eq!(e.cmd, "cancel-review");
    assert!(e.completion_key(K::Down, GuiCommand::NAMES));
    assert_eq!(e.cmd, "open-preview");
    assert!(e.completion_key(K::Down, GuiCommand::NAMES));
    assert_eq!(e.cmd, "toggle-file-preview");
    assert!(e.completion_key(K::Down, GuiCommand::NAMES));
    assert_eq!(e.cmd, "toggle-preview");
    assert!(e.completion_key(K::Down, GuiCommand::NAMES));
    assert_eq!(e.cmd, "toggle-review");

    e.key(K::Esc);
    for c in ":finding".chars() {
        e.key(K::Char(c));
    }
    assert!(e.completion_key(K::Tab, GuiCommand::NAMES));
    assert_eq!(e.cmd, "accept-finding");
    assert!(e.completion_key(K::Down, GuiCommand::NAMES));
    assert_eq!(e.cmd, "decline-finding");
    assert!(e.completion_key(K::Down, GuiCommand::NAMES));
    assert_eq!(e.cmd, "goto-next-finding");
    assert!(e.completion_key(K::Down, GuiCommand::NAMES));
    assert_eq!(e.cmd, "goto-previous-finding");

    e.key(K::Esc);
    for c in ":inorg".chars() {
        e.key(K::Char(c));
    }
    assert!(e.completion_key(K::Tab, GuiCommand::NAMES));
    assert_eq!(e.cmd, "toggle-input-origins");
}

#[test]
fn open_commands_complete_and_open_relative_to_the_current_project() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("first");
    let next = dir.path().join("second");
    create_dir_all(&root)?;
    create_dir_all(&next)?;
    write(dir.path().join("second.txt"), "not a folder")?;
    write(next.join("notes.md"), "second project\n")?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::open_locked(&db, vec![root], |_| {})?;
    s.prompt_open_folder();
    s.active().cmd.push_str("../sec");
    s.active().key(K::Tab);
    assert_eq!(s.active().cmd, format!("open-folder ../second{MAIN_SEPARATOR}"));
    assert_eq!(s.submit_command(&mut Vec::new(), |_| unreachable!()), Outcome::Done);
    assert_eq!(s.project_root(), Some(next.as_path()));

    let e = s.active();
    e.set_mode(Mode::Command);
    e.cmd = "open not".into();
    e.key(K::Tab);
    assert_eq!(e.cmd, "open notes.md");
    assert_eq!(s.submit_command(&mut Vec::new(), |_| unreachable!()), Outcome::Done);
    assert_eq!(s.active().path, next.join("notes.md"));
    assert_eq!(s.active().buffer.text(), "second project\n");
    Ok(())
}

#[test]
fn write_commands_complete_and_save_relative_to_the_open_project() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("project");
    let drafts = root.join("下書き");
    create_dir_all(&drafts)?;
    assert_ne!(root, std::env::current_dir()?);
    let db = dir.path().join("session.sqlite");
    let mut s = Session::open_locked(&db, vec![root], |_| {})?;
    for (verb, outcome) in [("w", Outcome::Done), ("wq", Outcome::Close(LastTab::Exit))] {
        s.new_scratch();
        let e = s.active();
        e.replace(0, 0, "本文\n");
        e.key(K::Esc);
        for c in format!(":{verb} 下").chars() {
            e.key(K::Char(c));
        }
        e.key(K::Tab);
        assert_eq!(e.cmd, format!("{verb} 下書き{MAIN_SEPARATOR}"));
        let filename = format!("{verb}.md");
        e.cmd.push_str(&filename);
        assert_eq!(s.submit_command(&mut Vec::new(), |_| unreachable!()), outcome);
        let path = drafts.join(filename);
        assert_eq!(fs::read_to_string(&path)?, "本文\n");
        assert_eq!(s.active().path, path.canonicalize()?);
    }
    Ok(())
}

#[test]
fn fuzzy_path_completion_keeps_matches_alongside_a_prefix() -> Result<()> {
    let dir = tempdir()?;
    for name in ["tsm.md", "test.md", "steam.md"] {
        write(dir.path().join(name), "")?;
    }
    for command in ["open", "w"] {
        let input = |name: &str| format!("{command} {}", dir.path().join(name).display());
        let mut e = Editor { cmd: input("tsm"), ..Default::default() };
        e.set_mode(Mode::Command);
        e.key(K::Tab);
        assert_eq!(e.candidates(8).collect::<Vec<_>>(), [("tsm.md", true), ("test.md", false)]);
        e.key(K::Down);
        assert_eq!(e.cmd, input("test.md"));
        e.key(K::Up);
        assert_eq!(e.cmd, input("tsm.md"));
    }
    Ok(())
}

#[test]
fn path_completion_keeps_directory_and_cycles_unicode_names() -> Result<()> {
    let dir = tempdir()?;
    for name in ["猫 a.md", "猫 b.md", "犬.md"] {
        write(dir.path().join(name), "")?;
    }
    for command in ["open", "w"] {
        let prefix = format!("{command} {}{MAIN_SEPARATOR}", dir.path().display());
        let mut e = Editor { cmd: prefix.clone(), ..Default::default() };
        e.set_mode(Mode::Command);
        e.key(K::Tab);
        assert_eq!(e.cmd, format!("{prefix}犬.md"));
        assert_eq!(e.candidates(8).find(|(_, selected)| *selected), Some(("犬.md", true)));
        e.cmd = format!("{prefix}猫");
        e.key(K::Right);
        e.key(K::Tab);
        assert_eq!(e.cmd, format!("{prefix}猫 "));
        e.key(K::Tab);
        e.key(K::Tab);
        assert_eq!(e.cmd, format!("{prefix}猫 b.md"));
        assert_eq!(e.candidates(8).find(|(_, selected)| *selected), Some(("猫 b.md", true)));
        e.key(K::BackTab);
        assert_eq!(e.cmd, format!("{prefix}猫 a.md"));
        e.choose_completion("猫 b.md");
        assert_eq!(e.cmd, format!("{prefix}猫 b.md"));
        assert!(e.palette_candidates(&[]).0.is_empty());
        e.key(K::Right);
        e.cmd = format!("{prefix}猫b");
        e.key(K::Tab);
        assert_eq!(e.cmd, format!("{prefix}猫 b.md"));
    }
    Ok(())
}

#[test]
fn markdown_format_is_one_unsaved_edit() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("draft.md");
    let original = "日本語Rust入門\n\n```json\n{\"z\":1e2,\"a\":2,\"z\":3}\n```\n\n```json\n{broken:1}\n```\n\n```js\n{\"a\":1}\n```\n";
    let formatted = original
        .replace("日本語Rust入門", "日本語 Rust 入門")
        .replace("{\"z\":1e2,\"a\":2,\"z\":3}", "{ \"z\": 1e2, \"a\": 2, \"z\": 3 }");
    write(&path, original)?;
    let mut e = open_file(&path)?;
    for key in [' ', 'm'] {
        assert!(e.space_key(K::Char(key), |_| unreachable!()));
    }
    assert_eq!(e.buffer.text(), formatted);
    assert_eq!(fs::read_to_string(&path)?, original);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text(), original);
    for command in [":fmt", ":format"] {
        for c in command.chars() {
            e.key(K::Char(c));
        }
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), formatted);
        assert!(e.buffer.dirty);
    }
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text(), original);
    assert!(!e.buffer.dirty);
    e.key(K::Char('U'));
    assert_eq!(e.buffer.text(), formatted);
    assert_eq!(fs::read_to_string(path)?, original);
    Ok(())
}

#[cfg(test)]
fn save_test_editor(dir: &Path, path: Option<&Path>) -> Result<Editor> {
    // Keep both reads and writes out of the standalone editor's user cache.
    let mut session = Session::restore(&dir.join("session.sqlite"))?;
    session.add(path.map(Path::to_owned))?;
    Ok(session.tabs.pop().unwrap())
}

#[test]
fn json_save_preserves_source_and_explicit_format_is_undoable() -> Result<()> {
    for (name, original, formatted) in [
        (
            "data.json",
            "{\"name\":\"日本語Rust\",\"active\":true}\n",
            "{ \"name\": \"日本語Rust\", \"active\": true }\n",
        ),
        (
            "settings.JSONC",
            "{\n// 日本語Rust\n\"active\":true\n}\n",
            "{\n  // 日本語Rust\n  \"active\": true\n}\n",
        ),
        (
            "package.json",
            "{\"dependencies\":{\"z\":\"1\",\"a\":\"2\"},\"name\":\"demo\"}\n",
            "{ \"name\": \"demo\", \"dependencies\": { \"a\": \"2\", \"z\": \"1\" } }\n",
        ),
        (
            "Package.JSON",
            "{\"dependencies\":{\"z\":\"1\",\"a\":\"2\"},\"name\":\"demo\"}\n",
            "{ \"dependencies\": { \"z\": \"1\", \"a\": \"2\" }, \"name\": \"demo\" }\n",
        ),
    ] {
        let dir = tempdir()?;
        let path = dir.path().join(name);
        let mut e = save_test_editor(dir.path(), None)?;
        e.clipboard_paste(original.into());
        e.save_file(path.to_str().unwrap())?;
        assert_eq!(fs::read_to_string(&path)?, original);
        for c in ":fmt".chars() {
            e.key(K::Char(c));
        }
        e.key(K::Enter);
        assert_eq!(e.buffer.text(), formatted);
        assert_eq!(fs::read_to_string(&path)?, original);
        e.key(K::Char('u'));
        assert_eq!(e.buffer.text(), original);
    }
    Ok(())
}

#[test]
fn explicit_table_commands_are_unsaved_and_reversible() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("table.md");
    let original = "日本語Rust\n\n> A | B | C | D\n> --- | :--- | ---: | :---:\n> 猫  |   | `a  b` | x\\|y\n\n```md\n| keep |\n| --- |\n```\n";
    let compact = original
        .replace("A | B | C | D", "| A | B | C | D |")
        .replace("--- | :--- | ---: | :---:", "| - | :- | -: | :-: |")
        .replace("猫  |   | `a  b` | x\\|y", "| 猫 |  | `a  b` | x\\|y |");
    write(&path, original)?;
    let mut e = open_file(&path)?;
    let command = |e: &mut Editor, name: &str| {
        for c in name.chars() {
            e.key(K::Char(c));
        }
        e.key(K::Enter);
    };
    command(&mut e, ":collapse-tables");
    assert_eq!(e.buffer.text(), compact);
    command(&mut e, ":collapse-tables");
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text(), original);
    command(&mut e, ":format-with-tables");
    assert!(e.buffer.text().contains("日本語 Rust"));
    assert!(e.buffer.text().contains("> | A"));
    assert_eq!(fs::read_to_string(path)?, original);
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn local_document_calls_keep_distinct_paths_with_the_same_display_name() -> Result<()> {
    use std::os::unix::ffi::OsStrExt;

    let dir = tempdir()?;
    let path = dir.path().join(ffi::OsStr::from_bytes(b"\xff.md"));
    let other = dir.path().join("�.md");
    assert_eq!(path.to_string_lossy(), other.to_string_lossy());
    write(&path, "春\n")?;
    write(&other, "秋\n")?;
    let mut editor = open_file(&path)?;
    assert_eq!(editor.buffer.text(), "春\n");
    editor.apply_format("夏\n");
    editor.save_file("")?;
    assert_eq!(fs::read_to_string(path)?, "夏\n");
    assert_eq!(fs::read_to_string(other)?, "秋\n");
    Ok(())
}

#[test]
fn autoformat_ignores_extension_and_keeps_conflicting_draft() -> Result<()> {
    let dir = tempdir()?;
    let source = dir.path().join("draft.txt");
    let original = "日本語Rust入門\n";
    write(&source, original)?;
    let mut e = save_test_editor(dir.path(), Some(&source))?;
    e.save_file("")?;
    assert_eq!(fs::read_to_string(&source)?, "日本語 Rust 入門\n");
    assert_eq!(e.buffer.text(), "日本語 Rust 入門\n");
    assert!(!e.buffer.dirty);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text(), original);
    assert!(e.buffer.dirty);
    write(&source, "external")?;
    e.cmd = "w".into();
    assert!(e.save_file("").is_err());
    assert_eq!(e.buffer.text(), original);
    assert_eq!(fs::read_to_string(source)?, "external");
    Ok(())
}

#[test]
fn failed_save_as_keeps_the_unformatted_draft_and_original_path() -> Result<()> {
    let dir = tempdir()?;
    let source = dir.path().join("draft.md");
    write(&source, "日本語\n")?;
    let mut e = save_test_editor(dir.path(), Some(&source))?;
    for c in "ARust".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Esc);
    let missing = dir.path().join("missing/new.md");
    assert!(e.save_file(missing.to_str().unwrap()).is_err());
    assert_eq!(e.path, source);
    assert_eq!(e.buffer.text(), "日本語Rust\n");
    assert!(e.buffer.dirty);
    e.save_file("")?;
    assert_eq!(fs::read_to_string(source)?, "日本語 Rust\n");
    Ok(())
}

#[test]
#[cfg(windows)]
fn only_wsl_shares_bypass_replace_file() {
    assert!(is_wsl_share(Path::new(r"\\wsl$\Ubuntu\note.md")));
    assert!(is_wsl_share(Path::new(r"\\?\UNC\WSL.localhost\Debian\下書き.md")));
    assert!(!is_wsl_share(Path::new(r"\\?\C:\wsl.localhost\note.md")));
    assert!(!is_wsl_share(Path::new(r"\\server\wsl$\note.md")));
    assert!(!is_wsl_share(Path::new(r"\\wsl.localhost.example\share\note.md")));
}

#[test]
fn focus_loss_formats_the_named_file_not_the_pending_save_as_path() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("note.md");
    write(&path, "日本語\n")?;
    let mut e = save_test_editor(dir.path(), Some(&path))?;
    for c in "ARust".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Esc);
    let other = dir.path().join("other.md");
    e.cmd = format!("w {}", other.display());
    assert!(!e.sync_with_disk(false)?);
    assert_eq!(fs::read_to_string(&path)?, "日本語\n");
    assert!(e.sync_with_disk(true)?);
    assert_eq!(fs::read_to_string(&path)?, "日本語 Rust\n");
    assert!(!e.buffer.dirty && !other.exists());
    Ok(())
}

#[test]
fn reload_only_clean_files_and_keep_undo_and_disk_conflict_protection() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("notes.txt");
    write(&path, "日本語\nRust")?;
    let mut e = open_file(&path)?;
    e.key(K::Char('g'));
    e.key(K::Char('e'));
    write(&path, "前\n日本語\nRust")?;
    assert!(e.sync_with_disk(false)?);
    assert!(!e.buffer.dirty);
    assert_eq!(&e.buffer.text()[e.buffer.head..], "Rust");
    assert!(!e.sync_with_disk(false)?);
    remove_file(&path)?;
    assert!(e.sync_with_disk(false).is_err());
    assert_eq!(e.buffer.text(), "前\n日本語\nRust");
    e.key(K::Char('u'));
    write(&path, "external")?;
    assert!(e.buffer.dirty);
    assert!(e.sync_with_disk(false)?);
    assert!(e.disk_conflict);
    assert!(!e.sync_with_disk(true)?);
    assert_eq!(e.buffer.text(), "日本語\nRust");
    assert!(e.save_file("").is_err());
    assert_eq!(fs::read_to_string(&path)?, "external");
    for key in [' ', 'l', 'n'] {
        assert!(e.space_key(K::Char(key), |_| unreachable!()));
    }
    assert_eq!(e.buffer.text(), "日本語\nRust");
    for key in [' ', 'l'] {
        e.space_key(K::Char(key), |_| unreachable!());
    }
    write(&path, "newest")?;
    e.space_key(K::Char('y'), |_| unreachable!());
    assert_eq!(e.buffer.text(), "newest");
    assert!(!e.buffer.dirty && !e.disk_conflict);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text(), "日本語\nRust");
    assert!(e.buffer.dirty);
    Ok(())
}

#[test]
fn restore_accepts_only_grapheme_boundaries() {
    let text = "猫か\u{3099}👩‍💻🇯🇵\r\n";
    let mut editor = Editor::from_text(text.into());
    for head in 0..=text.len() + 1 {
        editor.buffer.head = head;
        assert_eq!(
            editor.buffer.validate_history(),
            head == text.len() || text.grapheme_indices(true).any(|(at, _)| at == head),
            "byte {head}"
        );
    }
}

#[test]
fn restore_old_unicode_snapshots_on_both_sides_of_history() -> Result<()> {
    use serde_json::{json, to_value};
    let dir = tempdir()?;
    let path = dir.path().join("session.json");
    let mut session = Session::default();
    session.add(None)?;
    let mut stored = to_value(session)?;
    let point = |i: usize| json!({"ranges": [[i,i]], "primary": 0});
    let tab = &mut stored["tabs"][0];
    tab["text"] = json!("α猫z");
    tab["head"] = json!(2);
    tab["spans"] = point(2);
    tab["undo"] = json!([{"text":"β猫z", "spans":point(0), "next":point(2)}]);
    tab["redo"] = json!([{"text":"α犬猫z", "spans":point(5), "next":point(2)}]);
    atomic(&path, &stored)?;
    let session = Session::restore(&path)?;
    session.persist(&path)?;
    let mut session = Session::restore(&path)?;
    let e = session.active();
    for (key, expected, head) in
        [('u', "β猫z", 0), ('U', "α猫z", 2), ('U', "α犬猫z", 5), ('u', "α猫z", 2)]
    {
        e.key(K::Char(key));
        assert_eq!((e.buffer.text(), e.buffer.head), (expected, head));
    }
    Ok(())
}

#[test]
fn grouped_edits_preserve_reader_snapshots_and_saved_undo() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("note.md");
    write(&path, "猫\r\n犬")?;
    let mut e = open_file(&path)?;
    for c in "iあ".chars() {
        e.key(K::Char(c));
    }
    let reader = e.buffer.snapshot();
    for c in "いう".chars() {
        e.key(K::Char(c));
    }
    assert_eq!(reader.as_str(), "あ猫\r\n犬");
    e.key(K::Esc);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text(), "猫\r\n犬");
    assert!(!e.buffer.dirty);
    e.key(K::Char('U'));
    assert_eq!(e.buffer.text(), "あいう猫\r\n犬");
    Ok(())
}

#[test]
fn last_modification_survives_restore_per_tab() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("session.json");
    let source = dir.path().join("notes.md");
    write(&source, "猫abcd")?;
    let mut s = Session::default();
    s.add(Some(source))?;
    for c in "lldgh".chars() {
        s.active().key(K::Char(c));
    }
    s.add(None)?;
    for c in "i犬xyz".chars() {
        s.active().key(K::Char(c));
    }
    s.active().key(K::Esc);
    for c in "gh".chars() {
        s.active().key(K::Char(c));
    }
    s.persist(&file)?;
    let mut restored = Session::restore(&file)?;
    for (e, offset) in restored.tabs.iter_mut().zip(["猫a".len(), "犬xyz".len()]) {
        assert_eq!(e.buffer.head, 0);
        for c in "g.".chars() {
            e.key(K::Char(c));
        }
        assert_eq!(e.buffer.head, offset);
    }
    Ok(())
}

#[test]
fn template_survives_restart_without_claiming_an_existing_file() -> Result<()> {
    let dir = tempdir()?;
    let source = dir.path().join("SKILL.md");
    let db = dir.path().join("session.sqlite");
    let mut session = Session::restore(&db)?;
    session.add(Some(source.clone()))?;
    session.active().load_template("built-in\n");
    session.persist(&db)?;
    let mut session = Session::restore(&db)?;
    let ed = session.active();
    assert!(!ed.sync_with_disk(true)?);
    assert!(!ed.disk_conflict && !source.exists());
    assert_eq!(ed.buffer.text(), "built-in\n");
    ed.set_mode(Mode::Insert);
    ed.set_external_selection(0..8);
    ed.replace(0, 8, "local");
    write(&source, "external")?;
    assert!(ed.save_file("").is_err());
    assert_eq!(fs::read_to_string(&source)?, "external");
    fs::remove_file(&source)?;
    ed.save_file("")?;
    assert_eq!(fs::read_to_string(&source)?, "local\n");
    assert!(!ed.sync_with_disk(true)?);
    Ok(())
}

#[test]
fn restore_draft_and_history_without_overwriting_external_changes() -> Result<()> {
    let dir = tempdir()?;
    let source = dir.path().join("notes.txt");
    let session = dir.path().join("session.json");
    write(&source, "aが👩‍💻z")?;
    let mut s = Session::default();
    s.add(Some(source.clone()))?;
    for c in "lvld".chars() {
        s.active().key(K::Char(c));
    }
    s.add(None)?;
    for c in "i日本語".chars() {
        s.active().key(K::Char(c));
    }
    s.active().key(K::Esc);
    s.active().key(K::Char('u'));
    s.panes = Panes::Single(0);
    s.panes.split_to(1, Axis::Vertical);
    let stage = s.stage_checkpoint(session.clone());
    s.close(1); // A worker must serialize the captured state, not this later change.
    stage()?.persist(&session)?;
    write(&source, "external")?;
    let mut s = Session::restore(&session)?;
    assert_eq!((s.tabs.len(), s.panes.tabs(), s.panes.focus()), (2, &[0, 1][..], 1));
    s.active().key(K::Char('U'));
    let draft = s.active();
    assert_eq!((draft.buffer.text(), draft.buffer.head), ("日本語", 6));
    s.active().key(K::Char('u'));
    s.active().key(K::Char('i'));
    s.active().key(K::Char('別'));
    s.active().key(K::Esc);
    s.active().key(K::Char('U'));
    assert_eq!(s.active().buffer.text(), "別");
    s.panes.focus_on(0);
    assert!(s.active().path.as_os_str().is_empty());
    assert_eq!(s.active().buffer.text(), "az");
    s.active().key(K::Char('u'));
    assert_eq!(s.active().buffer.text(), "aが👩‍💻z");
    assert_eq!(fs::read_to_string(source)?, "external");
    Ok(())
}
