#[cfg(windows)]
use std::ffi::c_void;
#[cfg(test)]
use std::fs::{remove_file, write};
#[cfg(windows)]
use std::ptr::null;
#[cfg(windows)]
use std::ptr::null_mut;
use std::{
    cmp::Reverse,
    fs,
    fs::{create_dir_all, read_dir},
    io::{BufWriter, Error, ErrorKind, Read, Result, Write},
    mem::{replace, take},
    path::{MAIN_SEPARATOR, Path, is_separator},
    sync::Arc,
    time::Duration,
};

use blake3::hash;
use dirs::{cache_dir, data_local_dir, state_dir};
use jiff::ZonedDateTime;
use named::names;
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{Atom, AtomKind, CaseMatching, Normalization},
};
use picker::Step;
use reqwest::{blocking::Client, redirect::Policy};
use serde::de::DeserializeOwned;
use serde_json::{from_str, to_writer};
#[cfg(unix)]
use tempfile::Builder;
use tempfile::NamedTempFile;
#[cfg(test)]
use tempfile::tempdir;
#[cfg(feature = "ime")]
use untitled_ime::USER_DICTIONARY_TEMPLATE;
#[cfg(feature = "ime")]
use untitled_ime::load_history;
#[cfg(feature = "ime")]
use untitled_ime::set_user_dictionary;
#[cfg(feature = "ime")]
use untitled_ime::validate_user_dictionary;
#[cfg(feature = "ime")]
use untitled_ime::with_registered_word;

use super::{is_json, *};
use crate::{runtime_log::debug, theme::Appearance};

pub fn startup_clock() -> (String, Duration) {
    let now = ZonedDateTime::now();
    let next = Duration::from_secs((60 - now.second()) as u64)
        - Duration::from_nanos(now.subsec_nanosecond() as u64);
    (now.strftime("%Y-%m-%d (%a) %H:%M").to_string(), next)
}

pub fn startup_weather() -> Option<String> {
    let client = Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(Policy::none())
        .build()
        .ok()?;
    let response = client.get("https://wttr.in/?m&format=3").send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut text = String::new();
    response.take(513).read_to_string(&mut text).ok()?;
    weather_line(&text).map(str::to_owned)
}

fn weather_line(text: &str) -> Option<&str> {
    let line = text.trim();
    if text.len() > 512 || !line.ends_with("°C") || line.chars().any(char::is_control) {
        return None;
    }
    if let Some((location, conditions)) = line.split_once(':')
        && let Some((lat, lon)) = location.split_once(',')
        && let (Ok(lat), Ok(lon)) = (lat.trim().parse::<f64>(), lon.trim().parse::<f64>())
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
    {
        return Some(conditions.trim_start());
    }
    Some(line)
}

