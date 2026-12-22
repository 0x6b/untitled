#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod chat;
mod colors;
mod context;
mod ed;
mod font;
mod ghosttext;
mod git_marks;
mod inline_images;
mod input;
mod ipc;
mod key_help;
#[cfg(all(target_os = "macos", feature = "ime"))]
mod macos_ime;
mod markdown;
#[cfg(all(target_os = "macos", feature = "ime"))]
thread_local! {
    // AppKit needs a synchronous answer before Rune can dispatch the key.
    static CAPTURE_JIS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
mod nes;
mod palette;
mod pane;
mod panels;
#[cfg(untitled_pgo_train)]
mod pgo;
mod prediction;
mod presentation;
mod preview;
mod review;
mod search;
mod sidebar;
mod terminal;
#[cfg(feature = "textlint")]
mod textlint;
mod view;

#[cfg(all(windows, target_arch = "aarch64"))]
use std::env::set_var;
#[cfg(all(windows, target_arch = "aarch64"))]
use std::env::var_os;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    io,
    io::{Error, ErrorKind, Result},
    mem::replace,
    ops::Range,
    path::PathBuf,
    rc::Rc,
    thread,
    thread::{sleep, spawn},
    time::{Instant, SystemTime},
};

use chat::Chat;
use clap::Parser;
use colors::Colors;
use context::Menu;
use crossterm::event::{KeyCode as K, KeyModifiers as Mods};
#[cfg(not(test))]
use dirs::config_dir;
use font::Font;
use ghosttext::GhostText;
use inline_images::Images;
use input::ShiftTap;
use ipc::{Endpoint, forward, open};
#[cfg(all(target_os = "macos", feature = "ime"))]
use macos_ime::install;
use markdown::Lightbox;
use nes::Nes;
use pane::{Caret, Wheel};
use panels::Panels;
use prediction::Prediction;
use presentation::MarkdownPresentation;
use preview::Previews;
use review::ReviewCard;
#[cfg(all(target_os = "macos", feature = "ime"))]
use rune::Key;
#[cfg(all(target_os = "macos", feature = "ime"))]
use rune::KeyEvent;
use rune::{App, AppHandle, AppSpec, PointerPress, QuitResponse, Titlebar, Tx};
use rune_kit::shell::TabDragState;
use sidebar::Browser;
use terminal::Terminal;
use untitled_assistant::{definitions::Definitions, review::Review};
use untitled_core::{
    editor::{
        DocumentId, Mode, Pending,
        named::{Builtin, ClipboardRequest, GuiCommand, Outcome, PrefixCommand, TabCommand},
        session::{CheckpointSchedule, LastTab, Session, WorkspaceId, session_path},
    },
    watch::{refresh, save_on_leave, sync},
};
use untitled_host::{
    clipboard::RichClipboard,
    open_external,
    runtime_log::{LogOptions, debug, failure},
    startup::{Weather, fetch_weather},
    watch::DiskWatch,
};
use untitled_presentation::TabOrder;
use view::TITLE_HEIGHT;

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Preview,
    Terminal,
    Ed,
    Files,
    Outline,
}

#[derive(Clone, Copy, PartialEq)]
enum SidebarFocus {
    Files,
    Outline(usize),
}

#[derive(Default)]
struct InactiveView {
    project_lint: Option<review::ProjectReview>,
    terminal: Terminal,
    browser: Browser,
    explorer: bool,
    tabs: TabOrder,
}

struct DeferredSync {
    document: DocumentId,
    save: bool,
}

