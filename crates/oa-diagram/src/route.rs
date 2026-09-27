//! Orthogonal edge routing and label placement for `graph` diagrams.
//!
//! Each edge is routed by A* over a sparse grid made of the obstacles' outlines, the port stubs
//! and the midlines between them. Obstacles are the other nodes (with clearance), the frames of
//! groups neither endpoint belongs to, and every group's title. The cost is length plus a
//! penalty per bend, per crossing and for running along an edge already routed, so parallel
//! edges take separate lines. Labels are then placed at the candidate spot along their edge
//! that collides least with nodes, group titles, other labels and other edges.

use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
};

pub(crate) type Pt = (f64, f64);

const EPS: f64 = 1e-6;
/// Cost of one change of direction, in pixels of length.
const BEND: f64 = 28.0;
/// Per pixel run on (or within `NEAR` of) a line another edge already uses, plus a flat charge.
const OVERLAP: f64 = 4.0;
const OVERLAP_FLAT: f64 = 40.0;
const NEAR: f64 = 5.0;
const CROSS: f64 = 14.0;
/// Room left around the drawing for edges that go round the outside.
const OUTER: f64 = 26.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rect {
    pub(crate) x0: f64,
    pub(crate) y0: f64,
    pub(crate) x1: f64,
    pub(crate) y1: f64,
}

impl Rect {
    pub(crate) fn centred((cx, cy): Pt, w: f64, h: f64) -> Self {
        Self {
            x0: cx - w / 2.0,
            y0: cy - h / 2.0,
            x1: cx + w / 2.0,
            y1: cy + h / 2.0,
        }
    }

    pub(crate) fn inflate(self, d: f64) -> Self {
        Self {
            x0: self.x0 - d,
            y0: self.y0 - d,
            x1: self.x1 + d,
            y1: self.y1 + d,
        }
    }

    /// The open interiors intersect.
    pub(crate) fn overlaps(&self, o: &Rect) -> bool {
        self.x0 < o.x1 - EPS && o.x0 < self.x1 - EPS && self.y0 < o.y1 - EPS && o.y0 < self.y1 - EPS
    }

    fn contains(&self, (x, y): Pt) -> bool {
        x > self.x0 + EPS && x < self.x1 - EPS && y > self.y0 + EPS && y < self.y1 - EPS
    }

    /// An axis-parallel segment passes through the open interior.
    pub(crate) fn cuts(&self, a: Pt, b: Pt) -> bool {
        if (a.1 - b.1).abs() < EPS {
            a.1 > self.y0 + EPS
                && a.1 < self.y1 - EPS
                && a.0.min(b.0) < self.x1 - EPS
                && a.0.max(b.0) > self.x0 + EPS
        } else if (a.0 - b.0).abs() < EPS {
            a.0 > self.x0 + EPS
                && a.0 < self.x1 - EPS
                && a.1.min(b.1) < self.y1 - EPS
                && a.1.max(b.1) > self.y0 + EPS
        } else {
            // Not produced by the router; judged by the bounding box.
            let bb = Rect {
                x0: a.0.min(b.0),
                y0: a.1.min(b.1),
                x1: a.0.max(b.0),
                y1: a.1.max(b.1),
            };
            self.overlaps(&bb)
        }
    }
}

/// A side of a node box.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

impl Side {
    /// Grid direction pointing away from the node.
    fn outward(self) -> Dir {
        match self {
            Side::Top => Dir::Up,
            Side::Bottom => Dir::Down,
            Side::Left => Dir::West,
            Side::Right => Dir::East,
        }
    }

    pub(crate) fn normal(self) -> Pt {
        self.outward().delta()
    }

