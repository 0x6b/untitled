//! Addresses shared by the editor, search and Ed. Resolving an address still
//! requires the caller's usual document access checks.
use std::{
    fmt,
    fmt::{Display, Formatter},
    io,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    str::FromStr,
};

use blake3::hash;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};
use unicode_segmentation::UnicodeSegmentation;
use url::Url;
use uuid::Uuid;

/// Label a whole tab or a location on a one-based line, before Markdown escaping.
pub fn document_label(file_name: Option<&str>, text: &str, line: Option<usize>) -> String {
    if let (Some(name), None) = (file_name, line) {
        return name.to_owned();
    }
    let end = line.map_or(0, |n| text.split_inclusive('\n').take(n).map(str::len).sum());
    let mut title = None;
    let mut nearest = None;
    let mut first = None;
    let mut events = Parser::new(text).into_offset_iter();
    while let Some((event, span)) = events.next() {
        if span.start >= end && (file_name.is_some() || title.is_some()) {
            break;
        }
        let Event::Start(Tag::Heading { level, .. }) = event else { continue };
        let mut heading = String::new();
        for (part, _) in events.by_ref() {
            match part {
                Event::End(TagEnd::Heading(_)) => break,
                Event::Text(s) | Event::Code(s) => heading.push_str(&s),
                Event::SoftBreak | Event::HardBreak => heading.push(' '),
                _ => {}
            }
        }
        let heading = heading.trim();
        if heading.is_empty() {
            continue;
        }
        if file_name.is_none() && title.is_none() {
            if level == HeadingLevel::H1 {
                title = Some(heading.to_owned());
            } else if first.is_none() {
                first = Some(heading.to_owned());
            }
        }
        if span.start < end {
            nearest = Some(heading.to_owned());
        }
    }
    match (file_name.or(title.as_deref()), nearest) {
        (Some(name), Some(section)) if file_name.is_some() || name != section => {
            format!("{name} › {section}")
        }
        (Some(name), _) => name.to_owned(),
        (None, Some(section)) => section,
        (None, None) => first.unwrap_or_else(|| {
            let line = text
                .lines()
                .map(str::trim)
                .find(|s| !s.is_empty())
                .unwrap_or("scratch");
            let mut graphemes = line.grapheme_indices(true);
            let Some((limit, next)) = graphemes.nth(35) else { return line.to_owned() };
            if graphemes.next().is_none() {
                return line.to_owned();
            }
            let cut = if next.starts_with(char::is_whitespace) {
                limit
            } else {
                line[..limit]
                    .rfind(char::is_whitespace)
                    .filter(|&i| i > limit / 2)
                    .unwrap_or(limit)
            };
            format!("{}…", line[..cut].trim_end())
        }),
    }
}