struct Workspace {
    current: WorkspaceId,
    inactive: HashMap<WorkspaceId, InactiveView>,
    session: RefCell<Session>,
    last_focus: (DocumentId, bool),
    file: PathBuf,
    font: Font,
    handle: AppHandle<Self>,
    register: Vec<String>,
    clipboard: RichClipboard,
    editor_menu: Option<Menu>,
    lightbox: Option<Lightbox>,
    panels: Panels,
    chat: Chat,
    definitions: Option<Definitions>,
    chat_focused: bool,
    sidebar_focus: Option<SidebarFocus>,
    reviews: RefCell<HashMap<DocumentId, Review>>,
    project_reviews: HashMap<(i64, usize), review::ProjectReview>,
    project_lint: Option<review::ProjectReview>,
    #[cfg(feature = "textlint")]
    lint_run: Option<std::sync::Arc<()>>,
    terminal: RefCell<Terminal>,
    browser: Browser,
    git: git_marks::Git,
    ghosttext: GhostText,
    nes: Nes,
    prediction: Prediction,
    images: Rc<RefCell<Images>>,
    previews: RefCell<Previews>,
    panes: [RefCell<MarkdownPresentation>; 2],
    colors: [RefCell<Colors>; 2],
    wheel: [Wheel; 2],
    caret: RefCell<Caret>,
    help_due: std::cell::Cell<Option<SystemTime>>,
    zoom_scroll: f32,
    tab_scroll: f32,
    tab_order: TabOrder,
    tab_drag: TabDragState,
    endpoint: Option<Endpoint>,
    watch: Option<DiskWatch>,
    deferred_disk: Option<DeferredSync>,
    schedule: CheckpointSchedule,
    saving: bool,
    searching: bool,
    search_wheel: f32,
    preedit: String,
    preedit_clause: Option<Range<usize>>,
    shift_tap: ShiftTap,
    title: Option<PathBuf>,
    weather: RefCell<Weather<()>>,
}

impl Workspace {
    fn open_files(&mut self, paths: &[PathBuf], tx: &mut Tx) {
        if self.composing() {
            return;
        }
        let mut opened = false;
        for path in paths.iter().filter(|path| path.is_file() || path.is_dir()) {
            match self.session.get_mut().open_argument(path.clone()) {
                Ok(()) => opened = true,
                Err(e) => {
                    self.session.get_mut().active().msg =
                        format!("Cannot open {}: {e}", path.display());
                }
            }
        }
        if opened {
            self.focus_editor(tx);
            self.handle.focus();
        }
        self.changed(tx);
    }

    fn ready(&mut self, tx: &mut Tx) {
        let handle = self.handle.clone();
        self.watch = Some(DiskWatch::new(move |paths| {
            let mut paths: HashSet<_> = paths.into_iter().collect();
            handle.update_if(move |s, tx| {
                let session = s.session.get_mut();
                if !s.preedit.is_empty()
                    && !s.chat_focused
                    && !session.tabs.is_empty()
                    && paths.remove(&session.active().path)
                {
                    s.deferred_disk.get_or_insert_with(|| DeferredSync {
                        document: session.active().buffer.document_id().clone(),
                        save: false,
                    });
                }
                let files = s.panels.files && s.browser.refresh(&paths);
                let changed = refresh(&mut session.tabs, &paths, failure) || files;
                if changed {
                    s.changed(tx);
                }
                changed
            });
        }));
        self.start_ghosttext();
        self.changed(tx);
        self.poll_git();
    }

    fn save_on_focus_change(&mut self) {
        let session = self.session.get_mut();
        let current = session.active().buffer.document_id().clone();
        let (previous, was_in_chat) = &self.last_focus;
        if self.preedit.is_empty() && (previous != &current || (self.chat_focused && !was_in_chat))
        {
            save_on_leave(session.all_tabs_mut(), previous, failure);
        }
        self.last_focus = (current, self.chat_focused);
    }

    fn changed(&mut self, tx: &mut Tx) {
        tx.instant();
        let session = self.session.get_mut();
        if session.tabs.is_empty() && session.project_root().is_none() {
            return;
        }
        self.save_on_focus_change();
        self.sync_workspace(tx);
        self.sync_editor(tx);
        self.schedule_search_poll();
        self.chat_follow();
        self.sync_ghosttext();
        self.update_suggestions();
        if !self.file.as_os_str().is_empty() {
            self.schedule.schedule(Instant::now());
            self.save_later();
        }
    }

