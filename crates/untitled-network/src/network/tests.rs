#[cfg(test)]
use std::thread::current;
use std::{
    cell::RefCell,
    io::{Error, ErrorKind, Result},
    sync::{Arc, Mutex, mpsc::Receiver},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    pin,
    runtime::{Builder, Handle},
    sync::{mpsc, oneshot, watch},
    task::yield_now,
    time::timeout,
};
use untitled_workspace as rpc;

use super::{
    Connection, IdentityStore, Network,
    login::{config, retry},
};
use crate::{
    Event, Reply, Response,
    exchange::Destination,
    session::{CAPACITY, Session, Worker},
};

#[derive(Default)]
struct Identity {
    bytes: RefCell<Option<Vec<u8>>>,
    read_only: bool,
}

impl IdentityStore for Identity {
    fn load(&self) -> Result<Option<Vec<u8>>> {
        Ok(self.bytes.borrow().clone())
    }

    fn save(&self, identity: Option<Vec<u8>>) -> Result<()> {
        if self.read_only {
            return Err(ErrorKind::PermissionDenied.into());
        }
        self.bytes.replace(identity);
        Ok(())
    }
}

fn wakes(network: &mut Network) -> Receiver<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    network.set_waker(move || {
        let _ = tx.send(());
    });
    rx.try_recv().expect("initial drain");
    rx
}

#[tokio::test]
async fn logout_interrupts_reconnect_even_at_the_backoff_limit() {
    let mut network = Network::disconnected();
    let (status, rx) = watch::channel(String::new());
    network.status = rx;
    let (session, rx) = watch::channel(None);
    network.session = rx;
    let worker = Worker { session, requests: network.request_channel() };
    let ready = wakes(&mut network);
    let wait = retry(&status, &worker, 60);
    pin!(wait);
    assert!(futures::poll!(&mut wait).is_pending());
    ready.try_recv().unwrap();
    assert_eq!(network.connection(), Connection::Connecting);
    assert!(network.status().contains("60s"));
    drop(network);
    assert!(!timeout(Duration::from_secs(1), wait).await.unwrap());
}

#[test]
fn registering_after_completion_drains_pending_and_cancellation_wakes() -> Result<()> {
    let mut network = Network::disconnected();
    assert!(matches!(network.poll(), Some(Event::Peers(_))));
    let completed = network.submit(|tx| {
        tx.send(Ok(Response::Done)).unwrap();
        Ok(())
    })?;
    let mut sender = None;
    let cancelled = network.submit(|tx| {
        sender = Some(tx);
        Ok(())
    })?;
    let ready = wakes(&mut network);
    assert!(matches!(network.poll(), Some(Event::Response {id, result: Ok(_)}) if id == completed));
    assert!(network.poll().is_none());
    drop(sender);
    ready.try_recv().unwrap();
    assert!(
        matches!(network.poll(), Some(Event::Response {id, result: Err(_)}) if id == cancelled)
    );
    Ok(())
}

#[test]
fn blocked_snapshot_does_not_stall_other_calls_or_send_on_failure() -> Result<()> {
    let (mut a, mut b) = Network::pair();
    let a_ready = wakes(&mut a);
    let b_ready = wakes(&mut b);
    assert!(matches!(a.poll(), Some(Event::Peers(_))));
    assert!(matches!(b.poll(), Some(Event::Peers(_))));
    let wait = Duration::from_secs(5);
    let (release, blocked) = std::sync::mpsc::channel();
    let save = a.call_prepared("B", "save", move || {
        blocked.recv_timeout(wait).unwrap();
        Err(Error::other("checkpoint failed"))
    })?;
    let list = a.call("B", "projects", rpc::Arguments::new())?;
    b_ready.recv_timeout(wait).unwrap();
    let Some(Event::Request { request, reply, .. }) = b.poll() else { panic!() };
    assert!(matches!(*request, rpc::Request::Projects {}));
    reply.send(rpc::Output::json([] as [rpc::Listing; 0]));
    a_ready.recv_timeout(wait).unwrap();
    assert!(matches!(a.poll(), Some(Event::Response {id, result: Ok(_)}) if id == list));
    release.send(()).unwrap();
    a_ready.recv_timeout(wait).unwrap();
    assert!(
        matches!(a.poll(), Some(Event::Response {id, result: Err(e)}) if id == save && e.to_string() == "checkpoint failed")
    );
    assert!(b.poll().is_none());
    Ok(())
}

