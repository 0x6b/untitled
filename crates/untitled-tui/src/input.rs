#[cfg(test)]
use std::env::current_dir;
#[cfg(test)]
use std::io::sink;
use std::{
    collections::HashSet,
    env::var_os,
    io::{Error, Result, Write},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use crossterm::{
    event::{
        Event, KeyCode, KeyEventKind, KeyModifiers, ModifierKeyCode, MouseButton, MouseEventKind,
    },
    execute,
};
use untitled_core::{
    editor::{
        DocumentId,
        named::{ClipboardRequest, Outcome},
        session::Session,
    },
    watch::sync_on_focus,
};
use untitled_host::{clipboard::RichClipboard, runtime_log::failure};
use untitled_presentation::TabOrder;

use crate::{checkpoint::Checkpoint, render::Frame};

pub(crate) enum Action {
    None,
    CloseTabs(HashSet<DocumentId>),
    Command(Outcome),
}

type Click = ((usize, usize, u16, u16), Instant, usize);

#[derive(Default)]
pub(crate) struct Input {
    pub(crate) tab_order: TabOrder,
    confirm_close: Option<HashSet<DocumentId>>,
    last_click: Option<Click>,
    shift_tap: Option<ModifierKeyCode>,
    shifts_held: [bool; 2],
    register: Vec<String>,
    rich_clipboard: RichClipboard,
}

impl Input {
    pub(crate) fn handle(
        &mut self,
        event: Event,
        session: &mut Session,
        frame: Frame,
        out: &mut impl Write,
        checkpoint: &mut Checkpoint,
    ) -> Action {
        let Self {
            tab_order,
            confirm_close,
            last_click,
            shift_tap,
            shifts_held,
            register,
            rich_clipboard,
        } = self;
        if let Event::Key(key) = &event
            && let KeyCode::Modifier(
                code @ (ModifierKeyCode::LeftShift | ModifierKeyCode::RightShift),
            ) = key.code
        {
            // Crossterm sets SHIFT on both press and release of either Shift key.
            let side = usize::from(code == ModifierKeyCode::RightShift);
            match key.kind {
                KeyEventKind::Press => {
                    *shift_tap = (key.modifiers == KeyModifiers::SHIFT
                        && *shifts_held == [false; 2])
                        .then_some(code);
                    shifts_held[side] = true;
                }
                KeyEventKind::Release => {
                    shifts_held[side] = false;
                    let tap = shift_tap.take() == Some(code);
                    let editor = session.active();
                    if *shifts_held == [false; 2]
                        && (editor.japanese_shift_released()
                            || tap && editor.japanese_key(key.code, KeyModifiers::NONE))
                    {
                        checkpoint.schedule();
                    }
                }
                _ => *shift_tap = None,
            }
            return Action::None;
        }
        if !matches!(&event, Event::Key(key) if key.kind == KeyEventKind::Release) {
            *shift_tap = None;
        }
        if matches!(&event, Event::Key(key) if matches!(key.code, KeyCode::Modifier(_))) {
            return Action::None;
        }
        if let Some(targets) = confirm_close.take() {
            if matches!(&event, Event::Key(key) if key.kind == KeyEventKind::Release)
                || matches!(event, Event::Resize(..))
            {
                *confirm_close = Some(targets);
                return Action::None;
            }
            session.active().msg.clear();
            if matches!(&event, Event::Key(key) if key.kind == KeyEventKind::Press
                && key.code == KeyCode::Char('y') && key.modifiers.is_empty())
            {
                return Action::CloseTabs(targets);
            }
            if !matches!(event, Event::FocusLost | Event::FocusGained) {
                return Action::None;
            }
        }
        if let Event::Mouse(m) = event {
            if session.tabs.is_empty() {
                return Action::None;
            }
            let Frame { tab_hits, text_rects, .. } = frame;
            if m.row == 0 {
                *last_click = None;
                session.active().release_text(false);
                let current = session.panes.active();
                let clicked = || {
                    tab_hits
                        .iter()
                        .find(|(cols, _)| cols.contains(&usize::from(m.column)))
                        .map(|(_, i)| *i)
                };
                let target = match m.kind {
                    MouseEventKind::ScrollUp => tab_order.wheel_target(session, 1),
                    MouseEventKind::ScrollDown => tab_order.wheel_target(session, -1),
                    MouseEventKind::Down(MouseButton::Left) => clicked().unwrap_or(current),
                    MouseEventKind::Down(MouseButton::Middle) => {
                        return clicked().map_or(Action::None, |i| {
                            Action::CloseTabs(HashSet::from([session.tabs[i]
                                .buffer
                                .document_id()
                                .clone()]))
                        });
                    }
                    _ => return Action::None,
                };
                if target != current {
                    session.panes.select(target);
                }
                checkpoint.schedule();
                return Action::None;
            }
            for (p, rect) in text_rects.into_iter().enumerate() {
                let Some(rect) = rect else { continue };
                if !rect.contains(m.column, m.row) {
                    continue;
                }
                let Some(&tab) = session.panes.tabs().get(p) else { continue };
                if !session.tabs[tab].mode().is_editing() {
                    break;
                }
                if m.kind == MouseEventKind::Down(MouseButton::Left) && p != session.panes.focus() {
                    session.active().cancel_japanese();
                }
                let ed = &mut session.tabs[tab];
                let row = usize::from(m.row - rect.rows.start);
                let col = usize::from(m.column - rect.cols.start)
                    .saturating_sub(rect.cols.len().saturating_sub(ed.wrap_cols));
                match m.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        session.panes.focus_on(p);
                        let now = Instant::now();
                        let cell = (p, tab, m.row, m.column);
                        let count = last_click
                            .filter(|&(prev, time, _)| {
                                prev == cell && now - time <= Duration::from_millis(400)
                            })
                            .map_or(1, |(_, _, n)| n % 3 + 1);
                        *last_click = Some((cell, now, count));
                        let (row, col) = if let Some(hits) = rect.hits {
                            let byte = hits[row]
                                .iter()
                                .take_while(|(x, _)| *x <= col)
                                .last()
                                .map_or(ed.buffer.text().len(), |&(_, byte)| byte);
                            let layout = ed.buffer.layout(ed.wrap_cols);
                            let cell = layout.at(byte);
                            (cell.row.saturating_sub(ed.top), cell.col)
                        } else {
                            (row, col)
                        };
                        ed.press_text(row, col, count);
                    }
                    MouseEventKind::Drag(MouseButton::Left) if p == session.panes.focus() => {
                        *last_click = None;
                        ed.drag_text(row, col);
                    }
                    MouseEventKind::Up(MouseButton::Left) if p == session.panes.focus() => {
                        ed.release_text(true);
                    }
                    MouseEventKind::ScrollUp => ed.scroll_rows(-3, 0),
                    MouseEventKind::ScrollDown => ed.scroll_rows(3, 0),
                    _ => break,
                }
                checkpoint.schedule();
                break;
            }
            if m.kind == MouseEventKind::Up(MouseButton::Left) {
                session.active().release_text(false);
            }
            return Action::None;
        }
        *last_click = None;
        if matches!(event, Event::FocusLost | Event::FocusGained) {
            *shifts_held = [false; 2];
            let result = sync_on_focus(session, None, event == Event::FocusLost, failure);
            if result.changed || result.failed {
                checkpoint.schedule();
            }
            return Action::None;
        }
        if matches!(event, Event::Paste(_) | Event::Key(_)) {
            checkpoint.schedule();
        }
        if let Event::Key(key) = event
            && key.kind != KeyEventKind::Release
        {
            let mut ime_mods = key.modifiers;
            // For Kitty alternate key codes, Crossterm substitutes the shifted character and
            // removes SHIFT. Recover it for IME letters from the separate modifier key events.
            if *shifts_held != [false; 2]
                && ime_mods.is_empty()
                && matches!(key.code, KeyCode::Char(c) if c.is_ascii_uppercase())
            {
                ime_mods = KeyModifiers::SHIFT;
            }
            if !ime_mods.contains(KeyModifiers::SHIFT) {
                *shifts_held = [false; 2];
            }
            if (key.kind == KeyEventKind::Press || !matches!(key.code, KeyCode::F(2 | 13 | 14)))
                && session.japanese_key(key.code, ime_mods)
            {
                return Action::None;
            }
            let mods = session.active().editing_modifiers(key.code, key.modifiers);
            if let Some(outcome) = session.workspace_key(key.code, mods).or_else(|| {
                session.editor_key(key.code, mods, register, |request| {
                    clipboard(out, rich_clipboard, request)
                })
            }) {
                if let Outcome::CycleTab { forward, count } = outcome {
                    session.panes.select(tab_order.cycle_target(session, forward, count));
                    return Action::None;
                }
                if let Outcome::Tab(command, index) = outcome {
                    if let Some(targets) = tab_order.command(session, command, index) {
                        if targets.unsaved == 0 {
                            return Action::CloseTabs(targets.documents);
                        }
                        session.active().msg =
                            format!("Discard edits? [y/N] ({} unsaved)", targets.unsaved);
                        *confirm_close = Some(targets.documents);
                    }
                    return Action::None;
                }
                return Action::Command(outcome);
            }
            session.active().key_with_register(key.code, register);
        } else if let Event::Paste(s) = event
            && (!session.tabs.is_empty() || !session.active().mode().is_editing())
        {
            session.active().clipboard_paste(s);
        }
        Action::None
    }
}

