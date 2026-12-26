mod shared;

use std::{collections::HashMap, io::Error, mem::take, path::Path, sync::Arc};

use arboard::Clipboard;
use image::{Pixel, RgbaImage};
use rune::{
    AppHandle, ClipboardContent, ClipboardImage, El, Image, ImageCache, ImageLimits, Pixels,
    SurfaceFit,
    clipboard::{clipboard_available_formats, clipboard_read_format},
    color::Color,
    el, text,
};
pub use shared::*;
use shared::{decode_clipboard, image_source, paste_image};
use tokio::{runtime::Handle, sync::Semaphore};
use untitled_app::{
    editor::{Editor, session::Session},
    theme::Theme,
};

use crate::{DocumentId, Workspace, view::solid_background};

impl Workspace {
    pub fn preview_images(&self, editor: &Editor) -> impl Fn(&str) -> Option<Image> + use<> {
        let dir = editor.path.parent().unwrap_or(Path::new("")).to_owned();
        let project = editor.project_images();
        let images = self.images.clone();
        let handle = self.handle.clone();
        move |address| {
            let source = image_source(&dir, project.as_ref(), address)?;
            images.borrow_mut().preview(source, &handle)
        }
    }

    pub fn copy_image(&mut self, address: &str) {
        let ed = self.session.get_mut().active();
        let dir = ed.path.parent().unwrap_or(Path::new(""));
        let Some(source) = image_source(dir, ed.project_images().as_ref(), address) else {
            ed.msg = "Copy image: expected a relative PNG path or HTTPS URL".into();
            return;
        };
        let Ok(runtime) = untitled_runtime::network() else {
            ed.msg = "Cannot load image".into();
            return;
        };
        ed.msg = "Copying image…".into();
        let token = Arc::new(());
        self.images.borrow_mut().copying = Some((token.clone(), ed.buffer.document_id().clone()));
        let handle = self.handle.clone();
        runtime.spawn_blocking(move || {
            let result = Handle::current().block_on(source.original()).and_then(|image| {
                // Use straight alpha, not Rune's premultiplied display pixels.
                let rgba = image.into_rgba8();
                ClipboardImage::from_rgba(rgba.width(), rgba.height(), &rgba)
                    .ok_or(ThumbnailError::Code("EFBIG"))
            });
            handle.update(move |s, tx| {
                let pending = &mut s.images.borrow_mut().copying;
                let Some((_, id)) = pending.take_if(|(last, _)| Arc::ptr_eq(last, &token)) else {
                    return;
                };
                let Some(ed) = s
                    .session
                    .get_mut()
                    .tabs
                    .iter_mut()
                    .find(|e| e.buffer.document_id() == &id)
                else {
                    return;
                };
                match result {
                    Err(e) => ed.msg = format!("Copy image: {e}"),
                    Ok(image) => tx.copy_rich_then(
                        ClipboardContent::default().with_image(image),
                        move |s: &mut Workspace, result, _| {
                            if let Some(ed) = s
                                .session
                                .get_mut()
                                .tabs
                                .iter_mut()
                                .find(|e| e.buffer.document_id() == &id)
                            {
                                ed.msg = match result {
                                    Ok(()) => "Image copied".into(),
                                    Err(e) => format!("Copy image: {e}"),
                                };
                            }
                        },
                    ),
                }
            });
        });
    }
}

pub fn paste_png(session: &mut Session, bytes: &[u8]) {
    paste_image(session, || decode_clipboard(bytes));
}

pub fn paste(session: &mut Session) {
    let editor = session.active();
    let mut clipboard = match Clipboard::new() {
        Ok(clipboard) => clipboard,
        Err(err) => {
            editor.msg = format!("Paste: {err}");
            return;
        }
    };
    if let Ok(text) = clipboard.get_text() {
        editor.clipboard_paste(text);
        return;
    }
    paste_image(session, || {
        let formats = clipboard_available_formats();
        for mime in ["image/png", "image/jpeg", "image/webp"] {
            if formats.iter().any(|f| f == mime)
                && let Some(bytes) = clipboard_read_format(mime)
            {
                return decode_clipboard(&bytes);
            }
        }
        // Bitmap-only clipboards (notably Windows DIB) need native conversion.
        let data = clipboard
            .get_image()
            .map_err(|_| Error::other("No clipboard image"))?;
        if data.bytes.len() > 128 * 1024 * 1024 {
            return Err(Error::other("Clipboard image too large"));
        }
        RgbaImage::from_raw(data.width as u32, data.height as u32, data.bytes.into_owned())
            .map(Into::into)
            .ok_or_else(|| Error::other("Invalid clipboard image"))
    });
}

