use std::{
    fs::File,
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, LazyLock},
    time::Duration,
};

use gpui::{App, Asset, ClipboardEntry, ClipboardItem, RenderImage};
use jiff::ZonedDateTime;
use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag};
use reqwest::{Client, Url, redirect::Policy};
use tempfile::NamedTempFile;
use tokio::{runtime::Runtime, sync::Semaphore};
use untitled_core::editor::{Editor, is_markdown};

pub const HEIGHT: usize = 2;
const MAX_BYTES: usize = 16 * 1024 * 1024;

pub fn paste(editor: &mut Editor, item: Option<ClipboardItem>) {
    if let Some(text) = item.as_ref().and_then(ClipboardItem::text) {
        editor.clipboard_paste(text);
        return;
    }
    if editor.mode().status_label().is_none() || editor.japanese_active_clause().is_some() {
        return;
    }
    if !editor.path.is_absolute() || !is_markdown(&editor.path) {
        editor.msg = "Save as Markdown before pasting an image".into();
        return;
    }
    let stamp = ZonedDateTime::now().strftime("%Y-%m-%d_%H-%M-%S").to_string();
    if let Err(err) = clipboard_image(item).and_then(|image| save_image(editor, &image, &stamp)) {
        editor.msg = format!("Paste image: {err}");
    }
}

fn clipboard_image(item: Option<ClipboardItem>) -> io::Result<image::DynamicImage> {
    if let Some(ClipboardEntry::Image(image)) = item.as_ref().and_then(|i| i.entries().first()) {
        let mut reader = image::ImageReader::new(Cursor::new(image.bytes())).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        return reader.decode().map_err(io::Error::other);
    }
    // GPUI handles encoded images but not Windows bitmap-only (DIB) clipboards.
    #[cfg(windows)]
    if let Ok(data) = arboard::Clipboard::new().and_then(|mut c| c.get_image())
        && let Some(rgba) = image::RgbaImage::from_raw(
            data.width as u32, data.height as u32, data.bytes.into_owned(),
        )
    {
        return Ok(rgba.into());
    }
    Err(io::Error::other("No clipboard image"))
}

fn save_image(editor: &mut Editor, image: &image::DynamicImage, stamp: &str) -> io::Result<()> {
    let dir = editor.path.with_file_name("images");
    std::fs::create_dir_all(&dir)?;
    let mut file = NamedTempFile::new_in(&dir)?;
    image.write_to(file.as_file_mut(), image::ImageFormat::Png).map_err(io::Error::other)?;
    editor.paste_image(file.into_temp_path(), stamp)
}

#[test]
fn same_second_pastes_keep_both_png_files_beside_the_document() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("note.md");
    let stamp = "2026-12-13_14-32-05";
    for (width, suffix) in [(3, ""), (5, "-2")] {
        let image = image::DynamicImage::new_rgba8(width, 2);
        let mut editor = Editor::default();
        editor.path = path.clone();
        save_image(&mut editor, &image, stamp)?;
        editor.finish_image_label(true);
        let link = editor.buffer.text.as_str();
        assert_eq!(link, format!("![](./images/{stamp}{suffix}.png)"));
        let Some((_, ImageSource::Local(file))) = links(link, root.path()).next() else {
            panic!("expected an inline thumbnail");
        };
        assert_eq!(image::image_dimensions(file).unwrap(), (width, 2));
    }
    let first = root.path().join(format!("images/{stamp}.png"));
    assert_eq!(image::image_dimensions(first).unwrap(), (3, 2));
    Ok(())
}

#[test]
fn failed_image_paste_does_not_insert_a_broken_link() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut editor = Editor::default();
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(3, 2).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes.into_inner());
    paste(&mut editor, Some(ClipboardItem::new_image(&image)));
    assert!(editor.msg.contains("Save as Markdown"));
    assert!(editor.buffer.text.is_empty());

    editor.path = root.path().join("note.md");
    std::fs::write(root.path().join("images"), "existing file")?;
    paste(&mut editor, Some(ClipboardItem::new_image(&image)));
    assert!(editor.msg.starts_with("Paste image:"));
    assert!(editor.buffer.text.is_empty());
    assert_eq!(std::fs::read_to_string(root.path().join("images"))?, "existing file");
    Ok(())
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub enum ImageSource {
    Local(PathBuf),
    Remote(Url),
}

