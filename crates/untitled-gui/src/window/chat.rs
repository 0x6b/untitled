use super::{
    chat_store::{Store, Thread, ThreadSummary},
    *,
};
use untitled_core::theme::{Theme, highlight_scopes};
use untitled_layout::RowIndex;
use untitled_openai::{Message, Role};

type Spans = Vec<(Range<usize>, usize)>;

enum Screen {
    Compose,
    History {
        threads: Vec<ThreadSummary>,
        selected: usize,
        related: usize,
    },
    Read {
        position: usize,
        editor: Box<Editor>,
        spans: Spans,
    },
}

pub(super) struct Chat {
    pub visible: bool,
    pub marked: Option<Range<usize>>,
    pub prompt: Editor,
    store: Store,
    document: Option<String>,
    selected: HashMap<String, i64>,
    active: Conversation,
    background: HashMap<i64, Conversation>,
    message_spans: Vec<Spans>,
    screen: Screen,
    scroll: ScrollHandle,
}

#[derive(Default)]
struct Conversation {
    thread: Thread,
    request: Option<Task<()>>,
    notice: String,
    unsaved: bool,
}

impl Conversation {
    fn awaiting_reply(&self) -> bool {
        self.thread.messages.last().is_some_and(|m| m.role == Role::User)
    }

    fn persist(&mut self, store: &mut Store) {
        self.unsaved = store.save(&mut self.thread).is_err();
    }
}

impl Chat {
    fn open(path: &Path, document: Option<String>) -> rusqlite::Result<Self> {
        let store = Store::open(path)?;
        let thread = store.latest(document.as_deref())?.unwrap_or_else(|| Thread {
            document: document.clone(),
            ..Default::default()
        });
        let mut chat = Self {
            visible: true,
            marked: None,
            prompt: Editor::default(),
            store,
            document,
            selected: HashMap::new(),
            active: Conversation::default(),
            background: HashMap::new(),
            message_spans: Vec::new(),
            screen: Screen::Compose,
            scroll: ScrollHandle::new(),
        };
        chat.resume(thread);
        Ok(chat)
    }

    fn resume(&mut self, thread: Thread) {
        if self.active.request.is_some() {
            self.background.insert(self.active.thread.id, take(&mut self.active));
        }
        self.active = self.background.remove(&thread.id).unwrap_or_else(|| Conversation {
            thread,
            ..Default::default()
        });
        self.marked = None;
        self.prompt = Editor::default();
        self.prompt.set_mode(Mode::Files);
        self.prompt.rows = 6;
        self.prompt.cmd.clone_from(&self.active.thread.draft);
        self.message_spans.clear();
        self.screen = Screen::Compose;
        self.scroll.scroll_to_bottom();
    }

    fn follow(&mut self, document: Option<&str>) -> bool {
        if self.document.as_deref() == document {
            return true;
        }
        if !self.flush() {
            return false;
        }
        // An explicitly opened conversation from another document is temporary.
        if let Some(id) = &self.document && self.active.thread.document.as_ref() == Some(id) {
            self.selected.insert(id.clone(), self.active.thread.id);
        }
        let thread = match document.and_then(|id| self.selected.get(id)) {
            Some(0) => Ok(None),
            Some(&id) => self.store.load(id).map(Some),
            None => self.store.latest(document),
        };
        let Ok(thread) = thread else { return false };
        self.document = document.map(str::to_owned);
        self.resume(thread.unwrap_or_else(|| Thread {
            document: self.document.clone(),
            ..Default::default()
        }));
        true
    }

    pub fn hide(&mut self) {
        self.visible = false;
    }

    pub fn composing(&self) -> bool {
        matches!(self.screen, Screen::Compose)
    }

    fn persist(&mut self) {
        self.active.persist(&mut self.store);
    }

    pub fn flush(&mut self) -> bool {
        if self.active.unsaved {
            self.persist();
        }
        for chat in self.background.values_mut().filter(|chat| chat.unsaved) {
            chat.persist(&mut self.store);
        }
        !self.active.unsaved && !self.background.values().any(|chat| chat.unsaved)
    }

    pub fn save_draft(&mut self) {
        if self.active.thread.draft != self.prompt.cmd {
            self.active.thread.draft.clone_from(&self.prompt.cmd);
            self.persist();
        }
    }

