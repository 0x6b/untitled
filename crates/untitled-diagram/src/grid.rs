use alloc::{
    borrow::{Cow, ToOwned},
    collections::{BTreeMap, BTreeSet, BinaryHeap},
    format,
    string::String,
    vec,
    vec::Vec,
};
use core::cmp::Reverse;

use hashbrown::HashMap;
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub type Point = (i32, i32);
pub const SIZE: Point = (160, 96);
pub const TIPS: [(&str, &str); 6] = [
    ("None", ""),
    ("Arrow", ""),
    ("Circle", "○"),
    ("Filled circle", "●"),
    ("Diamond", "◇"),
    ("Filled diamond", "◆"),
];
const STEP: [Point; 4] = [(1, 0), (0, 1), (-1, 0), (0, -1)];

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum Stroke {
    #[default]
    Solid,
    Rounded,
    Heavy,
    Double,
    Dashed,
}

impl Stroke {
    pub fn sample(self, [start, end]: [usize; 2]) -> [String; 2] {
        let line = self.glyph(5);
        [
            format!("{}{line}{}", self.tip(start, 2), self.glyph(6)),
            format!("{}{line}{}", self.glyph(9), self.tip(end, 0)),
        ]
    }

    fn tip(self, tip: usize, direction: usize) -> &'static str {
        match tip {
            0 => self.glyph([5, 10][direction % 2]),
            1 => ["▶", "▼", "◀", "▲"][direction],
            t => TIPS[t].1,
        }
    }

    // Bits follow STEP: right, down, left, up.
    fn glyph(self, mask: u8) -> &'static str {
        match (self, mask) {
            (Self::Rounded, 3) => "╭",
            (Self::Rounded, 6) => "╮",
            (Self::Rounded, 9) => "╰",
            (Self::Rounded, 12) => "╯",
            (Self::Dashed, 5) => "╌",
            (Self::Dashed, 10) => "╎",
            (Self::Double, _) => {
                ["", "", "", "╔", "", "═", "╗", "╦", "", "╚", "║", "╠", "╝", "╩", "╣", "╬"]
                    [mask as usize]
            }
            (Self::Heavy, _) => {
                ["", "", "", "┏", "", "━", "┓", "┳", "", "┗", "┃", "┣", "┛", "┻", "┫", "╋"]
                    [mask as usize]
            }
            _ => ["", "", "", "┌", "", "─", "┐", "┬", "", "└", "│", "├", "┘", "┴", "┤", "┼"]
                [mask as usize],
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub enum Shape {
    Node {
        at: Point,
        frame: bool,
        #[serde(default)]
        min: Point,
    },
    // Unset sides are resolved once, on creation or when opening an older cache.
    Connector(usize, usize, #[serde(default)] [Option<usize>; 2], #[serde(default)] Vec<Point>),
    Line(Point, Point),
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub shape: Shape,
    #[serde(default)]
    pub stroke: Stroke,
    pub text: String,
    pub tips: [usize; 2],
}

impl Item {
    pub(crate) fn bounds(&self) -> Option<(Point, Point)> {
        let Shape::Node { at, frame, min, .. } = self.shape else { return None };
        let (w, h) = self.natural_size(frame);
        Some((at, (at.0.saturating_add(w.max(min.0) - 1), at.1.saturating_add(h.max(min.1) - 1))))
    }

    pub(crate) fn natural_size(&self, frame: bool) -> Point {
        let mut w = 1;
        let mut h = 0;
        for line in self.text.split('\n') {
            w = w.max(line.width() as i32);
            h += 1;
        }
        if frame { (w + 4, h + 2) } else { (w + 2, h) }
    }
}

#[derive(Clone, Copy, Default)]
struct Segment {
    mask: u8,
    double: u8,
    heavy: u8,
}

impl Segment {
    fn new(mask: u8, stroke: Stroke) -> Self {
        Self {
            mask,
            double: if stroke == Stroke::Double { mask } else { 0 },
            heavy: if stroke == Stroke::Heavy { mask } else { 0 },
        }
    }
}

#[derive(Default)]
pub struct Grid {
    // Wide graphemes occupy one leading cell and one empty continuation cell.
    pub cells: BTreeMap<Point, (usize, Cow<'static, str>)>,
    frames: BTreeMap<usize, (Point, Point)>,
    pub ports: BTreeMap<usize, [Point; 4]>,
    pub endpoints: BTreeMap<usize, [Point; 2]>,
    paths: BTreeMap<usize, Vec<Point>>,
    // Text can mask a stroke, but not other text or an endpoint symbol.
    protected: BTreeSet<Point>,
    // Only actual strokes can be crossed, never box text or a line label.
    segments: BTreeMap<Point, Segment>,
    pub error: Option<&'static str>,
}

fn inside((x, y): Point) -> bool {
    (0..SIZE.0).contains(&x) && (0..SIZE.1).contains(&y)
}

fn step(p: Point, d: usize) -> Point {
    (p.0 + STEP[d].0, p.1 + STEP[d].1)
}

fn direction(a: Point, b: Point) -> usize {
    STEP.iter().position(|&s| s == (b.0 - a.0, b.1 - a.1)).unwrap()
}

fn turns(path: &[Point]) -> impl Iterator<Item = usize> + '_ {
    path.windows(3)
        .enumerate()
        .filter_map(|(n, w)| (w[0].0 != w[2].0 && w[0].1 != w[2].1).then_some(n + 1))
}

impl Grid {
    pub fn target(&self, p: Point) -> Option<(usize, Option<usize>)> {
        if let Some(&(i, _)) = self.cells.get(&p)
            && let Some(&((l, t), (r, b))) = self.frames.get(&i)
        {
            // A one-row box has no distinct top and bottom; use its outside handles.
            let side = [p.0 == r, t != b && p.1 == b, p.0 == l, t != b && p.1 == t]
                .iter()
                .position(|&on| on);
            return Some((i, side));
        }
        self.ports
            .iter()
            .find_map(|(&i, ports)| ports.iter().position(|&q| q == p).map(|d| (i, Some(d))))
    }

    pub(crate) fn pin(&self, items: &mut [Item]) {
        for (&i, points) in &self.endpoints {
            if let Shape::Connector(a, b, sides, _) = &mut items[i].shape {
                for (n, id) in [*a, *b].into_iter().enumerate() {
                    sides[n] = self.ports[&id].iter().position(|&p| p == points[n]);
                }
            }
        }
    }

    pub(crate) fn bends(&self, i: usize) -> Vec<Point> {
        let Some(path) = self.paths.get(&i) else { return Vec::new() };
        turns(path).map(|n| path[n]).collect()
    }

    // A straight or L-shaped connector has no inner segment. Leave a short
    // stub at each attached end so dragging can introduce a pair of turns.
    pub fn handles(&self, i: usize) -> Vec<(Point, usize, bool)> {
        let Some(path) = self.paths.get(&i) else { return Vec::new() };
        let last = path.len() - 1;
        let mut corners = vec![0];
        corners.extend(turns(path));
        corners.push(last);
        let mut handles = Vec::new();
        for (n, pair) in corners.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            if corners.len() >= 4 && (a == 0 || b == last) {
                continue;
            }
            let lo = a + usize::from(a == 0);
            let hi = b - usize::from(b == last);
            if lo >= hi && (a == 0 || b == last) {
                continue;
            }
            if let Some(k) = (lo..=hi)
                .filter(|&k| {
                    self.cells.get(&path[k]).is_some_and(|c| c.0 == i)
                        && self.mask(path[k]).count_ones() == 2
                })
                // Break midpoint ties in canvas order, independent of path direction.
                .min_by_key(|&k| ((2 * k).abs_diff(a + b), path[k]))
            {
                handles.push((path[k], n, path[a].1 == path[b].1));
            }
        }
        handles
    }

    pub(crate) fn overlaps_line(&self, i: usize, (l, t): Point, (r, b): Point) -> bool {
        self.paths.get(&i).is_some_and(|path| {
            path.iter().any(|&(x, y)| (l..=r).contains(&x) && (t..=b).contains(&y))
        })
    }

    pub fn resize_edges(&self, i: usize, (x, y): Point) -> Point {
        let Some(&((l, t), (r, b))) = self.frames.get(&i) else { return (0, 0) };
        // Text can fill the interior. Leave the top edge available for moving the box.
        if y == t && x != l && x != r {
            return (0, 0);
        }
        if t == b || l == r {
            return if (x, y) == (r, b) && (l, t) != (r, b) { (1, 1) } else { (0, 0) };
        }
        (i32::from(x == r) - i32::from(x == l), i32::from(y == b) - i32::from(y == t))
    }

    pub fn render(items: &[Item]) -> Self {
        Self::layout(items.iter())
    }

    pub(crate) fn layout<'a>(items: impl Iterator<Item = &'a Item> + Clone) -> Self {
        let mut grid = Self::default();
        for (i, item) in items.clone().enumerate() {
            if let Shape::Node { at: (x, y), frame, .. } = item.shape {
                let (_, (right, bottom)) = item.bounds().unwrap();
                if !inside((x, y)) || !inside((right, bottom)) {
                    grid.error = Some("Move the object inside the canvas or shorten its text.");
                    continue;
                }
                let within = |(a, b): Point| x < a && a < right && y < b && b < bottom;
                let group = frame
                    && items.clone().any(|other| match other.shape {
                        Shape::Node { at, .. } => within(at) && within(other.bounds().unwrap().1),
                        Shape::Line(a, b) => within(a) || within(b),
                        _ => false,
                    });
                grid.frames.insert(i, ((x, y), (right, bottom)));
                let mid = ((x + right) / 2, (y + bottom) / 2);
                grid.ports.insert(
                    i,
                    [(right + 1, mid.1), (mid.0, bottom + 1), (x - 1, mid.1), (mid.0, y - 1)],
                );
                if !frame {
                    continue;
                }
                for row in y..=bottom {
                    for col in x..=right {
                        let mask = match (col == x, col == right, row == y, row == bottom) {
                            (true, _, true, _) => 3,
                            (_, true, true, _) => 6,
                            (true, _, _, true) => 9,
                            (_, true, _, true) => 12,
                            (true, _, _, _) | (_, true, _, _) => 10,
                            (_, _, true, _) | (_, _, _, true) => 5,
                            _ if group => continue,
                            _ => 0,
                        };
                        if group && matches!(mask, 5 | 10) {
                            grid.segments.insert((col, row), Segment::new(mask, item.stroke));
                        }
                        let c = if mask == 0 { " " } else { item.stroke.glyph(mask) };
                        if grid.cells.insert((col, row), (i, c.into())).is_some() {
                            grid.error = Some("Objects overlap. Move them apart.");
                        }
                    }
                }
                if !item.text.is_empty() {
                    grid.write_text(i, (x + 1, y + 1), item);
                }
            }
        }
        for (i, item) in items.clone().enumerate() {
            let path = match item.shape {
                Shape::Node { .. } => continue,
                Shape::Connector(a, b, sides, ref bends) => {
                    let Some((a, b)) = grid.ports.get(&a).zip(grid.ports.get(&b)) else {
                        grid.error.get_or_insert("Missing connector endpoint.");
                        continue;
                    };
                    // Facing ports can share one cell between closely stacked boxes.
                    if item.text.is_empty()
                        && item.tips.contains(&0)
                        && let Some((d, &p)) = a.iter().enumerate().find(|&(d, &p)| {
                            sides[0].is_none_or(|s| s == d)
                                && sides[1].is_none_or(|s| s == (d + 2) % 4)
                                && p == b[(d + 2) % 4]
                                && inside(p)
                                && !grid.cells.contains_key(&p)
                        })
                    {
                        let mask = [5, 10][d % 2];
                        let c = match item.tips {
                            [0, 0] => {
                                grid.segments.insert(p, Segment::new(mask, item.stroke));
                                item.stroke.glyph(mask)
                            }
                            [0, end] => item.stroke.tip(end, d),
                            [start, _] => item.stroke.tip(start, (d + 2) % 4),
                        };
                        grid.cells.insert(p, (i, c.into()));
                        grid.endpoints.insert(i, [p, p]);
                        if item.tips != [0, 0] {
                            grid.protected.insert(p);
                        }
                        continue;
                    }
                    grid.manual_route(a, b, sides, bends).or_else(|| grid.route(a, b, item, sides))
                }
                Shape::Line(a, b) if a != b && inside(a) && inside(b) => {
                    grid.route(&[a], &[b], item, [None; 2])
                }
                _ => None,
            };
            if let Some(path) = path.filter(|p| p.len() >= 2) {
                grid.edge(i, item, &path);
                if !item.text.is_empty() {
                    grid.place_on_path(i, item, &path);
                }
                if matches!(item.shape, Shape::Connector(..)) {
                    grid.endpoints.insert(i, [path[0], *path.last().unwrap()]);
                }
                grid.paths.insert(i, path);
            } else {
                grid.error.get_or_insert("No route. Leave space around the endpoints.");
            }
        }
        // Borderless boxes mask strokes, regardless of creation order.
        for (i, item) in items.enumerate() {
            if let Shape::Node { at, frame: false, .. } = item.shape
                && let Some(&(_, (r, b))) = grid.frames.get(&i)
            {
                for y in at.1..=b {
                    for x in at.0..=r {
                        grid.cells.entry((x, y)).or_insert((i, " ".into()));
                    }
                }
                grid.write_text(i, at, item);
            }
        }
        grid
    }

    fn write_text(&mut self, id: usize, (x, y): Point, item: &Item) {
        for (j, line) in item.text.split('\n').enumerate() {
            let row = y + j as i32;
            let end = x + line.width() as i32 + 1;
            if !inside((x, row))
                || !inside((end, row))
                || (x..=end).any(|c| !self.protected.insert((c, row)))
            {
                self.error = Some("Leave more space for the text.");
                return;
            }
            self.write(id, (x, row), &format!(" {line} "));
        }
    }

    fn write(&mut self, id: usize, (mut x, y): Point, text: &str) {
        for g in text.graphemes(true) {
            let width = g.width() as i32;
            if width == 0 || g.chars().any(char::is_control) {
                self.error = Some("Remove control or standalone zero-width characters.");
                return;
            }
            let glyph = if g == " " { Cow::Borrowed(" ") } else { Cow::Owned(g.to_owned()) };
            self.cells.insert((x, y), (id, glyph));
            for n in 0..width {
                self.segments.remove(&(x + n, y));
            }
            for n in 1..width {
                self.cells.insert((x + n, y), (id, "".into()));
            }
            x += width;
        }
    }

    fn mask(&self, p: Point) -> u8 {
        self.segments.get(&p).map_or(0, |s| s.mask)
    }

    // Keep the inner segments in place while the first and last follow their ports.
    // If a box blocks this route, the automatic router can still find a detour.
    fn manual_route(
        &self,
        starts: &[Point; 4],
        ends: &[Point; 4],
        sides: [Option<usize>; 2],
        bends: &[Point],
    ) -> Option<Vec<Point>> {
        let [Some(from), Some(to)] = sides else { return None };
        if bends.len() < 2 || bends.len() > (SIZE.0 * SIZE.1) as usize {
            return None;
        }
        let start = *starts.get(from)?;
        let end = *ends.get(to)?;
        if !inside(start) || self.cells.contains_key(&start) || self.cells.contains_key(&end) {
            return None;
        }
        let mut path = vec![start];
        let mut seen = BTreeSet::from([start]);
        let mut p = start;
        for (n, mut q) in bends.iter().copied().chain([end]).enumerate() {
            if n == 0 {
                if from % 2 == 0 { q.1 = start.1 } else { q.0 = start.0 }
            } else if n + 1 == bends.len() {
                if to % 2 == 0 { q.1 = end.1 } else { q.0 = end.0 }
            }
            let horizontal = (from + n) % 2 == 0;
            let aligned = if horizontal { p.1 == q.1 } else { p.0 == q.0 };
            if !inside(q) || p == q || !aligned {
                return None;
            }
            let delta = ((q.0 - p.0).signum(), (q.1 - p.1).signum());
            if n == 0 && delta != STEP[from] || n == bends.len() && delta != STEP[(to + 2) % 4] {
                return None;
            }
            while p != q {
                p = (p.0 + delta.0, p.1 + delta.1);
                if !seen.insert(p)
                    || self.cells.contains_key(&p)
                        && (p == q || self.mask(p) != if horizontal { 10 } else { 5 })
                {
                    return None;
                }
                path.push(p);
            }
        }
        Some(path)
    }

    // A direction is part of the search state: a slightly longer approach can save a bend.
    fn route(
        &self,
        starts: &[Point],
        ends: &[Point],
        item: &Item,
        sides: [Option<usize>; 2],
    ) -> Option<Vec<Point>> {
        let available = |p: Point, tip: usize| {
            inside(p)
                && (!self.cells.contains_key(&p)
                    || (matches!(item.shape, Shape::Line(..))
                        && item.tips[tip] == 0
                        && self.segments.contains_key(&p)))
        };
        let ends = ends.iter().enumerate().filter(|&(d, _)| sides[1].is_none_or(|s| s == d));
        if !ends.clone().any(|(_, &p)| available(p, 1)) {
            return None;
        }
        let is_end = |q| ends.clone().any(|(_, &p)| p == q);
        let fixed = matches!(item.shape, Shape::Line(..));
        let mut queue = BinaryHeap::new();
        let mut visited = HashMap::<_, (i32, Option<(Point, usize)>)>::new();
        for (d, &p) in starts.iter().enumerate() {
            if sides[0].is_some_and(|s| s != d) || !available(p, 0) {
                continue;
            }
            let key = (p, if fixed { 4 } else { d });
            visited.insert(key, (0, None));
            queue.push(Reverse((0, 0, key)));
        }
        while let Some(Reverse((_, cost, key @ (p, prev)))) = queue.pop() {
            if visited[&key].0 != cost {
                continue;
            }
            if cost > 0 && ends.clone().any(|(d, &q)| p == q && (fixed || (d + 2) % 4 == prev)) {
                let mut path = vec![p];
                let mut at = key;
                while let Some(parent) = visited[&at].1 {
                    path.push(parent.0);
                    at = parent;
                }
                path.reverse();
                return Some(path);
            }
            for d in 0..4 {
                if prev != 4 && (cost == 0 && prev != d || (prev + 2) % 4 == d) {
                    continue;
                }
                let q = step(p, d);
                if !inside(q) {
                    continue;
                }
                let perpendicular = [10, 5][d % 2];
                let cross = if !self.cells.contains_key(&q) {
                    0
                } else if self.mask(q) == perpendicular && !is_end(q) {
                    12
                } else if is_end(q) && available(q, 1) && self.mask(q) & (1 << ((d + 2) % 4)) == 0 {
                    0
                } else {
                    continue;
                };
                if self
                    .segments
                    .get(&p)
                    .is_some_and(|s| if cost == 0 { s.mask & (1 << d) != 0 } else { d != prev })
                {
                    continue;
                }
                let next = cost + 1 + cross + if prev != 4 && d != prev { 6 } else { 0 };
                if visited.get(&(q, d)).is_some_and(|&(old, _)| old <= next) {
                    continue;
                }
                visited.insert((q, d), (next, Some(key)));
                let remaining =
                    ends.clone().map(|(_, e)| (e.0 - q.0).abs() + (e.1 - q.1).abs()).min()?;
                queue.push(Reverse((next + remaining, next, (q, d))));
            }
        }
        None
    }

    fn place_on_path(&mut self, id: usize, item: &Item, path: &[Point]) {
        let last = path.len() - 1;
        let (width, height) = item.natural_size(false);
        let label = (1..last)
            .filter(|&n| matches!(self.mask(path[n]), 5 | 10))
            .map(|n| (path[n].0 - width / 2, path[n].1, n))
            .filter(|&(x, y, n)| {
                let horizontal = path[n - 1].1 == y;
                x >= 0
                    && x + width <= SIZE.0
                    && y + height <= SIZE.1
                    && (y..y + height).all(|row| {
                        (x..x + width).all(|c| {
                            let p = (c, row);
                            let on_path = if horizontal { row == y } else { c == path[n].0 };
                            if on_path {
                                p != path[0]
                                    && p != path[last]
                                    && self.cells.get(&p).is_some_and(|v| v.0 == id)
                                    && self.mask(p) == if horizontal { 5 } else { 10 }
                            } else {
                                !self.cells.contains_key(&p)
                            }
                        })
                    })
            })
            .min_by_key(|&(_, _, n)| (2 * n).abs_diff(last));
        if let Some((x, y, _)) = label {
            self.write_text(id, (x, y), item);
        } else {
            self.error = Some("Leave more space for the text.");
        }
    }

    fn edge(&mut self, id: usize, item: &Item, path: &[Point]) {
        let last = path.len() - 1;
        for (n, &p) in path.iter().enumerate() {
            let old = self.segments.get(&p).copied().unwrap_or_default();
            let mut mask = 0;
            let mut c = if n == 0 || n == last {
                let d = direction(path[if n == 0 { 1 } else { last - 1 }], p);
                match item.tips[usize::from(n != 0)] {
                    0 => {
                        mask = if old.mask == 0 {
                            [5, 10][d % 2]
                        } else {
                            old.mask | (1 << ((d + 2) % 4))
                        };
                        item.stroke.glyph(mask)
                    }
                    t => item.stroke.tip(t, d),
                }
            } else {
                mask =
                    (1 << direction(p, path[n - 1])) | (1 << direction(p, path[n + 1])) | old.mask;
                item.stroke.glyph(mask)
            };
            let mut segment = Segment::new(mask, item.stroke);
            if old.mask == 0 && !matches!(mask, 5 | 10) {
                // A bend does not extend a straight stroke through a later junction.
                segment.double = 0;
                segment.heavy = 0;
            } else if old.mask != 0 {
                // Unicode supports single/double junctions, but not heavy/double ones.
                let double = old.double | (segment.double & !old.mask);
                let heavy = old.heavy | (segment.heavy & !old.mask);
                segment.double = double;
                // Only straight heavy strokes contribute weight to a later junction.
                segment.heavy = 0;
                c = if double != 0 {
                    match (mask, double & 5 != 0, double & 10 != 0) {
                        (15, true, false) => "╪",
                        (15, false, true) => "╫",
                        (7, true, false) => "╤",
                        (7, false, true) => "╥",
                        (13, true, false) => "╧",
                        (13, false, true) => "╨",
                        (11, true, false) => "╞",
                        (11, false, true) => "╟",
                        (14, true, false) => "╡",
                        (14, false, true) => "╢",
                        _ => Stroke::Double.glyph(mask),
                    }
                } else {
                    match (mask, heavy) {
                        (15, 5) => "┿",
                        (15, 10) => "╂",
                        (7, 5) => "┯",
                        (7, 2) => "┰",
                        (13, 5) => "┷",
                        (13, 8) => "┸",
                        (11, 10) => "┠",
                        (11, 1) => "┝",
                        (14, 10) => "┨",
                        (14, 4) => "┥",
                        _ => c,
                    }
                };
            }
            if mask != 0 {
                self.segments.insert(p, segment);
            } else {
                self.protected.insert(p);
            }
            self.cells.insert(p, (id, c.into()));
        }
    }

    pub fn source(&self) -> String {
        let Some(&(left, _)) = self.cells.keys().next() else {
            return String::new();
        };
        let &(right, _) = self.cells.keys().next_back().unwrap();
        let top = self.cells.keys().map(|p| p.1).min().unwrap();
        let bottom = self.cells.keys().map(|p| p.1).max().unwrap();
        let mut result = String::new();
        for y in top..=bottom {
            for x in left..=right {
                result.push_str(self.cells.get(&(x, y)).map_or(" ", |(_, s)| s.as_ref()));
            }
            result.truncate(result.trim_end_matches(' ').len());
            result.push('\n');
        }
        result
    }
}

