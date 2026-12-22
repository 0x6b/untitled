use revision_sqlite::Journal;
#[cfg(feature = "ime")]
use untitled_ime::validate_user_dictionary;

use super::*;

struct CheckedSave<'a> {
    editor: &'a mut Editor,
    path: PathBuf,
    existed: bool,
}

#[must_use]
struct WrittenSave<'a> {
    editor: &'a mut Editor,
    path: PathBuf,
    formatted: Option<String>,
    fork: Option<Journal>,
    #[cfg(feature = "ime")]
    dictionary: bool,
}

impl Editor {
    pub(super) fn save_to(&mut self, path: PathBuf, project: bool) -> Result<()> {
        if let Some(journal) = &self.buffer.journal
            && path != self.path
        {
            journal.check_new_path(&path)?;
        }
        let previous = disk(&path)?;
        let expected = if path == self.path { self.buffer.baseline.as_ref() } else { None };
        if previous.as_ref() != expected {
            return Err(Error::other("File changed or already exists; use :w NEW_PATH"));
        }
        CheckedSave { editor: self, path, existed: previous.is_some() }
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
            .workspace_root
            .as_ref()
            .is_some_and(|root| self.path.starts_with(root));
        CheckedSave {
            path: self.path.clone(),
            editor: self,
            existed: current.is_some(),
        }
        .write()?
        .commit(project)?;
        Ok(true)
    }
}

impl<'a> CheckedSave<'a> {
    fn write(self) -> Result<WrittenSave<'a>> {
        let Self { editor, path, existed } = self;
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
                .buffer
                .journal
                .as_ref()
                .map(|journal| journal.fork(&editor.buffer))
                .transpose()?
        } else {
            None
        };
        persist_document(&path, formatted.as_deref().unwrap_or(&editor.buffer.text), existed)?;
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
            editor.buffer.journal = Some(fork);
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
        if project && let Some(journal) = &editor.buffer.journal {
            let written = self.formatted.as_deref().unwrap_or(&editor.buffer.text);
            journal.record_write(&editor.path, written.as_bytes());
        }
        editor.buffer.dirty = false;
        editor.disk_conflict = false;
        editor.cache()
    }
}
