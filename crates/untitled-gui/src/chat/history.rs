use std::{
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError},
    },
    thread::spawn,
};

use btw::marker;
use io::Result;
use owner::Owner;
use rune::{AppHandle, TextEdit};
use rune_kit::{Tree, TreeItem, TreeModel, TreeStyle};
use untitled_assistant::ed::suggest_title;
use untitled_workspace::EdReply;

use super::*;
use crate::OS_IME;

enum Row {
    Group(&'static str),
    Thread(ThreadSummary, Option<i64>, Option<usize>),
}

#[derive(Default)]
pub(super) struct History {
    tree: TreeModel<Row>,
    automatic: HashMap<i64, Arc<()>>,
    waiting: Option<Suggestion>,
    rename: Option<Box<Rename>>,
}

enum Suggestion {
    Local(Arc<()>),
    Owner(i64, Receiver<Result<EdReply>>),
}

#[derive(Default)]
struct Rename {
    input: Editor,
    before_preedit: Option<TextEdit>,
    confirmed: bool,
}

impl History {
    pub(super) fn close(&mut self) {
        self.tree.clear();
        self.rename = None;
        self.waiting = None;
    }

    pub(super) fn open(
        &mut self,
        mut threads: Vec<ThreadSummary>,
        document: Option<&str>,
        active: i64,
    ) {
        self.close();
        self.tree = TreeModel::new().key("history");
        let related = |t: &ThreadSummary| document.is_some() && t.document.as_deref() == document;
        threads.sort_by_key(|t| !related(t));
        let by_id: HashMap<_, _> = threads.iter().map(|t| (t.id, t)).collect();
        let numbers = handoff::numbers(
            threads
                .iter()
                .filter_map(|t| Some((t.id, t.parent?.thread, t.title.as_str()))),
        );
        let row = |t: &ThreadSummary, via| Row::Thread(t.clone(), via, numbers.get(&t.id).copied());
        for thread in threads.iter().filter(|t| t.btw_parent.is_none()) {
            let group = if !related(thread) {
                "Other conversations"
            } else if document.is_some_and(|id| id.starts_with("project:")) {
                "This project"
            } else {
                "This document"
            };
            if !self.tree.contains(group) {
                self.tree.insert(None, group, Row::Group(group));
            }
            let select = self.tree.cursor().is_none() || thread.id == active;
            let id = thread.id.to_string();
            self.tree.insert(None, &id, row(thread, None));
            let mut child = thread;
            while let Some(parent) = child.parent.and_then(|p| by_id.get(&p.thread)) {
                let key = format!("{id}/{}", parent.id);
                if parent.id == thread.id || self.tree.contains(&key) {
                    break;
                }
                self.tree.insert(Some(&id), key, row(parent, Some(child.id)));
                child = parent;
            }
            if select {
                self.tree.select(&id);
            }
        }
        for thread in &threads {
            let Some(parent) = thread.btw_parent else { continue };
            let key = parent.to_string();
            let id = thread.id.to_string();
            self.tree.insert(Some(&key), &id, row(thread, None));
            self.tree.set_expanded(&key, true);
            if thread.id == active {
                self.tree.select(&id);
            }
        }
    }

    pub(super) fn reveal(&mut self, tx: &mut Tx) {
        if let Some(id) = self.tree.cursor().map(str::to_owned) {
            self.tree.reveal(&id, tx);
        }
    }

    pub(super) fn empty(&self) -> bool {
        self.tree.is_empty()
    }

    pub(super) fn hint(&self, owner: &Owner) -> &'static str {
        if self.waiting.is_some() {
            "Suggesting a title… · Esc cancel"
        } else if self.rename.is_some() {
            "Enter save · Esc cancel"
        } else if owner.remote() {
            owner.hint()
        } else {
            "← → lineage · Enter open · r rename · R suggest"
        }
    }

    pub(super) fn selected(&self) -> Option<&ThreadSummary> {
        let Row::Thread(thread, ..) = self.tree.get(self.tree.cursor()?)? else { return None };
        Some(thread)
    }

