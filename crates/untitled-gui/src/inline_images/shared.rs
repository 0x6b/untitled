use std::{
    fmt::{Display, Formatter},
    fs::{File, create_dir_all},
    io::{self, Cursor, ErrorKind, Read},
    ops::Range,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use ThumbnailError::{Code, Http};
#[cfg(test)]
use image::RgbaImage;
use image::{DynamicImage, ImageReader, Limits, guess_format};
use jiff::ZonedDateTime;
use percent_encoding::percent_decode_str;
use reqwest::{Client, StatusCode, Url, redirect::Policy};
use tempfile::NamedTempFile;
use tokio::{
    runtime::{Builder, Runtime},
    sync::Semaphore,
};
use untitled_core::editor::{
    Editor, is_markdown,
    remote::ProjectImages,
    session::{Session, WorkspaceId},
};

use super::ReadyImage;

pub const HEIGHT: usize = 2;
const MAX_BYTES: usize = 16 * 1024 * 1024;

pub(super) fn decode_clipboard(bytes: &[u8]) -> io::Result<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(io::Error::other)
}

pub(super) fn paste_image(session: &mut Session, read: impl FnOnce() -> io::Result<DynamicImage>) {
    let remote = matches!(session.workspace_id(), WorkspaceId::Remote { .. });
    let editor = session.active();
    if !editor.mode().is_editing() || editor.japanese_active_clause().is_some() {
        return;
    }
    if remote {
        if let Err(err) = read().and_then(|image| session.paste_remote_image(image)) {
            session.active().msg = format!("Paste image: {err}");
        }
        return;
    }
    if !editor.path.is_absolute() || !is_markdown(&editor.path) {
        editor.msg = "Save as Markdown before pasting an image".into();
        return;
    }
    let stamp = ZonedDateTime::now().strftime("%Y-%m-%d_%H-%M-%S").to_string();
    if let Err(err) = read().and_then(|image| save_image(editor, &image, &stamp)) {
        editor.msg = format!("Paste image: {err}");
    }
}

fn save_image(editor: &mut Editor, image: &DynamicImage, stamp: &str) -> io::Result<()> {
    let dir = editor.path.with_file_name("images");
    create_dir_all(&dir)?;
    let mut file = NamedTempFile::new_in(&dir)?;
    image
        .write_to(file.as_file_mut(), image::ImageFormat::Png)
        .map_err(io::Error::other)?;
    editor.paste_image(file.into_temp_path(), stamp)
}

#[test]
fn same_second_pastes_keep_both_png_files_beside_the_document() -> io::Result<()> {
    let root = tempdir()?;
    let path = root.path().join("note.md");
    let stamp = "2026-12-13_14-32-05";
    for (width, suffix) in [(3, ""), (5, "-2")] {
        let image = DynamicImage::new_rgba8(width, 2);
        let mut editor = Editor::default();
        editor.path = path.clone();
        save_image(&mut editor, &image, stamp)?;
        editor.finish_image_label(true);
        let link = editor.buffer.text();
        assert_eq!(link, format!("![](./images/{stamp}{suffix}.png)"));
        let mut view = MarkdownPresentation::default();
        view.prepare(&editor, &editor.buffer.layout(80), false);
        let Some((_, ImageSource::Local(file))) = view.images.at_row(0, link.len()) else {
            panic!("expected an inline thumbnail");
        };
        assert_eq!(image::image_dimensions(file).unwrap(), (width, 2));
    }
    let first = root.path().join(format!("images/{stamp}.png"));
    assert_eq!(image::image_dimensions(first).unwrap(), (3, 2));
    Ok(())
}

