mod view;

use std::{
    fs,
    io::{self, Write},
    mem,
    path::{Path, PathBuf},
    sync::Arc,
    thread::spawn,
};

use rune::{Key, KeyEvent, Phase, TextEdit, Tx};
use tempfile::NamedTempFile;
use untitled_app::editor::{DocumentId, Editor, Mode, TextVersion, is_markdown};
use untitled_diagram::{Grid, Item, Point, Shape, Source, Stroke};

use crate::{
    K, Workspace,
    input::{FieldIme, key_code, modifiers},
};

#[derive(Clone, Copy, PartialEq)]
enum Tool {
    Select,
    Box { frame: bool },
    Connect,
    Line,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Tool(Tool),
    Edit,
    Stroke(Option<Stroke>),
    Tip(usize, usize),
    ResetRoute,
    Delete,
    Undo,
    Redo,
    Apply,
    Cancel,
}

pub(super) struct Diagram {
    source: Source,
    document: DocumentId,
    version: TextVersion,
    items: Vec<Item>,
    undo: Vec<Vec<Item>>,
    redo: Vec<Vec<Item>>,
    tool: Tool,
    menu: Option<&'static str>,
    selected: Option<usize>,
    anchor: Option<Point>,
    target: Option<Point>,
    drag: Option<Drag>,
    offset: Point,
    pub(super) label: Option<Box<Label>>,
    message: Option<&'static str>,
}

struct Drag {
    start: Point,
    edges: Point,
    before: Vec<Item>,
    followers: Vec<usize>,
    segment: Option<Segment>,
}

struct Segment {
    bends: Vec<Point>,
    index: usize,
    horizontal: bool,
}

pub(super) struct Label {
    pub edit: TextEdit,
    pub ime: FieldIme,
}

impl Diagram {
    fn record(&mut self, before: Vec<Item>) {
        if self.items != before {
            self.undo.push(before);
            self.redo.clear();
        }
    }

    fn edit(&mut self, tx: &mut Tx) {
        if let Some(i) = self.selected {
            let mut edit = TextEdit::new(self.items[i].text.clone());
            edit.set_caret(edit.text.len());
            self.label = Some(Box::new(Label { edit, ime: FieldIme::default() }));
            tx.focus("input", false);
        }
    }

    fn finish_label(&mut self, tx: &mut Tx) {
        if let Some(mut label) = self.label.take() {
            if let Some(i) = self.selected {
                let before = self.items.clone();
                self.items[i].text = mem::take(&mut label.edit.text);
                self.record(before);
            }
            tx.blur();
        }
    }

    fn preview(&self) -> Grid {
        if let (Some(i), Some(label)) = (self.selected, &self.label) {
            let mut items = self.items.clone();
            items[i].text.clone_from(&label.edit.text);
            Grid::render(&items)
        } else {
            Grid::render(&self.items)
        }
    }

    fn remove(&mut self, i: usize) {
        let mut indices = vec![None; self.items.len()];
        let mut next = 0;
        for (j, index) in indices.iter_mut().enumerate() {
            if i != j && !matches!(self.items[j].shape, Shape::Connector(a,b,..) if a==i || b==i) {
                *index = Some(next);
                next += 1;
            }
        }
        self.selected = self.selected.and_then(|j| indices[j]);
        let mut keep = indices.iter();
        self.items.retain_mut(|item| {
            if keep.next().unwrap().is_none() {
                return false;
            }
            if let Shape::Connector(a, b, ..) = &mut item.shape {
                *a = indices[*a].unwrap();
                *b = indices[*b].unwrap();
            }
            true
        });
    }