    fn retitle(&mut self, id: i64, title: &str) {
        let tree = &mut self.tree;
        let roots: Vec<_> = tree.children(None).map(str::to_owned).collect();
        if let Some(Row::Thread(t, ..)) = tree.get_mut(&id.to_string()) {
            title.clone_into(&mut t.title);
        }
        let numbers = handoff::numbers(roots.iter().filter_map(|key| {
            let Row::Thread(t, ..) = tree.get(key)? else { return None };
            Some((t.id, t.parent?.thread, t.title.as_str()))
        }));
        for root in roots {
            let children: Vec<_> = tree.children(Some(&root)).map(str::to_owned).collect();
            for key in children.into_iter().chain([root]) {
                if let Some(Row::Thread(t, _, number)) = tree.get_mut(&key) {
                    if t.id == id {
                        title.clone_into(&mut t.title);
                    }
                    *number = numbers.get(&t.id).copied();
                }
            }
        }
    }

    fn lineage(&mut self, right: bool, tx: &mut Tx) {
        let tree = &mut self.tree;
        let Some(key) = tree.cursor().map(str::to_owned) else { return };
        if right && tree.is_expanded(&key) {
            self.step(1, tx);
        } else if !right && let Some(parent) = tree.parent(&key).map(str::to_owned) {
            tree.reveal(&parent, tx);
        } else if tree.has_children(&key) {
            tree.set_expanded(&key, right);
        }
    }

    fn step(&mut self, delta: isize, tx: &mut Tx) {
        let Some(mut row) = self.tree.cursor().and_then(|id| self.tree.visible_row(id)) else {
            return;
        };
        while let Some(next) = row.checked_add_signed(delta) {
            let Some((item, entry)) = self.tree.row(next) else { break };
            if matches!(item, Row::Thread(..)) {
                let id = entry.id.to_owned();
                self.tree.reveal(&id, tx);
                break;
            }
            row = next;
        }
    }

    fn edit(&mut self, title: String) {
        self.waiting = None;
        if let Some(key) = self.tree.cursor().map(str::to_owned)
            && self.tree.begin_edit(&key, title)
        {
            let mut rename = Box::<Rename>::default();
            rename.input.set_mode(Mode::Files);
            rename.input.rows = 12;
            self.rename = Some(rename);
        }
    }

    pub(super) fn input(&self) -> Option<&Editor> {
        Some(&self.rename.as_ref()?.input)
    }

    pub(super) fn input_mut(&mut self) -> Option<&mut Editor> {
        Some(&mut self.rename.as_mut()?.input)
    }

    pub(super) fn paste(&mut self, value: &str) {
        if let Some(edit) = self.tree.editor_mut() {
            edit.insert(value);
        }
    }

    // Rune owns the selection and undo. Show the built-in IME's
    // uncommitted text over a snapshot so cancelling restores the selection.
    pub(super) fn sync_input(&mut self) {
        let (Some(rename), Some(edit)) = (&mut self.rename, self.tree.editor_mut()) else { return };
        if let Some(before) = rename.before_preedit.take() {
            *edit = before;
        }
        if !rename.input.cmd.is_empty() {
            edit.insert(&take(&mut rename.input.cmd));
        }
        if let Some(marked) = rename.input.japanese_preedit() {
            rename.before_preedit = Some(edit.clone());
            let start = edit.range().0;
            edit.insert(&marked);
            edit.set_selection(start, edit.focus);
        }
    }
}

impl Chat {
    pub fn renaming(&self) -> bool {
        self.0.as_ref().is_some_and(|side| {
            matches!(side.screen, Screen::History) && side.history.rename.is_some()
        })
    }

    // The tree's native field is read-only to keep Rune from enabling the OS IME.
    // Edit its existing TextEdit directly; the tree still handles Enter and Escape.
    pub fn rename_direct(&mut self, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
        use rune::Key::{Backspace, Command, Delete, Text};

        if OS_IME || !matches!(ev.key, Text(_) | Command(_) | Backspace | Delete) {
            return false;
        }
        let history = &mut self.0.as_mut().unwrap().history;
        let Some(edit) = history.tree.editor_mut() else { return false };
        if let Some(value) = edit.key(ev, None).copy {
            tx.copy(value);
        }
        tx.instant();
        true
    }

