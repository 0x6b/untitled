mod autosave;
mod chat;
mod colors;
mod ed;
mod ghosttext;
mod input;
mod markdown;
mod motion;
mod nes;
mod pane;
mod prediction;
mod sidebar;
mod tabs;

#[cfg(target_os = "linux")]
use std::env::args_os;
#[cfg(target_os = "linux")]
use std::env::current_exe;
#[cfg(target_os = "linux")]
use std::env::var_os;
#[cfg(target_os = "linux")]
use std::fs::{create_dir_all, metadata};
#[cfg(target_os = "macos")]
use std::future::ready;
#[cfg(target_os = "linux")]
use std::process;
use std::{
    borrow::Cow,
    cell::{Cell, OnceCell},
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fs,
    fs::read,
    io::{Error, ErrorKind, Read, Result},
    mem::{replace, take},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use async_channel::unbounded;
use autosave::Autosave;
use colors::PaneColors;
use crossterm::event::{KeyCode, KeyModifiers};
#[cfg(target_os = "linux")]
use dirs::cache_dir;
use ghosttext::GhostText;
use gpui::{Styled, prelude::*, *};
use input::{Composition, ShiftTap};
use motion::{Motion, MotionOrigin, wheel_steps};
use pane::{Pane, PaneFrame};
use serde_json::{Value, from_slice, json, to_writer};
use sidebar::{SIDEBAR_SPLITTER, Sidebar, SidebarResize};
use tabs::TabStrip;
use tempfile::NamedTempFile;
use untitled_core::{
    editor::{
        DocumentId, Editor, GhostTextSource, InputOrigin, MenuRow, Mode, Pending, TextVersion,
        is_json, is_markdown,
        named::{Builtin, ClipboardRequest, GuiCommand, Outcome, PrefixCommand},
        session::{LastTab, Session, session_path},
        text_file_prefix,
    },
    theme::{HighlightCache, highlight_scopes},
    watch::{refresh, sync},
};
use untitled_host::{
    clipboard::RichClipboard,
    open_external, runtime_log,
    runtime_log::{debug, failure},
    startup::{self, Weather, fetch_weather},
    watch::DiskWatch,
};
use untitled_layout::{Surrogate, Utf16Range, whitespace_mark};

#[cfg(all(target_os = "macos", feature = "ime"))]
use crate::macos_ime;
#[cfg(feature = "textlint")]
use crate::textlint::lint;
#[cfg(windows)]
use crate::windows_ime::install;
use crate::{
    inline_images::{
        HEIGHT as IMAGE_HEIGHT, ImageRows, ImageSource as ThumbnailSource, InlineImage, Thumbnail,
        ThumbnailState, paste,
    },
    ipc::{Endpoint, forward},
    presentation::MarkdownPresentation,
    preview::Previews,
    review::{Review, Source, resolve_openai},
    terminal::Terminal,
};

const FONTS: &[(&str, &[u8])] = &[
    ("WarpnineMono-Regular.ttf", include_bytes!("../../../assets/fonts/WarpnineMono-Regular.ttf")),
    ("WarpnineMono-Bold.ttf", include_bytes!("../../../assets/fonts/WarpnineMono-Bold.ttf")),
    #[cfg(not(target_os = "macos"))] // CoreGraphics rejects this CBDT bitmap font.
    ("NotoColorEmoji.ttf", include_bytes!("../../../assets/fonts/NotoColorEmoji.ttf")),
];

const EMOJI_FONT: &str =
    if cfg!(target_os = "macos") { "Apple Color Emoji" } else { "Noto Color Emoji" };

const CAPTION_TABS: bool = cfg!(any(windows, target_os = "macos"));
const EOF_PADDING: usize = 1;
const WRAP_INDENT: usize = 2;

fn tab_height(line_height: f32) -> f32 {
    if cfg!(target_os = "macos") {
        line_height.max(34.)
    } else if CAPTION_TABS {
        line_height.max(28.)
    } else {
        line_height
    }
}

fn key_modifiers(key: &Keystroke) -> KeyModifiers {
    let mut mods = KeyModifiers::NONE;
    mods.set(KeyModifiers::SHIFT, key.modifiers.shift);
    mods.set(KeyModifiers::CONTROL, key.modifiers.control);
    mods.set(KeyModifiers::ALT, key.modifiers.alt);
    mods.set(KeyModifiers::SUPER, key.modifiers.platform);
    mods
}

fn shortcut(key: &Keystroke) -> Option<PrefixCommand> {
    let mut mods = key_modifiers(key);
    let code = match key.key.as_str() {
        "tab" => KeyCode::Tab,
        name if name.len() == 1 => {
            let c = name.as_bytes()[0] as char;
            // Layouts differ on whether Shift is reported for symbols such as '+'.
            if c.is_ascii_punctuation() {
                mods.remove(KeyModifiers::SHIFT);
            }
            KeyCode::Char(if mods.contains(KeyModifiers::ALT) { c } else { c.to_ascii_lowercase() })
        }
        name => KeyCode::F(name.strip_prefix('f')?.parse().ok()?),
    };
    let command = PrefixCommand::shortcut(code, mods)?;
    if key.modifiers.function
        && !matches!(
            command,
            PrefixCommand::Workspace(_)
                | PrefixCommand::Gui(
                    GuiCommand::ZoomIn | GuiCommand::ZoomOut | GuiCommand::ClipboardPaste
                )
        )
    {
        return None;
    }
    Some(command)
}

fn japanese_keystroke(key: &Keystroke) -> (KeyCode, KeyModifiers) {
    let mods = key_modifiers(key);
    let code = match key.key.as_str() {
        "f2" => KeyCode::F(2),
        "f13" => KeyCode::F(13),
        "f14" => KeyCode::F(14),
        "tab" => KeyCode::Tab,
        "space" => KeyCode::Char(' '),
        "enter" => KeyCode::Enter,
        "escape" => KeyCode::Esc,
        "backspace" => KeyCode::Backspace,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        name => {
            let text =
                if key.modifiers.control { name } else { key.key_char.as_deref().unwrap_or(name) };
            text.chars()
                .next()
                .filter(|c| c.len_utf8() == text.len())
                .map_or(KeyCode::Null, KeyCode::Char)
        }
    };
    (code, mods)
}

fn button_glyph(label: &'static str) -> impl IntoElement {
    // GPUI applies hover text styles during paint, after plain text has been laid out.
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let style = window.text_style();
            let rem = window.rem_size();
            let font_size = style.font_size.to_pixels(rem);
            let line_height = style.line_height.to_pixels(font_size.into(), rem);
            let line = window.text_system().shape_line(
                label.into(),
                font_size,
                &[style.to_run(label.len())],
                None,
            );
            let origin = bounds.center() - point(line.width / 2., line_height / 2.);
            let _ = line.paint(origin, line_height, window, cx);
        },
    )
    .size_full()
}

#[cfg(windows)]
fn caption_command(w: &Window, area: WindowControlArea) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PostMessageW, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE, WM_SYSCOMMAND,
    };

    let command = match area {
        WindowControlArea::Min => SC_MINIMIZE,
        WindowControlArea::Max if w.is_maximized() => SC_RESTORE,
        WindowControlArea::Max => SC_MAXIMIZE,
        WindowControlArea::Close => SC_CLOSE,
        WindowControlArea::Drag => return,
    };
    if let Ok(handle) = HasWindowHandle::window_handle(w)
        && let RawWindowHandle::Win32(handle) = handle.as_raw()
    {
        if unsafe { PostMessageW(handle.hwnd.get() as _, WM_SYSCOMMAND, command as usize, 0) } == 0
        {
            failure("gui.caption.post", &Error::last_os_error());
        } else if matches!(area, WindowControlArea::Max) {
            debug(if command == SC_RESTORE {
                "gui.caption.restore"
            } else {
                "gui.caption.maximize"
            });
        }
    }
}

