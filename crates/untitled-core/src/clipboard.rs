use std::io::{Error, Result};

use arboard::Clipboard;
use pulldown_cmark::{Event, Options, Parser, html::push_html};

#[derive(Default)]
pub struct RichClipboard(Option<Clipboard>);

impl RichClipboard {
    pub fn copy(&mut self, markdown: &str) -> Result<()> {
        let clipboard = match &mut self.0 {
            Some(clipboard) => clipboard,
            // On Linux, the handle must outlive the copy so other apps can paste it.
            slot @ None => slot.insert(Clipboard::new().map_err(Error::other)?),
        };
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS;
        let events = Parser::new_ext(markdown, options).map(|event| match event {
            Event::Html(raw) | Event::InlineHtml(raw) => Event::Text(raw),
            other => other,
        });
        let mut html = String::new();
        push_html(&mut html, events);
        clipboard
            .set_html(html.as_str(), Some(markdown))
            .map_err(Error::other)
    }
}
