use std::{
    fs::File,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use gpui::{App, Asset, RenderImage};
use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag};

pub const HEIGHT: usize = 2;

#[derive(Default)]
pub struct ImageLinks {
    version: Option<Rc<()>>,
    path: PathBuf,
    links: Vec<(usize, PathBuf)>,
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

    pub fn at_row(&self, start: usize, end: usize) -> Option<(usize, &PathBuf)> {
        let &(at, ref path) = self.links.get(self.links.partition_point(|&(at, _)| at < start))?;
        (at < end).then_some((at, path))
    }
}

fn links<'a>(text: &'a str, dir: &'a Path) -> impl Iterator<Item = (usize, PathBuf)> + 'a {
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
            let url = percent_decode_str(&dest_url).decode_utf8().ok()?;
            let path = Path::new(url.as_ref());
            // Reject URL schemes, drive prefixes and UNC paths on every platform.
            if url.contains([':', '\\', '#', '?', '\0'])
                || url.starts_with('/')
                || !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
            {
                return None;
            }
            Some((range.start, dir.join(path)))
        })
}

pub struct Thumbnail;

impl Asset for Thumbnail {
    type Source = PathBuf;
    type Output = Option<Arc<RenderImage>>;

    fn load(path: PathBuf, _: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        // GPUI runs asset loads on its background executor.
        async move { Self::decode(path) }
    }
}

impl Thumbnail {
    fn decode(path: PathBuf) -> Option<Arc<RenderImage>> {
        const MAX_BYTES: u64 = 16 * 1024 * 1024;
        let info = path.metadata().ok()?;
        if !info.is_file() || info.len() > MAX_BYTES {
            return None;
        }
        let mut bytes = Vec::new();
        File::open(path).ok()?.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        let mut reader =
            image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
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
