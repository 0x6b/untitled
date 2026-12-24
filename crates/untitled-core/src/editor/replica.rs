//! Revision transfer uses UUIDs, never another database's row numbers or tab state.
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    io::{Error, ErrorKind, Result},
};

use blake3::Hasher;
use serde_json::to_writer;
#[cfg(test)]
use serde_json::{Value, from_value, to_value};
use untitled_store::{Document, checkpoint, invalid_graph, revisions};
use untitled_sync::{
    Drafts, History, Joined, ScratchReply,
    ScratchReply::{Changed, Delta},
    Snapshot, path_to,
};
use untitled_workspace::Scratch as ScratchRequest;
use uuid::{Uuid, Variant};

use super::{
    Buffer, Editor,
    HistoryDirection::{Redo, Undo},
    InputState, InsertState, Journal, Revision,
    owner::save::snapshot as freeze,
    revision_sqlite::{ClosedTab, decode_editor, recover_document, save_session},
    session::{LastTab, Session, WorkspaceId::Scratch},
};

fn covered(retired: &BTreeMap<String, Vec<Uuid>>, id: &str, history: &History) -> bool {
    retired
        .get(id)
        .is_some_and(|seen| history.ids().all(|id| seen.binary_search(&id).is_ok()))
}

fn remember(seen: &mut Vec<Uuid>, ids: impl Iterator<Item = Uuid>) {
    seen.extend(ids);
    seen.sort_unstable();
    seen.dedup();
}

struct Merge {
    last: i64,
    archived: Vec<Revision>,
    redo: VecDeque<Revision>,
    steps: usize,
    undo_limit: usize,
}

// A closed draft may be reopened, edited and closed again while SQLite is read.
// The scratch number catches that cycle even if the closed list looks identical.
#[derive(PartialEq)]
pub(super) struct ScratchGuard {
    live: Vec<(usize, String, i64, i64)>,
    closed: Vec<String>,
    number: usize,
    retired: BTreeMap<String, Vec<Uuid>>,
    generation: u64,
}

type Frozen = Box<dyn FnOnce() -> Buffer + Send>;

pub(super) struct ScratchPlan {
    additions: Vec<Frozen>,
    closed: Vec<(Vec<u8>, Frozen)>,
    updates: Vec<(String, Merge)>,
    removals: Vec<usize>,
    known: BTreeMap<String, Vec<Uuid>>,
}

fn journal(e: &Editor) -> Result<&Journal> {
    e.buffer
        .journal
        .as_ref()
        .ok_or_else(|| Error::other("Missing SQLite history"))
}

fn scratch(e: &Editor) -> bool {
    e.path.as_os_str().is_empty()
        && e.remote.is_none()
        && !e.ghosttext_connected
        && e.ghosttext_source.is_none()
        && e.buffer.baseline.is_none()
}