fn caption_mouse_down(event: &MouseDownEvent, w: &mut Window, cx: &mut App) {
    if w.is_fullscreen() {
        return;
    }
    if event.click_count == 2 {
        w.prevent_default();
        w.zoom_window();
    } else {
        drag_window(event, w, cx);
    }
}

fn drag_window(_: &MouseDownEvent, w: &mut Window, _: &mut App) {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::UI::{
            Input::KeyboardAndMouse::ReleaseCapture,
            WindowsAndMessaging::{GetMessagePos, HTCAPTION, PostMessageW, SC_MOVE, WM_SYSCOMMAND},
        };

        if !w.is_fullscreen()
            && let Ok(handle) = w.window_handle()
            && let RawWindowHandle::Win32(handle) = handle.as_raw()
        {
            // GPUI captures a client-area press. Hand it to Windows' move loop after
            // this event, so a tab can still process the same press normally.
            unsafe {
                ReleaseCapture();
                PostMessageW(
                    handle.hwnd.get() as _,
                    WM_SYSCOMMAND,
                    (SC_MOVE | HTCAPTION) as usize,
                    GetMessagePos() as i32 as isize,
                );
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        use objc2::{msg_send, runtime::AnyObject};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        if !w.is_fullscreen()
            && let Ok(handle) = w.window_handle()
            && let RawWindowHandle::AppKit(handle) = handle.as_raw()
        {
            // This runs during the original AppKit mouse-down dispatch, after the tab selects.
            // Hand that event to AppKit rather than moving the window by tracking coordinates.
            unsafe {
                let view = handle.ns_view.cast::<AnyObject>().as_ptr();
                let window: *mut AnyObject = msg_send![view, window];
                let event: *mut AnyObject = msg_send![window, currentEvent];
                if !event.is_null() {
                    let _: () = msg_send![window, performWindowDragWithEvent: event];
                }
            }
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = w;
}

#[cfg(target_os = "linux")]
fn cached_fonts() -> Result<bool> {
    use std::{io::Write, os::unix::process::CommandExt};

    // Bump this directory version when replacing a bundled face.
    let Some(dir) = cache_dir().map(|d| d.join("untitled/fonts-v1")) else {
        return Ok(false);
    };
    let config = dir.join("fonts.conf");
    if let Some(current) = var_os("FONTCONFIG_FILE") {
        return Ok(current == config.as_os_str());
    }
    if !dir.is_absolute()
        || dir.to_str().is_none()
        || var_os("FONTCONFIG_PATH").is_some()
        || !Path::new("/etc/fonts/fonts.conf").is_file()
    {
        return Ok(false);
    }
    create_dir_all(&dir)?;
    let xml = br#"<fontconfig><dir prefix="relative">.</dir><include>/etc/fonts/fonts.conf</include></fontconfig>"#;
    for &(name, bytes) in FONTS.iter().chain([("fonts.conf", xml.as_slice())].iter()) {
        let path = dir.join(name);
        if metadata(&path).is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64) {
            continue;
        }
        let mut file = NamedTempFile::new_in(&dir)?;
        file.write_all(bytes)?;
        file.persist(path)?;
    }
    // GPUI reads Fontconfig during initialization. Exec keeps the PID and avoids
    // mutating the process environment in a potentially multithreaded program.
    Err(process::Command::new(current_exe()?)
        .args(args_os().skip(1))
        .env("FONTCONFIG_FILE", config)
        .exec())
}

fn clipboard(cx: &mut App, rich: &mut RichClipboard, request: ClipboardRequest) -> Result<String> {
    match request {
        ClipboardRequest::Write(text) => {
            if rich.copy(&text).is_err() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            Ok(String::new())
        }
        ClipboardRequest::ReadMarkdown => rich.markdown(),
        ClipboardRequest::ReadText => cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .ok_or_else(|| Error::other("No clipboard text")),
    }
}

const PANEL_SPLITTER: f32 = 6.;

#[derive(Clone, Copy)]
struct PanelResize {
    terminal: bool,
    start_y: Pixels,
    start_height: f32,
    height: f32,
}

#[derive(Default)]
struct PanelHeights {
    review: Option<f32>,
    terminal: Option<f32>,
}

impl PanelHeights {
    fn load(path: &Path) -> Result<Self> {
        let bytes = match read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err),
        };
        let value: Value = from_slice(&bytes)?;
        let height = |key: &str| {
            value[key]
                .as_f64()
                .map(|h| h as f32)
                .filter(|h| h.is_finite() && *h > 0.)
        };
        Ok(Self {
            review: height("review"),
            terminal: height("terminal"),
        })
    }

    fn save(&self, path: &Path) -> Result<()> {
        let mut tmp = NamedTempFile::new_in(path.parent().unwrap())?;
        let value = json!({ "review": self.review, "terminal": self.terminal });
        to_writer(&mut tmp, &value)?;
        tmp.persist(path)?;
        Ok(())
    }
}

#[derive(PartialEq)]
enum Visibility {
    Hidden,
    Visible,
    Focused,
}

struct RunningTerminal {
    _output: Task<()>,
    term: Terminal,
    visibility: Visibility,
}

#[derive(Default)]
struct TerminalPanel(Option<RunningTerminal>);

impl TerminalPanel {
    fn visible(&self) -> bool {
        self.0.as_ref().is_some_and(|p| p.visibility != Visibility::Hidden)
    }

    fn focused(&self) -> Option<&Terminal> {
        self.0
            .as_ref()
            .filter(|p| p.visibility == Visibility::Focused)
            .map(|p| &p.term)
    }

    fn focused_mut(&mut self) -> Option<&mut Terminal> {
        self.0
            .as_mut()
            .filter(|p| p.visibility == Visibility::Focused)
            .map(|p| &mut p.term)
    }

    fn composing(&self) -> bool {
        self.0.as_ref().is_some_and(|p| !p.term.preedit.is_empty())
    }

    fn blur(&mut self) {
        if let Some(p) = &mut self.0
            && p.visibility == Visibility::Focused
        {
            p.visibility = Visibility::Visible;
        }
    }

    fn hide(&mut self) {
        if let Some(p) = &mut self.0 {
            p.visibility = Visibility::Hidden;
        }
    }
}

