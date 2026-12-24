//! Notifications carry no paths, text or authority. A peer only invalidates
//! its own cached views. Periodic pulls also cover missed notifications.
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    iter::once,
    sync::{
        Arc,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    task::Waker,
    thread::{sleep, spawn},
};

use notify::{Event, EventKind, RecursiveMode, Watcher, recommended_watcher};
#[cfg(feature = "ime")]
use untitled_ime::sync::dictionary_path;
#[cfg(feature = "ime")]
use untitled_ime::sync::generation;

use super::*;

pub(super) struct Changes {
    roots: Vec<PathBuf>,
    dictionary: Option<PathBuf>,
    signature: u64,
    signal: Arc<SyncSender<()>>,
    ready: Receiver<()>,
}

impl Changes {
    fn new(roots: Vec<PathBuf>, dictionary: Option<PathBuf>, signature: u64, wake: Waker) -> Self {
        let (signal, events) = sync_channel(1);
        let (tx, ready) = sync_channel(1);
        let signal = Arc::new(signal);
        let dirs = roots.clone();
        let file = dictionary.clone();
        let send = Arc::downgrade(&signal);
        // Recursive watch setup can walk a large checkout. Keep both setup and
        // teardown off the input thread, and coalesce bursts from git/jj.
        spawn(move || {
            let parent = file.as_deref().and_then(Path::parent).map(Path::to_owned);
            let mut watcher = recommended_watcher(move |event: notify::Result<Event>| {
                if let Ok(event) = event
                    && matches!(
                        event.kind,
                        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                    )
                    && event.paths.iter().any(|p| is_markdown(p) || Some(p) == file.as_ref())
                    && let Some(send) = send.upgrade()
                {
                    let _ = send.try_send(());
                }
            })
            .ok();
            if let Some(w) = &mut watcher {
                for root in dirs {
                    let _ = w.watch(&root, RecursiveMode::Recursive);
                }
                if let Some(dir) = parent {
                    let _ = w.watch(&dir, RecursiveMode::NonRecursive);
                }
            }
            while events.recv().is_ok() {
                sleep(Duration::from_millis(250));
                let _ = events.try_recv();
                if tx.try_send(()).is_ok() {
                    wake.wake_by_ref();
                }
            }
        });
        Self { roots, dictionary, signature, signal, ready }
    }
}

impl State {
    pub(super) fn replace_peers(&mut self, peers: Vec<(String, String)>) -> bool {
        if peers == self.peers {
            return false;
        }
        let online = |id: &str| peers.iter().any(|(key, _)| key == id);
        self.searches.retain(|id, _| online(id));
        self.projects
            .retain(|p| matches!(&p.id, Remote { peer, .. } if online(peer)));
        if let Some((Remote { peer, .. }, _)) = &self.explorer
            && !online(peer)
        {
            self.explorer = None;
            self.preview = None;
            self.explorer_metadata.clear();
        }
        // A reply may already be buffered when discovery removes a peer. Forget
        // refreshes by request ID, even if the peer returns before they drain.
        // Keep writes and their verification, and finish IME work already on disk.
        let keep =
            |call: &Call| !call.background() || call.tool == Op::ImeMerge || online(&call.peer);
        self.queue.retain(keep);
        self.pending.retain(|_, call| keep(call));
        self.scratch_jobs.retain(|id, _| self.pending.contains_key(id));
        self.activity.retain(&peers);
        self.peers = peers;
        self.refresh = None;
        true
    }
}