#[derive(Clone)]
pub struct ReadyImage {
    inline: Pixels,
    encoded: Arc<[u8]>,
}

impl ReadyImage {
    fn new(mut rgba: RgbaImage, bytes: Vec<u8>) -> Self {
        let (w, h) = rgba.dimensions();
        // Rune's CPU renderer does not apply the grayscale filter to Pixels.
        for pixel in rgba.pixels_mut() {
            let gray = pixel.to_luma()[0];
            pixel.0[..3].fill(gray);
        }
        let inline = Pixels::from_rgba(w, h, rgba.into_raw());
        Self { inline, encoded: bytes.into() }
    }

    fn preview(&self, cache: &ImageCache) -> Image {
        let limits = ImageLimits::new().with_max_side(4096).with_first_frame_only(true);
        cache.load_with_limits(self.encoded.clone(), limits)
    }
}

#[derive(Default)]
pub struct Images {
    cache: HashMap<ImageSource, (bool, ThumbnailState)>,
    previews: HashMap<ImageSource, (bool, Image)>,
    decoder: Option<ImageCache>,
    copying: Option<(Arc<()>, DocumentId)>,
}

impl Images {
    fn preview(&mut self, source: ImageSource, handle: &AppHandle<Workspace>) -> Option<Image> {
        let ThumbnailState::Ready(image) = self.thumbnail(&source, handle) else {
            return None;
        };
        let decoder = self.decoder.get_or_insert_with(|| {
            let handle = handle.clone();
            ImageCache::new(Arc::new(move || handle.update(|_, tx| tx.instant())))
        });
        let (seen, preview) = self
            .previews
            .entry(source)
            .or_insert_with(|| (true, image.preview(decoder)));
        *seen = true;
        Some(preview.clone())
    }

    pub fn thumbnail(
        &mut self,
        source: &ImageSource,
        handle: &AppHandle<Workspace>,
    ) -> ThumbnailState {
        let (seen, state) = self.cache.entry(source.clone()).or_insert_with(|| {
            let Ok(runtime) = untitled_runtime::network() else {
                return (true, ThumbnailState::Failed(ThumbnailError::Code("EIO")));
            };
            let handle = handle.clone();
            let source = source.clone();
            runtime.spawn(async move {
                // Bound blocking reads and decodes as well as network requests.
                static LOADS: Semaphore = Semaphore::const_new(4);
                let _permit = LOADS.acquire().await.unwrap();
                let target = source.clone();
                let result =
                    tokio::task::spawn_blocking(move || Handle::current().block_on(target.load()))
                        .await
                        .unwrap_or(Err(ThumbnailError::Code("EIO")));
                let state = match result {
                    Ok(image) => ThumbnailState::Ready(image),
                    Err(err) => ThumbnailState::Failed(err),
                };
                handle.update(move |workspace, tx| {
                    if let Some((_, slot)) = workspace.images.borrow_mut().cache.get_mut(&source) {
                        *slot = state;
                        tx.instant();
                    }
                });
            });
            (true, ThumbnailState::Loading)
        });
        *seen = true;
        state.clone()
    }

    // Call once after rendering all panes. Keep in-flight requests deduplicated.
    pub fn finish_frame(&mut self) {
        self.previews.retain(|_, (seen, _)| take(seen));
        self.cache
            .retain(|_, (seen, state)| take(seen) || matches!(state, ThumbnailState::Loading));
    }
}

impl ThumbnailState {
    pub fn width(&self, height: f32, cell_width: f32) -> f32 {
        match self {
            Self::Ready(image) => {
                let (w, h) = image.inline.size();
                height * w as f32 / h as f32
            }
            Self::Failed(_) => 11. * cell_width,
            Self::Loading => 21. * cell_width,
        }
    }

    pub fn render(&self, width: f32, height: f32, theme: &Theme) -> El {
        let frame = el().size(width, height);
        let label = match self {
            Self::Ready(image) => return frame.pixels_fit(&image.inline, SurfaceFit::Fit),
            Self::Failed(err) => err.to_string(),
            Self::Loading => "Loading image…".into(),
        };
        solid_background(frame, Color::srgb(theme["ui.menu"].bg.unwrap()))
            .center()
            .clip_soft(0.)
            .child(text(label).color(Color::srgb(theme["ui.menu"].fg.unwrap())))
    }
}
