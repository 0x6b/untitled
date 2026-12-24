use std::{
    sync::{Arc, Weak},
    thread::spawn,
};

use untitled_assistant::handoff::{EditorialBrief, Handoff};

use super::*;

// Only the sidebar owns a strong reference. Switching away or editing the
// command invalidates both the network result and any queued UI callback.
pub(super) struct Pending {
    source: Branch,
    decisions: usize,
    pub(super) command: String,
}

impl Workspace {
    pub(super) fn start_handoff(&mut self) {
        if let Some(side) = &self.chat.0
            && self.project_pending(side.chats.active.thread.id)
        {
            self.chat.0.as_mut().unwrap().chats.active.notice =
                "Finish Project Review before handoff".into();
            return;
        }
        let side = self.chat.0.as_mut().unwrap();
        let thread = &side.chats.active.thread;
        let reviews = self.reviews.get_mut();
        let session = self.session.get_mut();
        let pending = session.all_tabs().find_map(|editor| {
            let review = reviews.get(editor.buffer.document_id())?;
            (review.context.is_some_and(|(id, _)| id == thread.id) && review.busy())
                .then_some((editor, review))
        });
        let request = match Handoff::prepare(thread, pending.map(|(_, review)| review)) {
            Ok(request) => request,
            Err(error) => {
                let title = pending
                    .map(|(e, _)| e)
                    .or_else(|| session.tabs.get(session.panes.active()))
                    .map_or_else(|| session.workspace_name(), Editor::title);
                side.chats.active.notice = format!("{title} · {error}");
                return;
            }
        };
        let token = side.begin_handoff();
        let handle = self.handle.clone();
        spawn(move || {
            let result = request.generate(|| token.strong_count() == 0);
            handle.update(move |s, tx| {
                if token.strong_count() == 0 {
                    return;
                }
                s.chat_follow();
                if let Some(side) = &mut s.chat.0 {
                    side.finish_handoff(&token, result, !s.preedit.is_empty());
                    s.changed(tx);
                }
            });
        });
    }
}

impl Sidebar {
    fn begin_handoff(&mut self) -> Weak<Pending> {
        let thread = &self.chats.active.thread;
        let pending = self.handoff.insert(Arc::new(Pending {
            source: Branch { thread: thread.id, count: thread.messages.len() },
            decisions: thread.decision_count(),
            command: self.prompt.buffer.text().to_owned(),
        }));
        Arc::downgrade(pending)
    }

    fn finish_handoff(
        &mut self,
        token: &Weak<Pending>,
        result: Result<EditorialBrief, String>,
        composing: bool,
    ) {
        let Some(pending) = token.upgrade() else { return };
        self.handoff = None;
        let parent = &self.chats.active.thread;
        if parent.id != pending.source.thread
            || parent.messages.len() != pending.source.count
            || parent.decision_count() != pending.decisions
            || self.chats.pending_decisions()
            || self.chats.active.running()
            || self.chats.active.unsaved
            || !matches!(self.screen, Screen::Compose)
            || self.prompt.buffer.text() != pending.command
            || composing
            || self.prompt.has_japanese_preedit()
        {
            return;
        }
        match result.and_then(|brief| {
            self.chats
                .store
                .handoff(parent, &brief.parent_title, brief.content)
                .map_err(|_| "Cannot save handoff. Check chat.sqlite.".to_owned())
        }) {
            Ok(child) => self.resume(child),
            Err(error) => self.chats.active.notice = error,
        }
    }

    pub(super) fn refresh_links(&mut self) {
        self.links.clear();
        let id = self.main_chat().thread.id;
        if id == 0 {
            return;
        }
        let Ok(edges) = self.chats.store.branches(id) else {
            self.chats.active.notice = "Cannot read handoff links".into();
            return;
        };
        let numbers = numbers(
            edges
                .iter()
                .map(|(child, parent, title)| (*child, parent.thread, title.as_str())),
        );
        for (child, parent, mut title) in edges {
            if child == id {
                self.links.insert(
                    0,
                    Link {
                        at: 0,
                        target: parent.thread,
                        kind: Kind::Handoff(Some(child)),
                        label: "← Open original conversation".into(),
                    },
                );
            } else if parent.count <= self.main_chat().thread.messages.len() {
                if let Some(n) = numbers.get(&child) {
                    write!(title, " ({n})").unwrap();
                }
                self.links.push(Link {
                    at: parent.count,
                    target: child,
                    kind: Kind::Handoff(None),
                    label: format!("Handoff to {title} ↗"),
                });
            }
        }
        let Ok(chats) = self.chats.store.side_chats(id) else {
            self.chats.active.notice = "Cannot read side chats".into();
            return;
        };
        for (target, at, label, replies) in chats {
            self.links.push(Link { at, target, label, kind: Kind::Btw(replies) });
        }
        if let Some(aside) = &self.chats.active.thread.btw
            && self.chats.active.thread.id == 0
        {
            self.links.push(Link {
                at: aside.snapshot.len(),
                target: 0,
                label: String::new(),
                kind: Kind::Btw(0),
            });
        }
        self.links.sort_by_key(|l| l.at);
    }

    // Each separator has its own virtual row, even after a very long message.
    pub(super) fn row_at(&self, mut row: usize) -> Result<usize, &Link> {
        for link in &self.links {
            if row < link.at {
                break;
            }
            if row == link.at {
                return Err(link);
            }
            row -= 1;
        }
        Ok(row)
    }

