use std::{io::Result, time::Duration};

use serde::de::DeserializeOwned;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::oneshot,
    time::timeout,
};
use untitled_sync::{Document, HistoryAck, Page, ScratchReply, Snapshot};
use untitled_workspace::{Outbound, Reply, Text, VersionPage, client};

use crate::{ProjectText, Response};

pub(super) struct Call {
    pub(super) peer: String,
    pub(super) request: Outbound,
    pub(super) response: Destination,
}

pub(super) type Sender<T> = oneshot::Sender<Result<T>>;

pub(super) enum Destination {
    Ed(Sender<Response>),
    Projects(Sender<Response>),
    Tree(Sender<Response>),
    Search(Sender<Response>),
    Ime(Sender<Response>),
    EdSettings(Sender<Response>),
    Paths(Sender<Response>),
    Preview(Sender<Response>),
    Copy(Sender<Response>),
    Created(Sender<Response>),
    Moved(Sender<Response>),
    ImageName(Sender<Response>),
    Review(Sender<Response>),
    CommitStatus(Sender<Response>),
    Done(Sender<Response>),
    Document(Sender<Snapshot<Option<Document>>>),
    History(Sender<Snapshot<HistoryAck>>),
    Scratch(Sender<Snapshot<Option<ScratchReply>>>),
    Page(Sender<Page>),
    Offset(Sender<u64>),
    Image(Sender<String>),
    Files(Sender<Vec<String>>),
    Read(Sender<ProjectText>),
    Versions(Sender<VersionPage>),
    Revision(Sender<Text>),
}

// Keep connection setup and decoding under one deadline, regardless of reply type.
pub(super) struct Exchange<T> {
    pub(super) connect: T,
    pub(super) request: Outbound,
    pub(super) limit: Duration,
}

impl<S, C, F, T> Exchange<T>
where
    T: Future<Output = Result<(S, C)>>,
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    C: Fn() -> F + Clone + Send + 'static,
    F: Future<Output = Result<()>> + Send + 'static,
{
    async fn receive<R: DeserializeOwned>(self) -> Result<R> {
        self.decode(Reply::json).await
    }

    async fn decode<R>(self, decode: fn(Reply) -> Result<R>) -> Result<R> {
        timeout(self.limit, async {
            let (socket, check) = self.connect.await?;
            decode(client(socket, self.request, check).await?)
        })
        .await?
    }

    pub(super) async fn run(self, destination: Destination) {
        use Destination::{
            CommitStatus, Copy, Created, Document, Done, Ed, Files, History, Image, ImageName, Ime,
            Moved, Offset, Page, Paths, Preview, Projects, Read, Review, Revision, Scratch, Search,
            Tree, Versions,
        };
        match destination {
            Ed(tx) => drop(tx.send(self.receive().await.map(Response::Ed))),
            Projects(tx) => drop(tx.send(self.receive().await.map(Response::Projects))),
            Tree(tx) => drop(tx.send(self.receive().await.map(Response::Tree))),
            Search(tx) => drop(tx.send(self.receive().await.map(Response::Search))),
            Ime(tx) => drop(tx.send(self.receive().await.map(Response::Ime))),
            Destination::EdSettings(tx) => drop(tx.send(self.receive().await.map(Response::EdSettings))),
            Paths(tx) => drop(tx.send(self.receive().await.map(Response::Paths))),
            Preview(tx) => drop(tx.send(self.receive().await.map(Response::Preview))),
            Copy(tx) => drop(tx.send(self.receive().await.map(Response::Copy))),
            Created(tx) => drop(tx.send(self.receive().await.map(Response::Document))),
            Moved(tx) => drop(tx.send(self.receive().await.map(Response::Moved))),
            ImageName(tx) => drop(tx.send(self.receive().await.map(Response::ImageName))),
            Review(tx) => {
                drop(tx.send(self.decode(Reply::review).await.map(Response::Review)));
            }
            CommitStatus(tx) => drop(tx.send(self.receive().await.map(Response::CommitStatus))),
            Done(tx) => drop(tx.send(self.receive().await.map(|()| Response::Done))),
            Document(tx) => drop(tx.send(self.receive().await)),
            History(tx) => drop(tx.send(self.receive().await)),
            Scratch(tx) => drop(tx.send(self.receive().await)),
            Page(tx) => drop(tx.send(self.receive().await)),
            Offset(tx) => drop(tx.send(self.receive().await)),
            Image(tx) => drop(tx.send(self.receive().await)),
            Files(tx) => drop(tx.send(self.receive().await)),
            Read(tx) => drop(tx.send(self.receive().await)),
            Versions(tx) => drop(tx.send(self.receive().await)),
            Revision(tx) => drop(tx.send(self.receive().await)),
        }
    }
}