    fn sync_workspace(&mut self, tx: &mut Tx) {
        let session = self.session.get_mut();
        if &self.current != session.workspace_id() {
            let previous = replace(&mut self.current, session.workspace_id().clone());
            let next = self.inactive.remove(&self.current).unwrap_or_else(|| InactiveView {
                explorer: session.project_root().is_some(),
                ..Default::default()
            });
            self.browser.blur();
            self.terminal.get_mut().blur();
            #[cfg(feature = "textlint")]
            self.lint_run.take();
            self.inactive.insert(
                previous,
                InactiveView {
                    project_lint: replace(&mut self.project_lint, next.project_lint),
                    browser: replace(&mut self.browser, next.browser),
                    terminal: self.terminal.replace(next.terminal),
                    tabs: replace(&mut self.tab_order, next.tabs),
                    explorer: replace(&mut self.panels.files, next.explorer),
                },
            );
            self.sidebar_focus = None;
            self.panels.workspace_menu = false;
            self.panels.reset();
            self.nes.clear();
            sync(&mut session.tabs, false, failure);
        }
        let files_focused = self.sidebar_focus == Some(SidebarFocus::Files);
        self.browser.update(session, self.panels.files, files_focused, tx);
    }

    fn sync_editor(&mut self, tx: &mut Tx) {
        let session = self.session.get_mut();
        if self.preedit.is_empty()
            && let Some(pending) = self.deferred_disk.take()
        {
            let tab = session.all_tabs_mut().find(|ed| ed.buffer.document_id() == &pending.document);
            sync(tab, pending.save, failure);
        }
        session.active().check_image_label();
        let ed = session.active();
        if let Some(project) = &mut self.project_lint {
            project.attach_lint(ed, self.reviews.get_mut());
        }
        if self
            .browser
            .wheel_anchor
            .as_ref()
            .is_some_and(|(v, at)| v != ed.buffer.text_version() || *at != ed.buffer.head())
        {
            self.browser.wheel_anchor = None;
        }
        if let Some(Menu::Editor(_, target)) = &self.editor_menu
            && ed.buffer.text_version() != &target.version
        {
            self.editor_menu = None;
        }
        if cfg!(feature = "ime")
            && self.editor_menu.is_none()
            && !self.panels.workspace_menu
            && ed.pending() != Pending::Reload
            && !self.chat.renaming()
            && !self.terminal.get_mut().focused()
        {
            tx.focus("workspace", false);
        }
        if let Some(review) = self.reviews.get_mut().get_mut(ed.buffer.document_id())
            && review.visible
        {
            if !ed.reading {
                review.follow_cursor(ed.buffer.head());
            }
            review.select_pending();
        }
        tx.scroll_into_view(format!("t-{}", session.panes.active()));
        if let Some(title) = session.active().changed_window_title(&mut self.title) {
            tx.set_title(title);
        }
        if let Some(watch) = &mut self.watch {
            let folders = self.browser.folders().filter(|_| self.panels.files);
            watch.track(session.tabs.iter().filter_map(|e| e.path.parent()).chain(folders));
        }
    }

    fn save_later(&mut self) {
        if self.saving || !self.schedule.is_pending() {
            return;
        }
        self.saving = true;
        let handle = self.handle.clone();
        spawn(move || {
            sleep(CheckpointSchedule::INTERVAL);
            handle.update_if(|s, _| {
                let Some(save) = s.schedule.prepare_due(s.session.get_mut(), &s.file) else {
                    s.saving = false;
                    s.save_later();
                    return false;
                };
                let handle = s.handle.clone();
                spawn(move || {
                    let result = save.and_then(|write| write());
                    handle.update_if(move |s, _| {
                        s.saving = false;
                        s.save_later();
                        if let Err(e) = result {
                            s.session.get_mut().checkpoint_failed(&e, failure);
                            return true;
                        }
                        false
                    });
                });
                false
            });
        });
    }

    fn quit(&mut self, _: &mut Tx) -> QuitResponse {
        if !self.chat_flush() {
            self.session.get_mut().active().msg = "Chat not saved".into();
            return QuitResponse::Defer;
        }
        let session = self.session.get_mut();
        for ed in session.all_tabs_mut() {
            ed.finish_image_label(false);
        }
        if let Err(e) = session.persist(&self.file) {
            session.active().msg = e.to_string();
            return QuitResponse::Defer;
        }
        self.nes.shutdown();
        QuitResponse::Quit
    }
}

