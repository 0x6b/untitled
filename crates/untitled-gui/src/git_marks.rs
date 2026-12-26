use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashMap,
    ops::Range,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use imara_diff::{Algorithm, Diff, InternedInput};
use rune::{Color, El, el};
use rune_kit::Kit;
use untitled_app::editor::{
    TextVersion,
    repository::{Baseline, Status},
    session::{Session, WorkspaceId},
};
use untitled_host::runtime_log::failure;

use crate::{Workspace, review::change_colors};

#[derive(Default)]
pub struct Git {
    pub files: HashMap<PathBuf, Status>,
    panes: [RefCell<Pane>; 2],
}

#[derive(Clone, PartialEq)]
enum Base {
    Repository(Arc<Baseline>),
    Builtin(&'static str),
}

#[derive(Default)]
struct Pane {
    request: Option<(TextVersion, Base)>,
    running: bool,
    rows: Arc<Rows>,
    hovered: Option<usize>,
    preview: Option<usize>,
}

impl Workspace {
    // Schedule the next read only after this one finishes, even on slow UNC shares.
    pub fn poll_git(&mut self) {
        let files = if self.panels.files { self.browser.git_paths() } else { Vec::new() };
        let markers = self.session.get_mut().repository_markers(files);
        let handle = self.handle.clone();
        if let Err(e) = rune::task::spawn("git-status", move || {
            let next = markers();
            handle.update_if(move |s, tx| {
                if s.git.files == next {
                    return false;
                }
                s.git.files = next;
                tx.instant();
                true
            });
            if let Err(e) = rune::task::spawn_after("git-poll", Duration::from_secs(2), move || {
                handle.update_if(|s, _| {
                    s.poll_git();
                    false
                });
            }) {
                failure("git.poll_failed", &e);
            }
        }) {
            failure("git.status_failed", &e);
        }
    }

    pub fn git_rows(&self, p: usize, session: &Session) -> Option<Arc<Rows>> {
        let ed = session.tabs.get(*session.panes.tabs().get(p)?)?;
        let base = if session.workspace_id() == &WorkspaceId::EdSkills {
            let path = session.skill_path(&ed.path)?;
            Base::Builtin(untitled_assistant::definitions::builtin_file(&path.to_str()?.replace('\\', "/"))?)
        } else {
            Base::Repository(self.git.files.get(&ed.path)?.baseline.clone()?)
        };
        let mut pane = self.git.panes[p].borrow_mut();
        if pane.running || ed.buffer.text().len() > 2 * 1024 * 1024 {
            return None;
        }
        let version = ed.buffer.text_version();
        if pane
            .request
            .as_ref()
            .is_some_and(|(v, b)| v == version && b == &base)
        {
            return Some(pane.rows.clone());
        }
        pane.request = Some((version.clone(), base.clone()));
        pane.hovered = None;
        pane.preview = None;
        let buffer = ed.buffer.snapshot();
        let handle = self.handle.clone();
        pane.running = rune::task::spawn("git-diff", move || {
            let head = match &base {
                Base::Repository(b) => b.head.as_str(),
                Base::Builtin(text) => text,
            };
            let rows = rows(head, &buffer);
            handle.update(move |s, tx| {
                let pane = s.git.panes[p].get_mut();
                pane.rows = Arc::new(rows);
                pane.running = false;
                tx.instant();
            });
        })
        .is_ok();
        if !pane.running {
            pane.request = None;
        }
        None
    }

