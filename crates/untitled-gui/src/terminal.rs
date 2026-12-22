#[cfg(not(windows))]
use std::env::var_os;
use std::{
    io::{Error, ErrorKind, Read, Result, Write},
    mem::swap,
    path::Path,
    sync::mpsc::{Sender, channel},
    thread::spawn,
};

use async_channel::{Receiver, bounded};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rio_vt::{
    ansi::CursorShape,
    config::colors::{AnsiColor, ColorRgb, Colors, NamedColor, hex_to_color_arr, term::List},
    crosswords::{
        Crosswords, CrosswordsSize,
        pos::Column,
        square::{ContentTag, Wide},
        style::StyleFlags,
    },
    event::{EventListener, RioEvent, WindowId},
    performer::handler::Processor,
};
#[cfg(test)]
use rune::Key;
#[cfg(test)]
use rune::KeyEvent;
#[cfg(test)]
use rune::WheelEvent;
use rune::{AppHandle, Color, El, Ime, ImePurpose, Tx, el, text};
use rune_kit::{Kit, SidebarHeader};
#[cfg(windows)]
use untitled_core::wsl::directory_args;

#[cfg(test)]
use super::tests::editor;
#[cfg(test)]
use crate::tests::panel_key;
use crate::{
    K, Mods, Panel, Workspace, WorkspaceId,
    ipc::Endpoint,
    view::{Metrics, solid_background},
};

fn dark_palette() -> List {
    let mut colors = Colors::default();
    colors.background.0 = hex_to_color_arr("#1c2127");
    colors.foreground = hex_to_color_arr("#d4dde6");
    let mut palette = List::from(&colors);
    // Keep the xterm cube and grayscale ramp for indices 16–255.
    for (i, hex) in [
        "#818e9c", "#ff899c", "#80d8a6", "#d8c685", "#8db3ff", "#ea96d3", "#83bed7", "#d4dde6",
        "#a2b1c3", "#ffc7d3", "#a5efbf", "#ffe6a3", "#b5ceff", "#ffbbee", "#9be6ee", "#ffffff",
    ]
    .into_iter()
    .enumerate()
    {
        palette[i] = hex_to_color_arr(hex);
    }
    palette
}

#[test]
fn normal_and_ansi_text_contrast_with_the_dark_terminal() {
    let palette = dark_palette();
    let luminance = |index: usize| {
        let ColorRgb { r, g, b } = ColorRgb::from_color_arr(palette[index]);
        Color::srgb_u8(r, g, b).luminance()
    };
    let bg = luminance(NamedColor::Background as usize);
    for index in (0..16).chain([NamedColor::Foreground as usize]) {
        assert!((luminance(index) + 0.05) / (bg + 0.05) >= 4.5, "color {index}");
    }
}

#[derive(Clone)]
struct Input(Sender<Vec<u8>>);
impl EventListener for Input {
    fn send_event(&self, event: RioEvent, _: WindowId) {
        if let RioEvent::PtyWrite(_, text) = event {
            let _ = self.0.send(text.into_bytes());
        }
    }
}

#[derive(Default)]
pub struct Terminal {
    shell: Option<Shell>,
    visible: bool,
    focused: bool,
    preedit: String,
}

impl Workspace {
    pub fn toggle_terminal(&mut self) {
        let terminal = self.terminal.get_mut();
        let session = self.session.get_mut();
        let result = (|| -> Result<()> {
            if let Some(shell) = &mut terminal.shell
                && !shell.has_exited()?
            {
                terminal.visible = !terminal.visible;
            } else {
                let dir = match session.project_root() {
                    Some(root) => root.to_owned(),
                    None => session.active().working_dir()?,
                };
                terminal.shell = Some(Shell::open(
                    &dir,
                    session.workspace_id().clone(),
                    self.endpoint.as_ref(),
                    self.handle.clone(),
                )?);
                terminal.visible = true;
            }
            terminal.focused = terminal.visible;
            terminal.preedit.clear();
            if terminal.focused {
                self.sidebar_focus = None;
                self.chat_focused = false;
                self.browser.blur();
                session.active().cancel_japanese();
            }
            Ok(())
        })();
        if let Err(err) = result {
            session.active().msg = format!("Terminal: {err}");
        }
    }

