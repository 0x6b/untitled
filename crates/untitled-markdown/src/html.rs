#[cfg(test)]
use alloc::vec::Vec;
use alloc::{
    borrow::Cow,
    format,
    string::{String, ToString},
};

use ammonia::Builder;
use once_cell::sync::Lazy;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html::push_html};
use regex::{Captures, Regex};

#[cfg(test)]
use crate::located_sections;
#[cfg(test)]
use crate::{Section, sections};
use crate::{alert_title, preview};

// GFM displays filtered tags literally. Drop authored inputs before the Markdown
// renderer adds task checkboxes. The sanitizer still checks the complete HTML.
static TAGFILTER: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?ix)
        <(/?(?:title|textarea|style|xmp|iframe|noembed|noframes|script|plaintext)(?:\s|/?>))
        | <input(?:\s(?:[^>"']|"[^"]*"|'[^']*')*)?/?>
    "#,
    )
    .unwrap()
});

static PREVIEW: Lazy<Builder> = Lazy::new(|| {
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
        .add_allowed_classes(
            "div",
            [
                "markdown-alert",
                "markdown-alert-note",
                "markdown-alert-tip",
                "markdown-alert-important",
                "markdown-alert-warning",
                "markdown-alert-caution",
            ],
        )
        .add_allowed_classes("p", ["markdown-alert-title"])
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
            "style"
                if !matches!(
                    value,
                    "text-align: left" | "text-align: center" | "text-align: right"
                ) =>
            {
                None
            }
            "id" | "name" => Some(format!("user-content-{value}").into()),
            "href" if value.starts_with('#') && value.len() > 1 => {
                Some(format!("#user-content-{}", &value[1..]).into())
            }
            "href"
                if !["https://", "http://", "mailto:"]
                    .iter()
                    .any(|prefix| value.starts_with(prefix)) =>
            {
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
        let mut html = String::new();
        let parser = match self {
            Self::Clipboard => Parser::new_ext(
                markdown,
                Options::ENABLE_TABLES
                    | Options::ENABLE_TASKLISTS
                    | Options::ENABLE_STRIKETHROUGH
                    | Options::ENABLE_FOOTNOTES,
            ),
            Self::Preview => {
                if let Some((table, end)) = preview::front_matter_table(markdown) {
                    push_html(&mut html, preview::parser(&table));
                    preview::parser(&markdown[end..])
                } else {
                    preview::parser(markdown)
                }
            }
        };
        let mut depth = 0;
        let events = parser.map(|event| {
            match event {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth -= 1,
                _ => {}
            }
            let mut raw = match event {
                Event::Start(Tag::BlockQuote(Some(kind))) => {
                    let title = alert_title(kind);
                    let class = title.to_ascii_lowercase();
                    // GitHub only supports top-level alerts. The parser already consumed the marker.
                    if depth > 1 {
                        return Event::Html(format!("<blockquote>[!{}]\n", class.to_ascii_uppercase()).into());
                    }
                    return Event::Html(format!(
                        "<div class=\"markdown-alert markdown-alert-{class}\">\n<p class=\"markdown-alert-title\">{title}</p>\n"
                    ).into());
                }
                Event::End(TagEnd::BlockQuote(Some(_))) if depth == 0 => {
                    return Event::Html("</div>\n".into());
                }
                Event::Html(raw) | Event::InlineHtml(raw) => raw,
                _ => return event,
            };
            if self == Self::Clipboard {
                return Event::Text(raw);
            }
            if let Cow::Owned(html) = TAGFILTER.replace_all(&raw, |captures: &Captures| {
                captures.get(1).map_or_else(String::new, |tag| format!("&lt;{}", tag.as_str()))
            }) {
                raw = html.into();
            }
            Event::Html(raw)
        });
        push_html(&mut html, events);
        match self {
            Self::Clipboard => html,
            Self::Preview => PREVIEW.clean(&html).to_string(),
        }
    }
}

#[test]
fn previews_render_only_leading_yaml_mappings_as_literal_cells() {
    let prefix = "---\r\n'z|<>': '<img src=x> | [a](https://x)'\r\na: [猫, 2]\r\n---\r\n";
    let md = format!("{prefix}# Body\n\n---\n\nkeep: me\n\n---\n\n- [x] task");
    let blocks = located_sections(&md);
    assert_eq!(crate::front_matter_end(&md), Some(prefix.len()));
    assert_eq!(blocks[0].end, prefix.len());
    assert_eq!(blocks[1].start, prefix.len());
    let Section::Table(Some(table)) = &blocks[0].section else { panic!() };
    let html = HtmlTarget::Preview.render(&md);
    assert!(html.starts_with(&HtmlTarget::Preview.render(table)));
    assert!(html.contains("<th>z|&lt;&gt;</th><th>a</th>"), "{html}");
    assert!(html.contains("<td>&lt;img src=x&gt; | [a](https://x)</td><td>[\"猫\",2]</td>"));
    assert_eq!(html.matches("<hr>").count(), 2);
    assert!(html.contains("keep: me"));
    assert_eq!(
        blocks
            .iter()
            .filter(|b| matches!(b.section, Section::Table(_)))
            .count(),
        1
    );
    let task = blocks.last().unwrap();
    assert_eq!(task.source_byte(2), md.find("[x]"));
    assert!(!HtmlTarget::Clipboard.render(&md).contains("<table>"));
    for closing in ["---", "...\n", "---  \r\n"] {
        let source = format!("---\ntitle: 本文\n{closing}");
        assert_eq!(crate::front_matter_end(&source), Some(source.len()));
    }
}

#[test]
fn previews_leave_incomplete_or_non_metadata_blocks_in_place() {
    for md in [
        "---\nkeep: editing",
        "---\nkeep: [\n---",
        "---\nkeep\n---",
        "# Title\n\n---\n\nkeep: text\n\n---",
    ] {
        assert_eq!(crate::front_matter_end(md), None);
        let html = HtmlTarget::Preview.render(md);
        assert!(html.contains("keep") && html.contains("<hr>") && !html.contains("<table>"));
        let blocks = sections(md);
        assert!(blocks.iter().any(
            |s| matches!(s, Section::Markdown(t) | Section::Heading(_, t) if t.contains("keep"))
        ));
        assert!(!blocks.iter().any(|s| matches!(s, Section::Table(_))));
    }
}

#[test]
fn preview_renders_github_alerts() {
    for title in ["Note", "Tip", "Important", "Warning", "Caution"] {
        let marker = format!("[!{}]", title.to_ascii_uppercase());
        let md = format!("> {marker}\n> **本文**\n>\n> - `code`\n\nafter");
        let blocks = sections(&md);
        assert!(matches!(blocks.as_slice(), [Section::Alert(kind, body), Section::Markdown(after)]
            if alert_title(*kind) == title && body == "**本文**\n\n- `code`\n" && after.trim() == "after"));
        let html = HtmlTarget::Preview.render(&md);
        assert!(html.contains(&format!(
            "<div class=\"markdown-alert markdown-alert-{}\">",
            title.to_ascii_lowercase()
        )));
        assert!(html.contains(&format!("<p class=\"markdown-alert-title\">{title}</p>")));
        assert!(html.contains("<strong>本文</strong>"));
        assert!(html.contains("<li><code>code</code></li>"));
        assert!(html.contains("</div>\n<p>after</p>"));
        assert!(HtmlTarget::Clipboard.render(&md).contains(&marker));
    }
}

#[test]
fn preview_keeps_non_alert_quotes_and_code_literal() {
    let md = "> normal\n\n> [!OTHER]\n> text\n\n> [!NOTE] inline\n\n> > [!TIP]\n> > nested\n\n- > [!IMPORTANT]\n  > item\n\n```\n> [!WARNING]\n```\n\n`> [!CAUTION]`";
    let blocks = sections(md);
    let mut lines = Vec::new();
    for block in &blocks {
        let Section::Markdown(src) = block else { panic!("unexpected special block") };
        lines.extend(src.lines().filter(|line| !line.is_empty()));
    }
    assert!(lines.into_iter().eq(md.lines().filter(|line| !line.is_empty())));
    let html = HtmlTarget::Preview.render(md);
    assert!(!html.contains("markdown-alert"));
    assert_eq!(html.matches("<blockquote>").count(), 6);
    for marker in [
        "[!OTHER]",
        "[!NOTE] inline",
        "[!TIP]",
        "[!IMPORTANT]",
        "&gt; [!WARNING]",
        "&gt; [!CAUTION]",
    ] {
        assert!(html.contains(marker), "{html}");
    }
}

#[test]
fn preview_sanitizes_alert_contents() {
    let html = HtmlTarget::Preview.render(
        "> [!WARNING]\n> <div class='bad' onclick='x'><svg onload='x'></svg><a href='javascript:x'>link</a></div>",
    );
    assert!(html.contains("markdown-alert-warning"));
    assert!(html.contains("link"));
    for blocked in ["bad", "onclick", "svg", "onload", "javascript:"] {
        assert!(!html.contains(blocked));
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
    assert!(html.contains(
        "<ruby id=\"user-content-note\">猫<rt>ねこ</rt></ruby><br><strong>本文</strong>"
    ));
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
    let html = HtmlTarget::Preview
        .render("<input type='text'>\n\n- [x] done\n\n| right |\n| ---: |\n| 3 |");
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
    assert!(
        HtmlTarget::Clipboard
            .render(md)
            .contains("&lt;kbd&gt;Ctrl&lt;/kbd&gt;")
    );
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
