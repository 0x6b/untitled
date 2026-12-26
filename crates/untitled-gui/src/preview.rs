mod proposal;

#[cfg(all(test, unix))]
use std::os::unix::fs::symlink;
use std::{
    cell::Cell,
    collections::HashMap,
    convert::Infallible,
    io::Result,
    mem::take,
    net::{Ipv4Addr, TcpListener},
    path::{Component, PathBuf},
    rc::Rc,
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
use proposal::Proposal;
#[cfg(test)]
use reqwest::Client;
#[cfg(test)]
use reqwest::Url;
#[cfg(test)]
use rune::WheelEvent;
use rune::{Color, El, GrowthSpec, ScrollSource, ScrollSpec, Tx, col, row};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit, ScrollBar, markdown::Rendered};
use serde_json::to_string;
#[cfg(test)]
use tempfile::tempdir;
use tokio::{
    net,
    runtime::Handle,
    sync::{
        oneshot,
        watch::{Receiver, Sender, channel},
    },
    task::{JoinHandle, spawn_blocking},
    time::sleep,
};
use tokio_stream::{StreamExt, wrappers::WatchStream};
use untitled_app::editor::{DocumentId, Editor, Pending, TextVersion, remote::ProjectImages};
use untitled_markdown::{HtmlTarget, LocatedSection, PREVIEW_CSS, Section};
use uuid::Uuid;

#[cfg(test)]
use crate::tests;
use crate::{
    Mode, Panel, Workspace,
    context::Menu,
    icons::COPY,
    inline_images::read_local,
    markdown::MarkdownView,
    review::{ReviewCard, source_changes},
    view::{Metrics, solid_background},
};

struct Page {
    document: PathBuf,
    project: Option<ProjectImages>,
    html: Receiver<Arc<String>>,
    closed: Receiver<()>,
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
    let Some((document, project, mut closed)) = pages
        .lock()
        .unwrap()
        .get(&id)
        .map(|page| (page.document.clone(), page.project.clone(), page.closed.clone()))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let result = if let Some(project) = project {
        let Ok(
            format @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif),
        ) = ImageFormat::from_path(&name)
        else {
            return StatusCode::NOT_FOUND.into_response();
        };
        tokio::select! {
            _ = closed.changed() => None,
            result = project.read(&name) => result.ok()
                .filter(|bytes| guess_format(bytes).ok() == Some(format))
                .map(|bytes| (format.to_mime_type(), bytes)),
        }
    } else {
        spawn_blocking(move || local_image(&document, &name))
            .await
            .ok()
            .flatten()
    };
    let Some((mime, bytes)) = result else {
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
    runtime: Handle,
    _shutdown: oneshot::Sender<()>,
}
impl Server {
    fn start() -> Result<Self> {
        let runtime = untitled_runtime::network()?;
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = socket.local_addr()?.port();
        socket.set_nonblocking(true)?;
        let pages = Pages::default();
        let router = Router::new()
            .route(
                "/assets/github-markdown.css",
                get(async || ([("content-type", "text/css; charset=utf-8")], PREVIEW_CSS)),
            )
            .route("/{id}/", get(page))
            .route("/{id}/events", get(events))
            .route("/{id}/{*name}", get(image))
            .with_state(pages.clone());
        let listener = {
            let _enter = runtime.enter();
            net::TcpListener::from_std(socket)?
        };
        let (shutdown, stopped) = oneshot::channel();
        runtime.spawn(async move {
            let _ = serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
        });
        Ok(Self { port, pages, runtime, _shutdown: shutdown })
    }
}

struct Preview {
    version: TextVersion,
    seen: bool,
    id: String,
    url: String,
    source: Sender<Mutex<Option<Arc<String>>>>,
    renderer: JoinHandle<()>,
    _close: Sender<()>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        // Drop the HTML sender to end SSE streams even during a blocking render.
        self.renderer.abort();
    }
}