fn clipboard(
    out: &mut impl Write,
    rich: &mut RichClipboard,
    request: ClipboardRequest,
) -> Result<String> {
    let plain = matches!(request, ClipboardRequest::WriteText(_));
    match request {
        ClipboardRequest::Write(text) | ClipboardRequest::WriteText(text) => {
            // Over SSH, OSC 52 targets the local terminal, not the remote desktop.
            if var_os("SSH_CONNECTION").is_some()
                || (if plain { rich.copy_text(&text) } else { rich.copy(&text) }).is_err()
            {
                execute!(out, crossterm::clipboard::CopyToClipboard::to_clipboard_from(text))?;
            }
            return Ok(String::new());
        }
        ClipboardRequest::ReadMarkdown if var_os("SSH_CONNECTION").is_some() => {
            return Err(Error::other("Use terminal paste over SSH"));
        }
        ClipboardRequest::ReadMarkdown => return rich.markdown(),
        ClipboardRequest::ReadText => (),
    }
    let commands: &[&[&str]] = if cfg!(windows) || var_os("WSL_INTEROP").is_some() {
        &[&[
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); [Console]::Write((Get-Clipboard -Raw))",
        ]]
    } else if cfg!(target_os = "macos") {
        &[&["pbpaste"]]
    } else {
        &[
            &["wl-paste", "--no-newline"],
            &["xclip", "-selection", "clipboard", "-out"],
            &["xsel", "--clipboard", "--output"],
        ]
    };
    for cmd in commands {
        if let Ok(out) = Command::new(cmd[0]).args(&cmd[1..]).stdin(Stdio::null()).output()
            && out.status.success()
        {
            return String::from_utf8(out.stdout).map_err(Error::other);
        }
    }
    Err(Error::other("Cannot read system clipboard"))
}

