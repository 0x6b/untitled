use std::{
    collections::HashMap,
    io::Cursor,
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(test)]
use async_channel::bounded;
use async_channel::{Receiver, Sender, TryRecvError, TrySendError};
use base64::{Engine, engine::general_purpose::STANDARD};
use helix_core::Rope;
use image::{ImageFormat, ImageReader, Limits};
use rune::{Image, ImageCache, Tx, task::spawn_after};
#[cfg(test)]
use serde_json::from_str;
use tokio::{runtime::Handle, sync::oneshot::channel, task::JoinHandle};
use untitled_app::editor::{DocumentId, Editor, GhostTextSource, Mode};
use untitled_ghosttext::{
    Bridge, BrowserUpdate, Connection, EditorUpdate,
    EditorUpdate::{State, Submit},
    MAX_RECONNECT_ATTEMPTS, Selection, SubmitResult,
};
use untitled_host::runtime_log::failure;
use uuid::Uuid;

use super::Workspace;
#[cfg(test)]
use super::app;

#[derive(Default)]
pub(super) struct GhostText {
    listener: Option<Listener>,
    fields: HashMap<DocumentId, GhostField>,
    reconnect: HashMap<DocumentId, Instant>,
    images: Option<ImageCache>,
    polling: bool,
}

struct Listener {
    runtime: Handle,
    task: JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        // Drop the task's Bridge even if the window never acknowledges an update.
        self.task.abort();
    }
}

impl GhostText {
    pub(super) fn favicon(&self, e: &Editor) -> Option<Image> {
        self.fields.get(e.buffer.document_id())?.favicon.clone()
    }

    pub(super) fn can_focus(&self, e: &Editor) -> bool {
        self.fields.get(e.buffer.document_id()).is_some_and(|f| f.can_focus)
    }

    pub(super) fn reconnecting(&self, e: &Editor) -> bool {
        self.reconnect.contains_key(e.buffer.document_id())
    }
}

struct GhostField {
    incoming: Receiver<BrowserUpdate>,
    outgoing: Sender<EditorUpdate>,
    // Share the editor's rope, not the flat string it edits in place.
    last: Rope,
    last_selection: Range<usize>,
    can_focus: bool,
    can_submit: bool,
    favicon: Option<Image>,
}

fn ghosttext_favicon(encoded: &str, images: &mut Option<ImageCache>) -> Option<Image> {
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
    let rgba = reader.decode().ok()?.into_rgba8();
    let cache = images.get_or_insert_with(|| ImageCache::new(Arc::new(|| {})));
    Some(cache.rgba(rgba.width(), rgba.height(), rgba.into_raw()))
}

impl Workspace {
    pub(super) fn start_ghosttext(&mut self) {
        if self.ghosttext.listener.is_some() {
            return;
        }
        let listener = untitled_runtime::network()
            .and_then(|runtime| Bridge::start(&runtime).map(|bridge| (runtime, bridge)));
        let (runtime, bridge) = match listener {
            Ok(listener) => listener,
            Err(err) => {
                failure("ghosttext.listen_failed", &err);
                self.session.get_mut().active().msg = format!("GhostText could not listen: {err}");
                return;
            }
        };
        let handle = self.handle.clone();
        let task = runtime.spawn(async move {
            while let Some(connection) = bridge.accept().await {
                let (tx, rx) = channel();
                handle.update(move |v, ui| {
                    if !tx.is_closed() {
                        v.connect_ghosttext(connection, ui);
                        let _ = tx.send(());
                    }
                });
                if rx.await.is_err() {
                    break;
                }
            }
        });
        self.ghosttext.listener = Some(Listener { runtime, task });
    }

