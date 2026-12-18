use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    mem::take,
    ops::Range,
};

use rune::{El, GrowthSpec, ScrollSpec, Span, TextStyle, Tx, col, color::Color, el, row, text};
use rune_kit::{
    ControlSize, IconButton, IconButtonVariant, Kit, MissingImage, ScrollBar, SidebarHeader,
    glyphs::COPY, shell,
};
use untitled_core::{
    editor::{Editor, Mode},
    theme::{Theme, highlight_scopes},
};
use untitled_layout::RowIndex;
use untitled_markdown::{Section, sections};
use untitled_store::chat::{Message, Role, Store, Thread, ThreadSummary, path};

use crate::{
    K, Mods, Panel, Workspace,
    ed::Conversation,
    markdown::MarkdownView,
    view::{Metrics, caret_color, wheel_steps},
};

#[derive(Default)]
pub struct Chat(Option<Sidebar>);

#[derive(Default)]
enum Screen {
    #[default]
    Compose,
    History {
        threads: Vec<ThreadSummary>,
        selected: usize,
        related: usize,
    },
    Read {
        position: usize,
        editor: Box<Editor>,
    },
}

struct Sidebar {
    store: Store,
    active: Conversation,
    replies: RefCell<HashMap<usize, Vec<Section>>>,
    background: HashMap<i64, Conversation>,
    document: Option<String>,
    selected: HashMap<String, i64>,
    screen: Screen,
    scroll_top: Option<usize>,
    wheel: f32,
    prompt: Editor,
    cols: Cell<usize>,
    has_selection: bool,
    focused: bool,
    feedback: Option<(usize, String)>,
    disclose: bool,
}

impl Sidebar {
    fn resume(&mut self, thread: Thread) {
        self.replies.get_mut().clear();
        if self.active.running() {
            self.background.insert(self.active.thread.id, take(&mut self.active));
        }
        self.active =
            self.background.remove(&thread.id).unwrap_or_else(|| Conversation::resume(thread));
        self.screen = Screen::Compose;
        self.feedback = None;
        self.prompt = Editor::default();
        self.prompt.set_mode(Mode::Files);
        self.prompt.rows = 12;
        self.prompt.cmd.clone_from(&self.active.thread.draft);
    }

    fn flush(&mut self) -> bool {
        if self.active.unsaved {
            self.active.persist(&mut self.store);
        }
        for chat in self.background.values_mut().filter(|c| c.unsaved) {
            chat.persist(&mut self.store);
        }
        !self.active.unsaved && !self.background.values().any(|c| c.unsaved)
    }

    fn follow(&mut self, doc: Option<&str>) -> bool {
        if self.document.as_deref() == doc {
            return true;
        }
        if !self.flush() {
            return false;
        }
        if let Some(id) = &self.document
            && self.active.thread.document.as_ref() == Some(id)
        {
            self.selected.insert(id.clone(), self.active.thread.id);
        }
        let thread = match doc.and_then(|id| self.selected.get(id)) {
            Some(0) => Ok(None),
            Some(&id) => self.store.load(id).map(Some),
            None => self.store.latest(doc),
        };
        let Ok(thread) = thread else { return false };
        self.document = doc.map(str::to_owned);
        self.resume(
            thread.unwrap_or_else(|| Thread {
                document: self.document.clone(),
                ..Default::default()
            }),
        );
        true
    }

    fn history(&mut self) {
        self.scroll_top = None;
        self.wheel = 0.;
        let Ok(mut threads) = self.store.summaries() else {
            self.active.notice = "Cannot read conversations".into();
            return;
        };
        let related = |t: &ThreadSummary| self.document.is_some() && t.document == self.document;
        threads.sort_by_key(|t| !related(t));
        let related = threads.iter().take_while(|t| related(t)).count();
        self.screen = Screen::History { threads, selected: 0, related };
    }

    fn save(&mut self) {
        if self.active.thread.draft != self.prompt.cmd {
            self.active.thread.draft.clone_from(&self.prompt.cmd);
            self.active.persist(&mut self.store);
        }
    }