#[test]
fn pair_wakes_for_requests_background_and_responses_without_polling() -> Result<()> {
    let (mut a, mut b) = Network::pair();
    let a_ready = wakes(&mut a);
    let b_ready = wakes(&mut b);
    assert!(matches!(a.poll(), Some(Event::Peers(_))));
    assert!(matches!(b.poll(), Some(Event::Peers(_))));
    let call = a.call("B", "projects", rpc::Arguments::new())?;
    let wait = Duration::from_secs(5);
    b_ready.recv_timeout(wait).unwrap();
    let Some(Event::Request { reply, .. }) = b.poll() else { panic!() };
    assert!(a.poll().is_none());
    let io = untitled_runtime::network()?.id();
    let job = a.background_response(move || {
        assert_eq!(Handle::current().id(), io);
        Ok(Response::DiskChanged(true))
    })?;
    assert_ne!(call, job);
    a_ready.recv_timeout(wait).unwrap();
    assert!(
        matches!(a.poll(), Some(Event::Response {id, result: Ok(Response::DiskChanged(true))}) if id == job)
    );
    assert!(a.poll().is_none());
    reply.send(rpc::Output::json(json!([{"id":"p2", "name":"Notes", "recent":true, "root":null}])));
    a_ready.recv_timeout(wait).unwrap();
    assert!(
        matches!(a.poll(), Some(Event::Response {id, result: Ok(Response::Projects(rows))}) if id == call && rows.len() == 1 && rows[0].id == "p2")
    );
    assert!(a.poll().is_none());
    Ok(())
}

#[test]
fn search_pages_are_typed_but_cancellation_and_plain_search_are_payloads() -> Result<()> {
    let (mut a, mut b) = Network::pair();
    let a_ready = wakes(&mut a);
    let b_ready = wakes(&mut b);
    assert!(matches!(a.poll(), Some(Event::Peers(_))));
    assert!(matches!(b.poll(), Some(Event::Peers(_))));
    let wait = Duration::from_secs(5);
    let mut search = |args, result| -> Result<Response> {
        let call = a.call("B", "search", rpc::arguments(args)?)?;
        b_ready.recv_timeout(wait).unwrap();
        let Some(Event::Request { request, reply, .. }) = b.poll() else { panic!() };
        assert!(matches!(*request, rpc::Request::Search(_)));
        reply.send(rpc::Output::json(result));
        a_ready.recv_timeout(wait).unwrap();
        let Some(Event::Response { id, result }) = a.poll() else { panic!() };
        assert_eq!(id, call);
        result
    };
    let mut args = json!({"project":"p2", "query":"note"});
    assert!(matches!(search(args.clone(), json!([]))?, Response::Paths(v) if v.is_empty()));
    args["offset"] = json!(0);
    args["picker"] = json!("picker-1");
    let page = search(args.clone(), json!({"hits":[], "more":false}))?;
    assert!(matches!(page, Response::Search(page) if page.hits.is_empty() && !page.more));
    args["cancel"] = json!(true);
    assert!(matches!(search(args, Value::Null)?, Response::Done));
    Ok(())
}

#[tokio::test]
async fn discovery_wakes_even_unchanged_and_replaces_callback_without_leaking() {
    let mut network = Network::disconnected();
    let (session, rx) = watch::channel(None);
    network.session = rx;
    let worker = Worker { session, requests: network.request_channel() };
    let (calls, _rx) = mpsc::channel(CAPACITY);
    let publish = |peers| {
        worker.publish(Some(Session {
            peers,
            calls: calls.clone(),
            runtime: tokio::runtime::Handle::current(),
        }))
    };
    publish(Vec::new());
    assert_eq!(network.connection(), Connection::LookingForPeers);
    assert!(network.poll().is_none());
    worker.publish(None);
    assert_eq!(network.connection(), Connection::Connecting);
    assert!(network.poll().is_none());
    let cycle = || publish(vec![("a".into(), "label".into())]);
    cycle();
    let first = wakes(&mut network);
    assert!(matches!(network.poll(), Some(Event::Peers(_))));
    cycle();
    first.try_recv().unwrap();
    assert!(network.poll().is_none());
    let second = wakes(&mut network);
    assert_eq!(first.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));
    worker.publish(None);
    second.try_recv().unwrap();
    assert!(matches!(network.poll(), Some(Event::Peers(p)) if p.is_empty()));
    cycle();
    second.try_recv().unwrap();
    assert!(matches!(network.poll(), Some(Event::Peers(p)) if p.len() == 1));
    drop(network);
    cycle();
    assert_eq!(second.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));
}

