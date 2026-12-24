#[cfg(all(any(target_os = "linux", target_os = "macos", windows), test, unix))]
use std::os::unix::fs::symlink;
use std::{
    io::{Cursor, Read},
    time::UNIX_EPOCH,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use blake3::{Hash, hash};
#[cfg(windows)]
use fs::OpenOptions;
#[cfg(any(all(any(target_os = "linux", target_os = "macos", windows), test), windows))]
use fs::create_dir;
#[cfg(all(any(target_os = "linux", target_os = "macos", windows), test, windows))]
use fs::hard_link;
#[cfg(all(any(target_os = "linux", target_os = "macos", windows), test))]
use fs::write;
use image::{ImageFormat, ImageReader, Limits};
use jiff::{ZonedDateTime, civil::DateTime};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use rustix::io;
use untitled_vcs::markers;
use untitled_workspace::{PasteImage, Request, Text};

use super::*;
use crate::editor::Builtin;
#[cfg(all(any(target_os = "linux", target_os = "macos", windows), test))]
use crate::test_support::temp_project;

// Leave room for base64 and protocol envelopes in the 16 MiB frame.
pub(in crate::editor) const IMAGE_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Serialize)]
#[serde(untagged)]
pub(in crate::editor) enum FileResult {
    Created(ReadResult),
    Moved { base: String },
}

fn previous_png(root: &Path, name: &str, previous: &str) -> Result<Vec<u8>> {
    let invalid = || Error::other("Expected a visible timestamp PNG");
    let base = previous.strip_suffix(".png").ok_or_else(invalid)?;
    let (stamp, collision) = base.split_at_checked(19).ok_or_else(invalid)?;
    if DateTime::strptime("%Y-%m-%d_%H-%M-%S", stamp).is_err()
        || !base.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'-' | b'_'))
        || !(collision.is_empty()
            || collision
                .strip_prefix('-')
                .is_some_and(|n| n.parse::<u32>().is_ok_and(|i| i >= 2 && i.to_string() == n)))
    {
        return Err(invalid());
    }
    let dir = name.rsplit_once('/').map_or("", |(parent, _)| parent);
    let candidate = format!("{dir}/images/{previous}");
    let path =
        visible_file(root, candidate.trim_start_matches('/'), IMAGE_LIMIT).ok_or_else(invalid)?;
    let mut bytes = Vec::new();
    fs::File::open(&path)?
        .take(IMAGE_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > IMAGE_LIMIT || !regular_file(&path, IMAGE_LIMIT) {
        return Err(invalid());
    }
    Ok(bytes)
}

pub(super) fn listing_metadata<'a>(
    root: &Path,
    names: impl Iterator<Item = &'a String>,
) -> BTreeMap<String, ExplorerMetadata> {
    let (names, paths): (Vec<_>, Vec<_>) = names
        .filter(|name| valid_path(name))
        .map(|name| (name, root.join(name)))
        .unzip();
    let marks = markers(&paths, &[]);
    let mut metadata = BTreeMap::new();
    for (name, path) in names.into_iter().zip(paths) {
        let Ok(info) = path.symlink_metadata() else { continue };
        let status = marks.get(&path);
        metadata.insert(
            name.clone(),
            ExplorerMetadata {
                modified: info.modified().ok().filter(|t| *t >= UNIX_EPOCH),
                created: info.created().ok().filter(|t| *t >= UNIX_EPOCH),
                changed: status.is_some_and(|s| s.changed),
                staged: status.is_some_and(|s| s.staged),
            },
        );
    }
    metadata
}

