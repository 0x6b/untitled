mod checkpoint;
mod close;
mod disk;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    mem::replace,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    thread::spawn,
    time::SystemTime,
};

use async_channel::Receiver;
use checkpoint::Checkpoint;
#[cfg(not(test))]
use dirs::config_dir;
use rune::{App, AppHandle, AppSpec, KeyboardDispatch, Titlebar, Tx, text::set_language};
use rune_kit::shell::TabDragState;
use untitled_app::{
    editor::{
        DocumentId, Pending,
        presentation::TabOrder,
        remote::SessionIdentity,
        session::{LastTab, Session, WorkspaceId, absolute},
    },
    watch::sync,
};
use untitled_assistant::definitions::Definitions;
use untitled_host::{
    clipboard::RichClipboard, runtime_log::failure, startup::Weather, watch::DiskWatch,
};
use untitled_network::Network;

use crate::{
    chat::Chat,
    colors::Colors,
    context::Menu,
    font::Font,
    ghosttext::GhostText,
    git_marks::Git,
    history::History,
    inline_images::Images,
    input::ShiftTap,
    ipc::{Endpoint, Request},
    markdown::Lightbox,
    nes::Nes,
    pane::{Caret, Wheel},
    panels::Panels,
    prediction::Prediction,
    presentation::MarkdownPresentation,
    preview::Previews,
    review::{ProjectReview, Review},
    sidebar::Browser,
    terminal::Terminal,
    view::{self, TITLE_HEIGHT},
};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Panel {
    Preview,
    Terminal,
    Ed,
    Files,
    Outline,
    History,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum SidebarFocus {
    Files,
    Outline(usize),
    History,
}

#[derive(Default)]
struct InactiveView {
    project_lint: Option<ProjectReview>,
    terminal: Terminal,
    browser: Browser,
    explorer: bool,
    history: bool,
    tabs: TabOrder,
}

pub(super) struct Workspace {
    pub(super) current: WorkspaceId,
    inactive: HashMap<WorkspaceId, InactiveView>,
    pub(super) session: RefCell<Session>,
    last_focus: (DocumentId, bool),
    pub(super) file: PathBuf,
    pub(super) network: Network,
    pub(super) font: Font,
    pub(super) handle: AppHandle<Self>,
    pub(super) register: Vec<String>,
    pub(super) clipboard: RichClipboard,
    pub(super) editor_menu: Option<Menu>,
    pub(super) lightbox: Option<Lightbox>,
    pub(super) diagram: Option<crate::diagram::Diagram>,
    pub(super) diagram_marks: [RefCell<crate::diagram::Marks>; 2],
    pub(super) panels: Panels,
    pub(super) chat: Chat,
    pub(super) definitions: Option<Definitions>,
    pub(super) chat_focused: bool,
    pub(super) sidebar_focus: Option<SidebarFocus>,
    pub(super) reviews: RefCell<HashMap<DocumentId, Review>>,
    pub(super) project_reviews: HashMap<(i64, usize), ProjectReview>,
    pub(super) project_lint: Option<ProjectReview>,
    pub(super) lint_run: Option<Arc<()>>,
    pub(super) terminal: RefCell<Terminal>,
    pub(super) browser: Browser,
    pub(super) history: History,
    pub(super) git: Git,
    pub(super) ghosttext: GhostText,
    pub(super) nes: Nes,
    pub(super) prediction: Prediction,
    pub(super) images: Rc<RefCell<Images>>,
    pub(super) previews: RefCell<Previews>,
    pub(super) panes: [RefCell<MarkdownPresentation>; 2],
    pub(super) colors: [RefCell<Colors>; 2],
    pub(super) wheel: [Wheel; 2],
    pub(super) caret: RefCell<Caret>,
    pub(super) help_due: Cell<Option<SystemTime>>,
    pub(super) zoom_scroll: f32,
    pub(super) tab_scroll: f32,
    pub(super) tab_order: TabOrder,
    pub(super) tab_drag: TabDragState,
    pub(super) endpoint: Option<Endpoint>,
    watch: Option<DiskWatch>,
    checkpoint: Checkpoint,
    pub(super) searching: bool,
    pub(super) search_wheel: f32,
    pub(super) shift_tap: ShiftTap,
    title: Option<PathBuf>,
    pub(super) weather: RefCell<Weather<()>>,
}

impl Workspace {
    pub(super) fn listen(handle: AppHandle<Self>, requests: Receiver<Request>) {
        spawn(move || {
            while let Ok(request) = requests.recv_blocking() {
                handle.update(move |s, tx| {
                    let result = s.session.get_mut().open_argument(request.path);
                    if result.is_ok() {
                        s.focus_opened_files(tx);
                    }
                    let _ = request.reply.send(result);
                });
            }
        });
    }

    fn focus_opened_files(&mut self, tx: &mut Tx) {
        self.focus_editor(tx);
        self.handle.focus();
        self.changed(tx);
    }

    pub(super) fn open_files(&mut self, paths: &[PathBuf], tx: &mut Tx) {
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
            self.focus_opened_files(tx);
        } else {
            self.changed(tx);
        }
    }

    fn ready(&mut self, tx: &mut Tx) {
        *self.weather.get_mut() = Weather::Idle;
        self.watch_files();
        self.start_ghosttext();
        self.changed(tx);
        self.poll_git();
        let handle = self.handle.clone();
        self.network.set_waker(move || {
            handle.update(|s, tx| {
                if s.session.get_mut().poll_network(&mut s.network) {
                    s.changed(tx);
                }
            });
        });
    }

    pub(super) fn changed(&mut self, tx: &mut Tx) {
        tx.instant();
        self.session.get_mut().poll_network(&mut self.network);
        while let Some(index) = self.session.get_mut().take_saved_tab() {
            self.close(index, LastTab::NewScratch, tx);
        }
        self.attach_manuscript_review();
        let session = self.session.get_mut();
        if session.tabs.is_empty() && !session.has_explorer() {
            return;
        }
        self.save_on_focus_change();
        self.refresh_ed();
        self.sync_workspace(tx);
        self.sync_editor(tx);
        self.track_folders();
        self.schedule_search_poll();
        self.chat_follow();
        self.sync_ghosttext();
        self.update_suggestions();
        self.schedule_checkpoint();
    }

    fn refresh_ed(&mut self) {
        let Some(defs) = &mut self.definitions else { return };
        let session = self.session.get_mut();
        let received = session.take_ed_change();
        let dir = defs.root();
        let mut reload = received;
        for ed in session.all_tabs_mut() {
            if ed.take_saved() && ed.path.starts_with(dir) {
                reload = true;
            }
            if !received || ed.buffer.is_dirty() || ed.has_japanese_preedit() {
                continue;
            }
            let Ok(path) = ed.path.strip_prefix(dir) else { continue };
            if ed.path.exists() {
                sync([ed], false, failure);
            } else if let Some(text) = untitled_assistant::definitions::builtin_file(
                &path.to_string_lossy().replace('\\', "/"),
            ) {
                ed.load_template(text);
            } else if path == std::path::Path::new("PREFERENCES.md") {
                ed.load_template("");
            }
        }
        if reload && let Err(error) = defs.reload() {
            session.active().msg = format!("Ed settings not applied: {error}");
        }
    }

    pub(super) fn terminal_for(&mut self, id: &WorkspaceId) -> Option<(&mut Terminal, bool)> {
        if id == &self.current {
            Some((self.terminal.get_mut(), true))
        } else {
            self.inactive.get_mut(id).map(|view| (&mut view.terminal, false))
        }
    }

    fn window_focus(&mut self, active: bool, tx: &mut Tx) {
        self.shift_tap = ShiftTap::Idle;
        if !active {
            self.editor_menu = None;
        }
        self.suggestion_focus(active);
        self.sync_on_focus(active, tx);
    }

    fn sync_workspace(&mut self, tx: &mut Tx) {
        let session = self.session.get_mut();
        if &self.current != session.workspace_id() {
            let previous = replace(&mut self.current, session.workspace_id().clone());
            let next = self.inactive.remove(&self.current).unwrap_or_else(|| InactiveView {
                explorer: session.has_explorer(),
                ..Default::default()
            });
            self.browser.blur();
            self.terminal.get_mut().blur();
            self.lint_run.take();
            if let Some(project) = &mut self.project_lint {
                project.cancel_navigation();
            }
            self.inactive.insert(
                previous,
                InactiveView {
                    project_lint: replace(&mut self.project_lint, next.project_lint),
                    browser: replace(&mut self.browser, next.browser),
                    terminal: self.terminal.replace(next.terminal),
                    tabs: replace(&mut self.tab_order, next.tabs),
                    explorer: replace(&mut self.panels.files, next.explorer),
                    history: replace(&mut self.panels.history, next.history),
                },
            );
            self.sidebar_focus = None;
            self.panels.workspace_menu = false;
            self.panels.network_menu = false;
            self.panels.reset();
            self.nes.clear();
            sync(&mut session.tabs, false, failure);
        }
        let files_focused = self.sidebar_focus == Some(SidebarFocus::Files);
        if self.current == WorkspaceId::EdSkills {
            if let Some(defs) = &self.definitions {
                self.browser.follow_skills(defs, session, files_focused, tx);
            }
        } else {
            self.browser.update(session, &self.network, self.panels.files, files_focused, tx);
        }
        self.sync_history();
    }

    fn sync_editor(&mut self, tx: &mut Tx) {
        let session = self.session.get_mut();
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
        if self.editor_menu.is_none()
            && !self.panels.workspace_menu
            && !self.panels.network_menu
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
    }
}