fn disk(path: &Path) -> Result<Option<Arc<String>>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s.into())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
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
fn persist_document(path: &Path, text: &str, existed: bool) -> Result<()> {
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
        temp.as_file().set_permissions(target.metadata()?.permissions())?;
    }
    temp.as_file().sync_all()?;
    if existed {
        #[cfg(windows)]
        replace_document(temp, path)?;
        #[cfg(not(windows))]
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(())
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
        .join("untitled/session-v3.sqlite"))
}
#[cfg(feature = "ime")]
pub(super) fn user_dictionary_path() -> Result<PathBuf> {
    let dir = data_local_dir().ok_or_else(|| Error::other("No user data directory"))?;
    absolute(&dir.join("untitled/ime-dictionary.tsv"))
}
impl Editor {
    pub fn completion_key(&mut self, key: K, extra: &[&'static str]) -> bool {
        if self.mode() != Mode::Command {
            return false;
        }
        let Some(step) = Step::from_key(key) else { return false };
        if self.completions.is_empty() && !matches!(key, K::Tab | K::BackTab) {
            return false;
        }
        self.prompt_cursor = None;
        if !self.completions.is_empty() {
            let i = step.index(self.completion_index, self.completions.len());
            self.cmd.replace_range(self.completion_start.., &self.completions[i]);
            self.completion_index = Some(i);
            return true;
        }
        self.start_completion(extra, step == Step::Previous);
        true
    }
    fn start_completion(&mut self, extra: &[&'static str], backward: bool) {
        let fuzzy = |query| {
            Atom::new(query, CaseMatching::Smart, Normalization::Smart, AtomKind::Fuzzy, false)
        };
        if !self.cmd.contains(' ') {
            let atom = fuzzy(&self.cmd);
            let mut matcher = Matcher::new(Config::DEFAULT);
            let mut buf = Vec::new();
            let mut hits: Vec<_> = names()
                .chain(extra.iter().copied())
                .filter_map(|name| {
                    let (rank, score) = if name.starts_with(&self.cmd) {
                        (0, 0)
                    } else if name.contains(&self.cmd) {
                        (1, 0)
                    } else {
                        (2, atom.score(Utf32Str::new(name, &mut buf), &mut matcher)?)
                    };
                    Some((rank, Reverse(score), name))
                })
                .collect();
            hits.sort_unstable();
            let names = hits.into_iter().map(|(_, _, name)| name.to_owned()).collect();
            self.apply_candidates(0, names, backward);
            return;
        }
        let Some(("open" | "w", arg)) = self.cmd.split_once(' ') else {
            return;
        };
        let leaf = arg.rsplit(is_separator).next().unwrap();
        let dir = &arg[..arg.len() - leaf.len()];
        let start = self.cmd.len() - leaf.len();
        let Ok(entries) = read_dir(if dir.is_empty() { "." } else { dir }) else {
            return;
        };
        let atom = fuzzy(leaf);
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let mut buf = Vec::new();
        let mut hits: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                let mut name = entry.file_name().into_string().ok()?;
                if name.chars().any(char::is_control)
                    || (name.starts_with('.') && !leaf.starts_with('.'))
                {
                    return None;
                }
                if entry.path().is_dir() {
                    name.push(MAIN_SEPARATOR);
                }
                let score = atom.score(Utf32Str::new(&name, &mut buf), &mut matcher)?;
                Some((!name.starts_with(leaf), Reverse(score), name))
            })
            .collect();
        hits.sort_unstable();
        let names = hits.into_iter().map(|(_, _, name)| name).collect();
        self.apply_candidates(start, names, backward);
    }
    fn apply_candidates(&mut self, start: usize, names: Vec<String>, backward: bool) {
        let Some(first) = names.first() else { return };
        let last = names.last().unwrap();
        let typed = &self.cmd[start..];
        let mut common = first.as_str();
        for name in &names[1..] {
            let len: usize = common
                .chars()
                .zip(name.chars())
                .take_while(|(a, b)| a == b)
                .map(|(c, _)| c.len_utf8())
                .sum();
            common = &common[..len];
            if common.len() <= typed.len() {
                break;
            }
        }
        let candidate = if backward {
            last
        } else if common.len() > typed.len() && common.starts_with(typed) {
            common
        } else {
            first
        };
        self.cmd.replace_range(start.., candidate);
        if start == 0 || names.len() > 1 {
            self.completion_start = start;
            self.completion_index = names.iter().position(|name| name == &self.cmd[start..]);
            self.completions = names;
        }
    }
    pub fn reload_from_disk(&mut self) {
        match fs::read_to_string(&self.path) {
            Ok(text) => self.accept_disk_text(text),
            Err(e) => self.msg = format!("Not reloaded: {e}"),
        }
    }
    pub fn sync_with_disk(&mut self, save_edits: bool) -> Result<bool> {
        if self.path.as_os_str().is_empty() {
            return Ok(false);
        }
        let current = disk(&self.path)?;
        let conflict = self.buffer.dirty && current != self.buffer.baseline;
        let warning_changed = replace(&mut self.disk_conflict, conflict) != conflict;
        if self.buffer.dirty {
            if save_edits && !conflict {
                self.write_document(self.path.clone(), current.is_some())?;
                return Ok(true);
            }
            return Ok(warning_changed);
        }
        match current {
            Some(text) if Some(&text) != self.buffer.baseline.as_ref() => {
                self.accept_disk_text(Arc::unwrap_or_clone(text));
                Ok(true)
            }
            None if self.buffer.baseline.is_some() => {
                Err(Error::new(ErrorKind::NotFound, "File removed; buffer kept"))
            }
            _ => Ok(warning_changed),
        }
    }
    pub fn title(&self) -> String {
        if let Some(source) = &self.ghosttext_source {
            return source.host.as_ref().map_or_else(|| "👻".into(), |host| format!("👻{host}"));
        }
        self.path.file_name().map_or_else(
            || match self.scratch_number {
                0 | 1 => "[scratch]".into(),
                n => format!("[scratch {n}]"),
            },
            |s| s.to_string_lossy().into_owned(),
        )
    }
    pub fn startup_clock_row(&self, cols: usize, rows: usize) -> Option<usize> {
        (self.ghosttext_source.is_none()
            && self.path.as_os_str().is_empty()
            && self.buffer.text.is_empty()
            && matches!(self.mode(), Mode::Normal | Mode::Insert)
            && self.pending() == Pending::None
            && cols >= "2026-12-05 (Sat) 12:34".len() + 2
            && rows >= 3)
            .then_some(rows / 2)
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
        Some(title.replace(char::is_control, "�"))
    }
    pub(super) fn validate_history(&mut self) -> bool {
        let boundary = |s: &str, i| i == s.len() || s.grapheme_indices(true).any(|(at, _)| at == i);
        let valid = boundary(&self.buffer.text, self.buffer.head)
            && self.buffer.spans.valid(&self.buffer.text)
            && Revision::valid_stack(self.buffer.undo.make_contiguous(), &self.buffer.text, true)
            && Revision::valid_stack(self.buffer.redo.make_contiguous(), &self.buffer.text, false);
        if valid {
            self.buffer.history_bytes = self
                .buffer
                .undo
                .iter()
                .chain(&self.buffer.redo)
                .map(Revision::bytes)
                .sum();
            self.buffer.trim_history();
        }
        valid
    }
    pub fn cache(&self) -> Result<()> {
        if self.buffer.journal.is_some() {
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
        if self.buffer.journal.is_some() {
            return Err(Error::other("Use a new tab to keep the SQLite revision history"));
        }
        let next = open_file(path)?;
        self.cache()?;
        *self = next;
        Ok(())
    }
    pub(super) fn save_file(&mut self, arg: &str) -> Result<()> {
        let path = if !arg.is_empty() {
            absolute(Path::new(arg))?
        } else if self.path.as_os_str().is_empty() {
            return Err(Error::other("Use :w PATH to name this tab"));
        } else {
            self.path.clone()
        };
        if let Some(journal) = &self.buffer.journal
            && path != self.path
        {
            journal.check_new_path(&path)?;
        }
        let previous = disk(&path)?;
        if (path == self.path && previous != self.buffer.baseline)
            || (path != self.path && previous.is_some())
        {
            return Err(Error::other("File changed or already exists; use :w NEW_PATH"));
        }
        self.write_document(path, previous.is_some())
    }
    fn write_document(&mut self, path: PathBuf, existed: bool) -> Result<()> {
        #[cfg(feature = "ime")]
        let dictionary = user_dictionary_path().is_ok_and(|dictionary| dictionary == path);
        #[cfg(not(feature = "ime"))]
        let dictionary = false;
        let formatted = if dictionary {
            #[cfg(feature = "ime")]
            validate_user_dictionary(&self.buffer.text)?;
            None
        } else if is_json(&path) {
            None
        } else {
            self.formatted_markdown(false)?
        };
        let fork = if path != self.path && !self.path.as_os_str().is_empty() {
            self.buffer.journal.as_ref().map(|journal| journal.fork(&self.buffer)).transpose()?
        } else {
            None
        };
        persist_document(&path, formatted.as_deref().unwrap_or(&self.buffer.text), existed)?;
        if let Some(fork) = fork {
            self.buffer.journal = Some(fork);
        }
        if let Some(text) = formatted {
            self.apply_format(&text);
        }
        #[cfg(feature = "ime")]
        if dictionary {
            set_user_dictionary(path.clone());
        }
        self.ghosttext_connected = false;
        self.ghosttext_source = None;
        self.path = path;
        self.buffer.baseline = Some(self.buffer.text.clone());
        self.mark_disk_revision();
        self.buffer.dirty = false;
        self.disk_conflict = false;
        self.cache()
    }
}
pub fn open_file(path: &Path) -> Result<Editor> {
    open_document(path, true)
}
fn open_document(path: &Path, use_cache: bool) -> Result<Editor> {
    let path = absolute(path)?;
    let baseline = disk(&path)?;
    if use_cache
        && let Some(mut e) =
        cache_path(&path, "files-v2").and_then(|p| load::<Editor>(&p).ok().flatten())
        && e.path == path
        && !e.buffer.dirty
        && Some(&e.buffer.text) == baseline.as_ref()
        && e.validate_history()
    {
        e.set_mode(Mode::Normal);
        e.buffer.normalize();
        return Ok(e);
    }
    Ok(Editor {
        buffer: Buffer {
            text: baseline.as_deref().cloned().unwrap_or_default().into(),
            baseline,
            ..Default::default()
        },
        path,
        ..Default::default()
    })
}

#[derive(Default, Serialize, Deserialize)]
pub struct Session<T = Editor> {
    #[serde(default)]
    pub last_scratch_number: usize,
    #[serde(default)]
    pub zoom_steps: i8,
    #[serde(default)]
    pub appearance: Appearance,
    pub tabs: Vec<T>,
    pub panes: [usize; 2],
    pub focus: usize,
    pub split: bool,
    #[serde(default)]
    pub horizontal: bool,
    #[serde(skip)]
    pub(super) closed_tabs: Vec<T>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) closed_ids: Vec<String>,
    #[serde(skip)]
    pub(super) sqlite_history: Option<PathBuf>,
    #[serde(skip)]
    pub(super) sqlite_writer: (std::cell::Cell<u64>, Arc<std::sync::Mutex<u64>>),
}