#[test]
fn local_thumbnails_bound_both_file_and_decoded_size() -> io::Result<()> {
    let root = tempdir()?;
    let path = root.path().join("test.png");
    let load = || {
        IMAGE_RUNTIME
            .as_ref()
            .unwrap()
            .block_on(ImageSource::Local(path.clone()).load())
    };
    let cache = ImageCache::new(Arc::new(|| {}));
    let small = RgbaImage::from_pixel(3, 2, Rgba([255, 0, 0, 255]));
    small.save(&path).unwrap();
    let ready = load().unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(ready.inline.size(), (3, 2));
    let preview = ready.preview(&cache);
    assert_eq!(preview.wait().unwrap(), [3, 2]);
    assert_eq!(preview.to_rgba(), Some((3, 2, small.into_raw())));
    RgbaImage::new(360, 800).save(&path).unwrap();
    let ready = load().unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(ready.preview(&cache).wait().unwrap(), [360, 800]);
    let mut original = RgbaImage::new(1024, 128);
    original.put_pixel(777, 99, Rgba([13, 42, 200, 128]));
    original.save(&path).unwrap();
    let ready = load().unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(ready.inline.size(), (512, 64));
    assert_eq!(ready.preview(&cache).wait().unwrap(), [1024, 128]);
    let full = IMAGE_RUNTIME
        .as_ref()
        .unwrap()
        .block_on(ImageSource::Local(path.clone()).original());
    assert!(matches!(full, Ok(image) if image.to_rgba8() == original));
    DynamicImage::new_rgba8(4097, 1).save(&path).unwrap();
    assert!(matches!(load(), Err(Code("EFBIG"))));
    File::create(&path)?.set_len(MAX_BYTES as u64 + 1)?;
    assert!(matches!(load(), Err(Code("EFBIG"))));
    Ok(())
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub enum ImageSource {
    Local(PathBuf),
    Project(ProjectImages, String),
    Remote(Url),
}

#[derive(Default)]
pub struct ImageLinks {
    links: Vec<(usize, ImageSource)>,
}

impl ImageLinks {
    pub fn add(
        &mut self,
        text: &str,
        range: Range<usize>,
        dir: &Path,
        project: Option<&ProjectImages>,
        url: &str,
    ) {
        if !text[range.clone()].contains('\n')
            && text[..range.start].rsplit('\n').next().unwrap().trim().is_empty()
            && text[range.end..].split('\n').next().unwrap().trim().is_empty()
            && let Some(source) = image_source(dir, project, url)
        {
            self.links.push((range.start, source));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    pub fn at_row(&self, start: usize, end: usize) -> Option<(usize, &ImageSource)> {
        let &(at, ref source) =
            self.links.get(self.links.partition_point(|&(at, _)| at < start))?;
        (at < end).then_some((at, source))
    }
}

pub(super) fn image_source(
    dir: &Path,
    project: Option<&ProjectImages>,
    dest: &str,
) -> Option<ImageSource> {
    if let Ok(mut url) = Url::parse(dest)
        && remote_allowed(&url)
    {
        url.set_fragment(None);
        return Some(ImageSource::Remote(url));
    }
    let url = percent_decode_str(dest).decode_utf8().ok()?;
    let path = Path::new(url.as_ref());
    if let Some(project) = project {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        return matches!(ext.as_str(), "png" | "jpeg" | "jpg" | "webp" | "gif")
            .then(|| ImageSource::Project(project.clone(), url.into_owned()));
    }
    // Reject URL schemes, drive prefixes and UNC paths on every platform.
    if !dir.is_absolute()
        || url.contains([':', '\\', '#', '?', '\0'])
        || url.starts_with('/')
        || !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        return None;
    }
    Some(ImageSource::Local(dir.join(path)))
}

#[test]
fn image_links_keep_local_paths_and_accept_only_https_remote_sources() {
    let text = "![remote](https://example.org/image?id=2#preview)\n\
        ![local](assets/map%20key.png)\n\
        ![insecure](http://example.org/image.png)\n\
        ![credentials](https://user:password@example.org/image.png)\n\
        `![code](https://example.org/image.png)`";
    let dir = current_dir().unwrap();
    let mut view = MarkdownPresentation::default();
    let mut editor = Editor::from_text(text.into());
    editor.path = dir.join("note.md");
    view.prepare(&editor, &editor.buffer.layout(80), false);
    assert!(view.map.text.starts_with("[remote]\n[local]"));
    let mut images = view.images.links.iter();
    assert!(matches!(images.next(), Some((0, ImageSource::Remote(url)))
        if url.as_str() == "https://example.org/image?id=2"));
    assert!(matches!(images.next(), Some((at, ImageSource::Local(path)))
        if *at == text.find("![local]").unwrap() && *path == dir.join("assets/map key.png")));
    assert!(images.next().is_none());
    editor.path = "note.md".into();
    view.prepare(&editor, &editor.buffer.layout(80), false);
    assert!(view.images.is_empty());
    assert!(!view.map.is_empty());
}

#[derive(Clone, Copy)]
pub enum ThumbnailError {
    Http(StatusCode),
    Code(&'static str),
}

impl Display for ThumbnailError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(status) => f.write_str(status.as_str()),
            Self::Code(code) => f.write_str(code),
        }
    }
}

#[cfg(test)]
use std::env::current_dir;
#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
use image::Rgba;
#[cfg(test)]
use rune::ImageCache;
#[cfg(test)]
use tempfile::tempdir;

