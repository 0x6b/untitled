//! Status is a local view of completed pulls. A published revision or an
//! outgoing notification is not evidence the other editor has received it.
use std::{iter::once, mem::take};

use jiff::ZonedDateTime;

use super::*;

#[derive(Default)]
pub(super) struct Check {
    success: Option<ZonedDateTime>,
    failure: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct Activity {
    scratch: HashMap<String, Check>,
    ime: HashMap<String, Check>,
    ed: HashMap<String, Check>,
    projects: HashMap<String, Check>,
}

impl Activity {
    pub(super) fn retain(&mut self, peers: &[(String, String)]) {
        for checks in [&mut self.scratch, &mut self.ime, &mut self.ed, &mut self.projects] {
            checks.retain(|id, _| peers.iter().any(|(peer, _)| peer == id));
        }
    }

    pub(super) fn record(&mut self, peer: String, tool: Op, result: &Result<bool>) {
        let checks = match tool {
            Op::Scratch => &mut self.scratch,
            Op::Projects => &mut self.projects,
            Op::EdSettings => &mut self.ed,
            _ => &mut self.ime,
        };
        let check = checks.entry(peer).or_default();
        check.failure = match result {
            Ok(_) => {
                check.success = Some(ZonedDateTime::now());
                None
            }
            Err(e) => Some(match e.kind() {
                ErrorKind::TimedOut => "Timed out",
                ErrorKind::WouldBlock => "Retry pending",
                ErrorKind::PermissionDenied => "Access denied",
                ErrorKind::InvalidData => "Invalid data",
                _ if e.to_string().contains("IME sync disabled") => "Off on peer",
                _ => "Check failed",
            }),
        };
    }
}

impl Operations {
    // Receipts and review decisions are bound to the old identity. Keep only
    // a local reminder, never a request that a different identity could send.
    pub(super) fn detach(&mut self) {
        let mut notices = take(&mut self.logout_notices);
        for intent in &self.pending {
            let (kind, name) = intent.summary();
            notices
                .push_front(format!("{kind} · {}/{name} · check on owner", intent.target.label()));
        }
        if !self.feedback.is_empty() {
            notices.push_front(format!("{} review decisions unconfirmed", self.feedback.len()));
        }
        notices.truncate(64);
        *self = Self { logout_notices: notices, ..Self::default() };
    }
}

impl Intent {
    fn summary(&self) -> (&'static str, &str) {
        match &self.args.write {
            WriteKind::AnswerCommit => ("Commit", &self.args.path),
            WriteKind::Move { destination, .. } => ("Move", destination),
            WriteKind::Create => ("Create", &self.args.path),
            WriteKind::Save { .. } => ("Save", &self.args.path),
        }
    }
}

// Only bounded status data crosses into an Ed turn. In particular, the raw
// network status may contain an authorization URL and reminders contain paths.
#[derive(Clone, Serialize, schemars::JsonSchema)]
pub struct NetworkReport {
    connection: &'static str,
    peers: usize,
    projects: usize,
    scratch: String,
    ime: String,
    pending_writes: usize,
    pending_reviews: usize,
    logout_reminders: usize,
}

#[derive(Clone)]
pub enum NetworkAction {
    OpenDraft { receipt: String, document: String },
    Dismiss { index: usize, notice: String },
}

impl NetworkAction {
    pub fn label(&self) -> &'static str {
        match self {
            Self::OpenDraft { .. } => "Open draft",
            Self::Dismiss { .. } => "Dismiss",
        }
    }
}

impl Session {
    pub(in crate::editor) fn publish_status(&mut self, network: &Network) {
        if let Some(status) = &mut self.live_status {
            status.update(
                network,
                self.network.projects.len(),
                self.operations.pending.len(),
                self.operations.feedback.len(),
            );
        }
    }

    fn draft_location(&self, document: &str) -> Option<(WorkspaceId, usize)> {
        once((self.workspace_id(), &self.tabs))
            .chain(self.parked.iter().map(|w| (&w.id, &w.tabs)))
            .find_map(|(id, tabs)| {
                let index = tabs
                    .iter()
                    .position(|e| e.persistent_document_id() == Some(document))?;
                Some((id.clone(), index))
            })
    }

    /// Returns true only when focus should follow an existing draft.
    pub fn network_action(&mut self, action: &NetworkAction) -> bool {
        match action {
            NetworkAction::Dismiss { index, notice } => {
                let notices = &mut self.operations.logout_notices;
                if notices.get(*index) == Some(notice) {
                    notices.remove(*index);
                }
            }
            NetworkAction::OpenDraft { receipt, document } => {
                if self.operations.pending.iter().any(|intent| {
                    intent.args.receipt == *receipt && intent.source.as_ref() == Some(document)
                }) && let Some((workspace, index)) = self.draft_location(document)
                {
                    self.switch_to_workspace(workspace);
                    self.panes.select(index);
                    return true;
                }
            }
        }
        false
    }

    pub fn network_enabled(&self) -> bool {
        self.network.enabled == Some(true)
    }

    pub fn network_details(&self, network: &Network) -> Vec<(String, String)> {
        self.network_rows(network)
            .into_iter()
            .map(|(label, detail, _)| (label, detail))
            .collect()
    }

