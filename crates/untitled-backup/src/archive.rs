use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs::{File, read_dir},
    io::{Cursor, Error, ErrorKind, Read, Result, Write},
    path::Path,
};

use jiff::Timestamp;
use rusqlite::{
    Connection, MAIN_DB, OpenFlags,
    backup::{Backup, StepResult},
};
use serde::{Deserialize, Serialize};
use serde_json::{from_slice, to_vec_pretty};
use sha2::{Digest, Sha256};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use super::command::{FILEKEY, LIMIT, Roots};

#[cfg(test)]
mod tests;

const TARGETS: [&str; 6] = [
    "state/session.sqlite",
    "state/chat.sqlite",
    "state/ime.sqlite",
    "state/rune-font.json",
    "data/ime-dictionary.tsv",
    "config/ed/",
];
const EXCLUSIONS: &[&str] = &[
    "SQLite sidecars and pre-migration backups",
    "suggestions.sqlite",
    "credentials",
    "logs and caches",
    "external documents",
    "all other unlisted files",
];
const MAX_ENTRIES: usize = 10_000;
const MAX_MANIFEST: usize = 8 << 20;

pub(crate) struct Contents {
    pub files: BTreeMap<String, Vec<u8>>,
    pub app: String,
    pub filekey: String,
    pub created: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    archive_version: u32,
    app: String,
    filekey: String,
    created: String,
    files: Vec<Entry>,
    absent: Vec<String>,
    exclusions: Vec<String>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    size: usize,
    sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_version: Option<i64>,
}

fn invalid(message: &str) -> Error {
    Error::new(ErrorKind::InvalidData, message.to_owned())
}

fn bounded(size: usize, limit: usize) -> Result<()> {
    if size > limit {
        return Err(invalid("Backup limit exceeded"));
    }
    Ok(())
}

fn read(reader: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    bounded(bytes.len(), limit)?;
    Ok(bytes)
}

fn exists(path: &Path, directory: bool) -> Result<bool> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
        Ok(m) if if directory { m.is_dir() } else { m.is_file() } => Ok(true),
        Ok(_) => Err(invalid(&format!("Unexpected file type: {}", path.display()))),
    }
}

fn safe(path: &str) -> bool {
    path.len() <= 4096
        && path.split('/').count() <= 64
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && !part.contains(['\\', ':'])
                && !part.chars().any(char::is_control)
        })
}

pub(super) fn allowed(path: &str) -> bool {
    if TARGETS.contains(&path) {
        return true;
    }
    safe(path)
        && matches!(
            path.split('/').collect::<Vec<_>>().as_slice(),
            ["config", "ed", "ED.md" | "PREFERENCES.md"]
                | ["config", "ed", "skills", _, "SKILL.md"]
                | ["config", "ed", "skills", _, "references" | "assets", _, ..]
        )
}

// Only descend into the two resource trees of each skill. Never walk a symlink.
fn config_paths(root: &Path) -> Result<BTreeSet<String>> {
    let mut paths = BTreeSet::new();
    if !exists(root, true)? || !exists(&root.join("ed"), true)? {
        return Ok(paths);
    }
    paths.insert("config/ed/".into());
    let mut pending = vec![String::from("ed")];
    let mut visited = 0;
    while let Some(dir) = pending.pop() {
        for child in read_dir(root.join(&dir))? {
            visited += 1;
            bounded(visited, MAX_ENTRIES)?;
            let child = child?;
            let name = child
                .file_name()
                .into_string()
                .map_err(|_| invalid("Non-UTF8 config path"))?;
            let rel = format!("{dir}/{name}");
            let path = format!("config/{rel}");
            let kind = child.file_type()?;
            if kind.is_symlink() || !safe(&path) {
                return Err(invalid(&path));
            }
            if kind.is_dir()
                && (rel == "ed/skills"
                    || dir == "ed/skills"
                    || matches!(
                        rel.split('/').collect::<Vec<_>>().as_slice(),
                        ["ed", "skills", _, "assets" | "references", ..]
                    ))
            {
                pending.push(rel);
            } else if allowed(&path) {
                if !kind.is_file() {
                    return Err(invalid(&path));
                }
                paths.insert(path);
            }
        }
    }
    Ok(paths)
}

