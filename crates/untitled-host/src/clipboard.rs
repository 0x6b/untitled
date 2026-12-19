use std::io::{Error, Result};

use arboard::Clipboard;
use htmd::{
    HtmlToMarkdown,
    options::{BulletListMarker, Options},
};
use pulldown_cmark::{Event, Parser, Tag};
use untitled_markdown::HtmlTarget;

#[derive(Default)]
pub struct RichClipboard(Option<Clipboard>);

impl RichClipboard {
    fn clipboard(&mut self) -> Result<&mut Clipboard> {
        // On Linux, the handle must outlive the copy so other apps can paste it.
        Ok(match &mut self.0 {
            Some(clipboard) => clipboard,
            slot @ None => slot.insert(Clipboard::new().map_err(Error::other)?),
        })
    }

    pub fn markdown(&mut self) -> Result<String> {
        let clipboard = self.clipboard()?;
        if let Ok(html) = clipboard.get().html()
            && let Ok(markdown) = to_markdown(&html)
            && !markdown.trim().is_empty()
        {
            return Ok(markdown);
        }
        clipboard.get_text().map_err(Error::other)
    }

    pub fn copy_text(&mut self, text: &str) -> Result<()> {
        self.clipboard()?.set_text(text).map_err(Error::other)
    }

    pub fn copy(&mut self, markdown: &str) -> Result<()> {
        let clipboard = self.clipboard()?;
        let html = HtmlTarget::Clipboard.render(markdown);
        clipboard
            .set_html(html.as_str(), Some(markdown))
            .map_err(Error::other)
    }
}

fn to_markdown(html: &str) -> Result<String> {
    let markdown = HtmlToMarkdown::builder()
        .options(Options {
            bullet_list_marker: BulletListMarker::Dash,
            ul_bullet_spacing: 1,
            ol_number_spacing: 1,
            bare_pre_as_code_block: true,
            ..Default::default()
        })
        .skip_tags(vec!["head", "style", "script"])
        .build()
        .convert(html)?;

    // Drop even the two spaces htmd emits for <br>, but keep code verbatim.
    let mut output = String::with_capacity(markdown.len());
    let mut start = 0;
    for (event, range) in Parser::new(&markdown).into_offset_iter() {
        if let Event::Start(Tag::CodeBlock(_)) = event {
            let line_start = markdown[..range.start].rfind('\n').map_or(0, |i| i + 1);
            push_trimmed(&mut output, &markdown[start..line_start]);
            output.push_str(&markdown[line_start..range.end]);
            start = range.end;
        }
    }
    push_trimmed(&mut output, &markdown[start..]);
    Ok(output)
}

fn push_trimmed(output: &mut String, text: &str) {
    for line in text.split_inclusive('\n') {
        output.push_str(line.trim_end());
        if line.ends_with('\n') {
            output.push('\n');
        }
    }
}

#[test]
fn trims_pasted_lines_without_collapsing_breaks_or_changing_code() {
    let html = "<p>確認<br><br>次へ</p><pre>  a  \n  \n  b</pre><p>後<br>続き</p>";
    assert_eq!(to_markdown(html).unwrap(), "確認\n\n次へ\n\n```\n  a  \n  \n  b\n```\n\n後\n続き");
}

#[test]
fn converts_formatted_chat_messages() {
    let html = r#"<style>p { color: red }</style><p><strong>確認</strong> <span>@猫</span></p>
        <ul><li><a href="https://example.org/doc">資料</a></li><li><code>cargo test</code></li></ul>
        <blockquote>返信</blockquote><pre>let x = 1;</pre>"#;
    assert_eq!(
        to_markdown(html).unwrap(),
        "**確認** @猫\n\n- [資料](https://example.org/doc)\n- `cargo test`\n\n> 返信\n\n```\nlet x = 1;\n```"
    );
}