struct Workspace {
    endpoint: Endpoint,
    previews: Previews,
    sidebar: Sidebar,
    panes: [Pane; 2],
    image_assets: HashMap<ThumbnailSource, ThumbnailState>,
    ime_caret: Rc<Cell<Option<Bounds<Pixels>>>>,
    clipboard: RichClipboard,
    ghosttext: GhostText,
    prediction: prediction::Prediction,
    terminal: TerminalPanel,
    project_search: Option<Task<()>>,
    panel_heights: PanelHeights,
    panel_resize: Option<PanelResize>,
    reviews: HashMap<DocumentId, Review>,
    nes: nes::Nes,
    shift_tap: ShiftTap,
    tabs: TabStrip,
    zoom_scroll: f32,
    register: Vec<String>,
    session: Session,
    title_path: Option<PathBuf>,
    watch: DiskWatch,
    deferred_disk: Option<PathBuf>,
    file: PathBuf,
    handle: FocusHandle,
    composition: Composition,
    autosave: Option<Autosave>,
    startup_clock_refresh: Option<Task<()>>,
    startup_weather: Weather<()>,
}
pub fn run(paths: Vec<PathBuf>) -> Result<()> {
    #[cfg(target_os = "linux")]
    let cached = cached_fonts()
        .inspect_err(|err| failure("gui.font_cache_failed", err))
        .unwrap_or(false);
    #[cfg(not(target_os = "linux"))]
    let cached = false;
    let (file, lock) = match Session::lock() {
        Err(e) if e.kind() == ErrorKind::WouldBlock && !paths.is_empty() => {
            runtime_log::event("gui.forwarding_open");
            return forward(&session_path()?.with_file_name("gui.endpoint"), &paths)
                .inspect_err(|err| failure("gui.forward_open_failed", err));
        }
        result => result.inspect_err(|err| failure("session.lock_failed", err))?,
    };
    let endpoint_path = file.with_file_name("gui.endpoint");
    let (endpoint, requests) =
        Endpoint::create().inspect_err(|err| failure("ipc.listen_failed", err))?;
    let registration = endpoint
        .publish(&endpoint_path)
        .inspect_err(|err| failure("ipc.publish_failed", err))?;
    let session = Session::open_locked(&file, paths, debug)
        .inspect_err(|err| failure("session.open_failed", err))?;
    let panel_heights = PanelHeights::load(&file.with_file_name("gui-panel-heights.json"))
        .inspect_err(|err| failure("gui.panel_heights_load_failed", err))
        .unwrap_or_default();
    let file_browser_width = (|| -> Result<Option<f32>> {
        let bytes = match read(file.with_file_name("gui-file-browser-width.json")) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let width: f32 = from_slice(&bytes)?;
        Ok((width.is_finite() && width > 0.).then_some(width))
    })()
    .inspect_err(|err| failure("gui.file_browser_width_load_failed", err))
    .unwrap_or_default();
    Application::new().run(move |cx| {
        if !cached {
            cx.text_system()
                .add_fonts(FONTS.iter().map(|&(_, bytes)| Cow::Borrowed(bytes)).collect())
                .expect("embedded fonts");
        }
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                // Return to the platform event loop before stopping it (X11).
                cx.spawn(async |cx| {
                    let _ = cx.update(|cx| cx.quit());
                })
                .detach();
            }
        })
        .detach();
        let _window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(760.), px(420.)),
                        cx,
                    ))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("untitled".into()),
                        appears_transparent: CAPTION_TABS,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |w, cx| {
                    #[cfg(windows)]
                    install(w);
                    let view = cx.new(|cx| {
                        let handle = cx.focus_handle();
                        handle.focus(w);
                        cx.observe_window_appearance(w, |_, _, cx| cx.notify()).detach();
                        cx.observe_window_activation(w, |v: &mut Workspace, w, cx| {
                            v.shift_tap = ShiftTap::Idle;
                            let marked =
                                v.composition.is_active().then(|| v.session.panes.active());
                            let lost = !w.is_window_active();
                            if lost {
                                v.nes.clear();
                                cx.notify();
                            }
                            let tabs = v
                                .session
                                .tabs
                                .iter_mut()
                                .enumerate()
                                .filter(|(i, _)| Some(*i) != marked)
                                .map(|(_, e)| {
                                    if lost {
                                        e.finish_image_label(false);
                                    }
                                    e
                                });
                            let result = sync(tabs, lost, failure);
                            if result.failed {
                                cx.notify();
                            }
                            if result.changed {
                                v.changed(cx);
                            }
                        })
                        .detach();
                        let (tx, rx) = unbounded();
                        let watch = DiskWatch::new(move |paths| {
                            let _ = tx.try_send(paths);
                        });
                        cx.spawn(async move |view, cx| {
                            while let Ok(paths) = rx.recv().await {
                                cx.background_executor().timer(Duration::from_millis(50)).await;
                                let mut paths: HashSet<_> = paths.into_iter().collect();
                                while let Ok(batch) = rx.try_recv() {
                                    paths.extend(batch);
                                }
                                if view
                                    .update(cx, |v: &mut Workspace, cx| {
                                        if v.composition.is_active() {
                                            v.deferred_disk = paths
                                                .take(&v.session.active().path)
                                                .or(v.deferred_disk.take());
                                        }
                                        if refresh(&mut v.session.tabs, &paths, failure) {
                                            v.changed(cx);
                                        }
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        })
                        .detach();
                        cx.spawn_in(w, async move |view, cx| {
                            while let Ok(req) = requests.recv().await {
                                let result = view.update_in(cx, |v: &mut Workspace, w, cx| {
                                    if v.composition.is_active() {
                                        return Err(Error::other(
                                            "Finish composing text before opening a tab",
                                        ));
                                    }
                                    v.session.open_argument(req.path)?;
                                    v.terminal.blur();
                                    w.activate_window();
                                    v.handle.focus(w);
                                    v.changed(cx);
                                    Ok(())
                                });
                                let _ =
                                    req.reply
                                        .send(result.unwrap_or_else(|_| {
                                            Err(Error::other("Editor closed"))
                                        }));
                            }
                        })
                        .detach();
                        let mut session = session;
                        Workspace {
                            endpoint,
                            previews: Default::default(),
                            sidebar: Sidebar {
                                chat: None,
                                browser: None,
                                focus: cx.focus_handle(),
                                width: file_browser_width,
                                resize: None,
                            },
                            panes: Default::default(),
                            image_assets: HashMap::new(),
                            ime_caret: Rc::default(),
                            clipboard: Default::default(),
                            ghosttext: GhostText::listen(&mut session, w, cx),
                            prediction: Default::default(),
                            terminal: TerminalPanel::default(),
                            project_search: None,
                            panel_heights,
                            panel_resize: None,
                            reviews: HashMap::new(),
                            nes: Default::default(),
                            shift_tap: ShiftTap::Idle,
                            tabs: TabStrip::default(),
                            zoom_scroll: 0.,
                            watch,
                            deferred_disk: None,
                            register: Vec::new(),
                            session,
                            title_path: None,
                            file,
                            handle,
                            composition: Composition::Idle,
                            autosave: None,
                            startup_clock_refresh: None,
                            startup_weather: Weather::Idle,
                        }
                    });
                    let weak = view.downgrade();
                    w.on_window_should_close(cx, move |_, cx| {
                        weak.update(cx, Workspace::checkpoint).unwrap_or(false)
                    });
                    #[cfg(target_os = "macos")]
                    view.update(cx, |_, cx| {
                        cx.on_app_quit(|view, cx| {
                            // Save synchronously before GPUI drops the window and its worker.
                            view.checkpoint(cx);
                            ready(())
                        })
                        .detach();
                    });
                    view
                },
            )
            .expect("open GPUI window");
        runtime_log::event("gui.window_ready");
        #[cfg(all(target_os = "macos", feature = "ime"))]
        {
            let app = cx.to_async();
            macos_ime::install(cx, move |key, repeat| {
                _window
                    .update(&mut app.clone(), |v, w, cx| {
                        if !w.is_window_active()
                            || !v.handle.is_focused(w)
                            || v.terminal.focused().is_some()
                            || v.composition.is_active()
                        {
                            return false;
                        }
                        if repeat {
                            return true;
                        }
                        let handled = v.session.japanese_key(KeyCode::F(key), KeyModifiers::NONE);
                        if handled {
                            v.shift_tap = ShiftTap::Idle;
                            v.changed(cx);
                        }
                        handled
                    })
                    .unwrap_or(false)
            });
        }
        cx.activate(true);
    });
    drop(registration);
    drop(lock);
    Ok(())
}
impl Workspace {
    fn cell_metrics(&self, w: &Window) -> (f32, f32) {
        let font_size = self.session.font_size();
        // Adjacent selection backgrounds must meet on a device pixel boundary.
        let scale = w.scale_factor();
        let line_height = (font_size * (26. / 19.) * scale).round() / scale;
        (font_size * (9. / 16.), line_height)
    }

