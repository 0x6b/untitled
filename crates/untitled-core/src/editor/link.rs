#[cfg(test)]
use std::fs::write;
use std::{
    borrow::Cow,
    collections::HashSet,
    env::current_dir,
    io::{Error, ErrorKind, Result},
    path::{Path, PathBuf, absolute},
};

use helix_core::{Rope, Selection};
use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use untitled_store::{checkpoint, revision_uuid};
use url::Url;

use super::{
    Editor, InputState, InsertState,
    archive::check_editor,
    named::Outcome,
    owner::valid_path,
    revision_sqlite::decode_editor,
    session::{Session, WorkspaceId},
};
#[cfg(test)]
use crate::test_support::tempdir;
use crate::uri::{RevisionRef, Uri, document_label, quoted};

pub(super) fn paste_destination(
    text: &str,
    doc: &Rope,
    sel: &Selection,
    url: &str,
) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !((scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        && !rest.starts_with('/')
        || url.parse::<Uri>().is_ok())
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
    pub fn document_uri(&self) -> Option<Uri> {
        check_editor(self).ok()?;
        self.persistent_document_id()
            .map(|id| Uri::Doc(id.to_owned(), None))
            .or_else(|| self.path.is_absolute().then(|| Uri::File(self.path.clone())))
    }

    pub fn can_permalink(&self) -> bool {
        self.buffer.journal.as_ref().is_some_and(|j| j.current > 0) && check_editor(self).is_ok()
    }

    fn markdown_link(&self, base: Uri, selection: bool) -> String {
        let name = self.path.file_name().map(|name| name.to_string_lossy());
        let text = self.buffer.text();
        if !selection {
            return base.markdown(&document_label(name.as_deref(), text, None));
        }
        let range = self.external_selection();
        let doc = self.buffer.document();
        let first = doc.byte_to_line(range.start) + 1;
        let last = doc.byte_to_line(range.end.saturating_sub(1).max(range.start)) + 1;
        let label = document_label(name.as_deref(), text, Some(first));
        let link = Uri::Lines(Box::new(base), first, last).markdown(&label);
        quoted(&link, &text[range])
    }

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
            .or_else(|| {
                let text = self.buffer.text.as_str();
                let start = text
                    .get(..byte)?
                    .rfind(char::is_whitespace)
                    .map_or(0, |i| i + text[i..].chars().next().unwrap().len_utf8());
                let raw = text[start..].split_whitespace().next()?;
                (byte <= start + raw.len() && raw.parse::<Uri>().is_ok())
                    .then(|| (raw.to_owned(), false))
            })
    }

    pub(super) fn jump_to_fragment(&mut self, fragment: &str) -> Result<()> {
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
    pub(super) fn tab_uri(&mut self, index: usize, permanent: bool) -> Result<Uri> {
        let ed = self.all_tabs().nth(index).ok_or_else(|| Error::other("Tab closed"))?;
        let uri = ed
            .document_uri()
            .ok_or_else(|| Error::other("No local link for this tab"))?;
        if !permanent {
            return Ok(uri);
        }
        let Uri::Doc(id, _) = uri else { return Err(Error::other("No revision history")) };
        let revision = ed.buffer.journal.as_ref().unwrap().current;
        if revision == 0 {
            return Err(Error::other("No revision to link yet"));
        }
        // Persist before ending the group: a failed write must not split Undo.
        let db = self.sqlite_history.as_deref().unwrap();
        self.persist(db)?;
        let uuid = revision_uuid(db, &id, revision)?;
        let ed = self.all_tabs_mut().nth(index).unwrap();
        if let InputState::Insert(state @ InsertState::Grouped) = &mut ed.input {
            *state = InsertState::Fresh;
        }
        Ok(Uri::Doc(id, Some(RevisionRef::Uuid(uuid))))
    }

    fn project_link(project: &str, path: &Path) -> Result<String> {
        let key = project.get(..24).ok_or_else(|| Error::other("Invalid project ID"))?;
        let name = path.file_name().ok_or_else(|| Error::other("No file selected"))?;
        Ok(Uri::Project(key.into(), path.to_owned()).markdown(&name.to_string_lossy()))
    }

    pub fn copy_link(&mut self, index: usize, selection: bool, permanent: bool) -> Result<String> {
        if !permanent
            && !selection
            && let WorkspaceId::Remote { project, .. } = self.workspace_id()
            && let Some(path) = self.tabs.get(index).and_then(Editor::remote_file_path)
        {
            return Self::project_link(project, Path::new(path));
        }
        let uri = self.tab_uri(index, permanent)?;
        Ok(self.all_tabs().nth(index).unwrap().markdown_link(uri, selection))
    }

    pub fn link_file(&mut self, path: &Path, permanent: bool) -> Result<String> {
        if let WorkspaceId::Remote { project, .. } = self.workspace_id() {
            let relative = path.to_str().ok_or_else(|| Error::other("Expected a UTF-8 path"))?;
            if !valid_path(relative) {
                return Err(Error::other("Expected a project-relative Markdown file"));
            }
            if permanent {
                let index = self
                    .tabs
                    .iter()
                    .position(|ed| ed.remote_file_path() == Some(relative))
                    .ok_or_else(|| Error::other("Open the file first to create a permalink"))?;
                return self.copy_link(index, false, true);
            }
            return Self::project_link(project, path);
        }
        let index = self.all_tabs().position(|ed| ed.path == path);
        if let Some(index) = index {
            return self.copy_link(index, false, permanent);
        }
        if permanent {
            return Err(Error::other("Open the file first to create a permalink"));
        }
        let name = path.file_name().ok_or_else(|| Error::other("No file selected"))?;
        Ok(Uri::File(absolute(path)?).markdown(&name.to_string_lossy()))
    }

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
        if self.active().remote.is_some() {
            // Never interpret an owner's paths or file URIs on this machine.
            if raw.starts_with("untitled:") {
                let uri = raw.parse()?;
                match match &uri {
                    Uri::Lines(base, ..) => base.as_ref(),
                    other => other,
                } {
                    Uri::Project(..) => return self.open_uri(uri),
                    Uri::Doc(id, _)
                        if self.tabs.iter().any(|e| {
                            e.persistent_document_id() == Some(id) && e.remote_file_path().is_some()
                        }) || self
                            .closed_remote
                            .get(id)
                            .is_some_and(|(workspace, _)| workspace == self.workspace_id()) =>
                    {
                        return self.open_uri(uri);
                    }
                    _ => return Err(Error::other("Link outside the current project")),
                }
            }
            if raw.starts_with("//")
                || raw.split_once(':').is_some_and(|(s, _)| {
                    ["http", "https", "mailto"]
                        .iter()
                        .any(|scheme| s.eq_ignore_ascii_case(scheme))
                })
            {
                let url = if raw.starts_with("//") { format!("https:{raw}") } else { raw.into() };
                return Ok(Outcome::OpenExternal(url.into()));
            }
            self.remote_link(raw)?;
            return Ok(Outcome::Done);
        }
        if raw.starts_with("untitled:") || raw.starts_with("file:") {
            return self.open_uri(raw.parse()?);
        }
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

    pub(super) fn open_uri(&mut self, uri: Uri) -> Result<Outcome> {
        let (base, lines) = match uri {
            Uri::Lines(base, a, b) => (*base, Some((a, b))),
            base => (base, None),
        };
        match base {
            Uri::Doc(id, None) => {
                self.follow_document(&id)?;
                self.open_archived(&id)?;
            }
            Uri::Doc(id, Some(rev)) => {
                let db = self
                    .sqlite_history
                    .as_deref()
                    .ok_or_else(|| Error::other("No history"))?;
                let state = checkpoint(db, &id)?.state;
                check_editor(&decode_editor(&state)?)?;
                let text = super::archive::read(db, &id, rev.resolve(db, &id)?)?;
                self.prepare_scratch();
                self.add(None)?;
                self.active().replace_with_origin(0, 0, &text, None);
            }
            Uri::Project(key, relative) => {
                if let WorkspaceId::Remote { project, .. } = self.workspace_id() {
                    if !project.starts_with(&key) {
                        return Err(Error::other("Expected a file in the current project"));
                    }
                    self.open_project_link(&relative.to_string_lossy(), lines)?;
                    return Ok(Outcome::Done);
                }
                let root = self
                    .project_root()
                    .filter(|root| Uri::project_key(root) == key)
                    .ok_or_else(|| Error::other("Open the original project first"))?;
                let path = root.join(relative).canonicalize()?;
                if !path.starts_with(root) || !path.is_file() {
                    return Err(Error::other("Linked project file unavailable"));
                }
                self.add(Some(path))?;
            }
            Uri::File(path) => {
                if !path.is_file() {
                    return Err(Error::other("Linked file not found"));
                }
                self.add(Some(path))?;
            }
            Uri::Chat(id, pos) => return Ok(Outcome::OpenChat(id, pos)),
            Uri::Lines(..) => unreachable!(),
        }
        if let Some((first, last)) = lines {
            self.active().select_linked_lines(first, last)?;
        }
        Ok(Outcome::Done)
    }
}

