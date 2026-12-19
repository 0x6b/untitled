use std::{
    borrow::Cow,
    collections::HashSet,
    env::current_dir,
    io::{Error, ErrorKind, Result},
    path::{Path, PathBuf},
};

use helix_core::{Rope, Selection};
use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use url::Url;

use super::{Editor, named::Outcome, session::Session};

pub(super) fn paste_destination(
    text: &str,
    doc: &Rope,
    sel: &Selection,
    url: &str,
) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || rest.starts_with('/')
        || url.contains(['<', '>', '\\'])
        || url.contains(char::is_whitespace)
        || url.contains(char::is_control)
        || Url::parse(url).is_err()
    {
        return None;
    }
    let ranges: Vec<_> = sel
        .iter()
        .map(|r| doc.char_to_byte(r.from())..doc.char_to_byte(r.to()))
        .collect();
    for range in &ranges {
        let label = &text[range.clone()];
        if label.trim().is_empty()
            || label.contains(['\n', '\r', '[', ']', '\\'])
            || text[..range.start].ends_with('!')
        {
            return None;
        }
    }
    for (event, span) in Parser::new(text).into_offset_iter() {
        if matches!(
            event,
            Event::Code(_) | Event::Start(Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. })
        ) && ranges.iter().any(|r| r.start < span.end && span.start < r.end)
        {
            return None;
        }
    }
    Some(if url.contains(['(', ')']) { format!("<{url}>") } else { url.to_owned() })
}