    pub(crate) fn revert_change(&mut self, p: usize, at: usize, shown: &Arc<Rows>) {
        // A preview can outlive the buffer, the pane, or a background HEAD refresh.
        let current = self.git_rows(p, &self.session.borrow());
        let session = self.session.get_mut();
        if !current.is_some_and(|rows| Arc::ptr_eq(&rows, shown)) {
            session.active().msg = "Change is out of date. Review the marker again.".into();
            return;
        }
        let Some(change) = shown.get(at) else { return };
        session.panes.focus_on(p);
        session
            .active()
            .revert_lines(change.source.clone(), &change.before);
    }
}

#[derive(Default)]
pub struct Rows(Vec<Change>);

pub struct Change {
    pub lines: Range<usize>,
    // Unlike the marker, a deletion occupies zero lines and may start past EOF.
    source: Range<usize>,
    pub before: String,
    pub after: String,
    kind: Row,
}

impl Rows {
    pub fn get(&self, line: usize) -> Option<&Change> {
        let i = self.0.partition_point(|c| c.lines.end <= line);
        self.0.get(i).filter(|c| c.lines.contains(&line))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Row {
    Added,
    Modified,
    Deleted,
    DeletedAtEnd,
}

fn normalize(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") { text.replace("\r\n", "\n").into() } else { text.into() }
}

fn rows(head: &str, buffer: &str) -> Rows {
    let head = normalize(head);
    let buffer = normalize(buffer);
    let input = InternedInput::new(head.as_ref(), buffer.as_ref());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    let last = buffer.bytes().filter(|&b| b == b'\n').count();
    let mut rows = Vec::new();
    for h in diff.hunks() {
        let before = h.before.start as usize..h.before.end as usize;
        let after = h.after.start as usize..h.after.end as usize;
        let start = after.start.min(last);
        let kind = if after.start > last {
            Row::DeletedAtEnd
        } else if after.is_empty() {
            Row::Deleted
        } else if before.is_empty() {
            Row::Added
        } else {
            Row::Modified
        };
        rows.push(Change {
            lines: start..start + after.len().max(1),
            source: after.clone(),
            before: input.before[before]
                .iter()
                .map(|&t| input.interner[t])
                .collect(),
            after: input.after[after]
                .iter()
                .map(|&t| input.interner[t])
                .collect(),
            kind,
        });
    }
    Rows(rows)
}

pub fn blue(kit: &Kit) -> Color {
    Color::srgb(if kit.dark { 0x70baff } else { 0x0969da })
}

pub fn file_color(kit: &Kit, changed: bool, staged: bool) -> Option<Color> {
    match (changed, staged) {
        (true, _) => Some(blue(kit)),
        (false, true) => Some(change_colors(kit).1),
        (false, false) => None,
    }
}

impl Git {
    pub fn hovered(&self, p: usize) -> Option<usize> {
        let pane = self.panes[p].borrow();
        pane.preview.or(pane.hovered)
    }

    pub(super) fn hover_preview(&mut self, p: usize, at: usize, inside: bool) {
        let pane = self.panes[p].get_mut();
        if inside || pane.preview == Some(at) {
            pane.preview = inside.then_some(at);
        }
    }
}

impl Change {
    pub fn marker(&self, kit: &Kit, p: usize, at: usize, y: f32, line: f32) -> El {
        let (red, green) = change_colors(kit);
        let mark = match self.kind {
            Row::Added | Row::Modified => {
                let color = if self.kind == Row::Added { green } else { blue(kit) };
                el().size(3., line - 2.).fill(color).absolute(5., 1.)
            }
            Row::Deleted | Row::DeletedAtEnd => {
                let top = if self.kind == Row::DeletedAtEnd { line - 3. } else { 0. };
                el().size(7., 3.).fill(red).absolute(3., top)
            }
        };
        el().key(format!("git-mark-{p}-{at}"))
            .size(13., line)
            .absolute(0., y)
            .child(mark)
            .hover_delays(Duration::from_millis(180), Duration::from_millis(120))
            .on_hover_change(move |s: &mut Workspace, inside, tx| {
                let hovered = &mut s.git.panes[p].get_mut().hovered;
                if inside || *hovered == Some(at) {
                    *hovered = inside.then_some(at);
                    tx.instant();
                }
            })
    }
}

#[test]
fn gutter_reverts_only_the_previewed_change() {
    use crate::{app, tests::choose};
    use rune::Env;
    use std::time::Instant;
    use untitled_app::{editor::action::Action, test_support::tempdir};

    let dir = tempdir().unwrap();
    let db = dir.path().join("session.sqlite");
    let session = Session::open_locked(&db, vec![], |_| {}).unwrap();
    let mut rt = app(session, db, None).headless_runtime((1120., 640.), Env::new(false, 1.));
    rt.frame(0.);
    let original = rt
        .state
        .definitions
        .as_ref()
        .unwrap()
        .builtin("translate")
        .unwrap();
    let edited = format!("new line\n{original}\nKeep this addition.\n");
    rt.update(|s, tx| {
        let file = s
            .definitions
            .as_ref()
            .unwrap()
            .new_file("translate", None)
            .unwrap();
        let session = s.session.get_mut();
        session.add(file.path).unwrap();
        let ed = session.active();
        ed.load_template(&file.text);
        ed.replace(0, original.len(), &edited);
        ed.set_external_selection(0..0);
        s.changed(tx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let (x, y) = loop {
        rt.frame(0.05);
        if let Some(point) = rt.find("git-mark-0-0") {
            break point;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    };
    rt.pointer_move(x, y);
    rt.frame(0.3);
    rt.frame(0.3);
    assert!(rt.find("git-preview").is_some());
    let (bx, by) = rt.find("revert-change").unwrap();
    rt.pointer_move(x + 8., y);
    rt.frame(0.05);
    rt.pointer_move(bx, by);
    rt.frame(0.3);
    rt.frame(0.3);
    assert!(rt.find("revert-change").is_some());
    rt.pointer_move(1050., 510.);
    rt.frame(0.3);
    rt.frame(0.3);
    assert!(rt.find("git-preview").is_none());
    rt.pointer_move(x, y);
    rt.frame(0.3);
    rt.frame(0.3);
    rt.pointer_move(bx, by);
    rt.frame(0.3);
    rt.frame(0.3);
    choose(&mut rt, "revert-change");
    rt.frame(0.3);
    assert!(rt.find("git-preview").is_none());
    let ed = rt.state.session.get_mut().active();
    assert_eq!(
        ed.buffer.text(),
        format!("{original}\nKeep this addition.\n")
    );
    assert!(!ed.path.exists());
    ed.run_action(Action::Undo, &mut vec![]);
    assert_eq!(ed.buffer.text(), edited);
}

#[test]
fn revert_preserves_other_hunks_and_line_endings() {
    use untitled_app::editor::{Editor, action::Action};
    for (base, current, line, expected) in [
        (
            "猫\n犬\n鳥\n空\n雨\n",
            "猫\r\n犬犬\r\n鳥鳥\r\n空\r\n雪\r\n",
            2,
            "猫\r\n犬\r\n鳥\r\n空\r\n雪\r\n",
        ),
        ("猫\n犬\n", "猫\n", 1, "猫\n犬\n"),
        ("猫\n犬", "犬", 0, "猫\n犬"),
        ("猫\n", "", 0, "猫\n"),
        ("猫\n", "猫\n犬", 1, "猫\n"),
        ("猫", "猫\n", 0, "猫"),
    ] {
        let mut ed = Editor::from_text(current.into());
        let changes = rows(base, current);
        let change = changes.get(line).unwrap();
        ed.revert_lines(change.source.clone(), &change.before);
        assert_eq!(ed.buffer.text(), expected);
        ed.run_action(Action::Undo, &mut vec![]);
        assert_eq!(ed.buffer.text(), current);
    }
}

#[test]
fn gutter_tracks_only_the_current_text_against_head() {
    let head = "a\nb\nc\nd\n";
    let changes = rows(head, "new\r\na\r\nB\r\nC\r\nd\r\n");
    let added = changes.get(0).unwrap();
    assert_eq!(
        (added.kind, added.before.as_str(), added.after.as_str()),
        (Row::Added, "", "new\n")
    );
    assert!(changes.get(1).is_none());
    for line in 2..4 {
        let change = changes.get(line).unwrap();
        assert_eq!(change.kind, Row::Modified);
        assert_eq!(change.before, "b\nc\n");
        assert_eq!(change.after, "B\nC\n");
    }
    assert!(changes.get(4).is_none());
    assert!(rows(head, head).0.is_empty());
    assert!(rows("猫\r\n犬\n", "猫\n犬\n").0.is_empty());
    assert!(rows("猫\r犬\n", "猫\n犬\n").get(0).is_some());
}

#[test]
fn deletion_at_the_start_or_in_an_empty_buffer_has_an_anchor() {
    for (head, buffer, at) in [("a\nb\n", "b\n", 0), ("a\n", "", 0), ("b\na\n", "b\n", 1)] {
        let changes = rows(head, buffer);
        let change = changes.get(at).unwrap();
        assert_eq!(change.kind, Row::Deleted);
        assert_eq!(change.before, "a\n");
        assert!(change.after.is_empty());
    }
}