#[derive(Parser)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
struct Args {
    #[command(flatten)]
    log: LogOptions,
    #[command(flatten)]
    backup: untitled_backup::Options,
    #[cfg(untitled_pgo_train)]
    #[arg(long, group = "utility", conflicts_with = "paths")]
    pgo_train: bool,
    #[cfg(windows)]
    /// Write the Windows file association script to the current directory.
    #[arg(long, group = "utility", conflicts_with = "paths")]
    write_file_association_script: bool,
    /// Open a tab from the integrated terminal.
    #[arg(long, value_name = "PATH", group = "utility", conflicts_with = "paths")]
    open_tab: Option<PathBuf>,
    #[arg(value_name = "PATH")]
    paths: Vec<PathBuf>,
}

#[cfg(windows)]
fn attach_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(pid: u32) -> i32;
    }
    // Best effort: redirected stdout also works without a parent console.
    unsafe {
        AttachConsole(u32::MAX);
    }
}

fn main() -> Result<()> {
    // Partial presents can leave stale panel fills and gaps behind live conversion text.
    #[cfg(all(windows, target_arch = "aarch64"))]
    if var_os("RUNE_WHOLE_FRAMES").is_none() {
        // SAFETY: Windows supports process environment updates even with other threads.
        unsafe { set_var("RUNE_WHOLE_FRAMES", "1") };
    }
    let args = Args::try_parse().unwrap_or_else(|err| {
        #[cfg(windows)]
        attach_console();
        err.exit()
    });
    if args.backup.requested() {
        #[cfg(windows)]
        attach_console();
        return args.backup.run();
    }
    #[cfg(untitled_pgo_train)]
    if args.pgo_train {
        #[cfg(windows)]
        attach_console();
        return pgo::train();
    }
    #[cfg(windows)]
    if args.write_file_association_script {
        use std::{env::current_dir, fs::File, io::Write};

        attach_console();
        let path = current_dir()?.join("register-file-association.cmd");
        File::create_new(&path)?
            .write_all(include_bytes!("../../../scripts/register-file-association.cmd"))?;
        println!("Created {}", path.display());
        return Ok(());
    }
    if let Some(path) = args.open_tab {
        #[cfg(windows)]
        attach_console();
        return args.log.run("untitled.open_tab", || open(&path));
    }
    let (_guard, file, _lock) = match untitled_backup::lock_editor()
        .and_then(|guard| Session::lock().map(|(file, lock)| (guard, file, lock)))
    {
        Err(e) if e.kind() == ErrorKind::WouldBlock && !args.paths.is_empty() => {
            return forward(&session_path()?.with_file_name("gui.endpoint"), &args.paths);
        }
        result => result?,
    };
    args.log.run("untitled.started", || {
        let (endpoint, requests) = Endpoint::create()?;
        let _registration = endpoint.publish(&file.with_file_name("gui.endpoint"))?;
        let session = Session::open_locked(&file, args.paths, debug)?;
        let app = app(session, file, Some(endpoint));
        let handle = app.handle();
        spawn(move || {
            while let Ok(request) = requests.recv_blocking() {
                handle.update(move |s, tx| {
                    let result = if s.composing() {
                        Err(Error::other("Finish IME composition before opening a file"))
                    } else {
                        s.session.get_mut().open_argument(request.path)
                    };
                    if result.is_ok() {
                        s.focus_editor(tx);
                        s.handle.focus();
                        s.changed(tx);
                    }
                    let _ = request.reply.send(result);
                });
            }
        });
        #[cfg(all(target_os = "macos", feature = "ime"))]
        let remove = {
            let handle = app.handle();
            install(move |key, repeat| {
                if !CAPTURE_JIS.get() {
                    return false;
                }
                if !repeat {
                    handle.update(move |s, tx| {
                        if !s.terminal.get_mut().focused() && !s.session.get_mut().tabs.is_empty() {
                            s.key(
                                &KeyEvent { key: Key::Function(key), mods: rune::Mods::NONE },
                                tx,
                            );
                        }
                    });
                }
                true
            })
        };
        app.run();
        #[cfg(all(target_os = "macos", feature = "ime"))]
        remove();
        Ok(())
    })
}

// Switching to direct input must not hand composition back to the system IME.
const OS_IME: bool = !cfg!(feature = "ime");

