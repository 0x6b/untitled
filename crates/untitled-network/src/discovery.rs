use std::{
    future::ready,
    io::{Error, ErrorKind, Result},
    net::IpAddr,
    sync::Arc,
    time::Duration,
};

use futures::{
    StreamExt, TryStreamExt,
    future::BoxFuture,
    stream::{iter, poll_fn, try_unfold},
};
use tailscale::{Device, NodeInfo, netstack::TcpListener};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    runtime::Handle,
    select,
    sync::{mpsc, mpsc::channel, watch},
    time::{sleep, timeout},
};
use untitled_workspace::{Outbound, server};

use crate::{
    exchange::{Call, Exchange},
    session::{CAPACITY, Session, Worker},
};

const PORT: u16 = 47325;
const DEADLINE: Duration = Duration::from_secs(5);
// Allow an owner-side Ed request plus transfer of the manuscript in both directions.
pub(super) const SESSION_LIMIT: Duration = Duration::from_secs(180);
// v6 owners silently ignore the draft precondition on first save.
const VERSION: u16 = 7;

fn deadline(request: &Outbound) -> Duration {
    match request {
        Outbound::Changed => DEADLINE,
        Outbound::Tool(call) => match call.name.as_ref() {
            "projects" => Duration::from_secs(10),
            "files" | "search" | "read" | "image" => Duration::from_secs(30),
            "scratch" | "history" | "ime" | "ed_settings" => Duration::from_secs(60),
            // Writes may include formatting, checkpointing and a disk flush.
            _ => SESSION_LIMIT,
        },
        Outbound::Local(_) => SESSION_LIMIT,
    }
}

fn personal(user: i64, sharer: i64, tags: &[String]) -> Option<i64> {
    (user > 0 && sharer == 0 && tags.is_empty()).then_some(user)
}

fn owner(node: &NodeInfo) -> Option<i64> {
    personal(node.user, node.sharer, &node.tags)
}

fn same_owner(local: &str, user: i64, peer: &str, owner: Option<i64>, expected: &str) -> bool {
    !peer.is_empty() && peer != local && peer == expected && owner == Some(user)
}

fn eligible(local: &NodeInfo, peer: &NodeInfo, expected: &str) -> bool {
    peer.hostname.starts_with("untitled-")
        && same_owner(&local.stable_id.0, local.user, &peer.stable_id.0, owner(peer), expected)
}

