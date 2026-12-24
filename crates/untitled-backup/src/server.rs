use std::{
    env::current_dir,
    fmt::Write as _,
    fs::File,
    io::{Error, ErrorKind, Read, Result, Seek, SeekFrom, Write},
    mem::replace,
    net::Ipv4Addr,
    path::PathBuf,
    pin::pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{Method, StatusCode, Uri},
    middleware::{Next, from_fn_with_state},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    serve,
};
use jiff::Timestamp;
use open::that_detached_with_timeout;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::{
    net::TcpListener,
    select,
    sync::oneshot::{Sender, channel},
    time::{sleep, timeout},
};
use untitled_markdown::PREVIEW_CSS;
use uuid::Uuid;

use super::{
    archive::{Contents, create, inspect},
    command::{FILEKEY, LIMIT, Roots},
    restore::Plan,
};

#[cfg(test)]
mod tests;

const APP: &str = env!("CARGO_PKG_VERSION");
const CHUNK: usize = 8 * 1024 * 1024;
// FileKey adds a header, up to 1 MiB of metadata and a tag per 64 KiB.
const SEALED_LIMIT: usize = LIMIT + 2 * 1024 * 1024;

enum Operation {
    Closed,
    Backup { name: String },
    Encrypt { name: String, zip: Vec<u8>, output: NamedTempFile },
    Decrypt { path: PathBuf, input: File, size: usize, zip: Vec<u8> },
    Confirm { plan: Plan, contents: Contents },
}

struct Session {
    roots: Roots,
    legacy: Option<File>,
    operation: Operation,
    done: Option<Sender<Result<String>>>,
}

#[derive(Clone, Copy, Deserialize, Default)]
struct Range {
    #[serde(default)]
    start: usize,
    #[serde(default)]
    end: usize,
}

impl Operation {
    fn new(restore: Option<PathBuf>) -> Result<Self> {
        if let Some(path) = restore {
            let input = File::open(&path)?;
            let meta = input.metadata()?;
            if !meta.is_file() || !(1..=SEALED_LIMIT as u64).contains(&meta.len()) {
                return Err(Error::other(
                    "Expected a nonempty FileKey backup within the size limit",
                ));
            }
            Ok(Self::Decrypt {
                path,
                input,
                size: meta.len() as usize,
                zip: Vec::new(),
            })
        } else {
            let now = Timestamp::now();
            let name = format!("untitled-backup-{}.zip", now.strftime("%Y%m%dT%H%M%SZ"));
            Ok(Self::Backup { name })
        }
    }
}

fn save(mut output: NamedTempFile, name: &str, size: usize) -> Result<PathBuf> {
    // Check the complete length before publishing. FileKey self-encryption v1
    // prefixes its encrypted metadata with a big-endian length after header + salt.
    let mut header = [0; 48];
    output.rewind()?;
    output.read_exact(&mut header)?;
    let metadata = u32::from_be_bytes(header[44..].try_into().unwrap()) as usize;
    let expected = header.len() + metadata + size + 16 * size.div_ceil(65536);
    if !header.starts_with(b"FKEY\x01\x02")
        || !(17..=1048592).contains(&metadata)
        || output.as_file().metadata()?.len() != expected as u64
    {
        return Err(Error::other("Incomplete FileKey backup"));
    }
    output.as_file().sync_all()?;
    let dir = current_dir()?;
    let mut path = dir.join(format!("{name}.filekey"));
    let mut n = 0;
    loop {
        match output.persist_noclobber(&path) {
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {
                output = e.file;
                n += 1;
                path = dir.join(format!("{}-{n:02}.zip.filekey", name.trim_end_matches(".zip")));
            }
            Err(e) => return Err(e.error),
            Ok(_) => return Ok(path),
        }
    }
}

#[derive(Serialize)]
struct Info<'a> {
    mode: &'static str,
    name: &'a str,
    size: usize,
    app: &'static str,
    filekey: &'static str,
}