fn app(mut session: Session, file: PathBuf, endpoint: Option<Endpoint>) -> App<Workspace> {
    // Color and cursor boundaries can isolate kanji from the kana Rune uses to infer Japanese.
    rune::text::set_language(Some("ja"));
    #[cfg(not(test))]
    let ed_dir = config_dir().map(|dir| dir.join("untitled/ed"));
    #[cfg(test)]
    let ed_dir = file.parent().filter(|p| p.is_absolute()).map(|dir| dir.join("ed"));
    let mut spec = AppSpec::new("Untitled", (760., 420.), || unreachable!(), view::view);
    spec.min_size = Some((360., 200.));
    spec.fonts = &[
        include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf"),
        include_bytes!("../../../assets/fonts/JetBrainsMono-Bold.ttf"),
        include_bytes!("../../../assets/fonts/WarpnineMono-Regular.ttf"),
        include_bytes!("../../../assets/fonts/WarpnineMono-Bold.ttf"),
        include_bytes!("../../../assets/fonts/WarpnineSans-VF.ttf"),
        include_bytes!("../../../assets/fonts/NotoColorEmoji.ttf"),
    ];
    let font = Font::load(&file);
    spec.families = (Font::UI, font.families());
    let app = App::new(spec)
        .emoji_family("Noto Color Emoji")
        .script_fallback(*b"Zmth", "Warpnine Mono, JetBrains Mono")
        .titlebar(
            Titlebar::new(TITLE_HEIGHT)
                .own_frame(true)
                .controls(!cfg!(target_os = "linux")),
        );
    let app = if OS_IME { app.on_ime(Workspace::ime) } else { app };
    let handle = app.handle();
    let ready = handle.clone();
    app.args(Vec::new())
        .init(move || Workspace {
            current: session.workspace_id().clone(),
            inactive: Default::default(),
            panels: {
                let mut panels = Panels::default();
                panels.files = session.project_root().is_some();
                panels
            },
            last_focus: (session.active().buffer.document_id().clone(), false),
            session: RefCell::new(session),
            file,
            font,
            handle,
            endpoint,
            register: Vec::new(),
            clipboard: Default::default(),
            editor_menu: None,
            lightbox: None,
            chat: Default::default(),
            definitions: ed_dir.map(Definitions::open),
            chat_focused: false,
            sidebar_focus: None,
            reviews: Default::default(),
            project_reviews: Default::default(),
            project_lint: None,
            #[cfg(feature = "textlint")]
            lint_run: None,
            terminal: Default::default(),
            browser: Default::default(),
            git: Default::default(),
            ghosttext: Default::default(),
            nes: Default::default(),
            prediction: Default::default(),
            images: Default::default(),
            previews: Default::default(),
            panes: Default::default(),
            colors: Default::default(),
            wheel: Default::default(),
            caret: Default::default(),
            help_due: Default::default(),
            zoom_scroll: 0.,
            tab_scroll: 0.,
            tab_order: Default::default(),
            tab_drag: Default::default(),
            watch: None,
            deferred_disk: None,
            schedule: Default::default(),
            saving: false,
            searching: false,
            search_wheel: 0.,
            preedit: String::new(),
            preedit_clause: None,
            shift_tap: ShiftTap::Idle,
            title: None,
            weather: RefCell::new(Weather::Idle),
        })
        .on_ready(move |_| ready.update(Workspace::ready))
        .on_open_files(Workspace::open_files)
        .on_key_capture(Workspace::key)
        .on_modifiers(Workspace::modifiers)
        .on_focus(|s, active, tx| {
            s.shift_tap = ShiftTap::Idle;
            if !active {
                s.editor_menu = None;
            }
            s.suggestion_focus(active);
            let session = s.session.get_mut();
            let composing = (!s.preedit.is_empty() && !s.chat_focused && !session.tabs.is_empty())
                .then(|| session.panes.active());
            if let Some(i) = composing {
                // Rune finishes composition after the blur callback. Keep the save
                // request even if a watcher or focus gain also requests a refresh.
                let pending = s.deferred_disk.get_or_insert_with(|| DeferredSync {
                    document: session.tabs[i].buffer.document_id().clone(),
                    save: false,
                });
                pending.save |= !active;
            }
            let tabs = session
                .tabs
                .iter_mut()
                .enumerate()
                .filter_map(|(i, ed)| (Some(i) != composing).then_some(ed));
            let result = sync(tabs, !active, failure);
            if result.changed || result.failed {
                s.changed(tx);
            }
        })
        .on_quit_request(Workspace::quit)
}

#[cfg(test)]
mod tests;
