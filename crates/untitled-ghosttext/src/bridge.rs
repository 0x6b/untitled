use std::{
    io::Result,
    net::{Ipv4Addr, TcpListener},
    ops::Range,
    result,
    sync::Arc,
    time::Duration,
};

use async_channel::{Receiver, Sender, bounded};
use axum::{
    Json, Router,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, StatusCode, uri::Authority},
    response::{IntoResponse, Response},
    routing::get,
    serve,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, ser::SerializeMap};
use serde_json::value::RawValue;
use tokio::{net, runtime::Handle, select, time::timeout};
use untitled_text::{Surrogate, Utf16Range};
use url::Url;

const PORT: u16 = 4001;
const MAX_MESSAGE: usize = 1024 * 1024;
pub const MAX_RECONNECT_ATTEMPTS: u8 = 5;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
pub struct Selection {
    start: usize,
    end: usize,
}

impl Selection {
    pub fn from_bytes(text: &str, range: Range<usize>) -> Self {
        let Utf16Range(Range { start, end }) = Utf16Range::from_bytes(text, range);
        Self { start, end }
    }

    pub fn to_bytes(self, text: &str) -> Range<usize> {
        Utf16Range(self.start.min(self.end)..self.start.max(self.end))
            .resolve(text, Surrogate::Before)
            .bytes
    }
}

// Optional browser decoration must never prevent opening the text field.
fn favicon<'de, D: Deserializer<'de>>(input: D) -> result::Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    struct Appearance {
        favicon: String,
    }
    let raw = <&RawValue>::deserialize(input)?;
    Ok(serde_json::from_str::<Appearance>(raw.get()).ok().map(|a| a.favicon))
}

#[derive(Deserialize)]
struct Handshake {
    text: String,
    #[serde(default)]
    selections: Vec<Selection>,
    #[serde(default)]
    url: String,
    page_url: Option<String>,
    field_id: Option<String>,
    #[serde(default)]
    resume: bool,
    resume_attempt: Option<u8>,
    #[serde(default, rename = "tab_appearance", deserialize_with = "favicon")]
    favicon: Option<String>,
    #[serde(default)]
    can_focus: bool,
    can_submit: Option<bool>,
}

#[derive(Deserialize)]
pub struct BrowserUpdate {
    pub text: Option<String>,
    #[serde(default)]
    pub selections: Vec<Selection>,
    #[serde(default)]
    pub activate: bool,
    page_url: Option<String>,
    pub can_submit: Option<bool>,
    pub submit_result: Option<SubmitResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubmitResult {
    Requested,
    Unavailable,
}

impl BrowserUpdate {
    pub fn redirected_page_url(&self, current: &str) -> Option<&str> {
        let next = self.page_url.as_deref()?;
        let current = Url::parse(current).ok()?;
        let page = Url::parse(next).ok()?;
        if page.origin() != current.origin()
            || page.query() != current.query()
            || page.fragment() != current.fragment()
        {
            return None;
        }
        // A saved wildcard can cover part of any one path segment.
        let mut before = current.path_segments()?;
        let mut changed = false;
        for segment in page.path_segments()? {
            let old = before.next()?;
            if segment != old {
                if changed || old.is_empty() || segment.is_empty() {
                    return None;
                }
                changed = true;
            }
        }
        (changed && before.next().is_none()).then_some(next)
    }
}

pub enum EditorUpdate {
    State { text: Option<Arc<String>>, selection: Selection },
    Focus,
    Accept,
    Submit { text: Arc<String>, selection: Selection },
}

// GhostText encodes commands as flags, without an enum tag.
impl Serialize for EditorUpdate {
    fn serialize<S: Serializer>(&self, serializer: S) -> result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::Focus => map.serialize_entry("focus", &true)?,
            Self::Accept => map.serialize_entry("accepted", &true)?,
            Self::State { text, selection } => {
                if let Some(text) = text {
                    map.serialize_entry("text", text.as_str())?;
                }
                map.serialize_entry("selections", &[*selection])?;
            }
            Self::Submit { text, selection } => {
                map.serialize_entry("text", text.as_str())?;
                map.serialize_entry("selections", &[*selection])?;
                map.serialize_entry("submit", &true)?;
            }
        }
        map.end()
    }
}

pub struct Connection {
    pub text: String,
    pub selection: Option<Selection>,
    pub host: Option<String>,
    pub page_url: Option<String>,
    pub field_id: Option<String>,
    pub resume: bool,
    pub resume_attempt: Option<u8>,
    pub favicon: Option<String>,
    pub can_focus: bool,
    pub can_submit: bool,
    pub incoming: Receiver<BrowserUpdate>,
    pub outgoing: Sender<EditorUpdate>,
}

