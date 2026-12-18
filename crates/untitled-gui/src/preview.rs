#[cfg(all(test, unix))]
use std::os::unix::fs::symlink;
use std::{
    collections::HashMap,
    convert::Infallible,
    io::Result,
    mem::take,
    net::{Ipv4Addr, TcpListener},
    path::{Component, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    extract::{Path, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response, Sse, sse::Event},
    routing::get,
    serve,
};
#[cfg(test)]
use image::DynamicImage;
use image::{ImageFormat, guess_format};
#[cfg(test)]
use reqwest::Client;
#[cfg(test)]
use reqwest::Url;
use rune::{El, GrowthSpec, ScrollSpec, Tx, col, row};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit, ScrollBar, glyphs::COPY};
use serde_json::to_string;
#[cfg(test)]
use tempfile::tempdir;
use tokio::{
    net,
    runtime::{Builder, Runtime},
    sync::watch::{Receiver, Sender, channel},
    task::spawn_blocking,
    time::sleep,
};
use tokio_stream::{StreamExt, wrappers::WatchStream};
use untitled_core::editor::{DocumentId, Editor, TextVersion};
use untitled_markdown::{HtmlTarget, LocatedSection, located_sections};
use uuid::Uuid;

use crate::{Workspace, inline_images::read_local, markdown::MarkdownView};

struct Page {
    document: PathBuf,
    html: Receiver<Arc<String>>,
}

type Pages = Arc<Mutex<HashMap<String, Page>>>;

async fn page(State(pages): State<Pages>, Path(id): Path<String>) -> Response {
    if !pages.lock().unwrap().contains_key(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    (
        [
            (
                "content-security-policy",
                "default-src 'none'; img-src 'self'; script-src 'unsafe-inline'; \
                style-src 'self' 'unsafe-inline'; connect-src 'self'; base-uri 'none'; \
                frame-ancestors 'none'; form-action 'none'",
            ),
            ("referrer-policy", "no-referrer"),
            ("cache-control", "no-store"),
        ],
        Html(include_str!("preview.html")),
    )
        .into_response()
}

fn local_image(document: &std::path::Path, name: &str) -> Option<(&'static str, Vec<u8>)> {
    let path = std::path::Path::new(name);
    if !document.is_absolute()
        || name.contains([':', '\\', '\0'])
        || !path.components().all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }
    let format = ImageFormat::from_path(path).ok()?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        return None;
    }
    let root = document.parent()?.canonicalize().ok()?;
    let file = root.join(path).canonicalize().ok()?;
    if !file.starts_with(root) {
        return None;
    }
    let bytes = read_local(file).ok()?;
    (guess_format(&bytes).ok()? == format).then_some((format.to_mime_type(), bytes))
}

async fn image(State(pages): State<Pages>, Path((id, name)): Path<(String, String)>) -> Response {
    let Some(document) = pages.lock().unwrap().get(&id).map(|page| page.document.clone()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(Some((mime, bytes))) = spawn_blocking(move || local_image(&document, &name)).await
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            ("content-type", mime),
            ("x-content-type-options", "nosniff"),
            ("cache-control", "no-store"),
        ],
        bytes,
    )
        .into_response()
}

async fn events(State(pages): State<Pages>, Path(id): Path<String>) -> Response {
    let Some(rx) = pages.lock().unwrap().get(&id).map(|page| page.html.clone()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    Sse::new(
        WatchStream::new(rx).map(|html| {
            Ok::<_, Infallible>(Event::default().data(to_string(html.as_str()).unwrap()))
        }),
    )
    .keep_alive(Default::default())
    .into_response()
}

struct Server {
    port: u16,
    pages: Pages,
    runtime: Runtime,
}
impl Server {
    fn start() -> Result<Self> {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = socket.local_addr()?.port();
        socket.set_nonblocking(true)?;
        let runtime = Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
        let pages = Pages::default();
        let router = Router::new()
            .route(
                "/assets/github-markdown.css",
                get(async || {
                    (
                        [("content-type", "text/css; charset=utf-8")],
                        concat!(
                            "/*\n",
                            include_str!("../../../assets/preview/LICENSE-github-markdown-css"),
                            "\n",
                            include_str!("../../../assets/preview/LICENSE-gh-mdp"),
                            "\nAlert icons adapted from Primer Octicons (https://github.com/primer/octicons)\n",
                            include_str!("../../../assets/preview/LICENSE-octicons"),
                            "\n*/\n",
                            include_str!("../../../assets/preview/github-markdown.min.css")
                        ),
                    )
                }),
            )
            .route("/{id}/", get(page))
            .route("/{id}/events", get(events))
            .route("/{id}/{*name}", get(image))
            .with_state(pages.clone());
        let listener = {
            let _enter = runtime.enter();
            net::TcpListener::from_std(socket)?
        };
        runtime.spawn(async move {
            let _ = serve(listener, router).await;
        });
        Ok(Self { port, pages, runtime })
    }
}

struct Preview {
    version: TextVersion,
    seen: bool,
    id: String,
    url: String,
    source: Sender<Arc<String>>,
}

#[derive(Default)]
pub struct Previews {
    embedded: Option<(TextVersion, Vec<LocatedSection>)>,
    server: Option<Server>,
    tabs: HashMap<DocumentId, Preview>,
}

#[test]
fn long_preview_windows_sections_and_table_rows() {
    for (source, first, last) in [
        ("## Topic\n\nText\n\n".repeat(250), "section-0", "section-499"),
        (format!("| h |\n|---|\n{}", "| cell |\n".repeat(500)), "row-0", "row-499"),
    ] {
        let mut rt = crate::tests::editor(&source);
        rt.update(|s, tx| s.toggle(crate::Panel::Preview, tx));
        for _ in 0..5 { rt.frame(0.02); }
        assert!(rt.find(first).is_some(), "{first}");
        assert!(rt.find(last).is_none(), "{last}");
        rt.update(|_, tx| tx.scroll_to_bottom_instant("preview"));
        for _ in 0..10 { rt.frame(0.02); }
        assert!(rt.find(last).is_some(), "{last}");
        assert!(rt.find(first).is_none(), "{first}");
    }
}

fn with_copy(card: El, source: &str, kit: &Kit) -> El {
    let code = source.to_owned();
    let copy = IconButton::new(&COPY)
        .label("Copy code")
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |_: &mut Workspace, tx: &mut Tx| tx.copy(code.clone()))
        .build(kit);
    row().w_full().child(col().grow(1.).min_w(0.).child(card)).child(copy)
}

