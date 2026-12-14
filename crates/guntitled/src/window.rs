mod chat;
mod chat_store;
mod markdown;

#[cfg(target_os = "linux")]
use std::env::args_os;
#[cfg(target_os = "linux")]
use std::env::current_exe;
#[cfg(target_os = "linux")]
use std::env::var_os;
#[cfg(target_os = "linux")]
use std::fs::{create_dir_all, metadata};
#[cfg(target_os = "linux")]
use std::process;
use std::{
    borrow::Cow,
    cell::{Cell, OnceCell},
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fs,
    io::{Error, ErrorKind, Read, Result},
    mem::take,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use async_channel::{Sender, TryRecvError, TrySendError, unbounded};
use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::event::{KeyCode, KeyModifiers, ModifierKeyCode};
#[cfg(target_os = "linux")]
use dirs::cache_dir;
use gpui::{Styled, prelude::*, *};
use tempfile::NamedTempFile;
use untitled_core::{
    clipboard::RichClipboard,
    editor::{
        Editor, GhostTextSource, InputOrigin, Mode, Pending, is_json, is_markdown, text_file_prefix,
        named::{Builtin, GuiCommand, Outcome, PrefixCommand},
        session::{Session, session_path, startup_clock, startup_weather},
    },
    runtime_log,
    runtime_log::failure,
    theme::{highlight_file_scopes, highlight_scopes},
    watch::{DiskWatch, refresh},
};
use untitled_layout::whitespace_mark;
use untitled_ghosttext::{
    Bridge, Connection, MAX_RECONNECT_ATTEMPTS, Selection, SubmitResult, Update as GhostUpdate,
    Update,
};

#[cfg(all(target_os = "macos", feature = "ime"))]
use crate::macos_ime;
#[cfg(feature = "textlint")]
use crate::textlint::lint;
#[cfg(windows)]
use crate::windows_ime::install;
use crate::{
    inline_images::{
        HEIGHT as IMAGE_HEIGHT, ImageLinks, ImageRows, ImageSource as ThumbnailSource, InlineImage,
        Thumbnail, ThumbnailState,
    },
    ipc::{Endpoint, forward},
    link_labels::LinkLabels,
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
                | PrefixCommand::Gui(GuiCommand::ZoomIn | GuiCommand::ZoomOut | GuiCommand::ClipboardPaste)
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
        "space" => KeyCode::Char(' '),
        "enter" => KeyCode::Enter,
        "escape" => KeyCode::Esc,
        "backspace" => KeyCode::Backspace,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        name => {
            let text = if key.modifiers.control { name } else { key.key_char.as_deref().unwrap_or(name) };
            text.chars().next().filter(|c| c.len_utf8() == text.len())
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

#[derive(Default)]
struct PaneColors {
    document: Option<Rc<()>>,
    version: Option<Rc<()>>,
    json: bool,
    visible: Range<usize>,
    text: String,
    spans: Vec<(Range<usize>, usize)>,
    ready: bool,
    busy: bool,
}

impl PaneColors {
    fn retain_lines(&mut self, new: &str, start: usize) {
        use imara_diff::{Algorithm, Diff, InternedInput};
        let input = InternedInput::new(self.text.as_str(), new);
        let diff = Diff::compute(Algorithm::Histogram, &input);
        let mut old = self.text.split_inclusive('\n').enumerate();
        let mut old_at = self.visible.start;
        let mut new_at = start;
        let spans = take(&mut self.spans);
        for (i, line) in new.split_inclusive('\n').enumerate() {
            if !diff.is_added(i as u32) {
                for (j, prev) in old.by_ref() {
                    let from = old_at;
                    old_at += prev.len();
                    if diff.is_removed(j as u32) {
                        continue;
                    }
                    let first = spans.partition_point(|(r, _)| r.end <= from);
                    for (r, style) in spans[first..].iter().take_while(|(r, _)| r.start < old_at) {
                        self.spans.push((
                            new_at + (r.start.max(from) - from)
                                ..new_at + (r.end.min(old_at) - from),
                            *style,
                        ));
                    }
                    break;
                }
            }
            new_at += line.len();
        }
    }
}

fn clipboard(cx: &mut App, rich: &mut RichClipboard, text: Option<String>) -> Result<String> {
    match text {
        Some(text) => {
            if rich.copy(&text).is_err() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            Ok(String::new())
        }
        None => cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .ok_or_else(|| Error::other("No clipboard text")),
    }
}

struct GhostField {
    outgoing: Sender<GhostUpdate>,
    can_focus: bool,
    can_submit: bool,
    favicon: Option<Arc<RenderImage>>,
}

fn ghosttext_favicon(encoded: &str) -> Option<Arc<RenderImage>> {
    if encoded.len() > 8192 {
        return None;
    }
    let png = STANDARD.decode(encoded).ok()?;
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(32);
    limits.max_image_height = Some(32);
    limits.max_alloc = Some(1024 * 1024);
    reader.limits(limits);
    let mut rgba = reader.decode().ok()?.into_rgba8();
    // GPUI expects BGRA pixels.
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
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
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err),
        };
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        let height = |key: &str| {
            value[key].as_f64().map(|h| h as f32).filter(|h| h.is_finite() && *h > 0.)
        };
        Ok(Self { review: height("review"), terminal: height("terminal") })
    }

    fn save(&self, path: &Path) -> Result<()> {
        let mut tmp = NamedTempFile::new_in(path.parent().unwrap())?;
        let value = serde_json::json!({ "review": self.review, "terminal": self.terminal });
        serde_json::to_writer(&mut tmp, &value)?;
        tmp.persist(path)?;
        Ok(())
    }
}

const FILE_BROWSER_SPLITTER: f32 = 6.;

struct FileBrowserResize {
    start_x: Pixels,
    start_width: f32,
    width: f32,
}

