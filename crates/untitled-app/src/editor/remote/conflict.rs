//! Keep the exact owner text only for the lifetime of this review. Picker
//! labels are sanitized for display and must never become manuscript text.
use blake3::hash;

use super::*;

pub(in crate::editor) struct Comparison {
    version: TextVersion,
    binding: Binding,
    base: String,
    text: String,
}

impl Session {
    pub(in crate::editor) fn reload_project_file(&mut self, confirmed: bool) {
        let editor = self.active();
        if editor.buffer.dirty && !confirmed {
            editor.navigation().unwrap().pending = Pending::Reload;
            return;
        }
        if let Some(binding) = &editor.context.remote {
            let args = Args::Compare {
                path: binding.path.clone(),
                base: binding.base.clone(),
                digest: Some(hash(editor.buffer.text().as_bytes()).to_string()),
            };
            let workspace = binding.workspace.clone();
            if let Err(err) = self.request(workspace, Op::ReloadFile, args) {
                self.active().msg = err.to_string();
            }
        }
    }

    pub(in crate::editor) fn compare_owner(&mut self) -> Result<()> {
        let editor = self.active();
        let Some(binding) = &editor.context.remote else {
            return Err(Error::other("Open a remote manuscript first"));
        };
        let args = Args::Compare {
            path: binding.path.clone(),
            base: binding.base.clone(),
            digest: None,
        };
        let target = binding.workspace.clone();
        self.request(target, Op::Compare, args)
    }

    pub(super) fn review_owner(&mut self, call: &Call, text: String, base: String) -> Result<bool> {
        let editor = self.active();
        if call.source.is_none()
            || editor.persistent_document_id() != call.source.as_deref()
            || editor.current_revision() != call.revision
            || !editor.mode().is_editing()
        {
            return Err(Error::other("Manuscript changed; local edits kept"));
        }
        let (path, previous, digest) = match &call.args {
            Args::Compare { path, base, digest } => (path.as_str(), Some(base), digest.as_ref()),
            Args::Pending { recovery, .. } => {
                let base = match &recovery.write {
                    WriteKind::Save { base, .. } => base.as_ref(),
                    _ => None,
                };
                (recovery.destination(), base, None)
            }
            _ => unreachable!(),
        };
        let title = if call.tool == Op::Compare { "Compare" } else { "Unconfirmed" };
        let local = editor.buffer.text();
        let display = format!("{title} · {path}\nLocal draft\n{local}\nOwner copy\n{text}");
        // A create, move or export destination is not the original manuscript.
        // Show the read-back, but never offer to restore it into the source tab.
        let comparison = if let Some(previous) = previous {
            let Some(binding) = &editor.context.remote else {
                return Err(Error::other("Remote manuscript closed"));
            };
            if binding.workspace != call.target || binding.path != path || binding.base != *previous
            {
                return Err(Error::other("Manuscript changed; compare again"));
            }
            let comparison = Comparison {
                version: editor.buffer.text_version().clone(),
                binding: binding.clone(),
                base,
                text,
            };
            if let Some(digest) = digest {
                if editor.has_japanese_preedit() || *digest != hash(local.as_bytes()).to_string() {
                    return Err(Error::other("Manuscript changed; local edits kept"));
                }
                comparison.restore(editor);
                return Ok(true);
            }
            Some(Box::new(comparison))
        } else {
            None
        };
        editor.msg = "Local draft kept".into();
        self.show_comparison(&display, comparison);
        Ok(true)
    }
}

impl Comparison {
    pub(in crate::editor) fn restore(self, editor: &mut Editor) {
        if editor.buffer.text_version() != &self.version
            || editor.context.remote.as_ref().is_none_or(|binding| {
                binding.workspace != self.binding.workspace
                    || binding.path != self.binding.path
                    || binding.base != self.binding.base
            })
        {
            editor.msg = "Manuscript changed; restore cancelled".into();
            return;
        }
        // Unlike install_remote, this leaves the local draft one undo away.
        // A later explicit write still has to match the reviewed owner's base.
        editor.apply_format(&self.text);
        let binding = editor.context.remote.as_mut().unwrap();
        binding.base = self.base;
        binding.needs_check = false;
        editor.buffer.baseline = Some(editor.buffer.snapshot());
        editor.buffer.dirty = false;
        editor.mark_disk_revision();
        editor.msg = "Restored owner copy in the editor; no write sent".into();
    }
}