    pub fn network_report(&self, network: &Network) -> NetworkReport {
        use untitled_network::Connection;
        let (connection, peers) = network.connection_summary();
        let (scratch, ime, _) = self.sync_details(false);
        NetworkReport {
            connection: match connection {
                Connection::Off => "off",
                Connection::Connecting => "connecting",
                Connection::LookingForPeers => "looking_for_peers",
                Connection::Connected => "connected",
            },
            peers,
            projects: self.network.projects.len(),
            scratch,
            ime,
            pending_writes: self.operations.pending.len(),
            pending_reviews: self.operations.feedback.len(),
            logout_reminders: self.operations.logout_notices.len(),
        }
    }

    pub fn network_rows(&self, network: &Network) -> Vec<(String, String, Option<NetworkAction>)> {
        let state = &self.network;
        let status = network.status();
        let local = if status.starts_with("Network off") {
            "Off"
        } else {
            status
                .split_once(" · ")
                .filter(|_| !status.contains("handshake failed"))
                .filter(|_| !state.peers.is_empty())
                .map_or(status.as_str(), |(local, _)| local)
        };
        let (scratch, ime, ed) = self.sync_details(true);
        let mut rows = vec![
            ("Network".into(), local.to_owned(), None),
            ("Scratch".into(), scratch, None),
            ("IME".into(), ime, None),
            ("Ed".into(), ed, None),
        ];
        self.append_operations(&mut rows);
        rows
    }

    fn sync_details(&self, include_names: bool) -> (String, String, String) {
        let state = &self.network;
        let activity = &state.activity;
        let sync = |tool: Op, checks: &HashMap<String, Check>| {
            if state.peers.is_empty() {
                return if self.network_enabled() { "Waiting for peers" } else { "Off" }.to_owned();
            }
            let mut details = vec![];
            for (peer, label) in &state.peers {
                let check = checks.get(peer);
                let pending = state.pending.values().chain(&state.queue).any(|c| {
                    &c.peer == peer && c.tool.refresh_tool() == tool
                });
                let mut detail = if pending {
                    "Checking…"
                } else {
                    check.and_then(|c| c.failure).unwrap_or("")
                }
                .to_owned();
                if let Some(time) = check.and_then(|c| c.success.as_ref()) {
                    if !detail.is_empty() {
                        detail.push_str(" · ");
                    }
                    write!(detail, "Last checked {}", time.strftime("%H:%M:%S")).unwrap();
                }
                if detail.is_empty() {
                    detail = "Waiting".into();
                }
                if state.peers.len() > 1 {
                    detail = if include_names {
                        format!("{label} · {detail}")
                    } else {
                        format!("Peer {} · {detail}", details.len() + 1)
                    };
                }
                details.push(detail);
            }
            details.join("\n")
        };
        let ed = if state.ed_conflicts > 0 {
            format!("{} conflicts · /ed conflicts", state.ed_conflicts)
        } else {
            sync(Op::EdSettings, &activity.ed)
        };
        (sync(Op::Scratch, &activity.scratch), sync(Op::Ime, &activity.ime), ed)
    }

    fn append_operations(&self, rows: &mut Vec<(String, String, Option<NetworkAction>)>) {
        let state = &self.network;
        let writes = self.operations.pending.len();
        let feedback = self.operations.feedback.len();
        rows.push((
            "Pending".into(),
            if writes + feedback == 0 {
                "None".into()
            } else {
                let write = if writes == 1 { "write" } else { "writes" };
                let review = if feedback == 1 { "decision" } else { "decisions" };
                format!("{writes} {write}, {feedback} review {review}")
            },
            None,
        ));
        for intent in &self.operations.pending {
            let (kind, name) = intent.summary();
            let reason = if state.projects.iter().any(|p| p.id == intent.target) {
                "Awaiting confirmation"
            } else {
                "Project offline"
            };
            let action = intent.source.as_ref().and_then(|document| {
                if !matches!(intent.args.write, WriteKind::Save { .. } | WriteKind::Move { .. }) {
                    return None;
                }
                self.draft_location(document)?;
                Some(NetworkAction::OpenDraft {
                    receipt: intent.args.receipt.clone(),
                    document: document.clone(),
                })
            });
            rows.push((
                kind.into(),
                format!("{}/{name} · {reason}", intent.target.label()),
                action,
            ));
        }
        for (index, notice) in self.operations.logout_notices.iter().enumerate() {
            let action = NetworkAction::Dismiss { index, notice: notice.clone() };
            rows.push(("At logout".into(), notice.clone(), Some(action)));
        }
        for (peer, label) in &state.peers {
            rows.push(("Device".into(), label.clone(), None));
            match state.activity.projects.get(peer) {
                None => rows.push(("Projects".into(), "Checking…".into(), None)),
                Some(Check { failure: Some(reason), .. }) => {
                    rows.push(("Projects".into(), (*reason).into(), None));
                }
                Some(_) => {
                    let before = rows.len();
                    for p in &state.projects {
                        if let Remote { peer: key, name, .. } = &p.id
                            && key == peer
                        {
                            rows.push((
                                if p.recent { "Recent" } else { "Open" }.into(),
                                name.clone(),
                                None,
                            ));
                        }
                    }
                    if rows.len() == before {
                        rows.push(("Projects".into(), "None".into(), None));
                    }
                }
            }
        }
    }
}