    fn insert(&mut self, value: &str) {
        let pos = self.prompt.prompt_pos();
        self.prompt.prompt_replace(pos..pos, value);
    }

    fn quote(&mut self, editor: &Editor) {
        let selection = &editor.buffer.text()[editor.external_selection()];
        if selection.is_empty() {
            self.active.notice = "Select text in the editor first".into();
            return;
        }
        let mut quote = String::new();
        let prefix = &self.prompt.cmd[..self.prompt.prompt_pos()];
        if !prefix.is_empty() && !prefix.ends_with('\n') {
            quote.push('\n');
        }
        for line in selection.lines() {
            quote.push_str("> ");
            quote.push_str(line);
            quote.push('\n');
        }
        self.insert(&quote);
    }

    fn read(&mut self, position: usize) {
        if let Some(message) = self.active.thread.messages.get(position) {
            self.scroll_top = None;
            self.wheel = 0.;
            // Snapshot the text so a partial reply cannot move the reader's selection.
            let editor = Box::new(Editor::from_text(message.content.clone()));
            self.screen = Screen::Read { position, editor };
        }
    }
}

impl Chat {
    pub fn prompt(&self) -> Option<&Editor> {
        self.0.as_ref().filter(|c| matches!(c.screen, Screen::Compose)).map(|c| &c.prompt)
    }

    pub fn prompt_mut(&mut self) -> Option<&mut Editor> {
        self.0.as_mut().filter(|c| matches!(c.screen, Screen::Compose)).map(|c| &mut c.prompt)
    }

    pub fn can_leave_prompt(&self, id: i64) -> bool {
        self.0.as_ref().is_some_and(|chat| {
            chat.active.thread.id == id
                && matches!(chat.screen, Screen::Compose)
                && !chat.prompt.has_japanese_preedit()
        })
    }

    pub fn conversation(&mut self, id: i64) -> Option<(&mut Conversation, &mut Store)> {
        let chat = self.0.as_mut()?;
        let conversation = if chat.active.thread.id == id {
            &mut chat.active
        } else {
            chat.background.get_mut(&id)?
        };
        Some((conversation, &mut chat.store))
    }
}

impl Workspace {
    pub fn chat_open(&mut self) {
        if self.chat.0.is_none() {
            let editor = self.session.get_mut().active();
            let document = editor.persistent_document_id().map(str::to_owned);
            let Ok(store) = Store::open(&path(&self.file)) else {
                editor.msg = "Cannot open chat.sqlite".into();
                return;
            };
            let Ok(thread) = store.latest(document.as_deref()) else {
                editor.msg = "Cannot read chat.sqlite".into();
                return;
            };
            let mut chat = Sidebar {
                store,
                active: Conversation::default(),
                replies: RefCell::default(),
                background: HashMap::new(),
                document: document.clone(),
                selected: HashMap::new(),
                screen: Screen::Compose,
                scroll_top: None,
                wheel: 0.,
                prompt: Editor::default(),
                cols: Cell::new(40),
                has_selection: false,
                focused: true,
                feedback: None,
                disclose: true,
            };
            chat.resume(thread.unwrap_or_else(|| Thread { document, ..Default::default() }));
            self.chat.0 = Some(chat);
        }
        self.chat_follow();
    }

    pub fn chat_follow(&mut self) {
        let Some(chat) = &mut self.chat.0 else { return };
        let session = self.session.get_mut();
        if session.tabs.is_empty() {
            return;
        }
        let editor = session.active();
        if !chat.follow(editor.persistent_document_id()) {
            chat.active.notice = "Cannot switch conversations. Check chat.sqlite.".into();
            self.chat_focused = false;
        }
        chat.has_selection = editor.external_selections().next().is_some();
        chat.focused = self.chat_focused;
        chat.feedback = self
            .reviews
            .get_mut()
            .get(editor.buffer.document_id())
            .and_then(|r| r.feedback(chat.active.thread.id));
    }

    pub fn chat_flush(&mut self) -> bool {
        self.chat.0.as_mut().is_none_or(Sidebar::flush)
    }

