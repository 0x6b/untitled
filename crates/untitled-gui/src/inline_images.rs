mod shared;

use std::{collections::HashMap, io::Error, mem::take, path::Path, sync::Arc};

use arboard::Clipboard;
use image::{Pixel, RgbaImage};
use rune::{
    AppHandle, ClipboardContent, ClipboardImage, El, Pixels, SurfaceFit,
    clipboard::{clipboard_available_formats, clipboard_read_format},
    color::Color,
    el, text,
};
pub use shared::*;
use shared::{IMAGE_RUNTIME, decode_clipboard, image_source, paste_image};
use tokio::sync::Semaphore;
use untitled_core::{editor::Editor, theme::Theme};

use crate::{DocumentId, Workspace};

impl Workspace {
    pub fn copy_image(&mut self, address: &str) {
        let ed = self.session.get_mut().active();
        let dir = ed.path.parent().unwrap_or(Path::new(""));
        let Some(source) = image_source(dir, address)
            .filter(|s| matches!(s, ImageSource::Remote(_)) || dir.is_absolute())
        else {
            ed.msg = "Copy image: expected a relative PNG path or HTTPS URL".into();
            return;
        };
        let Some(runtime) = IMAGE_RUNTIME.as_ref() else {
            ed.msg = "Cannot load image".into();
            return;
        };
        ed.msg = "Copying image…".into();
        let token = Arc::new(());
        self.images.get_mut().copying = Some((token.clone(), ed.buffer.document_id().clone()));
        let handle = self.handle.clone();
        runtime.spawn_blocking(move || {
            let result = runtime.block_on(source.original()).and_then(|image| {
                // Use straight alpha, not Rune's premultiplied display pixels.
                let rgba = image.into_rgba8();
                ClipboardImage::from_rgba(rgba.width(), rgba.height(), &rgba)
                    .ok_or(ThumbnailError::Code("EFBIG"))
            });
            handle.update(move |s, tx| {
                let pending = &mut s.images.get_mut().copying;
                let Some((_, id)) = pending.take_if(|(last, _)| Arc::ptr_eq(last, &token)) else {
                    return;
                };
                let Some(ed) =
                    s.session.get_mut().tabs.iter_mut().find(|e| e.buffer.document_id() == &id)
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

pub fn paste_png(editor: &mut Editor, bytes: &[u8]) {
    paste_image(editor, || decode_clipboard(bytes));
}

pub fn paste(editor: &mut Editor) {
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
    paste_image(editor, || {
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

type ReadyImage = Pixels;

#[derive(Default)]
pub struct Images {
    cache: HashMap<ImageSource, (bool, ThumbnailState)>,
    copying: Option<(Arc<()>, DocumentId)>,
}

impl Images {
    pub fn thumbnail(
        &mut self,
        source: &ImageSource,
        handle: &AppHandle<Workspace>,
    ) -> ThumbnailState {
        let (seen, state) = self.cache.entry(source.clone()).or_insert_with(|| {
            let Some(runtime) = IMAGE_RUNTIME.as_ref() else {
                return (true, ThumbnailState::Failed(ThumbnailError::Code("EIO")));
            };
            let handle = handle.clone();
            let source = source.clone();
            runtime.spawn(async move {
                // Bound blocking reads and decodes as well as network requests.
                static LOADS: Semaphore = Semaphore::const_new(4);
                let _permit = LOADS.acquire().await.unwrap();
                let target = source.clone();
                let result = runtime
                    .spawn_blocking(move || runtime.block_on(Thumbnail::load_source(target)))
                    .await
                    .unwrap_or(Err(ThumbnailError::Code("EIO")));
                let state = match result {
                    Ok(mut rgba) => {
                        // Rune's CPU renderer does not apply the grayscale filter to Pixels.
                        for pixel in rgba.pixels_mut() {
                            let gray = pixel.to_luma()[0];
                            pixel.0[..3].fill(gray);
                        }
                        ThumbnailState::Ready(Pixels::from_rgba(
                            rgba.width(),
                            rgba.height(),
                            rgba.into_raw(),
                        ))
                    }
                    Err(err) => ThumbnailState::Failed(err),
                };
                handle.update(move |workspace, tx| {
                    if let Some((_, slot)) = workspace.images.get_mut().cache.get_mut(&source) {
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
        self.cache
            .retain(|_, (seen, state)| take(seen) || matches!(state, ThumbnailState::Loading));
    }
}

impl ThumbnailState {
    pub fn width(&self, height: f32, cell_width: f32) -> f32 {
        match self {
            Self::Ready(pixels) => {
                let (w, h) = pixels.size();
                height * w as f32 / h as f32
            }
            Self::Failed(_) => 11. * cell_width,
            Self::Loading => 21. * cell_width,
        }
    }

    pub fn render(&self, width: f32, height: f32, theme: &Theme) -> El {
        let frame = el().size(width, height);
        let label = match self {
            Self::Ready(pixels) => return frame.pixels_fit(pixels, SurfaceFit::Fit),
            Self::Failed(err) => err.to_string(),
            Self::Loading => "Loading image…".into(),
        };
        frame
            .center()
            .clip_soft(0.)
            .fill(Color::srgb(theme["ui.menu"].bg.unwrap()))
            .child(text(label).color(Color::srgb(theme["ui.menu"].fg.unwrap())))
    }
}