#[test]
fn empty_project_ignores_tab_shortcuts_and_accepts_manual_scratch() {
    use crossterm::event::{KeyCode::*, KeyEvent};

    let mut session = Session::default();
    session.open_folder(&current_dir().unwrap()).unwrap();
    let mut input = Input::default();
    let mut checkpoint = Checkpoint::new();
    for (key, mods) in [
        (Char('i'), KeyModifiers::NONE),
        (Tab, KeyModifiers::CONTROL),
        (Char('1'), KeyModifiers::CONTROL),
        (Char(' '), KeyModifiers::NONE),
        (Char('N'), KeyModifiers::SHIFT),
    ] {
        assert!(session.tabs.is_empty());
        input.handle(
            Event::Key(KeyEvent::new(key, mods)),
            &mut session,
            Frame {
                tab_hits: Vec::new(),
                text_rects: [None, None],
                clock_deadline: None,
            },
            &mut sink(),
            &mut checkpoint,
        );
    }
    assert_eq!(session.tabs.len(), 1);
    assert!(session.project_root().is_some());
    assert_eq!(session.active().title(), "[scratch]");
}

#[test]
fn tab_wheel_cycles_in_display_order_even_past_clipped_tabs() {
    use crossterm::event::MouseEvent;

    let mut input = Input::default();
    let mut session = Session::default();
    let mut checkpoint = Checkpoint::new();
    for _ in 0..3 {
        session.new_scratch();
    }
    input.tab_order.reorder(&session, 0, 1);
    for (kind, expected) in [
        (MouseEventKind::ScrollDown, 1),
        (MouseEventKind::ScrollDown, 0),
        (MouseEventKind::ScrollUp, 1),
        (MouseEventKind::ScrollUp, 2),
    ] {
        let tab_hits = vec![(0..5, session.panes.active())];
        input.handle(
            Event::Mouse(MouseEvent {
                kind,
                column: 1,
                row: 0,
                modifiers: KeyModifiers::NONE,
            }),
            &mut session,
            Frame {
                tab_hits,
                text_rects: [None, None],
                clock_deadline: None,
            },
            &mut sink(),
            &mut checkpoint,
        );
        assert_eq!(session.panes.active(), expected);
    }
}

