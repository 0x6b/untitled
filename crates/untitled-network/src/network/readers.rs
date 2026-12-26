use std::{
    collections::HashMap,
    io::{Error, ErrorKind, Result},
    sync::{Arc, Mutex, Weak},
};

use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    select,
    sync::{mpsc::WeakSender, oneshot::channel},
};
use untitled_sync::{Document, Pages, Snapshot, Upload};
use untitled_workspace as rpc;
use untitled_workspace::{
    Arguments, HistoryPage, PageOperation, Project, Text, VersionPage, request,
};

use super::{Callback, Network};
use crate::{
    ProjectText, Response,
    exchange::{Call, Destination, Sender},
};

/// Image workers may only read from the original authenticated session. A
/// cached thumbnail or browser page must never keep a logged-out worker alive.
#[derive(Clone)]
pub struct ImageReader(WeakSender<Call>, Weak<Mutex<Option<Callback>>>);

impl PartialEq for ImageReader {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.1, &other.1)
    }
}

impl Eq for ImageReader {}

#[derive(Serialize)]
struct FileRequest<'a> {
    project: &'a str,
    path: &'a str,
}

impl ImageReader {
    async fn resolve<T: DeserializeOwned + Send + 'static>(
        &self,
        peer: &str,
        pages: &Pages,
        snapshot: Snapshot<T>,
    ) -> Result<T> {
        pages
            .resolve(peer, snapshot, |digest, offset| {
                let page = HistoryPage { digest, offset, request: PageOperation::Get };
                self.fetch(peer, "history_page", page, Destination::Page)
            })
            .await
    }

    pub async fn read(&self, peer: &str, project: &str, path: &str) -> Result<String> {
        self.fetch(peer, "image", FileRequest { project, path }, Destination::Image)
            .await
    }

    async fn fetch<T>(
        &self,
        peer: &str,
        tool: &str,
        arguments: impl Serialize,
        route: fn(Sender<T>) -> Destination,
    ) -> Result<T> {
        self.send(peer, tool, rpc::arguments(arguments)?, route).await
    }

    async fn send<T>(
        &self,
        peer: &str,
        tool: &str,
        arguments: Arguments,
        route: fn(Sender<T>) -> Destination,
    ) -> Result<T> {
        if self.1.strong_count() == 0 {
            return Err(ErrorKind::NotConnected.into());
        }
        let request = request(tool, arguments)?;
        let (response, rx) = channel();
        self.0
            .upgrade()
            .ok_or(ErrorKind::NotConnected)?
            .try_send(Call {
                peer: peer.into(),
                request: request.into(),
                response: route(response),
            })
            .map_err(|_| Error::other("Workspace reader busy"))?;
        rx.await.map_err(|_| ErrorKind::NotConnected)?
    }
}

/// Read-only worker bound to one project and the original authenticated session.
#[derive(Clone, PartialEq, Eq)]
pub struct ProjectReader {
    channel: ImageReader,
    peer: String,
    project: String,
}

impl ProjectReader {
    pub async fn versions(&self, skip: &HashMap<String, usize>) -> Result<VersionPage> {
        #[derive(Serialize)]
        struct Versions<'a> {
            project: &'a str,
            skip: &'a HashMap<String, usize>,
        }
        let args = Versions { project: &self.project, skip };
        self.channel
            .fetch(&self.peer, "versions", args, Destination::Versions)
            .await
    }

    pub async fn revision(&self, path: &str, id: &str, parent: bool) -> Result<Text> {
        #[derive(Serialize)]
        struct Revision<'a> {
            project: &'a str,
            path: &'a str,
            id: &'a str,
            parent: bool,
        }
        let args = Revision { project: &self.project, path, id, parent };
        self.channel
            .fetch(&self.peer, "revision", args, Destination::Revision)
            .await
    }

    pub async fn files(&self) -> Result<Vec<String>> {
        let args = Project { project: self.project.clone() };
        self.channel
            .fetch(&self.peer, "files", args, Destination::Files)
            .await
    }

    pub async fn read(&self, path: &str) -> Result<Document> {
        let args = FileRequest { project: &self.project, path };
        let snapshot = self
            .channel
            .fetch(&self.peer, "read", args, Destination::Document)
            .await?;
        self.channel
            .resolve(&self.peer, &Pages::default(), snapshot)
            .await?
            .ok_or(ErrorKind::InvalidData.into())
    }

    pub async fn read_text(&self, path: &str) -> Result<ProjectText> {
        #[derive(Serialize)]
        struct ReadText<'a> {
            project: &'a str,
            path: &'a str,
            text_only: bool,
        }
        let args = ReadText { project: &self.project, path, text_only: true };
        self.channel.fetch(&self.peer, "read", args, Destination::Read).await
    }
}

impl Network {
    /// One editor request slot, but a fresh authenticated stream and timeout
    /// per page. Never continue a transfer on a replacement login.
    pub fn history_call<F: Future<Output = Result<Upload>> + Send + 'static>(
        &mut self,
        peer: &str,
        pages: Pages,
        tool: &'static str,
        prepare: F,
    ) -> Result<u64> {
        let (channel, runtime) = self
            .with_peer(peer, |s| (s.calls.downgrade(), s.runtime.clone()))
            .map_err(|_| ErrorKind::NotConnected)?;
        let channel = ImageReader(channel, Arc::downgrade(&self.callback));
        let peer = peer.to_owned();
        self.submit(|mut response| {
            runtime.spawn(async move {
                let exchange = async {
                    let args = prepare
                        .await?
                        .stage(|page| {
                            channel.fetch(&peer, "history_page", page, Destination::Offset)
                        })
                        .await?;
                    // Only this call can mutate the manuscript. Never replay it on page failure.
                    match tool {
                        "scratch" => {
                            let reply =
                                channel.send(&peer, tool, args, Destination::Scratch).await?;
                            channel.resolve(&peer, &pages, reply).await.map(Response::Scratch)
                        }
                        "history" => {
                            let reply =
                                channel.send(&peer, tool, args, Destination::History).await?;
                            channel.resolve(&peer, &pages, reply).await.map(Response::History)
                        }
                        "read" | "save" => {
                            let reply =
                                channel.send(&peer, tool, args, Destination::Document).await?;
                            channel.resolve(&peer, &pages, reply).await.map(Response::Document)
                        }
                        _ => Err(ErrorKind::InvalidInput.into()),
                    }
                };
                select! {
                    biased;
                    () = response.closed() => (),
                    result = exchange => { let _ = response.send(result); }
                }
            });
            Ok(())
        })
    }

    pub fn image_reader(&self, peer: &str) -> Option<ImageReader> {
        let calls = self.with_peer(peer, |s| s.calls.downgrade()).ok()?;
        Some(ImageReader(calls, Arc::downgrade(&self.callback)))
    }

    pub fn project_reader(&self, peer: &str, project: &str) -> Option<ProjectReader> {
        Some(ProjectReader {
            channel: self.image_reader(peer)?,
            peer: peer.into(),
            project: project.into(),
        })
    }
}