#[derive(Serialize)]
struct RestorePreview<'a> {
    app: &'a str,
    filekey: &'a str,
    created: &'a str,
    paths: Vec<(PathBuf, Option<PathBuf>)>,
}

#[derive(Serialize)]
struct Prepared {
    size: usize,
}

#[derive(Serialize)]
struct Finished {
    message: String,
}

impl Session {
    fn complete(&mut self, result: Result<String>) {
        if let Some(done) = self.done.take() {
            let _ = done.send(result);
        }
    }

    fn request(&mut self, path: &str, range: Range, body: &[u8]) -> Result<Response> {
        use Operation::*;
        let result = match (path, &mut self.operation) {
            ("/cancel", _) => {
                self.complete(Err(Error::other("Cancelled")));
                Json(()).into_response()
            }
            ("/info", Backup { name }) => Json(Info {
                mode: "backup",
                name,
                size: 0,
                app: APP,
                filekey: FILEKEY,
            })
            .into_response(),
            ("/info", Decrypt { path, size, .. }) => Json(Info {
                mode: "restore",
                name: &path.file_name().unwrap().to_string_lossy(),
                size: *size,
                app: APP,
                filekey: FILEKEY,
            })
            .into_response(),
            ("/prepare", Backup { name }) => {
                let zip = create(&self.roots)?;
                let size = zip.len();
                self.operation = Encrypt {
                    name: name.clone(),
                    zip,
                    output: NamedTempFile::new_in(current_dir()?)?,
                };
                Json(Prepared { size }).into_response()
            }
            ("/read", op) => {
                let Range { start, end } = range;
                if end <= start || end - start > CHUNK {
                    return Err(Error::other("Invalid range"));
                }
                let bytes = match op {
                    Encrypt { zip, .. } if end <= zip.len() => zip[start..end].to_vec(),
                    Decrypt { input, size, .. } if end <= *size => {
                        let mut bytes = vec![0; end - start];
                        input.seek(SeekFrom::Start(start as u64))?;
                        input.read_exact(&mut bytes)?;
                        bytes
                    }
                    _ => return Err(Error::other("Range outside input")),
                };
                bytes.into_response()
            }
            ("/chunk", Encrypt { output, .. }) => {
                if output.stream_position()? + body.len() as u64 > SEALED_LIMIT as u64 {
                    return Err(Error::other("Encrypted output too large"));
                }
                output.write_all(body)?;
                Json(()).into_response()
            }
            ("/chunk", Decrypt { zip, .. }) => {
                if zip.len() + body.len() > LIMIT {
                    return Err(Error::other("Backup exceeds 512 MiB"));
                }
                zip.extend_from_slice(body);
                Json(()).into_response()
            }
            ("/finish", Encrypt { .. }) => {
                let Encrypt { name, zip, output } = replace(&mut self.operation, Closed) else {
                    unreachable!()
                };
                let file = save(output, &name, zip.len())?;
                let message = format!("Created {}", file.display());
                self.complete(Ok(message.clone()));
                Json(Finished { message }).into_response()
            }
            ("/finish", Decrypt { zip, .. }) => {
                let contents = inspect(zip)?;
                let plan = Plan::new(&self.roots)?;
                let info = Json(RestorePreview {
                    app: &contents.app,
                    filekey: &contents.filekey,
                    created: &contents.created,
                    paths: plan.paths(),
                })
                .into_response();
                self.operation = Confirm { plan, contents };
                info
            }
            ("/apply", Confirm { .. }) => {
                let Confirm { plan, contents } = replace(&mut self.operation, Closed) else {
                    unreachable!()
                };
                let mut message = String::from("Restored backup.");
                for (_, retired) in plan.paths() {
                    if let Some(path) = retired {
                        let _ = write!(message, "\nPrevious data: {}", path.display());
                    }
                }
                drop(self.legacy.take());
                plan.apply(&contents)?;
                self.complete(Ok(message.clone()));
                Json(Finished { message }).into_response()
            }
            _ => return Err(Error::other("Unexpected backup request")),
        };
        Ok(result)
    }
}