    pub fn rename_key(&mut self, session: &mut Session, key: K, mods: Mods, tx: &mut Tx) -> bool {
        let history = &mut self.0.as_mut().unwrap().history;
        let rename = history.rename.as_mut().unwrap();
        let input = &mut rename.input;
        let handled = session.japanese_prompt_key(input, key, mods);
        if handled || input.has_japanese_preedit() || !input.cmd.is_empty() {
            history.sync_input();
            tx.instant();
            return handled;
        }
        // Rune also fires on_rename on blur. Only Enter accepts a suggestion.
        rename.confirmed = key == K::Enter && mods.is_empty();
        false
    }

    pub fn name_after_reply(&mut self, id: i64, handle: AppHandle<Workspace>) {
        let side = self.0.as_mut().unwrap();
        if (side.history.rename.is_some() || side.history.waiting.is_some())
            && side.history.selected().is_some_and(|t| t.id == id)
        {
            return;
        }
        side.generate(id, None, handle);
    }
}

impl Sidebar {
    pub(super) fn history_key(
        &mut self,
        key: K,
        mods: Mods,
        handle: AppHandle<Workspace>,
        session: &mut Session,
        tx: &mut Tx,
    ) {
        if key == K::Esc {
            if self.history.waiting.take().is_none() {
                self.history.close();
                self.screen = Screen::Compose;
            }
            return;
        }
        if key == K::Char('/') {
            self.find(true);
            return;
        }
        let Some(thread) = self.history.selected() else { return };
        let id = thread.id;
        match key {
            K::Enter if self.owner.remote() => self.owner_resume(session, id, None),
            K::Char('r') if mods.is_empty() => {
                let title = thread.title.clone();
                if self.owner.remote() {
                    if !self.owner.can_rename(session, id) {
                        return;
                    }
                } else {
                    self.history.automatic.remove(&id);
                }
                self.chats.active.notice.clear();
                self.history.edit(title);
            }
            K::Char('R' | 'r') if !tx.key_repeat() && (mods == Mods::SHIFT || mods.is_empty()) => {
                if self.owner.remote() {
                    if self.history.waiting.is_none() && self.owner.can_rename(session, id) {
                        match session.suggest_manuscript_title(id) {
                            Ok(rx) => self.history.waiting = Some(Suggestion::Owner(id, rx)),
                            Err(e) => self.chats.active.notice = e.to_string(),
                        }
                    }
                } else {
                    self.generate(id, Some(thread.title.clone()), handle);
                }
            }
            _ if self.history.waiting.is_some() => (),
            K::Char('j') | K::Down => self.history.step(1, tx),
            K::Char('k') | K::Up => self.history.step(-1, tx),
            K::Char('h') | K::Left => self.history.lineage(false, tx),
            K::Char('l') | K::Right => self.history.lineage(true, tx),
            K::Enter => {
                let tree = &self.history.tree;
                if let Some(Row::Thread(_, via, _)) = tree.cursor().and_then(|key| tree.get(key)) {
                    self.open_thread(session, id, *via, tx);
                }
            }
            _ => (),
        }
    }

    fn generate(&mut self, id: i64, current: Option<String>, handle: AppHandle<Workspace>) {
        let explicit = current.is_some();
        let token = Arc::new(());
        if explicit {
            self.history.automatic.remove(&id);
            self.history.waiting = Some(Suggestion::Local(token.clone()));
        } else {
            self.history.automatic.insert(id, token.clone());
        }
        let Ok(thread) = self.chats.store.load(id) else {
            self.generated(id, &token, explicit, None);
            return;
        };
        spawn(move || {
            let title = suggest_title(&thread, current.as_deref(), explicit);
            handle.update(move |s, tx| {
                if let Some(side) = &mut s.chat.0 {
                    side.generated(id, &token, explicit, title);
                    tx.instant();
                }
            });
        });
    }