/// Append a Markdown block quote to an already formatted link.
pub fn quoted(link: &str, selection: &str) -> String {
    let mut result = link.to_owned();
    if !selection.is_empty() {
        result.push('\n');
        for line in selection.lines() {
            result.push_str("\n>");
            if !line.is_empty() {
                result.push(' ');
                result.push_str(line);
            }
        }
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevisionRef {
    Local(i64),
    Uuid(Uuid),
}

impl RevisionRef {
    pub fn resolve(self, db: &Path, document: &str) -> io::Result<i64> {
        match self {
            Self::Local(id) => Ok(id),
            Self::Uuid(uuid) => untitled_store::revision_id(db, document, uuid),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Uri {
    Doc(String, Option<RevisionRef>),
    File(PathBuf),
    Project(String, PathBuf),
    /// Message positions are zero-based internally, one-based in links.
    Chat(i64, Option<usize>),
    /// Inclusive one-based lines of a document or file.
    Lines(Box<Uri>, usize, usize),
}

impl Uri {
    // Ed can cite a project file without including the user's home directory.
    pub fn project_key(root: &Path) -> String {
        hash(root.as_os_str().as_encoded_bytes()).to_hex()[..24].to_owned()
    }

    pub fn project(root: &Path, relative: &Path) -> Self {
        Self::Project(Self::project_key(root), relative.to_owned())
    }

    pub fn markdown(&self, label: &str) -> String {
        let mut escaped = String::new();
        for c in label.chars() {
            if matches!(c, '\\' | '[' | ']' | '*' | '`' | '<' | '>') {
                escaped.push('\\');
            }
            escaped.push(if c.is_control() { ' ' } else { c });
        }
        format!("[{escaped}]({self})")
    }
}

impl Display for Uri {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Doc(id, rev) => {
                write!(f, "untitled://doc/{id}")?;
                match rev {
                    Some(RevisionRef::Local(n)) => write!(f, "/rev/{n}")?,
                    Some(RevisionRef::Uuid(uuid)) => write!(f, "/rev/{uuid}")?,
                    None => {}
                }
            }
            Self::Project(key, path) => {
                const ENCODE: &AsciiSet =
                    &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'/');
                write!(
                    f,
                    "untitled://project/{key}/{}",
                    utf8_percent_encode(&path.to_string_lossy(), ENCODE)
                )?;
            }
            Self::File(path) => {
                let url = Url::from_file_path(path).map_err(|()| fmt::Error)?;
                f.write_str(&url.as_str().replace('(', "%28").replace(')', "%29"))?;
            }
            Self::Chat(id, position) => {
                write!(f, "untitled://chat/{id}")?;
                if let Some(p) = position {
                    write!(f, "/msg/{}", p + 1)?;
                }
            }
            Self::Lines(base, first, last) => {
                write!(f, "{base}#L{first}")?;
                if first != last {
                    write!(f, "-L{last}")?;
                }
            }
        }
        Ok(())
    }
}

fn invalid() -> io::Error {
    io::Error::new(ErrorKind::InvalidInput, "Invalid untitled or local file URI")
}

impl FromStr for Uri {
    type Err = io::Error;

    fn from_str(raw: &str) -> io::Result<Self> {
        let (base, lines) = raw.split_once('#').map_or((raw, None), |(b, l)| (b, Some(l)));
        let number = |s: &str| s.parse::<i64>().ok().filter(|n| *n > 0).ok_or_else(invalid);
        let target = if let Some(path) = base.strip_prefix("untitled://project/") {
            let (key, relative) = path.split_once('/').ok_or_else(invalid)?;
            let relative = percent_decode_str(relative).decode_utf8().map_err(|_| invalid())?;
            let path = Path::new(relative.as_ref());
            if key.len() != 24
                || !key.bytes().all(|b| b.is_ascii_hexdigit())
                || relative.is_empty()
                || !path.components().all(|c| matches!(c, Component::Normal(_)))
            {
                return Err(invalid());
            }
            Self::Project(key.into(), path.to_owned())
        } else if let Some(path) = base.strip_prefix("untitled://") {
            match path.split('/').collect::<Vec<_>>().as_slice() {
                ["doc", id] | ["doc", id, "rev", _] => {
                    let id = Uuid::parse_str(id).map_err(|_| invalid())?;
                    let rev = match path.split_once("/rev/") {
                        None => None,
                        Some((_, n)) if n.contains('-') => {
                            let uuid = Uuid::parse_str(n).map_err(|_| invalid())?;
                            if uuid.get_version_num() != 7
                                || uuid.get_variant() != uuid::Variant::RFC4122
                            {
                                return Err(invalid());
                            }
                            Some(RevisionRef::Uuid(uuid))
                        }
                        Some((_, n)) => Some(RevisionRef::Local(number(n)?)),
                    };
                    Self::Doc(id.to_string(), rev)
                }
                ["chat", id] if lines.is_none() => Self::Chat(number(id)?, None),
                ["chat", id, "msg", n] if lines.is_none() => {
                    let pos = usize::try_from(number(n)? - 1).map_err(|_| invalid())?;
                    Self::Chat(number(id)?, Some(pos))
                }
                _ => return Err(invalid()),
            }
        } else if base.starts_with("file:///") {
            let url = Url::parse(base).map_err(|_| invalid())?;
            if url.query().is_some() || url.host().is_some() || url.path().starts_with("//") {
                return Err(invalid());
            }
            Self::File(url.to_file_path().map_err(|()| invalid())?)
        } else {
            return Err(invalid());
        };
        let Some(lines) = lines else {
            return Ok(target);
        };
        let line = |s: &str| {
            usize::try_from(number(s.strip_prefix('L').ok_or_else(invalid)?)?)
                .map_err(|_| invalid())
        };
        let (a, b) = lines.split_once('-').unwrap_or((lines, lines));
        let (a, b) = (line(a)?, line(b)?);
        if a > b {
            return Err(invalid());
        }
        Ok(Self::Lines(Box::new(target), a, b))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::env::current_dir;

    use super::*;

    #[test]
    fn labels_use_markdown_headings_through_the_requested_line() {
        let text = "intro\r\n# Title\r\n## **Section** `one`\r\n```\r\n# fake\r\n```\r\n## Next";
        let file = Some("notes.md");
        assert_eq!(document_label(file, text, None), "notes.md");
        assert_eq!(document_label(file, text, Some(1)), "notes.md");
        assert_eq!(document_label(file, text, Some(3)), "notes.md › Section one");
        assert_eq!(document_label(None, text, None), "Title");
        assert_eq!(document_label(None, text, Some(2)), "Title");
        assert_eq!(document_label(None, text, Some(6)), "Title › Section one");
        assert_eq!(document_label(None, "Section\n---", Some(1)), "Section");
    }

    #[test]
    fn scratch_fallback_keeps_graphemes_intact() {
        assert_eq!(document_label(None, " \n\t", None), "scratch");
        assert_eq!(document_label(None, "\n  first  \nsecond", None), "first");
        assert_eq!(
            document_label(None, "A short note about the upcoming meeting", None),
            "A short note about the upcoming…"
        );
        let cluster = "👩‍💻";
        assert_eq!(document_label(None, &cluster.repeat(36), None), cluster.repeat(36));
        assert_eq!(
            document_label(None, &cluster.repeat(37), None),
            format!("{}…", cluster.repeat(35))
        );
    }

    #[test]
    fn quotes_preserve_blank_lines_without_adding_a_trailing_line() {
        let link = Uri::Chat(1, None).markdown("[scratch]");
        assert_eq!(quoted(&link, ""), r"[\[scratch\]](untitled://chat/1)");
        assert_eq!(quoted(&link, "a\r\n\r\n b\r\n"), format!("{link}\n\n> a\n>\n>  b"));
    }

    #[test]
    fn addresses_round_trip() {
        let file = current_dir().unwrap().join("草 稿(#1).md");
        for uri in [
            Uri::Chat(9, Some(0)),
            Uri::Chat(1, None),
            Uri::project(Path::new("Novel"), Path::new("drafts/草 稿(#1).md")),
            Uri::Lines(Box::new(Uri::File(file)), 3, 7),
            Uri::Doc(Uuid::new_v4().to_string(), Some(RevisionRef::Local(23))),
            Uri::Doc(Uuid::new_v4().to_string(), Some(RevisionRef::Uuid(Uuid::now_v7()))),
        ] {
            assert_eq!(uri.to_string().parse::<Uri>().unwrap(), uri);
        }
        assert_eq!(Uri::Chat(9, Some(0)).to_string(), "untitled://chat/9/msg/1");
        for bad in [
            "untitled://chat/1/msg/0",
            "untitled://doc/../rev/1",
            "file://host/doc",
            "file:///a#L3-L2",
            "untitled://chat/2#L1",
            "untitled://project/123456789012345678901234/%2e%2e/private",
        ] {
            assert!(bad.parse::<Uri>().is_err());
        }
    }
}