    fn pointer(&mut self, p: Point, phase: Phase, clicks: usize, tx: &mut Tx) {
        if phase == Phase::Down {
            self.finish_label(tx);
            self.message = None;
        }
        if let Some(Drag { start, edges, before, followers, segment }) = &self.drag {
            let shift = |q: Point| (q.0 + p.0 - start.0, q.1 + p.1 - start.1);
            let i = self.selected.unwrap();
            for &j in followers {
                if let Shape::Node { at, .. } = &mut self.items[j].shape {
                    *at = shift(before[j].bounds().unwrap().0);
                }
            }
            self.items[i].shape = match before[i].shape {
                Shape::Node { mut at, frame, mut min } => {
                    if *edges == (0, 0) {
                        at = shift(at);
                        let ((l, t), (r, b)) = before[i].bounds().unwrap();
                        let inside = |(x, y): Point| l <= x && x <= r && t <= y && y <= b;
                        for (old, new) in before.iter().zip(&mut self.items) {
                            if let Shape::Connector(a, b, sides, ref bends) = old.shape
                                && !bends.is_empty()
                                && [a, b].iter().all(|&id| id == i || followers.contains(&id))
                            {
                                new.shape = Shape::Connector(
                                    a,
                                    b,
                                    sides,
                                    bends.iter().copied().map(shift).collect(),
                                );
                            }
                            if let Shape::Line(a, b) = old.shape {
                                new.shape = Shape::Line(
                                    if inside(a) { shift(a) } else { a },
                                    if inside(b) { shift(b) } else { b },
                                );
                            }
                        }
                    } else {
                        let resize =
                            |origin: &mut i32, floor: &mut i32, fit: i32, edge: i32, delta: i32| {
                                if edge == 0 || delta == 0 {
                                    return;
                                }
                                let old = fit.max(*floor);
                                let size = (old + edge * delta).max(fit);
                                if edge < 0 {
                                    *origin += old - size;
                                }
                                *floor = if size == fit { 0 } else { size };
                            };
                        let (w, h) = before[i].natural_size(frame);
                        resize(&mut at.0, &mut min.0, w, edges.0, p.0 - start.0);
                        resize(&mut at.1, &mut min.1, h, edges.1, p.1 - start.1);
                    }
                    Shape::Node { at, frame, min }
                }
                Shape::Line(a, b) => Shape::Line(shift(a), shift(b)),
                Shape::Connector(a, b, sides, _) => {
                    let segment = segment.as_ref().unwrap();
                    let delta = if segment.horizontal { p.1 - start.1 } else { p.0 - start.0 };
                    if delta == 0 {
                        before[i].shape.clone()
                    } else {
                        let mut bends = segment.bends.clone();
                        for q in &mut bends[segment.index..segment.index + 2] {
                            if segment.horizontal { q.1 += delta } else { q.0 += delta }
                        }
                        Shape::Connector(a, b, sides, bends)
                    }
                }
            };
            if phase == Phase::Up {
                let before = self.drag.take().unwrap().before;
                let preview = self.preview();
                if let Some(error) = preview.error {
                    self.items = before;
                    self.message = Some(error);
                } else if let Shape::Connector(_, _, _, bends) = &self.items[i].shape
                    && self.items[i] != before[i]
                    && preview.bends(i) != *bends
                {
                    self.items = before;
                    self.message = Some("No route through that position.");
                } else {
                    self.record(before);
                }
            }
            return;
        }
        if self.anchor.is_some() && self.tool != Tool::Line {
            self.target = (phase != Phase::Up).then_some(p);
        }
        if self.tool == Tool::Select
            && let Some(start) = self.anchor
        {
            if phase != Phase::Up {
                return;
            }
            self.anchor = None;
            if p == start {
                return;
            }
            let Some(i) = self.selected else { return };
            let grid = self.preview();
            let Some((node, Some(side))) = grid.target(p) else { return };
            let Shape::Connector(a, b, mut sides, _) = self.items[i].shape else { return };
            let Some(points) = grid.endpoints.get(&i) else { return };
            let end = usize::from(node == b);
            if node != [a, b][end] || points[end] != start || sides[end] == Some(side) {
                return;
            }
            let before = self.items.clone();
            sides[end] = Some(side);
            self.items[i].shape = Shape::Connector(a, b, sides, Vec::new());
            if let Some(error) = self.preview().error {
                self.items = before;
                self.message = Some(error);
            } else {
                self.record(before);
            }
            return;
        }
        if phase != Phase::Down && !(phase == Phase::Up && self.anchor.is_some_and(|a| a != p)) {
            return;
        }
        let grid = self.preview();
        let hit = |q| grid.cells.get(&q).map(|v| v.0);
        let shape = match self.tool {
            Tool::Select => {
                let previous = mem::replace(&mut self.selected, hit(p));
                if let Some(i) = self.selected {
                    if clicks >= 2 {
                        self.edit(tx);
                    } else if let Some(points) = grid.endpoints.get(&i) {
                        if points.contains(&p) {
                            self.anchor = Some(p);
                        } else if let Some((_, n, horizontal)) =
                            grid.handles(i).into_iter().find(|h| h.0 == p)
                        {
                            let mut bends = grid.bends(i);
                            let stub = |a: Point, b: Point| {
                                let inset = |v: i32| v.signum() * (v.abs() / 4).max(1);
                                (a.0 + inset(b.0 - a.0), a.1 + inset(b.1 - a.1))
                            };
                            let first = bends.first().copied().unwrap_or(points[1]);
                            if n == bends.len() {
                                let q = stub(points[1], bends.last().copied().unwrap_or(points[0]));
                                bends.extend([q, q]);
                            }
                            let index = if n == 0 {
                                let q = stub(points[0], first);
                                bends.splice(0..0, [q, q]);
                                1
                            } else {
                                n - 1
                            };
                            self.drag = Some(Drag {
                                start: p,
                                edges: (0, 0),
                                before: self.items.clone(),
                                followers: Vec::new(),
                                segment: Some(Segment { bends, index, horizontal }),
                            });
                        }
                    } else if !matches!(self.items[i].shape, Shape::Connector(..)) {
                        let edges =
                            if previous == Some(i) { grid.resize_edges(i, p) } else { (0, 0) };
                        // Freeze the set before moving. Crossing another box cannot pick it up.
                        let mut followers = Vec::new();
                        if edges == (0, 0) {
                            for (j, other) in self.items.iter().enumerate() {
                                let Some((a, z)) = other.bounds() else { continue };
                                if i == j {
                                    continue;
                                }
                                let overlay =
                                    matches!(other.shape, Shape::Node { frame: false, .. });
                                let follows = if let Some(((l, t), (r, b))) = self.items[i].bounds()
                                {
                                    let contained = l <= a.0 && t <= a.1 && z.0 <= r && z.1 <= b;
                                    let overlaps = a.0 <= r && a.1 <= b && z.0 >= l && z.1 >= t;
                                    contained
                                        || overlaps
                                            && overlay
                                            && matches!(
                                                self.items[i].shape,
                                                Shape::Node { frame: true, .. }
                                            )
                                } else {
                                    overlay && grid.overlaps_line(i, a, z)
                                };
                                if follows {
                                    followers.push(j);
                                }
                            }
                        }
                        self.drag = Some(Drag {
                            start: p,
                            edges,
                            before: self.items.clone(),
                            followers,
                            segment: None,
                        });
                    }
                }
                return;
            }
            Tool::Box { frame } => Shape::Node { at: p, frame, min: (0, 0) },
            Tool::Connect | Tool::Line => {
                if self.tool == Tool::Connect && grid.target(p).is_none() {
                    self.anchor = None;
                    self.selected = None;
                    self.message = Some("Choose a box or text.");
                    return;
                }
                let Some(a) = self.anchor.take() else {
                    self.anchor = Some(p);
                    self.selected = if self.tool == Tool::Connect {
                        grid.target(p).map(|v| v.0)
                    } else {
                        hit(p)
                    };
                    return;
                };
                if self.tool == Tool::Connect {
                    let (Some((i, from)), Some((j, to))) = (grid.target(a), grid.target(p)) else {
                        return;
                    };
                    if i == j {
                        return;
                    }
                    Shape::Connector(i, j, [from, to], Vec::new())
                } else {
                    Shape::Line(a, p)
                }
            }
        };
        let before = self.items.clone();
        let writing = matches!(shape, Shape::Node { .. });
        self.items.push(Item {
            shape,
            stroke: Stroke::Solid,
            text: String::new(),
            tips: [0, usize::from(self.tool == Tool::Connect)],
        });
        let result = self.preview();
        if let Some(error) = result.error {
            self.items = before;
            self.message = Some(error);
            return;
        }
        result.pin(&mut self.items);
        self.record(before);
        self.selected = Some(self.items.len() - 1);
        self.tool = Tool::Select;
        if writing {
            self.edit(tx);
        }
    }
}