    fn history(&mut self, document: Option<&str>) {
        let Ok(mut threads) = self.store.summaries() else {
            self.active.notice = "Cannot read conversations".into();
            return;
        };
        let related = |t: &ThreadSummary| document.is_some() && t.document.as_deref() == document;
        threads.sort_by_key(|t| !related(t));
        let related = threads.iter().take_while(|t| related(t)).count();
        self.screen = Screen::History {
            threads,
            selected: 0,
            related,
        };
    }

    fn insert(&mut self, text: &str) {
        let pos = self.prompt.prompt_pos();
        self.prompt.prompt_replace(pos..pos, text);
    }

    fn quote(&mut self, editor: &Editor) {
        let selected = &editor.buffer.text()[editor.external_selection()];
        if selected.is_empty() {
            self.active.notice = "Select text in the editor first".into();
            return;
        }
        let mut quote = String::new();
        if !self.prompt.cmd[..self.prompt.prompt_pos()].ends_with('\n')
            && self.prompt.prompt_pos() != 0
        {
            quote.push('\n');
        }
        for line in selected.lines() {
            quote.push_str("> ");
            quote.push_str(line);
            quote.push('\n');
        }
        self.insert(&quote);
    }

    // Freeze the message while navigating so streaming cannot move the selection.
    fn read(&mut self, position: usize) {
        let Some(Message { content: text, .. }) = self.active.thread.messages.get(position) else {
            return;
        };
        let editor = Box::new(Editor::from_text(text.clone()));
        let spans = highlight_scopes(text, 0..text.len());
        self.screen = Screen::Read {
            position,
            editor,
            spans,
        };
    }

