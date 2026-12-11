use std::{
    collections::HashMap,
    convert::Infallible,
    io::Result,
    net::{Ipv4Addr, TcpListener},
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
use pulldown_cmark::{Event as Md, Options, Parser, Tag, Tag::Link, html::push_html};
use serde_json::to_string;
use tokio::{
    net,
    runtime::{Builder, Runtime},
    sync::watch::{Receiver, Sender, channel},
    task::spawn_blocking,
    time::sleep,
};
use tokio_stream::{StreamExt, wrappers::WatchStream};
use untitled_core::editor::Editor;
use uuid::Uuid;

fn markdown(text: &str) -> String {
    let events = Parser::new_ext(
        text,
        Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH,
    )
    .map(|event| match event {
        Md::Html(raw) | Md::InlineHtml(raw) => Md::Text(raw),
        Md::Start(Tag::Link { link_type, dest_url, title, id })
            if !["https://", "http://", "mailto:", "#"]
                .iter()
                .any(|s| dest_url.starts_with(s)) =>
        {
            Md::Start(Link { link_type, dest_url: "#".into(), title, id })
        }
        other => other,
    });
    let mut out = String::new();
    push_html(&mut out, events);
    out
}

type Pages = Arc<Mutex<HashMap<String, Receiver<Arc<String>>>>>;

async fn page(State(pages): State<Pages>, Path(id): Path<String>) -> Response {
    if !pages.lock().unwrap().contains_key(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    ([ ("content-security-policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'"), ("referrer-policy", "no-referrer"), ("cache-control", "no-store") ], Html(include_str!("preview.html"))).into_response()
}

async fn events(State(pages): State<Pages>, Path(id): Path<String>) -> Response {
    let Some(rx) = pages.lock().unwrap().get(&id).cloned() else {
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
                            "\n*/\n",
                            include_str!("../../../assets/preview/github-markdown.min.css")
                        ),
                    )
                }),
            )
            .route("/{id}", get(page))
            .route("/{id}/events", get(events))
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

struct Tab {
    document: Rc<()>,
    version: Rc<()>,
    id: String,
    url: String,
    source: Sender<Arc<String>>,
}

#[derive(Default)]
pub struct Previews {
    server: Option<Server>,
    tabs: Vec<Tab>,
}

impl Previews {
    pub fn url(&self, editor: &Editor) -> Option<String> {
        self.tabs
            .iter()
            .find(|t| Rc::ptr_eq(&t.document, &editor.buffer.document_id))
            .map(|t| t.url.clone())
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
        let url = format!("http://127.0.0.1:{}/{id}", server.port);
        let (source, mut text) = channel(editor.buffer.text.clone());
        let (output, rx) = channel(Arc::default());
        server.pages.lock().unwrap().insert(id.clone(), rx);
        server.runtime.spawn(async move {
            loop {
                let snapshot = text.borrow_and_update().clone();
                let Ok(html) = spawn_blocking(move || markdown(&snapshot)).await else {
                    break;
                };
                if output.send(Arc::new(html)).is_err() || text.changed().await.is_err() {
                    break;
                }
                sleep(Duration::from_millis(60)).await;
            }
        });
        self.tabs.push(Tab {
            document: editor.buffer.document_id.clone(),
            version: editor.buffer.text_version.clone(),
            id,
            url: url.clone(),
            source,
        });
        Ok(url)
    }
    pub fn sync(&mut self, editors: &[Editor]) {
        let Some(server) = &self.server else { return };
        self.tabs.retain_mut(|t| {
            let Some(editor) = editors
                .iter()
                .find(|e| Rc::ptr_eq(&t.document, &e.buffer.document_id))
            else {
                server.pages.lock().unwrap().remove(&t.id);
                return false;
            };
            if !Rc::ptr_eq(&t.version, &editor.buffer.text_version) {
                t.version = editor.buffer.text_version.clone();
                t.source.send_replace(editor.buffer.text.clone());
            }
            true
        });
        if self.tabs.is_empty()
            && let Some(server) = self.server.take()
        {
            server.runtime.shutdown_background();
        }
    }
}