    pub(super) fn open_thread(
        &mut self,
        session: &mut Session,
        id: i64,
        via: Option<i64>,
        tx: &mut Tx,
    ) {
        if !self.chats.flush() {
            return;
        }
        let Ok(thread) = self.chats.store.load(id) else {
            self.chats.active.notice = "Cannot read conversation".into();
            return;
        };
        self.navigate(session, thread);
        let scope = format!("history-{}", self.main_chat().thread.id);
        if let Some(child) = via {
            tx.release_stick_bottom(&scope);
            tx.scroll_center_in_instant(scope, format!("handoff-{child}"));
        } else {
            self.reveal_input(tx);
        }
    }
}

pub(super) fn numbers<'a>(
    titles: impl Iterator<Item = (i64, i64, &'a str)>,
) -> HashMap<i64, usize> {
    let mut groups = HashMap::new();
    for (id, parent, title) in titles {
        groups.entry((parent, title)).or_insert_with(Vec::new).push(id);
    }
    let mut result = HashMap::new();
    for mut ids in groups.into_values().filter(|ids| ids.len() > 1) {
        ids.sort_unstable();
        result.extend(ids.into_iter().enumerate().map(|(i, id)| (id, i + 1)));
    }
    result
}

pub(super) struct Link {
    at: usize,
    target: i64,
    kind: Kind,
    label: String,
}

enum Kind {
    Handoff(Option<i64>),
    Btw(usize),
}

impl Link {
    pub(super) fn key(&self) -> String {
        match self.kind {
            Kind::Handoff(_) => format!("handoff-{}", self.target),
            Kind::Btw(_) => format!("btw-{}", self.target),
        }
    }

    pub(super) fn view(&self, side: &Sidebar, kit: &Kit, width: f32, font: f32) -> El {
        let id = self.target;
        let source = side.chats.active.thread.id;
        let via = match self.kind {
            Kind::Btw(replies) => return side.btw_view(id, &self.label, replies, kit, width, font),
            Kind::Handoff(via) => via,
        };
        text(self.label.clone())
            .font(kit.ty.ui)
            .color(kit.c.border_focus)
            .w_full()
            .truncate()
            .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                if s.composing() {
                    return;
                }
                let Some(side) = &mut s.chat.0 else { return };
                if side.chats.active.thread.id != source
                    || side.chats.active.running()
                    || side.prompt.has_japanese_preedit()
                {
                    return;
                }
                side.open_thread(s.session.get_mut(), id, via, tx);
                s.focus_editor(tx);
                s.chat_focused = true;
                s.changed(tx);
            })
    }
}

#[cfg(test)]
mod tests {
    use rune::{Key, KeyEvent};
    use tempfile::tempdir;

    use super::*;
    use crate::{Panel, tests::editor};

    #[test]
    fn escape_stops_handoff_even_with_the_meter_focused() {
        let dir = tempdir().unwrap();
        let mut rt = editor("原稿");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let side = s.chat.0.as_mut().unwrap();
            side.insert("/handoff");
            side.begin_handoff();
            s.changed(tx);
        });
        rt.frame(0.1);
        rt.key(KeyEvent {
            key: Key::Tab,
            mods: rune::Mods { shift: true, ..rune::Mods::NONE },
        });
        rt.frame(0.1);
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.focused && e.key.as_deref() == Some("chat-usage"))
        );
        assert!(rt.state.chat.handing_off());
        rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::NONE });
        rt.frame(0.1);
        assert!(!rt.state.chat.handing_off());
        assert!(rt.state.chat_focused);
        assert_eq!(rt.state.chat.prompt().unwrap().buffer.text(), "/handoff");
    }

    #[test]
    fn only_the_current_request_can_publish_a_brief() {
        let dir = tempdir().unwrap();
        let mut rt = editor("原稿");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let side = s.chat.0.as_mut().unwrap();
            side.chats
                .active
                .thread
                .messages
                .push(Message::new(Role::Assistant, "回答"));
            side.chats.active.persist(&mut side.chats.store);
            side.insert("/handoff");
            side.save();
            let brief = || {
                Ok(EditorialBrief {
                    parent_title: "親".into(),
                    content: "子\n概要".into(),
                })
            };
            let cancelled = side.begin_handoff();
            s.chat_follow();
            s.chat_key(K::Esc, Mods::NONE, tx);
            let side = s.chat.0.as_mut().unwrap();
            assert!(side.handoff.is_none());
            assert_eq!(side.chats.active.notice, "Stopped");
            side.finish_handoff(&cancelled, brief(), false);
            assert_eq!(side.chats.store.summaries().unwrap().len(), 1);
            let cancelled = side.begin_handoff();
            s.chat_key(K::Char('c'), Mods::CONTROL, tx);
            let side = s.chat.0.as_mut().unwrap();
            let retry = side.begin_handoff();
            side.finish_handoff(&cancelled, brief(), false);
            assert!(side.handoff.is_some());
            side.finish_handoff(&retry, Err("timeout".into()), false);
            assert_eq!(side.chats.active.notice, "timeout");
            assert_eq!(side.prompt.buffer.text(), "/handoff");
            let stale = side.begin_handoff();
            side.clear_command();
            side.insert("別の下書き");
            side.save();
            side.finish_handoff(&stale, brief(), false);
            assert_eq!(side.chats.store.load(1).unwrap().draft, "別の下書き");
            side.clear_command();
            side.insert("/handoff");
            let switched = side.begin_handoff();
            side.resume(side.chats.store.load(1).unwrap());
            side.insert("/handoff");
            side.finish_handoff(&switched, brief(), false);
            assert_eq!(side.chats.store.summaries().unwrap().len(), 1);
            let current = side.begin_handoff();
            side.finish_handoff(&current, brief(), false);
            assert_eq!(side.chats.active.thread.id, 2);
            assert!(side.prompt.buffer.text().is_empty());
            assert_eq!(side.chats.store.load(1).unwrap().messages.len(), 1);
            assert!(side.chats.store.find("/handoff").unwrap().is_empty());
        });
    }
}
