mod view;

use std::{
    fs,
    io::{self, Write},
    mem,
    path::{Path, PathBuf},
    sync::Arc,
};

use rune::{Key, KeyEvent, Phase, TextEdit, Tx};
use tempfile::NamedTempFile;
use untitled_app::editor::{DocumentId, Editor, Mode, TextVersion, is_markdown};
use untitled_diagram::{Drawing, Grid, Item, Point, Shape, Source, Stroke};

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
    drawing: Drawing,
    tool: Tool,
    menu: Option<&'static str>,
    selected: Option<usize>,
    anchor: Option<Point>,
    target: Option<Point>,
    offset: Point,
    pub(super) label: Option<Box<Label>>,
    message: Option<&'static str>,
}

pub(super) struct Label {
    pub edit: TextEdit,
    pub ime: FieldIme,
}

impl Diagram {
    fn edit(&mut self, tx: &mut Tx) {
        if let Some(i) = self.selected {
            let mut edit = TextEdit::new(self.drawing.items()[i].text.clone());
            edit.set_caret(edit.text.len());
            self.label = Some(Box::new(Label { edit, ime: FieldIme::default() }));
            tx.focus("input", false);
        }
    }

    fn finish_label(&mut self, tx: &mut Tx) {
        if let Some(mut label) = self.label.take() {
            if let Some(i) = self.selected {
                self.drawing.label(i, mem::take(&mut label.edit.text));
            }
            tx.blur();
        }
    }

    fn preview(&self) -> Grid {
        if let (Some(i), Some(label)) = (self.selected, &self.label) {
            self.drawing.preview(i, &label.edit.text)
        } else {
            Grid::render(self.drawing.items())
        }
    }

    fn pointer(&mut self, p: Point, phase: Phase, clicks: usize, tx: &mut Tx) {
        if phase == Phase::Down {
            self.finish_label(tx);
            self.message = None;
        }
        if self.drawing.update_drag(p) {
            if phase == Phase::Up {
                self.message = self.drawing.finish_drag().err();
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
            self.message = self.drawing.reconnect(i, start, p).err();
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
                    } else if grid.endpoints.get(&i).is_some_and(|points| points.contains(&p)) {
                        self.anchor = Some(p);
                    } else {
                        self.drawing.start_drag(&grid, i, p, previous == Some(i));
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
        let writing = matches!(shape, Shape::Node { .. });
        match self.drawing.add(shape) {
            Ok(i) => self.selected = Some(i),
            Err(error) => {
                self.message = Some(error);
                return;
            }
        }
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
        let text = ed.buffer.snapshot();
        let document = document.to_owned();
        let db = self.file.clone();
        let handle = self.handle.clone();
        marks.running = rune::task::spawn("diagram-offsets", move || {
            let offsets = Source::candidates(&text)
                .filter_map(|(at, body)| restore(&db, &document, &body).map(|_| at))
                .collect();
            handle.update(move |s, tx| {
                let marks = s.diagram_marks[p].get_mut();
                marks.offsets = Arc::new(offsets);
                marks.running = false;
                tx.instant();
            });
        })
        .is_ok();
        if !marks.running {
            marks.request = None;
        }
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
                    drawing: items.into(),
                    selected: None,
                    anchor: None,
                    target: None,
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
        d.drawing.cancel_drag();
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
            Action::Stroke(stroke) => {
                d.message = d.selected.and_then(|i| d.drawing.stroke(i, stroke).err());
            }
            Action::Tip(n, value) => {
                d.message = d.selected.and_then(|i| d.drawing.tip(i, n, value).err());
            }
            Action::ResetRoute => {
                d.message = d.selected.and_then(|i| d.drawing.reset_route(i).err());
            }
            Action::Delete => {
                if let Some(i) = d.selected.take() {
                    d.drawing.remove(i);
                }
            }
            Action::Undo | Action::Redo => {
                if action == Action::Undo {
                    d.drawing.undo();
                } else {
                    d.drawing.redo();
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
                    let change = match d.source.prepare(ed.buffer.text(), &body, d.drawing.items())
                    {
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