pub struct Bridge {
    connections: Receiver<Connection>,
}

impl Bridge {
    pub fn start(runtime: &Handle) -> Result<Self> {
        Self::listen(runtime, TcpListener::bind((Ipv4Addr::LOCALHOST, PORT))?)
    }

    fn listen(runtime: &Handle, listener: TcpListener) -> Result<Self> {
        listener.set_nonblocking(true)?;
        let listener = {
            let _enter = runtime.enter();
            net::TcpListener::from_std(listener)?
        };
        let (accepted, connections) = bounded(8);
        runtime.spawn(async move {
            // The bridge owns the only receiver. Dropping it stops both HTTP and
            // upgraded sockets, which Axum no longer owns after the handshake.
            let router = Router::new().route("/", get(connect)).with_state(accepted.clone());
            let _ = serve(listener, router)
                .with_graceful_shutdown(async move { accepted.closed().await })
                .await;
        });
        Ok(Self { connections })
    }

    pub async fn accept(&self) -> Option<Connection> {
        self.connections.recv().await.ok()
    }
}

async fn connect(
    State(accepted): State<Sender<Connection>>,
    headers: HeaderMap,
    upgrade: result::Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    // The protocol has no authentication. Do not allow normal web pages, missing
    // origins, or arbitrary Host values to establish a browser WebSocket.
    if headers.get("host").and_then(|host| host.to_str().ok()) != Some("localhost:4001") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(upgrade) = upgrade else {
        #[derive(Serialize)]
        #[serde(rename_all = "PascalCase")]
        struct Capabilities {
            protocol_version: u8,
            web_socket_port: u16,
            supports_page_url: bool,
            supports_resume: bool,
            supports_tab_appearance: bool,
        }
        return Json(Capabilities {
            protocol_version: 1,
            web_socket_port: PORT,
            supports_page_url: true,
            supports_resume: true,
            supports_tab_appearance: true,
        })
        .into_response();
    };
    let origin = headers
        .get("origin")
        .and_then(|origin| origin.to_str().ok())
        .unwrap_or("");
    if !origin.starts_with("chrome-extension://") && !origin.starts_with("moz-extension://") {
        return StatusCode::FORBIDDEN.into_response();
    }
    upgrade
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| async move {
            select! {
                _ = accepted.closed() => (),
                _ = sync(socket, &accepted) => (),
            }
        })
}