    fn connect_ghosttext(&mut self, connection: Connection, tx: &mut Tx) {
        let Connection {
            text,
            selection,
            host,
            page_url,
            field_id,
            resume,
            resume_attempt,
            favicon,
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
        let session = self.session.get_mut();
        let existing = field_id.and_then(|id| {
            session
                .all_tabs()
                .position(|e| e.ghosttext_source.as_ref().is_some_and(|s| s.field_id == Some(id)))
        });
        let attempt =
            resume_attempt.map_or_else(String::new, |n| format!(" ({n}/{MAX_RECONNECT_ATTEMPTS})"));
        let index = if resume {
            let Some(index) = existing else { return };
            let editor = session.all_tabs_mut().nth(index).unwrap();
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
                return;
            }
            index
        } else {
            if existing.is_some() {
                return;
            }
            session.switch_to_ghosttext();
            session.add(None).unwrap();
            session.panes.active()
        };
        let editor = session.all_tabs_mut().nth(index).unwrap();
        editor.ghosttext_connected = true;
        if !resume {
            editor.ghosttext_source = Some(GhostTextSource { host, page_url, field_id });
            editor.accept_disk_text(&text);
            if let Some(selection) = selection {
                editor.set_external_selection(selection.to_bytes(editor.buffer.text()));
            }
            // A nonempty browser selection can switch the editor to Select.
            editor.set_mode(Mode::Normal);
        }
        editor.msg = if resume {
            format!("GhostText reconnected{attempt}")
        } else {
            "GhostText connected".into()
        };
        let document = editor.buffer.document_id().clone();
        self.ghosttext.reconnect.remove(&document);
        let favicon = favicon
            .as_deref()
            .and_then(|icon| ghosttext_favicon(icon, &mut self.ghosttext.images));
        if field_id.is_some() {
            let _ = outgoing.try_send(EditorUpdate::Accept);
        }
        self.ghosttext.fields.insert(
            document.clone(),
            GhostField {
                incoming,
                outgoing,
                last: editor.buffer.document(),
                last_selection: editor.external_selection(),
                can_focus,
                can_submit,
                favicon,
            },
        );
        if resume {
            session.route_resumed_ghosttext(&document);
        } else {
            self.focus_editor(tx);
            self.handle.focus();
        }
        self.changed(tx);
    }

    pub(super) fn sync_ghosttext(&mut self) {
        let session = self.session.get_mut();
        self.ghosttext.fields.retain(|id, _| {
            session
                .all_tabs()
                .any(|e| e.ghosttext_connected && e.buffer.document_id() == id)
        });
        if self.ghosttext.polling || self.ghosttext.fields.is_empty() {
            return;
        }
        let handle = self.handle.clone();
        self.ghosttext.polling = spawn_after("ghosttext", Duration::from_millis(40), move || {
            handle.update_if(|v, tx| {
                v.ghosttext.polling = false;
                let changed = v.poll_ghosttext(tx);
                v.sync_ghosttext();
                changed
            });
        })
        .is_ok();
    }

    fn poll_ghosttext(&mut self, tx: &mut Tx) -> bool {
        let session = self.session.get_mut();
        let mut activate = None;
        let mut changed = false;
        let mut draft_changed = false;
        let mut disconnected = false;
        let panes = session.panes;
        for (index, editor) in session.all_tabs_mut().enumerate() {
            let document = editor.buffer.document_id();
            let Some(field) = self.ghosttext.fields.get_mut(document) else {
                continue;
            };
            match field.incoming.try_recv() {
                Ok(update) => {
                    changed = true;
                    if let Some(can_submit) = update.can_submit {
                        field.can_submit = can_submit;
                    }
                    if let Some(source) = &mut editor.ghosttext_source
                        && let Some(current) = &source.page_url
                        && let Some(url) = update.redirected_page_url(current)
                    {
                        source.page_url = Some(url.to_owned());
                        draft_changed = true;
                    }
                    if let Some(text) = update.text {
                        if text != editor.buffer.text() {
                            editor.accept_disk_text(&text);
                            editor.msg = "GhostText updated from browser".into();
                            draft_changed = true;
                        }
                        field.last = editor.buffer.document();
                    }
                    if let Some(selection) = update.selections.first() {
                        editor.set_external_selection(selection.to_bytes(editor.buffer.text()));
                        field.last_selection = editor.external_selection();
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
                        activate = Some(editor.buffer.document_id().clone());
                    }
                }
                Err(TryRecvError::Closed) => {
                    changed = true;
                    editor.ghosttext_connected = false;
                    editor.msg = "GhostText disconnected".into();
                    disconnected |= !panes.tabs().contains(&index);
                    if editor.ghosttext_source.as_ref().is_some_and(|s| s.field_id.is_some()) {
                        let start = Instant::now();
                        self.ghosttext.reconnect.insert(document.clone(), start);
                        let handle = self.handle.clone();
                        // Allow the extension's five attempts and exponential backoff.
                        let _ =
                            spawn_after("ghosttext-resume", Duration::from_secs(32), move || {
                                handle.update_if(move |v, _| {
                                    let pending = &mut v.ghosttext.reconnect;
                                    let count = pending.len();
                                    pending.retain(|_, since| *since > start);
                                    pending.len() != count
                                });
                            });
                    }
                }
                Err(TryRecvError::Empty) => {
                    let selection = editor.external_selection();
                    let text = editor.buffer.document();
                    let same = text.is_instance(&field.last);
                    if same && selection == field.last_selection {
                        continue;
                    }
                    let text_changed = !same && text != field.last;
                    if (text_changed || selection != field.last_selection)
                        && field
                            .outgoing
                            .try_send(State {
                                text: text_changed.then(|| editor.buffer.snapshot()),
                                selection: Selection::from_bytes(
                                    editor.buffer.text(),
                                    selection.clone(),
                                ),
                            })
                            .is_err()
                    {
                        continue;
                    }
                    field.last = text;
                    field.last_selection = selection;
                }
            }
        }
        if disconnected {
            session.active().msg = "GhostText disconnected".into();
        }
        if let Some(document) = &activate
            && self.session.get_mut().select_ghosttext_tab(document)
        {
            self.focus_editor(tx);
            self.handle.focus();
        }
        if draft_changed || activate.is_some() {
            self.changed(tx);
        } else if changed {
            self.update_suggestions();
        }
        changed
    }