#[derive(Default, Serialize)]
pub(super) struct CheckpointTab {
    baseline: Option<Arc<String>>,
    undo: VecDeque<Revision>,
    redo: VecDeque<Revision>,
    spans: Spans,
    text: Arc<String>,
    head: usize,
    mode: Mode,
    path: PathBuf,
    scratch_number: usize,
    dirty: bool,
    cmd: String,
    msg: String,
    top: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    ghosttext_source: Option<GhostTextSource>,
}
impl CheckpointTab {
    pub(super) fn capture(e: &Editor, stacks: bool) -> Self {
        let ghosttext_source = if stacks { None } else { e.ghosttext_source.clone() };
        if e.ghosttext_connected {
            // Recover browser text as an unnamed draft without connection state.
            // SQLite stores its history separately; JSON keeps only the current text.
            return Self {
                text: e.buffer.text.clone(),
                scratch_number: e.scratch_number,
                dirty: !e.buffer.text.is_empty(),
                spans: if stacks { Spans::default() } else { e.buffer.spans.clone() },
                head: if stacks { 0 } else { e.buffer.head },
                ghosttext_source,
                ..Default::default()
            };
        }
        Self {
            baseline: e.buffer.baseline.clone(),
            undo: if stacks { e.buffer.undo.clone() } else { VecDeque::new() },
            redo: if stacks { e.buffer.redo.clone() } else { VecDeque::new() },
            spans: e.buffer.spans.clone(),
            text: e.buffer.text.clone(),
            head: e.buffer.head,
            mode: e.mode(),
            path: e.path.clone(),
            scratch_number: e.scratch_number,
            dirty: e.buffer.dirty,
            cmd: e.cmd.clone(),
            msg: e.msg.clone(),
            top: e.top,
            ghosttext_source,
        }
    }
}