#[test]
fn crossings_and_branches_preserve_the_existing_stroke() {
    use Stroke::{Double, Heavy, Solid};
    let line =
        |a, b, stroke| Item { shape: Shape::Line(a, b), stroke, text: String::new(), tips: [0, 0] };
    for (first, second, branch, cross) in [
        (Solid, Heavy, "┰", "╂"),
        (Heavy, Solid, "┯", "┿"),
        (Solid, Double, "╥", "╫"),
        (Double, Solid, "╤", "╪"),
        (Double, Double, "╦", "╬"),
    ] {
        for (start, expected) in [(8, branch), (0, cross)] {
            let grid =
                Grid::render(&[line((0, 8), (16, 8), first), line((8, start), (8, 16), second)]);
            assert_eq!(grid.error, None);
            assert_eq!(grid.cells[&(8, 8)].1, expected);
        }
    }
}

#[test]
fn source_preserves_wide_labels_blank_rows_and_relative_indentation() {
    let label = |at, text: &str| Item {
        shape: Shape::Node { at, frame: false, min: (0, 0) },
        stroke: Stroke::Solid,
        text: text.into(),
        tips: [0; 2],
    };
    let grid = Grid::render(&[label((8, 2), "猫a"), label((5, 4), "e\u{301}")]);
    assert_eq!(grid.error, None);
    assert_eq!(grid.source(), "    猫a\n\n e\u{301}\n");
}

