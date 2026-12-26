use std::{
    cell::RefCell,
    collections::BTreeMap,
    mem::take,
    ops::{Index, Range},
    sync::LazyLock,
};

use toml::Table;
use tree_sitter::{InputEdit, Node, Parser, Tree};
use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};
use tree_sitter_md::INLINE_LANGUAGE;
use untitled_markdown::front_matter_end;

#[cfg(test)]
use crate::HighlightCache;

pub(super) fn parse_markdown(text: &str, previous: Option<&Tree>) -> Tree {
    thread_local! {
        static PARSER: RefCell<Parser> = {
            let mut parser = Parser::new();
            parser.set_language(&tree_sitter_md::LANGUAGE.into()).unwrap();
            RefCell::new(parser)
        };
    }
    PARSER.with_borrow_mut(|parser| parser.parse(text, previous).unwrap())
}

#[derive(Default)]
enum ParseState {
    #[default]
    Empty,
    Parsed(Tree),
    Edited(Tree),
}

#[derive(Default)]
pub struct MarkdownTree(ParseState);

impl MarkdownTree {
    /// Defer computing line and column offsets until a tree exists.
    pub fn edit(&mut self, edit: impl FnOnce() -> InputEdit) {
        match take(&mut self.0) {
            ParseState::Empty => (),
            ParseState::Parsed(mut tree) | ParseState::Edited(mut tree) => {
                tree.edit(&edit());
                self.0 = ParseState::Edited(tree);
            }
        }
    }

    pub fn tree(&mut self, text: &str) -> &Tree {
        let previous = match &self.0 {
            ParseState::Empty => None,
            ParseState::Edited(tree) => Some(tree),
            ParseState::Parsed(_) => return self.current(),
        };
        self.0 = ParseState::Parsed(parse_markdown(text, previous));
        self.current()
    }

    fn current(&self) -> &Tree {
        let ParseState::Parsed(tree) = &self.0 else { unreachable!() };
        tree
    }
}

#[derive(Clone, Copy, Default)]
pub struct Style {
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub bold: bool,
    pub strikethrough: bool,
    pub underline: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    Light,
    Dark,
    #[default]
    System,
}

impl Appearance {
    pub fn theme(self, system_dark: bool) -> &'static Theme {
        if self == Self::Dark || (self == Self::System && system_dark) { &DARK } else { &LIGHT }
    }
}

pub struct Theme {
    scopes: BTreeMap<String, Style>,
    pub syntax: Vec<Style>,
}

impl Index<&str> for Theme {
    type Output = Style;
    fn index(&self, scope: &str) -> &Style {
        &self.scopes[scope]
    }
}

static LIGHT: LazyLock<Theme> = LazyLock::new(|| load(false));
static DARK: LazyLock<Theme> = LazyLock::new(|| load(true));

fn load(dark: bool) -> Theme {
    let mut scopes = include_str!("../../../assets/themes/papercolor-light.toml")
        .parse::<Table>()
        .unwrap();
    let mut child = include_str!("../../../assets/themes/warpnine-odyssey.toml")
        .parse::<Table>()
        .unwrap();
    let mut palette = scopes.remove("palette").unwrap().as_table().unwrap().clone();
    palette.extend(child.remove("palette").unwrap().as_table().unwrap().clone());
    child.remove("inherits");
    scopes.extend(child);
    if dark {
        let mut overrides = include_str!("../../../assets/themes/warpnine-odyssey-dark.toml")
            .parse::<Table>()
            .unwrap();
        palette.extend(overrides.remove("palette").unwrap().as_table().unwrap().clone());
        for (name, value) in overrides {
            *scopes
                .get_mut(&name)
                .expect("dark scope must exist in the light theme") = value;
        }
    }
    let color = |name: &str| {
        let hex = palette.get(name).and_then(|v| v.as_str()).unwrap_or(name);
        u32::from_str_radix(hex.strip_prefix('#')?, 16).ok()
    };
    let scopes: BTreeMap<_, _> = scopes
        .into_iter()
        .map(|(name, s)| {
            let modifier = |m: &str| {
                s.get("modifiers")
                    .and_then(|v| v.as_array())
                    .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(m)))
            };
            (
                name,
                Style {
                    fg: s.as_str().or_else(|| s.get("fg")?.as_str()).and_then(color),
                    bg: s.get("bg").and_then(|v| v.as_str()).and_then(color),
                    bold: modifier("bold"),
                    strikethrough: modifier("crossed_out"),
                    underline: s
                        .get("underline")
                        .and_then(|u| u.get("style"))
                        .and_then(|v| v.as_str())
                        == Some("line"),
                },
            )
        })
        .collect();
    let mut syntax: Vec<_> = scopes.values().copied().collect();
    syntax.push(Style::default());
    Theme { scopes, syntax }
}