    pub fn terminal_key(&mut self, key: K, mods: Mods) -> bool {
        let terminal = self.terminal.get_mut();
        if !terminal.focused {
            return false;
        }
        if !terminal.preedit.is_empty() {
            return true;
        }
        let mut buf = [0; 4];
        let s = match key {
            K::Enter => "\r",
            K::Esc => "\x1b",
            K::Tab => "\t",
            K::BackTab => "\x1b[Z",
            K::Backspace => "\x7f",
            K::Delete => "\x1b[3~",
            K::Left => "\x1b[D",
            K::Right => "\x1b[C",
            K::Up => "\x1b[A",
            K::Down => "\x1b[B",
            K::Home => "\x1b[H",
            K::End => "\x1b[F",
            K::PageUp => "\x1b[5~",
            K::PageDown => "\x1b[6~",
            K::Char(c) if mods.contains(Mods::CONTROL) && c.is_ascii_alphabetic() => {
                char::from(c as u8 & 31).encode_utf8(&mut buf)
            }
            K::Char(c) if !mods.contains(Mods::CONTROL) => {
                if mods.contains(Mods::ALT) {
                    terminal.write("\x1b");
                }
                c.encode_utf8(&mut buf)
            }
            _ => return true,
        };
        terminal.write(s);
        true
    }
}

#[test]
fn growing_the_window_keeps_the_current_terminal_height() {
    let mut rt = editor("abc");
    rt.update(|s, tx| {
        s.terminal.get_mut().visible = true;
        s.changed(tx);
    });
    rt.frame(0.02);
    let (_, initial) = rt.find("bottom-resize").unwrap();
    rt.set_viewport((760., 620.), 1.);
    rt.frame(0.02);
    let (x, y) = rt.find("bottom-resize").unwrap();
    assert_eq!(y, initial + 200.);

    rt.pointer_down(x, y);
    rt.pointer_move(x, y - 80.);
    rt.pointer_up(x, y - 80.);
    rt.frame(0.02);
    let dragged = rt.find("bottom-resize").unwrap().1;
    assert!((dragged - (y - 80.)).abs() < 1.);
    rt.set_viewport((760., 720.), 1.);
    rt.frame(0.02);
    assert_eq!(rt.find("bottom-resize").unwrap().1, dragged + 100.);

    rt.set_viewport((760., 300.), 1.);
    rt.frame(0.02);
    let constrained = rt.find("bottom-resize").unwrap().1;
    assert!(constrained > dragged - 320.);
    rt.set_viewport((760., 620.), 1.);
    rt.frame(0.02);
    assert_eq!(rt.find("bottom-resize").unwrap().1, constrained + 320.);
}

#[test]
fn terminal_focus_and_shortcuts_follow_the_build_ime_policy() {
    let mut rt = editor("abc");
    rt.state.session.get_mut().new_scratch();
    rt.state.terminal.get_mut().focused = true;
    for key in ['b', 'o', 'e'] {
        panel_key(&mut rt, key);
    }
    assert!(!rt.state.panels.files && !rt.state.panels.outline && !rt.state.panels.ed);
    assert!(rt.state.terminal.get_mut().focused());
    rt.ime(Ime::Preedit("東京".into(), None, Default::default()));
    rt.frame(0.02);
    if !crate::OS_IME {
        assert!(!rt.state.composing());
        assert!(rt.state.terminal.get_mut().focused());
        return;
    }
    assert!(rt.state.composing());
    assert_eq!(rt.state.session.get_mut().panes.active(), 1);
    let (x, y) = rt.find("t-0").unwrap();
    rt.wheel_event(WheelEvent::new(0., 22.).at(x, y));
    rt.frame(0.02);
    assert!(rt.state.composing());
    rt.key(KeyEvent { key: Key::Function(12), mods: rune::Mods::NONE });
    rt.frame(0.02);
    assert_eq!(rt.state.session.get_mut().panes.active(), 1);
    assert_eq!(rt.state.terminal.get_mut().preedit, "東京");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.02);
    assert!(!rt.state.composing());
    assert_eq!(rt.state.session.get_mut().panes.active(), 1);
    assert!(rt.state.terminal.get_mut().focused());
    assert!(rt.state.session.get_mut().active().buffer.text().is_empty());
}

impl Terminal {
    pub fn has_live_shell(&mut self) -> bool {
        self.shell
            .as_mut()
            .is_some_and(|shell| !matches!(shell.child.try_wait(), Ok(Some(_))))
    }

    pub fn composing(&self) -> bool {
        !self.preedit.is_empty()
    }