async fn sync(mut socket: WebSocket, accepted: &Sender<Connection>) {
    let Ok(Some(Ok(Message::Text(message)))) =
        timeout(Duration::from_secs(10), socket.recv()).await
    else {
        return;
    };
    let Ok(Handshake {
        text,
        selections,
        url: host,
        page_url,
        field_id,
        resume,
        resume_attempt,
        favicon,
        can_focus,
        can_submit,
    }) = serde_json::from_str(&message)
    else {
        return;
    };
    // Each socket owns both queues; no update can reach a different field's tab.
    let (incoming_tx, incoming) = bounded(1);
    let (outgoing, outgoing_rx) = bounded(1);
    let selection = selections.first().copied();
    let page = page_url.as_deref().and_then(|url| Url::parse(url).ok());
    let host = page.as_ref().and_then(Url::host_str).map(str::to_owned).or_else(|| {
        host.parse::<Authority>()
            .ok()
            .filter(|authority| !authority.as_str().contains('@'))
            .map(|authority| authority.host().to_owned())
    });
    if accepted
        .try_send(Connection {
            text,
            selection,
            host,
            page_url: page.and(page_url),
            field_id,
            resume,
            resume_attempt: resume_attempt.filter(|n| (1..=MAX_RECONNECT_ATTEMPTS).contains(n)),
            favicon,
            can_focus,
            can_submit: can_submit.unwrap_or_default(),
            incoming,
            outgoing,
        })
        .is_err()
    {
        return;
    }
    loop {
        select! {
            message = socket.recv() => match message {
                Some(Ok(Message::Text(message))) => {
                    let Ok(update) = serde_json::from_str::<BrowserUpdate>(&message) else { break };
                    if incoming_tx.send(update).await.is_err() { break; }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => break,
            },
            update = outgoing_rx.recv() => {
                let Ok(update) = update else { break };
                let message = serde_json::to_string(&update).unwrap();
                if message.len() > MAX_MESSAGE || socket.send(Message::Text(message.into())).await.is_err() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use serde_json::from_str;
    use serde_json::{from_value, json};

    use super::*;

    #[tokio::test]
    async fn dropping_bridge_closes_upgraded_socket_on_live_runtime() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let bridge = Bridge::listen(&Handle::current(), listener)?;
        let mut socket = net::TcpStream::connect(address).await?;
        socket
            .write_all(
                b"GET / HTTP/1.1\r\nHost: localhost:4001\r\nOrigin: moz-extension://test\r\n\
                  Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
                  Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            )
            .await?;
        // A masked text frame with a zero mask and the minimal GhostText handshake.
        socket.write_all(b"\x81\x8b\0\0\0\0{\"text\":\"\"}").await?;
        timeout(Duration::from_secs(5), async {
            let connection = bridge.accept().await.unwrap();
            drop(bridge);
            connection.outgoing.closed().await;
            assert!(connection.incoming.recv().await.is_err());
            let mut response = Vec::new();
            socket.read_to_end(&mut response).await.unwrap();
            assert!(response.starts_with(b"HTTP/1.1 101"));
        })
        .await?;
        Ok(())
    }

    #[test]
    fn submit_redirect_changes_only_one_path_segment() {
        let update: BrowserUpdate =
            from_value(json!({"page_url": "https://example.org/chat/123"})).unwrap();
        for path in ["new", "456"] {
            assert_eq!(
                update.redirected_page_url(&format!("https://example.org/chat/{path}")),
                Some("https://example.org/chat/123")
            );
        }
        assert_eq!(
            update.redirected_page_url("https://example.org/other/123"),
            Some("https://example.org/chat/123")
        );
        for current in [
            "https://other.org/chat/new",
            "https://example.org/other/new",
            "https://example.org/chat/new/more",
            "https://example.org/chat/",
            "https://example.org/chat/new?draft",
            "https://example.org/chat/new#other",
        ] {
            assert_eq!(update.redirected_page_url(current), None);
        }
    }

    #[test]
    fn optional_tab_appearance_only_supplies_a_string_favicon() {
        let parse = |appearance: &str| {
            let message = format!(r#"{{"text":"draft","tab_appearance":{appearance}}}"#);
            from_str::<Handshake>(&message).unwrap().favicon
        };
        assert_eq!(parse(r#"{"favicon":"icon","extra":[1]}"#).as_deref(), Some("icon"));
        for appearance in ["null", "false", "{}", r#"{"favicon":42}"#] {
            assert_eq!(parse(appearance), None);
        }
    }

    #[test]
    fn only_the_handshake_requires_text() {
        assert!(from_value::<Handshake>(json!({"can_submit": true})).is_err());
        assert!(from_value::<Handshake>(json!({"text": null})).is_err());
        let stock: Handshake = from_value(json!({"text": ""})).unwrap();
        assert_eq!(stock.can_submit, None);
        let binding: BrowserUpdate = from_value(json!({"can_submit": true})).unwrap();
        assert_eq!(binding.can_submit, Some(true));
        assert!(binding.text.is_none());
    }

    #[test]
    fn editor_messages_keep_the_untagged_ghosttext_format() {
        use serde_json::to_value;
        let text = "new 猫";
        let selection = Selection::from_bytes(text, 4..7);
        let selections = json!([{"start": 4, "end": 5}]);
        assert_eq!(to_value(EditorUpdate::Focus).unwrap(), json!({"focus": true}));
        assert_eq!(to_value(EditorUpdate::Accept).unwrap(), json!({"accepted": true}));
        assert_eq!(
            to_value(EditorUpdate::State { text: None, selection }).unwrap(),
            json!({"selections": selections}),
        );
        assert_eq!(
            to_value(EditorUpdate::State { text: Some(Arc::new(text.into())), selection }).unwrap(),
            json!({"text": text, "selections": selections}),
        );
        assert_eq!(
            to_value(EditorUpdate::Submit { text: Arc::new(text.into()), selection }).unwrap(),
            json!({"submit": true, "text": text, "selections": selections}),
        );
    }

    #[test]
    fn selection_uses_utf16_units_and_clamps_invalid_offsets() {
        let text = "A🙂猫z";
        let selection = Selection::from_bytes(text, 1..8);
        assert_eq!(serde_json::to_value(selection).unwrap(), json!({"start": 1, "end": 4}));
        assert_eq!(selection.to_bytes(text), 1..8);
        assert_eq!(Selection { start: 3, end: 3 }.to_bytes(text), 5..5);
        assert_eq!(Selection { start: 99, end: 2 }.to_bytes(text), 1..9);
    }
}