static GRAMMARS: LazyLock<BTreeMap<&str, HighlightConfiguration>> = LazyLock::new(|| {
    let names: Vec<_> = LIGHT.scopes.keys().collect();
    [
        (
            "json",
            tree_sitter_json::LANGUAGE,
            include_str!("../../../assets/queries/json.scm"),
            "",
        ),
        (
            "toml",
            tree_sitter_toml_ng::LANGUAGE,
            include_str!("../../../assets/queries/toml.scm"),
            "",
        ),
        (
            "yaml",
            tree_sitter_yaml::LANGUAGE,
            include_str!("../../../assets/queries/yaml.scm"),
            "",
        ),
        (
            "markdown",
            tree_sitter_md::LANGUAGE,
            include_str!("../../../assets/queries/markdown.scm"),
            r#"([(inline) (pipe_table_cell)] @injection.content (#set! injection.language "markdown_inline") (#set! injection.include-children))
               (fenced_code_block (info_string (language) @injection.language) (code_fence_content) @injection.content (#set! injection.include-children))"#,
        ),
        (
            "markdown_inline",
            INLINE_LANGUAGE,
            include_str!("../../../assets/queries/markdown.inline.scm"),
            "",
        ),
    ]
    .into_iter()
    .map(|(name, lang, h, i)| {
        let mut cfg = HighlightConfiguration::new(lang.into(), name, h, i, "").unwrap();
        cfg.configure(&names);
        (name, cfg)
    })
    .collect()
});

pub(super) const CHUNK: usize = 32 * 1024;

pub(super) fn highlight_window(
    text: &str,
    visible: &Range<usize>,
    mut parse: impl FnMut(&str) -> Tree,
) -> (Range<usize>, Option<Tree>) {
    if text.len() <= CHUNK {
        return (0..text.len(), None);
    }
    let mut start = 0;
    let mut size = CHUNK;
    while size < text.len() - start {
        let probe = start + size;
        let Some(newline) = text.as_bytes()[probe..].iter().position(|&b| b == b'\n') else {
            break;
        };
        let end = probe + newline + 1;
        let slice = &text[start..end];
        let tree = if end < visible.end { parse_markdown(slice, None) } else { parse(slice) };
        let boundary = restart_before_end(tree.root_node(), slice).map(|at| start + at);
        match boundary {
            Some(cut) if cut >= visible.end => return (start..cut, Some(tree)),
            Some(cut) if cut <= visible.start => {
                start = cut;
                size = CHUNK;
            }
            _ => size = (end - start).saturating_mul(2),
        }
    }
    (start..text.len(), None)
}

// Callers only descend through document/section, which carry no style.
// Blank lines inside a fence, list or quote are not restart points.
pub(super) fn restart(node: Node, text: &str) -> bool {
    let at = node.start_byte();
    matches!(node.kind(), "paragraph" | "atx_heading")
        && node.end_byte() < text.len()
        && (text[..at].ends_with("\n\n") || text[..at].ends_with("\n\r\n"))
        && !text[at..].starts_with(['+', '-'])
}

fn restart_before_end(parent: Node, text: &str) -> Option<usize> {
    let mut cursor = parent.walk();
    if !cursor.goto_last_child() {
        return None;
    }
    loop {
        let node = cursor.node();
        if restart(node, text) {
            return Some(node.start_byte());
        }
        if node.kind() == "section"
            && let Some(cut) = restart_before_end(node, text)
        {
            return Some(cut);
        }
        if !cursor.goto_previous_sibling() {
            return None;
        }
    }
}

pub fn highlight_scopes(text: &str, visible: Range<usize>) -> Vec<(Range<usize>, usize)> {
    highlight_file_scopes(text, visible, false)
}

pub(super) fn highlight_file_scopes(
    text: &str,
    visible: Range<usize>,
    json: bool,
) -> Vec<(Range<usize>, usize)> {
    if visible.is_empty() {
        return Vec::new();
    }
    if json {
        return scopes(text, visible, "json", 0..text.len());
    }
    with_front_matter(text, visible, |body, visible| {
        let (window, _) = highlight_window(body, &visible, |s| parse_markdown(s, None));
        scopes(body, visible, "markdown", window)
    })
}

pub(super) fn with_front_matter(
    text: &str,
    visible: Range<usize>,
    markdown: impl FnOnce(&str, Range<usize>) -> Vec<(Range<usize>, usize)>,
) -> Vec<(Range<usize>, usize)> {
    let Some(end) = front_matter_end(text) else {
        return markdown(text, visible);
    };
    let mut out = if visible.start < end {
        scopes(text, visible.clone(), "yaml", 0..end)
    } else {
        Vec::new()
    };
    if visible.end > end {
        let local = visible.start.saturating_sub(end)..visible.end - end;
        out.extend(
            markdown(&text[end..], local)
                .into_iter()
                .map(|(range, style)| (end + range.start..end + range.end, style)),
        );
    }
    out
}

pub(super) fn scopes(
    text: &str,
    visible: Range<usize>,
    grammar: &str,
    window: Range<usize>,
) -> Vec<(Range<usize>, usize)> {
    // tree-sitter-md otherwise swallows everything between two leading rules
    // as minus_metadata, even when the shared detector rejected it as YAML.
    let source = &text[window.clone()];
    let padded;
    let (source, offset) = if grammar == "markdown" && source.starts_with("---") {
        padded = format!("\n{source}");
        (padded.as_str(), 1)
    } else {
        (source, 0)
    };
    let mut highlighter = Highlighter::new();
    let events = highlighter
        .highlight(&GRAMMARS[grammar], source.as_bytes(), None, None, |name| GRAMMARS.get(name))
        .unwrap();
    let mut out = vec![];
    let mut stack = vec![LIGHT.scopes.len()];
    for event in events.flatten() {
        match event {
            HighlightEvent::HighlightStart(h) => stack.push(h.0),
            HighlightEvent::HighlightEnd => {
                stack.pop();
            }
            HighlightEvent::Source { start, end } => {
                let start = window.start + start.saturating_sub(offset);
                let end = window.start + end.saturating_sub(offset);
                if end > visible.start && start < visible.end {
                    out.push((
                        start.max(visible.start)..end.min(visible.end),
                        *stack.last().unwrap(),
                    ));
                }
                if end >= visible.end {
                    break;
                }
            }
        }
    }
    out
}

#[cfg(test)]
fn highlights(text: &str, visible: Range<usize>) -> Vec<(Range<usize>, Style)> {
    highlight_scopes(text, visible)
        .into_iter()
        .map(|(r, i)| (r, LIGHT.syntax[i]))
        .collect()
}

#[test]
fn front_matter_tracks_edits_without_swallowing_markdown() {
    let mut cache = HighlightCache::default();
    let body = "---\n\n# 本文\n\n---\n\n小見出し\n---\n";
    for (header, yaml) in [
        ("", false),
        ("---\ntitle: 春\ndraft: true\n---\n", true),
        ("---\ntitle: [\ndraft: true\n---\n", false),
        ("---\r\ntitle: 初夏\r\ndraft: true\r\n...\r\n", true),
        ("", false),
    ] {
        let text = format!("{header}{body}");
        let spans = cache.highlight(&text, 0..text.len(), false);
        let check = |at: usize, name: &str| {
            let expected = LIGHT.scopes.keys().position(|s| s == name).unwrap();
            let cached = spans.iter().find(|(range, _)| range.contains(&at)).unwrap().1;
            assert_eq!(cached, expected, "{text:?} at {at}: {name}");
            assert_eq!(highlight_scopes(&text, at..at + 1), [(at..at + 1, expected)]);
        };
        check(header.len(), "punctuation.special");
        check(text.find("本文").unwrap(), "markup.heading.1");
        check(text.find("小見出し").unwrap(), "markup.heading.2");
        check(0, "punctuation.special");
        if yaml {
            check(text.find("title").unwrap(), "variable.other.member");
            check(text.find(": ").unwrap() + 2, "string");
            check(text.find("true").unwrap(), "constant.builtin.boolean");
        } else if !header.is_empty() {
            check(text.find("title").unwrap(), "markup.heading.2");
        }
    }
}

#[test]
fn bundled_queries_color_real_tokens() {
    for (source, token, fg) in [
        ("# 日本語\n\n`code`", "code", 0x4c6b24),
        ("```json\n{\"日本語\": true}\n```", "true", 0x008700),
        ("```json\n[\"sample\"]\n```", "sample", 0x5f8700),
        ("```json\n{\"key\": [1, 2]}\n```", ":", 0x62606a),
        ("```toml\n[editor]\nname = 'untitled'\n```", "editor", 0xb3238c),
        ("```toml\nname = 'untitled'\n```", "=", 0x245cb5),
    ] {
        let at = source.find(token).unwrap();
        let scope = highlight_scopes(source, at..at + token.len())
            .into_iter()
            .find(|(r, _)| r.contains(&at))
            .unwrap()
            .1;
        assert_ne!(DARK.syntax[scope].fg, Some(fg));
        assert!(DARK.syntax[scope].fg.is_some());
        let spans = highlights(source, at..at + token.len());
        assert_eq!(
            spans.iter().find(|(r, _)| r.contains(&at)).and_then(|(_, s)| s.fg),
            Some(fg),
            "{source}"
        );
    }
}

#[test]
fn markdown_tasks_emphasize_unfinished_markers() {
    let text = "- [ ] todo\n- [x] done\n";
    let spans = highlight_scopes(text, 0..text.len());
    for (theme, accent, neutral) in
        [(Appearance::Light, 0x005f73, 0x62606a), (Appearance::Dark, 0x83bed7, 0x8fa1b4)]
    {
        for (token, fg, bold) in
            [("-", accent, false), ("[ ]", accent, true), ("[x]", neutral, false)]
        {
            let at = text.find(token).unwrap();
            let (_, scope) = spans.iter().find(|(r, _)| r.contains(&at)).unwrap();
            let style = theme.theme(false).syntax[*scope];
            assert_eq!((style.fg, style.bold), (Some(fg), bold), "{theme:?}: {token}");
        }
    }
}

#[test]
fn scrolled_view_keeps_the_enclosing_fence() {
    let text = format!(
        "{}\n```json\n[{}true]\n```\n\n**outside**\n\n{}",
        "日本語の段落\n\n".repeat(40),
        format!("\"{}\",\n\n", "# not a heading".repeat(60)).repeat(40),
        "after\n\n".repeat(100)
    );
    let at = text.find("true").unwrap();
    let spans = highlights(&text, at + 1..at + 3);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].0, at + 1..at + 3);
    assert_eq!(spans[0].1.fg, Some(0x008700));
    let at = text.find("outside").unwrap();
    assert!(highlights(&text, at..at + 7)[0].1.bold);
}

#[test]
fn markdown_emphasis_and_link_styles() {
    let text = "**strong** *plain* ~~取消~~ [link](https://example.org)";
    let spans = highlight_scopes(text, 0..text.len());
    for theme in [Appearance::Light.theme(false), Appearance::Dark.theme(false)] {
        let at = |token: &str| {
            let (_, scope) = spans
                .iter()
                .find(|(r, _)| r.contains(&text.find(token).unwrap()))
                .unwrap();
            theme.syntax[*scope]
        };
        assert!(at("strong").bold);
        assert!(!at("plain").bold && !at("plain").underline && !at("plain").strikethrough);
        assert!(at("取消").strikethrough);
        assert!(!at("~~").strikethrough);
        assert!(at("https").underline);
        assert!(!at("link").underline);
    }
}