    pub(super) fn receive_suggestion(&mut self) {
        let Some(Suggestion::Owner(id, rx)) = &self.history.waiting else { return };
        let title = match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(Ok(EdReply::Title(title)))
                if !title.trim().is_empty() && !title.contains(char::is_control) =>
            {
                Some(title)
            }
            _ => None,
        };
        self.suggested(*id, title);
    }

    fn suggested(&mut self, id: i64, title: Option<String>) {
        self.history.waiting = None;
        if !matches!(self.screen, Screen::History)
            || self.history.selected().is_none_or(|t| t.id != id)
        {
            return;
        }
        if let Some(title) = title {
            self.history.edit(title);
        } else {
            self.chats.active.notice = "Could not suggest a title".into();
        }
    }

    fn generated(&mut self, id: i64, token: &Arc<()>, explicit: bool, title: Option<String>) {
        let h = &mut self.history;
        if explicit {
            if matches!(&h.waiting, Some(Suggestion::Local(t)) if Arc::ptr_eq(t, token)) {
                self.suggested(id, title);
            }
        } else if h.automatic.get(&id).is_some_and(|t| Arc::ptr_eq(t, token)) {
            h.automatic.remove(&id);
            if let Some(title) = title
                && self.chats.store.set_title(id, &title, false).unwrap_or(false)
                && !self.owner.remote()
            {
                h.retitle(id, &title);
            }
        }
    }
}