#[test]
fn enter_outdents_only_blank_lines_unless_shift_is_held() {
    use crossterm::event::{KeyCode::*, KeyEvent};

    let mut input = Input::default();
    let mut session = Session::default();
    session.new_scratch();
    let mut checkpoint = Checkpoint::new();
    for (key, mods, expected) in [
        (Tab, KeyModifiers::NONE, "\t"),
        (Char(' '), KeyModifiers::NONE, "\t "),
        (Char(' '), KeyModifiers::NONE, "\t  "),
        (Char('a'), KeyModifiers::NONE, "\t  a"),
        (Enter, KeyModifiers::NONE, "\t  a\n\t  "),
        (Enter, KeyModifiers::SHIFT, "\t  a\n\t  \n\t  "),
        (Enter, KeyModifiers::NONE, "\t  a\n\t  \n\t"),
        (Enter, KeyModifiers::NONE, "\t  a\n\t  \n"),
        (Enter, KeyModifiers::NONE, "\t  a\n\t  \n\n"),
    ] {
        input.handle(
            Event::Key(KeyEvent::new(key, mods)),
            &mut session,
            Frame {
                tab_hits: Vec::new(),
                text_rects: [None, None],
                clock_deadline: None,
            },
            &mut sink(),
            &mut checkpoint,
        );
        assert_eq!(session.active().buffer.text(), expected);
        assert_eq!(session.active().buffer.head(), expected.len());
    }
}

#[test]
fn commands_work_without_modified_keys_and_only_plain_y_discards() {
    use crossterm::event::KeyEvent;
    use untitled_core::editor::named::WorkspaceCommand;

    let mut input = Input::default();
    let mut session = Session::default();
    let mut checkpoint = Checkpoint::new();
    for _ in 0..3 {
        session.add(None).unwrap();
    }
    session.active().replace(0, 0, "draft");
    session.run_workspace(WorkspaceCommand::Vsplit);
    session.panes.select(1);
    let mut press = |session: &mut Session, code, mods| {
        input.handle(
            Event::Key(KeyEvent::new(code, mods)),
            session,
            Frame {
                tab_hits: Vec::new(),
                text_rects: [None, None],
                clock_deadline: None,
            },
            &mut sink(),
            &mut checkpoint,
        )
    };
    for (keys, expected) in [
        (":move-tab 1", 1),
        ("gn", 0),
        ("gp", 1),
        ("gp", 2),
        ("gn", 1),
        ("3gn", 1),
        ("2gn", 2),
        ("2gp", 1),
        ("4gn", 0),
        (":goto-previous-buffer", 1),
        (":goto-next-buffer", 0),
        (":select-tab 4", 0),
        (":select-tab 1", 1),
    ] {
        for c in keys.chars() {
            press(&mut session, KeyCode::Char(c), KeyModifiers::NONE);
        }
        if keys.starts_with(':') {
            press(&mut session, KeyCode::Enter, KeyModifiers::NONE);
        }
        assert_eq!(session.panes.tabs(), &[2, expected], "{keys}");
    }
    for mods in [KeyModifiers::CONTROL, KeyModifiers::NONE] {
        for c in ":close-other-tabs".chars() {
            press(&mut session, KeyCode::Char(c), KeyModifiers::NONE);
        }
        assert!(matches!(press(&mut session, KeyCode::Enter, KeyModifiers::NONE), Action::None));
        assert!(session.active().msg.contains("[y/N]"));
        let action = press(&mut session, KeyCode::Char('y'), mods);
        if mods.is_empty() {
            let Action::CloseTabs(ids) = action else { panic!("expected confirmation") };
            assert_eq!(ids.len(), 2);
            assert!(!ids.contains(session.active().buffer.document_id()));
        } else {
            assert!(matches!(action, Action::None));
        }
    }
}

