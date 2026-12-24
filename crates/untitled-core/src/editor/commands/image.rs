#[cfg(test)]
use std::fs::create_dir;
#[cfg(test)]
use std::fs::write;
use std::{io::ErrorKind, iter::once};

use blake3::Hash;
#[cfg(test)]
use tempfile::NamedTempFile;
use tempfile::TempPath;
#[cfg(test)]
use tempfile::tempdir;

use super::*;

pub(in crate::editor) struct PastedImage {
    start: usize,
    name: String,
    digest: Option<Hash>,
}

fn persist(mut file: TempPath, stem: &str) -> Result<String> {
    let mut name = format!("{stem}.png");
    let mut next = 2;
    loop {
        let path = file.with_file_name(&name);
        match file.persist_noclobber(path) {
            Ok(()) => return Ok(name),
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {
                file = err.path;
                name = format!("{stem}-{next}.png");
                next += 1;
            }
            Err(err) => return Err(err.error),
        }
    }
}

impl Editor {
    pub fn paste_image(&mut self, file: TempPath, stamp: &str) -> Result<()> {
        self.finish_image_label(true);
        let name = persist(file, stamp)?;
        self.insert_image_link(name, None);
        Ok(())
    }

    pub(in crate::editor) fn insert_image_link(&mut self, name: String, digest: Option<Hash>) {
        let link = format!("![](./images/{name})");
        let doc = self.buffer.document();
        let sel = self.buffer.selection(&doc);
        if sel.len() != 1 {
            self.clipboard_paste(link);
            return;
        }
        self.cancel_japanese();
        let r = sel.primary();
        let end = if self.mode() == Mode::Insert { r.to() } else { r.from() };
        let tx = Transaction::change(&doc, once((r.from(), end, Some(link.into()))))
            .with_selection(Selection::point(r.from() + 2));
        self.set_mode(Mode::Insert);
        self.apply_sourced(doc, sel, &tx, Placement::Transaction, Some(InputOrigin::Paste));
        self.context.pasted_image = Some(PastedImage { start: self.buffer.head, name, digest });
    }

    pub fn check_image_label(&mut self) {
        let Some(image) = &self.context.pasted_image else { return };
        let before = self.buffer.text.get(image.start..self.buffer.head);
        if before.is_none_or(|s| s.contains([']', '\n', '\r'])) {
            self.finish_image_label(false);
        }
    }

    pub fn finish_image_label(&mut self, advance: bool) -> bool {
        let Some(PastedImage { start, name, digest }) = self.context.pasted_image.take() else {
            return false;
        };
        let text = &self.buffer.text;
        let Some(tail) = text.get(start..) else { return false };
        let Some((label, _)) = tail.split_once(&format!("](./images/{name})")) else {
            return false;
        };
        if !text[..start].ends_with("![") || label.contains(['\n', '\r', ']']) {
            return false;
        }
        let at = start + label.len() + "](./images/".len();
        let suffix: String = label
            .chars()
            .take(64)
            .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_') { c } else { '-' })
            .collect();
        let suffix = suffix.trim_matches('-');
        let mut end = at + name.len() + 1;
        if !suffix.is_empty()
            && matches!(self.interaction.input, InputState::Insert(InsertState::Grouped))
        {
            let stem = format!("{}-{suffix}", name.trim_end_matches(".png"));
            if let Some(digest) = digest {
                self.queue_image_label(at, name, stem, digest);
            } else if self.context.remote.is_none() {
                let path = self.path.with_file_name("images").join(&name);
                let result = TempPath::try_from_path(path).and_then(|mut file| {
                    // A failed rename must leave the original PNG and its link intact.
                    file.disable_cleanup(true);
                    persist(file, &stem)
                });
                match result {
                    Ok(new) => {
                        end = at + new.len() + 1;
                        let doc = self.buffer.document();
                        let sel = self.buffer.selection(&doc);
                        let from = doc.byte_to_char(at);
                        let tx = Transaction::change(
                            &doc,
                            once((from, from + name.len(), Some(new.into()))),
                        );
                        self.apply_sourced(
                            doc,
                            sel,
                            &tx,
                            Placement::Transaction,
                            Some(InputOrigin::Paste),
                        );
                    }
                    Err(err) => self.msg = format!("Rename image: {err}"),
                }
            }
        }
        if advance {
            self.set_external_selection(end..end);
        }
        self.buffer.finish_undo_group();
        self.interaction.input = InputState::Insert(InsertState::Fresh);
        true
    }

    pub(in crate::editor) fn apply_image_label(&mut self, at: usize, name: &str, new: String) {
        // The reply must still belong to the unpublished paste undo group.
        if self.buffer.undo.is_empty()
            || self
                .buffer
                .revisions
                .as_ref()
                .is_some_and(|j| j.published.get() == j.current)
            || self.buffer.text.get(at..at + name.len()) != Some(name)
        {
            return;
        }
        let doc = self.buffer.document();
        let sel = self.buffer.selection(&doc);
        let from = doc.byte_to_char(at);
        let tx = Transaction::change(&doc, once((from, from + name.len(), Some(new.into()))));
        let form =
            if self.mode() == Mode::Insert { SelectionForm::Carets } else { SelectionForm::Ranges };
        self.buffer.apply(
            doc,
            sel,
            &tx,
            Placement::Transaction,
            form,
            (UndoStep::Continue, Some(InputOrigin::Paste)),
        );
    }
}

#[test]
fn image_label_renames_once_and_undo_never_restores_the_old_path() -> Result<()> {
    let root = tempdir()?;
    let dir = root.path().join("images");
    create_dir(&dir)?;
    write(dir.join("stamp-港-灯台.png"), "original")?;
    let mut e = Editor {
        path: root.path().join("散歩.md"),
        ..Default::default()
    };
    e.paste_image(NamedTempFile::new_in(&dir)?.into_temp_path(), "stamp")?;
    assert_eq!(e.buffer.head, 2);
    assert!(e.mode() == Mode::Insert);
    for c in "港/灯台".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Enter);
    let expected = "![港/灯台](./images/stamp-港-灯台-2.png)";
    assert_eq!(e.buffer.text.as_str(), expected);
    assert_eq!(e.buffer.head, expected.len());
    assert!(!dir.join("stamp.png").exists());
    assert!(dir.join("stamp-港-灯台-2.png").is_file());
    assert_eq!(std::fs::read_to_string(dir.join("stamp-港-灯台.png"))?, "original");
    e.key(K::Esc);
    e.key(K::Char('u'));
    assert!(e.buffer.text.is_empty());
    e.key(K::Char('U'));
    assert_eq!(e.buffer.text.as_str(), expected);
    Ok(())
}