pub(super) fn tree(state: &Workspace, kit: &Kit, metrics: Metrics) -> El {
    let mut style = TreeStyle::from_kit(kit).label(kit.ty.ui, kit.c.text_base, kit.c.text_base);
    style.row_height = metrics.line;
    let heading = kit.ty.ui;
    let muted = kit.c.text_muted;
    Tree::new(
        |s: &Workspace| &s.chat.0.as_ref().unwrap().history.tree,
        |s: &mut Workspace| &mut s.chat.0.as_mut().unwrap().history.tree,
        |row| match row {
            Row::Group(name) => name,
            Row::Thread(thread, ..) => &thread.title,
        },
    )
    .name("History")
    .style(style)
    .scroll_bar(true)
    .row(move |node, _| match node {
        Row::Group(name) => TreeItem::new(*name),
        Row::Thread(t, _, number) => {
            let mut label = if t.has_draft { format!("• {}", t.title) } else { t.title.clone() };
            if let Some(n) = number {
                write!(label, " ({n})").unwrap();
            }
            let item = TreeItem::new(label);
            if t.btw_parent.is_some() { item.leading(marker(muted)) } else { item }
        }
    })
    .row_el(move |_, node, row, item| match node {
        Row::Group(name) => text(*name).key(row.id).font(heading).color(muted),
        Row::Thread(..) => item,
    })
    .on_select(|s, _, tx| {
        s.focus_editor(tx);
        s.chat_focused = true;
        s.chat.0.as_mut().unwrap().history.waiting = None;
        s.changed(tx);
    })
    .on_open(|s, _, tx| {
        s.chat_key(K::Enter, Mods::NONE, tx);
        s.changed(tx);
    })
    .on_rename_cancel(|s, _, tx| {
        let side = s.chat.0.as_mut().unwrap();
        side.history.rename = None;
        side.chats.active.notice.clear();
        tx.instant();
    })
    .on_rename(|s, key, value, tx| {
        let side = s.chat.0.as_mut().unwrap();
        if !side.history.rename.take().is_some_and(|r| r.confirmed) {
            return;
        }
        let Some(Row::Thread(thread, ..)) = side.history.tree.get(key) else { return };
        let id = thread.id;
        let title = value.trim();
        side.chats.active.notice.clear();
        if title.is_empty() || title.contains(['\n', '\r']) {
            side.chats.active.notice = "Enter a non-empty, single-line title".into();
            side.history.edit(value.into());
        } else if side.owner.remote() {
            if let Err(e) = side.owner.rename(s.session.get_mut(), id, title) {
                side.chats.active.notice = e.to_string();
            }
            s.changed(tx);
        } else if side.chats.store.set_title(id, title, true).unwrap_or(false) {
            side.history.retitle(id, title);
            side.refresh_links();
        } else {
            side.chats.active.notice = "Could not save title".into();
            side.history.edit(value.into());
        }
        tx.instant();
    })
    .build(state, kit)
    .read_only(!OS_IME && state.chat.renaming())
    .grow(1.)
    .min_h(0.)
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::sync::mpsc::channel;

    use rune::{Ime, Key, KeyEvent, Runtime};
    use tempfile::{TempDir, tempdir};
    #[cfg(test)]
    use untitled_workspace::EdReply;

    use super::*;
    #[cfg(test)]
    use crate::OS_IME;
    use crate::{Panel, tests::editor};

    fn history() -> (TempDir, Runtime<Workspace>) {
        let dir = tempdir().unwrap();
        let mut rt = editor("原稿");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let side = s.chat.0.as_mut().unwrap();
            side.chats.active.thread.messages = vec![Message::new(Role::User, "最初の依頼")];
            side.insert("下書き");
            side.save();
            side.chats
                .store
                .save(&mut Thread { draft: "別の会話".into(), ..Default::default() })
                .unwrap();
            side.history();
            tx.instant();
        });
        rt.frame(0.1);
        (dir, rt)
    }

    fn press(rt: &mut Runtime<Workspace>, key: Key) {
        rt.key(KeyEvent { key, mods: rune::Mods::NONE });
        rt.frame(0.1);
        rt.frame(0.1);
    }

    #[test]
    fn opening_a_grandparent_reveals_the_direct_childs_branch() {
        let (dir, mut rt) = history();
        rt.update(|s, tx| {
            let side = s.chat.0.as_mut().unwrap();
            let mut root = side.chats.store.load(1).unwrap();
            let parent = side.chats.store.handoff(&root, "起点", "同名\n概要".into()).unwrap();
            root.messages.extend(vec![Message::new(Role::Assistant, "続き"); 150]);
            side.chats.store.save(&mut root).unwrap();
            side.chats.store.handoff(&root, "起点", "同名\n別案".into()).unwrap();
            let child = side.chats.store.handoff(&parent, "同名", "孫\n概要".into()).unwrap();
            side.chats.store = Store::open(&dir.path().join("chat.sqlite")).unwrap();
            side.resume(child);
            side.history();
            tx.instant();
        });
        rt.frame(0.1);
        for key in [Key::Right, Key::Right, Key::Down] {
            press(&mut rt, key);
        }
        let side = rt.state.chat.0.as_ref().unwrap();
        assert_eq!(side.history.tree.cursor(), Some("5/1"));
        assert_eq!(side.chats.active.thread.id, 5);
        press(&mut rt, Key::Enter);
        let side = rt.state.chat.0.as_ref().unwrap();
        assert_eq!(side.prompt.buffer.text(), "下書き");
        assert_eq!(side.chats.active.thread.messages.len(), 151);
        assert!(rt.find("copy-message-0").is_some());
        assert!(rt.find("copy-message-150").is_none());
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("Handoff to 同名 (1) ↗"))
        );
        rt.update(|s, tx| {
            s.chat
                .0
                .as_mut()
                .unwrap()
                .open_thread(s.session.get_mut(), 1, None, tx)
        });
        for _ in 0..5 {
            rt.frame(0.1);
        }
        assert!(rt.find("copy-message-150").is_some());
        assert!(rt.find("copy-message-0").is_none());
    }

    #[test]
    fn manual_rename_uses_current_row_and_ignores_late_results() {
        let (_dir, mut rt) = history();
        let side = rt.state.chat.0.as_mut().unwrap();
        assert_eq!(side.history.selected().unwrap().id, 1);
        let old = Arc::new(());
        side.history.automatic.insert(1, old.clone());
        press(&mut rt, Key::Text("r".into()));
        assert!(rt.find("history-edit").is_some());
        if OS_IME {
            rt.ime(Ime::Preedit("あめ".into(), None, vec![]));
            press(&mut rt, Key::Enter);
            assert!(rt.state.chat.renaming());
            rt.ime(Ime::Commit("雨の結び".into()));
        } else {
            assert_eq!(rt.window_ime_area(), None);
            press(&mut rt, Key::Text("雨x".into()));
            press(&mut rt, Key::Backspace);
            rt.ime(Ime::Commit("ignored".into()));
            rt.paste("の結び");
        }
        press(&mut rt, Key::Enter);
        let side = rt.state.chat.0.as_mut().unwrap();
        side.generated(1, &old, false, Some("遅れた提案".into()));
        let rows = side.chats.store.summaries().unwrap();
        assert_eq!(rows[1].title, "雨の結び");
        assert_eq!(rows[1].title_source.as_deref(), Some("manual"));
        assert_eq!(side.chats.store.load(1).unwrap().draft, "下書き");
        press(&mut rt, Key::Up);
        press(&mut rt, Key::Enter);
        let side = rt.state.chat.0.as_mut().unwrap();
        assert_eq!(side.chats.active.thread.id, 2);
        assert_eq!(side.prompt.buffer.text(), "別の会話");
    }

    #[test]
    fn cancelling_an_owner_suggestion_drops_the_reply_even_on_the_same_row() {
        let (_dir, mut rt) = history();
        let (send, reply) = channel();
        let side = rt.state.chat.0.as_mut().unwrap();
        side.history.waiting = Some(Suggestion::Owner(1, reply));
        press(&mut rt, Key::Escape);
        let title = EdReply::Title("遅い提案".into());
        assert!(send.send(Ok(title)).is_err());
        let side = rt.state.chat.0.as_mut().unwrap();
        assert_eq!(side.history.selected().unwrap().id, 1);
        assert!(side.history.rename.is_none());
    }

    #[test]
    fn a_background_title_follows_its_thread_and_a_suggestion_needs_confirmation() {
        let (_dir, mut rt) = history();
        let side = rt.state.chat.0.as_mut().unwrap();
        let token = Arc::new(());
        side.history.automatic.insert(2, token.clone());
        side.generated(2, &token, false, Some("自動".into()));
        assert_eq!(side.history.selected().unwrap().title, "最初の依頼");
        side.history.waiting = Some(Suggestion::Local(token.clone()));
        side.generated(2, &token, true, Some("別の行への提案".into()));
        assert!(side.history.rename.is_none());
        press(&mut rt, Key::Up);
        let side = rt.state.chat.0.as_mut().unwrap();
        assert_eq!(side.history.selected().unwrap().title, "自動");
        side.history.waiting = Some(Suggestion::Local(token.clone()));
        press(&mut rt, Key::Escape);
        let side = rt.state.chat.0.as_mut().unwrap();
        side.generated(2, &token, true, Some("取消済み".into()));
        assert!(side.history.rename.is_none());
        for key in [Key::Escape, Key::Enter] {
            rt.update(|s, tx| {
                let side = s.chat.0.as_mut().unwrap();
                side.history.waiting = Some(Suggestion::Local(token.clone()));
                side.generated(2, &token, true, Some("新しい案".into()));
                tx.instant();
            });
            rt.frame(0.1);
            rt.frame(0.1);
            let rows = rt.state.chat.0.as_ref().unwrap().chats.store.summaries().unwrap();
            assert_eq!(rows[0].title_source.as_deref(), Some("auto"));
            press(&mut rt, key);
        }
        let rows = rt.state.chat.0.as_ref().unwrap().chats.store.summaries().unwrap();
        assert_eq!(rows[0].title, "新しい案");
        assert_eq!(rows[0].title_source.as_deref(), Some("manual"));
    }

    #[cfg(feature = "ime")]
    #[test]
    fn conversion_keys_do_not_submit_or_cancel_the_rename() {
        let (_dir, mut rt) = history();
        for key in [Key::Text("r".into()), Key::Function(2), Key::Text("toukyou ".into())] {
            press(&mut rt, key);
        }
        assert!(rt.state.chat.prompt().unwrap().japanese_active_clause().is_some());
        press(&mut rt, Key::Escape);
        assert!(rt.state.chat.renaming());
        press(&mut rt, Key::Text(" ".into()));
        press(&mut rt, Key::Enter);
        assert!(rt.state.chat.renaming());
        assert!(!rt.state.chat.prompt().unwrap().has_japanese_preedit());
        press(&mut rt, Key::Enter);
        let side = rt.state.chat.0.as_ref().unwrap();
        assert_eq!(side.chats.store.summaries().unwrap()[1].title, "東京");
    }
}