#[derive(Default)]
pub struct Previews {
    pub prefix: Pending,
    proposal: Option<Proposal>,
    pub(super) editor_position: Option<(DocumentId, usize)>,
    pub(super) visible_start: usize,
    pub(super) keyboard_scroll: bool,
    viewport_y: f32,
    pub(super) viewport_height: f32,
    scroll: Rc<Cell<Option<f32>>>,
    heights: HashMap<usize, f32>,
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
        let mut rt = tests::editor(&source);
        let owners = Arc::strong_count(rt.state.session.get_mut().active().buffer.shared_text());
        rt.update(|s, tx| s.toggle(Panel::Preview, tx));
        for _ in 0..5 {
            rt.frame(0.02);
        }
        assert_eq!(
            Arc::strong_count(rt.state.session.get_mut().active().buffer.shared_text()),
            owners
        );
        assert!(rt.find(first).is_some(), "{first}");
        assert!(rt.find(last).is_none(), "{last}");
        rt.update(|_, tx| tx.scroll_to_bottom_instant("preview"));
        for _ in 0..10 {
            rt.frame(0.02);
        }
        assert!(rt.find(last).is_some(), "{last}");
        assert!(rt.find(first).is_none(), "{first}");
        assert_eq!(rt.state.session.get_mut().active().top, 0);
        rt.wheel_event(WheelEvent::new(0., 150.).at(580., 120.));
        for _ in 0..10 {
            rt.frame(0.02);
        }
        let ed = rt.state.session.get_mut().active();
        assert!(ed.top > 400, "expected editor near the last section: {}", ed.top);
    }
}

