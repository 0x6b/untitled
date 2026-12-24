use std::{
    cell::RefCell,
    collections::HashMap,
    ops::Range,
    path::PathBuf,
    sync::Arc,
    thread::{sleep, spawn},
    time::Duration,
};

use imara_diff::{Algorithm, Diff, InternedInput};
use rune::{Color, El, el};
use rune_kit::Kit;
use untitled_core::editor::{Editor, TextVersion};
use untitled_vcs::{Baseline, Status, markers};

use crate::{Workspace, review::change_colors};

#[derive(Default)]
pub struct Git {
    pub files: HashMap<PathBuf, Status>,
    panes: [RefCell<Pane>; 2],
}

#[derive(Default)]
struct Pane {
    request: Option<(TextVersion, Arc<Baseline>)>,
    running: bool,
    rows: Arc<Rows>,
    hovered: Option<usize>,
}

impl Workspace {
    // Schedule the next read only after this one finishes, even on slow UNC shares.
    pub fn poll_git(&mut self) {
        let session = self.session.get_mut();
        let panes: Vec<_> = session
            .panes
            .tabs()
            .iter()
            .filter_map(|&i| session.tabs.get(i))
            .filter(|e| {
                !e.path.as_os_str().is_empty()
                    && e.ghosttext_source.is_none()
                    && !e.ghosttext_connected
            })
            .map(|e| e.path.clone())
            .collect();
        let files = if self.panels.files { self.browser.git_paths() } else { Vec::new() };
        let handle = self.handle.clone();
        spawn(move || {
            let next = markers(&files, &panes);
            handle.update_if(move |s, tx| {
                if s.git.files == next {
                    return false;
                }
                s.git.files = next;
                tx.instant();
                true
            });
            sleep(Duration::from_secs(2));
            handle.update_if(|s, _| {
                s.poll_git();
                false
            });
        });
    }

    pub fn git_rows(&self, p: usize, ed: &Editor) -> Option<Arc<Rows>> {
        let base = self.git.files.get(&ed.path)?.baseline.as_ref()?;
        let mut pane = self.git.panes[p].borrow_mut();
        if pane.running || ed.buffer.text().len() > 2 * 1024 * 1024 {
            return None;
        }
        let version = ed.buffer.text_version();
        if pane.request.as_ref().is_some_and(|(v, b)| v == version && b == base) {
            return Some(pane.rows.clone());
        }
        pane.request = Some((version.clone(), base.clone()));
        pane.hovered = None;
        pane.running = true;
        let base = base.clone();
        let buffer = ed.buffer.snapshot();
        let handle = self.handle.clone();
        spawn(move || {
            let rows = rows(&base.head, &buffer);
            handle.update(move |s, tx| {
                let pane = s.git.panes[p].get_mut();
                pane.rows = Arc::new(rows);
                pane.running = false;
                tx.instant();
            });
        });
        None
    }
}

#[derive(Default)]
pub struct Rows(Vec<Change>);

pub struct Change {
    pub lines: Range<usize>,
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

fn rows(head: &str, buffer: &str) -> Rows {
    let head = head.replace("\r\n", "\n");
    let buffer = buffer.replace("\r\n", "\n");
    let input = InternedInput::new(head.as_str(), buffer.as_str());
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
            before: input.before[before].iter().map(|&t| input.interner[t]).collect(),
            after: input.after[after].iter().map(|&t| input.interner[t]).collect(),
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
        self.panes[p].borrow().hovered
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
            .hover_delays(Duration::from_millis(180), Duration::ZERO)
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