impl Session {
    pub(super) fn refresh_peer(&mut self, peer: &str) {
        let mut calls = Vec::new();
        for tool in [Op::Projects, Op::Scratch, Op::Ime] {
            if tool == Op::Ime && !cfg!(feature = "ime") {
                continue;
            }
            let args = if tool == Op::Scratch {
                Args::Scratch { known: self.network.scratch_ack.get(peer).cloned() }
            } else {
                Args::Empty {}
            };
            calls.push(Call::background_for(peer, tool, args));
        }
        if let Some(target @ Remote { peer: key, .. }) = self
            .remote_files_target()
            .or_else(|| self.network.explorer.as_ref().map(|(id, _)| id))
            && key == peer
        {
            let explorer = self.network.explorer.as_ref().is_some_and(|(id, _)| id == target);
            calls.push(Call {
                target: target.clone(),
                revision: explorer.then_some(self.network.explorer_generation),
                ..Call::background_for(
                    peer,
                    Op::Relist,
                    Args::Relist { folders: explorer, metadata: explorer },
                )
            });
        }
        for e in self.all_tabs() {
            let Some(binding) = &e.context.remote else { continue };
            let Remote { peer: key, .. } = &binding.workspace else { continue };
            let Some(id) = e.persistent_document_id() else { continue };
            if key != peer || binding.base.is_empty() || e.buffer.dirty || !e.mode().is_editing() {
                continue;
            }
            calls.push(Call {
                peer: peer.into(),
                tool: Op::Reload,
                prepare: None,
                target: binding.workspace.clone(),
                source: Some(id.into()),
                revision: e.current_revision(),
                args: Args::Reload {
                    path: binding.path.clone(),
                    known: binding.base.clone(),
                    heads: binding.read_heads(),
                },
            });
        }
        for call in calls {
            if !self.network.pending.values().chain(&self.network.queue).any(|c| {
                c.peer == peer
                    && c.source == call.source
                    && (c.tool == call.tool || (call.tool == Op::Ime && c.tool == Op::ImeMerge))
            }) {
                self.network.queue.push_back(call);
            }
        }
    }

    pub(super) fn refresh_tab(&mut self, call: Call, doc: Option<Document>) -> Result<bool> {
        let Some(doc) = doc else { return Ok(false) };
        let Some(e) = self
            .all_tabs_mut()
            .find(|e| e.persistent_document_id() == call.source.as_deref())
        else {
            return Ok(false);
        };
        let Some(binding) = &e.context.remote else { return Ok(false) };
        let Args::Reload { path, known, .. } = call.args else { unreachable!() };
        if e.buffer.dirty
            || !e.mode().is_editing()
            || e.current_revision() != call.revision
            || binding.workspace != call.target
            || binding.path != path
            || binding.base != known
            || binding.base == doc.base
        {
            return Ok(false);
        }
        e.install_remote(Binding { base: doc.base, ..binding.clone() }, doc.history, &doc.text)?;
        Ok(true)
    }

    pub(super) fn watch_changes(&mut self, network: &Network) {
        if self.network.peers.is_empty() {
            self.network.changes = None;
            return;
        }
        let mut hash = DefaultHasher::new();
        let mut roots = Vec::new();
        for workspace in self.choices() {
            if let WorkspaceId::Project(root) = workspace {
                roots.push(root);
            }
        }
        roots.sort();
        let active = (self.workspace_id(), false, &self.tabs);
        for (id, closed, tabs) in
            once(active).chain(self.parked.iter().map(|w| (&w.id, w.closed, &w.tabs)))
        {
            if !matches!(id, WorkspaceId::Project(_) | WorkspaceId::Scratch) {
                continue;
            }
            if closed {
                id.hash(&mut hash);
            }
            for e in tabs
                .iter()
                .filter(|e| e.ghosttext_source.is_none() && !e.ghosttext_connected)
            {
                e.buffer.text_version().hash(&mut hash);
                e.buffer.dirty.hash(&mut hash);
            }
        }
        #[cfg(feature = "ime")]
        let dictionary = {
            generation().hash(&mut hash);
            dictionary_path()
        };
        #[cfg(not(feature = "ime"))]
        let dictionary = None;
        let signature = hash.finish();
        let state = &mut self.network.changes;
        if state
            .as_ref()
            .is_none_or(|c| c.roots != roots || c.dictionary != dictionary)
        {
            let next = Changes::new(roots, dictionary, signature, network.waker());
            if state.is_some() {
                let _ = next.signal.try_send(());
            }
            *state = Some(next);
        }
        let changes = state.as_mut().unwrap();
        if changes.signature != signature {
            changes.signature = signature;
            let _ = changes.signal.try_send(());
        }
        if changes.ready.try_recv().is_ok() {
            for (peer, _) in &self.network.peers {
                if !self
                    .network
                    .queue
                    .iter()
                    .any(|c| c.peer == *peer && c.tool == Op::Notify)
                {
                    self.network.queue.push_back(Call::background_for(
                        peer,
                        Op::Notify,
                        Args::Empty {},
                    ));
                }
            }
        }
    }
}