#[derive(Default)]
pub struct ImageLinks {
    version: Option<Rc<()>>,
    path: PathBuf,
    links: Vec<(usize, ImageSource)>,
}

impl ImageLinks {
    pub fn update(&mut self, path: &Path, version: &Rc<()>, text: &str) {
        if self.path == path && self.version.as_ref().is_some_and(|v| Rc::ptr_eq(v, version)) {
            return;
        }
        self.path = path.to_owned();
        self.version = Some(version.clone());
        self.links = if path.is_absolute() && is_markdown(path) {
            links(text, path.parent().unwrap()).collect()
        } else {
            Vec::new()
        };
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

fn links<'a>(text: &'a str, dir: &'a Path) -> impl Iterator<Item = (usize, ImageSource)> + 'a {
    Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS)
        .into_offset_iter()
        .filter_map(move |(event, range)| {
            let Event::Start(Tag::Image { link_type: LinkType::Inline, dest_url, .. }) = event
            else {
                return None;
            };
            if !text[..range.start].rsplit('\n').next()?.trim().is_empty()
                || !text[range.end..].split('\n').next()?.trim().is_empty()
                || text[range.clone()].contains('\n')
            {
                return None;
            }
            if let Ok(mut url) = Url::parse(&dest_url)
                && remote_allowed(&url)
            {
                url.set_fragment(None);
                return Some((range.start, ImageSource::Remote(url)));
            }
            let url = percent_decode_str(&dest_url).decode_utf8().ok()?;
            let path = Path::new(url.as_ref());
            // Reject URL schemes, drive prefixes and UNC paths on every platform.
            if url.contains([':', '\\', '#', '?', '\0'])
                || url.starts_with('/')
                || !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
            {
                return None;
            }
            Some((range.start, ImageSource::Local(dir.join(path))))
        })
}

#[test]
fn image_links_keep_local_paths_and_accept_only_https_remote_sources() {
    let text = "![remote](https://example.org/image?id=2#preview)\n\
        ![local](assets/map%20key.png)\n\
        ![insecure](http://example.org/image.png)\n\
        ![credentials](https://user:password@example.org/image.png)\n\
        `![code](https://example.org/image.png)`";
    let dir = Path::new("notes");
    let mut images = links(text, dir);
    assert!(matches!(images.next(), Some((0, ImageSource::Remote(url)))
        if url.as_str() == "https://example.org/image?id=2"));
    assert!(matches!(images.next(), Some((at, ImageSource::Local(path)))
        if at == text.find("![local]").unwrap() && path == dir.join("assets/map key.png")));
    assert!(images.next().is_none());
}

pub struct Thumbnail;

#[derive(Clone, Copy)]
pub enum ThumbnailError {
    Http(reqwest::StatusCode),
    Code(&'static str),
}

impl std::fmt::Display for ThumbnailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(status) => f.write_str(status.as_str()),
            Self::Code(code) => f.write_str(code),
        }
    }
}

use ThumbnailError::{Code, Http};

impl Asset for Thumbnail {
    type Source = ImageSource;
    type Output = Result<Arc<RenderImage>, ThumbnailError>;

    fn load(
        source: ImageSource,
        _: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        // GPUI runs asset loads on its background executor.
        async move {
            let (bytes, format) = match source {
                ImageSource::Local(path) => (read_local(path)?, image::ImageFormat::Png),
                ImageSource::Remote(url) => {
                    let bytes = IMAGE_RUNTIME
                        .as_ref()
                        .ok_or(Code("EIO"))?
                        .spawn(fetch_remote(url))
                        .await
                        .map_err(|_| Code("EIO"))??;
                    let format = image::guess_format(&bytes).map_err(|_| Code("EINVAL"))?;
                    if !matches!(
                        format,
                        image::ImageFormat::Png
                            | image::ImageFormat::Jpeg
                            | image::ImageFormat::WebP
                    ) {
                        return Err(Code("EINVAL"));
                    }
                    (bytes, format)
                }
            };
            Self::decode(bytes, format)
        }
    }
}