impl Session {
    pub fn open(paths: Vec<PathBuf>) -> Result<(Self, PathBuf, fs::File)> {
        let (file, lock) = Self::lock()?;
        Ok((Self::open_locked(&file, paths)?, file, lock))
    }
    pub fn lock() -> Result<(PathBuf, fs::File)> {
        let file = session_path()?;
        create_dir_all(file.parent().unwrap())?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            // Continue to exclude older editor processes from the same workspace.
            .open(file.with_file_name("session-v1.lock"))?;
        lock.try_lock()
            .map_err(|err| Error::new(Error::from(err).kind(), "Cannot lock untitled session"))?;
        Ok((file, lock))
    }
    pub fn open_locked(file: &Path, paths: Vec<PathBuf>) -> Result<Self> {
        let mut session = Self::restore(file).map_err(|err| {
            Error::new(err.kind(), format!(
                "Cannot open session at {}: {err}. Back up the database and any sidecar files before attempting recovery or moving them aside.",
                file.display()
            ))
        })?;
        debug("session.restore_complete");
        for path in paths {
            session.open_argument(path)?;
        }
        if session.tabs.is_empty() {
            session.add(None)?;
            session.active().set_mode(Mode::Insert);
        }
        #[cfg(feature = "ime")]
        load_history(file.with_file_name("ime-history-v1.json"));
        #[cfg(feature = "ime")]
        if let Ok(path) = user_dictionary_path() {
            set_user_dictionary(path);
        }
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
    // GPUI handles, the picker and the display index never leave the UI thread.
    pub fn stage_checkpoint(
        &self,
        path: PathBuf,
    ) -> impl FnOnce() -> Result<NamedTempFile> + Send + use<> {
        let tabs = self.tabs.iter().map(|e| CheckpointTab::capture(e, true)).collect();
        let snapshot = self.with_tabs(tabs);
        move || stage_json(&path, &snapshot)
    }
}
impl<T> Session<T> {
    pub(super) fn with_tabs<U>(&self, tabs: Vec<U>) -> Session<U> {
        Session {
            last_scratch_number: self.last_scratch_number,
            tabs,
            zoom_steps: self.zoom_steps,
            appearance: self.appearance,
            panes: self.panes,
            focus: self.focus,
            split: self.split,
            horizontal: self.horizontal,
            closed_tabs: Vec::new(),
            closed_ids: self.closed_ids.clone(),
            sqlite_history: self.sqlite_history.clone(),
            sqlite_writer: Default::default(),
        }
    }
}
impl Session {
    pub(super) fn split_to(&mut self, target: usize, horizontal: bool) {
        self.panes = [self.panes[self.focus], target];
        self.focus = 1;
        self.split = true;
        self.horizontal = horizontal;
    }
    pub fn window_key(&mut self, key: K, mods: KeyModifiers) -> bool {
        let shortcut = if key == K::BackTab {
            PrefixCommand::shortcut(K::Tab, mods | KeyModifiers::SHIFT)
        } else {
            PrefixCommand::shortcut(key, mods)
        };
        if let Some(PrefixCommand::Workspace(command)) = shortcut {
            self.run_workspace(command);
            return true;
        }
        let e = self.active();
        let Some(nav) = e.navigation() else { return false };
        if nav.pending == Pending::Window {
            nav.pending = Pending::None;
            e.msg.clear();
            if matches!(mods, KeyModifiers::NONE | KeyModifiers::CONTROL) {
                match PrefixCommand::bound(Pending::Window, key) {
                    Some(PrefixCommand::Workspace(command)) => self.run_workspace(command),
                    Some(PrefixCommand::Builtin(command)) => {
                        self.builtin(command, "");
                    }
                    _ => (),
                }
            }
            return true;
        }
        if !matches!(nav.pending, Pending::None | Pending::Space) {
            return false;
        }
        if (mods == KeyModifiers::CONTROL && key == K::Char('w'))
            || (mods.is_empty()
                && PrefixCommand::bound(nav.pending, key) == Some(PrefixCommand::WindowMenu))
        {
            *nav = Navigation { pending: Pending::Window, count: 0 };
            e.msg.clear();
            return true;
        }
        false
    }
    pub fn goto_tab(&mut self, key: K) -> bool {
        if self.active().pending() != Pending::Goto {
            return false;
        }
        let Some(PrefixCommand::Workspace(command)) = PrefixCommand::bound(Pending::Goto, key)
        else {
            return false;
        };
        self.run_workspace(command);
        true
    }
    pub(super) fn cycle_tab(&mut self, forward: bool) {
        let count = self.active().navigation().map_or(1, |nav| take(nav).count.max(1));
        let n = self.tabs.len();
        let step = count % n;
        let index = &mut self.panes[self.focus];
        *index = (*index + if forward { step } else { n - step }) % n;
    }
    pub fn picker_open(&mut self, key: K, mods: KeyModifiers) -> bool {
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
        let old = self.panes[self.focus];
        if let Err(err) = self.add(Some(path)) {
            self.active().msg = err.to_string();
            return true;
        }
        let target = self.panes[self.focus];
        self.panes[self.focus] = old;
        if split {
            self.active().close_picker();
            self.split_to(target, key == K::Char('s'));
        }
        true
    }
    pub fn font_size(&self) -> f32 {
        16. + 2. * f32::from(self.zoom_steps.clamp(-5, 14))
    }
    pub fn restore(path: &Path) -> Result<Self> {
        let mut s = if cfg!(test) && !super::revision_sqlite::is_database(path) {
            load(path)?.unwrap_or_default()
        } else {
            super::revision_sqlite::load_session(path)?
        };
        if !s.tabs.iter_mut().all(Editor::validate_history)
            || (!s.tabs.is_empty() && s.panes.iter().any(|&p| p >= s.tabs.len()))
            || s.focus > usize::from(s.split)
        {
            return Err(Error::other("Invalid session; original preserved"));
        }
        for e in &mut s.tabs {
            if !e.path.as_os_str().is_empty() {
                let current = disk(&e.path);
                if current.as_ref().ok() != Some(&e.buffer.baseline) {
                    if !e.buffer.dirty
                        && let Ok(Some(text)) = current
                    {
                        let journal = e.buffer.journal.take();
                        *e = Editor {
                            path: e.path.clone(),
                            buffer: Buffer {
                                text: text.as_ref().clone().into(),
                                baseline: Some(text),
                                ..Default::default()
                            },
                            ..Default::default()
                        };
                        if let Some(journal) = journal {
                            e.start_disk_history(journal);
                        }
                    } else {
                        if e.buffer.journal.is_some() {
                            // Keep the path owner unique and let the normal write guard
                            // reject overwriting a changed or removed source file.
                            e.disk_conflict = true;
                            e.set_mode(Mode::Normal);
                            e.buffer.normalize();
                            e.cmd.clear();
                            continue;
                        }
                        let old = e.path.display().to_string();
                        e.path.clear();
                        e.scratch_number = 0;
                        e.buffer.baseline = None;
                        e.buffer.dirty = true;
                        e.msg = format!("Recovered from {old}; disk version changed");
                    }
                }
            }
            if e.path.as_os_str().is_empty() && e.scratch_number == 0 {
                s.last_scratch_number += 1;
                e.scratch_number = s.last_scratch_number;
            }
            e.set_mode(Mode::Normal);
            e.buffer.normalize();
            e.cmd.clear();
        }
        Ok(s)
    }
    pub fn persist(&self, path: &Path) -> Result<()> {
        if !cfg!(test) || super::revision_sqlite::is_database(path) {
            return super::revision_sqlite::save_session(self, path, None);
        }
        if self.tabs.iter().any(|e| e.ghosttext_connected) {
            self.stage_checkpoint(path.to_owned())()?.persist(path)?;
            return Ok(());
        }
        atomic(path, self)
    }
    pub fn prepare_sqlite_checkpoint(
        &self,
        path: &Path,
    ) -> Result<impl FnOnce() -> Result<()> + Send + use<>> {
        super::revision_sqlite::prepare_session(self, path, None)
    }
    pub(super) fn prepare_save_as(&self, arg: &str) -> Result<()> {
        let path = absolute(arg.as_ref())?;
        let from = &self.tabs[self.panes[self.focus]].path;
        if *from == path {
            return Ok(());
        }
        if self.tabs.iter().any(|tab| tab.path == path) {
            return Err(Error::other("Destination already has an open tab"));
        }
        if !from.as_os_str().is_empty() {
            self.persist(self.sqlite_history.as_deref().unwrap())?;
        }
        Ok(())
    }
    pub fn active(&mut self) -> &mut Editor {
        &mut self.tabs[self.panes[self.focus]]
    }
    #[cfg(feature = "ime")]
    pub(super) fn register_word(
        &mut self,
        path: &Path,
        reading: &str,
        spelling: &str,
    ) -> Result<()> {
        let tab = self.tabs.iter_mut().find(|e| e.path == path);
        if tab.as_ref().is_some_and(|e| e.buffer.dirty) {
            return Err(Error::other("Save the user dictionary tab before registering"));
        }
        let current = disk(path)?;
        let text = current.as_deref().map_or(USER_DICTIONARY_TEMPLATE, String::as_str);
        if let Some(updated) = with_registered_word(text, reading, spelling)? {
            create_dir_all(path.parent().unwrap())?;
            if disk(path)? != current {
                return Err(Error::other("User dictionary changed; retry registration"));
            }
            persist_document(path, &updated, current.is_some())?;
            if let Some(tab) = tab {
                tab.accept_disk_text(updated);
            }
        }
        set_user_dictionary(path.to_owned());
        Ok(())
    }
    #[cfg(feature = "ime")]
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
        let sqlite = self.sqlite_history.is_some();
        let idx = if let Some(path) = path {
            let path = absolute(&path)?;
            if let Some(i) = self.tabs.iter().position(|e| e.path == path) {
                i
            } else {
                let editor = open_document(&path, !sqlite)?;
                let editor = if let Some(db) = &self.sqlite_history {
                    super::revision_sqlite::reopen_file(db, editor)?
                } else {
                    editor
                };
                self.tabs.push(editor);
                self.tabs.len() - 1
            }
        } else {
            self.last_scratch_number += 1;
            self.tabs.push(Editor {
                scratch_number: self.last_scratch_number,
                buffer: Buffer {
                    journal: self.sqlite_history.as_deref().map(super::revision_sqlite::Journal::new),
                    ..Default::default()
                },
                ..Default::default()
            });
            self.tabs.len() - 1
        };
        self.panes[self.focus] = idx;
        let editor = &self.tabs[idx];
        if !editor.path.as_os_str().is_empty() {
            self.closed_tabs.retain(|closed| closed.path != editor.path);
        }
        if let Some(id) = super::revision_sqlite::document_id(editor) {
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
            if editor.path.as_os_str().is_empty() {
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
        if let Some(id) = super::revision_sqlite::document_id(&editor) {
            self.closed_ids.retain(|closed| closed != id);
        }
        self.last_scratch_number += 1;
        editor.scratch_number = self.last_scratch_number;
        self.panes[self.focus] = self.tabs.len();
        self.tabs.push(editor);
    }
    pub fn close_tab(&mut self, file: &Path, keep_open: bool) -> Result<()> {
        self.close_tab_at(self.panes[self.focus], file, keep_open)
    }
    pub fn close_tab_at(&mut self, index: usize, file: &Path, keep_open: bool) -> Result<()> {
        use super::revision_sqlite::{ClosedTab, document_id, save_session};

        self.tabs[index].cache()?;
        let (panes, focus, split) = (self.panes, self.focus, self.split);
        let closed = self.close(index);
        let previous_number = self.last_scratch_number;
        if self.tabs.is_empty() {
            self.last_scratch_number = 0;
        }
        let replaced_last = keep_open && self.tabs.is_empty();
        if replaced_last {
            self.add(None)?;
        }
        let sqlite = !cfg!(test) || super::revision_sqlite::is_database(file);
        let closed_tab = sqlite.then(|| ClosedTab::new(&closed));
        let archived = match &closed_tab {
            Some(ClosedTab::Archive(editor)) => document_id(editor),
            _ => None,
        };
        if let Some(id) = archived {
            self.closed_ids.push(id.to_owned());
        }
        let result = if sqlite {
            save_session(self, file, closed_tab)
        } else {
            self.persist(file)
        };
        if let Err(err) = result {
            if archived.is_some() {
                self.closed_ids.pop();
            }
            self.last_scratch_number = previous_number;
            if replaced_last {
                self.tabs.clear();
            }
            self.tabs.insert(index, closed);
            (self.panes, self.focus, self.split) = (panes, focus, split);
            return Err(err);
        }
        if sqlite {
            return Ok(());
        }
        self.closed_tabs.push(closed);
        Ok(())
    }
    fn close(&mut self, index: usize) -> Editor {
        let closed = self.tabs.remove(index);
        for p in &mut self.panes {
            if *p >= index {
                *p = p.saturating_sub(1);
            }
        }
        if self.tabs.len() < 2 {
            self.focus = 0;
            self.split = false;
        }
        closed
    }
}

#[test]
fn startup_weather_hides_coordinates_but_keeps_named_places() {
    assert_eq!(weather_line("37.751000,-97.822000: ☁️  +7°C\n"), Some("☁️  +7°C"));
    assert_eq!(weather_line("Tokyo, Japan: ☀️  +13°C\n"), Some("Tokyo, Japan: ☀️  +13°C"));
    assert_eq!(weather_line("Tokyo: \x1b[31m+13°C"), None);
}

#[cfg(feature = "ime")]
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
    let unsaved = s.active().buffer.text.clone();
    assert!(unsaved.contains("UNSAVED"));
    assert!(s.register_word(&path, "はるさわ", "晴沢").is_err());
    assert_eq!(fs::read_to_string(&path)?, original);
    assert_eq!(s.active().buffer.text, unsaved);
    s.active().reload_from_disk();
    s.register_word(&path, "はるさわ", "晴沢")?;
    let expected = format!("{original}\nはるさわ\t晴沢\n");
    assert_eq!(fs::read_to_string(&path)?, expected);
    assert_eq!(s.active().buffer.text.as_str(), expected);
    Ok(())
}

#[test]
fn startup_screen_appears_in_each_empty_scratch() -> Result<()> {
    let mut s = Session::default();
    s.add(None)?;
    let first = s.active();
    assert_eq!(first.startup_clock_row(80, 25), Some(12));
    assert_eq!(first.startup_clock_row(80, 3), Some(1));
    assert_eq!(first.startup_clock_row(80, 2), None);
    first.key(K::Char('i'));
    assert!(first.startup_clock_row(80, 25).is_some());
    first.key(K::Char('x'));
    first.key(K::Esc);
    assert!(first.startup_clock_row(80, 25).is_none());
    s.add(None)?;
    let numbered = s.active();
    assert_eq!(numbered.title(), "[scratch 2]");
    assert_eq!(numbered.startup_clock_row(80, 25), Some(12));
    numbered.key(K::Char('i'));
    numbered.key(K::Char('x'));
    assert_eq!(numbered.startup_clock_row(80, 25), None);
    Ok(())
}

#[test]
fn closing_last_draft_persists_a_fresh_buffer() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("session");
    let mut s = Session::default();
    s.add(None)?;
    s.add(None)?;
    s.panes[0] = 0;
    s.close_tab(&file, true)?;
    assert_eq!(s.active().title(), "[scratch 2]");
    s.active().key(K::Char('i'));
    s.active().key(K::Char('猫'));
    s.persist(&file)?;
    s.close_tab(&file, true)?;
    let mut restored = Session::restore(&file)?;
    assert_eq!(restored.tabs.len(), 1);
    assert_eq!(restored.active().title(), "[scratch]");
    assert!(restored.active().buffer.text.is_empty());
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
        session.close_tab(&path, false)?;
    }
    for label in labels.into_iter().rev() {
        assert!(session.reopen_closed_tab()?);
        assert_eq!(session.active().buffer.text.as_str(), label.to_string());
    }
    assert!(!session.reopen_closed_tab()?);
    assert!(!Session::restore(&path)?.reopen_closed_tab()?);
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
    s.close_tab_at(1, &file, true)?;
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
    s.split = true;
    s.panes = [0, 1];
    s.focus = 1;
    let e = s.active();
    e.ghosttext_connected = true;
    e.ghosttext_source = Some(GhostTextSource {
        host: Some("browser.example".into()),
        page_url: Some("https://browser.example/path?mode=edit#draft".into()),
        field_id: None,
    });
    e.accept_disk_text("previous browser text".into());
    let text = "日本語\n👩‍💻 latest browser text\n";
    e.accept_disk_text(text.into());
    e.msg = "GhostText updated from browser".into();

    for staged in [true, false] {
        if staged {
            s.stage_checkpoint(file.clone())()?.persist(&file)?;
        } else {
            s.persist(&file)?;
        }
        let mut restored = Session::restore(&file)?;
        assert_eq!((restored.panes, restored.focus, restored.split), ([0, 1], 1, true));
        assert_eq!(restored.tabs[0].buffer.text.as_str(), "ordinary draft");
        let e = restored.active();
        assert_eq!(e.buffer.text.as_str(), text);
        assert_eq!(e.title(), "[scratch 2]");
        assert!(e.ghosttext_source.is_none());
        assert!(e.buffer.dirty && e.path.as_os_str().is_empty() && e.msg.is_empty());
        e.key(K::Char('u'));
        assert_eq!(e.buffer.text.as_str(), text);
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
        assert_eq!(s.active().buffer.text.as_str(), "literal");
    }
    Ok(())
}

