use std::io::{Error, Result};

use arboard::Clipboard;
use untitled_markdown::HtmlTarget;

#[derive(Default)]
pub struct RichClipboard(Option<Clipboard>);

impl RichClipboard {
    pub fn copy(&mut self, markdown: &str) -> Result<()> {
        let clipboard = match &mut self.0 {
            Some(clipboard) => clipboard,
            // On Linux, the handle must outlive the copy so other apps can paste it.
            slot @ None => slot.insert(Clipboard::new().map_err(Error::other)?),
        };
        let html = HtmlTarget::Clipboard.render(markdown);
        clipboard
            .set_html(html.as_str(), Some(markdown))
            .map_err(Error::other)
    }
}