    fn send(&mut self, cx: &mut Context<Workspace>) {
        if self.active.request.is_some() {
            return;
        }
        if !self.prompt.cmd.trim().is_empty() {
            self.active.thread.messages.push(Message {
                role: Role::User,
                content: take(&mut self.active.thread.draft),
            });
            self.prompt.prompt_replace(0..self.prompt.cmd.len(), "");
            self.persist();
        }
        if self.active.unsaved || !self.active.awaiting_reply() {
            return;
        }
        self.active.notice.clear();
        self.scroll.scroll_to_bottom();
        let messages = self.active.thread.messages.clone();
        let id = self.active.thread.id;
        let (tx, rx) = unbounded();
        let worker = cx.background_executor().spawn(async move {
            untitled_openai::chat(&messages, serde_json::json!([]), |_, _| unreachable!(), |text| tx.try_send(text.to_owned()).is_ok())
        });
        self.active.request = Some(cx.spawn(async move |view, cx| {
            while let Ok(mut chunk) = rx.recv().await {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                while let Ok(text) = rx.try_recv() {
                    chunk.push_str(&text);
                }
                if view
                    .update(cx, |v, cx| {
                        let panel = v.sidebar.chat.as_mut().unwrap();
                        let chat = panel.background.get_mut(&id).unwrap_or(&mut panel.active);
                        if chat.awaiting_reply() {
                            chat.thread.messages.push(Message {
                                role: Role::Assistant,
                                content: String::new(),
                            });
                        }
                        chat.thread.messages.last_mut().unwrap().content.push_str(&chunk);
                        chat.persist(&mut panel.store);
                        if panel.active.thread.id == id {
                            panel.message_spans.truncate(panel.active.thread.messages.len() - 1);
                            if panel.composing() {
                                panel.scroll.scroll_to_bottom();
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let result = worker.await;
            let _ = view.update(cx, |v, cx| {
                let panel = v.sidebar.chat.as_mut().unwrap();
                let chat = panel.background.get_mut(&id).unwrap_or(&mut panel.active);
                chat.request = None;
                if let Err(error) = result {
                    chat.notice = error;
                }
                v.changed(cx);
            });
        }));
    }
}

impl Workspace {
    pub(super) fn chat_focused(&self, w: &Window) -> bool {
        self.sidebar.chat.as_ref().is_some_and(|c| c.visible) && self.sidebar.focus.is_focused(w)
    }

    pub(super) fn toggle_chat(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.composition.is_active()
            || self
                .sidebar.browser
                .as_ref()
                .is_some_and(|b| b.marked.is_some())
            || self.terminal.composing()
        {
            return;
        }
        if self.chat_focused(w) {
            let chat = self.sidebar.chat.as_mut().unwrap();
            if chat.marked.is_some() {
                return;
            }
            chat.hide();
            self.handle.focus(w);
        } else {
            if self.sidebar.chat.is_none() {
                let document = self
                    .session
                    .active()
                    .persistent_document_id()
                    .map(str::to_owned);
                match Chat::open(&self.file.with_file_name("chat.sqlite"), document) {
                    Ok(chat) => self.sidebar.chat = Some(chat),
                    Err(_) => {
                        self.session.active().msg = "Cannot open chat.sqlite".into();
                        cx.notify();
                        return;
                    }
                }
            }
            self.sidebar.browser = None;
            self.terminal.blur();
            self.sidebar.chat.as_mut().unwrap().visible = true;
            self.sidebar.focus.focus(w);
        }
        cx.notify();
    }

    pub(super) fn chat_key(
        &mut self,
        ev: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use KeyModifiers as M;
        let chat = self.sidebar.chat.as_mut().unwrap();
        if !chat.follow(self.session.active().persistent_document_id()) {
            self.handle.focus(w);
            return true;
        }
        if chat.marked.is_some() {
            return false;
        }
        let key = &ev.keystroke;
        let (code, mods) = japanese_keystroke(key);
        cx.notify();
        if chat.composing()
            && ((ev.is_held && matches!(code, KeyCode::F(2 | 13 | 14)))
                || chat.prompt.japanese_key(code, mods))
        {
            chat.save_draft();
            return true;
        }
        chat.active.notice.clear();
        if mods == M::CONTROL && key.key == "c" && chat.active.request.take().is_some() {
            chat.active.notice = "Stopped".into();
            return true;
        }
        if mods == M::CONTROL && matches!(key.key.as_str(), "l" | "n") {
            if chat.active.request.is_some() {
                chat.active.notice = "Reply in progress".into();
                return true;
            }
            if !chat.flush() {
                return true;
            }
            let document = self.session.active().persistent_document_id();
            if key.key == "n" {
                chat.resume(Thread {
                    document: document.map(str::to_owned),
                    ..Default::default()
                });
            } else {
                chat.history(document);
            }
            return true;
        }
        match &mut chat.screen {
            Screen::History {
                threads, selected, ..
            } => match key.key.as_str() {
                "j" | "down" if *selected + 1 < threads.len() => *selected += 1,
                "k" | "up" => *selected = selected.saturating_sub(1),
                "enter" if !threads.is_empty() => match chat.store.load(threads[*selected].id) {
                    Ok(thread) => chat.resume(thread),
                    Err(_) => chat.active.notice = "Cannot read conversation".into(),
                },
                "escape" => {
                    chat.screen = Screen::Compose;
                    chat.scroll.scroll_to_bottom();
                }
                _ => (),
            },
            Screen::Read {
                position, editor, ..
            } => match key.key.as_str() {
                "escape" | "tab" => {
                    chat.screen = Screen::Compose;
                    chat.scroll.scroll_to_bottom();
                }
                "[" if *position > 0 => {
                    let prev = *position - 1;
                    chat.read(prev);
                }
                "]" => {
                    let next = *position + 1;
                    chat.read(next);
                }
                "y" => {
                    let text = if key.modifiers.shift {
                        editor.buffer.text()
                    } else {
                        &editor.buffer.text()[editor.buffer.primary_range()]
                    };
                    if !text.is_empty() {
                        self.register = vec![text.to_owned()];
                        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
                        chat.active.notice = "Copied".into();
                    }
                }
                "h" | "j" | "k" | "l" | "w" | "b" | "e" | "v" | "x" | "g" | ";" | "left"
                | "right" | "up" | "down"
                    if mods.is_empty() =>
                {
                    editor.key_with_register(code, &mut Vec::new());
                }
                _ => (),
            },
            Screen::Compose => {
                match (key.key.as_str(), mods) {
                    ("escape", _) => self.handle.focus(w),
                    ("tab", _) => chat.read(chat.active.thread.messages.len().saturating_sub(1)),
                    ("enter", M::CONTROL) => {
                        if !ev.is_held {
                            chat.send(cx);
                        }
                    }
                    ("enter", M::NONE | M::SHIFT) => chat.insert("\n"),
                    ("up" | "down", M::NONE) => {
                        let layout =
                            RowIndex::default().layout(&chat.prompt.cmd, chat.prompt.wrap_cols);
                        let cursor = layout.at(chat.prompt.prompt_pos());
                        let row = if key.key == "up" {
                            cursor.row.saturating_sub(1)
                        } else {
                            (cursor.row + 1).min(layout.last_row())
                        };
                        let dest = layout.at_col(row, cursor.col).at;
                        chat.prompt.prompt_replace(dest..dest, "");
                    }
                    ("q", M::CONTROL) => chat.quote(self.session.active()),
                    ("v", M::CONTROL | M::SUPER) => {
                        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                            chat.insert(&text);
                        }
                    }
                    ("c", M::CONTROL) => (),
                    _ if chat.prompt.prompt_key(code, mods) => (),
                    _ => return false,
                }
                chat.save_draft();
            }
        }
        true
    }
}

fn styled_row(
    text: &str,
    line: Range<usize>,
    spans: &[(Range<usize>, usize)],
    theme: &Theme,
    selection: Option<Range<usize>>,
) -> StyledText {
    let offset = line.start;
    let mut value = text[line].trim_end_matches(['\r', '\n']).to_owned();
    let end = offset + value.len();
    // Reserve a cell for a selected newline, but not at a soft wrap.
    if selection.is_some() && (end == text.len() || text[end..].starts_with(['\r', '\n'])) {
        value.push(' ');
    }
    let row = offset..offset + value.len();
    StyledText::new(value).with_highlights(row_highlights(row, spans, theme, selection))
}

fn row_highlights<'a>(
    row: Range<usize>,
    spans: &'a [(Range<usize>, usize)],
    theme: &'a Theme,
    selection: Option<Range<usize>>,
) -> impl Iterator<Item = (Range<usize>, HighlightStyle)> + 'a {
    let offset = row.start;
    let syntax = |part: Range<usize>| {
        let first = spans.partition_point(|(r, _)| r.end <= part.start);
        markdown::highlights(&spans[first..], theme)
            .take_while(move |(r, _)| part.start < part.end && r.start < part.end)
            .map(move |(r, style)| {
                (
                    r.start.max(part.start) - offset..r.end.min(part.end) - offset,
                    style,
                )
            })
    };
    // GPUI expects sorted, non-overlapping runs. Selection takes precedence over syntax.
    let range = selection.unwrap_or(row.end..row.end);
    let start = range.start.clamp(offset, row.end);
    let stop = range.end.clamp(offset, row.end);
    let style = theme["ui.selection.primary"];
    let selected = (start < stop).then_some((
        start - offset..stop - offset,
        HighlightStyle {
            color: Some(rgb(style.fg.unwrap()).into()),
            background_color: Some(rgb(style.bg.unwrap()).into()),
            ..Default::default()
        },
    ));
    syntax(offset..start)
        .chain(selected)
        .chain(syntax(stop..row.end))
}

impl Chat {
    pub fn panel(
        &mut self,
        focus: &FocusHandle,
        (editor, _review): (&Editor, Option<&Review>),
        (width, cell): (f32, f32),
        theme: &Theme,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Stateful<Div> {
        if !self.follow(editor.persistent_document_id()) {
            return div().id("chat").w(px(width)).p_3().child("Cannot switch conversations. Check chat.sqlite.");
        }
        let chat = &self.active;
        let focused = focus.is_focused(w);
        let chrome = theme["ui.statusline.inactive"];
        let selected = theme["ui.menu.selected"];
        let border = rgb(theme["ui.window"].fg.unwrap());
        let cols = ((width - 32.) / cell).floor().max(4.) as usize;
        let row = || div().px(px(14.)).flex_none().truncate();
        let label = || row().font_weight(FontWeight::BOLD).mt_3().mb_1();
        let mut body = div()
            .id("chat-scroll")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .pb_3();
        let mut bottom = div().flex_none();
        let mut counter = None;
        match &mut self.screen {
            Screen::History {
                threads,
                selected: current,
                related,
            } => {
                if threads.is_empty() {
                    body = body.child(row().mt_3().child("No conversations yet"));
                }
                let mut rows = 0;
                for (i, thread) in threads.iter().enumerate() {
                    if i == 0 || i == *related {
                        body = body.child(label().child(if i < *related {
                            "This document"
                        } else {
                            "Other conversations"
                        }));
                        rows += 1;
                    }
                    if i == *current {
                        self.scroll.scroll_to_item(rows);
                    }
                    body = body.child(
                        row()
                            .py_1()
                            .when(i == *current, |d| {
                                d.bg(rgb(selected.bg.unwrap()))
                                    .text_color(rgb(selected.fg.unwrap()))
                            })
                            .child(format!(
                                "{}{}",
                                if thread.has_draft { "• " } else { "" },
                                thread.title
                            )),
                    );
                    rows += 1;
                }
            }
            Screen::Read {
                position,
                editor,
                spans,
            } => {
                counter = Some(format!("{}/{}", *position + 1, chat.thread.messages.len()));
                editor.wrap_cols = cols;
                let text = editor.buffer.text();
                let layout = editor.buffer.layout(cols);
                let range = editor.buffer.primary_range();
                self.scroll
                    .scroll_to_item(layout.at(editor.buffer.head()).row);
                for i in 0..=layout.last_row() {
                    body = body.child(row().child(styled_row(
                        text,
                        layout.visible_bytes(i, 1),
                        spans,
                        theme,
                        Some(range.clone()),
                    )));
                }
            }
            Screen::Compose => {
                self.prompt.wrap_cols = cols;
                bottom = bottom.border_t_1().border_color(border).py_1();
                if chat.thread.messages.is_empty() {
                    body = body.child(label().child("New conversation"))
                        .child(div().px(px(14.)).child("Only this conversation is sent to OpenAI. Editor text is never attached automatically."));
                }
                for (i, message) in chat.thread.messages.iter().enumerate() {
                    let text = &message.content;
                    if i == self.message_spans.len() {
                        self.message_spans
                            .push(highlight_scopes(text, 0..text.len()));
                    }
                    let spans = &self.message_spans[i];
                    body = body.child(label().child(match message.role {
                        Role::User => "You",
                        Role::Assistant => "OpenAI",
                    }));
                    let layout = RowIndex::default().layout(text, cols);
                    for i in 0..=layout.last_row() {
                        body = body.child(row().child(styled_row(
                            text,
                            layout.visible_bytes(i, 1),
                            spans,
                            theme,
                            None,
                        )));
                    }
                }
                if chat.request.is_some() {
                    body = body.child(row().child("…"));
                }
                let value = if focused {
                    self.prompt.command_line().replacen("Files: ", "", 1)
                } else {
                    self.prompt.cmd.clone()
                };
                let layout = RowIndex::default().layout(&value, cols);
                let caret = self.prompt.prompt_pos()
                    + value
                        .len()
                        .saturating_sub(self.prompt.cmd.len() + '▏'.len_utf8());
                let cursor = layout.at(caret).row;
                let first = cursor.saturating_sub(5);
                let spans = highlight_scopes(&value, 0..value.len());
                for i in first..=(first + 5).min(layout.last_row()) {
                    bottom = bottom.child(row().min_h_5().child(styled_row(
                        &value,
                        layout.visible_bytes(i, 1),
                        &spans,
                        theme,
                        None,
                    )));
                }
                if focused {
                    for candidate in self.prompt.menu_rows(5, true) {
                        bottom = bottom.child(
                            row()
                                .when(candidate.selected, |d| {
                                    d.bg(rgb(selected.bg.unwrap()))
                                        .text_color(rgb(selected.fg.unwrap()))
                                })
                                .child(candidate.label.into_owned()),
                        );
                    }
                    let view = cx.entity();
                    let focus = focus.clone();
                    bottom = bottom.relative().child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), w, cx| {
                                w.handle_input(&focus, ElementInputHandler::new(bounds, view), cx);
                            },
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    );
                }
            }
        }
        let notice = if chat.unsaved {
            "Chat not saved"
        } else {
            &chat.notice
        };
        div()
            .id("chat")
            .track_focus(focus)
            .flex()
            .flex_col()
            .flex_none()
            .w(px(width))
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(chrome.bg.unwrap()))
            .text_color(rgb(chrome.fg.unwrap()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, w, cx| {
                    if !v.composition.is_active() {
                        v.sidebar.focus.focus(w);
                        cx.notify();
                    }
                }),
            )
            .child(body)
            .when(counter.is_some() || !notice.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_none()
                        .px_3()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(notice.to_owned()))
                        .children(counter),
                )
            })
            .child(bottom)
    }
}