#[test]
fn project_search_updates_for_literal_queries_and_visits_live_text() -> Result<()> {
    use std::{
        thread::sleep,
        time::{Duration, Instant},
    };

    let dir = tempdir()?;
    let path = |name| dir.path().join(name);
    write(path(".gitignore"), "ignored.md\n")?;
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
    assert!(s.workspace_picker_key(K::Char('/')));
    s.active().clipboard_paste("other".into());
    assert!(s.project_search_running());
    s.active().prompt_replace(0..5, "[猫]");
    let deadline = Instant::now() + Duration::from_secs(5);
    while s.project_search_running() && Instant::now() < deadline {
        s.poll_project_search();
        sleep(Duration::from_millis(10));
    }
    assert!(!s.project_search_running());
    let results = s.active().picker.as_mut().unwrap().lines(8);
    assert_eq!(results, [("notes.md:2:3  ·  e\u{301}犬[猫]", true)]);
    assert!(s.workspace_picker_key(K::Enter));
    assert_eq!(s.tabs.len(), 2);
    let active = s.active();
    assert!(active.path.ends_with("notes.md"));
    assert!(active.buffer.text[active.buffer.head..].starts_with("[猫]"));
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
    assert!(s.workspace_picker_key(K::Char('o')));
    assert_eq!(s.tabs.len(), 2);
    assert_eq!(s.active().path, notes.canonicalize()?);
    assert_eq!(s.active().buffer.head, title.find("##").unwrap());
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
    assert!(s.workspace_picker_key(K::Enter));
    assert_eq!(s.active().buffer.text.as_str(), "猫");
    assert_eq!(s.tabs.len(), 2);
}