    pub fn quote_in_ed(&mut self, tx: &mut Tx) {
        self.toggle(Panel::Ed, tx);
        if self.chat_focused
            && let Some(chat) = &mut self.chat.0
        {
            chat.screen = Screen::Compose;
            chat.quote(self.session.get_mut().active());
            chat.save();
        }
    }

    pub fn chat_paste(&mut self, value: &str) {
        if self.chat_focused
            && let Some(chat) = &mut self.chat.0
            && matches!(chat.screen, Screen::Compose)
        {
            chat.insert(value);
            chat.save();
        }
    }

    fn send(&mut self) {
        self.chat_follow();
        let Some(chat) = &mut self.chat.0 else { return };
        if !self.chat_focused || chat.active.running() || !chat.flush() {
            return;
        }
        if !chat.prompt.cmd.trim().is_empty() {
            chat.active
                .thread
                .messages
                .push(Message { role: Role::User, content: take(&mut chat.active.thread.draft) });
            chat.prompt.prompt_replace(0..chat.prompt.cmd.len(), "");
            chat.active.persist(&mut chat.store);
        }
        if chat.active.unsaved || !chat.active.awaiting_reply() {
            return;
        }
        chat.disclose = false;
        let session = self.session.get_mut();
        let review = self.reviews.get_mut().get(session.active().buffer.document_id());
        chat.active.start(session, &self.file, review, self.handle.clone());
    }

    pub fn chat_key(&mut self, key: K, mods: Mods, tx: &mut Tx) -> bool {
        self.chat_follow();
        let Some(chat) = &mut self.chat.0 else {
            self.chat_focused = false;
            return true;
        };
        if !self.chat_focused {
            return true;
        }
        chat.prompt.wrap_cols = chat.cols.get();
        if matches!(chat.screen, Screen::Compose) && chat.prompt.japanese_key(key, mods) {
            chat.save();
            return true;
        }
        chat.active.notice.clear();
        if mods == Mods::CONTROL {
            match key {
                K::Char('c') => {
                    chat.active.stop();
                    return true;
                }
                K::Char('l' | 'n') => {
                    if chat.active.running() {
                        chat.active.notice = "Reply in progress".into();
                    } else if chat.flush() {
                        if key == K::Char('l') {
                            chat.history();
                        } else {
                            chat.resume(Thread {
                                document: chat.document.clone(),
                                ..Default::default()
                            });
                        }
                    }
                    return true;
                }
                _ => (),
            }
        }
        if matches!(key, K::Char('j' | 'k') | K::Down | K::Up) {
            chat.scroll_top = None;
        }
        match &mut chat.screen {
            Screen::History { threads, selected, .. } => match key {
                K::Char('j') | K::Down if *selected + 1 < threads.len() => *selected += 1,
                K::Char('k') | K::Up => *selected = selected.saturating_sub(1),
                K::Enter if !threads.is_empty() => match chat.store.load(threads[*selected].id) {
                    Ok(thread) => chat.resume(thread),
                    Err(_) => chat.active.notice = "Cannot read conversation".into(),
                },
                K::Esc => chat.screen = Screen::Compose,
                _ => (),
            },
            Screen::Read { position, editor } => match key {
                K::Esc | K::Tab => chat.screen = Screen::Compose,
                K::Char('[' | ']') => {
                    let next = if key == K::Char('[') {
                        position.saturating_sub(1)
                    } else {
                        *position + 1
                    };
                    if next != *position {
                        chat.read(next);
                    }
                }
                K::Char('y' | 'Y') => {
                    let value = if key == K::Char('Y') || mods.contains(Mods::SHIFT) {
                        editor.buffer.text()
                    } else {
                        &editor.buffer.text()[editor.buffer.primary_range()]
                    };
                    if !value.is_empty() {
                        self.register = vec![value.to_owned()];
                        tx.copy(value.to_owned());
                        chat.active.notice = "Copied".into();
                    }
                }
                K::Char('h' | 'j' | 'k' | 'l' | 'w' | 'b' | 'e' | 'v' | 'x' | 'g' | ';')
                | K::Left
                | K::Right
                | K::Up
                | K::Down
                    if mods.is_empty() =>
                {
                    editor.wrap_cols = chat.cols.get();
                    editor.key_with_register(key, &mut Vec::new());
                    chat.scroll_top = None;
                }
                _ => (),
            },
            Screen::Compose => {
                match (key, mods) {
                    (K::Esc, _) => {
                        self.chat_focused = false;
                        chat.focused = false;
                        tx.blur();
                    }
                    (K::Tab, _) => chat.read(chat.active.thread.messages.len().saturating_sub(1)),
                    (K::Enter, Mods::CONTROL) => {
                        if !tx.key_repeat() {
                            self.send();
                        }
                        return true;
                    }
                    (K::Enter, Mods::NONE | Mods::SHIFT) => chat.insert("\n"),
                    (K::Up | K::Down, Mods::NONE) => {
                        let layout = RowIndex::default().layout(&chat.prompt.cmd, chat.cols.get());
                        let cursor = layout.at(chat.prompt.prompt_pos());
                        let row = if key == K::Up {
                            cursor.row.saturating_sub(1)
                        } else {
                            (cursor.row + 1).min(layout.last_row())
                        };
                        let at = layout.at_col(row, cursor.col).at;
                        chat.prompt.prompt_replace(at..at, "");
                    }
                    (K::Char('q'), Mods::CONTROL) => chat.quote(self.session.get_mut().active()),
                    (K::Char('v'), Mods::CONTROL | Mods::SUPER) => {
                        tx.read_clipboard(|s: &mut Workspace, value, _| s.chat_paste(value.text()));
                    }
                    (K::Char(c), Mods::NONE | Mods::SHIFT) => chat.insert(&c.to_string()),
                    _ => {
                        chat.prompt.prompt_key(key, mods);
                    }
                }
                chat.save();
            }
        }
        true
    }
}

