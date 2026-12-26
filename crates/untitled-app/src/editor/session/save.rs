use revision_sqlite::Journal;
use untitled_ime::validate_user_dictionary;

use super::*;

struct CheckedSave<'a> {
    editor: &'a mut Editor,
    path: PathBuf,
    expected: Option<Arc<String>>,
}

#[must_use]
struct WrittenSave<'a> {
    editor: &'a mut Editor,
    path: PathBuf,
    formatted: Option<String>,
    fork: Option<(Journal, Revisions)>,
}

impl Editor {
    pub(in crate::editor) fn text_for_save(&self, path: &Path) -> Result<Option<String>> {
        let source = self.buffer.text();
        let mut formatted = if user_dictionary_path().is_ok_and(|dictionary| dictionary == path) {
            validate_user_dictionary(source).map_err(ime::dictionary_error)?;
            None
        } else if is_json(path) {
            None
        } else {
            self.formatted_for_save()?
        };
        if let Some(output) = &mut formatted
            && source.ends_with('\n')
        {
            // Markdown formatting can collapse trailing blank lines.
            let suffix = &source[source.trim_end_matches(['\r', '\n']).len()..];
            output.truncate(output.trim_end_matches(['\r', '\n']).len());
            output.push_str(suffix);
        }
        let text = formatted.as_deref().unwrap_or(source);
        if !text.is_empty() && !text.ends_with('\n') {
            let crlf = source
                .rsplit_once('\n')
                .is_some_and(|(line, _)| line.ends_with('\r'));
            let ending = if crlf && !text.ends_with('\r') { "\r\n" } else { "\n" };
            formatted
                .get_or_insert_with(|| source.to_owned())
                .push_str(ending);
        }
        Ok(formatted.filter(|output| output != source))
    }

    pub(super) fn save_to(&mut self, path: PathBuf, project: bool) -> Result<()> {
        if let Some(journal) = &self.journal
            && path != self.path
        {
            journal.check_new_path(&path)?;
        }
        let previous = disk(&path)?;
        let expected = if path == self.path { self.disk_baseline() } else { None };
        if previous.as_ref() != expected {
            return Err(Error::other("File changed or already exists; use :w NEW_PATH"));
        }
        CheckedSave { editor: self, path, expected: previous }
            .write()?
            .commit(project)
    }

    pub(super) fn sync_draft(&mut self, current: Option<&String>, save: bool) -> Result<bool> {
        let conflict = current != self.disk_baseline().map(Arc::as_ref);
        let changed = replace(&mut self.disk_conflict, conflict) != conflict;
        if !save || conflict {
            return Ok(changed);
        }
        let project = self
            .context
            .root
            .as_ref()
            .is_some_and(|root| self.path.starts_with(root));
        CheckedSave {
            path: self.path.clone(),
            expected: self.disk_baseline().cloned(),
            editor: self,
        }
        .write()?
        .commit(project)?;
        Ok(true)
    }
}

impl<'a> CheckedSave<'a> {
    fn write(self) -> Result<WrittenSave<'a>> {
        let Self { editor, path, expected } = self;
        let formatted = editor.text_for_save(&path)?;
        let fork = if path != editor.path && !editor.path.as_os_str().is_empty() {
            editor
                .journal
                .as_ref()
                .map(|journal| journal.fork(&editor.buffer))
                .transpose()?
        } else {
            None
        };
        let text = formatted.as_deref().unwrap_or(editor.buffer.text());
        if let Err(err) = persist_document(&path, text, expected.as_deref()) {
            if path == editor.path && disk(&path).is_ok_and(|now| now != expected) {
                editor.disk_conflict = true;
            }
            return Err(err);
        }
        Ok(WrittenSave { editor, path, formatted, fork })
    }
}

impl WrittenSave<'_> {
    fn commit(self, project: bool) -> Result<()> {
        let editor = self.editor;
        if let Some(fork) = self.fork {
            // Pending proposals and in-flight tool selections belong to the original document.
            editor.buffer.discard_ranges();
            (editor.journal, editor.buffer.revisions) = (Some(fork.0), Some(fork.1));
        }
        if let Some(text) = &self.formatted {
            editor.apply_format(text);
        }
        editor.ghosttext_connected = false;
        editor.ghosttext_source = None;
        editor.path = self.path;
        editor.template = false;
        editor.saved = true;
        editor.buffer.baseline = Some(editor.buffer.snapshot());
        editor.mark_disk_revision();
        if project && let Some(journal) = &editor.journal {
            let written = self.formatted.as_deref().unwrap_or(editor.buffer.text());
            journal.record_write(&editor.path, written.as_bytes());
        }
        editor.buffer.dirty = false;
        editor.disk_conflict = false;
        editor.cache()
    }
}

#[test]
fn save_preserves_line_endings_and_only_adds_a_missing_terminator() -> Result<()> {
    let dir = tempdir()?;
    for (name, original, expected) in [
        ("empty.md", "", ""),
        ("data.json", "{\"x\":1}", "{\"x\":1}\n"),
        ("data.jsonc", "// note\r\n{}", "// note\r\n{}\r\n"),
        ("draft.md", "日本語Rust\r\n\r\n本文\r\n\r\n", "日本語 Rust\r\n\r\n本文\r\n\r\n"),
        (
            "ignored.md",
            "<!-- dprint-ignore-file -->\n日本語Rust",
            "<!-- dprint-ignore-file -->\n日本語Rust\n",
        ),
    ] {
        let path = dir.path().join(name);
        write(&path, original)?;
        let mut ed = save_test_editor(dir.path(), Some(&path))?;
        ed.save_file("")?;
        assert_eq!(fs::read_to_string(&path)?, expected, "{name}");
        assert_eq!(ed.buffer.text(), expected);
        assert!(!ed.buffer.is_dirty());
        ed.save_file("")?;
        assert_eq!(fs::read_to_string(&path)?, expected);
    }
    Ok(())
}

#[test]
fn save_as_and_autosave_terminate_json_without_reformatting() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("new.json");
    let mut ed = save_test_editor(dir.path(), None)?;
    ed.apply_format("[1,2]");
    ed.save_file(path.to_str().unwrap())?;
    assert_eq!(fs::read_to_string(&path)?, "[1,2]\n");
    ed.key(K::Char('u'));
    assert_eq!(ed.buffer.text(), "[1,2]");
    assert!(ed.buffer.is_dirty());
    ed.apply_format("[3,4]");
    assert!(ed.sync_with_disk(true)?);
    assert_eq!(fs::read_to_string(&path)?, "[3,4]\n");
    assert_eq!(ed.buffer.text(), "[3,4]\n");
    assert!(!ed.buffer.is_dirty());
    Ok(())
}

#[test]
fn autosave_rechecks_the_snapshot_after_external_edits() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("draft.md");
    write(&path, "original\n")?;
    let mut ed = save_test_editor(dir.path(), Some(&path))?;
    assert!(ed.apply_review_edits(&[(0..8, "original", "日本語Rust入門")]));
    let snapshot = disk(&path)?;
    write(&path, "external\n")?;
    assert!(ed.sync_draft(snapshot.as_deref(), true).is_err());
    assert_eq!(fs::read_to_string(&path)?, "external\n");
    assert_eq!(ed.buffer.text(), "日本語Rust入門\n");
    assert!(ed.disk_conflict && ed.buffer.is_dirty());
    write(&path, "original\n")?;
    ed.sync_with_disk(true)?;
    assert_eq!(fs::read_to_string(path)?, "日本語 Rust 入門\n");
    assert!(!ed.disk_conflict && !ed.buffer.is_dirty());
    Ok(())
}
