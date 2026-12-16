use std::{borrow::Cow, sync::LazyLock};

use ammonia::Builder;
use pulldown_cmark::{Event, Options, Parser, html::push_html};
use regex::Regex;

// GFM displays filtered tags literally. Drop authored inputs before the Markdown
// renderer adds task checkboxes. The sanitizer still checks the complete HTML.
static TAGFILTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        <(/?(?:title|textarea|style|xmp|iframe|noembed|noframes|script|plaintext)(?:\s|/?>))
        | <input(?:\s(?:[^>"']|"[^"]*"|'[^']*')*)?/?>
    "#,
    )
    .unwrap()
});

static PREVIEW: LazyLock<Builder> = LazyLock::new(|| {
    let mut builder = Builder::default();
    builder
        .tags(
            "h1 h2 h3 h4 h5 h6 p br hr div span section
             b i strong em s strike mark ins del sup sub pre code kbd samp var tt
             blockquote q ruby rt rp a img picture source video ul ol li dl dt dd
             table thead tbody tfoot tr th td details summary input"
                .split_ascii_whitespace()
                .collect(),
        )
        .generic_attributes(["align", "dir", "id", "lang", "title"].into())
        .tag_attributes(
            [
                ("a", ["href", "name"].into()),
                ("details", ["open", "name"].into()),
                ("img", ["src", "alt", "width", "height"].into()),
                ("video", ["src", "controls", "muted", "width", "height"].into()),
                ("source", ["srcset", "media", "type"].into()),
                ("ol", ["start"].into()),
                ("td", ["colspan", "rowspan", "style"].into()),
                ("th", ["colspan", "rowspan", "style"].into()),
                ("input", ["checked"].into()),
            ]
            .into(),
        )
        // pulldown-cmark emits inputs for tasks and inline styles for table alignment.
        .set_tag_attribute_value("input", "type", "checkbox")
        .set_tag_attribute_value("input", "disabled", "")
        .url_schemes(["http", "https", "mailto"].into())
        .attribute_filter(|_, attr, value| match attr {
            "style" if !matches!(value, "text-align: left" | "text-align: center" | "text-align: right") => None,
            "id" | "name" => Some(format!("user-content-{value}").into()),
            "href" if value.starts_with('#') && value.len() > 1 => {
                Some(format!("#user-content-{}", &value[1..]).into())
            }
            "href" if !["https://", "http://", "mailto:"].iter().any(|prefix| value.starts_with(prefix)) => {
                Some("#".into())
            }
            _ => Some(value.into()),
        });
    builder
});

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HtmlTarget {
    Clipboard,
    Preview,
}

impl HtmlTarget {
    pub fn render(self, markdown: &str) -> String {
        let mut options = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
        if self == Self::Clipboard {
            options |= Options::ENABLE_FOOTNOTES;
        }
        let events = Parser::new_ext(markdown, options).map(|event| {
            let (Event::Html(mut raw) | Event::InlineHtml(mut raw)) = event else {
                return event;
            };
            if self == Self::Clipboard {
                return Event::Text(raw);
            }
            if let Cow::Owned(html) = TAGFILTER.replace_all(&raw, |captures: &regex::Captures| {
                captures.get(1).map_or_else(String::new, |tag| format!("&lt;{}", tag.as_str()))
            }) {
                raw = html.into();
            }
            Event::Html(raw)
        });
        let mut html = String::new();
        push_html(&mut html, events);
        match self {
            Self::Clipboard => html,
            Self::Preview => PREVIEW.clean(&html).to_string(),
        }
    }
}

#[test]
fn preview_hides_comments_except_in_code() {
    let md = "a<!-- inline -->b\n\n[comment]: # (note)\n\n<!-- block -->\n\n`<!-- literal -->`";
    let html = HtmlTarget::Preview.render(md);
    assert!(html.contains("<p>ab</p>"));
    assert!(!html.contains("block") && !html.contains("note"));
    assert!(html.contains("<code>&lt;!-- literal --&gt;</code>"));
    assert!(HtmlTarget::Clipboard.render(md).contains("&lt;!-- block --&gt;"));
}

#[test]
fn preview_keeps_disclosures_ruby_and_fragment_links() {
    let html = HtmlTarget::Preview.render(
        "[jump](#note)\n\n<details open><summary>詳細</summary>\n\n<ruby id='note'>猫<rt>ねこ</rt></ruby><br>**本文**\n\n</details>",
    );
    assert!(html.contains("<details open=\"\"><summary>詳細</summary>"));
    assert!(html.contains("href=\"#user-content-note\""));
    assert!(html.contains("<ruby id=\"user-content-note\">猫<rt>ねこ</rt></ruby><br><strong>本文</strong>"));
}

#[test]
fn preview_filters_active_content_and_untrusted_attributes() {
    let html = HtmlTarget::Preview.render(
        "<SCRIPT>alert(1)</SCRIPT>\n\n<div align='center' onclick='x' style='color:red'><u>text</u></div>\n\n<a href='javascript:alert(1)'>bad</a> <a href='notes.md'>local</a>",
    );
    assert!(html.contains("&lt;SCRIPT&gt;alert(1)&lt;/SCRIPT&gt;"));
    assert!(html.contains("<div align=\"center\">text</div>"));
    assert!(!html.contains("javascript:"));
    assert!(html.contains("href=\"#\""));
}

#[test]
fn preview_preserves_markdown_tasks_and_table_alignment() {
    let html = HtmlTarget::Preview.render("<input type='text'>\n\n- [x] done\n\n| right |\n| ---: |\n| 3 |");
    assert_eq!(html.matches("<input").count(), 1);
    for attr in ["checked=\"\"", "disabled=\"\"", "type=\"checkbox\""] {
        assert!(html.contains(attr));
    }
    assert!(html.contains("<td style=\"text-align: right\">3</td>"));
}

#[test]
fn preview_renders_keycaps_without_custom_classes() {
    let md = "<kbd>Ctrl</kbd>+<kbd>&lt;</kbd> `<kbd>` <kbd class=\"key\">X</kbd>";
    let preview = HtmlTarget::Preview.render(md);
    assert!(preview.contains("<kbd>Ctrl</kbd>+<kbd>&lt;</kbd>"));
    assert!(preview.contains("<code>&lt;kbd&gt;</code>"));
    assert!(preview.contains("<kbd>X</kbd>"));
    assert!(HtmlTarget::Clipboard.render(md).contains("&lt;kbd&gt;Ctrl&lt;/kbd&gt;"));
}

#[test]
fn targets_differ_on_html_links_and_footnotes() {
    let md = "<b>猫</b> [file](notes.md) [web](https://example.org) [^1]\n\n[^1]: note";
    for target in [HtmlTarget::Clipboard, HtmlTarget::Preview] {
        let html = target.render(md);
        assert_eq!(html.contains("&lt;b&gt;猫&lt;/b&gt;"), target == HtmlTarget::Clipboard);
        assert_eq!(html.contains("<b>猫</b>"), target == HtmlTarget::Preview);
        assert!(html.contains("href=\"https://example.org\""));
        assert_eq!(html.contains("footnote-definition"), target == HtmlTarget::Clipboard);
        assert_eq!(html.contains("href=\"notes.md\""), target == HtmlTarget::Clipboard);
        assert_eq!(html.contains("href=\"#\""), target == HtmlTarget::Preview);
    }
}
