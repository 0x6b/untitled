use agents::spinner;
use rune::Icon;
use rune_kit::{Collapsible, ControlSize};
#[cfg(test)]
use tempfile::tempdir;
use untitled_store::chat::Aside;

use super::*;

static COMMENT: Icon = Icon {
    name: "side-chat",
    view: 16.,
    body: r#"<path d="M2 2.5H14V11H8L4 14V11H2Z" stroke="currentColor" stroke-linejoin="round"/>"#,
};

pub(super) fn button(kit: &Kit, metrics: Metrics, btw: bool) -> El {
    let label = if btw { "Back to main (Esc)" } else { "Start a side chat (/btw)" };
    metrics
        .panel_button(&COMMENT)
        .pressed(btw)
        .label(label)
        .on_press(move |s: &mut Workspace, tx: &mut Tx| {
            if s.composing() || s.chat.prompt().is_some_and(Editor::has_japanese_preedit) {
                return;
            }
            s.focus_editor(tx);
            s.chat_focused = true;
            if let Some(chat) = &mut s.chat.0 {
                if btw {
                    chat.back_to_main(None);
                } else if chat.begin_btw(String::new()) {
                    chat.reveal_input(tx);
                }
            }
            s.changed(tx);
        })
        .build(kit)
        .key("btw-toggle")
        .help(label)
}

pub(super) fn marker(ink: Color) -> El {
    icon(&COMMENT, 12.).color(ink).label("BTW").help("Side chat (/btw)")
}

impl Sidebar {
    pub(super) fn main_chat(&self) -> &Conversation {
        match &self.chats.active.thread.btw {
            Some(aside) => self.chats.get(aside.parent).unwrap(),
            None => &self.chats.active,
        }
    }

    pub(super) fn reveal_input(&self, tx: &mut Tx) {
        let main = &self.main_chat().thread;
        let scope = format!("history-{}", main.id);
        let key = format!("btw-{}", self.chats.active.thread.id);
        if let Some(aside) = &self.chats.active.thread.btw
            && (aside.snapshot.len() < main.messages.len()
                || self.links.last().is_some_and(|link| link.key() != key))
        {
            tx.release_stick_bottom(&scope);
            tx.scroll_center_in_instant(scope, key);
        } else {
            tx.scroll_to_bottom_instant(scope);
        }
    }

    pub(super) fn btw_view(
        &self,
        id: i64,
        title: &str,
        replies: usize,
        kit: &Kit,
        width: f32,
        font: f32,
    ) -> El {
        let open = self.chats.active.thread.id == id;
        let title = title.lines().next().unwrap_or_default().trim();
        let label = if open { String::new() } else { title.to_owned() };
        let mut card = Collapsible::new(format!("BTW: {title}"), open)
            .key(format!("aside-{id}"))
            .leading(marker(kit.c.text_muted))
            .ghost()
            .arrow_start()
            .arrow_always()
            .grow_header()
            .title_with(move |font, ink| {
                text(label).font(font).color(ink).min_w(0.).shrink().truncate()
            })
            .control_size(ControlSize::Regular)
            .on_toggle_tx(move |s: &mut Workspace, tx: &mut Tx| {
                if s.composing() || s.chat.prompt().is_some_and(Editor::has_japanese_preedit) {
                    return;
                }
                let Some(side) = &mut s.chat.0 else { return };
                if side.handoff.is_some() || !side.chats.flush() {
                    return;
                }
                if open {
                    side.back_to_main(None);
                } else if let Ok(thread) = side.chats.store.load(id) {
                    side.resume(thread);
                    side.reveal_input(tx);
                } else {
                    side.chats.active.notice = "Cannot open side chat".into();
                }
                s.focus_editor(tx);
                s.chat_focused = true;
                s.changed(tx);
            });
        let detail = TextStyle::new(font * (10. / 14.), 400.).mono();
        if open {
            let mut body = col().w_full().px(4.).pt(6.).gap(4.);
            let md = MarkdownView::new(kit, width - 44., Some(font));
            for i in 0..self.chats.active.thread.messages.len() {
                body = body.child(
                    self.message(&self.chats.active, i, kit, &md, width - 20., font)
                        .key(format!("reply-{i}")),
                );
            }
            card = card
                .trailing(text("Esc to return").font(detail).color(kit.c.text_muted))
                .child(body);
        } else if self.chats.get(id).is_some_and(Conversation::running) {
            card = card.trailing(spinner(kit));
        } else {
            let count = self.chats.get(id).map_or(replies, |chat| {
                chat.thread
                    .messages
                    .iter()
                    .filter(|m| m.role == Role::Assistant)
                    .count()
            });
            let label = match count {
                0 => "No replies".into(),
                1 => "1 reply".into(),
                n => format!("{n} replies"),
            };
            card = card.trailing(text(label).font(detail).color(kit.c.text_muted));
        }
        card.build(kit).px(6.).py(4.).radius(8.).fill(side_background(kit))
    }

    pub(super) fn begin_btw(&mut self, question: String) -> bool {
        if self.chats.active.thread.btw.is_some() {
            self.chats.active.notice = "Already in a side chat · Esc to return".into();
            return false;
        }
        if self.chats.active.thread.id == 0 {
            self.chats.active.persist(&mut self.chats.store);
        }
        if !self.chats.flush() {
            return false;
        }
        let parent = &self.chats.active.thread;
        let mut child = Thread {
            document: parent.document.clone(),
            btw: Some(Aside::fork(parent)),
            ..Default::default()
        };
        if !question.is_empty() {
            child.messages.push(Message::new(Role::User, question));
        }
        if !child.messages.is_empty() && self.chats.store.save(&mut child).is_err() {
            self.chats.active.notice = "Cannot save side chat".into();
            return false;
        }
        self.resume(child);
        true
    }

