#[cfg(test)]
use alloc::string::String;
use alloc::{vec, vec::Vec};

use crate::{Grid, Item, Point, Shape};

pub(crate) struct Drag {
    pub(crate) before: Vec<Item>,
    pub(crate) item: usize,
    start: Point,
    motion: Motion,
}

enum Motion {
    Move { moving: Vec<bool>, bounds: Option<(Point, Point)> },
    Resize { edges: Point, fit: Point },
    Segment { bends: Vec<Point>, index: usize, horizontal: bool },
}

impl Grid {
    pub(crate) fn drag(
        &self,
        items: &[Item],
        i: usize,
        start: Point,
        selected: bool,
    ) -> Option<Drag> {
        let edges = if selected { self.resize_edges(i, start) } else { (0, 0) };
        let motion = match items.get(i)?.shape {
            Shape::Connector(..) => {
                let points = self.endpoints.get(&i)?;
                let (_, n, horizontal) = self.handles(i).into_iter().find(|h| h.0 == start)?;
                let mut bends = self.bends(i);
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
                Motion::Segment { bends, index, horizontal }
            }
            Shape::Node { frame, .. } if edges != (0, 0) => {
                Motion::Resize { edges, fit: items[i].natural_size(frame) }
            }
            _ => {
                // Freeze membership before moving. Crossing another box cannot pick it up.
                let bounds = items[i].bounds();
                let framed = matches!(items[i].shape, Shape::Node { frame: true, .. });
                let mut moving = vec![false; items.len()];
                for (j, other) in items.iter().enumerate() {
                    let Some((a, z)) = other.bounds() else {
                        continue;
                    };
                    let overlay = matches!(other.shape, Shape::Node { frame: false, .. });
                    moving[j] = if let Some(((l, t), (r, b))) = bounds {
                        let contained = l <= a.0 && t <= a.1 && z.0 <= r && z.1 <= b;
                        let overlaps = a.0 <= r && a.1 <= b && z.0 >= l && z.1 >= t;
                        contained || overlaps && overlay && framed
                    } else {
                        overlay && self.overlaps_line(i, a, z)
                    };
                }
                moving[i] = true;
                Motion::Move { moving, bounds }
            }
        };
        Some(Drag { before: items.to_vec(), item: i, start, motion })
    }
}

impl Drag {
    /// Each preview uses the original coordinates, including after reversing direction.
    pub(crate) fn update(&self, items: &mut [Item], p: Point) {
        let (dx, dy) = (p.0 - self.start.0, p.1 - self.start.1);
        let shift = |q: Point| (q.0 + dx, q.1 + dy);
        let i = self.item;
        match &self.motion {
            Motion::Move { moving, bounds } => {
                let inside = |(x, y): Point| {
                    bounds.is_some_and(|((l, t), (r, b))| l <= x && x <= r && t <= y && y <= b)
                };
                for (j, (old, new)) in self.before.iter().zip(items).enumerate() {
                    match old.shape {
                        Shape::Node { at, frame, min } if moving[j] => {
                            new.shape = Shape::Node { at: shift(at), frame, min };
                        }
                        Shape::Line(a, b) if j == i || bounds.is_some() => {
                            new.shape = Shape::Line(
                                if j == i || inside(a) { shift(a) } else { a },
                                if j == i || inside(b) { shift(b) } else { b },
                            );
                        }
                        Shape::Connector(a, b, _, ref bends)
                            if bounds.is_some() && !bends.is_empty() && moving[a] && moving[b] =>
                        {
                            if let Shape::Connector(_, _, _, points) = &mut new.shape {
                                for (q, &origin) in points.iter_mut().zip(bends) {
                                    *q = shift(origin);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Motion::Resize { edges, fit } => {
                let Shape::Node { mut at, frame, mut min } = self.before[i].shape else {
                    unreachable!()
                };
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
                resize(&mut at.0, &mut min.0, fit.0, edges.0, dx);
                resize(&mut at.1, &mut min.1, fit.1, edges.1, dy);
                items[i].shape = Shape::Node { at, frame, min };
            }
            Motion::Segment { bends, index, horizontal } => {
                let delta = if *horizontal { dy } else { dx };
                let Shape::Connector(_, _, _, points) = &mut items[i].shape else { unreachable!() };
                if delta == 0 {
                    items[i].shape = self.before[i].shape.clone();
                    return;
                }
                points.clone_from(bends);
                for q in &mut points[*index..*index + 2] {
                    if *horizontal { q.1 += delta } else { q.0 += delta }
                }
            }
        }
    }
}

#[test]
fn moving_a_group_does_not_collect_boxes_it_crosses() {
    let node = |at, min| Item {
        shape: Shape::Node { at, frame: true, min },
        stroke: Default::default(),
        text: String::new(),
        tips: [0; 2],
    };
    let mut items = [node((1, 1), (12, 7)), node((3, 3), (0, 0)), node((20, 3), (0, 0))];
    let drag = Grid::render(&items).drag(&items, 0, (5, 1), true).unwrap();
    drag.update(&mut items, (21, 1));
    drag.update(&mut items, (6, 3));
    assert_eq!(items[0].bounds().unwrap().0, (2, 3));
    assert_eq!(items[1].bounds().unwrap().0, (4, 5));
    assert_eq!(items[2].bounds().unwrap().0, (20, 3));
    drag.update(&mut items, (5, 1));
    assert!(items.as_slice() == drag.before);
}