fn section_rows(ed: &Editor, blocks: &[LocatedSection], i: usize) -> (usize, usize) {
    let layout = ed.buffer.layout(ed.wrap_cols);
    let start = layout.at(blocks[i].start).row;
    let end = blocks
        .get(i + 1)
        .map_or_else(|| layout.last_row() + 1, |next| layout.at(next.start).row);
    (start, end.saturating_sub(start).max(1))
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
    pub fn reveal_preview(&mut self, at: usize, tx: &mut Tx) {
        self.previews.get_mut().keyboard_scroll = false;
        if self.session.get_mut().active().reading
            && let Some((_, blocks)) = &self.previews.get_mut().embedded
        {
            let i = blocks.partition_point(|b| b.start <= at).saturating_sub(1);
            tx.scroll_key_to(format!("section-{i}"), 8.);
        }
    }

    fn edit_preview(&mut self, i: usize, tx: &mut Tx) {
        let Some(p) = tx.press_point() else { return };
        let version = self.session.get_mut().active().buffer.text_version().clone();
        tx.text_at_in(
            format!("section-{i}"),
            p.window_x,
            p.window_y,
            false,
            move |s: &mut Workspace, hit, tx| {
                if !s.reading() {
                    return;
                }
                let ed = s.session.get_mut().active();
                let cache = s.previews.get_mut();
                let Some((cached, blocks)) = &cache.embedded else { return };
                if cached != &version
                    || ed.buffer.text_version() != &version
                    || ed.has_japanese_preedit()
                {
                    return;
                }
                let Some(block) = blocks.get(i) else { return };
                let change = cache.proposal.as_ref().and_then(|p| p.rows.get(&i));
                let at = change
                    .map(|c| c.at)
                    .or_else(|| {
                        hit.and_then(|hit| {
                            let (Section::Markdown(src) | Section::Heading(_, src)) =
                                &block.section
                            else {
                                return None;
                            };
                            let src =
                                src.as_deref().unwrap_or(&ed.buffer.text()[block.start..block.end]);
                            let rendered = Rendered::new(src);
                            let mut texts = rendered.texts();
                            let text = texts.next()?;
                            if texts.next().is_some() {
                                return None;
                            }
                            let start = hit.offset();
                            let end = start + text.get(start..)?.chars().next()?.len_utf8();
                            let range =
                                rendered.source_ranges(src, 0, start..end).into_iter().next()?;
                            block.source_byte(range.start)
                        })
                    })
                    .unwrap_or(block.start);
                ed.set_mode(Mode::Normal);
                ed.set_external_selection(at..at);
                s.toggle(Panel::Preview, tx);
                s.focus_editor(tx);
                s.changed(tx);
            },
        );
    }

    pub fn open_preview_link(&mut self, url: &str, tx: &mut Tx) {
        match self.session.get_mut().open_destination(url) {
            Ok(outcome) => self.finish(outcome, tx),
            Err(err) => self.session.get_mut().active().msg = err.to_string(),
        }
    }

    pub fn embedded_preview(&self, editor: &Editor, kit: &Kit, width: f32, m: Metrics) -> El {
        let mut previews = self.previews.borrow_mut();
        let position = (editor.buffer.document_id().clone(), editor.top);
        let moved = previews.editor_position.as_ref() != Some(&position);
        previews.editor_position = Some(position);
        let follow = Cell::new(moved && previews.proposal.is_none());
        let scroll = previews.scroll.clone();
        if moved {
            scroll.set(None);
            previews.keyboard_scroll = false;
        }
        let keyboard_scroll = previews.keyboard_scroll;
        let handle = self.handle.clone();
        let top = editor.top;
        let layout = editor.buffer.layout(editor.wrap_cols);
        let limit = (layout.last_row() + 2).saturating_sub(editor.rows.max(2));
        let byte = layout.row_start(top.min(layout.last_row()));
        if moved {
            previews.visible_start = byte;
        }
        let (_, blocks) = previews.embedded.as_ref().unwrap();
        let index = blocks.partition_point(|block| block.start <= byte).saturating_sub(1);
        let view = MarkdownView::preview(kit, width, m.font);
        let panel = solid_background(col(), view.paper)
            .key("preview")
            .w_full()
            .h_full()
            .px(8.)
            .py(8.)
            .on_layout_tx(|s: &mut Workspace, rect, tx| {
                let previews = s.previews.get_mut();
                previews.viewport_y = rect[1] + 8.;
                previews.viewport_height = rect[3];
                tx.live_only();
            })
            .scroll(ScrollSpec { stick_bottom: false })
            .on_scroll_offset(move |pos| {
                let height = pos.max[1];
                if height <= 0. {
                    return;
                }
                // Only the side receiving input drives the other. A programmatic scroll
                // must not round-trip through the editor's integer display rows.
                let direct = matches!(pos.source, ScrollSource::Direct | ScrollSource::Momentum)
                    || keyboard_scroll && matches!(pos.source, ScrollSource::Programmatic);
                let initial = follow.replace(false);
                if direct && limit > 0 {
                    scroll.set(Some((pos.offset[1] / height).clamp(0., 1.)));
                } else if initial && (top != 0 || pos.offset[1] != 0.) {
                    handle.update(move |s, tx| {
                        if s.session.get_mut().tabs.is_empty()
                            || !s.session.get_mut().active().reading
                        {
                            return;
                        }
                        let ed = s.session.get_mut().active();
                        let previews = s.previews.get_mut();
                        let Some((version, blocks)) = &previews.embedded else { return };
                        if ed.top != top
                            || version != ed.buffer.text_version()
                            || index >= blocks.len()
                        {
                            return;
                        }
                        if top == 0 {
                            tx.scroll_to_instant("preview", 0., 0.);
                        } else if top >= limit {
                            tx.scroll_to_bottom_instant("preview");
                        } else {
                            let (start, rows) = section_rows(ed, blocks, index);
                            let height = previews.heights.get(&index).copied().unwrap_or(56.);
                            let offset = height * top.saturating_sub(start) as f32 / rows as f32;
                            tx.scroll_key_to(format!("section-{index}"), 8. - offset);
                        }
                    });
                }
            });
        let kit_for_row = kit.clone();
        let sections = col()
            .key("sections")
            .w_full()
            .gap(16.)
            .growth(GrowthSpec::default())
            .virtual_rows(
                blocks.len().max(usize::from(previews.proposal.is_some())),
                56.,
                |_: &Workspace, i| format!("section-{i}").into(),
                move |s, i| {
                    let session = s.session.borrow();
                    let editor = &session.tabs[session.panes.active()];
                    let cache = s.previews.borrow();
                    let (version, blocks) = cache.embedded.as_ref().unwrap();
                    let mut section = col().w_full().gap(10.);
                    if version != editor.buffer.text_version() {
                        return section;
                    }
                    if let Some(block) = blocks.get(i) {
                        let content = match cache.proposal.as_ref().and_then(|p| p.rows.get(&i)) {
                            Some(change) => change.render(s, editor, &kit_for_row, &view, block),
                            None => s.preview_section(editor, &kit_for_row, &view, i, block),
                        };
                        let content = if let Some(&selected) =
                            cache.proposal.as_ref().and_then(|p| p.markers.get(&i))
                        {
                            let ink = Color::srgb(m.theme["review.mark"].fg.unwrap());
                            col()
                                .key(format!("review-mark-{i}"))
                                .w_full()
                                .pl(7.)
                                .border_sides(
                                    [0., 0., 0., 3.],
                                    if selected { ink } else { ink.alpha(0.52) },
                                )
                                .child(content)
                        } else {
                            content
                        };
                        section = section.child(content);
                    }
                    if let Some(p) = &cache.proposal
                        && p.anchor == i
                    {
                        let reviews = s.reviews.borrow();
                        let review = &reviews[editor.buffer.document_id()];
                        if p.rows.is_empty() && !review.preview().fixes.is_empty() {
                            section = section.child(source_changes(review, &kit_for_row, m));
                        }
                        let (card, _) =
                            review.card(&kit_for_row, m, (width - 16., f32::INFINITY), editor);
                        section = section.child(card);
                    }
                    section
                        .on_press(|s: &mut Workspace, tx: &mut Tx| {
                            if !s.reading() {
                                s.focus_editor(tx);
                                s.changed(tx);
                            }
                        })
                        .on_double_press(move |s: &mut Workspace, tx: &mut Tx| {
                            s.edit_preview(i, tx);
                        })
                        .on_layout_tx(move |s: &mut Workspace, rect, tx| {
                            let cache = s.previews.get_mut();
                            let height = rect[3] + 16.;
                            cache.heights.insert(i, height);
                            let fraction = (cache.viewport_y - rect[1]) / height;
                            let mut moved = false;
                            if (0.0..1.0).contains(&fraction)
                                && let Some((_, blocks)) = &cache.embedded
                                && let Some(block) = blocks.get(i)
                                && cache.visible_start != block.start
                            {
                                cache.visible_start = block.start;
                                moved = s.panels.outline;
                            }
                            if (0.0..1.0).contains(&fraction)
                                && let Some(progress) = cache.scroll.take()
                                && let Some((_, blocks)) = &cache.embedded
                                && i < blocks.len()
                            {
                                let ed = s.session.get_mut().active();
                                let (start, rows) = section_rows(ed, blocks, i);
                                let target = if progress == 0. {
                                    0
                                } else if progress == 1. {
                                    limit
                                } else {
                                    start + (rows as f32 * fraction).round() as usize
                                };
                                let old = ed.top;
                                ed.scroll_rows(target as isize - old as isize, 1);
                                if ed.top != old {
                                    cache.editor_position =
                                        Some((ed.buffer.document_id().clone(), ed.top));
                                    moved = true;
                                }
                            }
                            if moved {
                                tx.instant();
                            } else {
                                tx.live_only();
                            }
                        })
                },
            );
        let mut panel = panel;
        if let Some(p) = &previews.proposal {
            let i = p.anchor;
            panel = panel.child(
                col()
                    .absolute(0., 0.)
                    .key(format!("proposal-{:p}-{:?}", p.token.as_ptr(), p.active))
                    .on_mount(move |_: &mut Workspace, tx| {
                        tx.scroll_center_unless_visible_in_instant(
                            "preview",
                            format!("section-{i}"),
                        );
                    }),
            );
        }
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
        view.render_located(col().w_full(), block, editor.buffer.text(), |md, _| {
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
                    s.editor_menu = Some(Menu::PreviewLink(point, url.into()));
                    s.changed(tx);
                })
                .on_task_tx(move |s: &mut Workspace, _, offset, _, tx| {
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
        })
    }
}