impl Editor {
    fn prepare_history(&self) -> Result<impl FnOnce() -> Result<History> + Send + 'static + use<>> {
        let j = journal(self)?;
        let current = j.current;
        let tip = self.buffer.redo.front().map_or(current, |r| r.ids.0);
        let undo_len = self.buffer.undo.len();
        j.published.set(current);
        let graph = j.prepare_graph(&self.buffer);
        Ok(move || History::from_graph(graph()?, current, tip, undo_len))
    }

    fn history_snapshot(&self) -> Result<History> {
        self.prepare_history()?()
    }

    /// Transfer only history. The receiving editor retains its own document ID,
    /// file binding, disk baseline, and local settings.
    #[cfg(test)]
    pub fn revision_snapshot(&self) -> Result<Value> {
        Ok(to_value(self.prepare_revision_snapshot(Vec::new())?()?)?)
    }

    pub(super) fn prepare_revision_snapshot(
        &self,
        known: Vec<Uuid>,
    ) -> Result<impl FnOnce() -> Result<History> + Send + 'static + use<>> {
        let history = self.prepare_history()?;
        Ok(move || {
            let mut history = history()?;
            history.omit(known);
            Ok(history)
        })
    }

    fn join_history(&self, history: History, submitted: Option<&str>) -> Result<Joined> {
        let j = journal(self)?;
        history.join(j.prepare_graph(&self.buffer)()?, j.current, &self.buffer.text, submitted)
    }

    fn plan_merge(&self, history: History) -> Result<Option<Merge>> {
        let Joined {
            mut graph,
            previous_last: last,
            last: next,
            head,
            mut ancestors,
            mut redo,
            undo_len,
        } = self.join_history(history, None)?;
        if last == next {
            return Ok(None);
        }
        let j = journal(self)?;
        // Never move a locally undone head or replace a divergent edit. The
        // new nodes still become available in the ordinary history browser.
        let steps = if last == 0
            || (head > last
                && self.buffer.redo.is_empty()
                && ancestors.iter().any(|r| r.ids.1 == j.current))
        {
            let steps = ancestors.iter().take_while(|r| r.ids.0 != j.current).count();
            ancestors.truncate(steps);
            redo.extend(ancestors);
            steps
        } else {
            redo.clear();
            0
        };
        for r in &redo {
            graph.remove(&r.ids.0);
        }
        let archived = graph.into_values().filter(|r| r.ids.0 > last).collect();
        let undo_limit = if last == 0 { undo_len } else { usize::MAX };
        Ok(Some(Merge { last: next, archived, redo, steps, undo_limit }))
    }

    fn apply_merge(&mut self, merge: Merge) {
        let b = &mut self.buffer;
        b.journal
            .as_mut()
            .unwrap()
            .import(merge.last, merge.archived, &merge.redo);
        if let InputState::Insert(state @ InsertState::Grouped) = &mut self.input {
            *state = InsertState::Fresh;
        }
        if !merge.redo.is_empty() {
            b.history_bytes += merge.redo.iter().map(Revision::bytes).sum::<usize>();
            b.redo = merge.redo;
            for _ in 0..merge.steps {
                b.history(Redo);
            }
            while b.undo.len() > merge.undo_limit {
                let r = b.undo.pop_front().unwrap();
                b.history_bytes -= r.bytes();
                b.journal.as_mut().unwrap().retain(r);
            }
            b.trim_history();
        }
    }

    /// True means new revisions were retained, not necessarily a head change.
    #[cfg(test)]
    pub fn merge_revisions(&mut self, snapshot: Value) -> Result<bool> {
        let Some(merge) = self.plan_merge(from_value(snapshot)?)? else { return Ok(false) };
        self.apply_merge(merge);
        Ok(true)
    }

    /// Retain project branches for history browsing without selecting a new head.
    #[cfg(test)]
    pub fn retain_project_history(&mut self, snapshot: Value) -> Result<bool> {
        self.retain_peer_history(from_value(snapshot)?)
            .map(|(changed, _)| changed)
    }

    pub(super) fn retain_peer_history(&mut self, history: History) -> Result<(bool, Vec<Uuid>)> {
        let heads = history.heads();
        let Joined { graph, previous_last, last, .. } = self.join_history(history, None)?;
        if previous_last == last {
            return Ok((false, heads));
        }
        let archived = graph.into_values().filter(|r| r.ids.0 > previous_last).collect();
        let j = self.buffer.journal.as_mut().unwrap();
        j.published.set(j.current);
        j.import(last, archived, &VecDeque::new());
        Ok((true, heads))
    }

    /// The caller has checked the project binding and save precondition. Unlike
    /// Scratch, an explicit project version may select an already known branch.
    #[cfg(test)]
    pub fn adopt_project_history(&mut self, snapshot: Value, text: &str) -> Result<()> {
        self.adopt_peer_history(from_value(snapshot)?, text).map(|_| ())
    }

    pub(super) fn adopt_peer_history(&mut self, history: History, text: &str) -> Result<Vec<Uuid>> {
        let heads = history.heads();
        let Joined { mut graph, last, mut ancestors, redo, undo_len, .. } =
            self.join_history(history, Some(text))?;
        let mut local = path_to(&graph, journal(self)?.current, 0)?;
        let undo = ancestors
            .iter()
            .take(undo_len)
            .rev()
            .cloned()
            .collect::<VecDeque<_>>();
        // Walk only the changed part of the path, using the normal edit machinery
        // to update tracked ranges, indexes and selections. All checks precede it.
        while local
            .back()
            .zip(ancestors.back())
            .is_some_and(|(a, b)| a.ids == b.ids)
        {
            local.pop_back();
            ancestors.pop_back();
        }
        for r in undo.iter().chain(&redo) {
            graph.remove(&r.ids.0);
        }
        let b = &mut self.buffer;
        b.journal.as_mut().unwrap().replace_branch(last, graph);
        if let InputState::Insert(state @ InsertState::Grouped) = &mut self.input {
            *state = InsertState::Fresh;
        }
        local.make_contiguous().reverse();
        b.undo = local;
        b.redo.clear();
        while b.history(Undo) {}
        b.redo = ancestors;
        while b.history(Redo) {}
        b.undo = undo;
        b.redo = redo;
        b.history_bytes = b.undo.iter().chain(&b.redo).map(Revision::bytes).sum();
        b.trim_history();
        Ok(heads)
    }
}

impl Session {
    fn independent_tabs(&self) -> &[Editor] {
        if self.workspace_id() == &Scratch {
            &self.tabs
        } else {
            self.parked.iter().find(|w| w.id == Scratch).map_or(&[], |w| &w.tabs)
        }
    }