#[cfg(test)]
use crate::presentation::MarkdownPresentation;

impl ImageSource {
    pub(super) async fn load(self) -> Result<ReadyImage, ThumbnailError> {
        let (image, bytes) = self.read().await?;
        let inline = if image.width() <= 512 && image.height() <= 256 {
            image
        } else {
            image.thumbnail(512, 256)
        };
        Ok(ReadyImage::new(inline.into_rgba8(), bytes))
    }

    pub(super) async fn original(self) -> Result<DynamicImage, ThumbnailError> {
        Ok(self.read().await?.0)
    }

    async fn read(self) -> Result<(DynamicImage, Vec<u8>), ThumbnailError> {
        let (bytes, format) = match self {
            ImageSource::Local(path) => (read_local(path)?, image::ImageFormat::Png),
            ImageSource::Project(project, path) => {
                let bytes = project.read(&path).await.map_err(|_| Code("EIO"))?;
                let format = image::ImageFormat::from_path(path).map_err(|_| Code("EINVAL"))?;
                if guess_format(&bytes).ok() != Some(format) {
                    return Err(Code("EINVAL"));
                }
                (bytes, format)
            }
            ImageSource::Remote(url) => {
                let bytes = IMAGE_RUNTIME
                    .as_ref()
                    .ok_or(Code("EIO"))?
                    .spawn(fetch_remote(url))
                    .await
                    .map_err(|_| Code("EIO"))??;
                let format = guess_format(&bytes).map_err(|_| Code("EINVAL"))?;
                if !matches!(
                    format,
                    image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP
                ) {
                    return Err(Code("EINVAL"));
                }
                (bytes, format)
            }
        };
        Ok((Self::decode(&bytes, format)?, bytes))
    }
}

fn remote_allowed(url: &Url) -> bool {
    url.scheme() == "https" && url.username().is_empty() && url.password().is_none()
}

pub(super) static IMAGE_RUNTIME: LazyLock<Option<Runtime>> = LazyLock::new(|| {
    Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .ok()
});

