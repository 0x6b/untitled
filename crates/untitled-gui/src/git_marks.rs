use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    thread::{sleep, spawn},
    time::Duration,
};

use imara_diff::{Algorithm, Diff, InternedInput};
use rune::{Color, El, el};
use rune_kit::Kit;
use untitled_core::editor::{Editor, TextVersion};
use untitled_git::{Baseline, Status, markers};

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
    rows: Arc<Vec<Row>>,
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

    pub fn git_rows(&self, p: usize, ed: &Editor) -> Option<Arc<Vec<Row>>> {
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

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Row {
    #[default]
    Unchanged,
    Added,
    Modified,
    Deleted,
    DeletedAtEnd,
}

fn rows(head: &str, buffer: &str) -> Vec<Row> {
    let head = head.replace("\r\n", "\n");
    let buffer = buffer.replace("\r\n", "\n");
    let input = InternedInput::new(head.as_str(), buffer.as_str());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    let last = buffer.bytes().filter(|&b| b == b'\n').count();
    let mut rows = vec![Row::Unchanged; last + 1];
    for h in diff.hunks() {
        if h.after.is_empty() {
            let at = h.after.start as usize;
            rows[at.min(last)] = if at > last { Row::DeletedAtEnd } else { Row::Deleted };
        } else {
            let change = if h.before.is_empty() { Row::Added } else { Row::Modified };
            rows[h.after.start as usize..h.after.end as usize].fill(change);
        }
    }
    rows
}

pub fn blue(kit: &Kit) -> Color {
    Color::srgb(if kit.dark { 0x70baff } else { 0x0969da })
}

impl Row {
    pub fn paint(&self, page: El, kit: &Kit, y: f32, line: f32) -> El {
        let (red, green) = change_colors(kit);
        match self {
            Self::Unchanged => page,
            Self::Added | Self::Modified => {
                let color = if *self == Self::Added { green } else { blue(kit) };
                page.child(el().size(3., line - 2.).fill(color).absolute(5., y + 1.))
            }
            Self::Deleted | Self::DeletedAtEnd => {
                let top = if *self == Self::DeletedAtEnd { y + line - 3. } else { y };
                page.child(el().size(7., 3.).fill(red).absolute(3., top))
            }
        }
    }
}

#[test]
fn gutter_tracks_only_the_current_text_against_head() {
    let head = "a\nb\nc\nd\n";
    assert_eq!(
        rows(head, "new\r\na\r\nB\r\nc\r\n"),
        [Row::Added, Row::Unchanged, Row::Modified, Row::Unchanged, Row::Deleted,]
    );
    assert_eq!(rows(head, head), [Row::Unchanged; 5]);
}

#[test]
fn deletion_at_the_start_or_in_an_empty_buffer_has_an_anchor() {
    assert_eq!(rows("a\nb\n", "b\n")[0], Row::Deleted);
    assert_eq!(rows("a\n", ""), [Row::Deleted]);
}