fn snapshot(path: &Path, limit: usize, session: bool) -> Result<Connection> {
    // READ_ONLY alone can still create sidecars. Under the editor lock, use
    // immutable only for a clean database: it would ignore a live WAL.
    let wal = exists(&path.with_extension("sqlite-wal"), false)?;
    exists(&path.with_extension("sqlite-shm"), false)?;
    let journal = exists(&path.with_extension("sqlite-journal"), false)?;
    let mode = if wal || journal { "readonly_shm=1" } else { "immutable=1" };
    let name = path
        .to_str()
        .ok_or_else(|| invalid("Non-UTF8 database path"))?
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NOFOLLOW
        | OpenFlags::SQLITE_OPEN_URI;
    let source =
        Connection::open_with_flags(format!("file:{name}?{mode}"), flags).map_err(Error::other)?;
    source
        .execute_batch("PRAGMA trusted_schema=OFF; BEGIN")
        .map_err(Error::other)?;
    let pages: i64 = source
        .query_row("PRAGMA page_count", [], |r| r.get(0))
        .map_err(Error::other)?;
    let page_size: i64 = source
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .map_err(Error::other)?;
    let size = pages * page_size;
    if size <= 0 || size > limit as i64 {
        return Err(invalid("Invalid database size"));
    }
    let mut copy = Connection::open_in_memory().map_err(Error::other)?;
    let result = Backup::new(&source, &mut copy)
        .and_then(|b| b.step(-1))
        .map_err(Error::other)?;
    if !matches!(result, StepResult::Done) {
        return Err(Error::other("Database busy"));
    }
    if session && copy.table_exists(None, "device_identity").map_err(Error::other)? {
        // Never run triggers on the copy. Rebuild it to discard free pages left by key rotation.
        check_schema(&copy)?;
        copy.execute_batch("PRAGMA trusted_schema=OFF; DELETE FROM device_identity; VACUUM")
            .map_err(Error::other)?;
    }
    Ok(copy)
}

fn check_schema(db: &Connection) -> Result<()> {
    let unsafe_schema: bool = db
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema
         WHERE type IN ('trigger','view') OR (type='table' AND rootpage=0))",
            [],
            |r| r.get(0),
        )
        .map_err(Error::other)?;
    if unsafe_schema {
        return Err(invalid("Unsupported SQLite schema"));
    }
    Ok(())
}

// Mirror the layouts accepted by untitled-store, including unversioned
// predecessors. Never run the store's migrations while inspecting a backup.
fn database(path: &str, bytes: &[u8]) -> Result<i64> {
    if bytes.get(18..20) != Some(&[1, 1]) {
        return Err(invalid(path));
    }
    let mut db = Connection::open_in_memory().map_err(Error::other)?;
    db.deserialize_read_exact(MAIN_DB, bytes, bytes.len(), true)
        .map_err(Error::other)?;
    validate_database(path, &db)
}

fn validate_database(path: &str, db: &Connection) -> Result<i64> {
    let (max, checks): (i64, &[(i64, &str)]) = match path {
        "state/session.sqlite" => (
            5,
            &[
                (0, "id, state, created_at, updated_at FROM workspaces"),
                (
                    0,
                    "id, current, active_tip, undo_len, disk, disk_undo_len, last, closed, state, created_at, updated_at FROM documents",
                ),
                (0, "document, id, parent, delta, created_at, updated_at FROM nodes"),
                (0, "path, document, created_at, updated_at FROM file_bindings"),
                (3, "document, revision, path, saved_at, hash_kind, blob_id FROM saved_blobs"),
                (4, "uuid FROM nodes"),
                (5, "id, state FROM device_identity"),
            ],
        ),
        "state/ime.sqlite" => (
            1,
            &[
                (0, "id, reading, spelling FROM candidates"),
                (0, "id, prefix, suffix, split FROM boundaries"),
                (0, "id, reading, spelling, confirmations, last_confirmed FROM phrases"),
            ],
        ),
        "state/chat.sqlite" => (
            11,
            &[
                (0, "id, document, draft, updated FROM threads"),
                (0, "thread_id, position, role, body FROM messages"),
                (2, "created_at FROM messages"),
                (3, "title, title_source, replied FROM threads"),
                (4, "parent_thread_id, parent_message_count FROM threads"),
                (5, "thread_id, position, item, edits, accepted, sequence FROM review_items"),
                (5, "parent_decisions FROM threads"),
                (6, "thread_id, position, metadata FROM skill_uses"),
                (7, "thread_id, position, name FROM message_targets"),
                (8, "btw_parent, btw_snapshot FROM threads"),
                (9, "sequence, thread_id, position, item, attempt, agent_id, record FROM research"),
                (9, "parent_research FROM threads"),
                (10, "path FROM review_items"),
                (11, "turn, peer, thread_id, position, metadata FROM manuscript_turns"),
            ],
        ),
        _ => return Err(invalid(path)),
    };
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON")
        .map_err(Error::other)?;
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(Error::other)?;
    if !(0..=max).contains(&version) {
        return Err(invalid(&format!("Unsupported {path} version {version}")));
    }
    check_schema(db)?;
    if path == "state/session.sqlite"
        && db.table_exists(None, "device_identity").map_err(Error::other)?
        && db
            .query_row("SELECT EXISTS(SELECT 1 FROM device_identity)", [], |r| r.get::<_, bool>(0))
            .map_err(Error::other)?
    {
        return Err(invalid("Backup contains a device identity"));
    }
    for &(since, columns) in checks {
        if since <= version {
            db.prepare(&format!("SELECT {columns} LIMIT 0"))
                .map_err(Error::other)?;
        }
    }
    let check: String = db
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(Error::other)?;
    if check != "ok" {
        return Err(invalid(&format!("Corrupt database: {path}")));
    }
    Ok(version)
}

