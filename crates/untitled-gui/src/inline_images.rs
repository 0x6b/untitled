mod shared;

use std::{collections::HashMap, io::Error, mem::take};

use arboard::Clipboard;
use image::{Pixel, RgbaImage};
use rune::{
    AppHandle, El, Pixels, SurfaceFit,
    clipboard::{clipboard_available_formats, clipboard_read_format},
    color::Color,
    el, text,
};
pub use shared::*;
use shared::{IMAGE_RUNTIME, decode_clipboard, paste_image};
use tokio::sync::Semaphore;
use untitled_core::{editor::Editor, theme::Theme};

use crate::Workspace;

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