    /// Ports on this side are spread along x.
    pub(crate) fn horizontal(self) -> bool {
        matches!(self, Side::Top | Side::Bottom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dir {
    East,
    West,
    Down,
    Up,
}

const DIRS: [Dir; 4] = [Dir::East, Dir::West, Dir::Down, Dir::Up];

impl Dir {
    fn delta(self) -> Pt {
        match self {
            Dir::East => (1.0, 0.0),
            Dir::West => (-1.0, 0.0),
            Dir::Down => (0.0, 1.0),
            Dir::Up => (0.0, -1.0),
        }
    }

    fn index(self) -> usize {
        self as usize
    }

    fn opposite(self) -> Dir {
        match self {
            Dir::East => Dir::West,
            Dir::West => Dir::East,
            Dir::Down => Dir::Up,
            Dir::Up => Dir::Down,
        }
    }
}

/// What an obstacle belongs to, so a route may pass the ones of its own endpoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    Node(usize),
    Group(usize),
    Title,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Obstacle {
    pub(crate) rect: Rect,
    pub(crate) owner: Owner,
}

/// One end of a route: the stub point just outside the node, the side it leaves by and a
/// preference cost.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Terminal {
    pub(crate) stub: Pt,
    pub(crate) side: Side,
    pub(crate) cost: f64,
}

/// A route between stubs, and which start / goal terminal it used.
pub(crate) struct Found {
    pub(crate) points: Vec<Pt>,
    pub(crate) start: usize,
    pub(crate) goal: usize,
}

#[derive(Default)]
pub(crate) struct Router {
    pub(crate) obstacles: Vec<Obstacle>,
    /// Lines to keep off permanently (group outlines) and those of routes already committed.
    base: Vec<(Pt, Pt)>,
    used: Vec<(Pt, Pt)>,
}

fn axis_values(values: impl Iterator<Item = f64>) -> Vec<f64> {
    let mut v: Vec<f64> = values.collect();
    v.sort_by(f64::total_cmp);
    v.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    let mids: Vec<f64> = v.windows(2).map(|w| (w[0] + w[1]) / 2.0).collect();
    v.extend(mids);
    v.sort_by(f64::total_cmp);
    v.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    v
}

impl Router {
    pub(crate) fn new(obstacles: Vec<Obstacle>) -> Self {
        Self {
            obstacles,
            base: Vec::new(),
            used: Vec::new(),
        }
    }

    /// Routes should not run along `r`'s outline (a group frame); crossing it is cheap.
    pub(crate) fn avoid_outline(&mut self, r: &Rect) {
        let (a, b, c, d) = ((r.x0, r.y0), (r.x1, r.y0), (r.x1, r.y1), (r.x0, r.y1));
        self.base.extend([(a, b), (b, c), (c, d), (d, a)]);
    }

    pub(crate) fn clear_used(&mut self) {
        self.used.clear();
    }

    /// Remembers a finished route so later ones keep off its lines.
    pub(crate) fn commit(&mut self, points: &[Pt]) {
        self.used.extend(points.windows(2).map(|w| (w[0], w[1])));
    }

    fn penalty(&self, a: Pt, b: Pt) -> f64 {
        let horizontal = (a.1 - b.1).abs() < EPS;
        let mut p = 0.0;
        for &(u, v) in self.base.iter().chain(&self.used) {
            let u_horizontal = (u.1 - v.1).abs() < EPS;
            if horizontal == u_horizontal {
                let (off, lo, hi, ulo, uhi) = if horizontal {
                    (
                        (a.1 - u.1).abs(),
                        a.0.min(b.0),
                        a.0.max(b.0),
                        u.0.min(v.0),
                        u.0.max(v.0),
                    )
                } else {
                    (
                        (a.0 - u.0).abs(),
                        a.1.min(b.1),
                        a.1.max(b.1),
                        u.1.min(v.1),
                        u.1.max(v.1),
                    )
                };
                let shared = hi.min(uhi) - lo.max(ulo);
                if off < NEAR && shared > EPS {
                    p += shared * OVERLAP + OVERLAP_FLAT;
                }
            } else {
                let (h0, h1, v0, v1) = if horizontal { (a, b, u, v) } else { (u, v, a, b) };
                let (x, y) = (v0.0, h0.1);
                if x > h0.0.min(h1.0) + EPS
                    && x < h0.0.max(h1.0) - EPS
                    && y > v0.1.min(v1.1) + EPS
                    && y < v0.1.max(v1.1) - EPS
                {
                    p += CROSS;
                }
            }
        }
        p
    }

    /// Cheapest orthogonal path from one of `starts` to one of `goals`, avoiding every
    /// obstacle whose owner `passable` rejects.
    pub(crate) fn route(
        &self,
        starts: &[Terminal],
        goals: &[Terminal],
        passable: &dyn Fn(Owner) -> bool,
    ) -> Option<Found> {
        let blocking: Vec<Rect> = self
            .obstacles
            .iter()
            .filter(|o| !passable(o.owner))
            .map(|o| o.rect)
            .collect();
        let all = self.obstacles.iter().map(|o| o.rect);
        let (lo_x, lo_y, hi_x, hi_y) = all
            .clone()
            .chain(
                starts
                    .iter()
                    .chain(goals)
                    .map(|t| Rect::centred(t.stub, 0.0, 0.0)),
            )
            .fold(
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY),
                |(a, b, c, d), r| (a.min(r.x0), b.min(r.y0), c.max(r.x1), d.max(r.y1)),
            );
        let terminals = starts.iter().chain(goals).map(|t| t.stub);
        let xs = axis_values(
            all.clone()
                .flat_map(|r| [r.x0, r.x1])
                .chain(terminals.clone().map(|p| p.0))
                .chain([lo_x - OUTER, hi_x + OUTER]),
        );
        let ys = axis_values(
            all.flat_map(|r| [r.y0, r.y1])
                .chain(terminals.map(|p| p.1))
                .chain([lo_y - OUTER, hi_y + OUTER]),
        );
        let (nx, ny) = (xs.len(), ys.len());
        let find = |axis: &[f64], v: f64| axis.iter().position(|a| (a - v).abs() < 0.5);
        let cell = |p: Pt| Some(find(&ys, p.1)? * nx + find(&xs, p.0)?);
        let point = |c: usize| (xs[c % nx], ys[c / nx]);
        let free: Vec<bool> = (0..nx * ny)
            .map(|c| !blocking.iter().any(|r| r.contains(point(c))))
            .collect();

        let mut goal_at: HashMap<usize, Vec<usize>> = HashMap::new();
        for (g, t) in goals.iter().enumerate() {
            goal_at.entry(cell(t.stub)?).or_default().push(g);
        }
        let heuristic = |c: usize| {
            let (x, y) = point(c);
            goals
                .iter()
                .map(|t| (t.stub.0 - x).abs() + (t.stub.1 - y).abs())
                .fold(f64::INFINITY, f64::min)
        };
        let key = |f: f64| (f * 64.0).round() as i64;
        let states = nx * ny * 4;
        let mut best = vec![f64::INFINITY; states];
        let mut from: Vec<Option<usize>> = vec![None; states];
        let mut origin = vec![0usize; states];
        let mut heap = BinaryHeap::new();
        for (s, t) in starts.iter().enumerate() {
            let c = cell(t.stub)?;
            let state = c * 4 + t.side.outward().index();
            if t.cost < best[state] {
                best[state] = t.cost;
                origin[state] = s;
                heap.push(Reverse((key(t.cost + heuristic(c)), state)));
            }
        }
        let mut done: Option<(f64, usize, usize)> = None;
        while let Some(Reverse((f, state))) = heap.pop() {
            if let Some((cost, _, _)) = done
                && (f as f64) / 64.0 >= cost - EPS
            {
                break;
            }
            let (c, dir) = (state / 4, DIRS[state % 4]);
            let g = best[state];
            if key(g + heuristic(c)) < f {
                continue;
            }
            if let Some(ids) = goal_at.get(&c) {
                for &gi in ids {
                    let entry = goals[gi].side.outward().opposite();
                    if dir == goals[gi].side.outward() {
                        continue;
                    }
                    let total = g + goals[gi].cost + if dir == entry { 0.0 } else { BEND };
                    if done.is_none_or(|(d, _, _)| total < d) {
                        done = Some((total, state, gi));
                    }
                }
            }
            for next in DIRS {
                if next == dir.opposite() {
                    continue;
                }
                let (ix, iy) = ((c % nx) as isize, (c / nx) as isize);
                let (dx, dy) = next.delta();
                let (jx, jy) = (ix + dx as isize, iy + dy as isize);
                if jx < 0 || jy < 0 || jx >= nx as isize || jy >= ny as isize {
                    continue;
                }
                let n = jy as usize * nx + jx as usize;
                if !free[n] {
                    continue;
                }
                let (a, b) = (point(c), point(n));
                if blocking.iter().any(|r| r.cuts(a, b)) {
                    continue;
                }
                let step = (b.0 - a.0).abs() + (b.1 - a.1).abs();
                let cost = g + step + if next == dir { 0.0 } else { BEND } + self.penalty(a, b);
                let ns = n * 4 + next.index();
                if cost < best[ns] - EPS {
                    best[ns] = cost;
                    from[ns] = Some(state);
                    origin[ns] = origin[state];
                    heap.push(Reverse((key(cost + heuristic(n)), ns)));
                }
            }
        }
        let (_, last, goal) = done?;
        let mut cells = vec![last / 4];
        let mut s = last;
        while let Some(prev) = from[s] {
            cells.push(prev / 4);
            s = prev;
        }
        cells.reverse();
        Some(Found {
            points: simplify(cells.into_iter().map(point).collect()),
            start: origin[last],
            goal,
        })
    }
}

/// Drops repeated and collinear interior points.
pub(crate) fn simplify(points: Vec<Pt>) -> Vec<Pt> {
    let mut out: Vec<Pt> = Vec::with_capacity(points.len());
    for p in points {
        if out
            .last()
            .is_some_and(|q| (q.0 - p.0).abs() < EPS && (q.1 - p.1).abs() < EPS)
        {
            continue;
        }
        if out.len() >= 2 {
            let (a, b) = (out[out.len() - 2], out[out.len() - 1]);
            let collinear = ((a.0 - b.0).abs() < EPS && (b.0 - p.0).abs() < EPS)
                || ((a.1 - b.1).abs() < EPS && (b.1 - p.1).abs() < EPS);
            if collinear {
                out.pop();
            }
        }
        out.push(p);
    }
    out
}

/// Chooses a spot for each label: `(route of its edge, width, height)` in edge order. Returns
/// the label rectangles.
pub(crate) fn place_labels(
    labels: &[(usize, f64, f64)],
    routes: &[Vec<Pt>],
    hard: &[Rect],
    frames: &[Rect],
) -> Vec<Rect> {
    let mut placed: Vec<Rect> = Vec::new();
    for &(edge, w, h) in labels {
        let route = &routes[edge];
        let total: f64 = route
            .windows(2)
            .map(|s| (s[1].0 - s[0].0).abs() + (s[1].1 - s[0].1).abs())
            .sum();
        let mut best: Option<(f64, Rect)> = None;
        let mut walked = 0.0;
        let last = route.len().saturating_sub(2);
        for (k, s) in route.windows(2).enumerate() {
            let (a, b) = (s[0], s[1]);
            let len = (b.0 - a.0).abs() + (b.1 - a.1).abs();
            let vertical = (a.0 - b.0).abs() < EPS;
            for t in [0.5, 0.35, 0.65, 0.2, 0.8] {
                let p = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                let along = walked + len * t;
                let mut spots = vec![(p, 0.0)];
                if vertical {
                    spots.push(((p.0 + w / 2.0 + 4.0, p.1), 6.0));
                    spots.push(((p.0 - w / 2.0 - 4.0, p.1), 8.0));
                } else {
                    spots.push(((p.0, p.1 - h / 2.0 - 3.0), 6.0));
                    spots.push(((p.0, p.1 + h / 2.0 + 3.0), 8.0));
                }
                for (c, extra) in spots {
                    let r = Rect::centred(c, w, h);
                    let mut score = extra + (along - total / 2.0).abs() * 0.15;
                    // Centred on its own line the plate must fit inside the segment.
                    if extra == 0.0 && len < if vertical { h } else { w } + 8.0 {
                        score += 400.0;
                    }
                    if k == 0 || k == last {
                        score += 30.0;
                    }
                    let hits = hard.iter().chain(&placed).filter(|o| o.overlaps(&r)).count();
                    score += 10_000.0 * hits as f64;
                    for (e, other) in routes.iter().enumerate() {
                        if e != edge {
                            score += 300.0 * other.windows(2).filter(|s| r.cuts(s[0], s[1])).count() as f64;
                        }
                    }
                    score += 60.0 * frames.iter().filter(|f| crosses_border(f, &r)).count() as f64;
                    if best.is_none_or(|(s, _)| score < s) {
                        best = Some((score, r));
                    }
                }
            }
            walked += len;
        }
        let rect = best.map_or_else(
            || Rect::centred(route.first().copied().unwrap_or_default(), w, h),
            |(_, r)| r,
        );
        placed.push(rect);
    }
    placed
}

/// `r` straddles the outline of `frame`.
fn crosses_border(frame: &Rect, r: &Rect) -> bool {
    let inside = r.x0 >= frame.x0 && r.x1 <= frame.x1 && r.y0 >= frame.y0 && r.y1 <= frame.y1;
    frame.overlaps(r) && !inside
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(stub: Pt, side: Side) -> Terminal {
        Terminal {
            stub,
            side,
            cost: 0.0,
        }
    }

    #[test]
    fn routes_go_round_obstacles_orthogonally() {
        let block = Obstacle {
            rect: Rect {
                x0: 40.0,
                y0: -20.0,
                x1: 60.0,
                y1: 20.0,
            },
            owner: Owner::Node(9),
        };
        let router = Router::new(vec![block]);
        let found = router
            .route(
                &[term((0.0, 0.0), Side::Right)],
                &[term((100.0, 0.0), Side::Left)],
                &|_| false,
            )
            .unwrap();
        let p = &found.points;
        assert!(
            p.windows(2)
                .all(|s| (s[0].0 - s[1].0).abs() < EPS || (s[0].1 - s[1].1).abs() < EPS)
        );
        assert!(p.windows(2).all(|s| !block.rect.cuts(s[0], s[1])), "{p:?}");
        let through = router
            .route(
                &[term((0.0, 0.0), Side::Right)],
                &[term((100.0, 0.0), Side::Left)],
                &|_| true,
            )
            .unwrap();
        assert_eq!(through.points, [(0.0, 0.0), (100.0, 0.0)]);
    }

    #[test]
    fn a_second_route_keeps_off_the_first() {
        let mut router = Router::new(Vec::new());
        let first = router
            .route(
                &[term((0.0, 0.0), Side::Bottom)],
                &[term((0.0, 100.0), Side::Top)],
                &|_| false,
            )
            .unwrap();
        router.commit(&first.points);
        let obstacles = vec![
            Obstacle {
                rect: Rect {
                    x0: -30.0,
                    y0: -20.0,
                    x1: 30.0,
                    y1: -5.0,
                },
                owner: Owner::Title,
            };
            1
        ];
        router.obstacles = obstacles;
        let second = router
            .route(
                &[term((10.0, 0.0), Side::Bottom)],
                &[term((10.0, 100.0), Side::Top)],
                &|_| false,
            )
            .unwrap();
        assert_eq!(second.points, [(10.0, 0.0), (10.0, 100.0)]);
        assert!(router.penalty((0.0, 10.0), (0.0, 90.0)) > 0.0);
        assert!(router.penalty((10.0, 10.0), (10.0, 90.0)) == 0.0);
    }

    #[test]
    fn labels_avoid_each_other() {
        let routes = vec![vec![(0.0, 0.0), (0.0, 200.0)], vec![(4.0, 0.0), (4.0, 200.0)]];
        let placed = place_labels(&[(0, 40.0, 16.0), (1, 40.0, 16.0)], &routes, &[], &[]);
        assert!(!placed[0].overlaps(&placed[1]), "{placed:?}");
    }
}