impl Entry {
    fn new(path: &str, bytes: &[u8]) -> Result<Self> {
        let user_version = if path.starts_with("state/") && path.ends_with(".sqlite") {
            Some(database(path, bytes)?)
        } else {
            None
        };
        Ok(Self::from_hash(path, bytes.len(), Sha256::new().chain_update(bytes), user_version))
    }

    fn from_hash(path: &str, size: usize, hash: Sha256, user_version: Option<i64>) -> Self {
        let mut sha256 = String::with_capacity(64);
        for byte in hash.finalize() {
            write!(sha256, "{byte:02x}").unwrap();
        }
        Self { path: path.into(), size, sha256, user_version }
    }

    fn write_database(
        name: &str,
        mut db: Connection,
        limit: usize,
        zip: &mut impl Write,
    ) -> Result<Self> {
        let version = validate_database(name, &db)?;
        let bytes = db.serialize(MAIN_DB).map_err(Error::other)?;
        bounded(bytes.len(), limit)?;
        // sqlite3_deserialize needs rollback mode even for a snapshot of a WAL database.
        // Patch only those two bytes in the output, keeping SQLite's buffer borrowed.
        let mut hash = Sha256::new();
        for part in [&bytes[..18], &[1, 1], &bytes[20..]] {
            zip.write_all(part)?;
            hash.update(part);
        }
        Ok(Self::from_hash(name, bytes.len(), hash, Some(version)))
    }
}

fn absent(files: &[Entry]) -> Vec<String> {
    TARGETS
        .iter()
        .filter(|&&name| !files.iter().any(|entry| entry.path == name))
        .map(|&name| name.into())
        .collect()
}

pub(crate) fn create(roots: &Roots) -> Result<Vec<u8>> {
    if exists(&roots.state.join("session.move.json"), false)? {
        return Err(Error::other(
            "Open untitled to recover the interrupted file move before backing up",
        ));
    }
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    let mut files = Vec::new();
    let mut remaining = LIMIT;
    exists(&roots.state, true)?;
    exists(&roots.data, true)?;
    let config = config_paths(&roots.config)?;
    for name in config.iter().map(String::as_str).chain(TARGETS[..5].iter().copied()) {
        let (prefix, rel) = name.split_once('/').unwrap();
        let root = match prefix {
            "state" => &roots.state,
            "data" => &roots.data,
            _ => &roots.config,
        };
        let mut path = root.join(rel);
        let entry = if name == "config/ed/" {
            zip.add_directory(name, options)?;
            Entry::new(name, &[])?
        } else {
            if !exists(&path, false)? {
                if prefix == "config" {
                    return Err(Error::other("Config changed during backup"));
                }
                if name != "state/session.sqlite" {
                    continue;
                }
                for extension in ["sqlite-wal", "sqlite-shm", "sqlite-journal"] {
                    if exists(&path.with_extension(extension), false)? {
                        return Err(invalid("SQLite sidecar without session database"));
                    }
                }
                path = root.join("session-v3.sqlite");
                if !exists(&path, false)? {
                    continue;
                }
            }
            zip.start_file(name, options)?;
            if prefix == "state" && rel.ends_with(".sqlite") {
                let db = snapshot(&path, remaining, name == "state/session.sqlite")?;
                Entry::write_database(name, db, remaining, &mut zip)?
            } else {
                let bytes = read(File::open(path)?, remaining)?;
                zip.write_all(&bytes)?;
                Entry::new(name, &bytes)?
            }
        };
        remaining -= entry.size;
        files.push(entry);
    }
    if files.is_empty() {
        return Err(Error::other("No untitled data to back up"));
    }
    bounded(files.len() + 1, MAX_ENTRIES)?;
    if config_paths(&roots.config)? != config {
        return Err(Error::other("Config changed during backup"));
    }
    for entry in &files {
        let path = match entry.path.split_once('/') {
            Some(("config", rel)) if !rel.ends_with('/') => roots.config.join(rel),
            Some(("data", rel)) => roots.data.join(rel),
            Some(("state", "rune-font.json")) => roots.state.join("rune-font.json"),
            _ => continue,
        };
        let bytes = read(File::open(path)?, entry.size)?;
        if Entry::new(&entry.path, &bytes)? != *entry {
            return Err(Error::other("Config changed during backup"));
        }
    }
    let manifest = Manifest {
        archive_version: 1,
        app: env!("CARGO_PKG_VERSION").into(),
        filekey: FILEKEY.into(),
        created: Timestamp::now().to_string(),
        absent: absent(&files),
        files,
        exclusions: EXCLUSIONS.iter().map(|&s| s.into()).collect(),
    };
    let bytes = to_vec_pretty(&manifest)?;
    bounded(bytes.len(), remaining.min(MAX_MANIFEST))?;
    zip.start_file("manifest.json", options)?;
    zip.write_all(&bytes)?;
    let bytes = zip.finish()?.into_inner();
    bounded(bytes.len(), LIMIT)?;
    Ok(bytes)
}