#[derive(Default)]
pub(super) struct Marks {
    request: Option<(TextVersion, String)>,
    running: bool,
    offsets: Arc<Vec<usize>>,
}

// A content address survives moving a block, but never imports metadata from another file.
fn cache_path(db: &Path, document: &str, body: &str) -> Option<PathBuf> {
    let mut hash = blake3::Hasher::new();
    hash.update(document.as_bytes());
    hash.update(b"\0");
    hash.update(body.as_bytes());
    Some(db.parent()?.join("diagrams").join(hash.finalize().to_hex().as_str()))
}

fn restore(db: &Path, document: &str, body: &str) -> Option<Vec<Item>> {
    let data = fs::read(cache_path(db, document, body)?).ok()?;
    Source::restore(body, &data)
}

fn save_cache(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(data)?;
    file.persist(path)?;
    Ok(())
}

fn editable(ed: &Editor) -> bool {
    !ed.reading
        && ed.mode() == Mode::Normal
        && !ed.has_japanese_preedit()
        && (ed.path.as_os_str().is_empty() || is_markdown(&ed.path))
}

impl Workspace {
    pub(super) fn diagram_offsets(&self, p: usize, ed: &Editor) -> Option<Arc<Vec<usize>>> {
        if !editable(ed) {
            return None;
        }
        let document = ed.persistent_document_id()?;
        let mut marks = self.diagram_marks[p].borrow_mut();
        if marks.running {
            return None;
        }
        let version = ed.buffer.text_version();
        if marks.request.as_ref().is_some_and(|(v, id)| v == version && id == document) {
            return Some(marks.offsets.clone());
        }
        marks.request = Some((version.clone(), document.to_owned()));
        if !ed.buffer.text().contains("```") {
            marks.offsets = Arc::default();
            return None;
        }
        marks.running = true;
        let text = ed.buffer.snapshot();
        let document = document.to_owned();
        let db = self.file.clone();
        let handle = self.handle.clone();
        spawn(move || {
            let offsets = Source::candidates(&text)
                .filter_map(|(at, body)| restore(&db, &document, &body).map(|_| at))
                .collect();
            handle.update(move |s, tx| {
                let marks = s.diagram_marks[p].get_mut();
                marks.offsets = Arc::new(offsets);
                marks.running = false;
                tx.instant();
            });
        });
        None
    }

