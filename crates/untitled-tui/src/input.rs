#[cfg(all(all(test, feature = "ime"), test))]
use std::io::sink;
use std::{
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
        Mode,
        named::{Builtin, ClipboardRequest, Outcome},
        session::Session,
    },
    watch::sync,
};
use untitled_host::{clipboard::RichClipboard, runtime_log::failure};

use crate::{checkpoint::Checkpoint, render::Frame};

pub(crate) enum Action {
    None,
    CloseTab(usize),
    Command(Outcome),
}

type Click = ((usize, usize, u16, u16), Instant, usize);

#[derive(Default)]
pub(crate) struct Input {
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
        if let Event::Mouse(m) = event {
            let Frame { tab_hits, text_rects, .. } = frame;
            if m.row == 0 {
                *last_click = None;
                session.active().release_text(false);
                let n = session.tabs.len();
                let current = session.panes.active();
                let clicked = || {
                    tab_hits
                        .iter()
                        .find(|(cols, _)| cols.contains(&usize::from(m.column)))
                        .map(|(_, i)| *i)
                };
                let target = match m.kind {
                    MouseEventKind::ScrollUp => (current + n - 1) % n,
                    MouseEventKind::ScrollDown => (current + 1) % n,
                    MouseEventKind::Down(MouseButton::Left) => clicked().unwrap_or(current),
                    MouseEventKind::Down(MouseButton::Middle) => {
                        return clicked().map_or(Action::None, Action::CloseTab);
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
                let Some((x, y, w, h, hits)) = rect else { continue };
                if !(x..x + w).contains(&m.column) || !(y..y + h).contains(&m.row) {
                    continue;
                }
                let Some(&tab) = session.panes.tabs().get(p) else { continue };
                if session.tabs[tab].mode().status_label().is_none() {
                    break;
                }
                if m.kind == MouseEventKind::Down(MouseButton::Left) && p != session.panes.focus() {
                    session.active().cancel_japanese();
                }
                let ed = &mut session.tabs[tab];
                let row = usize::from(m.row - y);
                let col = usize::from(m.column - x)
                    .saturating_sub(usize::from(w).saturating_sub(ed.wrap_cols));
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
                        let (row, col) = if let Some(hits) = hits {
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
            let result = sync(&mut session.tabs, event == Event::FocusLost, failure);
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
            if let Some(outcome) = session.workspace_key(key.code, key.modifiers) {
                return Action::Command(outcome);
            }
            if session.tabs.len() > 1
                && let Some(outcome) = session.goto_tab(key.code)
            {
                return Action::Command(outcome);
            }
        }
        let ed = session.active();
        match event {
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    && ed.modified_key(key.code, key.modifiers) => {}
            Event::Key(key)
                if key.kind != KeyEventKind::Release && key.modifiers == KeyModifiers::CONTROL =>
            {
                if let KeyCode::Char(c) = key.code {
                    ed.control(c);
                }
            }
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    && key.modifiers.difference(KeyModifiers::SHIFT) == KeyModifiers::ALT =>
            {
                if let KeyCode::Char(c) = key.code {
                    ed.alt(c);
                }
            }
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                let shortcut = Builtin::space_shortcut(ed.pending(), key.code);
                if shortcut.is_none()
                    && ed.space_key(key.code, |request| clipboard(out, rich_clipboard, request))
                {
                    return Action::None;
                }
                if shortcut.is_none() && (ed.mode() != Mode::Command || key.code != KeyCode::Enter)
                {
                    ed.key_with_register(key.code, register);
                    return Action::None;
                }
                let outcome = if let Some(command) = shortcut {
                    session.builtin(command, "")
                } else {
                    session
                        .submit_command(register, |request| clipboard(out, rich_clipboard, request))
                };
                return Action::Command(outcome);
            }
            Event::Paste(s) => ed.clipboard_paste(s),
            _ => {}
        }
        Action::None
    }
}

fn clipboard(
    out: &mut impl Write,
    rich: &mut RichClipboard,
    request: ClipboardRequest,
) -> Result<String> {
    match request {
        ClipboardRequest::Write(text) => {
            // Over SSH, OSC 52 targets the local terminal, not the remote desktop.
            if var_os("SSH_CONNECTION").is_some() || rich.copy(&text).is_err() {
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

#[cfg(all(test, feature = "ime"))]
#[test]
fn tab_shortcuts_keep_candidates_and_live_input_separate() {
    use crossterm::event::KeyEvent;

    let mut input = Input::default();
    let mut session = Session::default();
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
    session.new_scratch();
    press(&mut session, KeyCode::F(2), KeyModifiers::NONE);
    for c in "kanji  ".chars() {
        press(&mut session, KeyCode::Char(c), KeyModifiers::NONE);
    }
    let selected = session.active().japanese_preedit().unwrap().into_owned();
    session.new_scratch();
    press(&mut session, KeyCode::F(2), KeyModifiers::NONE);
    press(&mut session, KeyCode::Char('a'), KeyModifiers::NONE);
    press(&mut session, KeyCode::BackTab, KeyModifiers::CONTROL);
    assert_eq!(session.panes.active(), 0);
    assert!(session.active().japanese_active_clause().is_some());
    press(&mut session, KeyCode::Tab, KeyModifiers::CONTROL);
    assert_eq!(session.panes.active(), 1);
    assert_eq!(session.active().japanese_preedit().as_deref(), Some("あ"));
    let primary =
        if cfg!(target_os = "macos") { KeyModifiers::SUPER } else { KeyModifiers::CONTROL };
    press(&mut session, KeyCode::Char('1'), primary);
    assert!(session.tabs.iter().all(|e| e.buffer.text().is_empty()));
    press(&mut session, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(session.tabs[0].buffer.text(), selected);
    assert!(session.tabs[1].buffer.text().is_empty());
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
