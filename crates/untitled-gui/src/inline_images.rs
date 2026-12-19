mod shared;

use std::{io, sync::Arc};

#[cfg(windows)]
use arboard::Clipboard;
use gpui::{App, Asset, ClipboardEntry, ClipboardItem, RenderImage};
#[cfg(windows)]
use image::RgbaImage;
use image::{DynamicImage, Frame};
pub use shared::*;
use untitled_core::editor::Editor;

pub fn paste(editor: &mut Editor, item: Option<ClipboardItem>) {
    if let Some(text) = item.as_ref().and_then(ClipboardItem::text) {
        editor.clipboard_paste(text);
        return;
    }
    shared::paste_image(editor, || clipboard_image(item));
}

fn clipboard_image(item: Option<ClipboardItem>) -> io::Result<DynamicImage> {
    if let Some(ClipboardEntry::Image(image)) = item.and_then(|i| i.into_entries().next()) {
        return shared::decode_clipboard(image.bytes());
    }
    // GPUI handles encoded images but not Windows bitmap-only (DIB) clipboards.
    #[cfg(windows)]
    if let Ok(data) = Clipboard::new().and_then(|mut c| c.get_image())
        && let Some(rgba) =
            RgbaImage::from_raw(data.width as u32, data.height as u32, data.bytes.into_owned())
    {
        return Ok(rgba.into());
    }
    Err(io::Error::other("No clipboard image"))
}

#[test]
fn failed_image_paste_does_not_insert_a_broken_link() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut editor = Editor::default();
    let mut bytes = io::Cursor::new(Vec::new());
    DynamicImage::new_rgba8(3, 2).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes.into_inner());
    paste(&mut editor, Some(ClipboardItem::new_image(&image)));
    assert!(editor.msg.contains("Save as Markdown"));
    assert!(editor.buffer.text().is_empty());

    editor.path = root.path().join("note.md");
    std::fs::write(root.path().join("images"), "existing file")?;
    paste(&mut editor, Some(ClipboardItem::new_image(&image)));
    assert!(editor.msg.starts_with("Paste image:"));
    assert!(editor.buffer.text().is_empty());
    assert_eq!(std::fs::read_to_string(root.path().join("images"))?, "existing file");
    Ok(())
}

type ReadyImage = Arc<RenderImage>;

impl Asset for Thumbnail {
    type Source = ImageSource;
    type Output = Result<ReadyImage, ThumbnailError>;

    fn load(
        source: ImageSource,
        _: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        Self::render(source)
    }
}

impl Thumbnail {
    async fn render(source: ImageSource) -> Result<ReadyImage, ThumbnailError> {
        let mut rgba = Self::load_source(source).await?;
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2); // GPUI expects BGRA.
        }
        Ok(Arc::new(RenderImage::new([Frame::new(rgba)])))
    }
}
