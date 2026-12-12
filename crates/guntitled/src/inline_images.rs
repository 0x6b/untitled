use std::{
    fs::File,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, LazyLock},
    time::Duration,
};

use gpui::{App, Asset, RenderImage};
use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag};
use reqwest::{Client, Url, redirect::Policy};
use tokio::{runtime::Runtime, sync::Semaphore};

pub const HEIGHT: usize = 2;
const MAX_BYTES: usize = 16 * 1024 * 1024;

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
        self.links = if path.is_absolute()
            && path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
            }) {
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

impl Asset for Thumbnail {
    type Source = ImageSource;
    type Output = Option<Arc<RenderImage>>;

    fn load(
        source: ImageSource,
        _: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        // GPUI runs asset loads on its background executor.
        async move {
            let (bytes, format) = match source {
                ImageSource::Local(path) => (read_local(path)?, image::ImageFormat::Png),
                ImageSource::Remote(url) => {
                    let bytes = IMAGE_RUNTIME.as_ref()?.spawn(fetch_remote(url)).await.ok()??;
                    let format = image::guess_format(&bytes).ok()?;
                    if !matches!(
                        format,
                        image::ImageFormat::Png
                            | image::ImageFormat::Jpeg
                            | image::ImageFormat::WebP
                    ) {
                        return None;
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

async fn fetch_remote(url: Url) -> Option<Vec<u8>> {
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
    let _permit = CONCURRENT.acquire().await.ok()?;
    let mut response = CLIENT.as_ref()?.get(url).send().await.ok()?;
    if !response.status().is_success()
        || response.content_length().is_some_and(|n| n > MAX_BYTES as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_BYTES - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

fn read_local(path: PathBuf) -> Option<Vec<u8>> {
    let info = path.metadata().ok()?;
    if !info.is_file() || info.len() > MAX_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= MAX_BYTES).then_some(bytes)
}

impl Thumbnail {
    fn decode(bytes: Vec<u8>, format: image::ImageFormat) -> Option<Arc<RenderImage>> {
        let (width, height) =
            image::ImageReader::with_format(Cursor::new(&bytes), format).into_dimensions().ok()?;
        if width > 4096 || height > 4096 {
            return None;
        }
        let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        let mut rgba = reader.decode().ok()?.thumbnail(512, 256).into_rgba8();
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2); // GPUI expects BGRA.
        }
        Some(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
    }
}

pub struct InlineImage {
    pub row: usize,
    pub left: f32,
    pub width: f32,
    pub image: Arc<RenderImage>,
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