impl Previews {
    pub fn url(&self, editor: &Editor) -> Option<String> {
        self.tabs
            .get(editor.buffer.document_id())
            .map(|preview| preview.url.clone())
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
        let (source, mut text) = channel(Mutex::new(Some(editor.buffer.snapshot())));
        let (output, rx) = channel(Arc::default());
        let (close, closed) = channel(());
        server.pages.lock().unwrap().insert(
            id.clone(),
            Page {
                document: editor.path.clone(),
                project: editor.project_images(),
                html: rx,
                closed,
            },
        );
        let renderer = server.runtime.spawn(async move {
            loop {
                // Take the pending snapshot so an idle preview doesn't force the next
                // edit to copy the entire manuscript. Only this renderer consumes it.
                let snapshot = text.borrow_and_update().lock().unwrap().take().unwrap();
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
                renderer,
                _close: close,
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
            let project = editor.project_images();
            if &preview.version != editor.buffer.text_version()
                || page.document != editor.path
                || page.project != project
            {
                page.project = project;
                page.document.clone_from(&editor.path);
                preview.version = editor.buffer.text_version().clone();
                preview
                    .source
                    .send_replace(Mutex::new(Some(editor.buffer.snapshot())));
            }
        }
        self.tabs.retain(|_, preview| {
            let live = take(&mut preview.seen);
            if !live {
                server.pages.lock().unwrap().remove(&preview.id);
            }
            live
        });
        if self.tabs.is_empty() {
            self.server = None;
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
    let runtime = untitled_runtime::network()?;
    let get = |path: &str| runtime.block_on(client.get(url.join(path).unwrap()).send()).unwrap();
    let src = "./images/猫%201.png";
    let page = get("");
    assert!(
        page.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("img-src 'self';")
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
fn closing_preview_window_ends_live_events_without_stopping_other_windows() -> Result<()> {
    let mut window = Previews::default();
    let mut other = Previews::default();
    let url = window.open(&Editor::default())?;
    let other_url = other.open(&Editor::default())?;
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    untitled_runtime::network()?.block_on(async {
        let events = client.get(format!("{url}events")).send().await.unwrap();
        assert_eq!(events.status(), StatusCode::OK);
        drop(window);
        events.bytes().await.unwrap();
        assert_eq!(client.get(other_url).send().await.unwrap().status(), StatusCode::OK);
    });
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
    let server = previews.server.as_ref().unwrap();
    let id = &previews.tabs[editors[1].buffer.document_id()].id;
    let mut html = server.pages.lock().unwrap()[id].html.clone();
    let runtime = untitled_runtime::network()?;
    for title in ["猫", "犬"] {
        editors[1].replace(0, editors[1].buffer.text().len(), title);
        previews.sync(&editors);
        assert_eq!(previews.open(&editors[1])?, first);
        runtime.block_on(async {
            let rendered =
                tokio::time::timeout(Duration::from_secs(5), html.wait_for(|s| s.contains(title)))
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(rendered.as_str(), HtmlTarget::Preview.render(title));
        });
        assert_eq!(Arc::strong_count(editors[1].buffer.shared_text()), 1);
    }
    let other = &previews.tabs[editors[0].buffer.document_id()];
    assert!(&other.version == editors[0].buffer.text_version());
    previews.sync(&editors[..1]);
    assert_eq!(previews.url(&editors[0]), Some(second));
    assert!(previews.url(&editors[1]).is_none());
    assert_eq!(previews.server.as_ref().unwrap().pages.lock().unwrap().len(), 1);
    previews.sync(&[]);
    assert!(previews.server.is_none());
    Ok(())
}