    pub fn visible(&self) -> bool {
        self.visible
    }
    pub fn focused(&self) -> bool {
        self.focused
    }
    pub fn blur(&mut self) {
        self.focused = false;
        self.preedit.clear();
    }
    pub fn write(&self, text: &str) {
        if let Some(shell) = &self.shell {
            let _ = shell.input.0.send(text.as_bytes().to_vec());
        }
    }
    pub fn ime(&mut self, ev: &Ime) -> bool {
        if !self.focused {
            return false;
        }
        match ev {
            Ime::Preedit(s, ..) => self.preedit.clone_from(s),
            Ime::Commit(s) => {
                self.preedit.clear();
                self.write(s);
            }
            Ime::Disabled => self.preedit.clear(),
            _ => return false,
        }
        true
    }
    pub fn panel(&mut self, width: f32, height: f32, metrics: Metrics, kit: &Kit) -> El {
        let Some(shell) = self.shell.as_mut() else {
            return el();
        };
        shell.panel(width, height, metrics, kit, self.focused.then_some(&self.preedit))
    }
}

struct Shell {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    grid: Crosswords<Input>,
    palette: List,
    parser: Processor,
    input: Input,
    output: Receiver<Vec<u8>>,
    ended: bool,
}

impl Shell {
    fn open(
        dir: &Path,
        workspace: WorkspaceId,
        endpoint: Option<&Endpoint>,
        handle: AppHandle<Workspace>,
    ) -> Result<Self> {
        #[cfg(windows)]
        let mut cmd = {
            let mut cmd = CommandBuilder::new("wsl.exe");
            cmd.args(directory_args(&dir.to_string_lossy()));
            cmd
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut cmd = CommandBuilder::new(var_os("SHELL").unwrap_or_else(|| "/bin/sh".into()));
            cmd.cwd(dir);
            cmd
        };
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        if let Some(endpoint) = endpoint {
            endpoint.configure(&mut cmd)?;
        }
        let size = PtySize { cols: 80, rows: 8, ..Default::default() };
        let pair = native_pty_system().openpty(size).map_err(Error::other)?;
        let mut reader = pair.master.try_clone_reader().map_err(Error::other)?;
        let mut writer = pair.master.take_writer().map_err(Error::other)?;
        let child = pair.slave.spawn_command(cmd).map_err(Error::other)?;
        let (tx, rx) = bounded(8);
        spawn(move || {
            // The bounded queue belongs to the shell, so a delayed wake after
            // F12 restarts cannot feed the new grid any old output.
            let wake = || {
                let id = workspace.clone();
                handle.update_if(move |s, tx| {
                    let active = s.current == id;
                    let terminal = if active {
                        s.terminal.get_mut()
                    } else if let Some(view) = s.inactive.get_mut(&id) {
                        &mut view.terminal
                    } else {
                        return false;
                    };
                    if let Some(shell) = &mut terminal.shell {
                        if shell.ended || (shell.output.is_empty() && !shell.output.is_closed()) {
                            return false;
                        }
                        tx.instant();
                        for _ in 0..8 {
                            let Ok(bytes) = shell.output.try_recv() else {
                                break;
                            };
                            shell.parser.advance(&mut shell.grid, &bytes);
                        }
                        shell.ended = shell.output.is_closed() && shell.output.is_empty();
                    }
                    active && terminal.visible
                });
            };
            let mut buf = [0; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send_blocking(buf[..n].to_vec()).is_err() {
                            return;
                        }
                        wake();
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            drop(tx);
            wake();
        });
        let (input, keys) = channel::<Vec<u8>>();
        spawn(move || {
            for bytes in keys {
                if writer.write_all(&bytes).and_then(|()| writer.flush()).is_err() {
                    break;
                }
            }
        });
        let input = Input(input);
        let grid = Crosswords::new(
            CrosswordsSize::new(80, 8),
            CursorShape::Block,
            input.clone(),
            WindowId::from(0),
            0,
            0,
        );
        Ok(Self {
            master: pair.master,
            child,
            grid,
            palette: dark_palette(),
            input,
            parser: Processor::default(),
            output: rx,
            ended: false,
        })
    }

    fn has_exited(&mut self) -> Result<bool> {
        // The PTY output pipe can remain open after the shell exits.
        Ok(self.ended || self.child.try_wait()?.is_some())
    }
    fn cursor(&self) -> (usize, usize) {
        let pos = self.grid.cursor().pos;
        (pos.col.0, pos.row.0.max(0) as usize)
    }
    fn color(&self, color: AnsiColor) -> u32 {
        let indexed =
            |i: usize| ColorRgb::from_color_arr(self.grid.colors[i].unwrap_or(self.palette[i]));
        let color = match color {
            AnsiColor::Spec(rgb) => rgb,
            AnsiColor::Named(n) => indexed(n as usize),
            AnsiColor::Indexed(i) => indexed(i.into()),
        };
        u32::from_be_bytes([0, color.r, color.g, color.b])
    }
    fn panel(
        &mut self,
        width: f32,
        height: f32,
        metrics: Metrics,
        kit: &Kit,
        preedit: Option<&String>,
    ) -> El {
        let Metrics { cell: cw, line: lh, .. } = metrics;
        let cols = ((width - 16.) / cw).max(2.) as u16;
        let rows = (height / lh - 1.).max(1.) as u16;
        if (cols as usize, rows as usize) != (self.grid.columns(), self.grid.screen_lines())
            && self
                .master
                .resize(PtySize { cols, rows, ..Default::default() })
                .is_ok()
        {
            self.grid.resize(CrosswordsSize::new(cols.into(), rows.into()));
        }
        let background = self.color(AnsiColor::Named(NamedColor::Background));
        let mono = metrics.mono();
        let title = if self.ended { "Terminal exited · F12 to restart" } else { "Terminal" };
        let header = metrics.panel_header(
            &metrics.panel_kit(kit),
            Panel::Terminal,
            SidebarHeader::new(title),
        );
        let mut body = solid_background(el(), kit.c.layer_01)
            .key("terminal")
            .size(width, height)
            .clip_soft(0.)
            .on_press(|s: &mut Workspace, tx: &mut Tx| {
                if s.composing() {
                    return;
                }
                tx.blur();
                s.sidebar_focus = None;
                s.chat_focused = false;
                s.browser.blur();
                s.terminal.get_mut().focused = true;
                s.session.get_mut().active().cancel_japanese();
            })
            .child(header.w(width).absolute(0., 0.))
            .child(
                solid_background(el(), Color::srgb(background))
                    .size(width, (height - lh).max(0.))
                    .absolute(0., lh),
            );
        let cursor_pos = self.cursor();
        let mut cursor_color = Color::srgb(0xffffff);
        for (r, row) in self.grid.visible_rows().iter().enumerate() {
            for c in 0..self.grid.columns() {
                let cell = row[Column(c)];
                if cell.wide() == Wide::Spacer {
                    continue;
                }
                let style = self.grid.grid.style_of(&cell);
                let (mut fg, mut bg) = (self.color(style.fg), self.color(style.bg));
                if style.flags.contains(StyleFlags::INVERSE) {
                    swap(&mut fg, &mut bg);
                }
                // Choose the higher-contrast caret even on reverse-video selections.
                if (c, r) == cursor_pos && Color::srgb(bg).luminance() > 0.18 {
                    cursor_color = Color::srgb(0);
                }
                let blank = cell.content_tag() != ContentTag::Codepoint
                    || matches!(cell.c(), ' ' | '\0')
                    || style.flags.contains(StyleFlags::HIDDEN);
                if blank && bg == background {
                    continue;
                }
                let mut text = if blank { String::new() } else { cell.c().to_string() };
                if !blank
                    && let Some(extra) =
                        cell.extras_id().and_then(|id| self.grid.grid.extras_table.get(id))
                {
                    text.extend(&extra.zerowidth);
                }
                let w = if cell.wide() == Wide::Wide { 2. * cw } else { cw };
                let mut glyph = el().size(w, lh).center();
                if bg != background {
                    glyph = glyph.fill(Color::srgb(bg));
                }
                if !blank {
                    glyph = glyph.child(rune::text(text).font(mono).color(Color::srgb(fg)));
                }
                body = body.child(glyph.absolute(8. + c as f32 * cw, (r + 1) as f32 * lh));
            }
        }
        if let Some(preedit) = preedit
            && self.grid.cursor().content != CursorShape::Hidden
        {
            let (x, y) = cursor_pos;
            let (x, y) = (8. + x as f32 * cw, (y + 1) as f32 * lh);
            let mut cursor = el().size(2., lh).fill(cursor_color).absolute(x, y);
            if crate::OS_IME {
                cursor = cursor.ime_cursor().ime_purpose(ImePurpose::Terminal);
            }
            body = body.child(cursor);
            if !preedit.is_empty() {
                body = body.child(
                    text(preedit.clone())
                        .font(mono)
                        .color(Color::srgb(0xffffff))
                        .fill(Color::srgb(background))
                        .absolute(x + 2., y),
                );
            }
        }
        body
    }
}
impl Drop for Shell {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