struct Workspace {
    endpoint: Endpoint,
    previews: Previews,
    chat: Option<chat::Chat>,
    file_browser: Option<FileBrowser>,
    file_browser_focus: FocusHandle,
    file_browser_width: Option<f32>,
    file_browser_resize: Option<FileBrowserResize>,
    image_links: [ImageLinks; 2],
    link_labels: [LinkLabels; 2],
    image_assets: HashMap<ThumbnailSource, ThumbnailState>,
    ime_caret: Rc<Cell<Option<Bounds<Pixels>>>>,
    clipboard: RichClipboard,
    _ghosttext_listener: Option<Task<()>>,
    ghosttext_fields: HashMap<*const (), GhostField>,
    ghosttext_reconnect: HashMap<*const (), Task<()>>,
    terminal: Option<Terminal>,
    terminal_output: Option<Task<()>>,
    project_search: Option<Task<()>>,
    terminal_visible: bool,
    terminal_focus: bool,
    panel_heights: PanelHeights,
    panel_resize: Option<PanelResize>,
    show_input_origins: bool,
    review: Option<Review>,
    review_request: Option<Task<()>>,
    shift_tap: Option<bool>,
    wheel_rows: [f32; 2],
    motion: [Option<Motion>; 2],
    tab_scroll: f32,
    tab_strip: ScrollHandle,
    revealed_tab: Option<(usize, Pixels)>,
    zoom_scroll: f32,
    colors: [PaneColors; 2],
    register: Vec<String>,
    session: Session,
    title_path: Option<PathBuf>,
    watch: DiskWatch,
    deferred_disk: Option<PathBuf>,
    file: PathBuf,
    handle: FocusHandle,
    marked: Option<Range<usize>>,
    cell_preedit: Option<String>,
    autosave: Option<Task<()>>,
    startup_clock_refresh: Option<Task<()>>,
    startup_weather_requested: bool,
    startup_weather: Option<String>,
    save_again: bool,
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
    let session = Session::open_locked(&file, paths)
        .inspect_err(|err| failure("session.open_failed", err))?;
    let panel_heights = PanelHeights::load(&file.with_file_name("gui-panel-heights.json"))
        .inspect_err(|err| failure("gui.panel_heights_load_failed", err))
        .unwrap_or_default();
    let file_browser_width = (|| -> Result<Option<f32>> {
        let bytes = match std::fs::read(file.with_file_name("gui-file-browser-width.json")) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let width: f32 = serde_json::from_slice(&bytes)?;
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
                            v.shift_tap = None;
                            let focused = v.session.panes[v.session.focus];
                            let mut changed = false;
                            for (i, e) in v.session.tabs.iter_mut().enumerate() {
                                if i == focused && v.marked.is_some() {
                                    continue;
                                }
                                if !w.is_window_active() {
                                    e.finish_image_label(false);
                                }
                                match e.sync_with_disk(!w.is_window_active()) {
                                    Ok(updated) => changed |= updated,
                                    Err(err) => {
                                        failure("disk.sync_failed", &err);
                                        e.msg = format!("Disk sync failed: {err}");
                                        cx.notify();
                                    }
                                }
                            }
                            if changed {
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
                                        if v.marked.is_some() {
                                            v.deferred_disk = paths
                                                .take(&v.session.active().path)
                                                .or(v.deferred_disk.take());
                                        }
                                        if refresh(&mut v.session.tabs, &paths) {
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
                                    if v.marked.is_some() {
                                        return Err(Error::other(
                                            "Finish composing text before opening a tab",
                                        ));
                                    }
                                    v.session.open_argument(req.path)?;
                                    v.terminal_focus = false;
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
                        let ghosttext_listener = match Bridge::start() {
                            Ok(bridge) => Some(cx.spawn_in(w, async move |view, cx| {
                                while let Some(connection) = bridge.accept().await {
                                    if view
                                        .update_in(cx, |v: &mut Workspace, w, cx| {
                                            v.connect_ghosttext(connection, w, cx);
                                        })
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            })),
                            Err(err) => {
                                failure("ghosttext.listen_failed", &err);
                                session.active().msg = format!("GhostText could not listen: {err}");
                                None
                            }
                        };
                        Workspace {
                            endpoint,
                            previews: Default::default(),
                            chat: None,
                            file_browser: None,
                            file_browser_focus: cx.focus_handle(),
                            file_browser_width,
                            file_browser_resize: None,
                            image_links: Default::default(),
                            link_labels: Default::default(),
                            image_assets: HashMap::new(),
                            ime_caret: Rc::default(),
                            clipboard: Default::default(),
                            _ghosttext_listener: ghosttext_listener,
                            ghosttext_fields: HashMap::new(),
                            ghosttext_reconnect: HashMap::new(),
                            terminal: None,
                            terminal_output: None,
                            project_search: None,
                            terminal_visible: false,
                            terminal_focus: false,
                            panel_heights,
                            panel_resize: None,
                            show_input_origins: false,
                            review: None,
                            review_request: None,
                            shift_tap: None,
                            wheel_rows: [0.; 2],
                            motion: Default::default(),
                            tab_scroll: 0.,
                            tab_strip: ScrollHandle::new(),
                            revealed_tab: None,
                            zoom_scroll: 0.,
                            colors: Default::default(),
                            watch,
                            deferred_disk: None,
                            register: Vec::new(),
                            session,
                            title_path: None,
                            file,
                            handle,
                            marked: None,
                            cell_preedit: None,
                            autosave: None,
                            startup_clock_refresh: None,
                            startup_weather_requested: false,
                            startup_weather: None,
                            save_again: false,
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
                            std::future::ready(())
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
                            || v.terminal_focus
                            || v.marked.is_some()
                        {
                            return false;
                        }
                        if repeat {
                            return true;
                        }
                        let handled = v.session.japanese_key(KeyCode::F(key), KeyModifiers::NONE);
                        if handled {
                            v.shift_tap = None;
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

    // Start the timer on the first change, not the last: continuous typing
    // must not postpone recovery indefinitely.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.session.active().check_image_label();
        self.save_again = true;
        if self.autosave.is_none() {
            self.autosave = Some(cx.spawn(async |view, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    let Ok(prepared) = view.update(cx, |v, _| {
                        v.save_again = false;
                        v.session.prepare_sqlite_checkpoint(&v.file)
                    }) else {
                        break;
                    };
                    let result = match prepared {
                        Ok(save) => cx.background_executor().spawn(async move { save() }).await,
                        Err(err) => Err(err),
                    };
                    let again = view.update(cx, |v, cx| {
                        if let Err(err) = result {
                            failure("session.checkpoint_failed", &err);
                            v.session.active().msg = format!("Session not saved: {err}");
                            cx.notify();
                        }
                        if !v.save_again {
                            v.autosave = None;
                        }
                        v.save_again
                    });
                    if !matches!(again, Ok(true)) {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }
    fn checkpoint(&mut self, cx: &mut Context<Self>) -> bool {
        if self.chat.as_mut().is_some_and(|chat| !chat.flush()) {
            self.session.active().msg = "Chat not saved".into();
            cx.notify();
            return false;
        }
        for editor in &mut self.session.tabs {
            editor.finish_image_label(false);
        }
        self.autosave.take();
        if let Err(e) = self.session.persist(&self.file) {
            failure("session.checkpoint_failed", &e);
            self.session.active().msg = format!("Session not saved: {e}");
            cx.notify();
            false
        } else {
            true
        }
    }
    fn toggle_terminal(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let open = match &mut self.terminal {
            Some(term) => term.has_exited()?,
            None => true,
        };
        if open {
            let dir = self.session.active().working_dir()?;
            let (terminal, rx) = Terminal::open(&dir, &self.endpoint)?;
            self.terminal_output.take();
            self.terminal = Some(terminal);
            self.terminal_output = Some(cx.spawn(async move |view, cx| {
                while let Ok(bytes) = rx.recv().await {
                    if view
                        .update(cx, |v, cx| {
                            let term = v.terminal.as_mut().unwrap();
                            term.output(&bytes);
                            for _ in 0..7 {
                                let Ok(bytes) = rx.try_recv() else { break };
                                term.output(&bytes);
                            }
                            if v.terminal_visible {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                let _ = view.update(cx, |v, cx| {
                    v.terminal.as_mut().unwrap().ended = true;
                    cx.notify();
                });
            }));
        }
        self.terminal_visible = open || !self.terminal_visible;
        self.terminal_focus = self.terminal_visible;
        if self.terminal_focus {
            self.session.active().cancel_japanese();
        }
        cx.notify();
        Ok(())
    }
    fn activate_ghosttext_tab(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        self.cell_preedit = None;
        self.terminal_focus = false;
        self.session.active().cancel_japanese();
        self.session.panes[self.session.focus] = index;
        cx.activate(true);
        w.activate_window();
        self.handle.focus(w);
        self.changed(cx);
    }
    fn connect_ghosttext(
        &mut self,
        connection: Connection,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Connection {
            text,
            selection,
            host,
            page_url,
            field_id,
            resume,
            resume_attempt,
            tab_appearance,
            can_focus,
            can_submit,
            incoming,
            outgoing,
        } = connection;
        let field_id = match field_id {
            Some(id) => match uuid::Uuid::parse_str(&id) {
                Ok(id) if page_url.is_some() => Some(id),
                _ => return,
            },
            None if !resume => None,
            None => return,
        };
        let existing = field_id.and_then(|id| {
            self.session.tabs.iter().position(|e| {
                e.ghosttext_source.as_ref().is_some_and(|s| s.field_id == Some(id))
            })
        });
        let attempt = resume_attempt
            .map_or_else(String::new, |n| format!(" ({n}/{MAX_RECONNECT_ATTEMPTS})"));
        let index = if resume {
            let Some(index) = existing else { return };
            let editor = &mut self.session.tabs[index];
            if editor.ghosttext_connected
                || editor.ghosttext_source.as_ref().unwrap().page_url != page_url
            {
                return;
            }
            // A reconnect does not establish which side has the newer text.
            if *editor.buffer.text != text {
                editor.msg = format!("GhostText reconnect{attempt}: draft text differs");
                if resume_attempt == Some(MAX_RECONNECT_ATTEMPTS) {
                    self.ghosttext_reconnect.remove(&Rc::as_ptr(&editor.buffer.document_id));
                }
                cx.notify();
                return;
            }
            index
        } else {
            if existing.is_some() {
                return;
            }
            self.session.active().cancel_japanese();
            self.session.add(None).unwrap();
            self.session.panes[self.session.focus]
        };
        let editor = &mut self.session.tabs[index];
        editor.ghosttext_connected = true;
        if !resume {
            editor.ghosttext_source = Some(GhostTextSource { host, page_url, field_id });
            editor.accept_disk_text(text);
            if let Some(selection) = selection {
                editor.set_external_selection(selection.to_bytes(&editor.buffer.text));
            }
        }
        editor.msg = if resume {
            format!("GhostText reconnected{attempt}")
        } else {
            "GhostText connected".into()
        };
        let document = editor.buffer.document_id.clone();
        self.ghosttext_reconnect.remove(&Rc::as_ptr(&document));
        let favicon =
            tab_appearance.as_ref().and_then(|a| ghosttext_favicon(a.get("favicon")?.as_str()?));
        self.ghosttext_fields.insert(
            Rc::as_ptr(&document),
            GhostField { outgoing: outgoing.clone(), can_focus, can_submit, favicon },
        );
        let mut last = editor.buffer.text.clone();
        let mut last_selection = editor.external_selection();
        if field_id.is_some() {
            let _ = outgoing.try_send(Update::accept_field());
        }
        if resume {
            self.changed(cx);
        } else {
            self.activate_ghosttext_tab(index, w, cx);
        }

        cx.spawn_in(w, async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(40)).await;
                let running = view.update_in(cx, |v, w, cx| {
                    let Some(index) = v.session.tabs.iter().position(|e| {
                        e.ghosttext_connected && Rc::ptr_eq(&document, &e.buffer.document_id)
                    }) else {
                        return false;
                    };
                    let editor = &mut v.session.tabs[index];
                    let update = incoming.try_recv();
                    if let Ok(update) = update {
                        if let Some(can_submit) = update.can_submit
                            && let Some(field) = v.ghosttext_fields.get_mut(&Rc::as_ptr(&document))
                        {
                            field.can_submit = can_submit;
                        }
                        let mut draft_changed = false;
                        if let Some(source) = &mut editor.ghosttext_source
                            && let Some(current) = &source.page_url
                            && let Some(url) = update.redirected_page_url(current)
                        {
                            source.page_url = Some(url.to_owned());
                            draft_changed = true;
                        }
                        if let Some(text) = update.text {
                            if text != *editor.buffer.text {
                                editor.accept_disk_text(text);
                                editor.msg = "GhostText updated from browser".into();
                                draft_changed = true;
                            }
                            last = editor.buffer.text.clone();
                        }
                        if let Some(selection) = update.selections.first() {
                            editor.set_external_selection(selection.to_bytes(&editor.buffer.text));
                            last_selection = editor.external_selection();
                        }
                        if let Some(result) = update.submit_result {
                            editor.msg = match result {
                                SubmitResult::Requested => "GhostText: form submission requested",
                                SubmitResult::Unavailable => {
                                    "GhostText: no unambiguous form submission available"
                                }
                            }
                            .into();
                        }
                        if update.activate {
                            v.activate_ghosttext_tab(index, w, cx);
                        } else if draft_changed {
                            v.changed(cx);
                        } else {
                            cx.notify();
                        }
                    } else if let Err(TryRecvError::Closed) = update {
                        editor.ghosttext_connected = false;
                        editor.msg = "GhostText disconnected".into();
                        if field_id.is_some() {
                            let key = Rc::as_ptr(&document);
                            let document = document.clone();
                            let expiry = cx.spawn(async move |view, cx| {
                                // The browser owns the retries. Bound the indicator by its
                                // maximum backoff (15.5 s) and five 3 s attempt timeouts.
                                cx.background_executor().timer(Duration::from_secs(32)).await;
                                let _ = view.update(cx, |v, cx| {
                                    v.ghosttext_reconnect.remove(&Rc::as_ptr(&document));
                                    cx.notify();
                                });
                            });
                            v.ghosttext_reconnect.insert(key, expiry);
                        }
                        let visible = if v.session.split { 2 } else { 1 };
                        if !v.session.panes[..visible].contains(&index) {
                            v.session.active().msg = "GhostText disconnected".into();
                        }
                        return false;
                    } else {
                        let selection = editor.external_selection();
                        let text_changed = editor.buffer.text != last;
                        if (text_changed || selection != last_selection)
                            && outgoing
                                .try_send(Update::editor_state(
                                    text_changed.then(|| editor.buffer.text.as_ref().clone()),
                                    Selection::from_bytes(&editor.buffer.text, selection.clone()),
                                ))
                                .is_ok()
                        {
                            last = editor.buffer.text.clone();
                            last_selection = selection;
                        }
                    }
                    true
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
            let _ = view.update_in(cx, |v, _, cx| {
                v.ghosttext_fields.remove(&Rc::as_ptr(&document));
                cx.notify();
            });
        })
        .detach();
    }
    fn return_to_browser(&mut self, tab: usize, cx: &mut Context<Self>) {
        let editor = &mut self.session.tabs[tab];
        let field = self.ghosttext_fields.get(&Rc::as_ptr(&editor.buffer.document_id));
        if let Some(field) = field.filter(|field| field.can_focus) {
            let outgoing = field.outgoing.clone();
            cx.background_executor()
                .spawn(async move {
                    let _ = outgoing.send(Update::focus_field()).await;
                })
                .detach();
        } else {
            editor.msg = if field.is_some() {
                "GhostText: returning to the browser requires the patched extension"
            } else {
                "GhostText: no connected browser field for this tab"
            }
            .into();
        }
        cx.notify();
    }
    fn open_tab(&mut self, reopen: bool, cx: &mut Context<Self>) {
        if self.marked.is_some() || self.terminal.as_ref().is_some_and(|t| !t.preedit.is_empty()) {
            return;
        }
        self.session.active().cancel_japanese();
        let result = if reopen {
            self.session.reopen_closed_tab()
        } else {
            self.session.builtin(Builtin::New, "");
            Ok(true)
        };
        match result {
            Ok(true) => {
                self.terminal_focus = false;
                self.cell_preedit = None;
                self.changed(cx);
            }
            Ok(false) => self.session.active().msg = "No closed tabs".into(),
            Err(err) => self.session.active().msg = format!("Could not open tab: {err}"),
        }
        cx.notify();
    }

    fn finish_file_browser_resize(&mut self, cx: &mut Context<Self>) {
        let Some(resize) = self.file_browser_resize.take() else { return };
        if resize.width != resize.start_width {
            self.file_browser_width = Some(resize.width);
            let save = || -> Result<()> {
                let path = self.file.with_file_name("gui-file-browser-width.json");
                let mut tmp = NamedTempFile::new_in(path.parent().unwrap())?;
                serde_json::to_writer(&mut tmp, &resize.width)?;
                tmp.persist(path)?;
                Ok(())
            };
            if let Err(err) = save() {
                failure("gui.file_browser_width_save_failed", &err);
            }
        }
        cx.notify();
    }

    fn toggle_file_browser(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(chat) = &mut self.chat {
            if chat.marked.is_some() { return; }
            chat.visible = false;
        }
        if self.file_browser.take().is_some() {
            self.finish_file_browser_resize(cx);
            self.handle.focus(w);
        } else if self.marked.is_none()
            && !self.terminal.as_ref().is_some_and(|t| !t.preedit.is_empty())
        {
            let dir = self.session.active().path.parent().map_or_else(std::env::current_dir, |dir| {
                Ok(dir.to_owned())
            });
            match dir {
                Ok(dir) => self.open_browser_entry(&dir, true, w, cx),
                Err(err) => self.session.active().msg = format!("Files: {err}"),
            }
        }
        cx.notify();
    }

    fn open_browser_entry(&mut self, path: &Path, directory: bool, w: &mut Window, cx: &mut Context<Self>) {
        if directory {
            let order = self.file_browser.as_ref().map_or(FileOrder::Name, |browser| browser.order);
            self.file_browser = Some(FileBrowser::read(path.to_owned(), order));
            self.file_browser_focus.focus(w);
            cx.notify();
        } else if self.marked.is_none()
            && !self.terminal.as_ref().is_some_and(|t| !t.preedit.is_empty())
        {
            self.session.active().cancel_japanese();
            match self.session.add(Some(path.to_owned())) {
                Ok(()) => {
                    self.cell_preedit = None;
                    self.terminal_focus = false;
                    self.handle.focus(w);
                    self.changed(cx);
                }
                Err(err) => {
                    self.session.active().msg = format!("Cannot open {}: {err}", path.display());
                    cx.notify();
                }
            }
        }
    }

    fn file_browser_key(&mut self, ev: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let key = &ev.keystroke;
        let browser = self.file_browser.as_mut().unwrap();
        if let Some(prompt) = &mut browser.editing_filter {
            if browser.marked.is_some() {
                return false;
            }
            let (code, mods) = japanese_keystroke(key);
            let ime_handled = (ev.is_held && matches!(code, KeyCode::F(2 | 13 | 14)))
                || prompt.japanese_key(code, mods);
            if !ime_handled {
                match (code, mods) {
                    (KeyCode::Esc, KeyModifiers::NONE)
                    | (KeyCode::Char('c'), KeyModifiers::CONTROL) => browser.editing_filter = None,
                    (KeyCode::Enter, KeyModifiers::NONE) => {
                        browser.filter = browser.editing_filter.take().unwrap().cmd;
                    }
                    _ if prompt.prompt_key(code, mods) => (),
                    _ => return false,
                }
            }
            browser.selected = 0;
        } else {
            if key.modifiers.control || key.modifiers.alt || key.modifiers.platform {
                return true;
            }
            match key.key.as_str() {
                "j" => {
                    if browser.visible().nth(browser.selected + 1).is_some() {
                        browser.selected += 1;
                    }
                }
                "k" => browser.selected = browser.selected.saturating_sub(1),
                "h" | "l" | "enter" => {
                    let entry = if key.key == "h" {
                        browser.dir.parent().map(|path| (true, path))
                    } else {
                        browser.visible().nth(browser.selected)
                    };
                    if let Some((directory, path)) = entry {
                        let path = path.to_owned();
                        self.open_browser_entry(&path, directory, w, cx);
                    }
                    return true;
                }
                "o" => cx.open_with_system(&browser.dir),
                "p" if !ev.is_held => browser.expanded = !browser.expanded,
                "s" if !ev.is_held => {
                    browser.sort(match browser.order {
                        FileOrder::Name => FileOrder::Modified,
                        FileOrder::Modified => FileOrder::Created,
                        FileOrder::Created => FileOrder::Name,
                    });
                    browser.selected = 0;
                    browser.scroll.set_offset(point(px(0.), px(0.)));
                }
                "escape" if browser.expanded => browser.expanded = false,
                "escape" if browser.filter.is_empty() => {
                    self.toggle_file_browser(w, cx);
                    return true;
                }
                "escape" => {
                    browser.filter.clear();
                    browser.selected = 0;
                }
                name if matches!(name, "/" | "slash") || key.key_char.as_deref() == Some("/") => {
                    let mut prompt = Box::<Editor>::default();
                    prompt.set_mode(Mode::Files);
                    prompt.rows = 6;
                    prompt.cmd.clone_from(&browser.filter);
                    browser.editing_filter = Some(prompt);
                }
                _ => return true,
            }
        }
        browser.scroll.scroll_to_item(browser.selected);
        cx.notify();
        true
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
                self.return_to_browser(self.session.panes[self.session.focus], cx)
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
                    Source::Textlint => 0..editor.buffer.text.len(),
                    Source::OpenAi => editor.external_selection(),
                };
                if scope.is_empty() && matches!(source, Source::OpenAi) {
                    editor.msg = "Select text before starting a review".into();
                } else {
                    let selected = editor.buffer.text[scope.clone()].to_owned();
                    self.review = Some(Review::start(editor, scope, source));
                    self.terminal_visible = false;
                    self.review_request = Some(cx.spawn(async move |view, cx| {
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
                            if let Some(review) = &mut v.review
                                && let Some(editor) =
                                    v.session.tabs.iter_mut().find(|e| review.owns(&e.buffer))
                            {
                                review.finish(&mut editor.buffer, &selected, result);
                                cx.notify();
                            }
                        });
                    }));
                    self.changed(cx);
                    return;
                }
                cx.notify();
            }
            GuiCommand::ToggleReview | GuiCommand::NextReview | GuiCommand::PreviousReview => {
                let editor = self.session.active();
                if let Some(review) = self.review.as_mut().filter(|r| r.owns(&editor.buffer)) {
                    if command == GuiCommand::ToggleReview {
                        review.visible = self.terminal_visible || !review.visible;
                    } else {
                        review.step(editor, command == GuiCommand::NextReview);
                    }
                    if review.visible {
                        self.terminal_visible = false;
                    }
                } else {
                    editor.msg = "No review for this document".into();
                }
                self.changed(cx);
            }
            GuiCommand::ToggleInputOrigins => {
                self.show_input_origins = !self.show_input_origins;
                self.session.active().msg = if self.show_input_origins {
                    "Input origins: orange–violet = paste, blue–teal = review"
                } else {
                    "Input origins hidden"
                }
                .into();
                cx.notify();
            }
            GuiCommand::ZoomIn | GuiCommand::ZoomOut => {
                let step = if matches!(command, GuiCommand::ZoomIn) { 1 } else { -1 };
                self.zoom(step, cx);
            }
            GuiCommand::ClipboardPaste => {
                crate::inline_images::paste(self.session.active(), cx.read_from_clipboard());
                self.changed(cx);
            }
        }
    }
    fn close_tab(&mut self, index: usize, keep_open: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.session.tabs.len() == 1 && self.chat.as_mut().is_some_and(|chat| !chat.flush()) {
            self.session.active().msg = "Chat not saved".into();
            cx.notify();
            return;
        }
        self.session.tabs[index].finish_image_label(false);
        self.autosave.take();
        let active = self.session.panes[self.session.focus] == index;
        if let Err(e) = self.session.close_tab_at(index, &self.file, keep_open) {
            self.session.active().msg = format!("Close failed: {e}");
        } else if self.session.tabs.is_empty() {
            w.remove_window();
            return;
        } else if active {
            self.marked = None;
            self.cell_preedit = None;
        }
        cx.notify();
    }
    fn zoom(&mut self, steps: i8, cx: &mut Context<Self>) {
        self.session.zoom_steps = self.session.zoom_steps.saturating_add(steps).clamp(-5, 14);
        self.changed(cx);
    }
    fn modifiers_changed(&mut self, ev: &ModifiersChangedEvent, cx: &mut Context<Self>) {
        if self.terminal_focus || self.marked.is_some() || !self.session.active().japanese_enabled()
        {
            self.shift_tap = None;
            return;
        }
        let mods = ev.modifiers;
        if mods.shift {
            self.shift_tap =
                Some(self.shift_tap.unwrap_or(true) && mods.number_of_modifiers() == 1);
        } else {
            let tap = take(&mut self.shift_tap) == Some(true) && mods == Modifiers::default();
            let editor = self.session.active();
            if editor.japanese_shift_released()
                || tap
                    && editor.japanese_key(
                        KeyCode::Modifier(ModifierKeyCode::LeftShift),
                        KeyModifiers::NONE,
                    )
            {
                self.changed(cx);
            }
        }
    }
    fn key(&mut self, ev: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        use PrefixCommand::Gui;

        if self.shift_tap.is_some() {
            self.shift_tap = Some(false);
        }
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
        if self.file_browser.is_some() && self.file_browser_focus.is_focused(w) {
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
            && self.marked.is_none()
            && (self.terminal_focus
                || self.session.tabs[self.session.panes[self.session.focus]]
                    .japanese_active_clause()
                    .is_none())
            && self.terminal.as_ref().is_none_or(|t| t.preedit.is_empty())
        {
            self.run_gui(GuiCommand::ToggleTerminal, w, cx);
            w.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.terminal_focus {
            let term = self.terminal.as_ref().unwrap();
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
            if let Some(field) = self.ghosttext_fields.get(&Rc::as_ptr(&editor.buffer.document_id))
            {
                if !ev.is_held {
                    editor.msg = if !field.can_submit {
                        "GhostText: this connection does not support form submission"
                    } else if self.marked.is_some()
                        || self.cell_preedit.is_some()
                        || editor.japanese_preedit().is_some()
                    {
                        "GhostText: finish composing before submitting"
                    } else {
                        let text = &editor.buffer.text;
                        let selection = Selection::from_bytes(text, editor.external_selection());
                        match field
                            .outgoing
                            .try_send(Update::submit_field(text.as_ref().clone(), selection))
                        {
                            Ok(()) => "GhostText: requesting form submission…",
                            Err(TrySendError::Full(_)) => "GhostText: connection busy; try again",
                            Err(TrySendError::Closed(_)) => "GhostText disconnected",
                        }
                    }
                    .into();
                    cx.notify();
                }
                w.prevent_default();
                cx.stop_propagation();
                return;
            }
        }
        if cfg!(feature = "ime")
            && self.marked.is_none()
            && (self.session.active().japanese_enabled()
                || matches!(key.key.as_str(), "f2" | "f13" | "f14"))
        {
            let (code, mods) = japanese_keystroke(key);
            if (ev.is_held && matches!(code, KeyCode::F(2 | 13 | 14)))
                || self.session.japanese_key(code, mods)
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
        let index = s.panes[s.focus];
        let mode = s.tabs[index].mode();
        if self.marked.is_some() {
            return;
        }
        if matches!(mode, Mode::Normal | Mode::Select) {
            if let Some(Gui(command @ (GuiCommand::NextReview | GuiCommand::PreviousReview))) = binding
            {
                self.run_gui(command, w, cx);
                w.prevent_default();
                cx.stop_propagation();
                return;
            }
            if key.modifiers == (Modifiers { alt: true, ..Default::default() })
                && matches!(key.key.as_str(), "a" | "d")
            {
                if !ev.is_held && !self.terminal_visible && let Some(review) = &mut self.review {
                    review.decide(s.active(), key.key == "a");
                    self.changed(cx);
                }
                w.prevent_default();
                cx.stop_propagation();
                return;
            }
        }
        if let Some(PrefixCommand::Workspace(command)) = binding {
            s.run_workspace(command);
            w.prevent_default();
            cx.stop_propagation();
            self.changed(cx);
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
            if code.is_some_and(|k| {
                s.window_key(k, mods) || s.picker_open(k, mods) || s.active().modified_key(k, mods)
            }) {
                w.prevent_default();
                cx.stop_propagation();
                self.changed(cx);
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
        if s.window_key(k, KeyModifiers::NONE) || s.workspace_picker_key(k) {
            self.changed(cx);
            return;
        }
        let shortcut = Builtin::space_shortcut(s.active().pending(), k);
        let binding = PrefixCommand::bound(s.active().pending(), k);
        if shortcut.is_none()
            && s.active()
                .space_key(k, |text| clipboard(cx, &mut self.clipboard, text))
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
        if s.goto_tab(k) {
            self.changed(cx);
            return;
        }
        if s.active().completion_key(k, GuiCommand::NAMES) {
            self.changed(cx);
            return;
        }
        if k == KeyCode::Enter
            && mode == Mode::Files
            && let Some(path) = s.active().picked_path()
        {
            s.active().close_picker();
            if let Err(err) = s.add(Some(path)) {
                s.active().msg = err.to_string();
            }
        } else if shortcut.is_some() || (k == KeyCode::Enter && mode == Mode::Command) {
            let outcome = if let Some(command) = shortcut {
                s.builtin(command, "")
            } else if let Some(command) = GuiCommand::lookup(s.active().cmd.trim()) {
                s.active().finish_command();
                self.run_gui(command, w, cx);
                return;
            } else {
                s.submit_command(&mut self.register, |text| {
                    clipboard(cx, &mut self.clipboard, text)
                })
            };
            match outcome {
                Outcome::Done => (),
                Outcome::QuitAll => {
                    if self.checkpoint(cx) {
                        w.remove_window();
                    }
                    return;
                }
                Outcome::Close { keep_open } => {
                    let index = s.panes[s.focus];
                    self.close_tab(index, keep_open, w, cx);
                    return;
                }
            }
        } else {
            let pane = s.focus;
            let editor = s.active();
            let horizontal = mode == Mode::Normal && editor.pending() == Pending::None
                && editor.external_selection().is_empty();
            editor.key_with_register(k, &mut self.register);
            if horizontal && editor.external_selection().is_empty()
                && matches!(k, KeyCode::Char('h' | 'l') | KeyCode::Left | KeyCode::Right)
            {
                let labels = &mut self.link_labels[pane];
                labels.update(&editor.path, &editor.buffer.text_version, &editor.buffer.text);
                let at = labels.skip_hidden(editor.buffer.head,
                    matches!(k, KeyCode::Char('l') | KeyCode::Right));
                editor.set_external_selection(at..at);
            }
        }
        self.changed(cx);
    }
}
enum MotionOrigin {
    Scroll { row: usize, clipped: f32 },
    Caret(Point<Pixels>),
}

struct Motion {
    version: Rc<()>,
    start: Instant,
    from: MotionOrigin,
}

impl Motion {
    fn caret(pos: Point<Pixels>, version: Rc<()>) -> Self {
        Self { version, start: Instant::now(), from: MotionOrigin::Caret(pos) }
    }
}

impl MotionOrigin {
    fn remaining(&self, elapsed: Duration) -> f32 {
        let ms = elapsed.as_secs_f32() * 1000.;
        match self {
            // VS Code starts 10 ms into a 135 ms ease-out, leaving 125 ms to run.
            Self::Scroll { .. } => ((125. - ms).max(0.) / 135.).powi(3),
            Self::Caret(_) => {
                // CSS ease: cubic-bezier(0.25, 0.1, 0.25, 1). Solve x(t) for
                // elapsed time with Newton's method, then return 1 - y(t).
                let time = (ms / 80.).min(1.);
                let mut t = time;
                for _ in 0..5 {
                    let x = t * (0.75 + t * (t - 0.75));
                    let slope = 0.75 + t * (3. * t - 1.5);
                    t -= (x - time) / slope;
                }
                (1. - t).powi(2) * (1. + 1.7 * t)
            }
        }
    }
}

#[core::prelude::v1::test]
fn caret_and_wheel_follow_vscode_timing() {
    let caret = MotionOrigin::Caret(Point::default());
    let wheel = MotionOrigin::Scroll { row: 0, clipped: 0. };
    assert_eq!(caret.remaining(Duration::ZERO), 1.);
    // The midpoint of the Bézier curve is (0.3125, 0.5375).
    assert!((caret.remaining(Duration::from_millis(25)) - 0.4625).abs() < 0.00001);
    assert_eq!(caret.remaining(Duration::from_millis(80)), 0.);
    assert!((wheel.remaining(Duration::ZERO) - 0.793832).abs() < 0.00001);
    assert!((wheel.remaining(Duration::from_millis(50)) - 0.171468).abs() < 0.00001);
    assert_eq!(wheel.remaining(Duration::from_millis(125)), 0.);
}

fn wheel_steps(delta: ScrollDelta, line_height: f32) -> f32 {
    match delta {
        ScrollDelta::Lines(d) => d.y.clamp(-1., 1.),
        ScrollDelta::Pixels(d) => f32::from(d.y) / line_height,
    }
}

#[derive(Clone, Copy)]
enum FileOrder {
    Name,
    Modified,
    Created,
}

struct BrowserEntry {
    path: PathBuf,
    directory: bool,
    text: OnceCell<bool>,
    folded_name: OnceCell<Box<str>>,
}

impl BrowserEntry {
    fn matches(&self, query: &str) -> bool {
        if !query.is_empty() {
            let name = self.folded_name.get_or_init(|| {
                self.path.file_name().unwrap().to_string_lossy().to_lowercase().into_boxed_str()
            });
            if !name.contains(query) {
                return false;
            }
        }
        self.directory || *self.text.get_or_init(|| {
            fs::File::open(&self.path).ok().is_some_and(|mut file| text_file_prefix(&mut file).is_some())
        })
    }
}

struct FileBrowser {
    dir: PathBuf,
    entries: Result<Vec<BrowserEntry>>,
    order: FileOrder,
    scroll: ScrollHandle,
    selected: usize,
    filter: String,
    editing_filter: Option<Box<Editor>>,
    marked: Option<Range<usize>>,
    expanded: bool,
    preview: Option<FilePreview>,
}

struct FilePreview {
    path: PathBuf,
    text: SharedString,
    spans: Vec<(Range<usize>, usize)>,
}

impl FilePreview {
    fn read(path: PathBuf) -> Self {
        let bytes = fs::File::open(&path).ok().and_then(|mut file| {
            let mut bytes = text_file_prefix(&mut file)?;
            if bytes.len() == 512 {
                file.take(8192 - 512).read_to_end(&mut bytes).ok()?;
            }
            Some(bytes)
        });
        let mut spans = Vec::new();
        let text = match bytes.as_deref() {
            None => "Preview unavailable".into(),
            Some([]) => "Empty file".into(),
            Some(bytes) => {
                let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n")
                    .replace(|c: char| c != '\n' && c.is_control(), " ");
                if is_markdown(&path) {
                    spans = highlight_scopes(&text, 0..text.len());
                }
                text.into()
            }
        };
        Self { path, text, spans }
    }
}

#[core::prelude::v1::test]
fn preview_highlights_only_markdown_at_displayed_byte_offsets() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["notes.md", "notes.MARKDOWN", "notes.txt"] {
        let path = dir.path().join(name);
        fs::write(&path, "日本語\r\n\r\n`code`").unwrap();
        let preview = FilePreview::read(path);
        assert_eq!(preview.text.as_ref(), "日本語\n\n`code`");
        if name == "notes.txt" {
            assert!(preview.spans.is_empty());
        } else {
            let theme = untitled_core::theme::Appearance::Light.theme(false);
            let at = preview.text.find("code").unwrap();
            let (_, scope) = preview.spans.iter().find(|(r, _)| r.contains(&at)).unwrap();
            assert_eq!(theme.syntax[*scope].fg, theme["markup.raw"].fg);
        }
    }
}

impl FileBrowser {
    fn read(dir: PathBuf, order: FileOrder) -> Self {
        let entries = std::fs::read_dir(&dir).map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
                .filter_map(|entry| {
                    let path = entry.path();
                    let kind = entry.file_type().ok()?;
                    let directory = kind.is_dir() || kind.is_symlink() && path.is_dir();
                    (directory || kind.is_file() || kind.is_symlink() && path.is_file())
                        .then_some(BrowserEntry {
                            path,
                            directory,
                            text: OnceCell::new(),
                            folded_name: OnceCell::new(),
                        })
                })
                .collect()
        });
        let mut browser = Self {
            dir,
            entries,
            order,
            scroll: ScrollHandle::new(),
            selected: 0,
            filter: String::new(),
            editing_filter: None,
            marked: None,
            expanded: false,
            preview: None,
        };
        browser.sort(order);
        browser
    }

    fn sort(&mut self, order: FileOrder) {
        self.order = order;
        if let Ok(entries) = &mut self.entries {
            entries.sort_unstable_by(|a, b| {
                b.directory.cmp(&a.directory).then_with(|| a.path.cmp(&b.path))
            });
            if !matches!(order, FileOrder::Name) {
                // Keep directories and equal or unavailable timestamps in name order.
                let first_file = entries.partition_point(|entry| entry.directory);
                entries[first_file..].sort_by_cached_key(|entry| {
                    Reverse(fs::metadata(&entry.path).ok().and_then(|metadata| match order {
                        FileOrder::Modified => metadata.modified().ok(),
                        FileOrder::Created => metadata.created().ok(),
                        FileOrder::Name => None,
                    }))
                });
            }
        }
    }

    fn query(&self) -> &str {
        self.editing_filter.as_ref().map_or(&self.filter, |prompt| &prompt.cmd)
    }

    fn visible(&self) -> impl Iterator<Item = (bool, &Path)> {
        let query = self.query().to_lowercase();
        let parent = self.dir.parent().filter(|_| query.is_empty()).map(|path| (true, path));
        let entries = self.entries.iter().flatten()
            .filter(move |entry| entry.matches(&query))
            .map(|entry| (entry.directory, entry.path.as_path()));
        parent.into_iter().chain(entries)
    }
}

#[core::prelude::v1::test]
fn browser_filters_names_before_inspecting_files() {
    let dir = tempfile::tempdir().unwrap();
    let note = dir.path().join("Ａ猫.md");
    let other = dir.path().join("B.md");
    fs::write(&note, "猫").unwrap();
    fs::write(&other, "\0").unwrap();
    let mut browser = FileBrowser::read(dir.path().into(), FileOrder::Name);
    assert_eq!(browser.visible().next(), Some((true, dir.path().parent().unwrap())));
    browser.filter = "ａ猫".into();
    assert_eq!(browser.visible().collect::<Vec<_>>(), [(false, note.as_path())]);
    fs::write(&other, "now text").unwrap();
    browser.sort(FileOrder::Modified);
    browser.filter = "b".into();
    assert_eq!(browser.visible().collect::<Vec<_>>(), [(false, other.as_path())]);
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
        self.watch.track(&self.session.tabs);
        if self.marked.is_none()
            && let Some(path) = self.deferred_disk.take()
            && refresh(&mut self.session.tabs, &HashSet::from([path]))
        {
            self.changed(cx);
        }
        let (cell_width, line_height) = self.cell_metrics(w);
        self.ime_caret.set(None);
        let mut image_assets = HashMap::new();
        self.previews.sync(&self.session.tabs);
        let s = &mut self.session;
        let index = s.panes[s.focus];
        let sz = w.viewport_size();
        let viewport_width = f32::from(sz.width);
        let sidebar_max = (viewport_width - FILE_BROWSER_SPLITTER).max(0.) * 0.6;
        let sidebar_min = 120_f32.min(sidebar_max);
        let chat = self.chat.as_mut().filter(|c| c.visible);
        let has_sidebar = self.file_browser.is_some() || chat.is_some();
        let sidebar_width = if has_sidebar {
            self.file_browser_resize.as_ref().map(|resize| resize.width)
                .or(self.file_browser_width)
                .unwrap_or_else(|| if chat.is_some() { 420. } else { (viewport_width * 0.28).min(240.) })
                .clamp(sidebar_min, sidebar_max)
        } else { 0. };
        let sidebar_space = if has_sidebar { sidebar_width + FILE_BROWSER_SPLITTER } else { 0. };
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
        let width = w.viewport_size().width;
        let previous = self.revealed_tab.replace((index, width));
        if previous.map(|(i, _)| i) != Some(index) {
            self.tab_strip.scroll_to_item(index);
        }
        if previous.map(|(_, w)| w) != Some(width) {
            // The scroll handle gets its new viewport bounds during prepaint.
            cx.on_next_frame(w, |v, _, cx| {
                v.tab_strip.scroll_to_item(v.session.panes[v.session.focus]);
                cx.notify();
            });
        }
        let tab_wheel =
            move |v: &mut Self, ev: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>| {
                let n = v.session.tabs.len();
                if ev.modifiers.control
                    || n < 2
                    || v.marked.is_some()
                    || v.terminal.as_ref().is_some_and(|t| !t.preedit.is_empty())
                {
                    return;
                }
                v.tab_scroll += wheel_steps(ev.delta, line_height);
                let steps = v.tab_scroll as isize;
                if steps != 0 {
                    v.tab_scroll -= steps as f32;
                    v.session.active().cancel_japanese();
                    let index = &mut v.session.panes[v.session.focus];
                    *index = (*index as isize - steps).rem_euclid(n as isize) as usize;
                    v.terminal_focus = false;
                    v.changed(cx);
                }
            };
        let mut bar = div()
            .id("tab-strip")
            .overflow_x_scroll()
            .track_scroll(&self.tab_strip)
            .flex()
            .when(CAPTION_TABS, |bar| bar.on_mouse_down(MouseButton::Left, drag_window))
            .min_w_0()
            .h(px(tab_height(line_height)))
            .line_height(px(tab_height(line_height)))
            .bg(rgb(inactive.bg.unwrap()));
        bar.style().restrict_scroll_to_axis = Some(true);
        for (i, e) in s.tabs.iter().enumerate() {
            let tab = if i == index { active } else { inactive };
            let title = e.title();
            let host = title.strip_prefix('👻').filter(|_| e.ghosttext_source.is_some());
            let fg = rgb(tab.fg.unwrap());
            let favicon = e.ghosttext_connected.then(|| {
                self.ghosttext_fields.get(&Rc::as_ptr(&e.buffer.document_id))?.favicon.clone()
            }).flatten();
            let has_favicon = favicon.is_some();
            bar = bar.child(
                div()
                    .id(("editor-tab", i))
                    .flex_none()
                    .whitespace_nowrap()
                    .px_3()
                    .bg(rgb(tab.bg.unwrap()))
                    .text_color(fg)
                    .when_some(favicon, |tab, icon| {
                        tab.flex().items_center().child(img(icon).size(px(16.)).mr_1())
                    })
                    .when(host.is_some() && !has_favicon, |tab| {
                        tab.flex().child(
                            div()
                                .relative()
                                .child(div().when(!e.ghosttext_connected, |d| d.opacity(0.5)).child("👻"))
                                .when(!e.ghosttext_connected, |icon| {
                                    icon.child(
                                        canvas(
                                            |_, _, _| (),
                                            move |b, (), w, _| {
                                                let center = b.center();
                                                let mut slash = PathBuilder::stroke(px(1.5));
                                                slash.move_to(center + point(px(-6.), px(6.)));
                                                slash.line_to(center + point(px(6.), px(-6.)));
                                                if let Ok(path) = slash.build() {
                                                    w.paint_path(path, fg);
                                                }
                                            },
                                        )
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .size_full(),
                                    )
                                }),
                        )
                    })
                    .child(format!(
                        "{}{}{}",
                        host.unwrap_or(&title),
                        if e.buffer.dirty { " •" } else { "" },
                        if e.disk_conflict { " [disk!]" } else { "" }
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _, w, cx| {
                            v.marked = None;
                            v.cell_preedit = None;
                            v.terminal_focus = false;
                            v.session.active().cancel_japanese();
                            v.session.panes[v.session.focus] = i;
                            v.handle.focus(w);
                            v.changed(cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |v, _, w, cx| {
                            w.prevent_default();
                            cx.stop_propagation();
                            v.close_tab(i, true, w, cx);
                        }),
                    ),
            );
        }
        let bar = div()
            .flex()
            .min_w_0()
            .when(!CAPTION_TABS, Styled::flex_none)
            .when(!CAPTION_TABS, |bar| bar.on_scroll_wheel(cx.listener(tab_wheel)))
            .bg(rgb(inactive.bg.unwrap()))
            .child(bar)
            .child(
                div()
                    .id("new-scratch-tab")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(px(28.))
                    .h(px(tab_height(line_height)))
                    .cursor_pointer()
                    .text_color(rgb(inactive.fg.unwrap()))
                    .hover(move |s| {
                        s.bg(rgb(active.bg.unwrap())).text_color(rgb(active.fg.unwrap()))
                    })
                    .child(button_glyph("+"))
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.marked = None;
                        v.cell_preedit = None;
                        v.terminal_focus = false;
                        v.session.active().cancel_japanese();
                        v.session.builtin(Builtin::New, "");
                        v.handle.focus(w);
                        v.changed(cx);
                    })),
            );
        let browser_border = rgb(theme["ui.window"].fg.unwrap());
        let mut overlay = None;
        let sidebar = self.file_browser.as_mut().map(|browser| {
            let focused = self.file_browser_focus.is_focused(w);
            browser.expanded &= focused;
            let focus = self.file_browser_focus.clone();
            let view = cx.entity();
            let candidates = browser.editing_filter.as_mut().filter(|_| focused)
                .map(|prompt| prompt.menu_rows(6, true)).unwrap_or_default();
            let row = |directory, path: &Path, selected| {
                let label = if path == browser.dir.parent().unwrap_or(&browser.dir) {
                    "../".into()
                } else {
                    let name = path.file_name().unwrap().to_string_lossy().replace(char::is_control, "�");
                    let suffix = if directory { "/" } else { "" };
                    format!("{name}{suffix}")
                };
                let path = path.to_owned();
                div()
                    .id(Arc::<Path>::from(path.as_path()))
                    .flex_none()
                    .px_3()
                    .truncate()
                    .cursor_pointer()
                    .when(directory, |row| {
                        row.text_color(rgb(theme["ui.statusline.normal"].fg.unwrap()))
                    })
                    .when(selected, |row| row.bg(rgb(active.bg.unwrap())).text_color(rgb(active.fg.unwrap())))
                    .when(!selected, |row| {
                        row.hover(move |style| style.bg(rgb(theme["ui.cursorline"].bg.unwrap())))
                    })
                    .child(label)
                    .on_click(cx.listener(move |v, _, w, cx| v.open_browser_entry(&path, directory, w, cx)))
            };
            let mut entries = div().id("file-list").flex().flex_col().min_h_0()
                .overflow_y_scroll().track_scroll(&browser.scroll);
            let first = (-f32::from(browser.scroll.offset().y) / line_height) as usize;
            let rows = (f32::from(sz.height) / line_height).ceil() as usize;
            // Keep the current viewport and one screen ahead available to wheel scrolling.
            let limit = first.max(browser.selected) + 2 * rows;
            let mut preview_path = None;
            for (i, (directory, path)) in browser.visible().take(limit).enumerate() {
                let selected = if focused { i == browser.selected } else { !directory && path == s.tabs[index].path };
                if browser.expanded && selected && !directory {
                    preview_path = Some(path.to_owned());
                }
                entries = entries.child(row(directory, path, selected));
            }
            if let Err(err) = &browser.entries {
                entries = entries.child(div().px_3().child(format!("Cannot read folder: {err}")));
            }
            if browser.preview.as_ref().map(|p| &p.path) != preview_path.as_ref() {
                browser.preview = preview_path.map(FilePreview::read);
            }
            if browser.expanded {
                let file = browser.preview.as_ref();
                let title = file.map_or_else(|| "Preview".into(), |p| {
                    p.path.file_name().unwrap().to_string_lossy().replace(char::is_control, "�")
                });
                let text = file.map_or_else(|| StyledText::new("Select a file with j/k"), |p| {
                    StyledText::new(p.text.clone()).with_highlights(markdown::highlights(&p.spans, theme))
                });
                overlay = Some(div().absolute().top_0().right_0().h_full().w(relative(0.7))
                    .flex().flex_col().occlude().overflow_hidden()
                    .border_l_1().border_color(browser_border)
                    .bg(rgb(inactive.bg.unwrap())).text_color(rgb(inactive.fg.unwrap()))
                    .child(div().flex_none().px_3().truncate().bg(rgb(active.bg.unwrap()))
                        .text_color(rgb(active.fg.unwrap())).child(title))
                    .child(div().id(file.map_or_else(|| ElementId::from("file-preview"), |p| {
                            ElementId::from(Arc::<Path>::from(p.path.as_path()))
                        })).flex_1().min_h_0().p_3().overflow_y_scroll()
                        .child(text))
                    .child(div().flex_none().px_3().truncate().border_t_1().border_color(browser_border)
                        .child("Preview  ·  j/k  ·  Esc to close")));
            }
            div()
                .id("file-browser")
                .track_focus(&self.file_browser_focus)
                .flex().flex_col().flex_none().w(px(sidebar_width)).min_h_0().overflow_hidden()
                .bg(rgb(inactive.bg.unwrap())).text_color(rgb(inactive.fg.unwrap()))
                .on_mouse_down(MouseButton::Left, cx.listener(|v, _, w, cx| {
                    if v.marked.is_none() && !v.terminal.as_ref().is_some_and(|t| !t.preedit.is_empty()) {
                        v.file_browser_focus.focus(w);
                        cx.notify();
                    }
                }))
                .when(browser.editing_filter.is_some() || !browser.query().is_empty(), |d| {
                    let label = browser.editing_filter.as_ref().filter(|_| focused).map_or_else(
                        || format!("/{}", browser.query()),
                        |prompt| prompt.command_line().replacen("Files: ", "/", 1),
                    );
                    d.child(div().relative().flex_none().px_3().truncate()
                        .child(label)
                        .when(focused && browser.editing_filter.is_some(), |prompt| {
                            prompt.child(canvas(|_, _, _| (), move |bounds, (), w, cx| {
                                w.handle_input(&focus, ElementInputHandler::new(bounds, view), cx);
                            }).absolute().top_0().left_0().size_full())
                        }))
                })
                .children(candidates.into_iter().map(|(label, selected, _)| {
                    let style = theme[if selected { "ui.menu.selected" } else { "ui.menu" }];
                    div().flex_none().px_3().truncate().bg(rgb(style.bg.unwrap()))
                        .text_color(rgb(style.fg.unwrap())).child(label)
                }))
                .child(entries)
                .child(div().mt_auto().flex_none().px_3().truncate()
                    .border_t_1().border_color(browser_border).child(match browser.order {
                        FileOrder::Name => "Sort: Name",
                        FileOrder::Modified => "Sort: Modified",
                        FileOrder::Created => "Sort: Created",
                    }))
        }).or_else(|| chat.map(|chat| chat.panel(
            &self.file_browser_focus, sidebar_width, cell_width, theme, w, cx,
        )));
        let stacked = s.split && s.horizontal;
        let mut panes = div().relative().flex().flex_1().min_h_0().min_w_0().when(stacked, Styled::flex_col);
        let count = if s.split { 2 } else { 1 };
        let review = self
            .review
            .as_mut()
            .filter(|r| !self.terminal_visible && r.visible && r.owns(&s.tabs[index].buffer))
            .map(|r| {
                r.follow_cursor(s.tabs[index].buffer.head);
                &*r
            });
        let show_panel = self.terminal_visible || review.is_some();
        let viewport_height = f32::from(sz.height);
        let available = (viewport_height - tab_space - PANEL_SPLITTER).max(0.);
        // Reserve room for the editor's status line and text in each split. At extreme
        // heights, share the remaining space when both minimums cannot fit.
        let editor_min = line_height * if stacked { 8. } else { 4. };
        let panel_max = available - editor_min.min(available * 0.55);
        let panel_min = (3. * line_height).min(panel_max);
        let panel_height = if show_panel {
            let saved = if self.terminal_visible {
                self.panel_heights.terminal
            } else {
                self.panel_heights.review
            };
            self.panel_resize
                .filter(|r| r.terminal == self.terminal_visible)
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
        let mut clock_refresh = None;
        let mut keyboard_caret = None;
        for p in 0..count {
            let tab = s.panes[p];
            let e = &mut s.tabs[tab];
            static WIDE_GLYPHS: &[(char, char)] = include!(concat!(env!("OUT_DIR"), "/wide.rs"));
            e.buffer.index.set_wide_glyphs(WIDE_GLYPHS);
            e.buffer.index.set_wrap_indent(WRAP_INDENT);
            e.rows = rows;
            let menu_rows = if p == s.focus && !self.terminal_focus {
                e.menu_rows(rows, true)
            } else {
                Vec::new()
            };
            let margin = e.buffer.index.gutter(&e.buffer.text, cols);
            e.wrap_cols = cols - margin;
            let original = e.buffer.index.layout(&e.buffer.text, e.wrap_cols);
            let head = &original.at(e.buffer.head);
            let cursorlines: HashSet<_> =
                e.buffer.spans.cursors(&original).map(|(c, _)| c.line).collect();
            e.top = e.top.min(head.row).max((head.row + 1).saturating_sub(rows));
            let ime = p == s.focus && !self.terminal_focus && e.japanese_enabled();
            let display = ime.then(|| e.japanese_display(&original)).flatten();
            let labels = &mut self.link_labels[p];
            labels.update(&e.path, &e.buffer.text_version, &e.buffer.text);
            let compact = e.mode() == Mode::Normal && e.external_selection().is_empty()
                && !labels.is_empty();
            let label_layout = compact.then(|| {
                labels.index.set_wide_glyphs(WIDE_GLYPHS);
                labels.index.set_wrap_indent(WRAP_INDENT);
                labels.index.layout(&labels.text, e.wrap_cols)
            });
            let display_at = |at| if compact { labels.display_at(at) } else { at };
            let cursors: HashMap<_, _> = e.buffer.spans.cursors(&original)
                .map(|(c, p)| (display_at(c.at), p)).collect();
            let primary = display
                .as_ref()
                .map_or_else(|| display_at(e.buffer.head)..display_at(e.buffer.head), |d| d.primary.clone());
            let clause = display.as_ref().and_then(|d| d.clause.as_ref());
            let active_clause = clause.map(|r| primary.start + r.start..primary.start + r.end);
            let layout = display.as_ref().map(|d| d.layout());
            let cells = layout.as_ref().or(label_layout.as_ref()).unwrap_or(&original);
            let caret = cells.at(active_clause.as_ref().map_or(primary.end, |r| r.end));
            let anchor = active_clause.as_ref().map(|r| cells.at(r.start));
            let panel_line = active_clause.as_ref().map_or(caret.row, |r| {
                let last = cells.text[r.clone()]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(at, _)| at);
                cells.at(r.start + last).row.min(caret.row)
            });
            let menu_height = if anchor.is_some() { menu_rows.len() } else { 0 };
            let padding = if panel_line == cells.last_row() { EOF_PADDING } else { 0 };
            let reserved = menu_height.max(padding).min(rows - 1);
            let first_row = if compact { cells.at(display_at(original.row_start(e.top))).row } else { e.top };
            let mut top = first_row.max((panel_line + 1).saturating_sub(rows - reserved));
            let source = |at| if compact { (labels.source_at(at), None) } else {
                display.as_ref().map_or((at, None), |d| d.source(at))
            };
            let boundary = |at| if compact { labels.source_boundary(at) } else { source(at).0 };
            let links = &mut self.image_links[p];
            links.update(&e.path, &e.buffer.text_version, &e.buffer.text);
            let motion = &mut self.motion[p];
            let remaining = motion.as_ref().map_or(0., |m| m.from.remaining(m.start.elapsed()));
            if remaining == 0. || display.is_some() || self.marked.is_some()
                || motion.as_ref().is_some_and(|m| !Rc::ptr_eq(&m.version, &e.buffer.text_version))
            {
                *motion = None;
            }
            let scroll = match motion.as_ref().map(|m| &m.from) {
                Some(MotionOrigin::Scroll { row, clipped }) => {
                    // Limit image lookups when many wheel events arrive between frames.
                    let from = (*row).clamp(top.saturating_sub(rows), (top + rows).min(cells.last_row()));
                    Some((from, if from == *row { *clipped } else { 0. }))
                }
                _ => None,
            };
            let previous = scroll.map_or(top, |(row, _)| row);
            let mut image_rows = ImageRows::default();
            if rows > IMAGE_HEIGHT && !links.is_empty() {
                // Keeping the caret visible can expose more rows below it.
                let end = panel_line.max(top).max(previous) + rows + 1;
                for row in top.min(previous)..end.min(cells.last_row() + 1) {
                    if row == panel_line && rows - reserved <= IMAGE_HEIGHT {
                        continue;
                    }
                    let mut glyphs = cells.cells_from_row(row).take_while(|c| c.row == row);
                    let first = glyphs.next().unwrap();
                    if !first.line_start {
                        continue;
                    }
                    let end = if row == cells.last_row() {
                        cells.text.len()
                    } else {
                        cells.row_start(row + 1)
                    };
                    let Some((start, target)) = links.at_row(boundary(first.at), boundary(end)) else {
                        continue;
                    };
                    let Some(cell) = std::iter::once(first)
                        .chain(glyphs)
                        .find(|c| if compact { c.at == display_at(start) } else { source(c.at) == (start, None) })
                    else {
                        continue;
                    };
                    let left = cell.col as f32 * cell_width;
                    let available = e.wrap_cols as f32 * cell_width - left;
                    if available < cell_width {
                        continue;
                    }
                    let state = image_assets
                        .entry(target.clone())
                        .or_insert_with(|| match w.use_asset::<Thumbnail>(target, cx) {
                            None => ThumbnailState::Loading,
                            Some(Err(error)) => ThumbnailState::Failed(error),
                            Some(Ok(image)) => ThumbnailState::Ready(image),
                        })
                        .clone();
                    let width = match &state {
                        ThumbnailState::Ready(image) => {
                            let size = image.size(0);
                            IMAGE_HEIGHT as f32 * line_height * size.width.0 as f32
                                / size.height.0 as f32
                        }
                        ThumbnailState::Failed(_) => 11. * cell_width,
                        ThumbnailState::Loading => 21. * cell_width,
                    };
                    image_rows.0.push(InlineImage { row, left, width: width.min(available), state });
                }
            }
            let heading_at = |row| {
                if rows - reserved <= IMAGE_HEIGHT + 1 {
                    return None;
                }
                labels.sticky_heading(boundary(cells.row_start(row)))
            };
            let height = |row| rows - usize::from(heading_at(row).is_some());
            while top < panel_line
                && image_rows.row_top(panel_line + 1) - image_rows.row_top(top) > height(top) - reserved
            {
                top += 1;
            }
            let top_y = image_rows.row_top(top);
            let target_rows = image_rows.row_at(top_y + height(top) - 1) + 1 - top;
            if compact {
                e.top = original.at(boundary(cells.row_start(top))).row;
                e.rows = height(top);
            } else if display.is_none() {
                e.top = top;
                e.rows = target_rows;
            }
            let (top, clipped) = if let Some((from, clip)) = scroll {
                w.request_animation_frame();
                image_rows.scroll_frame(from, clip, top, remaining)
            } else {
                (top, 0.)
            };
            let sticky = heading_at(top);
            let sticky_rows = usize::from(sticky.is_some());
            let rows = rows - sticky_rows;
            let top_y = image_rows.row_top(top);
            let rows = image_rows.row_at(top_y + rows + clipped.ceil() as usize - 1) + 1 - top;
            let painted_top = if compact { original.at(boundary(cells.row_start(top))).row } else { top };
            let image_rows = Rc::new(image_rows);
            let visible = cells.visible_bytes(top, rows);
            let visible = source(visible.start).0..source(visible.end).0;
            let mut hits = (display.is_some() || compact).then(|| vec![Vec::new(); rows]);
            let colors = &mut self.colors[p];
            let json = is_json(&e.path);
            let same_version = colors
                .version
                .as_ref()
                .is_some_and(|v| Rc::ptr_eq(v, &e.buffer.text_version));
            if colors.json != json || colors.visible != visible || !same_version {
                let text = &e.buffer.text[visible.clone()];
                if colors
                    .document
                    .as_ref()
                    .is_some_and(|id| Rc::ptr_eq(id, &e.buffer.document_id))
                    && colors.json == json
                    && colors.visible.start < visible.end
                    && visible.start < colors.visible.end
                {
                    if !same_version {
                        colors.retain_lines(text, visible.start);
                    } else {
                        colors.spans.retain_mut(|(r, _)| {
                            r.start = r.start.max(visible.start);
                            r.end = r.end.min(visible.end);
                            r.start < r.end
                        });
                    }
                } else {
                    colors.spans.clear();
                }
                colors.text.clear();
                colors.text.push_str(text);
                colors.document = Some(e.buffer.document_id.clone());
                colors.json = json;
                colors.visible = visible.clone();
                colors.version = Some(e.buffer.text_version.clone());
                colors.ready = false;
            }
            if !visible.is_empty() && !colors.ready && !colors.busy {
                colors.busy = true;
                let version = e.buffer.text_version.clone();
                let text = Arc::clone(&e.buffer.text);
                let range = visible.clone();
                let job = cx
                    .background_executor()
                    .spawn(async move { highlight_file_scopes(&text, range, json) });
                cx.spawn(async move |view, cx| {
                    let spans = job.await;
                    let _ = view.update(cx, |v, cx| {
                        let colors = &mut v.colors[p];
                        colors.busy = false;
                        if colors.json == json
                            && colors.visible == visible
                            && colors.version.as_ref().is_some_and(|id| Rc::ptr_eq(id, &version))
                        {
                            colors.spans = spans;
                            colors.ready = true;
                        }
                        // If the result was stale, render schedules only the latest request.
                        cx.notify();
                    });
                })
                .detach();
            }
            let spans = &colors.spans;
            let marks = review
                .filter(|r| r.owns(&e.buffer))
                .map_or_else(Vec::new, Review::marks);
            let divider = s.split && !stacked && p == 1;
            let inset = if divider { px(12.) } else { px(13.) };
            let new_row = || div().flex().flex_none().pl(inset).h(px(line_height));
            let finish_row = |line: Div, row| {
                if let Some(image) = image_rows.image(row) {
                    let height = px(line_height * IMAGE_HEIGHT as f32);
                    let width = px(image.width);
                    let preview = match &image.state {
                        ThumbnailState::Ready(image) => img(image.clone())
                            .grayscale(true).w(width).h(height).into_any_element(),
                        state => div()
                            .w(width)
                            .h(height)
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .bg(rgb(theme["ui.menu"].bg.unwrap()))
                            .text_color(rgb(theme["ui.menu"].fg.unwrap()))
                            .child(div().truncate().child(match state {
                                ThumbnailState::Failed(error) => error.to_string(),
                                _ => "Loading image…".into(),
                            }))
                            .into_any_element(),
                    };
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .child(
                            div()
                                .flex_none()
                                .h(height)
                                .pl(inset + px(margin as f32 * cell_width + image.left))
                                .child(preview),
                        )
                        .child(line)
                } else {
                    line
                }
            };
            let mut body = div().absolute().left_0().right_0().top(px(-clipped * line_height));
            let gutter = |label: String, selected: bool| {
                div()
                    .flex_none()
                    .w(px(cell_width * margin as f32))
                    .pr(px(cell_width))
                    .text_right()
                    .text_color(rgb(theme
                        [if selected { "ui.linenr.selected" } else { "ui.linenr" }]
                    .fg
                    .unwrap()))
                    .child(label)
            };
            let mut line = new_row();
            let mut row = top;
            let mut cursor_position = None;
            let mut moving_cursor = None;
            // The normal-mode block also owns a one-character selection. Don't flash
            // a second block at the destination while the cursor is moving.
            let moving_block = matches!(motion, Some(Motion { from: MotionOrigin::Caret(_), .. }))
                && e.mode() == Mode::Normal && e.external_selection().is_empty();
            let mut run: Option<(&str, Div)> = None;
            let origin_colors = self.show_input_origins.then(|| {
                [
                    ("input.origin.paste", "input.origin.paste.end"),
                    ("input.origin.review", "input.origin.review.end"),
                ]
                .map(|(start, end)| (rgb(theme[start].fg.unwrap()), rgb(theme[end].fg.unwrap())))
            });
            for c in cells.cells_from_row(top).take_while(|c| c.row < top + rows) {
                let (byte, local) = source(c.at);
                let composing = local.is_some();
                if let Some(hits) = &mut hits {
                    hits[c.row - top].push((c.col, byte));
                }
                let run_style =
                    if let Some(local) = local {
                        let active = clause.is_none_or(|r| r.contains(&local));
                        Some(if active { "ui.menu.selected" } else { "ui.menu" })
                    } else if p == s.focus && !(moving_block && c.at == primary.start) {
                        e.buffer.highlight_with_carets(byte, e.mode() != Mode::Insert).map(
                            |primary| if primary { "ui.selection.primary" } else { "ui.selection" },
                        )
                    } else {
                        None
                    };
                let run_style = run_style.or_else(|| (compact && labels.contains(c.at)).then_some("ui.menu"));
                if run
                    .as_ref()
                    .is_some_and(|(style, _)| c.row != row || Some(*style) != run_style)
                    && let Some((_, background)) = run.take()
                {
                    line = line.child(background);
                }
                if c.row != row {
                    body = body.child(finish_row(line, row));
                    line = new_row();
                    row = c.row;
                }
                if p == s.focus && c.row_start && cursorlines.contains(&c.line) {
                    line = line.bg(rgb(theme[if c.line == head.line {
                        "ui.cursorline"
                    } else {
                        "ui.cursorline.secondary"
                    }]
                    .bg
                    .unwrap()));
                }
                if c.row_start && margin > 0 {
                    let selected = c.line == head.line;
                    let label =
                        if c.line_start { c.number(head.line).to_string() } else { String::new() };
                    line = line.child(gutter(label, selected));
                }
                if c.row_start && c.col > 0 {
                    line = line.child(div().flex_none().w(px(cell_width * c.col as f32)));
                }
                let mark = whitespace_mark(&c, cells.text);
                let mut glyph = div()
                    .flex_none()
                    .w(px(cell_width * c.width as f32))
                    .child(mark.map_or_else(|| SharedString::from(c.glyph.to_owned()), SharedString::from));
                if !composing && mark.is_some() {
                    glyph = glyph.text_color(rgb(theme["ui.virtual.indent-guide"].fg.unwrap()));
                } else if !composing
                    && let Some((range, style)) =
                        spans.get(spans.partition_point(|(r, _)| r.end <= byte))
                    && range.contains(&byte)
                {
                    let style = theme.syntax[*style];
                    if let Some(fg) = style.fg {
                        glyph = glyph.text_color(rgb(fg));
                    }
                    if style.bold {
                        glyph = glyph.font_weight(FontWeight::BOLD);
                    }
                    if style.underline {
                        glyph = glyph.underline();
                    }
                    if style.strikethrough {
                        glyph = glyph.line_through();
                    }
                }
                if run_style.is_none() && !composing {
                    if mark.is_none()
                        && let Some(colors) = origin_colors
                        && let Some((start, end)) = (match e.buffer.input_origin(byte) {
                            Some(InputOrigin::Paste) => Some(colors[0]),
                            Some(InputOrigin::Review) => Some(colors[1]),
                            _ => None,
                        })
                    {
                        // Anchor the gradient to visual columns, not to the length of an edit.
                        let t = (c.col as f32 / (cols - margin).saturating_sub(1).max(1) as f32)
                            .min(1.);
                        glyph = glyph.text_color(Rgba {
                            r: start.r + (end.r - start.r) * t,
                            g: start.g + (end.g - start.g) * t,
                            b: start.b + (end.b - start.b) * t,
                            a: 1.,
                        });
                    }
                    let matching = marks.iter().filter(|(range, _)| range.contains(&byte));
                    if let Some(active) = matching.map(|(_, active)| *active).max() {
                        let style = theme[if active { "review.active" } else { "review.mark" }];
                        if let Some(bg) = style.bg {
                            glyph = glyph.bg(rgb(bg));
                        } else if let Some(fg) = style.fg {
                            glyph = glyph.relative().child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .bottom(px(2.))
                                    .h(px(1.))
                                    .bg(rgb(fg)),
                            );
                        }
                    }
                }
                if let Some(key) = run_style {
                    let style = theme[key];
                    let ink = rgb(if compact && key == "ui.menu" {
                        theme["markup.link.text"].fg.unwrap_or_else(|| style.fg.unwrap())
                    } else {
                        style.fg.unwrap()
                    });
                    run.get_or_insert_with(|| {
                        let background = div().flex().flex_none().bg(rgb(style.bg.unwrap()));
                        // Paint one line across the run, not one text decoration per glyph.
                        let background = background.when(composing, |run| {
                            run.relative().child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .bottom(px(2.))
                                    .h(px(1.))
                                    .bg(ink),
                            )
                        });
                        (key, background)
                    });
                    glyph = glyph.text_color(ink);
                }
                if p == s.focus
                    && let Some(primary) = if display.is_some() && c.at == caret.at {
                        Some(true)
                    } else if !composing {
                        cursors
                            .get(&(if compact { c.at } else { byte }))
                            .copied()
                            .filter(|primary| !primary || display.is_none())
                    } else {
                        None
                    }
                {
                    let style = theme[if primary { "ui.cursor.primary" } else { "ui.cursor" }];
                    let ink = if ime && e.mode() == Mode::Insert {
                        rgb(theme["ui.menu.selected"].bg.unwrap())
                    } else {
                        rgb(style.bg.unwrap())
                    };
                    if primary && scroll.is_none() && display.is_none() && self.marked.is_none()
                        && e.mode().status_label().is_some()
                    {
                        let target = point(
                            inset + px((margin + c.col) as f32 * cell_width),
                            px((image_rows.text_top(row) - top_y) as f32 * line_height),
                        );
                        cursor_position = Some(target);
                        if let Some(Motion { from: MotionOrigin::Caret(from), .. }) = motion
                            && *from != target
                        {
                            let pos = target + (*from - target) * remaining;
                            cursor_position = Some(pos);
                            let width = cell_width * c.width as f32;
                            let (width, height) = match e.mode() {
                                Mode::Insert => (2., line_height),
                                Mode::Select => (width, 3.),
                                _ => (width, line_height),
                            };
                            moving_cursor = Some(div().absolute().left(pos.x)
                                .top(pos.y + px(line_height - height))
                                .w(px(width)).h(px(height)).bg(ink).opacity(0.8));
                            w.request_animation_frame();
                        }
                    }
                    glyph = match e.mode() {
                        _ if primary && moving_cursor.is_some() => glyph,
                        Mode::Insert => glyph.relative().child(
                            div().absolute().top_0().bottom_0().left_0().w(px(2.)).bg(ink),
                        ),
                        Mode::Select => glyph.relative().child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_0()
                                .w(px(cell_width * c.width as f32))
                                .h(px(3.))
                                .bg(ink),
                        ),
                        Mode::Normal => glyph.bg(ink).text_color(rgb(style.fg.unwrap())),
                        _ => glyph,
                    };
                }
                if let Some((_, background)) = &mut run {
                    background.extend([glyph.into_any_element()]);
                } else {
                    line = line.child(glyph);
                }
            }
            if let Some((_, background)) = run {
                line = line.child(background);
            }
            body = body.child(finish_row(line, row));
            body = body.children(moving_cursor);
            if let Some(pos) = cursor_position {
                keyboard_caret = Some((p, pos, e.buffer.text_version.clone(), e.buffer.head, e.mode()));
            }
            if margin > 1 && cells.last_row() + 1 < top + rows {
                body = body.child(new_row().child(gutter("~".into(), false)));
            }
            if self.marked.is_none()
                && self.cell_preedit.is_none()
                && display.is_none()
                && let Some(row) = e.startup_clock_row(cols - margin, rows)
            {
                let (clock, next) = startup_clock();
                clock_refresh = Some(next);
                body = body.child(
                    div()
                        .absolute()
                        .top(px(row as f32 * line_height))
                        .left(inset + px(margin as f32 * cell_width))
                        .right_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .overflow_hidden()
                        .text_color(rgb(theme["ui.text"].fg.unwrap()))
                        .child(clock)
                        .children(
                            self.startup_weather
                                .iter()
                                .map(|line| div().max_w_full().truncate().child(line.clone())),
                        ),
                );
            }
            let origin = Rc::new(Cell::new(Point::<Pixels>::default()));
            let painted = origin.clone();
            let geometry = image_rows.clone();
            let cell_at = move |position: Point<Pixels>| {
                let relative = position - origin.get();
                let x = f32::from(relative.x) - margin as f32 * cell_width;
                let y = top_y + (f32::from(relative.y) / line_height) as usize;
                let row = geometry.row_at(y);
                let on_image = y < geometry.text_top(row);
                (row - top, (x / cell_width) as usize, on_image)
            };
            let press_at = cell_at.clone();
            let hits = Rc::new(hits);
            let text_at = move |editor: &mut Editor, row: usize, col: usize| {
                // Mouse commands use coordinates relative to the visible frame, not the wheel target.
                if scroll.is_some() {
                    editor.top = painted_top;
                }
                if let Some(hits) = hits.as_ref() {
                    let byte = hits
                        .get(row)
                        .and_then(|line| {
                            line.iter().take_while(|(x, _)| *x <= col).last().or(line.first())
                        })
                        .map_or(editor.buffer.text.len(), |&(_, byte)| byte);
                    let layout = editor.buffer.index.layout(&editor.buffer.text, editor.wrap_cols);
                    let cell = layout.at(byte);
                    (cell.row.saturating_sub(editor.top), cell.col)
                } else {
                    (row, col)
                }
            };
            let press_text_at = text_at.clone();
            let ime_caret = (p == s.focus).then(|| self.ime_caret.clone());
            let caret_offset = point(
                px((margin + caret.col) as f32 * cell_width),
                px((image_rows.text_top(caret.row) as isize - top_y as isize) as f32 * line_height),
            );
            let body = div().relative().flex_1().overflow_hidden().child(body)
                .on_children_prepainted(move |lines, _, _| {
                    if let Some(first) = lines.first() {
                        painted.set(point(first.origin.x + inset, first.origin.y));
                        if let Some(ime_caret) = &ime_caret {
                            ime_caret.set(Some(Bounds::new(
                                painted.get() + caret_offset,
                                size(px(cell_width), px(line_height)),
                            )));
                        }
                    }
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, ev: &MouseDownEvent, w, cx| {
                        if v.marked.is_some() {
                            cx.stop_propagation();
                            return;
                        }
                        let (row, col, on_image) = press_at(ev.position);
                        if on_image {
                            cx.stop_propagation();
                            return;
                        }
                        if v.session.focus != p {
                            v.session.active().cancel_japanese();
                        }
                        v.session.focus = p;
                        v.terminal_focus = false;
                        v.handle.focus(w);
                        let editor = v.session.active();
                        let (row, col) = press_text_at(editor, row, col);
                        editor.press_text(row, col, ev.click_count);
                        v.motion[p] = cursor_position.filter(|_| ev.click_count == 1)
                            .map(|pos| Motion::caret(pos, editor.buffer.text_version.clone()));
                        v.changed(cx);
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_move(cx.listener(move |v, ev: &MouseMoveEvent, _, cx| {
                    if ev.pressed_button == Some(MouseButton::Left) && v.session.focus == p {
                        let (row, col, _) = cell_at(ev.position);
                        let editor = v.session.active();
                        let (row, col) = text_at(editor, row, col);
                        if editor.drag_text(row, col) {
                            v.motion[p] = None;
                            v.changed(cx);
                        }
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |v, _, _, cx| {
                        if v.session.focus == p {
                            v.session.active().release_text(true);
                            v.changed(cx);
                        }
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(move |v, _, _, _| {
                        if v.session.focus == p {
                            v.session.active().release_text(false);
                        }
                    }),
                );
            let body = div().flex().flex_col().flex_1().min_h_0()
                .when_some(sticky, |pane, (at, title)| {
                    pane.child(div().flex_none().h(px(line_height)).truncate()
                        .pl(inset + px(margin as f32 * cell_width)).pr_3()
                        .bg(rgb(theme["ui.statusline"].bg.unwrap()))
                        .text_color(rgb(theme["ui.statusline.details"].fg.unwrap()))
                        .cursor_pointer()
                        .hover(move |style| style.bg(rgb(theme["ui.cursorline"].bg.unwrap())))
                        .child(title.to_owned())
                        .on_mouse_down(MouseButton::Left, cx.listener(move |v, _, w, cx| {
                            cx.stop_propagation();
                            if v.marked.is_some() || v.session.tabs[tab].mode().status_label().is_none() {
                                return;
                            }
                            v.session.active().cancel_japanese();
                            v.session.focus = p;
                            v.terminal_focus = false;
                            v.handle.focus(w);
                            let editor = v.session.active();
                            editor.set_external_selection(at..at);
                            editor.top = editor.buffer.index.layout(&editor.buffer.text, editor.wrap_cols).at(at).row;
                            v.motion[p] = None;
                            v.changed(cx);
                        })))
                })
                .child(body)
                .on_scroll_wheel(cx.listener(move |v, ev: &ScrollWheelEvent, _, cx| {
                    if ev.modifiers.control || v.marked.is_some() {
                        return;
                    }
                    v.wheel_rows[p] -=
                        f32::from(ev.delta.pixel_delta(px(line_height)).y) / line_height;
                    let rows = v.wheel_rows[p] as isize;
                    if rows != 0 {
                        v.wheel_rows[p] -= rows as f32;
                        let editor = &mut v.session.tabs[v.session.panes[p]];
                        let old = editor.top;
                        editor.scroll_rows(rows, EOF_PADDING);
                        if old != editor.top {
                            v.motion[p] = Some(Motion {
                                version: editor.buffer.text_version.clone(),
                                start: Instant::now(),
                                from: MotionOrigin::Scroll { row: top, clipped },
                            });
                        }
                        v.changed(cx);
                    }
                }));
            let status = if e.mode().status_label().is_none() {
                e.command_line()
            } else if p == s.focus
                && let Some(preedit) = &self.cell_preedit
            {
                preedit.clone()
            } else {
                format!("{}{}", if ime { "[あ]   " } else { "" }, e.msg)
            };
            let (mut status, placeholder) = if e.pending() == Pending::Reload {
                ("Reload and discard edits? [y/N]".into(), None)
            } else {
                let status = if e.disk_conflict {
                    format!("Disk changed · draft kept | {status}")
                } else {
                    status
                };
                (status, e.regex_placeholder())
            };
            let placeholder_style = placeholder.map(|placeholder| {
                let start = status.len();
                status.push_str(&placeholder.replace(char::is_control, "�"));
                (
                    start..status.len(),
                    HighlightStyle {
                        color: Some(rgb(theme["ui.statusline.details"].fg.unwrap()).into()),
                        ..Default::default()
                    },
                )
            });
            let bar_style = if p == s.focus { theme["ui.statusline"] } else { inactive };
            panes = panes.child(
                div()
                    .flex_col()
                    .flex()
                    .flex_1()
                    .relative()
                    .min_w_0()
                    .overflow_hidden()
                    .when(divider, Styled::border_l_1)
                    .border_color(rgb(theme["ui.window"].fg.unwrap()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _, w, cx| {
                            v.marked = None;
                            v.cell_preedit = None;
                            v.terminal_focus = false;
                            v.session.active().cancel_japanese();
                            v.session.focus = p;
                            v.handle.focus(w);
                            v.changed(cx);
                        }),
                    )
                    .child(body)
                    .when(!menu_rows.is_empty(), |pane| {
                        let mut menu = div()
                            .absolute()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .occlude()
                            .bg(rgb(theme["ui.menu"].bg.unwrap()));
                        let candidate_panel = anchor.is_some();
                        if let Some(anchor) = anchor {
                            let width = menu_rows
                                .iter()
                                .map(|(label, _, _)| label.chars().count() * 2 + 4)
                                .max()
                                .unwrap()
                                .min(cols);
                            let col = (anchor.col + margin).min(cols - width);
                            menu = menu
                                .left(inset + px(cell_width * col as f32))
                                .top(px(line_height
                                    * (sticky_rows + image_rows.row_top(panel_line + 1) - top_y) as f32))
                                .w(px(cell_width * width as f32))
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(theme["ui.window"].fg.unwrap()));
                        } else {
                            menu = menu.left_0().right_0().bottom(px(line_height));
                        }
                        for (name, selected, keys) in menu_rows {
                            let style =
                                theme[if selected { "ui.menu.selected" } else { "ui.menu" }];
                            menu = menu.child(
                                div()
                                    .px_3()
                                    .truncate()
                                    .when(candidate_panel, |row| row.flex_none().h(px(line_height)))
                                    .when(selected, |row| row.bg(rgb(style.bg.unwrap())))
                                    .text_color(rgb(style.fg.unwrap()))
                                    .child(StyledText::new(name).with_highlights(
                                        (!keys.is_empty()).then_some((
                                            keys,
                                            HighlightStyle {
                                                font_weight: Some(FontWeight::BOLD),
                                                ..Default::default()
                                            },
                                        )),
                                    )),
                            );
                        }
                        pane.child(menu)
                    })
                    .child(
                        div()
                            .flex()
                            .when(cfg!(windows), |bar| {
                                bar.on_mouse_down(MouseButton::Left, drag_window)
                            })
                            .bg(rgb(bar_style.bg.unwrap()))
                            .text_color(rgb(bar_style.fg.unwrap()))
                            .when_some(e.mode().status_label(), |bar, (label, style)| {
                                let style = theme[style];
                                bar.child(if p == s.focus {
                                    div()
                                        .flex_none()
                                        .bg(rgb(style.bg.unwrap()))
                                        .text_color(rgb(style.fg.unwrap()))
                                        .child(label)
                                } else {
                                    div().flex_none().invisible().child(label)
                                })
                            })
                            .child(
                                div()
                                    .pr_3()
                                    .when(e.mode().status_label().is_some(), Styled::pl_3)
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .map(|line| match placeholder_style {
                                        Some(style) => line.child(
                                            StyledText::new(status).with_highlights([style]),
                                        ),
                                        None => line.child(status),
                                    }),
                            )
                            .when_some(
                                (self.show_input_origins && e.mode().status_label().is_some())
                                    .then(|| e.buffer.typed_percent())
                                    .flatten(),
                                |bar, percent| {
                                    bar.child(
                                        div()
                                            .flex_none()
                                            .pr_2()
                                            .text_color(rgb(theme["ui.statusline.details"]
                                                .fg
                                                .unwrap()))
                                            .child(format!("T{percent}%")),
                                    )
                                },
                            )
                            .when(
                                e.mode().status_label().is_some()
                                    && e.msg.is_empty()
                                    && e.pending() != Pending::Reload
                                    && !e.disk_conflict
                                    && cols >= 30,
                                |bar| {
                                    bar.child(
                                        div()
                                            .flex_none()
                                            .pr_2()
                                            .text_color(rgb(theme["ui.statusline.details"]
                                                .fg
                                                .unwrap()))
                                            .child(e.status_details(head, &original, cols >= 52)),
                                    )
                                },
                            )
                            .when_some(self.previews.url(e), |bar, url| {
                                bar.child(
                                    div()
                                        .flex_none()
                                        .pr_2()
                                        .cursor_pointer()
                                        .child("Preview ↗")
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            cx.open_url(&url);
                                            cx.stop_propagation();
                                        }),
                                )
                            })
                            .when(
                                self.ghosttext_fields
                                    .get(&Rc::as_ptr(&e.buffer.document_id))
                                    .is_some_and(|field| field.can_focus),
                                |bar| {
                                    bar.child(
                                        div()
                                            .flex_none()
                                            .pr_2()
                                            .cursor_pointer()
                                            .child("Browser ↗")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |v, _, _, cx| {
                                                    v.return_to_browser(tab, cx);
                                                    cx.stop_propagation();
                                                }),
                                            ),
                                    )
                                },
                            )
                            .when(
                                self.ghosttext_reconnect
                                    .contains_key(&Rc::as_ptr(&e.buffer.document_id)),
                                |bar| bar.child(div().flex_none().pr_2().child("Reconnecting…")),
                            ),
                    ),
            );
        }
        if let Some(next) = clock_refresh {
            if !self.startup_weather_requested {
                self.startup_weather_requested = true;
                let fetch = cx.background_executor().spawn(async { startup_weather() });
                cx.spawn(async move |view, cx| {
                    if let Some(line) = fetch.await {
                        let _ = view.update(cx, |v, cx| {
                            v.startup_weather = Some(line);
                            cx.notify();
                        });
                    }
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
        for (target, image) in std::mem::replace(&mut self.image_assets, image_assets) {
            if !self.image_assets.contains_key(&target) {
                cx.remove_asset::<Thumbnail>(&target);
                if let ThumbnailState::Ready(image) = image {
                    cx.drop_image(image, Some(w));
                }
            }
        }
        let input =
            self.terminal_focus || !matches!(s.active().mode(), Mode::Normal | Mode::Select);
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
                            v.marked = None;
                            v.cell_preedit = None;
                            v.terminal_focus = false;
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
                if v.shift_tap.is_some() {
                    v.shift_tap = Some(false);
                }
            }))
            .on_modifiers_changed(cx.listener(|v, ev: &ModifiersChangedEvent, w, cx| {
                if !v.chat_focused(w) { v.modifiers_changed(ev, cx); }
            }))
            .on_key_down(cx.listener(move |v, ev, w, cx| {
                v.motion[v.session.focus] = None;
                v.key(ev, w, cx);
                // Compare with the painted frame so key repeats continue from mid-flight.
                if let Some((pane, pos, version, head, mode)) = &keyboard_caret
                    && *pane == v.session.focus
                    && let Some(editor) = v.session.tabs.get(v.session.panes[*pane])
                    && editor.mode() == *mode && editor.buffer.head != *head
                    && Rc::ptr_eq(version, &editor.buffer.text_version)
                {
                    v.motion[*pane] = Some(Motion::caret(*pos, version.clone()));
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
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(32.))
                                .h_full()
                                .on_mouse_down(MouseButton::Left, drag_window),
                        )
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
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(32.))
                                        .h_full()
                                        .on_mouse_down(MouseButton::Left, drag_window),
                                ),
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
                                        {
                                            use raw_window_handle::{
                                                HasWindowHandle, RawWindowHandle,
                                            };
                                            use windows_sys::Win32::UI::WindowsAndMessaging::{
                                                PostMessageW, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE,
                                                SC_RESTORE, WM_SYSCOMMAND,
                                            };

                                            let command = match area {
                                                Min => SC_MINIMIZE,
                                                Max if w.is_maximized() => SC_RESTORE,
                                                Max => SC_MAXIMIZE,
                                                Close => SC_CLOSE,
                                                WindowControlArea::Drag => return,
                                            };
                                            if let Ok(handle) = w.window_handle()
                                                && let RawWindowHandle::Win32(handle) =
                                                    handle.as_raw()
                                            {
                                                unsafe {
                                                    PostMessageW(
                                                        handle.hwnd.get() as _,
                                                        WM_SYSCOMMAND,
                                                        command as usize,
                                                        0,
                                                    )
                                                };
                                            }
                                        }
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
                    bar.into_any_element()
                }
            })
            .child(div().flex().flex_1().min_h_0().child(panes.children(overlay)).when_some(sidebar, |body, sidebar| {
                body.child(div().id("file-browser-splitter").flex_none().flex().justify_center()
                    .w(px(FILE_BROWSER_SPLITTER)).cursor(CursorStyle::ResizeLeftRight)
                    .bg(rgb(inactive.bg.unwrap())).hover(move |style| style.bg(browser_border))
                    .child(div().w(px(1.)).h_full().bg(browser_border))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, event: &MouseDownEvent, _, cx| {
                        v.file_browser_resize = Some(FileBrowserResize {
                            start_x: event.position.x,
                            start_width: sidebar_width,
                            width: sidebar_width,
                        });
                        cx.stop_propagation();
                        cx.notify();
                    })))
                    .child(sidebar)
            }))
            .when(show_panel, |d| {
                let terminal = self.terminal_visible;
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
            .when(self.terminal_visible, |d| {
                d.child(
                    self.terminal
                        .as_mut()
                        .unwrap()
                        .panel(
                            f32::from(sz.width),
                            panel_height,
                            cell_width,
                            line_height,
                            self.terminal_focus,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|v, _, w, cx| {
                                if v.marked.is_none() {
                                    v.session.active().cancel_japanese();
                                    v.terminal_focus = true;
                                    v.handle.focus(w);
                                    cx.notify();
                                }
                            }),
                        ),
                )
            })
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
                                if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                                    release_panel(event, w, cx);
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .when(self.file_browser_resize.is_some(), |d| {
                let on_move = cx.listener(move |v, event: &MouseMoveEvent, _, cx| {
                    if !event.dragging() {
                        v.finish_file_browser_resize(cx);
                    } else if let Some(resize) = &mut v.file_browser_resize {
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
                    v.finish_file_browser_resize(cx);
                    cx.stop_propagation();
                });
                d.child(canvas(|_, _, _| (), move |_, (), w, _| {
                    w.set_window_cursor_style(CursorStyle::ResizeLeftRight);
                    w.on_mouse_event(move |event: &MouseMoveEvent, phase, w, cx| {
                        if phase == DispatchPhase::Capture {
                            on_move(event, w, cx);
                        }
                    });
                    w.on_mouse_event(move |event: &MouseUpEvent, phase, w, cx| {
                        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                            on_release(event, w, cx);
                        }
                    });
                }).absolute().size_0())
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

impl Workspace {
    fn sidebar_input(&self, w: &Window) -> Option<(&Editor, Option<&Range<usize>>)> {
        if !self.file_browser_focus.is_focused(w) { return None; }
        if let Some(chat) = self.chat.as_ref().filter(|c| c.visible) {
            return Some((&chat.prompt, chat.marked.as_ref()));
        }
        let browser = self.file_browser.as_ref()?;
        Some((browser.editing_filter.as_deref()?, browser.marked.as_ref()))
    }

    fn replace_sidebar(&mut self, range: Option<Range<usize>>, text: &str, mark: bool, w: &Window, cx: &mut Context<Self>) -> bool {
        let Some((prompt, marked)) = self.sidebar_input(w) else { return false };
        let query = &prompt.cmd;
        let range = range.map(|r| byte(query, r.start)..byte(query, r.end))
            .or_else(|| marked.cloned()).unwrap_or_else(|| {
                let head = prompt.prompt_pos();
                head..head
            });
        let start = range.start;
        if let Some(chat) = self.chat.as_mut().filter(|c| c.visible) {
            if chat.composing() {
                chat.prompt.prompt_replace(range, text);
                chat.marked = (mark && !text.is_empty()).then_some(start..start + text.len());
                chat.save_draft();
                cx.notify();
            }
            return true;
        }
        let browser = self.file_browser.as_mut().unwrap();
        let text = text.replace(char::is_control, "");
        browser.editing_filter.as_mut().unwrap().prompt_replace(range, &text);
        browser.marked = (mark && !text.is_empty()).then_some(start..start + text.len());
        browser.selected = 0;
        browser.scroll.scroll_to_item(0);
        cx.notify();
        true
    }

    fn input(&self) -> (&str, usize) {
        if self.terminal_focus {
            let s = &self.terminal.as_ref().unwrap().preedit;
            return (s, s.len());
        }
        if let Some(s) = &self.cell_preedit {
            return (s, s.len());
        }
        let e = &self.session.tabs[self.session.panes[self.session.focus]];
        if e.mode().status_label().is_none() {
            (&e.cmd, e.prompt_pos())
        } else {
            (&e.buffer.text, e.buffer.head)
        }
    }
    fn replacement(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        committed: bool,
    ) -> Range<usize> {
        let (s, head) = self.input();
        let range = r
            .map(|r| byte(s, r.start)..byte(s, r.end))
            .or(self.marked.clone())
            .or_else(|| {
                let e = &self.session.tabs[self.session.panes[self.session.focus]];
                (e.mode() == Mode::Insert).then(|| e.buffer.primary_range())
            })
            .unwrap_or(head..head);
        let e = self.session.active();
        if e.mode().status_label().is_none() {
            e.prompt_replace(range.clone(), text);
        } else {
            return e.replace_with_origin(
                range.start,
                range.end,
                text,
                committed.then_some(InputOrigin::Typed),
            );
        }
        range.start..range.start + text.len()
    }
}
fn byte(s: &str, u: usize) -> usize {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        if n >= u {
            return i;
        }
        n += c.len_utf16();
    }
    s.len()
}
impl EntityInputHandler for Workspace {
    fn selected_text_range(
        &mut self,
        _: bool,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if let Some((prompt, _)) = self.sidebar_input(w) {
            let n = prompt.cmd[..prompt.prompt_pos()]
                .encode_utf16().count();
            return Some(UTF16Selection { range: n..n, reversed: false });
        }
        let (s, i) = self.input();
        let e = &self.session.tabs[self.session.panes[self.session.focus]];
        if !self.terminal_focus && self.cell_preedit.is_none() && e.mode() == Mode::Insert {
            let r = e.buffer.primary_range();
            let start = s[..r.start].encode_utf16().count();
            let reversed = !r.is_empty() && i == r.start;
            return Some(UTF16Selection {
                range: start..start + s[r].encode_utf16().count(),
                reversed,
            });
        }
        let n = s[..i].encode_utf16().count();
        Some(UTF16Selection { range: n..n, reversed: false })
    }
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        actual: &mut Option<Range<usize>>,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let s = self.sidebar_input(w).map_or_else(|| self.input().0, |(p, _)| p.cmd.as_str());
        let a = byte(s, r.start);
        let b = byte(s, r.end);
        *actual = Some(s[..a].encode_utf16().count()..s[..b].encode_utf16().count());
        Some(s[a..b].into())
    }
    fn marked_text_range(&self, w: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        if let Some((prompt, marked)) = self.sidebar_input(w) {
            let s = &prompt.cmd;
            return marked
                .map(|r| s[..r.start].encode_utf16().count()..s[..r.end].encode_utf16().count());
        }
        let (s, _) = self.input();
        if self.terminal_focus {
            return (!s.is_empty()).then(|| 0..s.encode_utf16().count());
        }
        self.marked
            .clone()
            .map(|r| s[..r.start].encode_utf16().count()..s[..r.end].encode_utf16().count())
    }
    fn unmark_text(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.chat_focused(w) {
            self.chat.as_mut().unwrap().marked = None;
            cx.notify();
            return;
        }
        if self.sidebar_input(w).is_some() {
            self.file_browser.as_mut().unwrap().marked = None;
            cx.notify();
            return;
        }
        if self.terminal_focus {
            self.terminal.as_mut().unwrap().preedit.clear();
            return;
        }
        self.marked = None;
        self.cell_preedit = None;
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.replace_sidebar(r.clone(), text, false, w, cx) {
            return;
        }
        if self.terminal_focus {
            let t = self.terminal.as_mut().unwrap();
            t.preedit.clear();
            t.write(text);
            cx.notify();
            return;
        }
        if self.marked.is_none() && self.session.active().japanese_active_clause().is_some() {
            return;
        }
        if self.cell_preedit.take().is_some() {
            self.marked = None;
            if !text.is_empty() {
                self.replacement(None, text, true);
            }
        } else if text.is_empty() && r.is_none() && self.marked.is_none() {
            return;
        } else if self.session.active().mode() == Mode::Insert
            && self.marked.is_none()
            && r.is_none()
            && let Some(c) = text.chars().next().filter(|c| c.len_utf8() == text.len())
        {
            self.session
                .active()
                .key_with_register(KeyCode::Char(c), &mut self.register);
        } else if !matches!(self.session.active().mode(), Mode::Normal | Mode::Select) {
            self.replacement(r, text, true);
        }
        self.marked = None;
        self.changed(cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.replace_sidebar(r.clone(), text, true, w, cx) {
            return;
        }
        if self.terminal_focus {
            text.clone_into(&mut self.terminal.as_mut().unwrap().preedit);
            cx.notify();
            return;
        }
        let e = self.session.active();
        e.cancel_japanese();
        if self.cell_preedit.is_some()
            || (self.marked.is_none() && e.mode() == Mode::Insert && e.buffer.has_selected_text())
        {
            // The IME owns the marked string; leave the selected cell (and its undo history)
            // untouched until a committed replacement arrives.
            let mut preedit = self.cell_preedit.take().unwrap_or_default();
            if let Some(r) = r
                && !preedit.is_empty()
            {
                preedit.replace_range(byte(&preedit, r.start)..byte(&preedit, r.end), text);
            } else {
                text.clone_into(&mut preedit);
            }
            self.marked = (!preedit.is_empty()).then_some(0..preedit.len());
            self.cell_preedit = self.marked.as_ref().map(|_| preedit);
            cx.notify();
            return;
        }
        let r = self.replacement(r, text, false);
        self.marked = (!r.is_empty()).then_some(r);
        self.changed(cx);
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if self.sidebar_input(w).is_some() {
            return Some(bounds);
        }
        let (cell_width, line_height) = self.cell_metrics(w);
        if self.terminal_focus {
            let editor_height = w.viewport_size().height * 0.6;
            let (x, y) = self.terminal.as_ref().unwrap().cursor();
            return Some(Bounds::new(
                point(
                    px(8. + x as f32 * cell_width),
                    editor_height + px((y + 1) as f32 * line_height),
                ),
                size(px(cell_width), px(line_height)),
            ));
        }
        self.ime_caret.get()
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
