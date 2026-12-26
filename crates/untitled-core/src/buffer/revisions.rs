use std::{
    cell::Cell,
    collections::{BTreeMap, HashSet, VecDeque},
    mem::replace,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering::Relaxed},
    },
};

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
        self.revisions = Some(Revisions {
            current,
            last,
            saved: Arc::new(AtomicI64::new(last)),
            ..Default::default()
        });
    }
}

/// The live branch and its acknowledgement from the last completed checkpoint.
#[derive(Default)]
pub struct Revisions {
    pub current: i64,
    pub last: i64,
    // A published Insert group must not grow under an already shared UUID.
    pub published: Cell<i64>,
    pub saved: Arc<AtomicI64>,
    pub discarded: Arc<Mutex<Vec<Revision>>>,
    pub generation: u64,
}

impl Revisions {
    pub fn advance(&mut self) -> (i64, i64) {
        self.last += 1;
        (self.last, replace(&mut self.current, self.last))
    }

    // Speculation shares acknowledgements, never the live branch queue.
    pub fn snapshot(&self) -> Self {
        Self {
            current: self.current,
            last: self.last,
            published: self.published.clone(),
            saved: self.saved.clone(),
            discarded: Arc::new(Mutex::new(self.discarded.lock().unwrap().clone())),
            generation: self.generation,
        }
    }

    pub fn replace_branch(&mut self, last: i64, inactive: BTreeMap<i64, Revision>) {
        self.invalidate_checkpoint();
        self.last = last;
        let saved = self.saved.load(Relaxed);
        *self.discarded.lock().unwrap() =
            inactive.into_values().filter(|r| r.ids.0 >= saved).collect();
    }

    pub fn import(&mut self, last: i64, archived: Vec<Revision>, redo: &VecDeque<Revision>) {
        self.invalidate_checkpoint();
        let mut discarded = self.discarded.lock().unwrap();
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
        if revision.ids.0 >= self.saved.load(Relaxed) {
            self.discarded.lock().unwrap().push(revision);
        }
    }
}