#[test]
fn command_completion_ranks_prefix_then_substring_then_fuzzy() {
    use named::GuiCommand;

    let mut e = Editor::default();
    for c in ":review".chars() {
        e.key(K::Char(c));
    }
    assert!(e.completion_key(K::Tab, GuiCommand::NAMES));
    assert_eq!(e.cmd, "review");
    assert!(e.completion_key(K::Down, GuiCommand::NAMES));
    assert_eq!(e.cmd, "open-preview");
    assert!(e.completion_key(K::Down, GuiCommand::NAMES));
    assert_eq!(e.cmd, "toggle-review");

    e.key(K::Esc);
    for c in ":finding".chars() {
        e.key(K::Char(c));
    }
    assert!(e.completion_key(K::Tab, GuiCommand::NAMES));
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
fn fuzzy_path_completion_keeps_matches_alongside_a_prefix() -> Result<()> {
    let dir = tempdir()?;
    for name in ["tsm.md", "test.md", "steam.md"] {
        write(dir.path().join(name), "")?;
    }
    for command in ["open", "w"] {
        let mut e = Editor {
            input: Mode::Command.into(),
            cmd: format!("{command} {}/tsm", dir.path().display()),
            ..Default::default()
        };
        e.key(K::Tab);
        assert_eq!(e.candidates(8).collect::<Vec<_>>(), [("tsm.md", true), ("test.md", false)]);
        e.key(K::Down);
        assert!(e.cmd.ends_with("/test.md"));
        e.key(K::Up);
        assert!(e.cmd.ends_with("/tsm.md"));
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
        let prefix = format!("{command} {}/", dir.path().display());
        let mut e = Editor {
            input: Mode::Command.into(),
            cmd: prefix.clone(),
            ..Default::default()
        };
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
    assert_eq!(e.buffer.text.as_str(), formatted);
    assert_eq!(fs::read_to_string(&path)?, original);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), original);
    for command in [":fmt", ":format"] {
        for c in command.chars() {
            e.key(K::Char(c));
        }
        e.key(K::Enter);
        assert_eq!(e.buffer.text.as_str(), formatted);
        assert!(e.buffer.dirty);
    }
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), original);
    assert!(!e.buffer.dirty);
    e.key(K::Char('U'));
    assert_eq!(e.buffer.text.as_str(), formatted);
    assert_eq!(fs::read_to_string(path)?, original);
    Ok(())
}

