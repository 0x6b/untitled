use revision_sqlite::Journal;
#[cfg(feature = "ime")]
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
    #[cfg(feature = "ime")]
    dictionary: bool,
}

impl Editor {
    pub(super) fn save_to(&mut self, path: PathBuf, project: bool) -> Result<()> {
        if let Some(journal) = &self.journal
            && path != self.path
        {
            journal.check_new_path(&path)?;
        }
        let previous = disk(&path)?;
        let expected = if path == self.path { self.buffer.baseline.as_ref() } else { None };
        if previous.as_ref() != expected {
            return Err(Error::other("File changed or already exists; use :w NEW_PATH"));
        }
        CheckedSave { editor: self, path, expected: previous }
            .write()?
            .commit(project)
    }

    pub(super) fn sync_draft(&mut self, current: Option<&String>, save: bool) -> Result<bool> {
        let conflict = current != self.buffer.baseline.as_deref();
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
            expected: self.buffer.baseline.clone(),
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
        #[cfg(feature = "ime")]
        let dictionary = user_dictionary_path().is_ok_and(|dictionary| dictionary == path);
        #[cfg(not(feature = "ime"))]
        let dictionary = false;
        let formatted = if dictionary {
            #[cfg(feature = "ime")]
            validate_user_dictionary(&editor.buffer.text)?;
            None
        } else if is_json(&path) {
            None
        } else {
            editor.formatted_markdown(false)?
        };
        let fork = if path != editor.path && !editor.path.as_os_str().is_empty() {
            editor
                .journal
                .as_ref()
                .map(|journal| journal.fork(&editor.buffer))
                .transpose()?
        } else {
            None
        };
        let text = formatted.as_deref().unwrap_or(&editor.buffer.text);
        if let Err(err) = persist_document(&path, text, expected.as_deref()) {
            if path == editor.path && disk(&path).is_ok_and(|now| now != expected) {
                editor.disk_conflict = true;
            }
            return Err(err);
        }
        Ok(WrittenSave {
            editor,
            path,
            formatted,
            fork,
            #[cfg(feature = "ime")]
            dictionary,
        })
    }
}

impl WrittenSave<'_> {
    fn commit(self, project: bool) -> Result<()> {
        let editor = self.editor;
        if let Some(fork) = self.fork {
            // Pending proposals and in-flight tool selections belong to the original document.
            for weak in editor.buffer.tracked_ranges.drain(..) {
                if let Some(ranges) = weak.upgrade() {
                    ranges.borrow_mut().fill(None);
                }
            }
            (editor.journal, editor.buffer.revisions) = (Some(fork.0), Some(fork.1));
        }
        if let Some(text) = &self.formatted {
            editor.apply_format(text);
        }
        #[cfg(feature = "ime")]
        if self.dictionary {
            set_user_dictionary(self.path.clone());
        }
        editor.ghosttext_connected = false;
        editor.ghosttext_source = None;
        editor.path = self.path;
        editor.buffer.baseline = Some(editor.buffer.text.clone());
        editor.mark_disk_revision();
        if project && let Some(journal) = &editor.journal {
            let written = self.formatted.as_deref().unwrap_or(&editor.buffer.text);
            journal.record_write(&editor.path, written.as_bytes());
        }
        editor.buffer.dirty = false;
        editor.disk_conflict = false;
        editor.cache()
    }
}

#[test]
fn autosave_rechecks_the_snapshot_after_external_edits() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("draft.md");
    write(&path, "original\n")?;
    let mut ed = open_file(&path)?;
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
