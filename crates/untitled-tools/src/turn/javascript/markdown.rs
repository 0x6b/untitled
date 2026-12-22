use pulldown_cmark::{Event, Options, Parser, Tag};
use serde_json::{Value, json};
use untitled_markdown::{front_matter_end, markdown_options};

macro_rules! kinds {
    ($name:ident { $($item:ident),+ }) => {
        #[derive(Clone, Copy, serde::Serialize)]
        enum $name { $($item),+ }
        impl $name {
            const NAMES: &'static [&'static str] = &[$(stringify!($item)),+];
            const DECLARATION: &'static str = concat!(
                "declare enum ", stringify!($name), " {\n",
                $("  ", stringify!($item), " = \"", stringify!($item), "\",\n",)+
                "}\n"
            );
        }
    };
}

kinds!(BlockType {
    Heading,
    Paragraph,
    BlockQuote,
    List,
    Item,
    CodeBlock,
    Table,
    TableHead,
    TableRow,
    TableCell,
    ThematicBreak,
    FrontMatter,
    FootnoteDefinition,
    HtmlBlock,
    Other
});
kinds!(SpanType {
    Text,
    Emphasis,
    Strong,
    Strikethrough,
    Code,
    Link,
    Image,
    SoftBreak,
    HardBreak,
    FootnoteReference,
    TaskListMarker,
    Html,
    Other
});

pub(super) fn types() -> Value {
    json!({"BlockType": BlockType::NAMES, "SpanType": SpanType::NAMES})
}

pub(super) fn reference() -> String {
    [BlockType::DECLARATION, SpanType::DECLARATION, include_str!("markdown.d.ts")].concat()
}

// Emit a flat stream so nesting never recurses through the Rust or JSON stack.
pub(super) fn parse(text: String) -> String {
    use {BlockType as B, SpanType as S};
    let block = |kind: B| (true, json!(kind));
    let span = |kind: S| (false, json!(kind));
    let base = front_matter_end(&text).unwrap_or(0);
    let mut rows = Vec::new();
    let mut offsets = Vec::new();
    if base > 0 {
        rows.push(json!([0, true, B::FrontMatter, 0, 0, 0]));
        offsets.extend([(0, 0, 3), (base, 0, 4)]);
    }
    let mut depth = 0;
    let parser = Parser::new_ext(&text[base..], markdown_options() | Options::ENABLE_FOOTNOTES);
    for (event, range) in parser.into_offset_iter() {
        if rows.len() >= 100_000 {
            return "null".into();
        }
        let mut level = 0;
        let start = matches!(event, Event::Start(_));
        let (is_block, name) = match event {
            Event::End(_) => {
                depth -= 1;
                continue;
            }
            Event::Start(tag) => match tag {
                Tag::Heading { level: n, .. } => {
                    level = n as u8;
                    block(B::Heading)
                }
                Tag::Paragraph => block(B::Paragraph),
                Tag::BlockQuote(_) => block(B::BlockQuote),
                Tag::List(_) => block(B::List),
                Tag::Item => block(B::Item),
                Tag::CodeBlock(_) => block(B::CodeBlock),
                Tag::HtmlBlock => block(B::HtmlBlock),
                Tag::Table(_) => block(B::Table),
                Tag::TableHead => block(B::TableHead),
                Tag::TableRow => block(B::TableRow),
                Tag::TableCell => block(B::TableCell),
                Tag::FootnoteDefinition(_) => block(B::FootnoteDefinition),
                Tag::Link { .. } => span(S::Link),
                Tag::Image { .. } => span(S::Image),
                Tag::Emphasis => span(S::Emphasis),
                Tag::Strong => span(S::Strong),
                Tag::Strikethrough => span(S::Strikethrough),
                _ => block(B::Other),
            },
            Event::Rule => block(B::ThematicBreak),
            Event::Text(_) => span(S::Text),
            Event::Code(_) => span(S::Code),
            Event::Html(_) | Event::InlineHtml(_) => span(S::Html),
            Event::SoftBreak => span(S::SoftBreak),
            Event::HardBreak => span(S::HardBreak),
            Event::FootnoteReference(_) => span(S::FootnoteReference),
            Event::TaskListMarker(_) => span(S::TaskListMarker),
            _ => span(S::Other),
        };
        let i = rows.len();
        offsets.extend([(base + range.start, i, 3), (base + range.end, i, 4)]);
        rows.push(json!([depth, is_block, name, 0, 0, level]));
        if start {
            depth += 1;
        }
    }
    offsets.sort_unstable();
    let (mut byte, mut units) = (0, 0);
    for (at, row, col) in offsets {
        units += text[byte..at].encode_utf16().count();
        rows[row][col] = json!(units);
        byte = at;
    }
    Value::Array(rows).to_string()
}