// Use the editor's byte ranges for both the prompt and the frozen message reader.
fn styled(
    value: &str,
    range: Range<usize>,
    selection: Option<Range<usize>>,
    theme: &Theme,
    font: f32,
) -> El {
    let mut content = value[range.clone()].trim_end_matches(['\r', '\n']).to_owned();
    let end = range.start + content.len();
    let mut spans = Vec::new();
    for (r, index) in highlight_scopes(value, range.start..end) {
        let style = theme.syntax[index];
        let mut span =
            Span::new(r.start.max(range.start) - range.start, r.end.min(end) - range.start);
        span.color = style.fg.map(Color::srgb);
        if style.bold {
            span = span.bold();
        }
        spans.push(span);
    }
    if let Some(selected) = selection {
        if end == value.len() || value[end..].starts_with(['\r', '\n']) {
            content.push(' ');
        }
        let start = selected.start.saturating_sub(range.start);
        let stop = selected.end.saturating_sub(range.start).min(content.len());
        if start < stop {
            let style = theme["ui.selection.primary"];
            spans.push(
                Span::new(start, stop)
                    .bg(Color::srgb(style.bg.unwrap()), 0.)
                    .color(Color::srgb(style.fg.unwrap())),
            );
        }
    }
    text(content)
        .font(TextStyle::new(font, 400.).mono())
        .color(Color::srgb(theme["ui.text"].fg.unwrap()))
        .spans(spans)
}

fn transcript(messages: &[Message]) -> String {
    let mut value = String::new();
    for message in messages {
        if !value.is_empty() {
            value.push_str("\n\n");
        }
        value.push_str(match message.role {
            Role::User => "## You\n\n",
            Role::Assistant => "## Ed\n\n",
        });
        value.push_str(&message.content);
    }
    value
}

