//! Keep a running reply and its client state together when switching documents.
#[cfg(test)]
use std::path::Path;
use std::{
    collections::HashMap,
    io::{Error, Result},
    iter::once,
    mem::replace,
};

use untitled_store::chat::{Decision, Role, Store, Thread};

pub struct Conversation<R, V> {
    pub thread: Thread,
    pub request: Option<R>,
    pub view: V,
    pub notice: String,
    pub unsaved: bool,
    saved_messages: usize,
    dirty_research: Vec<usize>,
}

impl<R, V: Default> Conversation<R, V> {
    pub fn resume(thread: Thread) -> Self {
        Self {
            saved_messages: thread.messages.len(),
            thread,
            request: None,
            view: V::default(),
            notice: String::new(),
            unsaved: false,
            dirty_research: Vec::new(),
        }
    }

    pub fn running(&self) -> bool {
        self.request.is_some()
    }

    pub fn awaiting_reply(&self) -> bool {
        self.thread.messages.last().is_some_and(|m| m.role == Role::User)
    }

    pub fn mark_research(&mut self, position: usize) {
        if !self.dirty_research.contains(&position) {
            self.dirty_research.push(position);
        }
    }

    pub fn persist(&mut self, store: &mut Store) {
        self.unsaved = store
            .save_with_research(&mut self.thread, &self.dirty_research)
            .is_err();
        if !self.unsaved {
            self.saved_messages = self.thread.messages.len();
            self.dirty_research.clear();
        }
    }
}

pub struct Conversations<R, V> {
    pub store: Store,
    pub active: Conversation<R, V>,
    pub document: Option<String>,
    background: HashMap<i64, Conversation<R, V>>,
    selected: HashMap<String, i64>,
    usage: HashMap<i64, f32>,
    decisions: Vec<Decision>,
}

impl<R, V: Default> Conversations<R, V> {
    pub fn new(store: Store, document: Option<String>) -> Result<Self> {
        let thread = store
            .latest(document.as_deref())?
            .unwrap_or_else(|| Thread { document: document.clone(), ..Default::default() });
        let mut chats = Self {
            store,
            active: Conversation::resume(Thread::default()),
            document,
            background: HashMap::new(),
            selected: HashMap::new(),
            usage: HashMap::new(),
            decisions: Vec::new(),
        };
        chats.resume(thread);
        Ok(chats)
    }

    pub fn get(&self, id: i64) -> Option<&Conversation<R, V>> {
        if self.active.thread.id == id { Some(&self.active) } else { self.background.get(&id) }
    }

    pub fn get_mut(&mut self, id: i64) -> Option<(&mut Conversation<R, V>, &mut Store)> {
        let chat = if self.active.thread.id == id {
            &mut self.active
        } else {
            self.background.get_mut(&id)?
        };
        Some((chat, &mut self.store))
    }

    pub fn iter(&self) -> impl Iterator<Item = &Conversation<R, V>> {
        once(&self.active).chain(self.background.values())
    }

    pub fn resume(&mut self, thread: Thread) -> bool {
        let parent = thread.btw.as_ref().map(|aside| aside.parent);
        if let Some(id) = parent
            && self.get(id).is_none()
        {
            let Ok(main) = self.store.load(id) else {
                self.active.notice = "Cannot open main chat".into();
                return false;
            };
            self.background.insert(id, Conversation::resume(main));
        }
        if thread.id != self.active.thread.id || !self.active.running() {
            let next = self
                .background
                .remove(&thread.id)
                .unwrap_or_else(|| Conversation::resume(thread));
            let previous = replace(&mut self.active, next);
            if previous.running() || Some(previous.thread.id) == parent {
                self.background.insert(previous.thread.id, previous);
            }
        }
        self.background
            .retain(|id, chat| Some(*id) == parent || chat.running() || chat.unsaved);
        true
    }

    pub fn record_usage(&mut self, id: i64, fraction: Option<f32>) {
        if let Some(value) = fraction {
            self.usage.insert(id, value);
        } else {
            self.usage.remove(&id);
        }
    }

    pub fn usage(&self) -> Option<f32> {
        self.usage.get(&self.active.thread.id).copied()
    }

    pub fn unsaved(&self) -> bool {
        self.pending_decisions() || self.iter().any(|chat| chat.unsaved)
    }

    pub fn pending_decisions(&self) -> bool {
        !self.decisions.is_empty()
    }

