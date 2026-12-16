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
use gpui::{Div, Keystroke, div, prelude::*, px, rgb};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rio_vt::{
    ansi::CursorShape,
    config::colors::{AnsiColor, ColorRgb, Colors, NamedColor, term::List},
    crosswords::{
        Crosswords, CrosswordsSize,
        pos::Column,
        square::{ContentTag, Wide},
        style::StyleFlags,
    },
    event::{EventListener, RioEvent, WindowId},
    performer::handler::Processor,
};

use crate::ipc::Endpoint;
#[cfg(windows)]
use untitled_core::wsl::directory_args;


#[derive(Clone)]
struct Input(Sender<Vec<u8>>);
impl EventListener for Input {
    fn send_event(&self, event: RioEvent, _: WindowId) {
        if let RioEvent::PtyWrite(_, text) = event {
            let _ = self.0.send(text.into_bytes());
        }
    }
}

pub struct Terminal {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    grid: Crosswords<Input>,
    palette: List,
    parser: Processor,
    input: Input,
    pub preedit: String,
    pub ended: bool,
}

impl Terminal {
    pub fn open(dir: &Path, endpoint: &Endpoint) -> Result<(Self, Receiver<Vec<u8>>)> {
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
        endpoint.configure(&mut cmd)?;
        let size = PtySize { cols: 80, rows: 8, ..Default::default() };
        let pair = native_pty_system().openpty(size).map_err(Error::other)?;
        let mut reader = pair.master.try_clone_reader().map_err(Error::other)?;
        let mut writer = pair.master.take_writer().map_err(Error::other)?;
        let child = pair.slave.spawn_command(cmd).map_err(Error::other)?;
        let (tx, rx) = bounded(8);
        spawn(move || {
            let mut buf = [0; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send_blocking(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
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
        Ok((
            Self {
                master: pair.master,
                child,
                grid,
                palette: List::from(&Colors::default()),
                input,
                parser: Processor::default(),
                preedit: String::new(),
                ended: false,
            },
            rx,
        ))
    }

    pub fn output(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.grid, bytes);
    }
    pub fn has_exited(&mut self) -> Result<bool> {
        // The PTY output pipe can remain open after the shell exits.
        Ok(self.ended || self.child.try_wait()?.is_some())
    }
    pub fn write(&self, text: &str) {
        let _ = self.input.0.send(text.as_bytes().to_vec());
    }
    pub fn key(&self, key: &Keystroke) -> bool {
        let s = match key.key.as_str() {
            "enter" => "\r",
            "escape" => "\x1b",
            "tab" => "\t",
            "backspace" => "\x7f",
            "delete" => "\x1b[3~",
            "left" => "\x1b[D",
            "right" => "\x1b[C",
            "up" => "\x1b[A",
            "down" => "\x1b[B",
            "home" => "\x1b[H",
            "end" => "\x1b[F",
            k if key.modifiers.control && k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic() => {
                let _ = self.input.0.send(vec![k.as_bytes()[0] & 31]);
                return true;
            }
            _ => return false,
        };
        self.write(s);
        true
    }
    pub fn cursor(&self) -> (usize, usize) {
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
    pub fn panel(&mut self, width: f32, height: f32, cw: f32, lh: f32, focused: bool) -> Div {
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
        let mut body = div().relative().flex_1().overflow_hidden();
        let background = self.color(AnsiColor::Named(NamedColor::Background));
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
                body = body.child(
                    div()
                        .absolute()
                        .left(px(c as f32 * cw))
                        .top(px(r as f32 * lh))
                        .w(px(if cell.wide() == Wide::Wide { 2. * cw } else { cw }))
                        .h(px(lh))
                        .when(bg != background, |d| d.bg(rgb(bg)))
                        .text_color(rgb(fg))
                        .child(text),
                );
            }
        }
        if focused && self.grid.cursor().content != CursorShape::Hidden {
            let (x, y) = self.cursor();
            body = body.child(
                div()
                    .absolute()
                    .left(px(x as f32 * cw))
                    .top(px(y as f32 * lh))
                    .h(px(lh))
                    .border_l_2()
                    .border_color(rgb(0xffffff))
                    .child(self.preedit.clone()),
            );
        }
        div()
            .h(px(height))
            .flex_none()
            .px(px(8.))
            .flex()
            .flex_col()
            .bg(rgb(background))
            .text_color(rgb(0xe3e5ea))
            .child(div().h(px(lh)).text_color(rgb(0xa2b1c3)).child(if self.ended {
                "Terminal exited · F12 to restart"
            } else {
                "Terminal · F12 to hide"
            }))
            .child(body)
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