impl Editor {
    pub(super) fn select_linked_lines(&mut self, first: usize, last: usize) -> Result<()> {
        let doc = self.buffer.document();
        if last > doc.len_lines() {
            return Err(Error::other("Linked line no longer exists"));
        }
        let start = doc.line_to_char(first - 1);
        let end = if first == last { start } else { doc.line_to_char(last) };
        self.buffer.set_selection(&doc, Selection::single(start, end));
        Ok(())
    }
}

#[test]
fn permalink_seals_only_the_target_group_and_survives_later_edits() -> Result<()> {
    use super::{Mode, archive};
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::open_locked(&db, vec![], |_| {})?;
    let index = s.panes.active();
    assert!(s.copy_link(index, false, true).is_err());
    let ed = s.active();
    ed.set_mode(Mode::Insert);
    ed.replace(0, 0, "# 旅\n## 雨\n朝");
    let id = ed.persistent_document_id().unwrap().to_owned();
    let late = s.prepare_sqlite_checkpoint(&db)?;
    let latest = s.copy_link(index, false, false)?;
    assert_eq!(latest, format!("[旅](untitled://doc/{id})"));
    let end = s.active().buffer.text().len();
    s.active().replace(end, end, "日");
    let pinned = s.copy_link(index, false, true)?;
    let uuid = s.active().buffer.undo.back().unwrap().uuid;
    assert_eq!(pinned, format!("[旅](untitled://doc/{id}/rev/{uuid})"));
    late()?;
    assert_eq!(archive::read(&db, &id, 1)?, "# 旅\n## 雨\n朝日");
    let end = s.active().buffer.text().len();
    s.active().replace(end, end, "。");
    s.persist(&db)?;
    assert_eq!(archive::read(&db, &id, 1)?, "# 旅\n## 雨\n朝日");
    assert_eq!(archive::read(&db, &id, 2)?, "# 旅\n## 雨\n朝日。");
    for target in [uuid.to_string(), "1".to_owned()] {
        s.open_destination(&format!("untitled://doc/{id}/rev/{target}"))?;
        assert_eq!(s.active().buffer.text(), "# 旅\n## 雨\n朝日");
    }
    Ok(())
}