async fn check_local(device: &Device, local: &NodeInfo) -> Result<()> {
    let current = device.self_node().await.map_err(Error::other)?;
    if owner(&current) != Some(local.user)
        || current.stable_id != local.stable_id
        || current.tailnet_address != local.tailnet_address
    {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

async fn authenticate(
    device: &Device,
    local: &NodeInfo,
    ip: IpAddr,
    expected: Option<&str>,
) -> Result<NodeInfo> {
    check_local(device, local).await?;
    let peer = device
        .peer_by_tailnet_ip(ip)
        .await
        .map_err(Error::other)?
        .ok_or(ErrorKind::PermissionDenied)?;
    if ip != peer.tailnet_address.ipv4.addr()
        || !eligible(local, &peer, expected.unwrap_or(&peer.stable_id.0))
    {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(peer)
}

fn label(node: &NodeInfo) -> String {
    format!("{} ({})", node.hostname, node.tailnet_address.ipv4.addr())
}

pub(super) async fn listen(
    device: &Device,
    local: NodeInfo,
    status: &watch::Sender<String>,
    worker: &Worker,
) -> Result<()> {
    if owner(&local).is_none() || local.stable_id.0.is_empty() {
        status.send_replace("Network disabled: a personal, unshared device is required".into());
        return Ok(());
    }
    let addr = local.tailnet_address.ipv4.addr();
    let listener = device.tcp_listen((addr, PORT).into()).await.map_err(Error::other)?;
    status.send_replace(format!("{} · Looking for editors…", label(&local)));
    let (calls, mut rx) = channel::<Call>(CAPACITY);
    let outgoing = poll_fn(|cx| rx.poll_recv(cx)).for_each_concurrent(CAPACITY, |call| async {
        Exchange {
            connect: connect(device, &local, call.peer),
            limit: deadline(&call.request),
            request: call.request,
        }
        .run(call.response)
        .await;
    });
    select! {
        result = serve(device, &listener, &local, worker) => result,
        result = discover(device, &local, status, worker, calls) => result,
        () = outgoing => Ok(()),
    }
}

fn verifier(
    device: &Device,
    local: &NodeInfo,
    ip: IpAddr,
    peer: String,
) -> impl Fn() -> BoxFuture<'static, Result<()>> + Clone + use<> {
    let identity = Arc::new((device.clone(), local.clone(), peer));
    move || {
        let identity = identity.clone();
        Box::pin(async move {
            let (device, local, expected) = &*identity;
            authenticate(device, local, ip, Some(expected)).await.map(|_| ())
        })
    }
}

async fn connect(
    device: &Device,
    local: &NodeInfo,
    expected: String,
) -> Result<(
    impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    impl Fn() -> BoxFuture<'static, Result<()>> + Clone + Send + 'static,
)> {
    let peer = device
        .peers()
        .await
        .map_err(Error::other)?
        .into_iter()
        .find(|p| eligible(local, p, &expected))
        .ok_or(ErrorKind::PermissionDenied)?;
    let addr = peer.tailnet_address.ipv4.addr();
    let mut socket = device.tcp_connect((addr, PORT).into()).await.map_err(Error::other)?;
    let ip = socket.remote_addr().ip();
    if ip != addr {
        return Err(ErrorKind::PermissionDenied.into());
    }
    // Discovery may predate a peer upgrade. Negotiate before sending any arguments.
    timeout(DEADLINE, greet(&mut socket, true)).await??;
    Ok((socket, verifier(device, local, ip, expected)))
}

async fn serve(
    device: &Device,
    listener: &TcpListener,
    local: &NodeInfo,
    worker: &Worker,
) -> Result<()> {
    try_unfold(listener, |listener| async move {
        let socket = listener.accept().await.map_err(Error::other)?;
        Ok(Some((socket, listener)))
    })
    .try_for_each_concurrent(CAPACITY, |mut socket| async move {
        let ip = socket.remote_addr().ip();
        let _ = timeout(SESSION_LIMIT, async {
            let peer = authenticate(device, local, ip, None).await?.stable_id.0;
            if !timeout(DEADLINE, reply(&mut socket)).await?? {
                return Ok(());
            }
            server(socket, &peer, &worker.requests, verifier(device, local, ip, peer.clone())).await
        })
        .await;
        Ok(())
    })
    .await
}

async fn discover(
    device: &Device,
    local: &NodeInfo,
    status: &watch::Sender<String>,
    worker: &Worker,
    calls: mpsc::Sender<Call>,
) -> Result<()> {
    loop {
        timeout(DEADLINE, check_local(device, local)).await??;
        let peers = timeout(DEADLINE, device.peers()).await?.map_err(Error::other)?;
        let mut probes: Vec<_> =
            iter(peers.into_iter().filter(|p| eligible(local, p, &p.stable_id.0)))
                .map(|peer| async move {
                    let probe = async {
                        let ip = peer.tailnet_address.ipv4.addr();
                        let mut socket = device.tcp_connect((ip, PORT).into()).await.ok()?;
                        let actual = authenticate(
                            device,
                            local,
                            socket.remote_addr().ip(),
                            Some(&peer.stable_id.0),
                        )
                        .await
                        .ok()?;
                        let failure = greet(&mut socket, false).await.err().map(|err| {
                            if err.kind() == ErrorKind::Unsupported {
                                err.to_string()
                            } else {
                                format!("local v{VERSION}, peer unknown; check both editors")
                            }
                        });
                        Some((peer.stable_id.0, label(&actual), failure))
                    };
                    timeout(DEADLINE, probe).await.ok().flatten()
                })
                .buffer_unordered(4)
                .filter_map(ready)
                .collect()
                .await;
        probes.sort();
        let others = if probes.is_empty() {
            "No other editors online".into()
        } else {
            probes
                .iter()
                .map(|(_, label, failure)| match failure {
                    None => label.clone(),
                    Some(reason) => format!("{label}: handshake failed ({reason})"),
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        status.send_replace(format!("{} · {others}", label(local)));
        worker.publish(Session {
            peers: probes
                .into_iter()
                .filter_map(|(id, label, failure)| failure.is_none().then_some((id, label)))
                .collect(),
            calls: Some(calls.clone()),
            runtime: Some(Handle::current()),
        });
        sleep(Duration::from_secs(10)).await;
    }
}

// Read exactly one bounded greeting, leaving the following mode byte untouched.
async fn greeting(socket: &mut (impl AsyncRead + Unpin)) -> Result<(u16, &'static str)> {
    let mut bytes = [0; 32];
    for i in 0..bytes.len() {
        bytes[i] = socket.read_u8().await?;
        if bytes[i] != b'\n' {
            continue;
        }
        let line = std::str::from_utf8(&bytes[..i]).map_err(|_| ErrorKind::InvalidData)?;
        let (number, verb) = line
            .strip_prefix("untitled/")
            .and_then(|s| s.split_once(' '))
            .ok_or(ErrorKind::InvalidData)?;
        let version = number.parse::<u16>().map_err(|_| ErrorKind::InvalidData)?;
        if number != version.to_string() {
            return Err(ErrorKind::InvalidData.into());
        }
        return Ok((
            version,
            match verb {
                "hello" => "hello",
                "ready" => "ready",
                "reject" => "reject",
                _ => return Err(ErrorKind::InvalidData.into()),
            },
        ));
    }
    Err(ErrorKind::InvalidData.into())
}

async fn greet(socket: &mut (impl AsyncRead + AsyncWrite + Unpin), rpc: bool) -> Result<()> {
    socket
        .write_all(format!("untitled/{VERSION} hello\n").as_bytes())
        .await?;
    let (peer, verb) = greeting(socket).await?;
    if peer != VERSION && matches!(verb, "ready" | "reject") {
        let target = if peer < VERSION { "peer" } else { "this editor" };
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!("local v{VERSION}, peer v{peer}; update {target}"),
        ));
    }
    if verb != "ready" {
        return Err(ErrorKind::InvalidData.into());
    }
    socket.write_u8(if rpc { 2 } else { 1 }).await
}

async fn reply(socket: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> Result<bool> {
    let (peer, verb) = greeting(socket).await?;
    if verb != "hello" {
        return Err(ErrorKind::InvalidData.into());
    }
    if peer != VERSION {
        socket
            .write_all(format!("untitled/{VERSION} reject\n").as_bytes())
            .await?;
        return Err(ErrorKind::Unsupported.into());
    }
    socket
        .write_all(format!("untitled/{VERSION} ready\n").as_bytes())
        .await?;
    match socket.read_u8().await? {
        1 => Ok(false),
        2 => Ok(true),
        _ => Err(ErrorKind::InvalidData.into()),
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::duplex;

    use super::*;

    #[test]
    fn only_personal_nodes_have_an_owner() {
        assert_eq!(personal(42, 0, &[]), Some(42));
        assert_eq!(personal(0, 0, &[]), None);
        assert_eq!(personal(42, 7, &[]), None);
        assert_eq!(personal(42, 0, &["tag:writer".into()]), None);
    }

    #[test]
    fn only_the_expected_distinct_personal_node_is_accepted() {
        assert!(same_owner("a", 42, "b", Some(42), "b"));
        assert!(!same_owner("a", 42, "b", Some(43), "b"));
        assert!(!same_owner("a", 42, "b", None, "b"));
        assert!(!same_owner("a", 42, "a", Some(42), "a"));
        assert!(!same_owner("a", 42, "", Some(42), ""));
        assert!(!same_owner("a", 42, "c", Some(42), "b"));
    }

    #[tokio::test]
    async fn discovery_requires_the_editor_protocol_in_both_directions() -> Result<()> {
        let (mut a, mut b) = duplex(4);
        assert!(!tokio::try_join!(greet(&mut a, false), reply(&mut b))?.1);
        assert!(tokio::try_join!(greet(&mut a, true), reply(&mut b))?.1);
        let (mut a, mut b) = duplex(64);
        a.write_all(b"untitled/6 hello\n").await?;
        assert_eq!(reply(&mut b).await.unwrap_err().kind(), ErrorKind::Unsupported);
        drop(b);
        assert_eq!(greeting(&mut a).await?, (VERSION, "reject"));
        assert!(a.read_u8().await.is_err());
        let (mut a, mut b) = duplex(64);
        b.write_all(b"untitled/6 ready\n").await?;
        assert_eq!(
            greet(&mut a, true).await.unwrap_err().to_string(),
            "local v7, peer v6; update peer"
        );
        drop(a);
        let mut sent = Vec::new();
        b.read_to_end(&mut sent).await?;
        assert_eq!(sent, b"untitled/7 hello\n");
        let (mut a, mut b) = duplex(64);
        b.write_all(b"untitled/10 reject\n").await?;
        assert_eq!(
            greet(&mut a, true).await.unwrap_err().to_string(),
            "local v7, peer v10; update this editor"
        );
        for invalid in [
            "untitled/07 ready\n",
            "untitled/7 reject\n",
            "untitled/7 hello\n",
            "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
        ] {
            let (mut a, mut b) = duplex(64);
            b.write_all(invalid.as_bytes()).await?;
            assert_eq!(greet(&mut a, true).await.unwrap_err().kind(), ErrorKind::InvalidData);
        }
        Ok(())
    }
}