#[test]
fn group_allows_a_branch_through_its_border_without_covering_the_title() {
    let mut items = [
        Item {
            shape: Shape::Node { at: (0, 0), frame: true, min: (11, 6) },
            stroke: Stroke::Heavy,
            text: String::new(),
            tips: [0; 2],
        },
        Item {
            shape: Shape::Node { at: (3, 0), frame: false, min: (0, 0) },
            stroke: Stroke::Solid,
            text: "Ask".into(),
            tips: [0; 2],
        },
        Item {
            shape: Shape::Node { at: (1, 2), frame: false, min: (0, 0) },
            stroke: Stroke::Solid,
            text: "DB".into(),
            tips: [0; 2],
        },
        Item {
            shape: Shape::Line((5, 2), (13, 2)),
            stroke: Stroke::Solid,
            text: String::new(),
            tips: [0; 2],
        },
        Item {
            shape: Shape::Line((7, 4), (7, 2)),
            stroke: Stroke::Dashed,
            text: String::new(),
            tips: [0; 2],
        },
    ];
    let grid = Grid::render(&items);
    assert_eq!(grid.error, None);
    assert_eq!(
        grid.source(),
        "┏━━ Ask ━━┓\n┃         ┃\n┃ DB ──┬──╂───\n┃      ╎  ┃\n┃      ╎  ┃\n┗━━━━━━━━━┛\n"
    );
    items[0].stroke = Stroke::Double;
    items[4].stroke = Stroke::Double;
    assert_eq!(
        Grid::render(&items).source(),
        "╔══ Ask ══╗\n║         ║\n║ DB ──╥──╫───\n║      ║  ║\n║      ║  ║\n╚═════════╝\n"
    );
    items[3].stroke = Stroke::Double;
    assert!(Grid::render(&items).source().contains("║ DB ══╦══╬═══"));
}