    fn closed_scratch(&self, id: &str) -> Result<Option<Editor>> {
        if self.closed_projects.contains_key(id) || !self.closed_ids.iter().any(|s| s == id) {
            return Ok(None);
        }
        let db = self.sqlite_history.as_deref().ok_or_else(invalid_graph)?;
        let doc = checkpoint(db, id)?;
        if doc.closed && scratch(&decode_editor(&doc.state)?) {
            return recover_document(db, id).map(Some);
        }
        Ok(None)
    }

    /// Independent Scratch only; never a project draft or browser buffer.
    #[cfg(test)]
    pub fn scratch_snapshot(&self) -> Result<Value> {
        self.prepare_scratch_snapshot()?()
    }

    /// Seal live edit groups now. The worker owns all inputs and performs the
    /// SQLite reads and serialization without borrowing the UI session.
    #[cfg(test)]
    pub fn prepare_scratch_snapshot(
        &self,
    ) -> Result<impl FnOnce() -> Result<Value> + Send + 'static + use<>> {
        let drafts = self.prepare_drafts()?;
        Ok(move || Ok(to_value(drafts()?)?))
    }

    pub(super) fn scratch_request(
        &self,
    ) -> Result<impl FnOnce() -> Result<ScratchRequest> + Send + 'static + use<>> {
        let drafts = self.prepare_drafts()?;
        Ok(move || {
            // Hints, not authority: a recent UUID also covers its ancestry.
            // Omitted hints only cost additional pages, never missing branches.
            let mut inventory = BTreeMap::new();
            let mut remaining = 2048;
            for (id, history) in drafts()?.drafts {
                let ids: Vec<_> = history.node_ids().rev().take(remaining).collect();
                remaining -= ids.len();
                inventory.insert(id, ids);
                if remaining == 0 {
                    break;
                }
            }
            Ok(ScratchRequest { known: None, inventory: Some(inventory) })
        })
    }

    pub(super) fn scratch_response(
        &self,
        peer: String,
        args: ScratchRequest,
    ) -> Result<impl FnOnce() -> Result<Option<Snapshot<ScratchReply>>> + Send + 'static + use<>>
    {
        let pages = self.network.pages.clone();
        let drafts = self.prepare_drafts()?;
        Ok(move || {
            let mut snapshot = drafts()?;
            let mut hash = Hasher::new();
            to_writer(&mut hash, &snapshot)?;
            let digest = hash.finalize().to_string();
            let ScratchRequest { known, inventory } = args;
            if known.as_ref() == Some(&digest) {
                return Ok(None);
            }
            if inventory.is_none() && !snapshot.drafts.is_empty() {
                return Ok(Some(Snapshot::Inline(Changed { changed: true })));
            }
            if let Some(mut inventory) = inventory {
                for (id, history) in &mut snapshot.drafts {
                    if let Some(ids) = inventory.remove(id) {
                        history.omit(ids);
                    }
                }
                snapshot.drafts.retain(|_, h| h.node_ids().len() != 0);
            }
            pages.snapshot(&peer, Delta { digest, drafts: snapshot }).map(Some)
        })
    }

    fn prepare_drafts(&self) -> Result<impl FnOnce() -> Result<Drafts> + Send + 'static + use<>> {
        let mut snapshot = Drafts {
            retired: self.retired.clone(),
            ..Default::default()
        };
        let db = self.sqlite_history.clone();
        let mut live = Vec::new();
        for e in self.independent_tabs().iter().filter(|e| scratch(e)) {
            let id = e.persistent_document_id().ok_or_else(invalid_graph)?;
            live.push((id.to_owned(), e.prepare_history()?));
        }
        let closed = self
            .closed_ids
            .iter()
            .filter(|id| !self.closed_projects.contains_key(*id))
            .cloned()
            .collect::<Vec<_>>();
        Ok(move || {
            let mut add = |id: &str, history: History| -> Result<()> {
                if history.node_ids().len() != 0 && !covered(&snapshot.retired, id, &history) {
                    snapshot.drafts.insert(id.parse().map_err(Error::other)?, history);
                }
                Ok(())
            };
            for (id, history) in live {
                add(&id, history()?)?;
            }
            for id in closed {
                let db = db.as_deref().ok_or_else(invalid_graph)?;
                let doc = checkpoint(db, &id)?;
                if doc.closed && scratch(&decode_editor(&doc.state)?) {
                    let mut graph = revisions(db, &id)?;
                    graph.retain(|&number, _| number <= doc.last);
                    add(
                        &id,
                        History::from_graph(
                            graph,
                            doc.current,
                            doc.active_tip,
                            doc.undo_len as usize,
                        )?,
                    )?;
                }
            }
            Ok(snapshot)
        })
    }

    /// Archive a confirmed export, preserving local history and reopen support.
    pub fn retire_scratch(&mut self, id: &str) -> Result<()> {
        let index = self
            .independent_tabs()
            .iter()
            .position(|e| scratch(e) && e.persistent_document_id() == Some(id));
        let history = if let Some(i) = index {
            self.independent_tabs()[i].history_snapshot()?
        } else if let Some(e) = self.closed_scratch(id)? {
            e.history_snapshot()?
        } else {
            return Ok(());
        };
        let db = self.sqlite_history.clone().ok_or_else(invalid_graph)?;
        let mut seen = self.retired.get(id).cloned().unwrap_or_default();
        remember(&mut seen, history.node_ids());
        let old = self.retired.insert(id.to_owned(), seen);
        let result =
            if let Some(index) = index { self.archive_scratch(index) } else { self.persist(&db) };
        if result.is_err() {
            self.retired.remove(id);
            if let Some(old) = old {
                self.retired.insert(id.to_owned(), old);
            }
        }
        result
    }

    fn archive_scratch(&mut self, index: usize) -> Result<()> {
        let db = self.sqlite_history.clone().ok_or_else(invalid_graph)?;
        let previous = self.workspace.clone();
        let prompt = self.project_prompt.take();
        if self.workspace_id() != &Scratch {
            self.switch_to_workspace(Scratch);
        }
        let last = if previous.as_ref().is_none_or(|id| id == &Scratch) {
            LastTab::NewScratch
        } else {
            LastTab::Exit
        };
        let result = self.close_tab_at(index, &db, last);
        if let Some(id) = previous {
            self.switch_to_workspace(id);
        }
        self.project_prompt = prompt;
        result
    }

    /// Validate all incoming graphs before mutating any tab. New drafts are
    /// local SQLite documents, usable without the sending peer.
    #[cfg(test)]
    pub fn merge_scratch(&mut self, snapshot: Value) -> Result<bool> {
        let (guard, work) = self.prepare_scratch_merge(from_value(snapshot)?)?;
        self.apply_scratch(&guard, work()?)
    }

    fn scratch_guard(&self) -> Result<ScratchGuard> {
        let mut live = Vec::new();
        for (index, e) in self.independent_tabs().iter().enumerate().filter(|(_, e)| scratch(e)) {
            let j = journal(e)?;
            live.push((index, e.persistent_document_id().unwrap().to_owned(), j.current, j.last));
        }
        Ok(ScratchGuard {
            live,
            closed: self.closed_ids.clone(),
            number: self.last_scratch_number,
            retired: self.retired.clone(),
            generation: self.network.scratch_generation,
        })
    }

    pub(super) fn prepare_scratch_merge(
        &self,
        snapshot: Drafts,
    ) -> Result<(ScratchGuard, impl FnOnce() -> Result<ScratchPlan> + Send + 'static + use<>)> {
        let db = self.sqlite_history.clone().ok_or_else(invalid_graph)?;
        let guard = self.scratch_guard()?;
        let mut live = BTreeMap::new();
        for (index, e) in self.independent_tabs().iter().enumerate().filter(|(_, e)| scratch(e)) {
            let id = e.persistent_document_id().ok_or_else(invalid_graph)?;
            if Uuid::parse_str(id).is_ok_and(|uuid| snapshot.drafts.contains_key(&uuid))
                || snapshot.retired.contains_key(id)
                || self.retired.contains_key(id)
            {
                // Seal the group so further typing cannot reuse this revision.
                let j = journal(e)?;
                j.published.set(j.current);
                live.insert(id.to_owned(), (index, freeze(&e.buffer)));
            }
        }
        let occupied: HashSet<_> = self
            .all_tabs()
            .filter_map(|e| e.persistent_document_id().map(str::to_owned))
            .collect();
        let archived: HashSet<_> = self
            .closed_ids
            .iter()
            .filter(|id| !self.closed_projects.contains_key(*id))
            .cloned()
            .collect();
        let mut known = self.retired.clone();
        Ok((guard, move || {
            let Drafts { drafts, retired } = snapshot;
            let live: BTreeMap<_, _> = live
                .into_iter()
                .map(|(id, (i, buffer))| {
                    (id, (i, Editor { buffer: buffer(), ..Default::default() }))
                })
                .collect();
            for (id, seen) in retired {
                let doc = Uuid::parse_str(&id).map_err(Error::other)?;
                if doc.is_nil()
                    || id != doc.to_string()
                    || seen.iter().any(|uuid| {
                        uuid.get_version_num() != 7 || uuid.get_variant() != Variant::RFC4122
                    })
                {
                    return Err(invalid_graph());
                }
                remember(known.entry(id).or_default(), seen.into_iter());
            }
            let mut additions: Vec<Frozen> = Vec::new();
            let mut closed: Vec<(Vec<u8>, Frozen)> = Vec::new();
            let mut updates = Vec::new();
            let mut removals = Vec::new();
            for (uuid, history) in drafts {
                if uuid.is_nil() {
                    return Err(invalid_graph());
                }
                let id = uuid.to_string();
                if covered(&known, &id, &history) {
                    continue;
                }
                if let Some((_, e)) = live.get(&id) {
                    if let Some(merge) = e.plan_merge(history)? {
                        updates.push((id, merge));
                    }
                } else if archived.contains(&id) {
                    let doc = checkpoint(&db, &id)?;
                    if !doc.closed || !scratch(&decode_editor(&doc.state)?) {
                        continue;
                    }
                    let mut e = recover_document(&db, &id)?;
                    if let Some(merge) = e.plan_merge(history)? {
                        e.apply_merge(merge);
                        closed.push((doc.state, Box::new(freeze(&e.buffer))));
                    }
                } else if !occupied.contains(&id) && !Document::exists(&db, &id)? {
                    let mut e = Editor::default();
                    e.buffer.journal = Some(Journal::scratch(&db, uuid));
                    if let Some(merge) = e.plan_merge(history)? {
                        e.apply_merge(merge);
                        additions.push(Box::new(freeze(&e.buffer)));
                    }
                }
            }
            for (id, (index, e)) in &live {
                if known.contains_key(id)
                    && !updates.iter().any(|(updated, _)| updated == id)
                    && covered(&known, id, &e.history_snapshot()?)
                {
                    removals.push(*index);
                }
            }
            removals.sort_unstable();
            Ok(ScratchPlan { additions, closed, updates, removals, known })
        }))
    }

    pub(super) fn apply_scratch(
        &mut self,
        guard: &ScratchGuard,
        plan: ScratchPlan,
    ) -> Result<bool> {
        if self.scratch_guard()? != *guard {
            return Err(Error::new(ErrorKind::WouldBlock, "Scratch changed during sync"));
        }
        let db = self.sqlite_history.clone().ok_or_else(invalid_graph)?;
        let ScratchPlan { additions, closed, updates, removals, known } = plan;
        if additions.is_empty()
            && updates.is_empty()
            && removals.is_empty()
            && closed.is_empty()
            && self.retired == known
        {
            return Ok(false);
        }
        self.network.scratch_generation += 1;
        self.retired = known;
        for (state, buffer) in closed {
            let mut e = decode_editor(&state)?;
            e.buffer = buffer();
            save_session(self, &db, Some(ClosedTab::Archive(&e)))?;
        }
        for (id, merge) in updates {
            self.all_tabs_mut()
                .find(|e| e.persistent_document_id() == Some(&id))
                .unwrap()
                .apply_merge(merge);
        }
        if !additions.is_empty() {
            let previous = self.workspace.clone();
            let prompt = self.project_prompt.take();
            if self.workspace_id() != &Scratch {
                self.switch_to_workspace(Scratch);
            }
            for buffer in additions {
                let mut e = Editor { buffer: buffer(), ..Default::default() };
                self.last_scratch_number += 1;
                e.scratch_number = self.last_scratch_number;
                self.tabs.push(e);
            }
            if let Some(id) = previous {
                self.switch_to_workspace(id);
            }
            self.project_prompt = prompt;
        }
        for index in removals.into_iter().rev() {
            self.archive_scratch(index)?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::fs::write;

    use super::*;
    use crate::{
        editor::{archive, session::WorkspaceId},
        test_support::tempdir,
    };

    #[test]
    fn typing_while_a_scratch_merge_is_running_preserves_both_branches() -> Result<()> {
        let dir = tempdir()?;
        let mut a = Session::restore(&dir.path().join("a.sqlite"))?;
        let mut b = Session::restore(&dir.path().join("b.sqlite"))?;
        a.add(None)?;
        a.active().replace(0, 0, "base");
        b.merge_scratch(a.scratch_snapshot()?)?;
        a.active().replace(0, 4, "remote");
        let (guard, job) = b.prepare_scratch_merge(a.prepare_drafts()?()?)?;
        let worker = std::thread::spawn(job);
        b.active().replace(0, 4, "local");
        assert_eq!(
            b.apply_scratch(&guard, worker.join().unwrap()?).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(b.merge_scratch(a.scratch_snapshot()?)?);
        assert_eq!(b.active().buffer.text(), "local");
        assert_eq!(b.active().history_snapshot()?.node_ids().len(), 3);
        Ok(())
    }

    #[test]
    fn scratch_delta_keeps_both_branches_and_skips_known_bodies() -> Result<()> {
        let dir = tempdir()?;
        let mut a = Session::restore(&dir.path().join("a.sqlite"))?;
        let mut b = Session::restore(&dir.path().join("b.sqlite"))?;
        a.add(None)?;
        a.active().replace(0, 0, "base");
        let id = a.active().persistent_document_id().unwrap().to_owned();
        let first = to_value(a.scratch_response("B".into(), b.scratch_request()?()?)?()?)?;
        assert!(b.merge_scratch(first["drafts"].clone())?);
        a.active().replace(0, 4, "left");
        b.active().replace(0, 4, "right");
        let poll = serde_json::json!({"known":first["digest"]});
        assert_eq!(
            to_value(a.scratch_response("B".into(), from_value(poll)?)?()?)?,
            serde_json::json!({"changed":true})
        );
        let delta = to_value(a.scratch_response("B".into(), b.scratch_request()?()?)?()?)?;
        let history = &delta["drafts"]["drafts"][&id];
        assert_eq!(history["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(history["shared"].as_array().unwrap().len(), 1);
        assert!(b.merge_scratch(delta["drafts"].clone())?);
        assert_eq!(b.active().buffer.text(), "right");
        assert_eq!(b.active().history_snapshot()?.node_ids().len(), 3);
        let poll = serde_json::json!({"known":delta["digest"]});
        assert!(a.scratch_response("B".into(), from_value(poll)?)?()?.is_none());
        assert_eq!(
            to_value(a.scratch_response("B".into(), b.scratch_request()?()?)?()?)?["drafts"]["drafts"],
            serde_json::json!({})
        );
        Ok(())
    }

    #[test]
    fn adopt_undo_only_save_selects_exact_head_and_redo_tip() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("owner.txt");
        let db = dir.path().join("owner.sqlite");
        write(&path, "one\n")?;
        let mut owner = Session::restore(&db)?;
        owner.add(Some(path.clone()))?;
        assert!(owner.active().apply_review_edits(&[(0..3, "one", "two")]));
        owner.active().save_file("")?;
        assert_eq!(owner.active().buffer.text(), "two\n");
        let mut peer = Session::restore(&dir.path().join("peer.sqlite"))?;
        peer.add(None)?;
        peer.active()
            .adopt_project_history(owner.active().revision_snapshot()?, "two\n")?;
        assert!(peer.active().buffer.history(Undo));
        let snapshot = peer.active().revision_snapshot()?;
        let heads = owner.active().history_snapshot()?.heads();
        let delta = to_value(peer.active().prepare_revision_snapshot(heads)?()?)?;
        assert_eq!(delta["nodes"], serde_json::json!([]));
        let mut bad = delta.clone();
        bad["shared"][0] = to_value(Uuid::now_v7())?;
        assert!(owner.active().adopt_project_history(bad, "one\n").is_err());
        assert_eq!(owner.active().buffer.text(), "two\n");
        owner.active().adopt_project_history(delta, "one\n")?;
        assert_eq!(owner.active().revision_snapshot()?, snapshot);
        assert_eq!(owner.active().current_revision(), Some(1));
        owner.active().save_file("")?;
        owner.persist(&db)?;
        assert_eq!(std::fs::read_to_string(path)?, "one\n");
        let mut owner = Session::restore(&db)?;
        assert_eq!(owner.active().revision_snapshot()?, snapshot);
        assert!(owner.active().buffer.history(Redo));
        assert_eq!(owner.active().buffer.text(), "two\n");
        Ok(())
    }

    #[test]
    fn retain_then_adopt_divergent_history_keeps_local_numbers_and_unsaved_branches() -> Result<()>
    {
        let dir = tempdir()?;
        let db = dir.path().join("local.sqlite");
        let mut local = Session::restore(&db)?;
        local.add(None)?;
        local.active().replace(0, 0, "base");
        let mut peer = Session::restore(&dir.path().join("peer.sqlite"))?;
        peer.add(None)?;
        peer.active()
            .adopt_project_history(local.active().revision_snapshot()?, "base")?;
        local.active().replace(0, 4, "local");
        local.active().replace(0, 5, "redo");
        assert!(local.active().buffer.history(Undo));
        let before = local.active().revision_snapshot()?;
        peer.active().replace(0, 4, "remote");
        peer.active().replace(0, 6, "tip");
        assert!(peer.active().buffer.history(Undo));
        let incoming = peer.active().revision_snapshot()?;
        assert!(local.active().retain_project_history(incoming.clone())?);
        assert!(!local.active().retain_project_history(incoming.clone())?);
        let retained = local.active().revision_snapshot()?;
        assert_eq!(retained["current"], before["current"]);
        assert_eq!(retained["tip"], before["tip"]);
        assert_eq!(local.active().buffer.text(), "local");
        assert_eq!(local.active().current_revision(), Some(2));
        assert!(local.active().buffer.history(Redo));
        assert_eq!(local.active().buffer.text(), "redo");
        local.active().adopt_project_history(incoming.clone(), "remote")?;
        assert_eq!(local.active().current_revision(), Some(4));
        assert_eq!(local.active().buffer.text(), "remote");
        local.persist(&db)?;
        let mut restored = Session::restore(&db)?;
        let id = restored.active().persistent_document_id().unwrap().to_owned();
        assert_eq!(archive::read(&db, &id, 2)?, "local");
        assert_eq!(archive::read(&db, &id, 3)?, "redo");
        let selected = restored.active().revision_snapshot()?;
        assert_eq!(selected["current"], incoming["current"]);
        assert_eq!(selected["tip"], incoming["tip"]);
        assert!(restored.active().buffer.history(Redo));
        assert_eq!(restored.active().buffer.text(), "tip");
        restored.active().replace(0, 3, "new");
        assert_eq!(restored.active().current_revision(), Some(6));
        Ok(())
    }

    #[test]
    fn invalid_project_text_or_branch_does_not_mutate_the_editor() -> Result<()> {
        let dir = tempdir()?;
        let mut local = Session::restore(&dir.path().join("local.sqlite"))?;
        local.add(None)?;
        local.active().replace(0, 0, "untouched");
        let before = local.active().revision_snapshot()?;
        let mut peer = Session::restore(&dir.path().join("peer.sqlite"))?;
        peer.add(None)?;
        peer.active().replace(0, 0, "valid");
        peer.active().replace(0, 5, "later");
        assert!(peer.active().buffer.history(Undo));
        let mut snapshot = peer.active().revision_snapshot()?;
        assert!(
            local
                .active()
                .adopt_project_history(snapshot.clone(), "later")
                .is_err()
        );
        snapshot["nodes"][1]["delta"]["edits"][0]["removed"] = Value::from("bad");
        assert!(local.active().retain_project_history(snapshot.clone()).is_err());
        assert!(local.active().adopt_project_history(snapshot, "valid").is_err());
        assert_eq!(local.active().revision_snapshot()?, before);
        assert_eq!(local.active().buffer.text(), "untouched");
        Ok(())
    }

    #[test]
    fn worker_snapshot_seals_live_groups_and_excludes_later_checkpoints() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("local.sqlite");
        let mut local = Session::restore(&db)?;
        local.new_scratch();
        local.active().replace(0, 0, "first");
        local.persist(&db)?;
        let job = local.prepare_scratch_snapshot()?;
        local.active().replace(5, 5, " second");
        assert_eq!(local.active().current_revision(), Some(2));
        local.persist(&db)?;
        drop(local);
        let mut receiver = Session::restore(&dir.path().join("peer.sqlite"))?;
        assert!(receiver.merge_scratch(std::thread::spawn(job).join().unwrap()?)?);
        assert_eq!(receiver.active().buffer.text(), "first");
        assert_eq!(receiver.active().history_snapshot()?.node_ids().len(), 1);
        assert!(receiver.merge_scratch(Session::restore(&db)?.scratch_snapshot()?)?);
        assert_eq!(receiver.active().buffer.text(), "first second");
        Ok(())
    }

    #[test]
    fn round_trip_uses_revision_not_document_identity() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("owner.md");
        write(&path, "猫")?;
        let mut owner = Session::restore(&dir.path().join("owner.sqlite"))?;
        owner.add(Some(path.clone()))?;
        let mut peer = Session::restore(&dir.path().join("peer.sqlite"))?;
        peer.add(None)?;
        let peer_id = peer.active().persistent_document_id().unwrap().to_owned();
        let history = owner.active().revision_snapshot()?;
        assert!(peer.active().merge_revisions(history.clone())?);
        assert_eq!(peer.active().persistent_document_id(), Some(peer_id.as_str()));
        assert_eq!(peer.active().buffer.text(), "猫");
        assert!(peer.active().buffer.undo.is_empty());
        assert!(!peer.active().merge_revisions(history)?);
        peer.active().replace(0, 3, "犬");
        let edited = peer.active().revision_snapshot()?;
        assert!(owner.active().merge_revisions(edited.clone())?);
        assert_eq!(owner.active().buffer.text(), "犬");
        assert_eq!(std::fs::read_to_string(path)?, "猫");
        assert!(owner.active().buffer.history(Undo));
        assert!(!owner.active().merge_revisions(edited)?);
        assert_eq!(owner.active().buffer.text(), "猫");
        Ok(())
    }

    #[test]
    fn offline_scratch_preserves_undo_redo_and_both_branches() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("local.sqlite");
        let mut sender = Session::restore(&dir.path().join("sender.sqlite"))?;
        sender.add(None)?;
        sender.active().replace(0, 0, "one");
        sender.active().replace(0, 3, "two");
        assert!(sender.active().buffer.history(Undo));
        let snapshot = sender.scratch_snapshot()?;
        let mut local = Session::restore(&db)?;
        local.switch_to_workspace(WorkspaceId::Project(dir.path().to_owned()));
        local.add(None)?;
        local.active().replace(0, 0, "private project");
        assert!(local.merge_scratch(snapshot.clone())?);
        assert_eq!(local.active().buffer.text(), "private project");
        assert_eq!(local.scratch_snapshot()?, snapshot);
        local.persist(&db)?;
        let mut local = Session::restore(&db)?;
        local.switch_to_workspace(Scratch);
        let id = local.active().persistent_document_id().unwrap().to_owned();
        assert_eq!(local.active().buffer.text(), "one");
        assert!(local.active().buffer.history(Redo));
        assert_eq!(local.active().buffer.text(), "two");
        assert!(local.active().buffer.history(Undo));
        local.active().replace(0, 3, "local");
        sender.active().replace(0, 3, "sender");
        assert!(local.merge_scratch(sender.scratch_snapshot()?)?);
        assert!(!local.merge_scratch(sender.scratch_snapshot()?)?);
        assert!(sender.merge_scratch(local.scratch_snapshot()?)?);
        assert_eq!(sender.active().buffer.text(), "sender");
        assert_eq!(local.active().buffer.text(), "local");
        local.persist(&db)?;
        assert_eq!(archive::read(&db, &id, 2)?, "two");
        assert_eq!(archive::read(&db, &id, 4)?, "sender");
        assert_eq!(Session::restore(&db)?.active().buffer.text(), "local");
        Ok(())
    }

    #[test]
    fn rejects_invalid_side_branches_and_uuid_collisions_before_applying() -> Result<()> {
        let dir = tempdir()?;
        let mut a = Session::restore(&dir.path().join("a.sqlite"))?;
        let mut b = Session::restore(&dir.path().join("b.sqlite"))?;
        a.add(None)?;
        b.add(None)?;
        a.active().replace(0, 0, "x");
        assert!(b.active().merge_revisions(a.active().revision_snapshot()?)?);
        a.active().replace(0, 1, "y");
        assert!(a.active().buffer.history(Undo));
        a.active().replace(0, 1, "z");
        let mut bad = a.active().revision_snapshot()?;
        bad["nodes"][1]["delta"]["edits"][0]["at"] = Value::from(999);
        assert!(b.active().merge_revisions(bad).is_err());
        let mut bad = a.active().revision_snapshot()?;
        bad["nodes"][0]["delta"]["edits"][0]["inserted"] = Value::from("other");
        assert!(b.active().merge_revisions(bad).is_err());
        assert_eq!(b.active().buffer.text(), "x");
        assert_eq!(b.active().history_snapshot()?.node_ids().len(), 1);
        Ok(())
    }

    #[test]
    fn ordinary_close_keeps_exchanging_history_without_reopening() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("a.sqlite");
        let mut a = Session::restore(&db)?;
        a.add(None)?;
        a.active().replace(0, 0, "before");
        a.close_tab(&db, LastTab::NewScratch)?;
        assert!(a.retired.is_empty());
        let mut b = Session::restore(&dir.path().join("b.sqlite"))?;
        assert!(b.merge_scratch(a.scratch_snapshot()?)?);
        assert_eq!(b.active().buffer.text(), "before");
        b.active().replace(0, 6, "after");
        assert!(a.merge_scratch(b.scratch_snapshot()?)?);
        assert_eq!(a.tabs.len(), 1);
        assert!(!a.merge_scratch(b.scratch_snapshot()?)?);
        assert!(a.reopen_closed_tab()?);
        assert_eq!(a.active().buffer.text(), "after");
        Ok(())
    }

    #[test]
    fn retirement_propagates_but_does_not_remove_independent_work() -> Result<()> {
        let dir = tempdir()?;
        let db = dir.path().join("a.sqlite");
        let mut a = Session::restore(&db)?;
        a.add(None)?;
        a.active().replace(0, 0, "draft");
        let id = a.active().persistent_document_id().unwrap().to_owned();
        let draft = a.scratch_snapshot()?;
        a.add(None)?;
        a.active().ghosttext_connected = true;
        a.active().replace(0, 0, "private browser");
        assert_eq!(a.scratch_snapshot()?, draft);
        a.retire_scratch(&id)?;
        let mut a = Session::restore(&db)?;
        assert!(!a.merge_scratch(draft.clone())?);
        let mut relay = Session::restore(&dir.path().join("relay.sqlite"))?;
        assert!(relay.merge_scratch(a.scratch_snapshot()?)?);
        assert!(!relay.merge_scratch(draft.clone())?);
        let closed = relay.scratch_snapshot()?;
        for changed in [false, true] {
            let mut b = Session::restore(&dir.path().join(format!("{changed}.sqlite")))?;
            assert!(b.merge_scratch(draft.clone())?);
            if changed {
                b.active().replace(0, 5, "offline");
            }
            assert!(b.merge_scratch(closed.clone())?);
            assert!(!b.merge_scratch(closed.clone())?);
            assert_eq!(b.active().buffer.text(), if changed { "offline" } else { "" });
            if changed {
                assert!(a.merge_scratch(b.scratch_snapshot()?)?);
                assert!(a.reopen_closed_tab()?);
                assert_eq!(a.active().buffer.text(), "offline");
            }
        }
        Ok(())
    }
}