fn heading_at(text: &str, fragment: &str) -> Option<usize> {
    let mut heading = None;
    let mut title = String::new();
    let mut used = HashSet::new();
    for (event, range) in Parser::new(text).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                heading = Some(range.start);
                title.clear();
            }
            Event::Text(text) | Event::Code(text) if heading.is_some() => title.push_str(&text),
            Event::SoftBreak | Event::HardBreak if heading.is_some() => title.push(' '),
            Event::End(TagEnd::Heading(_)) => {
                let at = heading.take().unwrap();
                let base: String = title
                    .trim()
                    .chars()
                    .flat_map(char::to_lowercase)
                    .filter_map(|c| {
                        if c.is_whitespace() {
                            Some('-')
                        } else if c.is_alphanumeric() || c == '-' || c == '_' {
                            Some(c)
                        } else {
                            None
                        }
                    })
                    .collect();
                let mut slug = base.clone();
                for i in 1.. {
                    if used.insert(slug.clone()) {
                        break;
                    }
                    slug = format!("{base}-{i}");
                }
                if slug == fragment {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

enum Target {
    Here(String),
    Text(PathBuf, Option<String>),
    External(String),
    Attachment(PathBuf),
}

fn parse_target(raw: &str, source: &Path) -> Result<Target> {
    if raw.starts_with("//") {
        return Ok(Target::External(format!("https:{raw}")));
    }
    if !Path::new(raw).is_absolute()
        && let Some((scheme, _)) = raw.split_once(':')
        && scheme.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return if ["http", "https", "mailto"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
        {
            Ok(Target::External(raw.to_owned()))
        } else {
            Err(Error::new(ErrorKind::Unsupported, format!("Unsupported link scheme: {scheme}")))
        };
    }
    let (path, fragment) = raw.split_once('#').map_or((raw, None), |(p, f)| (p, Some(f)));
    let decode = |s: &str| {
        percent_decode_str(s)
            .decode_utf8()
            .map(Cow::into_owned)
            .map_err(Error::other)
    };
    let fragment = fragment.filter(|f| !f.is_empty()).map(decode).transpose()?;
    if path.is_empty() {
        return Ok(Target::Here(fragment.unwrap_or_default()));
    }
    let path = PathBuf::from(decode(path)?);
    let path = if path.is_absolute() {
        path
    } else if let Some(parent) = source.parent().filter(|p| p.is_absolute()) {
        parent.join(path)
    } else {
        current_dir()?.join(path)
    };
    Ok(
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["md", "txt"].iter().any(|ext| e.eq_ignore_ascii_case(ext)))
        {
            Target::Text(path, fragment)
        } else {
            Target::Attachment(path)
        },
    )
}

impl Editor {
    pub fn code_at_cursor(&self) -> Option<String> {
        let mut events = Parser::new(&self.buffer.text).into_offset_iter();
        events.find(|(event, range)| {
            matches!(event, Event::Start(Tag::CodeBlock(_))) && range.contains(&self.buffer.head())
        })?;
        let mut code = String::new();
        for (event, _) in events {
            match event {
                Event::Text(text) => code.push_str(&text),
                Event::End(TagEnd::CodeBlock) => break,
                _ => (),
            }
        }
        Some(code)
    }

    /// Return the innermost destination before path resolution, and whether it's an image.
    pub fn link_at(&self, byte: usize) -> Option<(String, bool)> {
        Parser::new(&self.buffer.text)
            .into_offset_iter()
            .filter(|(_, range)| range.contains(&byte))
            .filter_map(|(event, range)| match event {
                Event::Start(Tag::Link { dest_url, .. }) => Some((range.len(), dest_url, false)),
                Event::Start(Tag::Image { dest_url, .. }) => Some((range.len(), dest_url, true)),
                _ => None,
            })
            .min_by_key(|(len, ..)| *len)
            .map(|(_, url, image)| (url.into_string(), image))
    }

    fn jump_to_fragment(&mut self, fragment: &str) -> Result<()> {
        let text = &self.buffer.text;
        let byte = if fragment.is_empty() {
            0
        } else {
            heading_at(text, fragment).ok_or_else(|| {
                Error::new(ErrorKind::NotFound, format!("Heading not found: #{fragment}"))
            })?
        };
        let doc = self.buffer.document();
        let pos = doc.byte_to_char(byte);
        self.buffer.set_selection(&doc, Selection::single(pos, pos));
        Ok(())
    }
}

impl Session {
    pub(super) fn open_link(&mut self) -> Result<Outcome> {
        let byte = self.active().buffer.head;
        self.open_link_at(byte)
    }

    pub fn open_link_at(&mut self, byte: usize) -> Result<Outcome> {
        let active = self.active();
        let (raw, _) = active
            .link_at(byte)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "No link under cursor"))?;
        self.open_destination(&raw)
    }

    pub fn open_destination(&mut self, raw: &str) -> Result<Outcome> {
        let active = self.active();
        match parse_target(raw, &active.path)? {
            Target::Here(fragment) => active.jump_to_fragment(&fragment).map(|()| Outcome::Done),
            Target::Text(path, fragment) => {
                let path = path.canonicalize()?;
                if !path.is_file() {
                    return Err(Error::new(
                        ErrorKind::InvalidInput,
                        "Link does not point to a file",
                    ));
                }
                self.add(Some(path))?;
                if let Some(fragment) = fragment {
                    self.active().jump_to_fragment(&fragment)?;
                }
                Ok(Outcome::Done)
            }
            Target::External(url) => Ok(Outcome::OpenExternal(url.into())),
            Target::Attachment(path) => {
                Ok(Outcome::OpenExternal(path.canonicalize()?.into_os_string()))
            }
        }
    }
}

#[test]
fn copy_code_uses_only_the_block_under_the_cursor() {
    let text = "```\nfirst\n```\n\ntext\n\n```rs\n  猫\ndog\n```\n";
    let mut e = Editor::from_text(text.into());
    for (needle, code) in [("text", None), ("猫", Some("  猫\ndog\n"))] {
        let at = text.find(needle).unwrap();
        e.set_external_selection(at..at);
        assert_eq!(e.code_at_cursor().as_deref(), code);
    }
}

#[test]
fn link_target_routing_distinguishes_attachments_from_text_and_urls() -> Result<()> {
    use tempfile::tempdir;

    let dir = tempdir()?;
    let source = dir.path().join("source.md");
    let text = "![Diagram][ref]\n\n`[not](bad.md)`\n\n[ref]: assets/diagram%20v2.svg";
    let e = Editor::from_text(text.into());
    let (raw, image) = e.link_at(4).unwrap();
    assert!(image);
    assert_eq!(raw, "assets/diagram%20v2.svg");
    assert!(
        matches!(parse_target(&raw, &source)?, Target::Attachment(path) if path == dir.path().join("assets/diagram v2.svg"))
    );
    assert_eq!(e.link_at(text.find("not").unwrap()), None);
    assert!(matches!(parse_target("https://example.com/story.md", &source)?, Target::External(_)));
    assert!(parse_target("javascript:alert(1)", &source).is_err());
    Ok(())
}
