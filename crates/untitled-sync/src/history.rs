//! Only immutable, peer-scoped snapshots cross page boundaries. A page is never
//! a merge or a save. Those still go through the normal editor validation once.
use std::{
    collections::VecDeque,
    io::{BufReader, BufWriter, Error, ErrorKind, Read, Result, Seek, SeekFrom, Write},
    result,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use blake3::{Hash, Hasher};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, de, de::DeserializeOwned};
use serde_json::{Map, Value, from_reader, from_str, to_value, to_writer, value::RawValue};
use tempfile::{SpooledData, SpooledTempFile, spooled_tempfile};
use tokio::task::spawn_blocking;

type Arguments = Map<String, Value>;

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct HistoryPage {
    /// BLAKE3 digest of the complete serialized snapshot, not a page hash.
    #[schemars(length(min = 64, max = 64))]
    pub digest: String,
    pub offset: u64,
    #[serde(flatten)]
    pub request: PageOperation,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum PageOperation {
    Get,
    Put {
        total: u64,
        /// Base64; send an empty string at offset zero to query progress.
        #[schemars(length(max = 349528))]
        data: String,
    },
}

pub const PAGE_BYTES: u64 = 256 * 1024;
const MAX_BYTES: u64 = 256 * 1024 * 1024;
const INVALID: ErrorKind = ErrorKind::InvalidData;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transfer {
    transfer: String,
    total: u64,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum Snapshot<T> {
    Inline(T),
    Paged(Transfer),
}

impl<T> Snapshot<T> {
    pub fn inline(self) -> Result<T> {
        match self {
            Self::Inline(value) => Ok(value),
            Self::Paged(_) => Err(INVALID.into()),
        }
    }
}

// MCP supplies a JSON text block. Borrow it to distinguish a manifest without
// buffering every inline revision in serde's untagged-enum representation.
impl<'de, T: DeserializeOwned> Deserialize<'de> for Snapshot<T> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> result::Result<Self, D::Error> {
        let raw = <&RawValue>::deserialize(de)?.get();
        if raw.starts_with('{')
            && let Ok(reference) = from_str::<Transfer>(raw)
        {
            return Ok(Self::Paged(reference));
        }
        from_str(raw).map(Self::Inline).map_err(de::Error::custom)
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum PageReply {
    Get(Page),
    Put(u64),
}

#[derive(Serialize, Deserialize)]
pub struct Page {
    offset: u64,
    data: String,
}

struct Spool {
    file: SpooledTempFile,
    hash: Hasher,
    len: u64,
    scratch: Vec<u8>,
}

impl Write for Spool {
    fn write(&mut self, bytes: &[u8]) -> Result<usize> {
        if bytes.len() as u64 > MAX_BYTES - self.len {
            return Err(Error::other("History exceeds transfer limit"));
        }
        let n = self.file.write(bytes)?;
        self.hash.update(&bytes[..n]);
        self.len += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> Result<()> {
        self.file.flush()
    }
}

impl Spool {
    fn new() -> Self {
        Self {
            file: spooled_tempfile(PAGE_BYTES as usize),
            hash: Hasher::new(),
            len: 0,
            scratch: Vec::new(),
        }
    }

    fn encode(value: &impl Serialize) -> Result<Self> {
        let mut spool = Self::new();
        let mut out = BufWriter::new(&mut spool);
        to_writer(&mut out, value)?;
        out.flush()?;
        drop(out);
        Ok(spool)
    }

    fn page(&mut self, offset: u64) -> Result<String> {
        if offset >= self.len || !offset.is_multiple_of(PAGE_BYTES) {
            return Err(INVALID.into());
        }
        self.file.seek(SeekFrom::Start(offset))?;
        self.scratch.resize((self.len - offset).min(PAGE_BYTES) as usize, 0);
        self.file.read_exact(&mut self.scratch)?;
        Ok(STANDARD.encode(&self.scratch))
    }

    fn append(&mut self, offset: u64, total: u64, data: &str) -> Result<()> {
        if self.len != offset || offset >= total {
            return Err(INVALID.into());
        }
        let size = (total - offset).min(PAGE_BYTES) as usize;
        if data.len() != size.div_ceil(3) * 4 {
            return Err(INVALID.into());
        }
        let mut bytes = std::mem::take(&mut self.scratch);
        bytes.resize(size, 0);
        if STANDARD.decode_slice(data, &mut bytes).map_err(|_| INVALID)? != bytes.len() {
            return Err(INVALID.into());
        }
        self.write_all(&bytes)?;
        self.scratch = bytes;
        Ok(())
    }

    fn finish<T: DeserializeOwned>(mut self, digest: &str, total: u64) -> Result<T> {
        if self.len != total || self.hash.finalize().to_string() != digest {
            return Err(INVALID.into());
        }
        self.file.rewind()?;
        Ok(from_reader(BufReader::new(self.file))?)
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Published,
    Upload,
    Download,
}

struct Entry {
    peer: String,
    digest: String,
    kind: Kind,
    touched: Instant,
    spool: Spool,
}

#[derive(Default, Clone)]
pub struct Pages(Arc<Mutex<VecDeque<Entry>>>);

impl Pages {
    fn take(&self, peer: &str, digest: &str, kind: Kind) -> Option<Spool> {
        let mut entries = self.0.lock().unwrap();
        entries.retain(|e| e.touched.elapsed() < Duration::from_secs(300));
        let index = entries
            .iter()
            .position(|e| e.peer == peer && e.digest == digest && e.kind == kind)?;
        entries.remove(index).map(|e| e.spool)
    }

    fn put(&self, peer: &str, digest: &str, kind: Kind, spool: Spool) {
        let mut entries = self.0.lock().unwrap();
        entries.retain(|e| !(e.peer == peer && e.digest == digest && e.kind == kind));
        while entries.len() >= 16
            || entries.iter().map(|e| e.spool.len).sum::<u64>() + spool.len > 2 * MAX_BYTES
        {
            entries.pop_front();
        }
        entries.push_back(Entry {
            peer: peer.into(),
            digest: digest.into(),
            kind,
            touched: Instant::now(),
            spool,
        });
    }

    #[cfg(test)]
    fn publish(&self, peer: &str, value: Value) -> Result<Value> {
        if value.get("drafts").is_none() && value.get("history").is_none() && !value.is_array() {
            return Ok(value);
        }
        let spool = Spool::encode(&value)?;
        if spool.len <= PAGE_BYTES {
            return Ok(value);
        }
        Ok(to_value(self.publish_pages(peer, spool))?)
    }

    /// Return the wire representation without serializing an inline history twice.
    pub fn snapshot_json(&self, peer: &str, snapshot: impl Serialize) -> Result<String> {
        let spool = Spool::encode(&snapshot)?;
        if spool.len <= PAGE_BYTES {
            let SpooledData::InMemory(buffer) = spool.file.into_inner() else {
                return Err(INVALID.into());
            };
            return String::from_utf8(buffer.into_inner()).map_err(Error::other);
        }
        Ok(serde_json::to_string(&self.publish_pages(peer, spool))?)
    }

    fn publish_pages(&self, peer: &str, spool: Spool) -> Transfer {
        let digest = spool.hash.finalize().to_string();
        let total = spool.len;
        self.put(peer, &digest, Kind::Published, spool);
        Transfer { transfer: digest, total }
    }

    /// JSON adapter for in-process transport fixtures.
    #[cfg(test)]
    fn serve(&self, peer: &str, args: Value) -> Result<Value> {
        let args = HistoryPage::deserialize(args).map_err(|_| INVALID)?;
        Ok(to_value(self.serve_page(peer, args)?)?)
    }

    pub fn serve_page(&self, peer: &str, args: HistoryPage) -> Result<PageReply> {
        let HistoryPage { digest, offset, request } = args;
        Hash::from_hex(&digest).map_err(|_| INVALID)?;
        match request {
            PageOperation::Get => {
                let mut spool = self.take(peer, &digest, Kind::Published).ok_or(INVALID)?;
                let data = spool.page(offset);
                self.put(peer, &digest, Kind::Published, spool);
                Ok(PageReply::Get(Page { offset, data: data? }))
            }
            PageOperation::Put { total, data } => {
                let total = checked_size(total)?;
                let mut spool = self.take(peer, &digest, Kind::Upload).unwrap_or_else(Spool::new);
                if offset != 0 || !data.is_empty() {
                    spool.append(offset, total, &data)?;
                }
                let next = spool.len;
                self.put(peer, &digest, Kind::Upload, spool);
                Ok(PageReply::Put(next))
            }
        }
    }

    pub fn restore_history<T: DeserializeOwned>(
        &self,
        peer: &str,
        reference: &Transfer,
    ) -> Result<T> {
        let total = checked_size(reference.total)?;
        let spool = self.take(peer, &reference.transfer, Kind::Upload).ok_or(INVALID)?;
        spool.finish(&reference.transfer, total)
    }

    #[cfg(test)]
    fn restore(&self, peer: &str, mut args: Value) -> Result<Value> {
        let Value::Object(reference) = args["history"].take() else {
            return Err(INVALID.into());
        };
        args["history"] = self.restore_history(peer, &Transfer::deserialize(reference)?)?;
        Ok(args)
    }
}

/// Only inline histories enter rmcp's argument map. Larger graphs go straight
/// from the frozen revision snapshot to the resumable spool on the worker.
pub struct Upload {
    args: Arguments,
    spool: Option<Box<Spool>>,
}

impl Upload {
    pub fn new(args: Arguments) -> Self {
        Self { args, spool: None }
    }

    pub fn with_history(mut self, history: impl Serialize) -> Result<Self> {
        let spool = Spool::encode(&history)?;
        let snapshot = if spool.len > PAGE_BYTES {
            let manifest = Transfer {
                transfer: spool.hash.finalize().to_string(),
                total: spool.len,
            };
            self.spool = Some(Box::new(spool));
            Snapshot::Paged(manifest)
        } else {
            self.spool = None;
            Snapshot::Inline(history)
        };
        self.args.insert("history".into(), to_value(snapshot)?);
        Ok(self)
    }

    pub async fn stage<F: Future<Output = Result<u64>>>(
        self,
        send: impl Fn(HistoryPage) -> F,
    ) -> Result<Arguments> {
        if let Some(mut spool) = self.spool {
            let total = spool.len;
            let digest = spool.hash.finalize().to_string();
            let put = async |offset, data: String| -> Result<u64> {
                let request = HistoryPage {
                    digest: digest.clone(),
                    offset,
                    request: PageOperation::Put { total, data },
                };
                send(request).await
            };
            let mut offset = put(0, String::new()).await?;
            if offset > total {
                return Err(INVALID.into());
            }
            while offset < total {
                let (file, data) = spawn_blocking(move || {
                    let data = spool.page(offset);
                    (spool, data)
                })
                .await?;
                spool = file;
                let next = put(offset, data?).await?;
                if next != total.min(offset + PAGE_BYTES) {
                    return Err(INVALID.into());
                }
                offset = next;
            }
        }
        Ok(self.args)
    }
}

#[cfg(test)]
impl Pages {
    /// In-process transport fixture for interruption and replay tests.
    pub async fn exchange<F: Future<Output = Result<Value>>>(
        &self,
        peer: &str,
        tool: &'static str,
        args: Value,
        send: impl Fn(&'static str, Value) -> F,
    ) -> Result<Value> {
        let Value::Object(mut args) = args else { return Err(INVALID.into()) };
        let history = args.remove("history");
        let mut upload = Upload::new(args);
        if let Some(history) = history {
            upload = upload.with_history(history)?;
        }
        let args = upload
            .stage(|page| async {
                send("history_page", to_value(page)?)
                    .await?
                    .as_u64()
                    .ok_or(INVALID.into())
            })
            .await?;
        let value = send(tool, Value::Object(args)).await?;
        self.download(peer, value, async |digest, offset| {
            let request = HistoryPage { digest, offset, request: PageOperation::Get };
            send("history_page", to_value(request)?).await
        })
        .await
    }

    pub async fn download<F: Future<Output = Result<Value>>>(
        &self,
        peer: &str,
        value: Value,
        get: impl Fn(String, u64) -> F,
    ) -> Result<Value> {
        if !value["transfer"].is_string() {
            return Ok(value);
        }
        self.download_pages(peer, value, get).await
    }

    /// Decode only after validating the length and digest of the entire transfer.
    pub async fn download_pages<T, F>(
        &self,
        peer: &str,
        value: Value,
        get: impl Fn(String, u64) -> F,
    ) -> Result<T>
    where
        T: DeserializeOwned + Send + 'static,
        F: Future<Output = Result<Value>>,
    {
        let reference = Transfer::deserialize(value).map_err(|_| INVALID)?;
        self.resolve(peer, Snapshot::Paged(reference), |digest, offset| {
            let page = get(digest, offset);
            async move {
                let value = page.await?;
                if !value.is_object() {
                    return Err(INVALID.into());
                }
                Page::deserialize(value).map_err(|_| INVALID.into())
            }
        })
        .await
    }
}

impl Pages {
    pub async fn resolve<T, F>(
        &self,
        peer: &str,
        snapshot: Snapshot<T>,
        get: impl Fn(String, u64) -> F,
    ) -> Result<T>
    where
        T: DeserializeOwned + Send + 'static,
        F: Future<Output = Result<Page>>,
    {
        let Transfer { transfer: digest, total } = match snapshot {
            Snapshot::Inline(value) => return Ok(value),
            Snapshot::Paged(reference) => reference,
        };
        let total = checked_size(total)?;
        Hash::from_hex(&digest).map_err(|_| INVALID)?;
        let mut spool = self.take(peer, &digest, Kind::Download).unwrap_or_else(Spool::new);
        while spool.len < total {
            let page = match get(digest.to_owned(), spool.len).await {
                Ok(page) => page,
                Err(e) => {
                    self.put(peer, &digest, Kind::Download, spool);
                    return Err(e);
                }
            };
            spool = spawn_blocking(move || -> Result<_> {
                let Page { offset, data } = page;
                spool.append(offset, total, &data)?;
                Ok(spool)
            })
            .await??;
        }
        spawn_blocking(move || spool.finish(&digest, total)).await?
    }
}

fn checked_size(total: u64) -> Result<u64> {
    (PAGE_BYTES + 1..=MAX_BYTES)
        .contains(&total)
        .then_some(total)
        .ok_or(INVALID.into())
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, future::ready, thread::sleep};

    use serde_json::{json, to_string};

    use super::*;

    #[tokio::test]
    async fn expired_upload_restarts_without_replaying_the_save() -> Result<()> {
        let server = Pages::default();
        let client = Pages::default();
        let args = json!({"history":{"nodes":["字".repeat(200_000)]}});
        let interrupted = Cell::new(false);
        let saves = Cell::new(0);
        let upload = |name: &str, request: Value| -> Result<Value> {
            if name == "save" {
                saves.set(saves.get() + 1);
                assert_eq!(server.restore("peer", request)?, args);
                // A lost response to the mutating call must not trigger a retry.
                return Err(ErrorKind::TimedOut.into());
            }
            assert_eq!(name, "history_page");
            if request["offset"] == 2 * PAGE_BYTES && !interrupted.replace(true) {
                return Err(ErrorKind::ConnectionReset.into());
            }
            let probe = request["data"] == "";
            let next = server.serve("peer", request)?;
            if probe {
                assert_eq!(next, 0);
            }
            Ok(next)
        };
        let save = || client.exchange("server", "save", args.clone(), |n, r| ready(upload(n, r)));
        assert_eq!(save().await.unwrap_err().kind(), ErrorKind::ConnectionReset);
        assert_eq!(saves.get(), 0);
        server.0.lock().unwrap().front_mut().unwrap().touched -= Duration::from_secs(301);
        assert_eq!(save().await.unwrap_err().kind(), ErrorKind::TimedOut);
        assert_eq!(saves.get(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn typed_snapshot_keeps_the_inline_boundary_and_decodes_across_pages() -> Result<()> {
        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        struct Snapshot {
            history: String,
        }
        let server = Pages::default();
        let overhead = br#"{"history":""}"#.len();
        let mut snapshot = Snapshot {
            history: "a".repeat(PAGE_BYTES as usize - overhead),
        };
        let inline = server.snapshot_json("peer", &snapshot)?;
        assert_eq!(inline, to_string(&snapshot)?);
        assert!(
            matches!(serde_json::from_str::<super::Snapshot<Snapshot>>(&inline)?, super::Snapshot::Inline(s) if s == snapshot)
        );
        snapshot.history.push_str("春の原稿");
        let manifest: Value = from_str(&server.snapshot_json("peer", &snapshot)?)?;
        assert_eq!(manifest, server.publish("peer", json!(snapshot))?);
        let decoded: Snapshot = Pages::default()
            .download_pages("server", manifest, |digest, offset| {
                ready(
                    server
                        .serve("peer", json!({"operation":"get","digest":digest,"offset":offset})),
                )
            })
            .await?;
        assert_eq!(decoded, snapshot);
        Ok(())
    }

    #[tokio::test]
    async fn restarted_publisher_requires_republication_after_interruption() -> Result<()> {
        let server = Pages::default();
        let client = Pages::default();
        let value = json!({"drafts":["春".repeat(200_000)]});
        let manifest = server.publish("peer", value.clone())?;
        let get = |server: &Pages, digest: String, offset: u64| {
            server.serve("peer", json!({"operation":"get","digest":digest,"offset":offset}))
        };
        let interrupted = client.download("server", manifest.clone(), |digest, offset| {
            ready(if offset == PAGE_BYTES {
                Err(ErrorKind::ConnectionReset.into())
            } else {
                get(&server, digest, offset)
            })
        });
        assert_eq!(interrupted.await.unwrap_err().kind(), ErrorKind::ConnectionReset);
        drop(server);
        let server = Pages::default();
        let stale = client.download("server", manifest.clone(), |digest, offset| {
            assert_eq!(offset, PAGE_BYTES);
            ready(get(&server, digest, offset))
        });
        assert_eq!(stale.await.unwrap_err().kind(), INVALID);
        client.0.lock().unwrap().front_mut().unwrap().touched -= Duration::from_secs(301);
        assert_eq!(server.publish("peer", value.clone())?, manifest);
        let next = Cell::new(0);
        let fresh = client.download("server", manifest, |digest, offset| {
            assert_eq!(offset, next.get());
            next.set(offset + PAGE_BYTES);
            ready(get(&server, digest, offset))
        });
        assert_eq!(fresh.await?, value);
        Ok(())
    }

    #[tokio::test]
    async fn project_upload_resumes_after_lost_ack_and_rejects_corruption() -> Result<()> {
        let server = Pages::default();
        let client = Pages::default();
        let args = json!({"history":{"nodes":["字".repeat(200_000)]}});
        let sent = Cell::new(0);
        let lost = Cell::new(false);
        let upload = |name: &str, request: Value| {
            if name == "history" {
                return server.restore("peer", request);
            }
            if request["data"] != "" {
                assert_eq!(request["offset"], sent.get());
                sent.set(sent.get() + PAGE_BYTES);
            }
            let result = server.serve("peer", request)?;
            if result == PAGE_BYTES && !lost.replace(true) {
                return Err(ErrorKind::TimedOut.into());
            }
            Ok(result)
        };
        let send = |name, request| ready(upload(name, request));
        assert!(
            client
                .exchange("server", "history", args.clone(), send)
                .await
                .is_err()
        );
        assert_eq!(client.exchange("server", "history", args.clone(), send).await?, args);
        let manifest = server.publish("peer", args)?;
        let bad = |name: &str, request: Value| {
            if name == "read" {
                return Ok(manifest.clone());
            }
            let mut page = server.serve("peer", request)?;
            if page["offset"] == 0 {
                page["data"] = json!(STANDARD.encode(vec![0; PAGE_BYTES as usize]));
            }
            Ok(page)
        };
        assert_eq!(
            client
                .exchange("server", "read", json!({}), |name, request| ready(bad(name, request)))
                .await
                .unwrap_err()
                .kind(),
            INVALID
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "measure with /usr/bin/time -v in an isolated test process"]
    async fn slow_history_transfer() -> Result<()> {
        let server = Pages::default();
        let client = Pages::default();
        let start = Instant::now();
        let manifest =
            server.publish("peer", json!({"history":{"nodes":["字".repeat(4 * 1024 * 1024)]}}))?;
        let pages = Cell::new(0);
        let send = |name: &str, args| -> Result<Value> {
            if name == "read" {
                return Ok(manifest.clone());
            }
            sleep(Duration::from_millis(20));
            pages.set(pages.get() + 1);
            let page = server.serve("peer", args)?;
            assert!(page["data"].as_str().unwrap().len() <= 349528);
            Ok(page)
        };
        let response = client
            .exchange("server", "read", json!({}), |name, args| ready(send(name, args)))
            .await?;
        assert_eq!(response["history"]["nodes"][0].as_str().unwrap().len(), 12 * 1024 * 1024);
        eprintln!("{} pages, {} bytes, {:?}", pages.get(), manifest["total"], start.elapsed());
        Ok(())
    }
}