fn copy_button(kit: &Kit, id: i64, position: Option<usize>) -> El {
    IconButton::new(&COPY)
        .label(if position.is_some() {
            "Copy message as Markdown"
        } else {
            "Copy conversation as Markdown"
        })
        .control_size(ControlSize::Small)
        .variant(IconButtonVariant::Ghost)
        .on_press(move |s: &mut Workspace, tx: &mut Tx| {
            let Some(side) = &mut s.chat.0 else { return };
            let thread = &side.active.thread;
            if thread.id != id {
                return;
            }
            let value = match position {
                Some(i) => thread.messages[i].content.clone(),
                None => transcript(&thread.messages),
            };
            s.register = vec![value.clone()];
            tx.copy(value);
            side.active.notice = "Copied Markdown".into();
            tx.instant();
        })
        .build(kit)
        .key(position.map_or_else(|| "copy-chat".to_owned(), |i| format!("copy-message-{i}")))
}

impl Sidebar {
    fn message(&self, i: usize, kit: &Kit, markdown: &MarkdownView, width: f32, font: f32) -> El {
        let chat = &self.active;
        let messages = &chat.thread.messages;
        let m = &messages[i];
        let content = m.content.trim_matches(['\r', '\n']);
        let copy = copy_button(kit, chat.thread.id, Some(i));
        let mut item = col().w_full();
        if m.role == Role::User {
            let bubble = col()
                .max_w(width * 0.8)
                .px(9.)
                .py(4.)
                .radius(10.)
                .fill(kit.c.layer_01.mix(kit.c.layer_03, 0.4));
            let style = kit.ty.ui;
            let ink = kit.c.text_base;
            let plain = move |s: &str| {
                text(s.to_owned()).font(style).color(ink).wrap_anywhere().selectable(true)
            };
            let bubble = if content.len() > 4096 {
                let lines: Vec<_> = content.lines().map(str::to_owned).collect();
                bubble.w(width * 0.8).child(
                    col().key("lines").w_full().growth(GrowthSpec::default()).virtual_rows(
                        lines.len(),
                        font * 1.4,
                        |_: &Workspace, line| line.to_string().into(),
                        move |_: &Workspace, line| plain(&lines[line]).w_full().min_h(font * 1.4),
                    ),
                )
            } else {
                bubble.child(plain(content))
            };
            item = item.child(row().self_end().child(copy).child(bubble));
        } else {
            let streaming = chat.running() && i + 1 == messages.len();
            let mut replies = self.replies.borrow_mut();
            let blocks = if streaming {
                &sections(content)
            } else {
                replies.entry(i).or_insert_with(|| sections(content))
            };
            let reply = markdown.render(col().grow(1.).shrink(), blocks, |md, last| {
                md.missing_image(MissingImage::AltText).streaming(streaming && last)
            });
            item = item.child(row().w_full().child(reply).child(copy));
        }
        if let Some((_, summary)) = self.feedback.as_ref().filter(|(at, _)| *at == i) {
            item = item.child(
                text(summary.clone()).font(kit.ty.ui).color(kit.c.text_base).w_full().wrap(),
            );
        }
        if i + (if chat.awaiting_reply() { 1 } else { 2 }) == messages.len()
            && !chat.sources.is_empty()
        {
            item = item.child(
                text(format!("Read: {}", chat.sources.join(", ")))
                    .font(TextStyle::new(font * (10. / 14.), 400.).mono())
                    .color(kit.c.text_muted)
                    .w_full()
                    .wrap(),
            );
        }
        item
    }
}