pub(crate) fn inspect(bytes: &[u8]) -> Result<Contents> {
    bounded(bytes.len(), LIMIT)?;
    // Version 1 emits a single-disk ZIP without comments or ZIP64. Compare
    // the on-disk count because ZipArchive indexes by name and folds duplicates.
    let end = &bytes[bytes.len().saturating_sub(22)..];
    if end.len() != 22
        || &end[..8] != b"PK\x05\x06\0\0\0\0"
        || end[8..10] != end[10..12]
        || end[20..] != [0, 0]
    {
        return Err(invalid("Invalid ZIP footer"));
    }
    let count = u16::from_le_bytes([end[10], end[11]]) as usize;
    bounded(count, MAX_ENTRIES)?;
    let mut zip = ZipArchive::new(Cursor::new(bytes))?;
    if zip.len() != count || zip.offset() != 0 {
        return Err(invalid("Duplicate or invalid ZIP entries"));
    }
    let mut files = BTreeMap::new();
    let mut manifest = None;
    let mut remaining = LIMIT;
    let mut next = 0;
    for i in 0..count {
        let entry = zip.by_index(i)?;
        let name = entry.name()?.into_owned();
        let directory = name == "config/ed/";
        let kind = if directory { 0o040000 } else { 0o100000 };
        let header = next as usize + 30;
        if entry.header_start() != next
            || entry.name_raw() != name.as_bytes()
            || bytes.get(header - 4..header - 2) != Some(&(name.len() as u16).to_le_bytes())
            || bytes.get(header..header + name.len()) != Some(name.as_bytes())
            || entry.unix_mode().is_some_and(|mode| mode & 0o170000 != kind)
            || entry.is_dir() != directory
            || entry.is_symlink()
            || (name != "manifest.json" && !allowed(&name))
        {
            return Err(invalid("Unexpected ZIP entry"));
        }
        next = entry
            .data_start()
            .and_then(|start| start.checked_add(entry.compressed_size()))
            .filter(|&n| n <= bytes.len() as u64)
            .ok_or_else(|| invalid("Invalid ZIP range"))?;
        let size = usize::try_from(entry.size()).map_err(Error::other)?;
        bounded(size, remaining)?;
        if directory {
            bounded(size, 0)?;
        }
        if name == "manifest.json" {
            bounded(size, MAX_MANIFEST)?;
        }
        let data = read(entry, size)?;
        if data.len() != size {
            return Err(invalid("Invalid ZIP size"));
        }
        remaining -= size;
        if name == "manifest.json" {
            manifest = Some(from_slice::<Manifest>(&data)?);
        } else {
            files.insert(name, data);
        }
    }
    let manifest = manifest.ok_or_else(|| invalid("Missing manifest"))?;
    if next != zip.central_directory_start()
        || files.is_empty()
        || manifest.archive_version != 1
        || manifest.created.parse::<Timestamp>().is_err()
        || !manifest.created.ends_with('Z')
        || manifest.app.is_empty()
        || manifest.filekey.is_empty()
        || manifest.files.len() != files.len()
        || manifest.absent != absent(&manifest.files)
        || manifest.exclusions != EXCLUSIONS
        || (files.keys().any(|p| p.starts_with("config/")) && !files.contains_key("config/ed/"))
    {
        return Err(invalid("Invalid backup manifest"));
    }
    let mut seen = BTreeSet::new();
    for entry in &manifest.files {
        let data = files.get(&entry.path).ok_or_else(|| invalid("Missing backup file"))?;
        if !seen.insert(&entry.path)
            || Entry::new(&entry.path, data)? != *entry
            || entry
                .path
                .match_indices('/')
                .any(|(i, _)| files.contains_key(&entry.path[..i]))
        {
            return Err(invalid("Backup file does not match manifest"));
        }
    }
    Ok(Contents {
        files,
        app: manifest.app,
        filekey: manifest.filekey,
        created: manifest.created,
    })
}