impl Workspace {
    pub fn open_preview_link(&mut self, url: &str, tx: &mut Tx) {
        if self.composing() {
            return;
        }
        match self.session.get_mut().open_destination(url) {
            Ok(outcome) => self.finish(outcome, tx),
            Err(err) => self.session.get_mut().active().msg = err.to_string(),
        }
    }

    pub fn embedded_preview(&self, editor: &Editor, kit: &Kit, width: f32) -> El {
        let mut previews = self.previews.borrow_mut();
        let version = editor.buffer.text_version();
        if previews.embedded.as_ref().is_none_or(|(v, _)| v != version) {
            previews.embedded = Some((version.clone(), located_sections(editor.buffer.text())));
        }
        let (_, blocks) = previews.embedded.as_ref().unwrap();
        let view = MarkdownView::new(kit, width, None);
        let panel = col()
            .key("preview")
            .w_full()
            .h_full()
            .fill(view.paper)
            .px(8.)
            .py(8.)
            .scroll(ScrollSpec { stick_bottom: false });
        let kit_for_row = kit.clone();
        let sections = col().key("sections").w_full().gap(16.).growth(GrowthSpec::default())
            .virtual_rows(blocks.len(), 56., |_: &Workspace, i| format!("section-{i}").into(),
                move |s, i| {
                    let session = s.session.borrow();
                    let editor = &session.tabs[session.panes.active()];
                    let cache = s.previews.borrow();
                    let (_, blocks) = cache.embedded.as_ref().unwrap();
                    s.preview_section(editor, &kit_for_row, &view, i, &blocks[i])
                });
        panel.child(sections).scroll_bar(kit)
    }

    fn preview_section(
        &self,
        editor: &Editor,
        kit: &Kit,
        view: &MarkdownView,
        i: usize,
        block: &LocatedSection,
    ) -> El {
        view.render(
            col().w_full(),
            std::slice::from_ref(&block.section),
            |md, _| {
                let version = editor.buffer.text_version().clone();
                let code = kit.clone();
                let diff = kit.clone();
                md.images(self.preview_images(editor))
                    .code_frame(move |card, frame| with_copy(card, frame.source, &code))
                    .diff_frame(move |card, frame| with_copy(card, frame.source, &diff))
                    .on_link_tx(|s: &mut Workspace, url, tx| {
                        s.open_preview_link(url, tx);
                        s.changed(tx);
                    })
                    .on_link_secondary(|s: &mut Workspace, url, point, tx| {
                        s.editor_menu = Some(crate::context::Menu::PreviewLink(point, url.into()));
                        s.changed(tx);
                    })
                    .on_task_tx(move |s: &mut Workspace, _, offset, _, tx| {
                        if s.composing() {
                            return;
                        }
                        let ed = s.session.get_mut().active();
                        if ed.buffer.text_version() == &version
                            && let Some((cached, blocks)) = &s.previews.get_mut().embedded
                            && cached == &version
                            && let Some(at) = blocks[i].source_byte(offset)
                        {
                            ed.toggle_task_at(at + 1);
                            s.changed(tx);
                        }
                    })
            },
        )
    }
}

