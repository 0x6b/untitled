use std::io::{Error, ErrorKind, Result};

use untitled_workspace::{Arguments, Outbound, request};

use super::Network;
use crate::{
    Response,
    exchange::{Call, Destination, Sender},
};

impl Network {
    /// Queue a tool call by stable peer ID. Its response arrives through `poll`.
    pub fn call(&mut self, peer: &str, name: &str, arguments: Arguments) -> Result<u64> {
        let route = Self::route(name, &arguments)?;
        self.enqueue(peer, request(name, arguments)?.into(), route)
    }

    fn route(name: &str, arguments: &Arguments) -> Result<fn(Sender<Response>) -> Destination> {
        let enabled = |key: &str| arguments.get(key).is_some_and(|flag| flag == true);
        Ok(match name {
            "ed" => Destination::Ed,
            "projects" => Destination::Projects,
            "files" if enabled("metadata") => Destination::Tree,
            "ime" => Destination::Ime,
            "ed_settings" => Destination::EdSettings,
            "search" if enabled("cancel") => Destination::Done,
            "search" if arguments.get("offset").is_some_and(|offset| !offset.is_null()) => {
                Destination::Search
            }
            "files" | "search" => Destination::Paths,
            "read" if enabled("preview") => Destination::Preview,
            "read" if enabled("text_only") => Destination::Copy,
            "create" | "read" => Destination::Created,
            "move" => Destination::Moved,
            "paste_image" => Destination::ImageName,
            "commit" | "answer-commit" => Destination::Review,
            "commit_status" => Destination::CommitStatus,
            _ => return Err(ErrorKind::InvalidInput.into()),
        })
    }

    pub fn notify_changed(&mut self, peer: &str) -> Result<u64> {
        self.enqueue(peer, Outbound::Changed, Destination::Done)
    }

    /// Prepare a frozen editor snapshot before submitting it to the original
    /// authenticated session. A replacement session never inherits queued work.
    pub fn call_prepared(
        &mut self,
        peer: &str,
        name: &'static str,
        prepare: impl FnOnce() -> Result<Arguments> + Send + 'static,
    ) -> Result<u64> {
        let calls = self.sender(peer)?;
        let peer = peer.to_owned();
        let runtime = self.session.borrow().runtime.clone().ok_or(ErrorKind::NotConnected)?;
        self.submit(|response| {
            runtime.spawn_blocking(move || {
                if response.is_closed() {
                    return;
                }
                match prepare()
                    .and_then(|args| Ok((Self::route(name, &args)?, request(name, args)?)))
                {
                    Ok((route, request)) if !response.is_closed() => {
                        let _ = calls.try_send(Call {
                            peer,
                            request: request.into(),
                            response: route(response),
                        });
                    }
                    Err(error) => {
                        let _ = response.send(Err(Error::other(error)));
                    }
                    _ => (),
                }
            });
            Ok(())
        })
    }

    fn enqueue(
        &mut self,
        peer: &str,
        request: Outbound,
        route: fn(Sender<Response>) -> Destination,
    ) -> Result<u64> {
        let calls = self.sender(peer)?;
        self.submit(|response| {
            calls
                .try_send(Call {
                    peer: peer.into(),
                    request,
                    response: route(response),
                })
                .map_err(|_| ErrorKind::NotConnected.into())
        })
    }
}