struct Local {
    host: String,
    launch: Mutex<Option<String>>,
    token: String,
    session: Mutex<Session>,
}

async fn protect(State(local): State<Arc<Local>>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    if headers.get("host").is_none_or(|h| h != local.host.as_str()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Only the first /info can exchange the browser launch URL for an API token.
    let exchange = req.method() == Method::POST && req.uri().path() == "/info";
    if req.method() == Method::POST {
        let Some(token) = headers.get("x-untitled-token") else {
            return StatusCode::FORBIDDEN.into_response();
        };
        if headers
            .get("origin")
            .is_none_or(|h| h != format!("http://{}", local.host).as_str())
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        if exchange {
            if local
                .launch
                .lock()
                .unwrap()
                .take_if(|s| token == s.as_str())
                .is_none()
            {
                return StatusCode::FORBIDDEN.into_response();
            }
        } else if token != local.token.as_str() {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let mut response = next.run(req).await;
    if exchange {
        response
            .headers_mut()
            .insert("x-untitled-token", local.token.parse().unwrap());
    }
    for (key, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; worker-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    ] {
        response.headers_mut().insert(key, value.parse().unwrap());
    }
    response
}

async fn api(
    State(local): State<Arc<Local>>,
    uri: Uri,
    Query(range): Query<Range>,
    body: Bytes,
) -> Response {
    let mut session = local.session.lock().unwrap();
    if session.done.is_none() {
        return StatusCode::GONE.into_response();
    }
    match session.request(uri.path(), range, &body) {
        Ok(response) => response,
        Err(e) => {
            let message = e.to_string();
            session.complete(Err(e));
            (StatusCode::BAD_REQUEST, message).into_response()
        }
    }
}

fn routes(local: Arc<Local>) -> Router {
    Router::new()
        .route("/", get(async || Html(include_str!("../web/index.html"))))
        .route(
            "/app.js",
            get(async || ([("content-type", "text/javascript")], include_str!("../web/app.js"))),
        )
        .route(
            "/assets/github-markdown.css",
            get(async || ([("content-type", "text/css; charset=utf-8")], PREVIEW_CSS)),
        )
        .route(
            "/style.css",
            get(async || ([("content-type", "text/css")], include_str!("../web/style.css"))),
        )
        .route("/{command}", post(api))
        .layer(DefaultBodyLimit::max(CHUNK))
        .layer(from_fn_with_state(local.clone(), protect))
        .with_state(local)
}

pub(super) async fn run(
    roots: Roots,
    legacy: Option<File>,
    restore: Option<PathBuf>,
) -> Result<()> {
    let operation = Operation::new(restore)?;
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let host = format!("localhost:{}", socket.local_addr()?.port());
    let token = Uuid::new_v4().simple().to_string();
    let url = format!("http://{host}/#{token}");
    let (done, result) = channel();
    let session = Mutex::new(Session { roots, legacy, operation, done: Some(done) });
    let local = Arc::new(Local {
        host,
        launch: Mutex::new(Some(token)),
        token: Uuid::new_v4().simple().to_string(),
        session,
    });
    let router = routes(local.clone());
    that_detached_with_timeout(url, Duration::from_millis(500))
        .map_err(|_| Error::other("Could not open the browser"))?;
    println!("untitled {APP} · FileKey {FILEKEY}\nContinue in your browser.");
    let (stop, stopped) = channel();
    let server = serve(socket, router).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let mut server = pin!(std::future::IntoFuture::into_future(server));
    let outcome = select! {
        biased;
        value = result => value.map_err(Error::other)?,
        result = &mut server => return result,
        () = sleep(Duration::from_secs(15 * 60)) => Err(Error::other("Browser session expired")),
        _ = tokio::signal::ctrl_c() => Err(Error::other("Cancelled")),
    };
    local.session.lock().unwrap().done.take();
    let _ = stop.send(());
    let _ = timeout(Duration::from_secs(2), server).await;
    println!("{}", outcome?);
    Ok(())
}