impl Previews {
    pub fn url(&self, editor: &Editor) -> Option<String> {
        self.tabs.get(editor.buffer.document_id()).map(|preview| preview.url.clone())
    }
    pub fn open(&mut self, editor: &Editor) -> Result<String> {
        if let Some(url) = self.url(editor) {
            return Ok(url);
        }
        if self.server.is_none() {
            self.server = Some(Server::start()?);
        }
        let server = self.server.as_ref().unwrap();
        let id = Uuid::new_v4().to_string();
        let url = format!("http://127.0.0.1:{}/{id}/", server.port);
        let (source, mut text) = channel(editor.buffer.snapshot());
        let (output, rx) = channel(Arc::default());
        server
            .pages
            .lock()
            .unwrap()
            .insert(id.clone(), Page { document: editor.path.clone(), html: rx });
        server.runtime.spawn(async move {
            loop {
                let snapshot = text.borrow_and_update().clone();
                let Ok(html) = spawn_blocking(move || HtmlTarget::Preview.render(&snapshot)).await
                else {
                    break;
                };
                if output.send(Arc::new(html)).is_err() || text.changed().await.is_err() {
                    break;
                }
                sleep(Duration::from_millis(60)).await;
            }
        });
        self.tabs.insert(
            editor.buffer.document_id().clone(),
            Preview {
                version: editor.buffer.text_version().clone(),
                seen: false,
                id,
                url: url.clone(),
                source,
            },
        );
        Ok(url)
    }
    pub fn sync(&mut self, editors: &[Editor]) {
        let Some(server) = &self.server else { return };
        for editor in editors {
            let Some(preview) = self.tabs.get_mut(editor.buffer.document_id()) else { continue };
            preview.seen = true;
            let mut pages = server.pages.lock().unwrap();
            let page = pages.get_mut(&preview.id).unwrap();
            if &preview.version != editor.buffer.text_version() || page.document != editor.path {
                page.document.clone_from(&editor.path);
                preview.version = editor.buffer.text_version().clone();
                preview.source.send_replace(editor.buffer.snapshot());
            }
        }
        self.tabs.retain(|_, preview| {
            let live = take(&mut preview.seen);
            if !live {
                server.pages.lock().unwrap().remove(&preview.id);
            }
            live
        });
        if self.tabs.is_empty()
            && let Some(server) = self.server.take()
        {
            server.runtime.shutdown_background();
        }
    }
}

#[test]
fn preview_serves_only_local_images_for_live_documents() -> Result<()> {
    use std::fs;

    let root = tempdir()?;
    let dir = root.path().join("notes");
    fs::create_dir_all(dir.join("images"))?;
    let file = dir.join("images/猫 1.png");
    DynamicImage::new_rgb8(3, 2).save(&file).unwrap();
    fs::copy(&file, root.path().join("outside.png"))?;
    fs::write(dir.join("fake.png"), "<script>alert(1)</script>")?;
    #[cfg(unix)]
    symlink(root.path().join("outside.png"), dir.join("link.png"))?;

    let mut previews = Previews::default();
    let mut editors = [Editor::default(), Editor::default()];
    let url = Url::parse(&previews.open(&editors[0])?).unwrap();
    let other = previews.open(&editors[1])?;
    let client = Client::builder().no_proxy().build().unwrap();
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let get = |path: &str| runtime.block_on(client.get(url.join(path).unwrap()).send()).unwrap();
    let src = "./images/猫%201.png";
    let page = get("");
    assert!(
        page.headers()["content-security-policy"].to_str().unwrap().contains("img-src 'self';")
    );
    assert_eq!(get(src).status(), StatusCode::NOT_FOUND);

    editors[0].path = dir.join("note.md");
    previews.sync(&editors);
    let response = get(src);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(runtime.block_on(response.bytes()).unwrap(), fs::read(file)?);
    for path in ["..%2Foutside.png", "link.png", "fake.png", &format!("{other}{src}")] {
        assert_eq!(get(path).status(), StatusCode::NOT_FOUND, "{path}");
    }
    previews.sync(&editors[1..]);
    assert_eq!(get(src).status(), StatusCode::NOT_FOUND);
    Ok(())
}

#[test]
fn previews_follow_documents_across_edits_reordering_and_close() -> Result<()> {
    let mut previews = Previews::default();
    let mut editors = [Editor::default(), Editor::default()];
    let first = previews.open(&editors[0])?;
    let second = previews.open(&editors[1])?;
    assert_ne!(first, second);
    editors.swap(0, 1);
    editors[1].replace(0, 0, "# 猫");
    previews.sync(&editors);
    assert_eq!(previews.open(&editors[1])?, first);
    let source =
        |editor: &Editor| previews.tabs[editor.buffer.document_id()].source.borrow().clone();
    assert_eq!(source(&editors[1]).as_str(), "# 猫");
    assert!(source(&editors[0]).is_empty());
    previews.sync(&editors[..1]);
    assert_eq!(previews.url(&editors[0]), Some(second));
    assert!(previews.url(&editors[1]).is_none());
    assert_eq!(previews.server.as_ref().unwrap().pages.lock().unwrap().len(), 1);
    previews.sync(&[]);
    assert!(previews.server.is_none());
    Ok(())
}