    fn finish_panel_resize(&mut self, cx: &mut Context<Self>) {
        let Some(resize) = self.panel_resize.take() else { return };
        if resize.height != resize.start_height {
            if resize.terminal {
                self.panel_heights.terminal = Some(resize.height);
            } else {
                self.panel_heights.review = Some(resize.height);
            }
            let path = self.file.with_file_name("gui-panel-heights.json");
            if let Err(err) = self.panel_heights.save(&path) {
                failure("gui.panel_heights_save_failed", &err);
            }
        }
        cx.notify();
    }

    fn toggle_terminal(&mut self, cx: &mut Context<Self>) -> Result<()> {
        if let Some(panel) = &mut self.terminal.0
            && !panel.term.has_exited()?
        {
            panel.visibility = match panel.visibility {
                Visibility::Hidden => Visibility::Focused,
                _ => Visibility::Hidden,
            };
        } else {
            let dir = self.session.active().working_dir()?;
            let (terminal, rx) = Terminal::open(&dir, &self.endpoint)?;
            let output = cx.spawn(async move |view, cx| {
                while let Ok(bytes) = rx.recv().await {
                    if view
                        .update(cx, |v, cx| {
                            let Some(panel) = &mut v.terminal.0 else { return };
                            let term = &mut panel.term;
                            term.output(&bytes);
                            for _ in 0..7 {
                                let Ok(bytes) = rx.try_recv() else { break };
                                term.output(&bytes);
                            }
                            if v.terminal.visible() {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                let _ = view.update(cx, |v, cx| {
                    let Some(panel) = &mut v.terminal.0 else { return };
                    panel.term.ended = true;
                    cx.notify();
                });
            });
            self.terminal.0 = Some(RunningTerminal {
                term: terminal,
                _output: output,
                visibility: Visibility::Focused,
            });
        }
        if self.terminal.focused().is_some() {
            self.session.active().cancel_japanese();
        }
        cx.notify();
        Ok(())
    }
    fn open_tab(&mut self, reopen: bool, cx: &mut Context<Self>) {
        if self.composition.is_active() || self.terminal.composing() {
            return;
        }
        let result = if reopen {
            self.session.reopen_closed_tab()
        } else {
            self.session.new_scratch();
            Ok(true)
        };
        match result {
            Ok(true) => {
                self.terminal.blur();
                self.changed(cx);
            }
            Ok(false) => self.session.active().msg = "No closed tabs".into(),
            Err(err) => self.session.active().msg = format!("Could not open tab: {err}"),
        }
        cx.notify();
    }

    fn run_gui(&mut self, command: GuiCommand, w: &mut Window, cx: &mut Context<Self>) {
        match command {
            GuiCommand::ReopenClosedTab => self.open_tab(true, cx),
            GuiCommand::Preview => {
                match self.previews.open(self.session.active()) {
                    Ok(url) => cx.open_url(&url),
                    Err(err) => self.session.active().msg = format!("Preview: {err}"),
                }
                cx.notify();
            }
            GuiCommand::Browser => {
                self.return_to_browser(self.session.panes.active(), cx);
            }
            GuiCommand::ToggleFiles => self.toggle_file_browser(w, cx),
            GuiCommand::Chat => self.toggle_chat(w, cx),
            GuiCommand::ToggleTerminal => {
                if let Err(err) = self.toggle_terminal(cx) {
                    self.session.active().msg = format!("Terminal: {err}");
                    cx.notify();
                }
            }
            GuiCommand::Review | GuiCommand::Lint => {
                let editor = self.session.active();
                if command == GuiCommand::Lint && !cfg!(feature = "textlint") {
                    editor.msg = "Lint requires a build with the textlint feature".into();
                    cx.notify();
                    return;
                }
                let source =
                    if command == GuiCommand::Lint { Source::Textlint } else { Source::OpenAi };
                let scope = match source {
                    Source::Textlint => 0..editor.buffer.text().len(),
                    Source::OpenAi => editor.external_selection(),
                };
                if scope.is_empty() && matches!(source, Source::OpenAi) {
                    editor.msg = "Select text before starting a review".into();
                } else {
                    let selected = editor.buffer.text()[scope.clone()].to_owned();
                    let id = editor.buffer.document_id().clone();
                    let mut review = Review::start(editor, scope, source);
                    self.terminal.hide();
                    review.request = Some(cx.spawn(async move |view, cx| {
                        let (selected, result) = match source {
                            #[cfg(feature = "textlint")]
                            Source::Textlint => lint(selected).await,
                            _ => {
                                cx.background_executor()
                                    .spawn(async move {
                                        let blocks = selected.split("\n\n").collect::<Vec<_>>();
                                        let result = untitled_openai::review(&blocks)
                                            .map(|findings| resolve_openai(&selected, findings));
                                        (selected, result)
                                    })
                                    .await
                            }
                        };
                        let _ = view.update(cx, |v, cx| {
                            if let Some(review) = v.reviews.get_mut(&id)
                                && let Some(editor) =
                                    v.session.tabs.iter_mut().find(|e| review.owns(&e.buffer))
                            {
                                review.finish(&mut editor.buffer, &selected, result);
                                cx.notify();
                            }
                        });
                    }));
                    self.reviews.insert(editor.buffer.document_id().clone(), review);
                    self.changed(cx);
                    return;
                }
                cx.notify();
            }
            GuiCommand::ToggleReview | GuiCommand::NextReview | GuiCommand::PreviousReview => {
                let editor = self.session.active();
                if let Some(review) = self.reviews.get_mut(editor.buffer.document_id()) {
                    if command == GuiCommand::ToggleReview {
                        review.visible = self.terminal.visible() || !review.visible;
                    } else {
                        review.step(editor, command == GuiCommand::NextReview);
                    }
                    if review.visible {
                        self.terminal.hide();
                    }
                } else {
                    editor.msg = "No review for this document".into();
                }
                self.changed(cx);
            }
            GuiCommand::ToggleSuggestions => {
                self.nes.clear();
                self.session.nes_enabled = !self.session.nes_enabled;
                self.session.active().msg = if self.session.nes_enabled {
                    "NES sends open tabs to OpenAI and saves a local plaintext log"
                } else {
                    "NES off"
                }
                .into();
                self.changed(cx);
            }
            GuiCommand::ToggleInputOrigins => {
                self.session.show_input_origins = !self.session.show_input_origins;
                self.session.active().msg = if self.session.show_input_origins {
                    "Input origins: orange–violet = paste, blue–teal = review"
                } else {
                    "Input origins hidden"
                }
                .into();
                self.changed(cx);
            }
            GuiCommand::ToggleImeDecisions => {
                if !cfg!(feature = "ime") {
                    self.session.active().msg = "IME prediction requires the ime feature".into();
                    cx.notify();
                    return;
                }
                self.prediction.cancel_lookup();
                self.session.ime_decisions = !self.session.ime_decisions;
                self.session.active().msg = if !self.session.ime_decisions {
                    "IME predictions: local only"
                } else if std::env::var("OPENAI_API_KEY").is_ok_and(|k| !k.trim().is_empty()) {
                    "IME predictions: OpenAI Decisions on"
                } else {
                    "Decisions on, using local predictions until OPENAI_API_KEY is set"
                }
                .into();
                self.changed(cx);
            }
            GuiCommand::ZoomIn | GuiCommand::ZoomOut => {
                let step = if matches!(command, GuiCommand::ZoomIn) { 1 } else { -1 };
                self.zoom(step, cx);
            }
            GuiCommand::ClipboardPaste => {
                paste(self.session.active(), cx.read_from_clipboard());
                self.changed(cx);
            }
        }
    }
    fn close_tab(&mut self, index: usize, last: LastTab, w: &mut Window, cx: &mut Context<Self>) {
        if self.session.tabs.len() == 1
            && self.sidebar.chat.as_mut().is_some_and(|chat| !chat.flush())
        {
            self.session.active().msg = "Chat not saved".into();
            cx.notify();
            return;
        }
        self.session.tabs[index].finish_image_label(false);
        self.autosave.take();
        let active = self.session.panes.active() == index;
        let id = self.session.tabs[index].buffer.document_id().clone();
        if let Err(e) = self.session.close_tab_at(index, &self.file, last) {
            self.session.active().msg = format!("Close failed: {e}");
        } else {
            self.reviews.remove(&id);
            if self.session.tabs.is_empty() {
                w.remove_window();
                return;
            }
            if active {
                self.composition = Composition::Idle;
            }
        }
        cx.notify();
    }
    fn zoom(&mut self, steps: i8, cx: &mut Context<Self>) {
        self.session.zoom_steps = self.session.zoom_steps.saturating_add(steps).clamp(-5, 14);
        self.changed(cx);
    }
    fn finish_command(&mut self, outcome: Outcome, w: &mut Window, cx: &mut Context<Self>) {
        match outcome {
            Outcome::Done => self.changed(cx),
            Outcome::OpenExternal(target) => {
                if let Err(err) = open_external(target) {
                    self.session.active().msg = err.to_string();
                }
                self.changed(cx);
            }
            Outcome::QuitAll => {
                if self.checkpoint(cx) {
                    w.remove_window();
                }
            }
            Outcome::Close(last) => self.close_tab(self.session.panes.active(), last, w, cx),
        }
    }

    fn key(&mut self, ev: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        use PrefixCommand::Gui;

        self.shift_tap.cancel();
        let key = &ev.keystroke;
        let binding = shortcut(key);
        if let Some(Gui(command @ (GuiCommand::Chat | GuiCommand::ToggleFiles))) = binding {
            if !ev.is_held {
                self.run_gui(command, w, cx);
            }
            w.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.chat_focused(w) {
            if self.chat_key(ev, w, cx) {
                w.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        if self.sidebar.browser.is_some() && self.sidebar.focus.is_focused(w) {
            if self.file_browser_key(ev, w, cx) {
                w.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        let reopen = binding == Some(Gui(GuiCommand::ReopenClosedTab));
        if reopen || binding == Some(PrefixCommand::Builtin(Builtin::New)) {
            if !ev.is_held {
                self.open_tab(reopen, cx);
            }
            w.prevent_default();
            cx.stop_propagation();
            return;
        }
        if binding == Some(Gui(GuiCommand::ToggleTerminal))
            && !self.composition.is_active()
            && (self.terminal.focused().is_some()
                || self.session.tabs[self.session.panes.active()]
                    .japanese_active_clause()
                    .is_none())
            && !self.terminal.composing()
        {
            self.run_gui(GuiCommand::ToggleTerminal, w, cx);
            w.prevent_default();
            cx.stop_propagation();
            return;
        }
        if let Some(term) = self.terminal.focused() {
            if term.preedit.is_empty() && term.key(key) {
                w.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        if key.key == "enter"
            && key.modifiers == (Modifiers { control: true, ..Default::default() })
            && matches!(self.session.active().mode(), Mode::Normal | Mode::Select | Mode::Insert)
        {
            let editor = self.session.active();
            if self
                .ghosttext
                .submit(editor, self.composition.is_active(), ev.is_held)
            {
                if !ev.is_held {
                    cx.notify();
                }
                w.prevent_default();
                cx.stop_propagation();
                return;
            }
        }
        if cfg!(feature = "ime")
            && !self.composition.is_active()
            && (self.session.active().japanese_enabled()
                || matches!(key.key.as_str(), "f2" | "f13" | "f14"))
        {
            let (code, mods) = japanese_keystroke(key);
            if (ev.is_held && matches!(code, KeyCode::F(2 | 13 | 14)))
                || self.ime_key(code, mods, cx)
            {
                w.prevent_default();
                cx.stop_propagation();
                self.changed(cx);
                return;
            }
        }
        if let Some(Gui(command @ (GuiCommand::ZoomIn | GuiCommand::ZoomOut))) = binding {
            self.run_gui(command, w, cx);
            w.prevent_default();
            cx.stop_propagation();
            return;
        }
        let s = &mut self.session;
        let index = s.panes.active();
        let mode = s.tabs[index].mode();
        if self.composition.is_active() {
            return;
        }
        if matches!(mode, Mode::Normal | Mode::Select) {
            if let Some(Gui(command @ (GuiCommand::NextReview | GuiCommand::PreviousReview))) =
                binding
            {
                self.run_gui(command, w, cx);
                w.prevent_default();
                cx.stop_propagation();
                return;
            }
            if key.modifiers == (Modifiers { alt: true, ..Default::default() })
                && matches!(key.key.as_str(), "a" | "d")
            {
                if !ev.is_held
                    && !self.terminal.visible()
                    && let Some(review) = self.reviews.get_mut(s.active().buffer.document_id())
                {
                    review.decide(s.active(), key.key == "a");
                    self.changed(cx);
                }
                w.prevent_default();
                cx.stop_propagation();
                return;
            }
        }
        if let Some(outcome) = binding.and_then(|command| s.workspace_shortcut(command)) {
            w.prevent_default();
            cx.stop_propagation();
            self.finish_command(outcome, w, cx);
            return;
        }
        if !key.modifiers.platform
            && !key.modifiers.shift
            && (key.modifiers.control ^ key.modifiers.alt)
        {
            let code = match key.key.as_str() {
                "enter" => Some(KeyCode::Enter),
                "backspace" => Some(KeyCode::Backspace),
                "delete" => Some(KeyCode::Delete),
                "left" => Some(KeyCode::Left),
                "right" => Some(KeyCode::Right),
                "up" => Some(KeyCode::Up),
                "down" => Some(KeyCode::Down),
                s if s.len() == 1 => Some(KeyCode::Char(s.as_bytes()[0] as char)),
                _ => None,
            };
            let mods =
                if key.modifiers.control { KeyModifiers::CONTROL } else { KeyModifiers::ALT };
            if let Some(outcome) = code.and_then(|k| {
                s.workspace_key(k, mods)
                    .or_else(|| s.active().modified_key(k, mods).then_some(Outcome::Done))
            }) {
                w.prevent_default();
                cx.stop_propagation();
                self.finish_command(outcome, w, cx);
                return;
            }
        }
        if key.modifiers.control
            && !key.modifiers.shift
            && !key.modifiers.alt
            && !key.modifiers.platform
            && key.key.len() == 1
            && s.active().control(key.key.as_bytes()[0] as char)
        {
            w.prevent_default();
            cx.stop_propagation();
            self.changed(cx);
            return;
        }
        if binding == Some(Gui(GuiCommand::ClipboardPaste)) {
            self.run_gui(GuiCommand::ClipboardPaste, w, cx);
            w.prevent_default();
            cx.stop_propagation();
            return;
        }
        if key.modifiers.alt && matches!(mode, Mode::Normal | Mode::Select) {
            let c = if key.modifiers.shift && key.key.eq_ignore_ascii_case("k") {
                Some('K')
            } else {
                key.key_char.as_deref().unwrap_or(&key.key).chars().next()
            };
            if let Some(c @ ('s' | ';' | ',' | 'K' | '*')) = c {
                s.active().alt(c);
                w.prevent_default();
                cx.stop_propagation();
                self.changed(cx);
            }
            return;
        }
        let k = match key.key.as_str() {
            "space"
                if matches!(mode, Mode::Normal | Mode::Select)
                    && !key.modifiers.control
                    && !key.modifiers.platform =>
            {
                KeyCode::Char(' ')
            }
            "escape" => KeyCode::Esc,
            "pageup" => KeyCode::PageUp,
            "pagedown" => KeyCode::PageDown,
            "enter" => KeyCode::Enter,
            "tab"
                if matches!(mode, Mode::Files | Mode::Command | Mode::Insert)
                    && key.modifiers.shift =>
            {
                KeyCode::BackTab
            }
            "tab" => KeyCode::Tab,
            "backspace" => KeyCode::Backspace,
            "delete" => KeyCode::Delete,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            _ if !key.modifiers.control
                && !key.modifiers.platform
                && matches!(mode, Mode::Normal | Mode::Select) =>
            {
                let ch = key.key_char.as_deref().unwrap_or(&key.key);
                let mut chars = ch.chars();
                let Some(mut c) = chars.next() else { return };
                if chars.next().is_some() {
                    return;
                }
                if key.modifiers.shift {
                    c = c.to_ascii_uppercase();
                }
                KeyCode::Char(c)
            }
            _ => return,
        };
        w.prevent_default();
        cx.stop_propagation();
        if let Some(outcome) = s.workspace_key(k, KeyModifiers::NONE) {
            self.finish_command(outcome, w, cx);
            return;
        }
        let shortcut = Builtin::space_shortcut(s.active().pending(), k);
        let binding = PrefixCommand::bound(s.active().pending(), k);
        if shortcut.is_none()
            && s.active()
                .space_key(k, |request| clipboard(cx, &mut self.clipboard, request))
        {
            if let Some(PrefixCommand::Gui(command)) = binding {
                self.run_gui(command, w, cx);
                return;
            }
            self.changed(cx);
            return;
        }
        if let Some(PrefixCommand::Gui(command)) = binding {
            s.active().set_mode(mode);
            self.run_gui(command, w, cx);
            return;
        }
        if let Some(outcome) = s.goto_tab(k) {
            self.finish_command(outcome, w, cx);
            return;
        }
        if s.active().completion_key(k, GuiCommand::NAMES) {
            self.changed(cx);
            return;
        }
        if shortcut.is_some() || (k == KeyCode::Enter && mode == Mode::Command) {
            let outcome = if let Some(command) = shortcut {
                s.builtin(command, "")
            } else if let Some(command) = GuiCommand::lookup(s.active().cmd.trim()) {
                s.active().finish_command();
                self.run_gui(command, w, cx);
                return;
            } else {
                s.submit_command(&mut self.register, |request| {
                    clipboard(cx, &mut self.clipboard, request)
                })
            };
            self.finish_command(outcome, w, cx);
            return;
        } else {
            let pane = s.panes.focus();
            let editor = s.active();
            if !self.panes[pane].presentation.move_cursor(editor, k) {
                editor.key_with_register(k, &mut self.register);
            }
        }
        self.changed(cx);
    }
}
impl Render for Workspace {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.project_search.is_none() && self.session.project_search_running() {
            self.project_search = Some(cx.spawn(async |view, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(25)).await;
                    let running = view.update(cx, |v, cx| {
                        if v.session.poll_project_search() {
                            cx.notify();
                        }
                        let running = v.session.project_search_running();
                        if !running {
                            v.project_search = None;
                        }
                        running
                    });
                    if !matches!(running, Ok(true)) {
                        break;
                    }
                }
            }));
        }
        self.watch
            .track(self.session.tabs.iter().filter_map(|ed| ed.path.parent()));
        if !self.composition.is_active()
            && let Some(path) = self.deferred_disk.take()
            && refresh(&mut self.session.tabs, &HashSet::from([path]), failure)
        {
            self.changed(cx);
        }
        self.check_nes(w);
        if self.session.nes_enabled {
            self.nes.visit(&self.session);
        }
        let (cell_width, line_height) = self.cell_metrics(w);
        self.ime_caret.set(None);
        self.previews.sync(&self.session.tabs);
        let s = &mut self.session;
        let index = s.panes.active();
        let sz = w.viewport_size();
        let viewport_width = f32::from(sz.width);
        let sidebar_max = (viewport_width - SIDEBAR_SPLITTER).max(0.) * 0.6;
        let sidebar_min = 120_f32.min(sidebar_max);
        let chat_visible = self.sidebar.chat.as_ref().is_some_and(|c| c.visible);
        let has_sidebar = self.sidebar.browser.is_some() || chat_visible;
        let sidebar_width = if has_sidebar {
            self.sidebar
                .resize
                .as_ref()
                .map(|resize| resize.width)
                .or(self.sidebar.width)
                .unwrap_or_else(
                    || if chat_visible { 420. } else { (viewport_width * 0.28).min(240.) },
                )
                .clamp(sidebar_min, sidebar_max)
        } else {
            0.
        };
        let sidebar_space = if has_sidebar { sidebar_width + SIDEBAR_SPLITTER } else { 0. };
        let tab_space = tab_height(line_height);
        if let Some(title) = s.tabs[index].changed_window_title(&mut self.title_path) {
            w.set_window_title(&title);
        }
        let theme = s.appearance.theme(matches!(
            w.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ));
        let active = theme["ui.bufferline.active"];
        let inactive = theme["ui.statusline.inactive"];
        let tab_wheel = TabStrip::wheel(line_height);
        let bar = self.tabs.render(s, &self.ghosttext, theme, line_height, w, cx);
        let browser_border = rgb(theme["ui.window"].fg.unwrap());
        let (sidebar, overlay) = self.sidebar.panel(
            (&s.tabs[index], self.reviews.get(s.tabs[index].buffer.document_id())),
            sidebar_width,
            (cell_width, line_height),
            theme,
            w,
            cx,
        );
        let stacked = s.panes.horizontal();
        let mut panes = div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when(stacked, Styled::flex_col);
        let count = s.panes.tabs().len();
        let review = self
            .reviews
            .get_mut(s.tabs[index].buffer.document_id())
            .filter(|r| !self.terminal.visible() && r.visible)
            .map(|r| {
                r.follow_cursor(s.tabs[index].buffer.head());
                &*r
            });
        let show_panel = self.terminal.visible() || review.is_some();
        let viewport_height = f32::from(sz.height);
        let available = (viewport_height - tab_space - PANEL_SPLITTER).max(0.);
        // Reserve room for the editor's status line and text in each split. At extreme
        // heights, share the remaining space when both minimums cannot fit.
        let editor_min = line_height * if stacked { 8. } else { 4. };
        let panel_max = available - editor_min.min(available * 0.55);
        let panel_min = (3. * line_height).min(panel_max);
        let panel_height = if show_panel {
            let saved = if self.terminal.visible() {
                self.panel_heights.terminal
            } else {
                self.panel_heights.review
            };
            self.panel_resize
                .filter(|r| r.terminal == self.terminal.visible())
                .map(|r| r.height)
                .or(saved)
                .unwrap_or(viewport_height * 0.4)
                .clamp(panel_min, panel_max)
        } else {
            0.
        };
        let panel_space = if show_panel { panel_height + PANEL_SPLITTER } else { 0. };
        let rows = ((viewport_height - panel_space - tab_space)
            / if stacked { 2. } else { 1. }
            / line_height
            - 1.)
            .max(1.) as usize;
        let pane_width = (viewport_width - sidebar_space) / if stacked { 1. } else { count as f32 };
        let cols = ((pane_width - 13.) / cell_width).max(1.) as usize;
        let mut frame = PaneFrame {
            theme,
            cell_width,
            line_height,
            cols,
            rows,
            image_assets: HashMap::new(),
            clock_refresh: None,
            keyboard_caret: None,
        };
        for p in 0..count {
            panes = panes.child(self.render_pane(p, &mut frame, w, cx));
        }
        let PaneFrame { image_assets, keyboard_caret, clock_refresh, .. } = frame;
        let s = &mut self.session;
        let review = self
            .reviews
            .get(s.tabs[index].buffer.document_id())
            .filter(|r| !self.terminal.visible() && r.visible);
        if let Some(next) = clock_refresh {
            if matches!(self.startup_weather, Weather::Idle) {
                self.startup_weather = Weather::Fetching(());
                let fetch = cx.background_executor().spawn(async { fetch_weather() });
                cx.spawn(async move |view, cx| {
                    let line = fetch.await;
                    let _ = view.update(cx, |v, cx| {
                        v.startup_weather = line.into();
                        if v.startup_weather.line().is_some() {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            if self.startup_clock_refresh.is_none() {
                self.startup_clock_refresh = Some(cx.spawn(async move |view, cx| {
                    cx.background_executor().timer(next).await;
                    let _ = view.update(cx, |v, cx| {
                        v.startup_clock_refresh = None;
                        cx.notify();
                    });
                }));
            }
        } else {
            self.startup_clock_refresh = None;
        }
        for (target, image) in replace(&mut self.image_assets, image_assets) {
            if !self.image_assets.contains_key(&target) {
                cx.remove_asset::<Thumbnail>(&target);
                if let ThumbnailState::Ready(image) = image {
                    cx.drop_image(image, Some(w));
                }
            }
        }
        let input = self.terminal.focused().is_some()
            || !matches!(s.active().mode(), Mode::Normal | Mode::Select);
        let handle = self.handle.clone();
        let view = cx.entity();
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .font(Font {
                fallbacks: Some(FontFallbacks::from_fonts(vec![EMOJI_FONT.into()])),
                ..font("Warpnine Mono")
            })
            .text_size(px(s.font_size()))
            .line_height(px(line_height))
            .text_color(rgb(theme["ui.text"].fg.unwrap()))
            .bg(rgb(theme["ui.background"].bg.unwrap()))
            .track_focus(&self.handle)
            .on_drop(cx.listener(|v, drop: &ExternalPaths, window, cx| {
                let mut error = None;
                for path in drop.paths().iter().filter(|p| p.is_file()) {
                    match v.session.add(Some(path.clone())) {
                        Ok(()) => {
                            v.composition = Composition::Idle;
                            v.terminal.blur();
                            v.handle.focus(window);
                        }
                        Err(err) => error = Some(format!("Cannot open {}: {err}", path.display())),
                    }
                }
                if let Some(error) = error {
                    v.session.active().msg = error;
                }
                v.changed(cx);
            }))
            .capture_any_mouse_down(cx.listener(|v, _, _, _| {
                v.shift_tap.cancel();
                v.tabs.cancel_caption();
            }))
            .when(cfg!(windows), |root| {
                root.on_mouse_move(cx.listener(|v, event, w, cx| {
                    if let Some(press) = v.tabs.drag_caption(event) {
                        debug("gui.caption.drag");
                        drag_window(&press, w, cx);
                    }
                }))
            })
            .on_modifiers_changed(cx.listener(|v, ev: &ModifiersChangedEvent, w, cx| {
                if !v.chat_focused(w) {
                    v.modifiers_changed(ev, cx);
                }
            }))
            .on_key_down(cx.listener(move |v, ev, w, cx| {
                v.panes[v.session.panes.focus()].motion = None;
                if v.nes_key(ev, w, cx) {
                    w.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                let editor = v.session.active();
                let before = (editor.mode() == Mode::Insert).then(|| {
                    (editor.buffer.document_id().clone(), editor.buffer.text_version().clone())
                });
                v.key(ev, w, cx);
                if let Some((id, version)) = before
                    && let Some(e) = v.session.tabs.get(v.session.panes.active())
                    && e.buffer.document_id() == &id
                {
                    v.nes_after_input(&version, w, cx);
                }
                // Restarting the animation on every repeat leaves the caret behind the edit position.
                if !ev.is_held
                    && let Some((pane, pos, version, head, mode, row)) = &keyboard_caret
                    && *pane == v.session.panes.focus()
                    && let Some(editor) = v.session.tabs.get(v.session.panes.active())
                    && editor.mode() == *mode
                    && editor.buffer.head() != *head
                    && version == editor.buffer.text_version()
                {
                    let horizontal =
                        matches!(ev.keystroke.key.as_str(), "left" | "right" | "h" | "l");
                    v.panes[*pane].motion =
                        Some(Motion::caret(*pos, version.clone(), horizontal.then_some(*row)));
                }
            }))
            .on_scroll_wheel(cx.listener(move |v, ev: &ScrollWheelEvent, _, cx| {
                if ev.modifiers.control {
                    v.zoom_scroll += wheel_steps(ev.delta, line_height);
                    let steps = v.zoom_scroll.trunc();
                    v.zoom_scroll -= steps;
                    if steps != 0. {
                        v.zoom(steps as i8, cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .child({
                let caption_space = div().flex_1().min_w(px(32.)).h(px(tab_height(line_height)));
                let caption_space = if cfg!(windows) {
                    caption_space
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|v, event: &MouseDownEvent, w, _| {
                                if !w.is_fullscreen() {
                                    debug(match event.click_count {
                                        1 => "gui.caption.down",
                                        2 => "gui.caption.double",
                                        _ => "gui.caption.multi",
                                    });
                                    v.tabs.press_caption(event);
                                }
                            }),
                        )
                        // GPUI releases Win32 mouse capture before dispatching mouse-up.
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|v, _, w, _| {
                                if v.tabs.release_caption() && !w.is_fullscreen() {
                                    #[cfg(windows)]
                                    caption_command(w, WindowControlArea::Max);
                                }
                            }),
                        )
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|v, _, _, _| v.tabs.cancel_caption()),
                        )
                } else {
                    caption_space.on_mouse_down(MouseButton::Left, caption_mouse_down)
                };
                if cfg!(target_os = "macos") {
                    div()
                        .flex()
                        .flex_none()
                        .h(px(tab_height(line_height)))
                        .bg(rgb(inactive.bg.unwrap()))
                        .on_scroll_wheel(cx.listener(tab_wheel))
                        // AppKit draws the traffic lights over the content at the leading edge.
                        .child(div().flex_none().w(px(86.)).h_full())
                        .child(bar)
                        .child(caption_space)
                        .into_any_element()
                } else if cfg!(windows) {
                    use WindowControlArea::{Close, Max, Min};
                    static ICON: LazyLock<Arc<Image>> = LazyLock::new(|| {
                        Arc::new(Image::from_bytes(
                            ImageFormat::Svg,
                            include_bytes!("../../../assets/icon/untitled.svg").to_vec(),
                        ))
                    });
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(tab_height(line_height)))
                        .bg(rgb(inactive.bg.unwrap()))
                        .text_color(rgb(inactive.fg.unwrap()))
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .h_full()
                                .on_scroll_wheel(cx.listener(tab_wheel))
                                .child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .w(px(32.))
                                        .h_full()
                                        .on_mouse_down(MouseButton::Left, drag_window)
                                        .child(img(ICON.clone()).size(px(16.))),
                                )
                                .child(bar)
                                .child(caption_space),
                        )
                        .children(
                            [
                                ("caption-min", Min, "─"),
                                ("caption-max", Max, if w.is_maximized() { "❐" } else { "□" }),
                                ("caption-close", Close, "×"),
                            ]
                            .map(|(id, area, label)| {
                                let close = matches!(area, Close);
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(42.))
                                    .h_full()
                                    .text_size(px(16.))
                                    .window_control_area(area)
                                    .id(id)
                                    // Keep native hit testing for Snap Layouts, but dispatch clicks
                                    // here.
                                    .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
                                    .on_click(move |_, w, cx| {
                                        #[cfg(windows)]
                                        caption_command(w, area);
                                        #[cfg(not(windows))]
                                        let _ = w;
                                        cx.stop_propagation();
                                    })
                                    .hover(move |s| {
                                        if close {
                                            s.bg(rgb(0xc42b1c)).text_color(rgb(0xffffff))
                                        } else {
                                            s.bg(rgb(active.bg.unwrap()))
                                                .text_color(rgb(active.fg.unwrap()))
                                        }
                                    })
                                    .child(button_glyph(label))
                            }),
                        )
                        .into_any_element()
                } else {
                    bar.child(caption_space).into_any_element()
                }
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(panes.children(overlay))
                    .when_some(sidebar, |body, sidebar| {
                        body.child(
                            div()
                                .id("file-browser-splitter")
                                .flex_none()
                                .flex()
                                .justify_center()
                                .w(px(SIDEBAR_SPLITTER))
                                .cursor(CursorStyle::ResizeLeftRight)
                                .bg(rgb(inactive.bg.unwrap()))
                                .hover(move |style| style.bg(browser_border))
                                .child(div().w(px(1.)).h_full().bg(browser_border))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |v, event: &MouseDownEvent, _, cx| {
                                        v.sidebar.resize = Some(SidebarResize {
                                            start_x: event.position.x,
                                            start_width: sidebar_width,
                                            width: sidebar_width,
                                        });
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ),
                        )
                        .child(sidebar)
                    }),
            )
            .when(show_panel, |d| {
                let terminal = self.terminal.visible();
                let chrome = theme["ui.statusline.inactive"];
                let highlight = Hsla::from(rgb(chrome.fg.unwrap()));
                d.child(
                    div()
                        .id("panel-splitter")
                        .h(px(PANEL_SPLITTER))
                        .flex_none()
                        .flex()
                        .items_center()
                        .cursor(CursorStyle::ResizeUpDown)
                        .bg(rgb(chrome.bg.unwrap()))
                        .hover(move |s| s.bg(highlight))
                        .child(div().h(px(1.)).w_full().bg(highlight.opacity(0.35)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, event: &MouseDownEvent, _, cx| {
                                v.panel_resize = Some(PanelResize {
                                    terminal,
                                    start_y: event.position.y,
                                    start_height: panel_height,
                                    height: panel_height,
                                });
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                )
            })
            .when_some(review, |d, r| d.child(r.panel(panel_height, theme)))
            .when_some(
                self.terminal
                    .0
                    .as_mut()
                    .filter(|p| p.visibility != Visibility::Hidden),
                |d, panel| {
                    d.child(
                        panel
                            .term
                            .panel(
                                f32::from(sz.width),
                                panel_height,
                                cell_width,
                                line_height,
                                panel.visibility == Visibility::Focused,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|v, _, w, cx| {
                                    if !v.composition.is_active()
                                        && let Some(p) = &mut v.terminal.0
                                        && p.visibility != Visibility::Hidden
                                    {
                                        v.session.active().cancel_japanese();
                                        p.visibility = Visibility::Focused;
                                        v.handle.focus(w);
                                        cx.notify();
                                    }
                                }),
                            ),
                    )
                },
            )
            .when(self.panel_resize.is_some(), |d| {
                // Capture motion and release even when the pointer leaves the splitter.
                let move_panel = cx.listener(move |v, event: &MouseMoveEvent, _, cx| {
                    if !event.dragging() {
                        v.finish_panel_resize(cx);
                    } else if let Some(resize) = &mut v.panel_resize {
                        let offset = f32::from(resize.start_y - event.position.y);
                        let height = (resize.start_height + offset).clamp(panel_min, panel_max);
                        if height != resize.height {
                            resize.height = height;
                            cx.notify();
                        }
                    }
                    cx.stop_propagation();
                });
                let release_panel = cx.listener(|v, _: &MouseUpEvent, _, cx| {
                    v.finish_panel_resize(cx);
                    cx.stop_propagation();
                });
                d.child(
                    canvas(
                        |_, _, _| (),
                        move |_, (), w, _| {
                            w.set_window_cursor_style(CursorStyle::ResizeUpDown);
                            w.on_mouse_event(move |event: &MouseMoveEvent, phase, w, cx| {
                                if phase == DispatchPhase::Capture {
                                    move_panel(event, w, cx);
                                }
                            });
                            w.on_mouse_event(move |event: &MouseUpEvent, phase, w, cx| {
                                if phase == DispatchPhase::Capture
                                    && event.button == MouseButton::Left
                                {
                                    release_panel(event, w, cx);
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .when(self.sidebar.resize.is_some(), |d| {
                let on_move = cx.listener(move |v, event: &MouseMoveEvent, _, cx| {
                    if !event.dragging() {
                        v.finish_sidebar_resize(cx);
                    } else if let Some(resize) = &mut v.sidebar.resize {
                        let offset = f32::from(resize.start_x - event.position.x);
                        let width = (resize.start_width + offset).clamp(sidebar_min, sidebar_max);
                        if width != resize.width {
                            resize.width = width;
                            cx.notify();
                        }
                    }
                    cx.stop_propagation();
                });
                let on_release = cx.listener(|v, _: &MouseUpEvent, _, cx| {
                    v.finish_sidebar_resize(cx);
                    cx.stop_propagation();
                });
                d.child(
                    canvas(
                        |_, _, _| (),
                        move |_, (), w, _| {
                            w.set_window_cursor_style(CursorStyle::ResizeLeftRight);
                            w.on_mouse_event(move |event: &MouseMoveEvent, phase, w, cx| {
                                if phase == DispatchPhase::Capture {
                                    on_move(event, w, cx);
                                }
                            });
                            w.on_mouse_event(move |event: &MouseUpEvent, phase, w, cx| {
                                if phase == DispatchPhase::Capture
                                    && event.button == MouseButton::Left
                                {
                                    on_release(event, w, cx);
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .when(input, |d| {
                d.child(
                    canvas(
                        |_, _, _| (),
                        move |b, (), w, cx| {
                            w.handle_input(&handle, ElementInputHandler::new(b, view), cx);
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
    }
}