impl Chat {
    pub fn panel(&self, kit: &Kit, width: f32, height: f32, metrics: Metrics, marked: &str) -> El {
        let Metrics { theme, font, line, .. } = metrics;
        let chrome = theme["ui.statusline.inactive"];
        let ink = Color::srgb(chrome.fg.unwrap());
        let selected = theme["ui.menu.selected"];
        let label = |s: String| text(s).font(TextStyle::new(font, 400.).mono()).color(ink);
        let title = |s: String| label(s).font(TextStyle::new(font, 700.).mono()).w_full().h(line);
        let choice = |s, active| {
            let item = label(s).w_full().h(line);
            if active {
                item.fill(Color::srgb(selected.bg.unwrap()))
                    .color(Color::srgb(selected.fg.unwrap()))
            } else {
                item
            }
        };
        let mut panel = shell::Sidebar::new().inset(0.).header_padding(0., 0.);
        let Some(side) = &self.0 else {
            return panel.body(label("Cannot open chat.sqlite".into())).build(kit);
        };
        let chat = &side.active;
        let messages = &chat.thread.messages;
        let cell = font * (9. / 16.);
        let cols = ((width - 30.) / cell).max(4.) as usize;
        side.cols.set(cols);
        let rows = ((height / line) as usize).saturating_sub(3).max(1);
        let viewport = |body: El, cursor: usize, count: usize| {
            let last = count.saturating_sub(rows);
            let first =
                side.scroll_top.unwrap_or_else(|| cursor.saturating_sub(rows / 2)).min(last);
            let body = body.on_wheel(move |s: &mut Workspace, w, tx| {
                if w.mods.ctrl || w.dy == 0. || s.composing() {
                    return false;
                }
                let Some(chat) = &mut s.chat.0 else {
                    return false;
                };
                let delta = -wheel_steps(&mut chat.wheel, &w, line, true);
                let top = chat.scroll_top.unwrap_or(first).min(last);
                chat.scroll_top = Some(top.saturating_add_signed(delta).min(last));
                tx.instant();
                true
            });
            (body, first)
        };
        let mut body = col().w_full().grow(1.).shrink().px(8.).py(4.).clip_soft(0.);
        let mut bottom = col().w_full();
        let mut notice =
            if chat.unsaved { "Chat not saved".to_owned() } else { chat.notice.clone() };
        match &side.screen {
            Screen::History { threads, selected, related } => {
                if threads.is_empty() {
                    body = body.child(title("No conversations yet".into()));
                }
                let first;
                (body, first) = viewport(body, *selected, threads.len());
                for (i, thread) in threads.iter().enumerate().skip(first).take(rows) {
                    if i == first || i == *related {
                        body = body.child(title(
                            if i < *related { "This document" } else { "Other conversations" }
                                .into(),
                        ));
                    }
                    let dot = if thread.has_draft { "• " } else { "" };
                    body = body.child(
                        choice(format!("{dot}{}", thread.title), i == *selected)
                            .key(format!("thread-{}", thread.id))
                            .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                                if s.composing() {
                                    return;
                                }
                                s.chat_focused = true;
                                s.terminal.get_mut().blur();
                                if let Some(Sidebar {
                                    screen: Screen::History { selected, .. },
                                    ..
                                }) = &mut s.chat.0
                                {
                                    *selected = i;
                                    s.chat_key(K::Enter, Mods::NONE, tx);
                                }
                            }),
                    );
                }
            }
            Screen::Read { position, editor } => {
                let layout = editor.buffer.layout(cols);
                let cursor = layout.at(editor.buffer.head());
                let first;
                (body, first) = viewport(body, cursor.row, layout.last_row() + 1);
                for i in first..(first + rows).min(layout.last_row() + 1) {
                    body = body.child(
                        styled(
                            editor.buffer.text(),
                            layout.visible_bytes(i, 1),
                            Some(editor.buffer.primary_range()),
                            theme,
                            font,
                        )
                        .w_full()
                        .h(line),
                    );
                }
                notice = format!("{}/{}  {notice}", position + 1, messages.len());
            }
            Screen::Compose => {
                let selection =
                    if chat.running() { chat.sent_selection } else { side.has_selection };
                let mut actions = row();
                if !messages.is_empty() {
                    actions = actions.child(copy_button(kit, chat.thread.id, None));
                }
                panel = panel.header(
                    SidebarHeader::new(if selection { "Ed · Selection" } else { "Ed" })
                        .action(actions)
                        .build(kit)
                        .h(line)
                        .pt(0.)
                        .radius(0.)
                        .fill(kit.c.layer_02),
                );
                body = body
                    .key(format!("history-{}", chat.thread.id))
                    .gap(6.)
                    .scroll(ScrollSpec { stick_bottom: true });
                if messages.is_empty() {
                    body = body.child(title("Ask Ed".into()))
                        .child(label("Ask about this draft or select a passage to focus on. You approve edits in Review.".into()).w_full().wrap());
                }
                if !messages.is_empty() {
                    let markdown = MarkdownView::new(kit, width - 24., Some(font));
                    let kit = kit.clone();
                    body = body.child(
                        col()
                            .key("messages")
                            .w_full()
                            .gap(6.)
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                messages.len(),
                                line * 4.,
                                |_: &Workspace, i| format!("message-{i}").into(),
                                move |s: &Workspace, i| {
                                    s.chat
                                        .0
                                        .as_ref()
                                        .unwrap()
                                        .message(i, &kit, &markdown, width, font)
                                },
                            ),
                    );
                }
                if side.disclose {
                    body = body.child(text("Ed can send unsaved text from all tabs, saved versions, closed drafts, GhostText and past chats to OpenAI.").font(kit.ty.ui).color(kit.c.text_muted).w_full().wrap());
                }
                let mut value = side.prompt.cmd.clone();
                let mut caret = side.prompt.prompt_pos();
                if side.focused {
                    let local = side.prompt.japanese_preedit();
                    let preedit = local.as_deref().unwrap_or(marked);
                    value.insert_str(caret, preedit);
                    caret += preedit.len();
                }
                let layout = RowIndex::default().layout(&value, cols);
                let cursor = layout.at(caret);
                // Keep the core prompt's grapheme cursor, conversion menu and IME anchor.
                let mut prompt = col()
                    .key("prompt")
                    .label("Ask Ed")
                    .w_full()
                    .px(8.)
                    .py(5.)
                    .radius(8.)
                    .fill(kit.c.layer_01)
                    .border(1., if side.focused { kit.c.border_focus } else { kit.c.border_muted })
                    .on_press(|s: &mut Workspace, tx: &mut Tx| {
                        if s.composing() {
                            return;
                        }
                        s.chat_focused = true;
                        s.terminal.get_mut().blur();
                        s.changed(tx);
                    });
                let first = cursor.row.saturating_sub(5);
                for i in first..=(first + 5).min(layout.last_row()) {
                    let content = if value.is_empty() {
                        let hint = if !chat.running() {
                            "Ask Ed…  Ctrl+Enter to send"
                        } else if chat.awaiting_reply() {
                            "Thinking…  Ctrl+C to stop"
                        } else {
                            "Streaming…  Ctrl+C to stop"
                        };
                        text(hint).font(kit.ty.ui).color(kit.c.text_muted).pl(3.).truncate()
                    } else {
                        styled(&value, layout.visible_bytes(i, 1), None, theme, font)
                    };
                    let mut line_view = row().h(line).w_full().items_center().child(content);
                    if side.focused && cursor.row == i {
                        line_view = line_view.child(
                            el().size(2., line)
                                .ime_cursor()
                                .fill(caret_color(theme, side.prompt.japanese_enabled()))
                                .absolute(cursor.col as f32 * cell, 0.),
                        );
                    }
                    prompt = prompt.child(line_view);
                }
                body = body.scroll_bar(kit);
                bottom = bottom.px(6.).pb(6.).child(prompt);
            }
        }
        let mut content = col().child(body);
        if !notice.is_empty() {
            content = content.child(label(notice).w_full().px(8.).wrap());
        }
        panel.body(content.child(bottom)).build(kit).fill(kit.c.layer_01)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use rune::Env;
    #[cfg(test)]
    use rune::Key;
    #[cfg(test)]
    use rune::KeyEvent;
    #[cfg(test)]
    use rune::WheelEvent;
    #[cfg(test)]
    use tempfile::tempdir;
    use untitled_core::editor::session::Session;

    use super::*;
    #[cfg(test)]
    use crate::Panel;
    #[cfg(test)]
    use crate::app;
    #[cfg(test)]
    use crate::tests;

    #[test]
    fn copy_buttons_preserve_markdown_and_exclude_the_draft() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let chat = s.chat.0.as_mut().unwrap();
            chat.disclose = false;
            chat.active.thread.messages = vec![
                Message { role: Role::User, content: "**猫**".into() },
                Message { role: Role::Assistant, content: "`犬`\n".into() },
            ];
            chat.insert("unsent");
            chat.save();
            tx.instant();
        });
        for (key, expected) in [
            ("copy-message-0", "**猫**"),
            ("copy-message-1", "`犬`\n"),
            ("copy-chat", "## You\n\n**猫**\n\n## Ed\n\n`犬`\n"),
        ] {
            rt.frame(0.02);
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.02);
            assert_eq!(rt.state.register, [expected]);
        }
    }

    #[test]
    fn long_history_builds_only_the_window_around_the_latest_messages() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let chat = s.chat.0.as_mut().unwrap();
            chat.disclose = false;
            let messages = &mut chat.active.thread.messages;
            messages.resize(500, Message { role: Role::Assistant, content: "reply".into() });
            messages.push(Message { role: Role::User, content: "long line\n".repeat(1000) });
            tx.instant();
        });
        for _ in 0..5 {
            rt.frame(0.02);
        }
        assert!(rt.find("copy-message-500").is_some());
        assert!(rt.find("copy-message-0").is_none());
        assert!(rt.state.chat.0.as_ref().unwrap().replies.borrow().len() < 100);
        assert!(
            rt.elements().iter().filter(|e| e.text.as_deref() == Some("long line")).count() < 100
        );
    }

    #[test]
    fn reader_wheel_preserves_selection_until_keyboard_navigation() {
        let dir = tempdir().unwrap();
        let mut rt = tests::editor("abc");
        rt.update(|s, tx| {
            s.file = dir.path().join("session.sqlite");
            s.toggle(Panel::Ed, tx);
            let chat = s.chat.0.as_mut().unwrap();
            chat.screen = Screen::Read {
                position: 0,
                editor: Box::new(Editor::from_text(
                    (0..40).map(|i| format!("line{i}\n")).collect(),
                )),
            };
            tx.instant();
        });
        rt.frame(0.02);
        for _ in 0..2 {
            rt.wheel_event(WheelEvent::new(0., -11.).at(560., 180.).precise(true));
            rt.frame(0.02);
        }
        let chat = rt.state.chat.0.as_ref().unwrap();
        assert_eq!(chat.scroll_top, Some(1));
        let Screen::Read { editor, .. } = &chat.screen else { panic!() };
        assert_eq!(editor.buffer.head(), 0);
        rt.key(KeyEvent { key: Key::Down, mods: rune::Mods::NONE });
        rt.frame(0.02);
        assert_eq!(rt.state.chat.0.as_ref().unwrap().scroll_top, None);
    }

    #[test]
    fn drafts_follow_tabs_and_restore_the_selected_conversation() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("session.sqlite");
        let mut session = Session::restore(&file).unwrap();
        session.new_scratch();
        let editor = session.active();
        editor.replace(0, 0, "猫と犬");
        editor.set_external_selection(0..3);
        let mut rt = app(session, file, None)
            .headless_runtime((900., 540.), Env { system_dark: false, scale: 1. });
        let s = &mut rt.state;
        s.chat_open();
        let chat = s.chat.0.as_mut().unwrap();
        chat.insert("first");
        chat.quote(s.session.get_mut().active());
        chat.save();
        let first = chat.active.thread.id;
        chat.resume(Thread { document: chat.document.clone(), ..Default::default() });
        chat.insert("second");
        chat.save();
        assert!(!s.chat.can_leave_prompt(first));
        let chat = s.chat.0.as_mut().unwrap();
        chat.resume(chat.store.load(first).unwrap());
        assert!(s.chat.can_leave_prompt(first));
        s.chat.0.as_mut().unwrap().history();
        assert!(!s.chat.can_leave_prompt(first));
        s.session.get_mut().new_scratch();
        s.chat_follow();
        assert!(s.chat.0.as_ref().unwrap().prompt.cmd.is_empty());
        s.session.get_mut().panes.select(0);
        s.chat_follow();
        assert_eq!(s.chat.0.as_ref().unwrap().prompt.cmd, "first\n> 猫\n");
        s.chat = Chat::default();
        s.chat_open();
        assert_eq!(s.chat.0.as_ref().unwrap().prompt.cmd, "second");
    }
}
