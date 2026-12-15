use pulldown_cmark::{Event, Options, Parser, Tag, html::push_html};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HtmlTarget {
    Clipboard,
    Preview,
}

impl HtmlTarget {
    pub fn render(self, markdown: &str) -> String {
        let mut options =
            Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
        if self == Self::Clipboard {
            options |= Options::ENABLE_FOOTNOTES;
        }
        let events = Parser::new_ext(markdown, options).map(|mut event| {
            match event {
                Event::Html(raw) | Event::InlineHtml(raw) => return Event::Text(raw),
                Event::Start(Tag::Link { ref mut dest_url, .. })
                    if self == Self::Preview
                        && !["https://", "http://", "mailto:", "#"]
                            .iter()
                            .any(|prefix| dest_url.starts_with(prefix)) =>
                {
                    *dest_url = "#".into();
                }
                _ => (),
            }
            event
        });
        let mut html = String::new();
        push_html(&mut html, events);
        html
    }
}

#[test]
fn targets_escape_html_but_differ_on_links_and_footnotes() {
    let md = "<b>猫</b> [file](notes.md) [web](https://example.org) [^1]\n\n[^1]: note";
    for target in [HtmlTarget::Clipboard, HtmlTarget::Preview] {
        let html = target.render(md);
        assert!(html.contains("&lt;b&gt;猫&lt;/b&gt;"));
        assert!(html.contains("href=\"https://example.org\""));
        assert_eq!(html.contains("footnote-definition"), target == HtmlTarget::Clipboard);
        assert_eq!(html.contains("href=\"notes.md\""), target == HtmlTarget::Clipboard);
        assert_eq!(html.contains("href=\"#\""), target == HtmlTarget::Preview);
    }
}