#[test]
fn link_commands_distinguish_selected_grapheme_from_block_cursor() -> Result<()> {
    use super::{Mode, named::ClipboardRequest};
    let dir = tempdir()?;
    let file = dir.path().join("第一章.md");
    write(&file, "# 本文\n## 雨の朝\n鳥の声")?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::open_locked(&db, vec![file], |_| {})?;
    let id = s.active().persistent_document_id().unwrap().to_owned();
    for (mode, name, quote) in
        [(Mode::Normal, "copy-link", ""), (Mode::Select, "copy-permalink", "\n\n> 鳥")]
    {
        let ed = s.active();
        let start = ed.buffer.text().find('鳥').unwrap();
        ed.set_external_selection(start..start + 3);
        ed.set_mode(mode);
        ed.set_mode(Mode::Command);
        ed.cmd = name.to_owned();
        let mut copied = String::new();
        s.submit_command(&mut vec![], |request| {
            let ClipboardRequest::WriteText(text) = request else { panic!() };
            copied = text;
            Ok(String::new())
        });
        let suffix = if name == "copy-permalink" {
            format!("/rev/{}", revision_uuid(&db, &id, 1)?)
        } else {
            String::new()
        };
        assert_eq!(copied, format!("[第一章.md › 雨の朝](untitled://doc/{id}{suffix}#L3){quote}"));
    }
    Ok(())
}

#[test]
fn copied_links_follow_the_document_and_preserve_line_ranges() -> Result<()> {
    use super::named::Builtin;
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::open_locked(&db, vec![dir.path().to_owned()], |_| {})?;
    s.new_scratch();
    let ed = s.active();
    ed.replace(0, 0, "一\n二\n三\n四");
    ed.set_external_selection(4..12);
    let raw = ed.document_uri().unwrap();
    let link = s.copy_link(s.panes.active(), true, false)?;
    assert_eq!(link, format!("[一]({raw}#L2-L3)\n\n> 二\n> 三"));
    s.new_scratch();
    s.active().replace(0, 0, &link);
    assert_eq!(s.open_link_at(1)?, Outcome::Done);
    assert_eq!(s.active().external_selection(), 4..12);
    assert_eq!(
        s.builtin(Builtin::OpenUri, "untitled://chat/12/msg/3"),
        Outcome::OpenChat(12, Some(2))
    );
    let relative = Path::new("原稿 #1.md");
    let file = dir.path().join(relative);
    write(&file, "one\ntwo")?;
    let uri = Uri::project(dir.path(), relative);
    s.open_destination(&format!("{uri}#L2"))?;
    assert_eq!(s.active().buffer.head(), 4);
    assert_eq!(s.active().path, file);
    assert!(
        s.open_destination(&Uri::project(Path::new("elsewhere"), relative).to_string())
            .is_err()
    );
    Ok(())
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