#[cfg(test)]
mod tests {
    use super::{Chat, Editor, Screen, Thread, highlight_scopes, row_highlights};
    use untitled_core::theme::Appearance;

    #[test]
    fn selection_splits_wrapped_inline_code_at_utf8_boundaries() {
        let text = "`春夏秋冬雪`";
        let spans = highlight_scopes(text, 0..text.len());
        for theme in [
            Appearance::Light.theme(false),
            Appearance::Dark.theme(false),
        ] {
            let runs: Vec<_> = row_highlights(4..13, &spans, theme, Some(7..10)).collect();
            let parts: Vec<_> = runs.iter().map(|(r, _)| &text[4..13][r.clone()]).collect();
            assert_eq!(parts, ["夏", "秋", "冬"]);
            let code = theme["markup.raw"].fg.unwrap();
            assert_eq!(runs[0].1.color, Some(gpui::rgb(code).into()));
            assert_eq!(runs[2].1, runs[0].1);
            let selected = theme["ui.selection.primary"];
            assert_eq!(
                runs[1].1.background_color,
                Some(gpui::rgb(selected.bg.unwrap()).into())
            );
            assert_eq!(
                runs[1].1.color,
                Some(gpui::rgb(selected.fg.unwrap()).into())
            );
        }
    }

    #[test]
    fn returning_to_a_tab_restores_the_selected_thread_even_if_older() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.sqlite");
        let mut chat = Chat::open(&path, Some("a".into())).unwrap();
        chat.insert("first");
        chat.save_draft();
        let first = chat.active.thread.id;
        chat.resume(Thread { document: Some("a".into()), ..Default::default() });
        chat.insert("second");
        chat.save_draft();
        chat.resume(chat.store.load(first).unwrap());
        assert!(chat.follow(Some("b")));
        assert!(chat.prompt.cmd.is_empty());
        chat.insert("other");
        chat.save_draft();
        assert!(chat.follow(Some("a")));
        assert_eq!(chat.prompt.cmd, "first");
        drop(chat);
        let chat = Chat::open(&path, Some("a".into())).unwrap();
        assert_eq!(chat.prompt.cmd, "second");
    }

    #[test]
    fn quote_only_the_selection_and_restore_the_unsent_draft() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.sqlite");
        let mut editor = Editor::from_text("before雨\n駅after".into());
        let mut chat = Chat::open(&path, Some("scratch".into())).unwrap();
        chat.quote(&editor);
        assert!(chat.prompt.cmd.is_empty());
        editor.set_external_selection(6..13);
        chat.quote(&editor);
        chat.insert("短く");
        chat.save_draft();
        drop(chat);

        let mut chat = Chat::open(&path, Some("other".into())).unwrap();
        assert!(chat.prompt.cmd.is_empty());
        assert!(chat.follow(Some("scratch")));
        assert_eq!(chat.prompt.cmd, "> 雨\n> 駅\n短く");
        assert!(chat.active.thread.messages.is_empty());
        assert!(chat.follow(Some("other")));
        chat.insert("newer");
        chat.save_draft();
        assert!(chat.follow(Some("scratch")));
        assert_eq!(chat.prompt.cmd, "> 雨\n> 駅\n短く");
        chat.history(Some("scratch"));
        let Screen::History {
            threads, related, ..
        } = chat.screen
        else {
            panic!()
        };
        assert_eq!(related, 1);
        assert_eq!(threads[0].document.as_deref(), Some("scratch"));
        assert_eq!(threads[0].title, "短く");
        assert_eq!(threads[1].title, "newer");
    }
}