#[test]
fn json_save_preserves_source_and_explicit_format_is_undoable() -> Result<()> {
    let dir = tempdir()?;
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
    ] {
        let path = dir.path().join(name);
        let mut e = Editor::default();
        e.clipboard_paste(original.into());
        e.save_file(path.to_str().unwrap())?;
        assert_eq!(fs::read_to_string(&path)?, original);
        for c in ":fmt".chars() {
            e.key(K::Char(c));
        }
        e.key(K::Enter);
        assert_eq!(e.buffer.text.as_str(), formatted);
        assert_eq!(fs::read_to_string(&path)?, original);
        e.key(K::Char('u'));
        assert_eq!(e.buffer.text.as_str(), original);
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
    assert_eq!(e.buffer.text.as_str(), compact);
    command(&mut e, ":collapse-tables");
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), original);
    command(&mut e, ":format-with-tables");
    assert!(e.buffer.text.contains("日本語 Rust"));
    assert!(e.buffer.text.contains("> | A"));
    assert_eq!(fs::read_to_string(path)?, original);
    Ok(())
}

#[test]
fn autoformat_ignores_extension_and_keeps_conflicting_draft() -> Result<()> {
    let dir = tempdir()?;
    let source = dir.path().join("draft.txt");
    let original = "日本語Rust入門\n";
    write(&source, original)?;
    let mut e = open_file(&source)?;
    e.save_file("")?;
    assert_eq!(fs::read_to_string(&source)?, "日本語 Rust 入門\n");
    assert_eq!(e.buffer.text.as_str(), "日本語 Rust 入門\n");
    assert!(!e.buffer.dirty);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), original);
    assert!(e.buffer.dirty);
    write(&source, "external")?;
    e.cmd = "w".into();
    assert!(e.save_file("").is_err());
    assert_eq!(e.buffer.text.as_str(), original);
    assert_eq!(fs::read_to_string(source)?, "external");
    Ok(())
}