pub(super) fn app(
    mut session: Session,
    file: PathBuf,
    endpoint: Option<Endpoint>,
) -> App<Workspace> {
    // Color and cursor boundaries can isolate kanji from the kana Rune uses to infer Japanese.
    set_language(Some("ja"));
    #[cfg(not(test))]
    let config = config_dir().map(|dir| dir.join("untitled"));
    #[cfg(test)]
    let config = file.parent().filter(|p| p.is_absolute()).map(PathBuf::from);
    // Match editor tab paths while leaving the Ed directory itself for link validation.
    let ed_dir = config.map(|dir| absolute(&dir).unwrap_or(dir).join("ed"));
    if let Some(dir) = &ed_dir {
        session.set_skills_root(dir.join("skills"));
    }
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
    spec.families = (font.families(), font.families());
    let app = App::new(spec)
        .emoji_family("Noto Color Emoji")
        .script_fallback(*b"Zmth", "Warpnine Mono, JetBrains Mono")
        .titlebar(
            Titlebar::new(TITLE_HEIGHT)
                .own_frame(true)
                .controls(!cfg!(target_os = "linux")),
        );
    let app = if cfg!(windows) { app.keyboard_dispatch(KeyboardDispatch::Immediate) } else { app };
    let handle = app.handle();
    let ready = handle.clone();
    app.args(Vec::new())
        .init(move || Workspace {
            current: session.workspace_id().clone(),
            inactive: Default::default(),
            panels: {
                let mut panels = Panels::default();
                panels.files = session.has_explorer();
                panels
            },
            last_focus: (session.active().buffer.document_id().clone(), false),
            session: RefCell::new(session),
            network: Network::resume(&SessionIdentity(&file)),
            file,
            font,
            handle,
            endpoint,
            register: Vec::new(),
            clipboard: Default::default(),
            editor_menu: None,
            lightbox: None,
            diagram: None,
            diagram_marks: Default::default(),
            chat: Default::default(),
            definitions: ed_dir.map(Definitions::open),
            chat_focused: false,
            sidebar_focus: None,
            reviews: Default::default(),
            project_reviews: Default::default(),
            project_lint: None,
            lint_run: None,
            terminal: Default::default(),
            browser: Default::default(),
            history: Default::default(),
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
            checkpoint: Default::default(),
            searching: false,
            search_wheel: 0.,
            shift_tap: ShiftTap::Idle,
            title: None,
            weather: RefCell::new(Weather::Unavailable),
        })
        .on_ready(move |_| ready.update(Workspace::ready))
        .on_open_files(Workspace::open_files)
        .on_key_capture(Workspace::key)
        .on_modifiers(Workspace::modifiers)
        .on_focus(Workspace::window_focus)
        .on_quit_request(Workspace::quit)
}