    pub fn record(&mut self, decision: Decision) -> bool {
        if let Some((chat, _)) = self.get_mut(decision.thread) {
            chat.thread.messages[decision.position].review[decision.item].accepted =
                Some(decision.accepted);
        }
        self.decisions.push(decision);
        self.flush()
    }

    pub fn flush(&mut self) -> bool {
        for chat in once(&mut self.active).chain(self.background.values_mut()) {
            if chat.unsaved {
                chat.persist(&mut self.store);
            }
        }
        if self.iter().any(|chat| chat.unsaved) {
            return false;
        }
        self.decisions.retain(|d| self.store.decide(*d).is_err());
        self.decisions.is_empty()
    }

    pub fn detached(&self) -> bool {
        self.document != self.active.thread.document
    }

    pub fn remember(&mut self) {
        if let Some(id) = &self.document
            && !self.detached()
        {
            self.selected.insert(id.clone(), self.active.thread.id);
        }
    }

    /// Return whether the client needs to reset its prompt and scroll state.
    pub fn follow(&mut self, doc: Option<&str>) -> Result<bool> {
        if self.document.as_deref() == doc {
            return Ok(false);
        }
        if !self.flush() {
            return Err(Error::other("Chat not saved"));
        }
        self.remember();
        let thread = match doc.and_then(|id| self.selected.get(id)) {
            Some(0) => None,
            Some(&id) => Some(self.store.load(id)?),
            None => self.store.latest(doc)?,
        };
        self.document = doc.map(str::to_owned);
        Ok(self.resume(thread.unwrap_or_else(|| Thread {
            document: self.document.clone(),
            ..Default::default()
        })))
    }

    pub fn save_draft(&mut self, draft: &str) -> bool {
        if self.active.thread.draft == draft {
            return false;
        }
        draft.clone_into(&mut self.active.thread.draft);
        let new_aside = self.active.thread.btw.is_some() && self.active.thread.id == 0;
        if self.active.thread.id == 0
            || self.active.saved_messages != self.active.thread.messages.len()
            || self.active.running()
            || self.active.unsaved
            || !self.active.dirty_research.is_empty()
        {
            self.active.persist(&mut self.store);
        } else {
            self.active.unsaved = self.store.save_draft(&self.active.thread).is_err();
        }
        new_aside
    }
}

#[test]
fn draft_edits_preserve_streaming_replies_and_retry_failed_writes() {
    use untitled_store::chat::Message;

    let store = Store::open(Path::new(":memory:")).unwrap();
    let mut chats = Conversations::<(), ()>::new(store, None).unwrap();
    chats.save_draft("first");
    let id = chats.active.thread.id;
    chats.save_draft("second");
    assert_eq!(chats.store.load(id).unwrap().draft, "second");
    chats.active.thread.messages.push(Message::new(Role::Assistant, "途中"));
    chats.save_draft("third");
    assert_eq!(chats.store.load(id).unwrap().messages[0].content, "途中");
    chats.active.request = Some(());
    chats.active.thread.messages[0].content.push_str("です");
    chats.save_draft("fourth");
    assert_eq!(chats.store.load(id).unwrap().messages[0].content, "途中です");
    chats.active.request = None;
    chats.active.thread.document = Some("wrong".into());
    chats.save_draft("retry");
    assert!(chats.unsaved());
    assert_eq!(chats.store.load(id).unwrap().draft, "fourth");
    chats.active.thread.document = None;
    assert!(chats.flush());
    assert_eq!(chats.store.load(id).unwrap().draft, "retry");
}

#[test]
fn switching_documents_preserves_pending_replies_and_selected_drafts() {
    let store = Store::open(Path::new(":memory:")).unwrap();
    let mut chats = Conversations::<u32, ()>::new(store, Some("a".into())).unwrap();
    chats.save_draft("first");
    let first = chats.active.thread.id;
    chats.active.request = Some(7);
    assert!(chats.follow(Some("b")).unwrap());
    chats.save_draft("second");
    chats.record_usage(first, Some(0.8));
    assert_eq!(chats.usage(), None);
    assert_eq!(chats.get(first).unwrap().request, Some(7));
    assert!(chats.follow(Some("a")).unwrap());
    assert_eq!(chats.active.thread.draft, "first");
    assert_eq!(chats.usage(), Some(0.8));
    assert_eq!(chats.active.request.take(), Some(7));
    assert!(!chats.follow(Some("a")).unwrap());
    assert!(chats.follow(Some("b")).unwrap());
    assert!(chats.get(first).is_none());
    assert_eq!(chats.active.thread.draft, "second");
}