    pub(super) fn focus_browser_field(&mut self, tab: usize) {
        let editor = &mut self.session.get_mut().tabs[tab];
        let field = self.ghosttext.fields.get(editor.buffer.document_id());
        if let Some(field) = field.filter(|field| field.can_focus) {
            let outgoing = field.outgoing.clone();
            if let Some(listener) = &self.ghosttext.listener {
                listener.runtime.spawn(async move {
                    let _ = outgoing.send(EditorUpdate::Focus).await;
                });
            }
        } else {
            editor.msg = if field.is_some() {
                "GhostText: returning to the browser requires the patched extension"
            } else {
                "GhostText: no connected browser field for this tab"
            }
            .into();
        }
    }

    pub(super) fn submit_browser_field(&mut self) {
        let editor = self.session.get_mut().active();
        let Some(field) = self.ghosttext.fields.get(editor.buffer.document_id()) else {
            editor.msg = "GhostText: no connected browser field for this tab".into();
            return;
        };
        editor.msg = if !field.can_submit {
            "GhostText: this connection does not support form submission"
        } else if editor.has_japanese_preedit() {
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
    }
}

#[test]
fn ghosttext_connect_and_resume_keep_scratch_drafts_separate() {
    use rune::Env;
    use untitled_app::{editor::session::Session, test_support::tempdir};

    let dir = tempdir().unwrap();
    let db = dir.path().join("session.sqlite");
    let field = Uuid::new_v4();
    for (resume, background) in [(false, false), (true, false), (true, true)] {
        let mut session = Session::open_locked(&db, vec![], |_| {}).unwrap();
        if !resume {
            session.active().replace(0, 0, "first");
            session.new_scratch();
            assert!(session.active().mode() == Mode::Insert);
            session.active().replace(0, 0, "second");
        } else {
            session.active().set_mode(Mode::Insert);
            if background {
                session.open_folder(dir.path()).unwrap();
            }
        }
        let mut rt =
            app(session, db.clone(), None).headless_runtime((900., 520.), Env::new(true, 1.));
        rt.frame(0.);
        let (browser, incoming) = bounded(1);
        let (outgoing, replies) = bounded(1);
        let connection = Connection {
            text: "browser".into(),
            selection: Some(Selection::from_bytes("browser", 1..4)),
            host: Some("example.org".into()),
            page_url: Some("https://example.org/".into()),
            field_id: Some(field.to_string()),
            resume,
            resume_attempt: resume.then_some(1),
            favicon: None,
            can_focus: true,
            can_submit: false,
            incoming,
            outgoing,
        };
        rt.update(|s, tx| s.connect_ghosttext(connection, tx));
        rt.frame(0.1);
        assert!(matches!(replies.try_recv(), Ok(EditorUpdate::Accept)));
        if background {
            assert_eq!(rt.state.session.get_mut().project_root(), Some(dir.path()));
            browser.try_send(from_str(r#"{"activate":true}"#).unwrap()).unwrap();
            rt.update(|s, tx| assert!(s.poll_ghosttext(tx)));
        }
        let s = rt.state.session.get_mut();
        assert_eq!(s.workspace_name(), "GhostText", "resume={resume}");
        assert_eq!(s.tabs.len(), 1);
        assert!(s.active().ghosttext_connected);
        assert_eq!(s.active().buffer.text(), "browser");
        if resume {
            assert!(s.active().mode() == Mode::Insert);
        } else {
            assert!(s.active().mode() == Mode::Normal);
            assert_eq!(s.active().external_selection(), 1..4);
        }
        s.persist(&db).unwrap();
        s.select_workspace(0).unwrap();
        assert_eq!(s.tabs.len(), 2);
        assert_eq!(s.tabs[0].buffer.text(), "first");
        assert_eq!(s.tabs[1].buffer.text(), "second");
    }
}

#[test]
fn ghosttext_retries_edits_without_echoing_unchanged_text() {
    use rune::Env;
    use untitled_app::{editor::session::Session, test_support::tempdir};

    let dir = tempdir().unwrap();
    let db = dir.path().join("session.sqlite");
    let session = Session::open_locked(&db, vec![], |_| {}).unwrap();
    let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
    rt.frame(0.);
    let (browser, incoming) = bounded(1);
    let (outgoing, replies) = bounded(1);
    let connection = Connection {
        text: "abc".into(),
        selection: None,
        host: None,
        page_url: None,
        field_id: None,
        resume: false,
        resume_attempt: None,
        favicon: None,
        can_focus: false,
        can_submit: false,
        incoming,
        outgoing,
    };
    rt.update(|s, tx| {
        s.connect_ghosttext(connection, tx);
        s.session.get_mut().active().set_mode(Mode::Insert);
        s.session.get_mut().active().set_external_selection(1..1);
        s.poll_ghosttext(tx);
        // Leave the selection in the single-slot queue for the first edit poll.
        s.session.get_mut().active().replace(0, 1, "x");
        assert_eq!(s.session.get_mut().active().buffer.text(), "xbc");
        s.poll_ghosttext(tx);
        assert!(matches!(replies.try_recv(), Ok(State { text: None, selection })
            if selection.to_bytes("abc") == (1..1)));
        s.poll_ghosttext(tx);
        assert!(matches!(replies.try_recv(), Ok(State { text: Some(text), .. })
            if text.as_str() == "xbc"));
        let editor = s.session.get_mut().active();
        assert_eq!(Arc::strong_count(editor.buffer.shared_text()), 1);
        let selection = editor.external_selection();
        editor.replace(0, 1, "a");
        editor.replace(0, 1, "x");
        assert_eq!(editor.buffer.text(), "xbc");
        editor.set_external_selection(selection);
        s.poll_ghosttext(tx);
        assert!(replies.is_empty());

        let update = r#"{"text":"browser","selections":[{"start":1,"end":4}]}"#;
        browser.try_send(from_str(update).unwrap()).unwrap();
        assert!(s.poll_ghosttext(tx));
        s.poll_ghosttext(tx);
        assert!(replies.is_empty());
        let editor = s.session.get_mut().active();
        assert_eq!(editor.buffer.text(), "browser");
        editor.set_mode(Mode::Insert);
        editor.set_external_selection(0..0);
        editor.replace(0, 1, "x");
        editor.replace(0, 1, "b");
        assert_eq!(editor.buffer.text(), "browser");
        editor.set_external_selection(2..5);
        s.poll_ghosttext(tx);
        assert!(matches!(replies.try_recv(), Ok(State { text: None, selection })
            if selection.to_bytes("browser") == (2..5)));
    });
}

#[test]
fn activation_of_a_field_outside_ghosttext_keeps_the_current_tab() {
    use rune::{Env, Key, KeyEvent, Mods};
    use untitled_app::{editor::session::Session, test_support::tempdir};

    let dir = tempdir().unwrap();
    let db = dir.path().join("session.sqlite");
    let mut session = Session::open_locked(&db, vec![], |_| {}).unwrap();
    // Recreate a reconnected field whose restored draft is still in Scratch.
    let editor = session.active();
    editor.ghosttext_connected = true;
    let document = editor.buffer.document_id().clone();
    let (browser, incoming) = bounded(1);
    let (outgoing, _replies) = bounded(1);
    let field = GhostField {
        incoming,
        outgoing,
        last: editor.buffer.document(),
        last_selection: editor.external_selection(),
        can_focus: false,
        can_submit: false,
        favicon: None,
    };
    session.new_scratch();
    let current = session.active().buffer.document_id().clone();
    let mut rt = app(session, db, None).headless_runtime((900., 520.), Env::new(true, 1.));
    rt.frame(0.);
    rt.state.ghosttext.fields.insert(document, field);
    browser.try_send(from_str(r#"{"activate":true}"#).unwrap()).unwrap();
    rt.update(|s, tx| assert!(s.poll_ghosttext(tx)));
    rt.frame(0.1);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::NONE });
    rt.frame(0.2);
    drop(browser);
    rt.update(|s, tx| assert!(s.poll_ghosttext(tx)));
    let s = rt.state.session.get_mut();
    assert_eq!(s.workspace_name(), "Scratch");
    assert!(s.active().buffer.document_id() == &current);
}
