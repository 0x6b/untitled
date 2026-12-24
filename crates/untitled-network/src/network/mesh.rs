use std::thread;

use tokio::{
    io::duplex,
    join,
    runtime::Builder,
    select,
    sync::{mpsc, watch},
};
use untitled_workspace as rpc;

use super::Network;
use crate::{
    discovery::SESSION_LIMIT,
    exchange::{Call, Exchange},
    session::{CAPACITY, Session},
};

impl Network {
    /// Exercise the same asynchronous MCP client, server and event queues as a
    /// pair of authenticated peers without enrolling devices in a real tailnet.
    pub fn pair() -> (Self, Self) {
        let [a, b] = Self::mesh(["A", "B"]);
        (a, b)
    }

    /// Keep stable device IDs across test runs with different sets of online editors.
    pub fn mesh<const N: usize>(ids: [&'static str; N]) -> [Self; N] {
        let mut networks = ids.map(|_| Self::disconnected());
        let routes = networks.each_mut().map(Self::request_channel);
        for (id, network) in ids.into_iter().zip(&mut networks) {
            let peers: Vec<_> = ids.into_iter().filter(|&p| p != id).collect();
            let routes = routes.clone();
            let (calls, mut jobs) = mpsc::channel::<Call>(CAPACITY);
            let rt = Builder::new_current_thread().enable_all().build().unwrap();
            let (session, mut state) = watch::channel(Session {
                peers: peers.iter().map(|&p| (p.into(), p.into())).collect(),
                calls: Some(calls),
                runtime: Some(rt.handle().clone()),
            });
            state.mark_changed();
            network.session = state;
            network.status = watch::channel(format!("{id} · {}", peers.join(", "))).1;
            thread::spawn(move || {
                rt.block_on(async move {
                    loop {
                        let job = select! {
                            _ = session.closed() => break,
                            next = jobs.recv() => match next {Some(job)=>job,None=>break},
                        };
                        let tx = routes[ids.iter().position(|&p| p == job.peer).unwrap()].clone();
                        tokio::spawn(async move {
                            let (a, b) = duplex(1024);
                            let client = Exchange {
                                connect: async move { Ok((a, || async { Ok(()) })) },
                                request: job.request,
                                limit: SESSION_LIMIT,
                            };
                            let server = rpc::server(b, id, &tx, || async { Ok(()) });
                            let _ = join!(client.run(job.response), server);
                        });
                    }
                });
            });
        }
        networks
    }
}