#[test]
fn focus_loss_formats_the_named_file_not_the_pending_save_as_path() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("note.md");
    write(&path, "日本語\n")?;
    let mut e = open_file(&path)?;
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
    assert_eq!(&e.buffer.text[e.buffer.head..], "Rust");
    assert!(!e.sync_with_disk(false)?);
    remove_file(&path)?;
    assert!(e.sync_with_disk(false).is_err());
    assert_eq!(e.buffer.text.as_str(), "前\n日本語\nRust");
    e.key(K::Char('u'));
    write(&path, "external")?;
    assert!(e.buffer.dirty);
    assert!(e.sync_with_disk(false)?);
    assert!(e.disk_conflict);
    assert!(!e.sync_with_disk(true)?);
    assert_eq!(e.buffer.text.as_str(), "日本語\nRust");
    assert!(e.save_file("").is_err());
    assert_eq!(fs::read_to_string(&path)?, "external");
    for key in [' ', 'l', 'n'] {
        assert!(e.space_key(K::Char(key), |_| unreachable!()));
    }
    assert_eq!(e.buffer.text.as_str(), "日本語\nRust");
    for key in [' ', 'l'] {
        e.space_key(K::Char(key), |_| unreachable!());
    }
    write(&path, "newest")?;
    e.space_key(K::Char('y'), |_| unreachable!());
    assert_eq!(e.buffer.text.as_str(), "newest");
    assert!(!e.buffer.dirty && !e.disk_conflict);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), "日本語\nRust");
    assert!(e.buffer.dirty);
    Ok(())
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
        assert_eq!((e.buffer.text.as_str(), e.buffer.head), (expected, head));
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
    let reader = e.buffer.text.clone();
    for c in "いう".chars() {
        e.key(K::Char(c));
    }
    assert_eq!(reader.as_str(), "あ猫\r\n犬");
    e.key(K::Esc);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), "猫\r\n犬");
    assert!(!e.buffer.dirty);
    e.key(K::Char('U'));
    assert_eq!(e.buffer.text.as_str(), "あいう猫\r\n犬");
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
    s.panes = [0, 1];
    s.split = true;
    s.focus = 1;
    let stage = s.stage_checkpoint(session.clone());
    s.close(1); // A worker must serialize the captured state, not this later change.
    stage()?.persist(&session)?;
    write(&source, "external")?;
    let mut s = Session::restore(&session)?;
    assert_eq!((s.tabs.len(), s.panes, s.focus, s.split), (2, [0, 1], 1, true));
    s.active().key(K::Char('U'));
    let draft = s.active();
    assert_eq!((draft.buffer.text.as_str(), draft.buffer.head), ("日本語", 6));
    s.active().key(K::Char('u'));
    s.active().key(K::Char('i'));
    s.active().key(K::Char('別'));
    s.active().key(K::Esc);
    s.active().key(K::Char('U'));
    assert_eq!(s.active().buffer.text.as_str(), "別");
    s.focus = 0;
    assert!(s.active().path.as_os_str().is_empty());
    assert_eq!(s.active().buffer.text.as_str(), "az");
    s.active().key(K::Char('u'));
    assert_eq!(s.active().buffer.text.as_str(), "aが👩‍💻z");
    assert_eq!(fs::read_to_string(source)?, "external");
    Ok(())
}