impl Session {
    pub(in crate::editor) fn prepare_preview(
        &self,
        args: ReadRequest,
    ) -> Result<impl FnOnce() -> Result<Text> + Send + 'static + use<>> {
        let root = self.owner_root(&args.project)?;
        let name = args.path;
        Ok(move || {
            let path = saved_file(&root, &name)?;
            let mut bytes = Vec::new();
            fs::File::open(path)?.take(8192).read_to_end(&mut bytes)?;
            let text = String::from_utf8_lossy(&bytes);
            check_text(&text)?;
            Ok(Text { text: text.into_owned() })
        })
    }

    pub(in crate::editor) fn owner_file_operation(
        &mut self,
        peer: &str,
        request: &Request,
    ) -> Result<FileResult> {
        let (args, movement) = match request {
            Request::Create(args) => (args, None),
            Request::Move(args) => {
                (&args.operation, Some((args.destination.as_str(), args.base.as_str())))
            }
            _ => unreachable!(),
        };
        let project = &args.file.project.project;
        let root = self.document_root(project)?;
        let value =
            self.with_owner_project(&root, |s| s.change_file(&root, &args.file, movement))?;
        let path = movement.map_or(args.file.path.as_str(), |(destination, _)| destination);
        let base = match &value {
            FileResult::Created(read) => &read.base,
            FileResult::Moved { base } => base,
        };
        let recorded =
            self.record_receipt(peer, request.name(), project, path, Some(&args.receipt), base)?;
        if let Err(error) = self.persist(self.sqlite_history.as_deref().unwrap()) {
            self.discard_receipt(recorded);
            return Err(error);
        }
        Ok(value)
    }

    pub(super) fn change_file(
        &mut self,
        root: &Path,
        file: &untitled_workspace::File,
        movement: Option<(&str, &str)>,
    ) -> Result<FileResult> {
        let source = file.path.as_str();
        let destination = movement.map_or(source, |(destination, _)| destination);
        if !valid_path(destination) {
            return Err(Error::other("Expected a project-relative Markdown path"));
        }
        let Some((_, expected)) = movement else {
            self.file_command(Builtin::NewFile, destination)?;
            let read = ReadRequest {
                project: file.project.project.clone(),
                path: file.path.clone(),
                known: None,
                heads: None,
                text_only: None,
                preview: None,
            };
            let Some(Snapshot::Inline(result)) = self.prepare_read(root, read, None)?()? else {
                unreachable!("An unconditional local read is always inline");
            };
            return Ok(FileResult::Created(result));
        };
        self.add(Some(saved_file(root, source)?))?;
        let editor = self.active();
        if editor.buffer.dirty || editor.disk_conflict || expected != base(editor, source) {
            return Err(Error::other("Owner file changed; read again before moving"));
        }
        // The ordinary move checks disk against the baseline again, uses an
        // exclusive rename, and moves the journal without saving client edits.
        self.file_command(Builtin::MoveFile, destination)?;
        Ok(FileResult::Moved { base: base(self.active(), destination) })
    }

    pub(in crate::editor) fn prepare_image(
        &self,
        request: Request,
    ) -> Result<impl FnOnce() -> Result<String> + Send + 'static + use<>> {
        let (file, reuse, upload) = match request {
            Request::Image(file) => (file, None, None),
            Request::PasteImage(PasteImage { file, png, reuse, stem, digest }) => {
                (file, reuse, Some((png, stem, digest)))
            }
            _ => return Err(std::io::ErrorKind::InvalidInput.into()),
        };
        let root = self.owner_root(&file.project.project)?;
        let name = file.path;
        let upload = if let Some((encoded, stem, digest)) = upload {
            let label = if stem.is_some() || digest.is_some() {
                let stem = stem.ok_or_else(|| Error::other("Expected stem"))?;
                let suffix = reuse
                    .as_deref()
                    .ok_or_else(|| Error::other("Expected reuse"))?
                    .strip_suffix(".png")
                    .and_then(|base| stem.strip_prefix(base))
                    .and_then(|tail| tail.strip_prefix('-'))
                    .ok_or_else(|| Error::other("Invalid labeled image stem"))?;
                if !encoded.is_empty()
                    || stem.len() > 240
                    || suffix.is_empty()
                    || suffix.chars().count() > 64
                    || !suffix.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
                {
                    return Err(Error::other("Invalid labeled image stem"));
                }
                let digest = digest.ok_or_else(|| Error::other("Expected digest"))?;
                Some((stem, Hash::from_hex(digest).map_err(Error::other)?))
            } else {
                None
            };
            Some((encoded, label))
        } else {
            None
        };
        Ok(move || {
            if let Some((encoded, label)) = upload {
                let manuscript = saved_file(&root, &name)?;
                let png = if let Some((_, digest)) = &label {
                    let png = previous_png(&root, &name, reuse.as_deref().unwrap())?;
                    if hash(&png) != *digest {
                        return Err(Error::other("Original PNG changed"));
                    }
                    png
                } else {
                    STANDARD.decode(encoded).map_err(Error::other)?
                };
                if png.len() > IMAGE_LIMIT {
                    return Err(Error::other("Expected a PNG up to 8 MiB"));
                }
                let mut reader = ImageReader::with_format(Cursor::new(&png), ImageFormat::Png);
                let mut limits = Limits::default();
                limits.max_alloc = Some(128 * 1024 * 1024);
                reader.limits(limits);
                reader.decode().map_err(Error::other)?;
                if let Some((stem, _)) = label {
                    return store_png(&manuscript, &stem, &png);
                }
                // A late reply can leave a valid image without a link. Never delete
                // it: another draft may already refer to it.
                if let Some(previous) = reuse
                    && previous_png(&root, &name, &previous).is_ok_and(|contents| contents == png)
                {
                    return Ok(previous);
                }
                let stamp = ZonedDateTime::now().strftime("%Y-%m-%d_%H-%M-%S").to_string();
                return store_png(&manuscript, &stamp, &png);
            }
            let invalid = || Error::other("Expected a visible project image up to 8 MiB");
            let path = visible_file(&root, &name, IMAGE_LIMIT).ok_or_else(invalid)?;
            let mut bytes = Vec::new();
            fs::File::open(&path)?
                .take(IMAGE_LIMIT as u64 + 1)
                .read_to_end(&mut bytes)?;
            let ext = path.extension().and_then(|s| s.to_str()).ok_or_else(invalid)?;
            let valid = match ext.to_ascii_lowercase().as_str() {
                "png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "jpg" | "jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
                "gif" => bytes.starts_with(b"GIF89a") || bytes.starts_with(b"GIF87a"),
                "webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
                _ => false,
            };
            if !valid || bytes.len() > IMAGE_LIMIT || !regular_file(&path, IMAGE_LIMIT) {
                return Err(invalid());
            }
            Ok(STANDARD.encode(bytes))
        })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn store_png(manuscript: &Path, stamp: &str, png: &[u8]) -> Result<String> {
    use std::io::Write;

    use rustix::fs::{AtFlags, Mode, OFlags, mkdirat, open, openat, unlinkat};

    // Pin every directory, including images, without following substituted links.
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY;
    let mut dir = open("/", flags, Mode::empty())?;
    for part in manuscript.parent().unwrap().iter().skip(1) {
        dir = openat(dir, part, flags, Mode::empty())?;
    }
    match mkdirat(&dir, "images", Mode::RWXU) {
        Ok(()) | Err(io::Errno::EXIST) => (),
        Err(e) => return Err(e.into()),
    }
    let images = openat(dir, "images", flags, Mode::empty())?;
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::WRONLY;
    let mut name = format!("{stamp}.png");
    let mut next = 2;
    loop {
        match openat(&images, name.as_str(), flags, Mode::RUSR | Mode::WUSR) {
            Ok(fd) => {
                let mut file = fs::File::from(fd);
                if let Err(err) = file.write_all(png).and_then(|()| file.sync_all()) {
                    let _ = unlinkat(&images, name.as_str(), AtFlags::empty());
                    return Err(err);
                }
                return Ok(name);
            }
            Err(io::Errno::EXIST) => {
                name = format!("{stamp}-{next}.png");
                next += 1;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

#[cfg(windows)]
fn store_png(manuscript: &Path, stamp: &str, png: &[u8]) -> Result<String> {
    use std::{
        io::{ErrorKind, Write},
        os::windows::fs::{MetadataExt, OpenOptionsExt},
        path::{Component, Prefix},
    };

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const FILE_SHARE_READ: u32 = 1;

    let images = manuscript.parent().unwrap().join("images");
    if !matches!(images.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::VerbatimDisk(_)))
    {
        return Err(Error::other("Image paste requires a canonical local drive path"));
    }
    // Keep every ancestor open without write/delete sharing through creation.
    // Check the handle itself so a junction cannot redirect the next open.
    let mut pinned = Vec::new();
    for path in images.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if path == images
            && let Err(e) = create_dir(path)
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(e);
        }
        let dir = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = dir.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(Error::other("Expected a directory without reparse points"));
        }
        pinned.push(dir);
    }
    let mut name = format!("{stamp}.png");
    let mut next = 2;
    loop {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(images.join(&name))
        {
            Ok(mut file) => {
                file.write_all(png)?;
                file.sync_all()?;
                return Ok(name);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                name = format!("{stamp}-{next}.png");
                next += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn store_png(_: &Path, _: &str, _: &[u8]) -> Result<String> {
    Err(Error::other("Secure remote image creation unavailable on this platform"))
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn remote_image_collisions_never_overwrite_or_follow_links() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().canonicalize()?;
    let file = root.join("a.md");
    let images = root.join("images");
    create_dir(&images)?;
    write(&file, "unchanged")?;
    #[cfg(unix)]
    symlink(&file, images.join("stamp.png"))?;
    #[cfg(windows)]
    hard_link(&file, images.join("stamp.png"))?;
    assert_eq!(store_png(&file, "stamp", b"first")?, "stamp-2.png");
    assert_eq!(store_png(&file, "stamp", b"second")?, "stamp-3.png");
    assert_eq!(fs::read_to_string(file)?, "unchanged");
    assert_eq!(fs::read(images.join("stamp-2.png"))?, b"first");
    assert_eq!(fs::read(images.join("stamp-3.png"))?, b"second");
    Ok(())
}