async fn fetch_remote(url: Url) -> Result<Vec<u8>, ThumbnailError> {
    static CONCURRENT: Semaphore = Semaphore::const_new(4);
    static CLIENT: LazyLock<Option<Client>> = LazyLock::new(|| {
        Client::builder()
            .timeout(Duration::from_secs(10))
            .referer(false)
            .redirect_policy(Policy::custom(|attempt| {
                if attempt.previous().len() < 4 && remote_allowed(attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .build()
            .ok()
    });
    let request_error =
        |err: reqwest::Error| Code(if err.is_timeout() { "ETIMEDOUT" } else { "NETERR" });
    let _permit = CONCURRENT.acquire().await.map_err(|_| Code("EIO"))?;
    let mut response = CLIENT
        .as_ref()
        .ok_or(Code("EIO"))?
        .get(url)
        .send()
        .await
        .map_err(request_error)?;
    if !response.status().is_success() {
        return Err(Http(response.status()));
    }
    if response.content_length().is_some_and(|n| n > MAX_BYTES as u64) {
        return Err(Code("EFBIG"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(request_error)? {
        if chunk.len() > MAX_BYTES - bytes.len() {
            return Err(Code("EFBIG"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) fn read_local(path: PathBuf) -> Result<Vec<u8>, ThumbnailError> {
    let io_error = |err: io::Error| {
        Code(match err.kind() {
            ErrorKind::NotFound => "ENOENT",
            ErrorKind::PermissionDenied => "EACCES",
            ErrorKind::NotADirectory => "ENOTDIR",
            _ => "EIO",
        })
    };
    let info = path.metadata().map_err(io_error)?;
    if !info.is_file() {
        return Err(Code(if info.is_dir() { "EISDIR" } else { "EINVAL" }));
    }
    if info.len() > MAX_BYTES as u64 {
        return Err(Code("EFBIG"));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(io_error)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() > MAX_BYTES { Err(Code("EFBIG")) } else { Ok(bytes) }
}

impl ImageSource {
    fn decode(bytes: &[u8], format: image::ImageFormat) -> Result<DynamicImage, ThumbnailError> {
        let (width, height) = ImageReader::with_format(Cursor::new(bytes), format)
            .into_dimensions()
            .map_err(|_| Code("EINVAL"))?;
        if width > 4096 || height > 4096 {
            return Err(Code("EFBIG"));
        }
        let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
        let mut limits = Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        reader.decode().map_err(|_| Code("EINVAL"))
    }
}

#[derive(Clone)]
pub enum ThumbnailState {
    Loading,
    Failed(ThumbnailError),
    Ready(ReadyImage),
}

pub struct InlineImage {
    pub row: usize,
    pub left: f32,
    pub width: f32,
    pub state: ThumbnailState,
}

#[derive(Default)]
pub struct ImageRows {
    pub images: Vec<InlineImage>,
    pub card: Option<(usize, usize)>,
    // Source row and cumulative height of all replacements through that row.
    diffs: Vec<(usize, usize)>,
}

impl ImageRows {
    pub fn image(&self, row: usize) -> Option<&InlineImage> {
        self.images
            .binary_search_by_key(&row, |i| i.row)
            .ok()
            .map(|i| &self.images[i])
    }

    pub fn add_diff(&mut self, row: usize, height: usize) {
        let total = self.diffs.last().map_or(0, |&(_, h)| h);
        self.diffs.push((row, total + height));
    }

    // Coordinates are in ordinary text-row heights, measured from the document origin.
    pub fn row_top(&self, row: usize) -> usize {
        let card = self.card.filter(|&(at, _)| at < row).map_or(0, |(_, h)| h);
        let n = self.diffs.partition_point(|&(at, _)| at < row);
        let diffs = self.diffs[..n].last().map_or(0, |&(_, h)| h);
        row + HEIGHT * self.images.partition_point(|i| i.row < row) + card + diffs
    }

    pub fn text_top(&self, row: usize) -> usize {
        let card = self.card.filter(|&(at, _)| at == row).map_or(0, |(_, h)| h);
        self.row_top(row) + card + if self.image(row).is_some() { HEIGHT } else { 0 }
    }

    // Interpolate only the distance so even a large row index retains pixel precision.
    // The clipped part of a row can include both the preview and its text.
    pub fn scroll_frame(
        &self,
        from: usize,
        clipped: f32,
        to: usize,
        remaining: f32,
    ) -> (usize, f32) {
        let target = self.row_top(to);
        let distance = self.row_top(from) as isize - target as isize;
        let offset = (distance as f32 + clipped) * remaining;
        let y = target.saturating_add_signed(offset.floor() as isize);
        let row = self.row_at(y);
        (row, (y - self.row_top(row)) as f32 + (offset - offset.floor()))
    }

    pub fn row_at(&self, mut y: usize) -> usize {
        let n = self.diffs.partition_point(|&(at, _)| self.text_top(at) < y);
        if let Some(&(at, total)) = self.diffs[..n].last() {
            if y < self.row_top(at + 1) {
                return at;
            }
            y -= total;
        }
        if let Some((at, height)) = self.card {
            let start = self.row_top(at);
            if y >= start {
                if y < start + height {
                    return at;
                }
                y -= height;
            }
        }
        for image in &self.images {
            if y < image.row {
                break;
            }
            if y <= image.row + HEIGHT {
                return image.row;
            }
            y -= HEIGHT;
        }
        y
    }
}

#[test]
fn review_gaps_scroll_with_their_source_rows() {
    let mut rows = ImageRows { card: Some((1, 4)), ..Default::default() };
    rows.add_diff(3, 2);
    rows.add_diff(4, 3);
    assert_eq!([0, 1, 2, 3, 4].map(|r| rows.text_top(r)), [0, 5, 6, 7, 10]);
    let mapped = (0..=14).map(|y| rows.row_at(y)).collect::<Vec<_>>();
    assert_eq!(mapped, [0, 1, 1, 1, 1, 1, 2, 3, 3, 3, 4, 4, 4, 4, 5]);
    assert_eq!(rows.scroll_frame(0, 0., 4, 0.7), (1, 2.));
    assert_eq!(rows.scroll_frame(4, 0., 0, 0.9), (3, 2.));
}

#[test]
fn reversing_scroll_keeps_the_visible_part_of_an_image() {
    let row = 20_000_000;
    let rows = ImageRows {
        images: vec![InlineImage {
            row,
            left: 0.,
            width: 80.,
            state: ThumbnailState::Loading,
        }],
        ..Default::default()
    };
    let (top, clipped) = rows.scroll_frame(row, 0., row + 1, 0.5);
    assert_eq!((top, clipped), (row, 1.5));
    assert_eq!(rows.scroll_frame(top, clipped, row, 1.), (row, 1.5));
    assert_eq!(rows.scroll_frame(top, clipped, row, 0.5), (row, 0.75));
    assert_eq!(rows.scroll_frame(top, clipped, row, 0.), (row, 0.));
}
