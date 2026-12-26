use alloc::{borrow::ToOwned, string::String, vec, vec::Vec};
use core::mem;

use crate::{Grid, Item, Point, Shape, Stroke, TIPS, drag::Drag};

#[derive(Default)]
pub struct Drawing {
    items: Vec<Item>,
    undo: Vec<Vec<Item>>,
    redo: Vec<Vec<Item>>,
    drag: Option<Drag>,
}

impl From<Vec<Item>> for Drawing {
    fn from(items: Vec<Item>) -> Self {
        Self { items, ..Self::default() }
    }
}

impl Drawing {
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn preview(&self, i: usize, text: &str) -> Grid {
        let item =
            Item { shape: self.items[i].shape.clone(), text: text.to_owned(), ..self.items[i] };
        Grid::layout(self.items[..i].iter().chain([&item]).chain(&self.items[i + 1..]))
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        self.cancel_drag();
        if let Some(items) = self.undo.pop() {
            self.redo.push(mem::replace(&mut self.items, items));
        }
    }

    pub fn redo(&mut self) {
        self.cancel_drag();
        if let Some(items) = self.redo.pop() {
            self.undo.push(mem::replace(&mut self.items, items));
        }
    }

    fn record(&mut self, before: Vec<Item>) {
        if self.items != before {
            self.undo.push(before);
            self.redo.clear();
        }
    }

    // Labels may temporarily overlap other items while the user edits the drawing.
    pub fn label(&mut self, i: usize, text: String) {
        self.cancel_drag();
        if self.items[i].text != text {
            self.undo.push(self.items.clone());
            self.redo.clear();
            self.items[i].text = text;
        }
    }

    fn validate(&mut self, before: Vec<Item>, drag: Option<usize>) -> Result<(), &'static str> {
        let grid = Grid::render(&self.items);
        let error = grid.error.or_else(|| {
            let i = drag?;
            let Shape::Connector(_, _, _, bends) = &self.items[i].shape else {
                return None;
            };
            (self.items[i] != before[i] && grid.bends(i) != *bends)
                .then_some("No route through that position.")
        });
        if let Some(error) = error {
            self.items = before;
            return Err(error);
        }
        if self.items.len() > before.len() {
            grid.pin(&mut self.items);
        }
        self.record(before);
        Ok(())
    }

    pub fn start_drag(&mut self, grid: &Grid, i: usize, start: Point, selected: bool) {
        self.cancel_drag();
        self.drag = grid.drag(&self.items, i, start, selected);
    }

    pub fn update_drag(&mut self, p: Point) -> bool {
        let Some(drag) = &self.drag else { return false };
        drag.update(&mut self.items, p);
        true
    }

    pub fn cancel_drag(&mut self) {
        if let Some(drag) = self.drag.take() {
            self.items = drag.before;
        }
    }

    pub fn finish_drag(&mut self) -> Result<(), &'static str> {
        let Some(drag) = self.drag.take() else {
            return Ok(());
        };
        self.validate(drag.before, Some(drag.item))
    }

    pub fn add(&mut self, shape: Shape) -> Result<usize, &'static str> {
        self.cancel_drag();
        let before = self.items.clone();
        let arrow = matches!(shape, Shape::Connector(..));
        self.items.push(Item {
            shape,
            stroke: Stroke::Solid,
            text: String::new(),
            tips: [0, usize::from(arrow)],
        });
        self.validate(before, None)?;
        Ok(self.items.len() - 1)
    }

    pub fn reconnect(&mut self, i: usize, start: Point, p: Point) -> Result<(), &'static str> {
        self.cancel_drag();
        let grid = Grid::render(&self.items);
        let Some((node, Some(side))) = grid.target(p) else {
            return Ok(());
        };
        let Shape::Connector(a, b, mut sides, _) = self.items[i].shape else {
            return Ok(());
        };
        let Some(points) = grid.endpoints.get(&i) else {
            return Ok(());
        };
        let end = usize::from(node == b);
        if node != [a, b][end] || points[end] != start || sides[end] == Some(side) {
            return Ok(());
        }
        let before = self.items.clone();
        sides[end] = Some(side);
        self.items[i].shape = Shape::Connector(a, b, sides, Vec::new());
        self.validate(before, None)
    }

    pub fn stroke(&mut self, i: usize, stroke: Option<Stroke>) -> Result<(), &'static str> {
        self.cancel_drag();
        let before = self.items.clone();
        self.items[i].stroke = stroke.unwrap_or_default();
        if let Shape::Node { frame, .. } = &mut self.items[i].shape {
            *frame = stroke.is_some();
        }
        self.validate(before, None)
    }

    pub fn tip(&mut self, i: usize, end: usize, value: usize) -> Result<(), &'static str> {
        if i >= self.items.len() || end >= 2 || value >= TIPS.len() {
            return Err("Invalid line tip.");
        }
        self.cancel_drag();
        let before = self.items.clone();
        self.items[i].tips[end] = value;
        self.validate(before, None)
    }

    pub fn reset_route(&mut self, i: usize) -> Result<(), &'static str> {
        self.cancel_drag();
        let before = self.items.clone();
        let Shape::Connector(_, _, _, bends) = &mut self.items[i].shape else {
            return Ok(());
        };
        bends.clear();
        self.validate(before, None)
    }

    pub fn remove(&mut self, i: usize) {
        self.cancel_drag();
        let mut indices = vec![None; self.items.len()];
        let mut items = Vec::with_capacity(self.items.len() - 1);
        for (j, item) in self.items.iter().enumerate() {
            if i != j && !matches!(item.shape, Shape::Connector(a,b,..) if a==i || b==i) {
                indices[j] = Some(items.len());
                items.push(item.clone());
            }
        }
        for item in &mut items {
            if let Shape::Connector(a, b, ..) = &mut item.shape {
                *a = indices[*a].unwrap();
                *b = indices[*b].unwrap();
            }
        }
        self.undo.push(mem::replace(&mut self.items, items));
        self.redo.clear();
    }
}