fn remote_allowed(url: &Url) -> bool {
    url.scheme() == "https" && url.username().is_empty() && url.password().is_none()
}

static IMAGE_RUNTIME: LazyLock<Option<Runtime>> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().ok()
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
    let mut response =
        CLIENT.as_ref().ok_or(Code("EIO"))?.get(url).send().await.map_err(request_error)?;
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

fn read_local(path: PathBuf) -> Result<Vec<u8>, ThumbnailError> {
    let io_error = |err: io::Error| {
        Code(match err.kind() {
            io::ErrorKind::NotFound => "ENOENT",
            io::ErrorKind::PermissionDenied => "EACCES",
            io::ErrorKind::NotADirectory => "ENOTDIR",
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

impl Thumbnail {
    fn decode(
        bytes: Vec<u8>,
        format: image::ImageFormat,
    ) -> Result<Arc<RenderImage>, ThumbnailError> {
        let (width, height) = image::ImageReader::with_format(Cursor::new(&bytes), format)
            .into_dimensions()
            .map_err(|_| Code("EINVAL"))?;
        if width > 4096 || height > 4096 {
            return Err(Code("EFBIG"));
        }
        let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        let mut rgba =
            reader.decode().map_err(|_| Code("EINVAL"))?.thumbnail(512, 256).into_rgba8();
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2); // GPUI expects BGRA.
        }
        Ok(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
    }
}

#[derive(Clone)]
pub enum ThumbnailState {
    Loading,
    Failed(ThumbnailError),
    Ready(Arc<RenderImage>),
}

pub struct InlineImage {
    pub row: usize,
    pub left: f32,
    pub width: f32,
    pub state: ThumbnailState,
}

#[derive(Default)]
pub struct ImageRows(pub Vec<InlineImage>);

impl ImageRows {
    pub fn image(&self, row: usize) -> Option<&InlineImage> {
        self.0.binary_search_by_key(&row, |i| i.row).ok().map(|i| &self.0[i])
    }

    // Coordinates are in ordinary text-row heights, measured from the document origin.
    pub fn row_top(&self, row: usize) -> usize {
        row + HEIGHT * self.0.partition_point(|i| i.row < row)
    }

    pub fn text_top(&self, row: usize) -> usize {
        self.row_top(row) + if self.image(row).is_some() { HEIGHT } else { 0 }
    }

    // Interpolate only the distance so even a large row index retains pixel precision.
    // The clipped part of a row can include both the preview and its text.
    pub fn scroll_frame(&self, from: usize, clipped: f32, to: usize, remaining: f32) -> (usize, f32) {
        let target = self.row_top(to);
        let distance = self.row_top(from) as isize - target as isize;
        let offset = (distance as f32 + clipped) * remaining;
        let y = target.saturating_add_signed(offset.floor() as isize);
        let row = self.row_at(y);
        (row, (y - self.row_top(row)) as f32 + (offset - offset.floor()))
    }

    pub fn row_at(&self, mut y: usize) -> usize {
        for image in &self.0 {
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
fn reversing_scroll_keeps_the_visible_part_of_an_image() {
    let row = 20_000_000;
    let rows = ImageRows(vec![InlineImage {
        row, left: 0., width: 80., state: ThumbnailState::Loading,
    }]);
    let (top, clipped) = rows.scroll_frame(row, 0., row + 1, 0.5);
    assert_eq!((top, clipped), (row, 1.5));
    assert_eq!(rows.scroll_frame(top, clipped, row, 1.), (row, 1.5));
    assert_eq!(rows.scroll_frame(top, clipped, row, 0.5), (row, 0.75));
    assert_eq!(rows.scroll_frame(top, clipped, row, 0.), (row, 0.));
}