#[cfg(all(test, feature = "ime"))]
#[test]
fn tab_shortcuts_keep_candidates_and_live_input_separate() {
    use crossterm::event::KeyEvent;

    let mut input = Input::default();
    let mut session = Session::default();
    for _ in 0..3 {
        session.new_scratch();
    }
    input.tab_order.reorder(&session, 2, 1);
    session.panes.select(0);
    let mut checkpoint = Checkpoint::new();
    let mut press = |session: &mut Session, code, mods| {
        input.handle(
            Event::Key(KeyEvent::new(code, mods)),
            session,
            Frame {
                tab_hits: Vec::new(),
                text_rects: [None, None],
                clock_deadline: None,
            },
            &mut sink(),
            &mut checkpoint,
        );
    };
    press(&mut session, KeyCode::F(2), KeyModifiers::NONE);
    for c in "kanji  ".chars() {
        press(&mut session, KeyCode::Char(c), KeyModifiers::NONE);
    }
    let selected = session.active().japanese_preedit().unwrap().into_owned();
    session.panes.select(2);
    press(&mut session, KeyCode::F(2), KeyModifiers::NONE);
    press(&mut session, KeyCode::Char('a'), KeyModifiers::NONE);
    for (key, mods) in [(KeyCode::Tab, KeyModifiers::NONE), (KeyCode::BackTab, KeyModifiers::SHIFT)]
    {
        press(&mut session, key, mods);
        assert_eq!(session.active().buffer.text(), "");
        assert_eq!(session.active().japanese_preedit().as_deref(), Some("あ"));
        assert!(session.active().japanese_active_clause().is_none());
    }
    press(&mut session, KeyCode::BackTab, KeyModifiers::CONTROL);
    assert_eq!(session.panes.active(), 0);
    assert!(session.active().japanese_active_clause().is_some());
    press(&mut session, KeyCode::Tab, KeyModifiers::CONTROL);
    assert_eq!(session.panes.active(), 2);
    assert_eq!(session.active().japanese_preedit().as_deref(), Some("あ"));
    let primary =
        if cfg!(target_os = "macos") { KeyModifiers::SUPER } else { KeyModifiers::CONTROL };
    press(&mut session, KeyCode::Char('1'), primary);
    assert!(session.tabs.iter().all(|e| e.buffer.text().is_empty()));
    press(&mut session, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(session.tabs[0].buffer.text(), selected);
    assert!(session.tabs[2].buffer.text().is_empty());
    press(&mut session, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(session.tabs[0].buffer.text(), format!("{selected}\t"));
}

#[cfg(all(test, feature = "ime"))]
#[test]
fn kitty_alternate_letters_use_the_held_shift_keys() {
    use crossterm::event::KeyEvent;

    let mut input = Input::default();
    let mut session = Session::default();
    session.add(None).unwrap();
    let mut checkpoint = Checkpoint::new();
    let (left, right) = (
        KeyCode::Modifier(ModifierKeyCode::LeftShift),
        KeyCode::Modifier(ModifierKeyCode::RightShift),
    );
    for (code, mods, kind) in [
        (KeyCode::F(2), KeyModifiers::NONE, KeyEventKind::Press),
        (left, KeyModifiers::SHIFT, KeyEventKind::Press),
        // Crossterm reports the already-shifted character without the modifier.
        (KeyCode::Char('E'), KeyModifiers::NONE, KeyEventKind::Press),
        (right, KeyModifiers::SHIFT, KeyEventKind::Press),
        (left, KeyModifiers::SHIFT, KeyEventKind::Release),
        (KeyCode::Char('O'), KeyModifiers::NONE, KeyEventKind::Press),
        (KeyCode::Char('S'), KeyModifiers::NONE, KeyEventKind::Press),
        (right, KeyModifiers::SHIFT, KeyEventKind::Release),
        (KeyCode::Char('d'), KeyModifiers::NONE, KeyEventKind::Press),
        (KeyCode::Char('e'), KeyModifiers::NONE, KeyEventKind::Press),
    ] {
        input.handle(
            Event::Key(KeyEvent::new_with_kind(code, mods, kind)),
            &mut session,
            Frame {
                tab_hits: Vec::new(),
                text_rects: [None, None],
                clock_deadline: None,
            },
            &mut sink(),
            &mut checkpoint,
        );
    }
    let editor = session.active();
    assert_eq!(editor.japanese_preedit().as_deref(), Some("EOSで"));
    assert!(editor.buffer.text().is_empty());
}
