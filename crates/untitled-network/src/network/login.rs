use std::{
    io::{Error, Result},
    mem::take,
    thread,
    time::Duration,
};

use gethostname::gethostname;
use open::that_detached;
use rustls::crypto::aws_lc_rs::default_provider;
use serde_json::{from_slice, to_vec};
use tailscale::{AuthState, Config, Device, keys::PersistState};
use tokio::{
    runtime::Builder,
    select,
    sync::watch::{Sender, channel},
    time::{sleep, timeout},
};

use super::Network;
use crate::{
    discovery::listen,
    session::{Session, Worker},
};

/// Accessed synchronously before the network worker starts and after it detaches.
pub trait IdentityStore {
    fn load(&self) -> Result<Option<Vec<u8>>>;
    fn save(&self, identity: Option<Vec<u8>>) -> Result<()>;
}

#[derive(Default)]
enum Login {
    #[default]
    Resume,
    Browser,
    Terminal,
}

impl Network {
    pub fn resume(db: &impl IdentityStore) -> Self {
        Self::connect(db, Login::Resume)
    }

    pub fn terminal_login(db: &impl IdentityStore) -> Self {
        Self::connect(db, Login::Terminal)
    }

    fn connect(db: &impl IdentityStore, login: Login) -> Self {
        // Both the editor's HTTP client and Tailscale use rustls with different providers.
        let _ = default_provider().install_default();
        let mut network = Self::disconnected();
        network.start(db, login);
        network
    }

    pub fn login(&mut self, db: &impl IdentityStore) -> String {
        if self.status.has_changed().is_err() {
            self.start(db, Login::Browser);
        }
        self.status()
    }

    pub fn logout(&mut self, db: &impl IdentityStore) -> String {
        let callback = self.callback.lock().unwrap().take();
        *self = Self::disconnected();
        *self.callback.lock().unwrap() = callback;
        self.wake.wake_by_ref();
        match db.save(None) {
            Ok(()) => "Network off. Remove the device separately in Tailscale.".into(),
            Err(e) => format!("Stopped but could not remove the local device identity: {e}"),
        }
    }

    fn start(&mut self, db: &impl IdentityStore, login: Login) {
        let (tx, rx) = channel("Connecting to Tailscale…".into());
        self.status = rx;
        let config = match config(db, !matches!(login, Login::Resume)) {
            Ok(Some(config)) => config,
            Ok(None) => {
                tx.send_replace("Network off. :login-network enables editor networking.".into());
                return;
            }
            Err(e) => {
                tx.send_replace(e.to_string());
                return;
            }
        };
        let (session, sessions) = channel(Session::default());
        self.session = sessions;
        let worker = Worker { session, requests: self.request_channel() };
        let status = tx;
        let launch = thread::Builder::new().name("editor-network".into()).spawn(move || {
            // Shut down on one thread: a DERP dial must not poll its cancelled
            // child tasks on another worker while the runtime is being dropped.
            match Builder::new_current_thread().enable_all().build() {
                Ok(rt) => {
                    rt.block_on(run(&config, login, &status, &worker));
                    rt.shutdown_timeout(Duration::from_secs(2));
                }
                Err(e) => {
                    status.send_replace(e.to_string());
                }
            }
            drop(status);
            drop(worker.session);
            worker.requests.wake.wake_by_ref();
        });
        if let Err(e) = launch {
            self.status = channel(e.to_string()).1;
        }
    }
}

pub(super) async fn retry(status: &Sender<String>, worker: &Worker, seconds: u64) -> bool {
    status.send_replace(format!("Connection interrupted. Retrying in {seconds}s…"));
    worker.requests.wake.wake_by_ref();
    select! {
        () = status.closed() => false,
        () = sleep(Duration::from_secs(seconds)) => true,
    }
}

async fn run(config: &Config, mut login: Login, status: &Sender<String>, worker: &Worker) {
    let mut seconds = 1;
    loop {
        status.send_replace("Connecting to Tailscale…".into());
        worker.requests.wake.wake_by_ref();
        let startup = select! {
            () = status.closed() => return,
            result = timeout(Duration::from_secs(30), Device::new(config, None)) => result,
        };
        if let Ok(Ok(device)) = startup {
            let result = select! {
                () = status.closed() => Ok(()),
                result = authorize(&device, &mut login, status, worker) => result,
            };
            if worker.session.borrow().calls.is_some() {
                seconds = 1;
            }
            worker.publish(Session::default());
            device.shutdown(Some(Duration::from_secs(2))).await;
            if result.is_ok() || status.is_closed() {
                return;
            }
        }
        // Browser approval can race registration (HTTP 410). Keep the same keys.
        if !retry(status, worker, seconds).await {
            return;
        }
        seconds = (seconds * 2).min(60);
    }
}

async fn authorize(
    device: &Device,
    login: &mut Login,
    status: &Sender<String>,
    worker: &Worker,
) -> Result<()> {
    let auth = timeout(Duration::from_secs(30), device.is_authorized())
        .await?
        .map_err(Error::other)?;
    // Never prompt again during an automatic reconnect.
    let login = take(login);
    let wait = match auth {
        AuthState::NotAuthorized(url) => {
            if matches!(login, Login::Resume) {
                status.send_replace("Sign in again with :login-network".into());
                return Ok(());
            }
            if url.scheme() != "https" || url.host_str() != Some("login.tailscale.com") {
                status.send_replace("Unexpected Tailscale login address".into());
                return Ok(());
            }
            // Editor messages can be checkpointed. Never put the login URL in one.
            if matches!(login, Login::Terminal) {
                eprintln!("Open this Tailscale URL in your browser:\n{url}");
            } else if that_detached(url.as_str()).is_err() {
                status.send_replace("Could not open the browser. Retry with :login-network".into());
                return Ok(());
            }
            status.send_replace("Waiting for Tailscale approval in your browser".into());
            worker.requests.wake.wake_by_ref();
            Duration::from_secs(300)
        }
        AuthState::Authorized => Duration::from_secs(30),
    };
    let node = timeout(wait, device.self_node()).await?.map_err(Error::other)?;
    listen(device, node, status, worker).await
}

pub(super) fn config(db: &impl IdentityStore, interactive: bool) -> Result<Option<Config>> {
    let key_state = match db.load()? {
        Some(bytes) => from_slice(&bytes)
            .map_err(|_| Error::other("Cannot read the saved Tailscale identity"))?,
        None if !interactive => return Ok(None),
        None => {
            let keys = PersistState::default();
            db.save(Some(to_vec(&keys)?))?;
            keys
        }
    };
    let host = gethostname();
    let label: String = host
        .to_string_lossy()
        .split('.')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(54)
        .collect();
    let label = label.trim_matches('-');
    let name = if label.is_empty() { "editor" } else { label };
    Ok(Some(Config {
        requested_hostname: Some(format!("untitled-{name}")),
        client_name: Some("untitled".into()),
        key_state,
        ..Config::default()
    }))
}