#[test]
fn reply_runs_outside_the_runtime_context_and_skips_closed_requests() -> Result<()> {
    let rt = Builder::new_current_thread().build()?;
    let network = Network::disconnected();
    let (tx, rx) = oneshot::channel();
    let reply = Reply::new(tx, &network.waiting, rt.handle().clone());
    let caller = current().id();
    reply.run_json(move || Ok(current().id() != caller));
    assert!(matches!(rt.block_on(rx).unwrap()?, rpc::Output::Json(text) if text == "true"));

    let (tx, rx) = oneshot::channel();
    let reply = Reply::new(tx, &network.waiting, rt.handle().clone());
    drop(rx);
    let (ran, check) = oneshot::channel();
    reply.run_json(move || {
        ran.send(()).unwrap();
        Ok(())
    });
    assert!(check.blocking_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn editors_queue_independently_while_sharing_workers() -> Result<()> {
    let networks = [Network::disconnected(), Network::disconnected()];
    let mut replies = Vec::new();
    let (release, blocked) = std::sync::mpsc::channel::<()>();
    let blocked = Arc::new(Mutex::new(blocked));
    for i in 0..2 * CAPACITY {
        let (tx, rx) = oneshot::channel();
        let gate = blocked.clone();
        Reply::new(tx, &networks[i % 2].waiting, Handle::current()).run_json(move || {
            let _ = gate.lock().unwrap().recv();
            Ok(i)
        });
        replies.push(rx);
    }
    let (tx, mut rx) = oneshot::channel();
    Reply::new(tx, &networks[0].waiting, Handle::current()).run_json(|| Ok(()));
    assert_eq!(rx.try_recv().unwrap().unwrap_err().to_string(), "Editor busy");
    yield_now().await;
    drop(release);
    for (i, reply) in replies.into_iter().enumerate() {
        assert!(matches!(reply.await.unwrap()?, rpc::Output::Json(text) if text == i.to_string()));
    }
    Ok(())
}

#[tokio::test]
async fn calls_are_bounded_correlated_and_reset_on_logout() -> Result<()> {
    let db = Identity::default();
    let mut network = Network::disconnected();
    let (status, rx) = watch::channel(String::new());
    network.status = rx;
    let (calls, mut rx) = mpsc::channel(CAPACITY);
    let (session, sessions) = watch::channel(None);
    network.session = sessions;
    let peers = vec![("node-a".into(), "display".into())];
    session.send_replace(Some(Session {
        peers: peers.clone(),
        calls,
        runtime: tokio::runtime::Handle::current(),
    }));
    assert!(matches!(network.poll(), Some(Event::Peers(snapshot)) if snapshot == peers));
    assert!(network.call("display", "read", rpc::Arguments::new()).is_err());
    assert!(network.call("node-a", "unknown", rpc::Arguments::new()).is_err());
    let ids = (0..CAPACITY)
        .map(|_| network.call("node-a", "projects", rpc::Arguments::new()))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(
        network
            .call("node-a", "read", rpc::Arguments::new())
            .unwrap_err()
            .kind(),
        ErrorKind::WouldBlock
    );
    let Destination::Projects(first) = rx.try_recv().unwrap().response else { panic!() };
    let Destination::Projects(second) = rx.try_recv().unwrap().response else { panic!() };
    second
        .send(Ok(Response::Projects(vec![rpc::Listing {
            id: "p42".into(),
            name: "Notes".into(),
            recent: true,
            root: None,
        }])))
        .unwrap();
    assert!(
        matches!(network.poll(), Some(Event::Response {id, result: Ok(Response::Projects(rows))}) if ids[1] == id && rows.len() == 1 && rows[0].id == "p42")
    );
    let ready = wakes(&mut network);
    network.logout(&db);
    assert!(status.is_closed());
    ready.try_recv().unwrap();
    assert_eq!(
        network.background_response(|| Ok(Response::Done)).unwrap_err().kind(),
        ErrorKind::NotConnected
    );
    assert!(first.is_closed());
    assert!(matches!(network.poll(), Some(Event::Peers(snapshot)) if snapshot.is_empty()));
    assert!(network.poll().is_none());
    assert!(network.call("node-a", "read", rpc::Arguments::new()).is_err());
    Ok(())
}

#[test]
fn identity_is_opt_in_reusable_and_never_silently_replaced() -> Result<()> {
    let db = Identity::default();
    let mut network = Network::resume(&db);
    assert!(network.status().starts_with("Network off"));
    assert!(db.load()?.is_none());
    let first = config(&db, true)?.unwrap();
    let again = config(&db, false)?.unwrap();
    assert!(!again.ephemeral);
    assert!(again.requested_hostname.unwrap().starts_with("untitled-"));
    assert!(serde_json::to_vec(&first.key_state)? == serde_json::to_vec(&again.key_state)?);
    db.save(Some(vec![1]))?;
    assert!(config(&db, true).is_err());
    assert_eq!(db.load()?, Some(vec![1]));
    network.logout(&db);
    assert!(config(&db, false)?.is_none());
    Ok(())
}

#[test]
fn failed_identity_writes_prevent_start_and_are_visible_on_logout() {
    let db = Identity { read_only: true, ..Identity::default() };
    let mut network = Network::terminal_login(&db);
    assert_eq!(network.status(), Error::from(ErrorKind::PermissionDenied).to_string());
    assert!(network.logout(&db).contains("could not remove"));
}
