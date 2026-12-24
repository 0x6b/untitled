use std::{
    io::Cursor,
    sync::mpsc::{Receiver, channel},
};

use ::image::{DynamicImage, ImageFormat};
use args::Image;
use base64::{Engine, engine::general_purpose::STANDARD};
use blake3::{Hash, hash};
use owner::{IMAGE_LIMIT, valid_path};
use uuid::Uuid;

use super::*;

pub(in crate::editor) struct Paste {
    version: TextVersion,
    spans: Spans,
    mode: Mode,
    digest: Receiver<Hash>,
    id: String,
}

pub(in crate::editor) struct Label {
    version: TextVersion,
    at: usize,
    name: String,
    stem: String,
    digest: Hash,
    sent: Option<(Spans, Mode)>,
    id: String,
}

fn labeled_name(name: &str, stem: &str) -> bool {
    let Some(tail) = name.strip_suffix(".png").and_then(|s| s.strip_prefix(stem)) else {
        return false;
    };
    tail.is_empty()
        || tail
            .strip_prefix('-')
            .is_some_and(|n| n.parse::<u32>().is_ok_and(|i| i >= 2 && i.to_string() == n))
}

impl Editor {
    pub(in crate::editor) fn queue_image_label(
        &mut self,
        at: usize,
        name: String,
        stem: String,
        digest: Hash,
    ) {
        self.context.image_label = Some(Box::new(Label {
            version: self.buffer.text_version().clone(),
            at,
            name,
            stem,
            digest,
            sent: None,
            id: Uuid::new_v4().to_string(),
        }));
    }
}

impl Session {
    pub(super) fn send_image_label(&mut self) {
        let Some(editor) = self.tabs.get_mut(self.panes.active()) else { return };
        let Some(label) = &mut editor.context.image_label else { return };
        if label.sent.is_some() {
            return;
        }
        if &label.version != editor.buffer.text_version() {
            editor.context.image_label = None;
            return;
        }
        let Some(binding) = &editor.context.remote else { return };
        label.sent = Some((editor.buffer.spans.clone(), editor.interaction.input.mode()));
        let id = label.id.clone();
        // Older owners ignore label metadata and reject the empty PNG.
        let args = Args::Image(Image {
            path: binding.path.clone(),
            stem: Some(label.stem.clone()),
            png: String::new(),
            reuse: Some(label.name.clone()),
            digest: Some(label.digest.to_string()),
            local_id: id,
        });
        let target = binding.workspace.clone();
        if let Err(err) = self.request(target, Op::PasteImage, args) {
            self.active().context.image_label = None;
            self.active().msg = format!("Label image: {err}");
        }
    }

    pub fn paste_remote_image(&mut self, image: DynamicImage) -> Result<()> {
        let editor = self.active();
        let Some(binding) = &editor.context.remote else {
            return Err(Error::other("Expected a remote manuscript"));
        };
        if !valid_path(&binding.path) {
            return Err(Error::other("Save as Markdown before pasting an image"));
        }
        let target = binding.workspace.clone();
        let (send, digest) = channel();
        let id = Uuid::new_v4().to_string();
        let mut input = Image {
            path: binding.path.clone(),
            reuse: editor.context.unlinked_image.clone(),
            png: String::new(),
            stem: None,
            digest: None,
            local_id: id.clone(),
        };
        let paste = Paste {
            digest,
            id: id.clone(),
            version: editor.buffer.text_version().clone(),
            spans: editor.buffer.spans.clone(),
            mode: editor.mode(),
        };
        let Remote { project, .. } = &target else { unreachable!() };
        let project = project.clone();
        self.request(target, Op::PasteImage, Args::Image(input.clone()))?;
        self.active().context.pending_image = Some(Box::new(paste));
        let call = self.network.queue.front_mut().unwrap();
        call.prepare = Some(Prepare::Payload(Box::new(move || {
            let mut png = Cursor::new(Vec::new());
            image.write_to(&mut png, ImageFormat::Png).map_err(Error::other)?;
            if png.get_ref().len() > IMAGE_LIMIT {
                return Err(Error::other("Expected a PNG up to 8 MiB"));
            }
            let _ = send.send(hash(png.get_ref()));
            input.png = STANDARD.encode(png.into_inner());
            arguments(ProjectInput { project: &project, input })
        })));
        Ok(())
    }

    pub(super) fn finish_remote_image(&mut self, call: Call, result: Result<String>) -> bool {
        let Args::Image(image) = call.args else { unreachable!() };
        let active = self.active().buffer.document_id().clone();
        let Some(editor) = self
            .all_tabs_mut()
            .find(|e| e.persistent_document_id() == call.source.as_deref())
        else {
            return false;
        };
        let same_document = &active == editor.buffer.document_id()
            && editor.mode().is_editing()
            && editor.japanese_active_clause().is_none()
            && editor.context.remote.as_ref().is_some_and(|binding| {
                binding.workspace == call.target && binding.path == image.path
            });
        if let Some(stem) = image.stem.as_deref() {
            let Some(label) =
                editor.context.image_label.take_if(|label| image.local_id == label.id)
            else {
                return false;
            };
            let Some((spans, mode)) = label.sent else { return false };
            if !same_document
                || &label.version != editor.buffer.text_version()
                || stem != label.stem
                || spans != editor.buffer.spans
                || mode != editor.mode()
            {
                return false;
            }
            match result {
                Ok(new) if labeled_name(&new, stem) => {
                    editor.apply_image_label(label.at, &label.name, new);
                }
                Ok(_) => editor.msg = "Label image: Invalid owner image name".into(),
                Err(err) => editor.msg = format!("Label image: {err}"),
            }
            return true;
        }
        let Some(paste) = editor
            .context
            .pending_image
            .take_if(|paste| image.local_id == paste.id)
        else {
            return false;
        };
        let result = result.and_then(|name| {
            if !name.strip_suffix(".png").is_some_and(|s| {
                !s.is_empty()
                    && s.len() <= 64
                    && s.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'-' | b'_'))
            }) {
                return Err(Error::other("Invalid owner image name"));
            }
            if !same_document
                || editor.buffer.text_version() != &paste.version
                || editor.buffer.spans != paste.spans
                || editor.mode() != paste.mode
            {
                editor.context.unlinked_image = Some(name.clone());
                return Err(Error::other(format!(
                    "Selection changed; paste again to reuse images/{name}"
                )));
            }
            editor.context.unlinked_image = None;
            editor.finish_image_label(true);
            editor.insert_image_link(name, Some(paste.digest.try_recv().map_err(Error::other)?));
            Ok(())
        });
        editor.msg = result.err().map_or_else(String::new, |e| format!("Paste image: {e}"));
        true
    }
}