    pub(super) fn back_to_main(&mut self, quote: Option<String>) {
        if !self.chats.flush() {
            return;
        }
        let Some(aside) = &self.chats.active.thread.btw else { return };
        let Ok(parent) = self.chats.store.load(aside.parent) else {
            self.chats.active.notice = "Cannot open main chat".into();
            return;
        };
        self.resume(parent);
        if let Some(quote) = quote {
            let end = self.prompt.cmd.len();
            self.prompt.prompt_replace(end..end, "");
            self.insert_quote(&quote);
            self.save();
        }
    }
}

#[test]
fn inline_btw_switches_one_composer_at_the_original_fork() {
    use crate::{Panel, tests::editor};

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
            .push(Message::new(Role::User, "本筋"));
        side.insert("本筋の下書き");
        side.save();
        assert!(side.begin_btw(String::new()));
        side.insert("別の下書き");
        side.save();
        side.chats
            .active
            .thread
            .messages
            .push(Message::new(Role::User, "別相談"));
        side.chats.active.persist(&mut side.chats.store);
        side.back_to_main(None);
        side.chats
            .active
            .thread
            .messages
            .push(Message::new(Role::User, "続き"));
        side.chats.active.persist(&mut side.chats.store);
    });
    rt.frame(0.02);
    let side = rt.state.chat.0.as_ref().unwrap();
    let child = side.chats.store.side_chats(side.chats.active.thread.id).unwrap()[0].0;
    let trigger = format!("aside-{child}-trigger");
    for draft in ["別の下書き", "本筋の下書き"] {
        let (x, y) = rt.find(&trigger).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        assert_eq!(rt.state.chat.prompt().unwrap().cmd, draft);
        assert_eq!(
            rt.elements()
                .iter()
                .filter(|e| e.key.as_deref() == Some("prompt"))
                .count(),
            1
        );
        let fork = rt.find(&trigger).unwrap().1;
        assert!(rt.find("message-0").unwrap().1 < fork);
        assert!(fork < rt.find("message-1").unwrap().1);
        assert_eq!(rt.find("reply-0").is_some(), draft == "別の下書き");
    }
}

#[test]
fn side_chat_reopens_with_frozen_context_and_quotes_only_selected_text() {
    use untitled_store::chat::ReviewItem;

    use crate::{Panel, tests::editor};

    let dir = tempdir().unwrap();
    let mut rt = editor("private manuscript");
    rt.update(|s, tx| {
        s.file = dir.path().join("session.sqlite");
        s.toggle(Panel::Ed, tx);
        let side = s.chat.0.as_mut().unwrap();
        let mut answer = Message::new(Role::Assistant, "青い手帳");
        answer.review.push(ReviewItem { edits: vec![], accepted: None });
        side.chats.active.thread.messages.push(answer);
        side.insert("本筋の下書き");
        side.save();
        let parent = side.chats.active.thread.id;
        assert!(side.begin_btw("伏線にする？".into()));
        let child = side.chats.active.thread.id;
        assert_ne!(child, parent);
        side.chats
            .active
            .thread
            .messages
            .push(Message::new(Role::Assistant, "緑の表紙を見せる"));
        side.insert("別の下書き");
        side.save();
        side.back_to_main(None);
        assert_eq!(side.prompt.cmd, "本筋の下書き");
        assert_eq!(ed::messages(&side.chats.active.thread).len(), 1);
        assert_eq!(side.chats.active.thread.messages[0].review[0].accepted, None);
        side.chats
            .active
            .thread
            .messages
            .push(Message::new(Role::User, "後の決定"));
        side.chats.active.persist(&mut side.chats.store);
        side.chats
            .store
            .decide(Decision {
                thread: parent,
                position: 0,
                item: 0,
                accepted: true,
            })
            .unwrap();
        let mut store = Store::open(&path(&s.file)).unwrap();
        assert!(!store.claim_initial_title(child).unwrap());
        assert_eq!(store.find("青い手帳").unwrap().len(), 1);
        assert_eq!(store.find("伏線").unwrap()[0].thread, child);
        side.resume(store.load(child).unwrap());
        let input = ed::messages(&side.chats.active.thread);
        assert_eq!(input.len(), 3);
        assert_eq!(input[0].content, "青い手帳");
        assert!(input[1].content.ends_with("伏線にする？"));
        assert_eq!(input[2].content, "緑の表紙を見せる");
        assert_eq!(side.prompt.cmd, "別の下書き");
        side.read(1);
        let Screen::Read { editor, .. } = &mut side.screen else { panic!() };
        editor.set_external_selection(0.."緑の表紙".len());
        s.chat_key(K::Char('q'), Mods::NONE, tx);
        let side = s.chat.0.as_ref().unwrap();
        assert_eq!(side.chats.active.thread.id, parent);
        assert_eq!(side.prompt.cmd, "本筋の下書き\n> 緑の表紙\n");
        assert_eq!(side.chats.active.thread.messages.len(), 2);
        assert!(!side.chats.active.running());
    });
}
