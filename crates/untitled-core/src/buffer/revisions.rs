use alloc::{
    collections::{BTreeMap, VecDeque},
    vec::Vec,
};
use core::{
    cell::{Cell, RefCell},
    mem::replace,
};

use hashbrown::HashSet;
use untitled_history::Revision;

use super::Buffer;

impl Buffer {
    /// Both stacks belong to the same completed checkpoint, even after undo.
    pub fn restore_history(
        &mut self,
        undo: VecDeque<Revision>,
        redo: VecDeque<Revision>,
        current: i64,
        last: i64,
    ) {
        self.undo = undo;
        self.redo = redo;
        self.revisions =
            Some(Revisions { current, last, saved: Cell::new(last), ..Default::default() });
    }

    /// A new document inherits the whole graph but none of the source's acknowledgements.
    pub fn fork_revisions(&self, mut graph: BTreeMap<i64, Revision>) -> Revisions {
        for revision in self.undo.iter().chain(&self.redo) {
            graph.remove(&revision.ids.0);
        }
        let state = self.revisions.as_ref().unwrap();
        Revisions {
            current: state.current,
            last: state.last,
            discarded: RefCell::new(graph.into_values().collect()),
            ..Default::default()
        }
    }

    /// Fill gaps in this snapshot only up to the last acknowledged checkpoint.
    pub fn revision_snapshot(&self) -> (i64, Vec<Revision>) {
        let state = self.revisions.as_ref().unwrap();
        let discarded = state.discarded.borrow();
        let mut live = Vec::with_capacity(discarded.len() + self.undo.len() + self.redo.len());
        live.extend_from_slice(&discarded);
        live.extend(self.undo.iter().chain(&self.redo).cloned());
        (state.saved.get(), live)
    }

    pub fn checkpoint_revisions(&self) -> (Vec<Revision>, RevisionCommit) {
        let state = self.revisions.as_ref().unwrap();
        let saved = state.saved.get();
        let revisions = self
            .undo
            .iter()
            .chain(&self.redo)
            .chain(state.discarded.borrow().iter())
            .filter(|r| r.ids.0 >= saved)
            .cloned()
            .collect();
        (revisions, RevisionCommit { last: state.last, generation: state.generation })
    }
}

pub struct RevisionCommit {
    last: i64,
    generation: u64,
}

/// The live branch and its acknowledgement from the last completed checkpoint.
#[derive(Clone, Default)]
pub struct Revisions {
    pub current: i64,
    pub last: i64,
    // A published Insert group must not grow under an already shared UUID.
    pub published: Cell<i64>,
    saved: Cell<i64>,
    discarded: RefCell<Vec<Revision>>,
    pub generation: u64,
}

impl Revisions {
    pub fn advance(&mut self) -> (i64, i64) {
        self.last += 1;
        (self.last, replace(&mut self.current, self.last))
    }

    pub fn commit_checkpoint(&self, commit: RevisionCommit) {
        self.saved.set(self.saved.get().max(commit.last));
        let mut discarded = self.discarded.borrow_mut();
        if self.generation == commit.generation {
            discarded.clear();
        } else {
            // The newest group can grow and leave Undo while the write is in flight.
            discarded.retain(|r| r.ids.0 >= commit.last);
        }
    }

    pub fn replace_branch(&mut self, last: i64, inactive: BTreeMap<i64, Revision>) {
        self.invalidate_checkpoint();
        self.last = last;
        let saved = self.saved.get();
        *self.discarded.get_mut() = inactive.into_values().filter(|r| r.ids.0 >= saved).collect();
    }

    pub fn import(&mut self, last: i64, archived: Vec<Revision>, redo: &VecDeque<Revision>) {
        self.invalidate_checkpoint();
        let discarded = self.discarded.get_mut();
        // A branch received before a checkpoint can later become part of the
        // live stack. Save those revisions only once.
        if !discarded.is_empty() && redo.iter().any(|r| r.ids.0 <= self.last) {
            let live = redo.iter().map(|r| r.ids.0).collect::<HashSet<_>>();
            discarded.retain(|r| !live.contains(&r.ids.0));
        }
        self.last = last;
        discarded.extend(archived);
    }

    pub(super) fn invalidate_checkpoint(&mut self) {
        self.generation += 1;
    }

    pub fn retain(&mut self, revision: Revision) {
        self.invalidate_checkpoint();
        // The last checkpoint's newest group can still have grown in Insert mode.
        if revision.ids.0 >= self.saved.get() {
            self.discarded.get_mut().push(revision);
        }
    }
}