    pub(super) fn open_diagram(&mut self, tx: &mut Tx) {
        let session = self.session.get_mut();
        if session.tabs.is_empty() {
            return;
        }
        let ed = session.active();
        if !editable(ed) || ed.buffer.spans.ranges.len() > 1 {
            ed.msg = "Use a single cursor in Markdown source.".into();
            tx.instant();
            return;
        }
        let opened = Source::open(ed.buffer.text(), ed.buffer.head()).and_then(|(source, body)| {
            let Some(body) = body else { return Ok((source, Vec::new())) };
            let items = ed
                .persistent_document_id()
                .and_then(|id| restore(&self.file, id, &body))
                .ok_or("No matching diagram data. The text is unchanged.")?;
            Ok((source, items))
        });
        match opened {
            Err(msg) => ed.msg = msg.into(),
            Ok((source, items)) => {
                let document = ed.buffer.document_id().clone();
                let version = ed.buffer.text_version().clone();
                self.focus_editor(tx);
                self.diagram = Some(Diagram {
                    source,
                    document,
                    version,
                    tool: if items.is_empty() { Tool::Box { frame: true } } else { Tool::Select },
                    menu: None,
                    items,
                    undo: vec![],
                    redo: vec![],
                    selected: None,
                    anchor: None,
                    target: None,
                    drag: None,
                    offset: (0, 0),
                    label: None,
                    message: None,
                });
            }
        }
        tx.instant();
    }