#[test]
fn drag_is_local_to_one_drawing_and_cannot_outlive_an_edit() {
    let mut a = Drawing::default();
    let mut b = Drawing::default();
    a.add(Shape::Line((1, 2), (8, 2))).unwrap();
    let original = a.items().to_vec();
    let grid = Grid::render(a.items());
    a.start_drag(&grid, 0, (1, 2), false);
    assert!(a.update_drag((2, 3)));
    b.cancel_drag();
    assert!(b.items().is_empty());
    a.finish_drag().unwrap();
    assert!(a.items() != original);
    a.undo();
    assert!(a.items() == original);
    a.start_drag(&grid, 0, (1, 2), false);
    a.update_drag((2, 3));
    a.remove(0);
    assert!(!a.update_drag((3, 4)));
    a.cancel_drag();
    assert!(a.items().is_empty());
    a.undo();
    assert!(a.items() == original);
}

#[test]
fn invalid_tips_preserve_the_drawing_and_redo() {
    let mut drawing = Drawing::default();
    drawing.add(Shape::Line((1, 2), (8, 2))).unwrap();
    drawing.tip(0, 1, 5).unwrap();
    drawing.undo();
    for (item, end, value) in [(0, 2, 1), (0, 0, 6), (1, 0, 1)] {
        assert!(drawing.tip(item, end, value).is_err());
        assert_eq!(drawing.items()[0].tips, [0, 0]);
    }
    drawing.redo();
    assert_eq!(drawing.items()[0].tips, [0, 5]);
}

#[test]
fn deletion_remaps_surviving_connections_and_rejected_edits_preserve_redo() {
    let mut drawing = Drawing::default();
    for x in [2, 20, 40] {
        drawing.add(Shape::Node { at: (x, 4), frame: true, min: (0, 0) }).unwrap();
    }
    for i in 0..2 {
        drawing.add(Shape::Connector(i, i + 1, [None; 2], vec![])).unwrap();
    }
    let original = drawing.items().to_vec();
    drawing.remove(0);
    assert_eq!(drawing.items().len(), 3);
    assert!(matches!(drawing.items()[2].shape, Shape::Connector(0, 1, ..)));
    drawing.undo();
    assert!(drawing.add(Shape::Line((-1, 3), (4, 3))).is_err());
    drawing.stroke(0, Some(Stroke::Solid)).unwrap();
    assert!(drawing.items() == original);
    drawing.redo();
    let preview = drawing.preview(0, "日本語").source();
    assert!(drawing.items()[0].text.is_empty());
    drawing.label(0, "日本語".into());
    assert_eq!(Grid::render(drawing.items()).source(), preview);
}
