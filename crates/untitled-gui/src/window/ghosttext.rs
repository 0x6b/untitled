use std::io::Cursor;

use async_channel::{Sender, TryRecvError, TrySendError};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{Frame, ImageFormat, ImageReader, Limits};
use untitled_ghosttext::{
    Bridge, Connection, EditorUpdate,
    EditorUpdate::{State, Submit},
    MAX_RECONNECT_ATTEMPTS, Selection, SubmitResult,
};
use uuid::Uuid;

use super::*;

struct GhostField {
    outgoing: Sender<EditorUpdate>,
    can_focus: bool,
    can_submit: bool,
    favicon: Option<Arc<RenderImage>>,
}

fn ghosttext_favicon(encoded: &str) -> Option<Arc<RenderImage>> {
    if encoded.len() > 8192 {
        return None;
    }
    let png = STANDARD.decode(encoded).ok()?;
    let mut reader = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(32);
    limits.max_image_height = Some(32);
    limits.max_alloc = Some(1024 * 1024);
    reader.limits(limits);
    let mut rgba = reader.decode().ok()?.into_rgba8();
    // GPUI expects BGRA pixels.
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([Frame::new(rgba)])))
}

impl Workspace {
    fn activate_ghosttext_tab(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.composition = Composition::Idle;
        self.terminal.blur();
        self.session.panes.select(index);
        cx.activate(true);
        w.activate_window();
        self.handle.focus(w);
        self.changed(cx);
    }
    fn connect_ghosttext(
        &mut self,
        connection: Connection,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Connection {
            text,
            selection,
            host,
            page_url,
            field_id,
            resume,
            resume_attempt,
            tab_appearance,
            can_focus,
            can_submit,
            incoming,
            outgoing,
        } = connection;
        let field_id = match field_id {
            Some(id) => match Uuid::parse_str(&id) {
                Ok(id) if page_url.is_some() => Some(id),
                _ => return,
            },
            None if !resume => None,
            None => return,
        };
        let existing = field_id.and_then(|id| {
            self.session
                .tabs
                .iter()
                .position(|e| e.ghosttext_source.as_ref().is_some_and(|s| s.field_id == Some(id)))
        });
        let attempt =
            resume_attempt.map_or_else(String::new, |n| format!(" ({n}/{MAX_RECONNECT_ATTEMPTS})"));
        let index = if resume {
            let Some(index) = existing else { return };
            let editor = &mut self.session.tabs[index];
            if editor.ghosttext_connected
                || editor.ghosttext_source.as_ref().unwrap().page_url != page_url
            {
                return;
            }
            // A reconnect does not establish which side has the newer text.
            if editor.buffer.text() != text {
                editor.msg = format!("GhostText reconnect{attempt}: draft text differs");
                if resume_attempt == Some(MAX_RECONNECT_ATTEMPTS) {
                    self.ghosttext.reconnect.remove(editor.buffer.document_id());
                }
                cx.notify();
                return;
            }
            index
        } else {
            if existing.is_some() {
                return;
            }
            self.session.add(None).unwrap();
            self.session.panes.active()
        };
        let editor = &mut self.session.tabs[index];
        editor.ghosttext_connected = true;
        if !resume {
            editor.ghosttext_source = Some(GhostTextSource { host, page_url, field_id });
            editor.set_mode(Mode::Insert);
            editor.accept_disk_text(text);
            if let Some(selection) = selection {
                editor.set_external_selection(selection.to_bytes(editor.buffer.text()));
            }
        }
        editor.msg = if resume {
            format!("GhostText reconnected{attempt}")
        } else {
            "GhostText connected".into()
        };
        let document = editor.buffer.document_id().clone();
        self.ghosttext.reconnect.remove(&document);
        let favicon = tab_appearance
            .as_ref()
            .and_then(|a| ghosttext_favicon(a.get("favicon")?.as_str()?));
        self.ghosttext.fields.insert(
            document.clone(),
            GhostField {
                outgoing: outgoing.clone(),
                can_focus,
                can_submit,
                favicon,
            },
        );
        let mut last = editor.buffer.snapshot();
        let mut last_selection = editor.external_selection();
        if field_id.is_some() {
            let _ = outgoing.try_send(EditorUpdate::Accept);
        }
        if resume {
            self.changed(cx);
        } else {
            self.activate_ghosttext_tab(index, w, cx);
        }

        cx.spawn_in(w, async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(40)).await;
                let running = view.update_in(cx, |v, w, cx| {
                    let Some(index) =
                        v.session.tabs.iter().position(|e| {
                            e.ghosttext_connected && &document == e.buffer.document_id()
                        })
                    else {
                        return false;
                    };
                    let editor = &mut v.session.tabs[index];
                    let update = incoming.try_recv();
                    if let Ok(update) = update {
                        if let Some(can_submit) = update.can_submit
                            && let Some(field) = v.ghosttext.fields.get_mut(&document)
                        {
                            field.can_submit = can_submit;
                        }
                        let mut draft_changed = false;
                        if let Some(source) = &mut editor.ghosttext_source
                            && let Some(current) = &source.page_url
                            && let Some(url) = update.redirected_page_url(current)
                        {
                            source.page_url = Some(url.to_owned());
                            draft_changed = true;
                        }
                        if let Some(text) = update.text {
                            if text != editor.buffer.text() {
                                editor.accept_disk_text(text);
                                editor.msg = "GhostText updated from browser".into();
                                draft_changed = true;
                            }
                            last = editor.buffer.snapshot();
                        }
                        if let Some(selection) = update.selections.first() {
                            editor.set_external_selection(selection.to_bytes(editor.buffer.text()));
                            last_selection = editor.external_selection();
                        }
                        if let Some(result) = update.submit_result {
                            editor.msg = match result {
                                SubmitResult::Requested => "GhostText: form submission requested",
                                SubmitResult::Unavailable => {
                                    "GhostText: no unambiguous form submission available"
                                }
                            }
                            .into();
                        }
                        if update.activate {
                            v.activate_ghosttext_tab(index, w, cx);
                        } else if draft_changed {
                            v.changed(cx);
                        } else {
                            cx.notify();
                        }
                    } else if let Err(TryRecvError::Closed) = update {
                        editor.ghosttext_connected = false;
                        editor.msg = "GhostText disconnected".into();
                        if field_id.is_some() {
                            let key = document.clone();
                            let expiry = cx.spawn(async move |view, cx| {
                                // The browser owns the retries. Bound the indicator by its
                                // maximum backoff (15.5 s) and five 3 s attempt timeouts.
                                cx.background_executor().timer(Duration::from_secs(32)).await;
                                let _ = view.update(cx, |v, cx| {
                                    v.ghosttext.reconnect.remove(&key);
                                    cx.notify();
                                });
                            });
                            v.ghosttext.reconnect.insert(document.clone(), expiry);
                        }
                        if !v.session.panes.tabs().contains(&index) {
                            v.session.active().msg = "GhostText disconnected".into();
                        }
                        return false;
                    } else {
                        let selection = editor.external_selection();
                        // Arc equality skips the byte comparison for an unchanged snapshot.
                        let text = editor.buffer.snapshot();
                        let text_changed = text != last;
                        if (text_changed || selection != last_selection)
                            && outgoing
                                .try_send(State {
                                    text: text_changed.then(|| text.clone()),
                                    selection: Selection::from_bytes(&text, selection.clone()),
                                })
                                .is_ok()
                        {
                            last = text;
                            last_selection = selection;
                        }
                    }
                    true
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
            let _ = view.update_in(cx, |v, _, cx| {
                v.ghosttext.fields.remove(&document);
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn return_to_browser(&mut self, tab: usize, cx: &mut Context<Self>) {
        let editor = &mut self.session.tabs[tab];
        let field = self.ghosttext.fields.get(editor.buffer.document_id());
        if let Some(field) = field.filter(|field| field.can_focus) {
            let outgoing = field.outgoing.clone();
            cx.background_executor()
                .spawn(async move {
                    let _ = outgoing.send(EditorUpdate::Focus).await;
                })
                .detach();
        } else {
            editor.msg = if field.is_some() {
                "GhostText: returning to the browser requires the patched extension"
            } else {
                "GhostText: no connected browser field for this tab"
            }
            .into();
        }
        cx.notify();
    }
}

pub(super) struct GhostText {
    _listener: Option<Task<()>>,
    fields: HashMap<DocumentId, GhostField>,
    reconnect: HashMap<DocumentId, Task<()>>,
}

impl GhostText {
    pub(super) fn listen(
        session: &mut Session,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let listener = match Bridge::start() {
            Ok(bridge) => Some(cx.spawn_in(w, async move |view, cx| {
                while let Some(connection) = bridge.accept().await {
                    if view
                        .update_in(cx, |v: &mut Workspace, w, cx| {
                            v.connect_ghosttext(connection, w, cx);
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })),
            Err(err) => {
                failure("ghosttext.listen_failed", &err);
                session.active().msg = format!("GhostText could not listen: {err}");
                None
            }
        };
        Self {
            _listener: listener,
            fields: HashMap::new(),
            reconnect: HashMap::new(),
        }
    }

    pub(super) fn favicon(&self, editor: &Editor) -> Option<Arc<RenderImage>> {
        self.fields.get(editor.buffer.document_id())?.favicon.clone()
    }

    pub(super) fn can_focus(&self, editor: &Editor) -> bool {
        self.fields
            .get(editor.buffer.document_id())
            .is_some_and(|field| field.can_focus)
    }

    pub(super) fn reconnecting(&self, editor: &Editor) -> bool {
        self.reconnect.contains_key(editor.buffer.document_id())
    }

    pub(super) fn submit(&self, editor: &mut Editor, composing: bool, held: bool) -> bool {
        let Some(field) = self.fields.get(editor.buffer.document_id()) else { return false };
        if held {
            return true;
        }
        editor.msg = if !field.can_submit {
            "GhostText: this connection does not support form submission"
        } else if composing || editor.has_japanese_preedit() {
            "GhostText: finish composing before submitting"
        } else {
            let text = editor.buffer.snapshot();
            let selection = Selection::from_bytes(&text, editor.external_selection());
            match field.outgoing.try_send(Submit { text, selection }) {
                Ok(()) => "GhostText: requesting form submission…",
                Err(TrySendError::Full(_)) => "GhostText: connection busy; try again",
                Err(TrySendError::Closed(_)) => "GhostText disconnected",
            }
        }
        .into();
        true
    }
}