    pub(super) fn diagram_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let d = self.diagram.as_mut().unwrap();
        if d.menu.is_some() {
            return false;
        }
        if let Some(label) = d.label.as_deref_mut() {
            if ev.is_command('v') {
                return false;
            }
            let mods = modifiers(ev);
            let session = self.session.get_mut();
            let Label { edit, ime } = label;
            tx.instant();
            if let Key::Text(s) = &ev.key {
                for c in s.chars() {
                    let handled = session.japanese_prompt_key(&mut ime.input, K::Char(c), mods);
                    ime.sync(edit);
                    if !handled {
                        edit.insert(c.encode_utf8(&mut [0; 4]));
                    }
                }
                return true;
            }
            if let Some(key) = key_code(&ev.key, mods) {
                if tx.key_repeat() && matches!(key, K::F(2 | 13 | 14)) {
                    return true;
                }
                let handled = session.japanese_prompt_key(&mut ime.input, key, mods);
                ime.sync(edit);
                if handled {
                    return true;
                }
            }
            match ev.key {
                Key::Enter if !ev.mods.ctrl && !ev.mods.logo => {
                    edit.insert("\n");
                    return true;
                }
                Key::Command(_) | Key::Backspace | Key::Delete => {
                    if let Some(value) = edit.key(ev, None).copy {
                        tx.copy(value);
                    }
                    return true;
                }
                _ => {}
            }
        }
        let action = match &ev.key {
            Key::Enter if ev.mods.ctrl || ev.mods.logo => Action::Apply,
            Key::Escape if d.label.is_some() => {
                d.finish_label(tx);
                tx.instant();
                return true;
            }
            _ if d.label.is_some() => return false,
            Key::Escape => Action::Tool(Tool::Select),
            Key::Delete | Key::Backspace => Action::Delete,
            Key::Text(s) => match s.as_str() {
                "b" => Action::Tool(Tool::Box { frame: true }),
                "t" => Action::Tool(Tool::Box { frame: false }),
                "a" => Action::Tool(Tool::Connect),
                "l" => Action::Tool(Tool::Line),
                "i" => Action::Edit,
                "r" => Action::ResetRoute,
                "u" => Action::Undo,
                "U" => Action::Redo,
                "d" => Action::Delete,
                _ => return true,
            },
            _ => return true,
        };
        self.diagram_action(action, tx);
        true
    }

    fn diagram_action(&mut self, action: Action, tx: &mut Tx) {
        let Some(d) = self.diagram.as_mut() else {
            return;
        };
        d.menu = None;
        d.finish_label(tx);
        if let Some(Drag { before, .. }) = d.drag.take() {
            d.items = before;
        }
        d.anchor = None;
        d.target = None;
        d.message = None;
        tx.instant();
        match action {
            Action::Tool(t) => {
                d.tool = t;
                d.selected = None;
            }
            Action::Edit => d.edit(tx),
            Action::Stroke(_) | Action::Tip(..) | Action::ResetRoute => {
                let Some(i) = d.selected else { return };
                let before = d.items.clone();
                match action {
                    Action::Stroke(stroke) => {
                        d.items[i].stroke = stroke.unwrap_or_default();
                        if let Shape::Node { frame, .. } = &mut d.items[i].shape {
                            *frame = stroke.is_some();
                        }
                    }
                    Action::Tip(n, value) => d.items[i].tips[n] = value,
                    Action::ResetRoute => {
                        let Shape::Connector(_, _, _, bends) = &mut d.items[i].shape else {
                            return;
                        };
                        bends.clear();
                    }
                    _ => unreachable!(),
                }
                if let Some(error) = d.preview().error {
                    d.items = before;
                    d.message = Some(error);
                } else {
                    d.record(before);
                }
            }
            Action::Delete => {
                if let Some(i) = d.selected {
                    let before = d.items.clone();
                    d.remove(i);
                    d.record(before);
                }
            }
            Action::Undo | Action::Redo => {
                let (from, to) = if matches!(action, Action::Undo) {
                    (&mut d.undo, &mut d.redo)
                } else {
                    (&mut d.redo, &mut d.undo)
                };
                if let Some(items) = from.pop() {
                    to.push(mem::replace(&mut d.items, items));
                }
                d.selected = None;
                d.tool = Tool::Select;
            }
            Action::Cancel | Action::Apply => {
                if matches!(action, Action::Apply) {
                    let grid = d.preview();
                    if grid.error.is_some() {
                        return;
                    }
                    let body = grid.source();
                    if body.trim().is_empty() {
                        d.message = Some("Add a box, text or line first.");
                        return;
                    }
                    let session = self.session.get_mut();
                    if session.tabs.is_empty() {
                        return;
                    }
                    let ed = session.active();
                    if ed.buffer.document_id() != &d.document
                        || ed.buffer.text_version() != &d.version
                        || ed.mode() != Mode::Normal
                        || ed.reading
                    {
                        d.message = Some("Source changed. Cancel and reopen the diagram.");
                        return;
                    }
                    let change = match d.source.prepare(ed.buffer.text(), &body, &d.items) {
                        Ok(change) => change,
                        Err(msg) => {
                            d.message = Some(msg);
                            return;
                        }
                    };
                    let saved = ed
                        .persistent_document_id()
                        .and_then(|id| cache_path(&self.file, id, &body))
                        .zip(change.cache)
                        .is_some_and(|(path, data)| save_cache(&path, &data).is_ok());
                    if let Some(edit) = change.edit {
                        ed.apply_manuscript_edits(&[edit]);
                        ed.set_external_selection(change.caret..change.caret);
                    }
                    if !saved {
                        ed.msg = "Diagram inserted as text only: local cache unavailable.".into();
                    }
                }
                self.diagram = None;
                self.focus_editor(tx);
                self.changed(tx);
            }
        }
    }
}
