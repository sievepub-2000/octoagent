//! Layered layout for box-and-arrow diagrams (a compact Sugiyama variant): break cycles, assign
//! layers by longest path, route long edges through virtual points, order each layer by
//! barycentre keeping groups together, then place nodes as close to their neighbours as the
//! minimum spacing allows (isotonic regression). Edges are then routed orthogonally around
//! nodes and foreign groups (see `route`), and labels placed where they collide least.

use std::collections::HashMap;

use crate::{
    route::{Obstacle, Owner, Pt, Rect, Router, Side, Terminal, place_labels, simplify},
    spec::{Direction, GraphSpec, LineStyle, Shape},
    svg::{
        Anchor, Font, GROUP_PAINT, INK, LINE, MARGIN, MUTED, NODE_FILL, NODE_PAINT, NODE_STROKE, SMALL_SIZE,
        Svg, TEXT_SIZE, block_height, block_width, num, text_width, title, wrap,
    },
};

const TEXT_MAX: f64 = 150.0;
const PAD_X: f64 = 14.0;
const PAD_Y: f64 = 9.0;
const LAYER_GAP: f64 = 80.0;
const NODE_GAP: f64 = 36.0;
const VIRTUAL_GAP: f64 = 14.0;
const GROUP_PAD: f64 = 14.0;
const GROUP_LABEL: f64 = 22.0;
/// Lane between a group's title and its members, so edges entering from above pass the title.
const TITLE_GAP: f64 = 10.0;
const SWEEPS: usize = 6;
/// Clearance kept between a route and a node it passes.
const CLEAR: f64 = 10.0;
/// Straight run of an edge out of / into a node; longer than `CLEAR` and than an arrowhead.
const STUB: f64 = 14.0;
const FRAME_CLEAR: f64 = 4.0;
/// Spacing of the ports sharing one side of a node.
const PORT_GAP: f64 = 18.0;

/// Sides an end may use, each with a preference cost.
type SideChoices = Vec<(Side, f64)>;
/// Ends on one side of a node: (where the other end is, edge, is the `from` end).
type SideUsers = Vec<(f64, usize, bool)>;

/// A real node or a virtual point on a long edge.
struct Item {
    node: Option<usize>,
    group: Option<usize>,
    layer: usize,
    /// Extent along the layer axis / across it.
    main: f64,
    cross: f64,
    /// Centre coordinates in layout space.
    at_main: f64,
    at_cross: f64,
}

pub(crate) struct NodeBox {
    lines: Vec<String>,
    w: f64,
    h: f64,
}

fn node_box(label: &str, shape: Shape) -> NodeBox {
    let lines = wrap(label, TEXT_SIZE, TEXT_MAX);
    let (tw, th) = (
        block_width(&lines, TEXT_SIZE) + 2.0 * PAD_X,
        block_height(lines.len(), TEXT_SIZE) + 2.0 * PAD_Y,
    );
    let (w, h) = match shape {
        Shape::Box | Shape::Round => (tw, th),
        Shape::Diamond => (tw * 1.5, th * 1.5),
        Shape::Ellipse => (tw * 1.25, th * 1.3),
        Shape::Cylinder => (tw, th + 14.0),
    };
    NodeBox {
        lines,
        w: w.max(84.0),
        h: h.max(40.0),
    }
}

/// Marks the edges that close a cycle (found by DFS in input order); they are laid out reversed.
fn back_edges(n: usize, edges: &[(usize, usize)]) -> Vec<bool> {
    fn visit(u: usize, out: &[Vec<(usize, usize)>], state: &mut [u8], back: &mut [bool]) {
        state[u] = 1;
        for &(e, v) in &out[u] {
            match state[v] {
                0 => visit(v, out, state, back),
                1 => back[e] = true,
                _ => {}
            }
        }
        state[u] = 2;
    }
    let mut out = vec![Vec::new(); n];
    for (e, &(a, b)) in edges.iter().enumerate() {
        out[a].push((e, b));
    }
    let (mut state, mut back) = (vec![0u8; n], vec![false; edges.len()]);
    for u in 0..n {
        if state[u] == 0 {
            visit(u, &out, &mut state, &mut back);
        }
    }
    back
}

/// Longest-path layering of a DAG.
fn layering(n: usize, dag: &[(usize, usize)]) -> Vec<usize> {
    let mut layer = vec![0usize; n];
    for _ in 0..=n {
        let mut changed = false;
        for &(a, b) in dag {
            if layer[b] < layer[a] + 1 {
                layer[b] = layer[a] + 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    layer
}

/// Least-squares placement of `desired` centres keeping order and `gaps[i]` (distance between
/// centres i-1 and i): pool-adjacent-violators on the gap-shifted targets.
fn place(desired: &[f64], gaps: &[f64]) -> Vec<f64> {
    let mut offset = Vec::with_capacity(desired.len());
    let mut acc = 0.0;
    for (i, _) in desired.iter().enumerate() {
        acc += if i == 0 { 0.0 } else { gaps[i] };
        offset.push(acc);
    }
    // Blocks of (sum, count) over y_i = x_i - offset_i, which must be non-decreasing.
    let mut blocks: Vec<(f64, usize)> = Vec::new();
    for (d, o) in desired.iter().zip(&offset) {
        blocks.push((d - o, 1));
        while blocks.len() > 1 {
            let (s2, c2) = blocks[blocks.len() - 1];
            let (s1, c1) = blocks[blocks.len() - 2];
            if s1 / c1 as f64 <= s2 / c2 as f64 {
                break;
            }
            blocks.pop();
            if let Some(last) = blocks.last_mut() {
                *last = (s1 + s2, c1 + c2);
            }
        }
    }
    let mut out = Vec::with_capacity(desired.len());
    for (sum, count) in blocks {
        out.extend(std::iter::repeat_n(sum / count as f64, count));
    }
    out.iter().zip(&offset).map(|(y, o)| y + o).collect()
}

struct Layout {
    items: Vec<Item>,
    /// Item chain per spec edge, from the edge's `from` to its `to`.
    chains: Vec<Vec<usize>>,
    order: Vec<Vec<usize>>,
    /// Cross-axis segment of each item (see `assign_segments`).
    segments: Vec<usize>,
    segment_count: usize,
}

fn build(g: &GraphSpec, boxes: &[NodeBox]) -> Layout {
    let index: HashMap<&str, usize> = g
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let groups: HashMap<&str, usize> = g
        .groups
        .iter()
        .enumerate()
        .map(|(i, x)| (x.id.as_str(), i))
        .collect();
    let edges: Vec<(usize, usize)> = g
        .edges
        .iter()
        .filter_map(|e| Some((*index.get(e.from.as_str())?, *index.get(e.to.as_str())?)))
        .collect();
    let back = back_edges(g.nodes.len(), &edges);
    let dag: Vec<(usize, usize)> = edges
        .iter()
        .zip(&back)
        .map(|(&(a, b), &r)| if r { (b, a) } else { (a, b) })
        .collect();
    let layer = layering(g.nodes.len(), &dag);
    let right = g.direction == Direction::Right;

    let mut items: Vec<Item> = g
        .nodes
        .iter()
        .zip(boxes)
        .enumerate()
        .map(|(i, (n, b))| Item {
            node: Some(i),
            group: n.group.as_deref().and_then(|x| groups.get(x).copied()),
            layer: layer[i],
            main: if right { b.w } else { b.h },
            cross: if right { b.h } else { b.w },
            at_main: 0.0,
            at_cross: 0.0,
        })
        .collect();
    let mut chains = Vec::with_capacity(dag.len());
    for (&(a, b), &reversed) in dag.iter().zip(&back) {
        let mut chain = vec![a];
        let group = if items[a].group == items[b].group {
            items[a].group
        } else {
            None
        };
        for l in layer[a] + 1..layer[b] {
            items.push(Item {
                node: None,
                group,
                layer: l,
                main: 0.0,
                cross: 0.0,
                at_main: 0.0,
                at_cross: 0.0,
            });
            chain.push(items.len() - 1);
        }
        chain.push(b);
        if reversed {
            chain.reverse();
        }
        chains.push(chain);
    }
    let depth = layer.iter().max().map_or(1, |m| m + 1);
    let mut order: Vec<Vec<usize>> = vec![Vec::new(); depth];
    for (i, item) in items.iter().enumerate() {
        order[item.layer].push(i);
    }
    for layer in &mut order {
        layer.sort_by_key(|&i| (items[i].group.unwrap_or(usize::MAX), i));
    }
    let segments = vec![0; items.len()];
    Layout {
        items,
        chains,
        order,
        segments,
        segment_count: 1,
    }
}

/// Neighbours of each item in the layer above (`up`) and below.
fn neighbours(layout: &Layout) -> (Vec<Vec<usize>>, Vec<Vec<usize>>) {
    let n = layout.items.len();
    let (mut up, mut down) = (vec![Vec::new(); n], vec![Vec::new(); n]);
    for chain in &layout.chains {
        for pair in chain.windows(2) {
            let (a, b) = if layout.items[pair[0]].layer < layout.items[pair[1]].layer {
                (pair[0], pair[1])
            } else {
                (pair[1], pair[0])
            };
            down[a].push(b);
            up[b].push(a);
        }
    }
    (up, down)
}

fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, count) = values.fold((0.0, 0usize), |(s, c), v| (s + v, c + 1));
    (count > 0).then(|| sum / count as f64)
}

/// Barycentre ordering; members of a group stay adjacent within a layer.
fn order_layers(layout: &mut Layout, up: &[Vec<usize>], down: &[Vec<usize>]) {
    let mut pos = vec![0.0; layout.items.len()];
    let refresh = |order: &[Vec<usize>], pos: &mut Vec<f64>| {
        for layer in order {
            for (p, &i) in layer.iter().enumerate() {
                pos[i] = p as f64;
            }
        }
    };
    refresh(&layout.order, &mut pos);
    let depth = layout.order.len();
    for sweep in 0..SWEEPS {
        let (layers, adj): (Vec<usize>, &[Vec<usize>]) = if sweep % 2 == 0 {
            ((1..depth).collect(), up)
        } else {
            ((0..depth.saturating_sub(1)).rev().collect(), down)
        };
        for l in layers {
            let bary: HashMap<usize, f64> = layout.order[l]
                .iter()
                .map(|&i| (i, mean(adj[i].iter().map(|&j| pos[j])).unwrap_or(pos[i])))
                .collect();
            let block = |i: usize| match layout.items[i].group {
                Some(g) => mean(
                    layout.order[l]
                        .iter()
                        .filter(|&&j| layout.items[j].group == Some(g))
                        .map(|j| bary[j]),
                )
                .unwrap_or(bary[&i]),
                None => bary[&i],
            };
            let mut keyed: Vec<(f64, usize, f64, usize)> = layout.order[l]
                .iter()
                .map(|&i| (block(i), layout.items[i].group.unwrap_or(usize::MAX), bary[&i], i))
                .collect();
            keyed.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then(a.1.cmp(&b.1))
                    .then(a.2.total_cmp(&b.2))
                    .then(a.3.cmp(&b.3))
            });
            layout.order[l] = keyed.into_iter().map(|k| k.3).collect();
            refresh(&layout.order, &mut pos);
        }
    }
}

fn gap(a: &Item, b: &Item) -> f64 {
    let base = if a.node.is_none() || b.node.is_none() {
        VIRTUAL_GAP
    } else {
        NODE_GAP
    };
    (a.cross + b.cross) / 2.0 + base
}

/// Splits the cross axis into alternating free segments and one band per group (segment
/// `2 * rank + 1`), shared by every layer, so a group's frame can never cover a node outside it.
/// Groups are ranked by their members' mean relative position; an ungrouped item goes into the
/// free segment matching its own position.
fn assign_segments(layout: &mut Layout) {
    let mut rel = vec![0.0; layout.items.len()];
    for layer in &layout.order {
        for (p, &i) in layer.iter().enumerate() {
            rel[i] = (p as f64 + 0.5) / layer.len() as f64;
        }
    }
    let groups = layout
        .items
        .iter()
        .filter_map(|i| i.group)
        .max()
        .map_or(0, |g| g + 1);
    let mut centres: Vec<(f64, usize)> = (0..groups)
        .filter_map(|g| {
            let members = layout
                .items
                .iter()
                .enumerate()
                .filter(|(_, it)| it.group == Some(g));
            mean(members.map(|(i, _)| rel[i])).map(|m| (m, g))
        })
        .collect();
    centres.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut rank = vec![0; groups];
    for (r, &(_, g)) in centres.iter().enumerate() {
        rank[g] = r;
    }
    layout.segments = layout
        .items
        .iter()
        .enumerate()
        .map(|(i, item)| match item.group {
            Some(g) => 2 * rank[g] + 1,
            None => 2 * centres.iter().filter(|(m, _)| *m < rel[i]).count(),
        })
        .collect();
    layout.segment_count = 2 * centres.len() + 1;
    let segments = &layout.segments;
    for layer in &mut layout.order {
        layer.sort_by_key(|&i| segments[i]);
    }
}

/// Extent of a run of items along the cross axis, outer edges included.
fn span(items: &[Item], run: &[usize]) -> f64 {
    match (run.first(), run.last()) {
        (Some(&f), Some(&l)) => {
            items[f].cross / 2.0
                + run
                    .windows(2)
                    .map(|w| gap(&items[w[0]], &items[w[1]]))
                    .sum::<f64>()
                + items[l].cross / 2.0
        }
        _ => 0.0,
    }
}

/// Coordinates: layers along the main axis; across it, every segment gets a fixed interval and
/// each layer's run inside it is pulled toward its neighbours (isotonic regression), then
/// clamped into the interval.
///
/// `label_across`: group titles sit on the cross axis (left-to-right diagrams), so a group's band
/// gets the title's height in front of its members.
fn position(layout: &mut Layout, up: &[Vec<usize>], down: &[Vec<usize>], label_across: bool) {
    let mut at_main = 0.0;
    for layer in &layout.order {
        let size = layer.iter().map(|&i| layout.items[i].main).fold(0.0, f64::max);
        for &i in layer {
            layout.items[i].at_main = at_main + size / 2.0;
        }
        at_main += size + LAYER_GAP;
    }
    let segs = layout.segment_count;
    let runs: Vec<Vec<Vec<usize>>> = layout
        .order
        .iter()
        .map(|layer| {
            let mut runs = vec![Vec::new(); segs];
            for &i in layer {
                runs[layout.segments[i]].push(i);
            }
            runs
        })
        .collect();
    let lead = |s: usize| match (s % 2 == 1, label_across) {
        (false, _) => 0.0,
        (true, false) => GROUP_PAD,
        (true, true) => GROUP_PAD + GROUP_LABEL + TITLE_GAP,
    };
    let trail = |s: usize| if s % 2 == 1 { GROUP_PAD } else { 0.0 };
    let width: Vec<f64> = (0..segs)
        .map(|s| {
            let inner = runs
                .iter()
                .map(|r| span(&layout.items, &r[s]))
                .fold(0.0, f64::max);
            if inner > 0.0 {
                inner + lead(s) + trail(s)
            } else {
                0.0
            }
        })
        .collect();
    let mut start = vec![0.0; segs];
    let (mut x, mut any) = (0.0, false);
    for s in 0..segs {
        if width[s] > 0.0 {
            x += if any { NODE_GAP } else { 0.0 };
            any = true;
        }
        start[s] = x;
        x += width[s];
    }
    for layer_runs in &runs {
        for (s, run) in layer_runs.iter().enumerate() {
            let inner = width[s] - lead(s) - trail(s);
            let mut at = start[s] + lead(s) + (inner - span(&layout.items, run)) / 2.0;
            for (k, &i) in run.iter().enumerate() {
                at += if k == 0 {
                    layout.items[i].cross / 2.0
                } else {
                    gap(&layout.items[run[k - 1]], &layout.items[i])
                };
                layout.items[i].at_cross = at;
            }
        }
    }
    let depth = layout.order.len();
    for sweep in 0..4 {
        let (layers, adj): (Vec<usize>, &[Vec<usize>]) = if sweep % 2 == 0 {
            ((1..depth).collect(), up)
        } else {
            ((0..depth.saturating_sub(1)).rev().collect(), down)
        };
        for l in layers {
            for (s, run) in runs[l].iter().enumerate() {
                let (Some(&first), Some(&last)) = (run.first(), run.last()) else {
                    continue;
                };
                let items = &layout.items;
                let desired: Vec<f64> = run
                    .iter()
                    .map(|&i| mean(adj[i].iter().map(|&j| items[j].at_cross)).unwrap_or(items[i].at_cross))
                    .collect();
                let gaps: Vec<f64> = (0..run.len())
                    .map(|k| {
                        if k == 0 {
                            0.0
                        } else {
                            gap(&items[run[k - 1]], &items[run[k]])
                        }
                    })
                    .collect();
                let mut placed = place(&desired, &gaps);
                let lo = start[s] + lead(s) + items[first].cross / 2.0;
                let hi = start[s] + width[s] - trail(s) - items[last].cross / 2.0;
                let (p0, p1) = (placed[0], placed[placed.len() - 1]);
                let shift = if p0 < lo {
                    lo - p0
                } else if p1 > hi {
                    hi - p1
                } else {
                    0.0
                };
                placed.iter_mut().for_each(|x| *x += shift);
                for (&i, x) in run.iter().zip(placed) {
                    layout.items[i].at_cross = x;
                }
            }
        }
    }
}

/// Distance from the centre to the outline, along `side`'s normal, `d` off the side's middle.
fn depth(shape: Shape, w: f64, h: f64, side: Side, d: f64) -> f64 {
    let (lateral, deep) = if side.horizontal() {
        (w / 2.0, h / 2.0)
    } else {
        (h / 2.0, w / 2.0)
    };
    let t = (d.abs() / lateral).min(1.0);
    match shape {
        Shape::Box => deep,
        Shape::Diamond => deep * (1.0 - t),
        Shape::Ellipse => deep * (1.0 - t * t).max(0.0).sqrt(),
        Shape::Round => {
            let r = h / 2.0;
            if side.horizontal() {
                let off = d.abs() - (w / 2.0 - r);
                if off <= 0.0 {
                    deep
                } else {
                    (r * r - off * off).max(0.0).sqrt()
                }
            } else {
                (w / 2.0 - r) + (r * r - d * d).max(0.0).sqrt()
            }
        }
        Shape::Cylinder if side.horizontal() => deep - 7.0 + 7.0 * (1.0 - t * t).max(0.0).sqrt(),
        Shape::Cylinder => deep,
    }
}

/// Where an edge meets a node on `side`, `d` off the side's middle, and its stub point.
fn port(centre: Pt, b: &NodeBox, shape: Shape, side: Side, d: f64) -> (Pt, Pt) {
    let (nx, ny) = side.normal();
    let base = if side.horizontal() {
        (centre.0 + d, centre.1)
    } else {
        (centre.0, centre.1 + d)
    };
    let deep = depth(shape, b.w, b.h, side, d);
    let half = if side.horizontal() { b.h / 2.0 } else { b.w / 2.0 };
    (
        (base.0 + nx * deep, base.1 + ny * deep),
        (base.0 + nx * (half + STUB), base.1 + ny * (half + STUB)),
    )
}

/// A side named for a top-down diagram, turned for a left-to-right one.
fn oriented(side: Side, right: bool) -> Side {
    match (right, side) {
        (false, s) => s,
        (true, Side::Bottom) => Side::Right,
        (true, Side::Top) => Side::Left,
        (true, Side::Left) => Side::Top,
        (true, Side::Right) => Side::Bottom,
    }
}

/// Everything placed, in layout coordinates (before centring on the canvas).
pub(crate) struct Geometry {
    pub(crate) nodes: Vec<Rect>,
    /// Group index and frame.
    pub(crate) frames: Vec<(usize, Rect)>,
    /// Title plate of each frame, same order as `frames`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) titles: Vec<Rect>,
    /// Orthogonal polyline of each spec edge, from its `from` to its `to`.
    pub(crate) routes: Vec<Vec<Pt>>,
    /// Edge index and label plate.
    pub(crate) labels: Vec<(usize, Rect)>,
}

fn title_plate(frame: &Rect, label: &str) -> Rect {
    Rect {
        x0: frame.x0 + 6.0,
        y0: frame.y0 + 2.0,
        x1: frame.x0 + 14.0 + text_width(label, SMALL_SIZE) * 1.08,
        y1: frame.y0 + GROUP_LABEL + 2.0,
    }
}

pub(crate) fn label_size(label: &str) -> (f64, f64) {
    (
        text_width(label, SMALL_SIZE) + 8.0,
        SMALL_SIZE * crate::svg::LINE_HEIGHT,
    )
}

pub(crate) fn geometry(g: &GraphSpec) -> (Geometry, Vec<NodeBox>) {
    let boxes: Vec<NodeBox> = g.nodes.iter().map(|n| node_box(&n.label, n.shape)).collect();
    let right = g.direction == Direction::Right;
    let mut layout = build(g, &boxes);
    let (up, down) = neighbours(&layout);
    order_layers(&mut layout, &up, &down);
    assign_segments(&mut layout);
    position(&mut layout, &up, &down, right);

    let xy = |item: &Item| {
        if right {
            (item.at_main, item.at_cross)
        } else {
            (item.at_cross, item.at_main)
        }
    };
    let mut centre = vec![(0.0, 0.0); g.nodes.len()];
    for item in &layout.items {
        if let Some(n) = item.node {
            centre[n] = xy(item);
        }
    }
    let nodes: Vec<Rect> = (0..g.nodes.len())
        .map(|n| Rect::centred(centre[n], boxes[n].w, boxes[n].h))
        .collect();
    let group_of = |n: usize| layout.items[n].group;
    let frames: Vec<(usize, Rect)> = (0..g.groups.len())
        .filter_map(|gi| {
            let members: Vec<&Rect> = (0..g.nodes.len())
                .filter(|&n| group_of(n) == Some(gi))
                .map(|n| &nodes[n])
                .collect();
            let first = members.first()?;
            let hull = members.iter().fold(**first, |a, r| Rect {
                x0: a.x0.min(r.x0),
                y0: a.y0.min(r.y0),
                x1: a.x1.max(r.x1),
                y1: a.y1.max(r.y1),
            });
            Some((
                gi,
                Rect {
                    x0: hull.x0 - GROUP_PAD,
                    y0: hull.y0 - GROUP_PAD - GROUP_LABEL - TITLE_GAP,
                    x1: hull.x1 + GROUP_PAD,
                    y1: hull.y1 + GROUP_PAD,
                },
            ))
        })
        .collect();
    let titles: Vec<Rect> = frames
        .iter()
        .map(|(gi, f)| title_plate(f, &g.groups[*gi].label))
        .collect();

    let mut obstacles: Vec<Obstacle> = nodes
        .iter()
        .enumerate()
        .map(|(n, r)| Obstacle {
            rect: r.inflate(CLEAR),
            owner: Owner::Node(n),
        })
        .collect();
    obstacles.extend(frames.iter().map(|(gi, f)| Obstacle {
        rect: f.inflate(FRAME_CLEAR),
        owner: Owner::Group(*gi),
    }));
    obstacles.extend(titles.iter().map(|t| Obstacle {
        rect: t.inflate(2.0),
        owner: Owner::Title,
    }));
    let mut router = Router::new(obstacles);
    for (_, f) in &frames {
        router.avoid_outline(f);
    }

    // Spec edges with both ends known; forward edges are routed before the ones going back.
    let index: HashMap<&str, usize> = g
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let ends: Vec<Option<(usize, usize)>> = g
        .edges
        .iter()
        .map(|e| Some((*index.get(e.from.as_str())?, *index.get(e.to.as_str())?)))
        .collect();
    let forward = |(a, b): (usize, usize)| layout.items[a].layer < layout.items[b].layer;
    let mut order: Vec<usize> = (0..ends.len()).filter(|&e| ends[e].is_some()).collect();
    order.sort_by_key(|&e| (ends[e].is_some_and(|x| !forward(x)), e));
    let sides_for = |(a, b): (usize, usize)| -> (SideChoices, SideChoices) {
        let turn = |v: &[(Side, f64)]| v.iter().map(|&(s, c)| (oriented(s, right), c)).collect();
        if forward((a, b)) {
            (turn(&[(Side::Bottom, 0.0)]), turn(&[(Side::Top, 0.0)]))
        } else {
            (
                turn(&[(Side::Top, 0.0), (Side::Left, 20.0), (Side::Right, 20.0)]),
                turn(&[(Side::Bottom, 0.0), (Side::Left, 20.0), (Side::Right, 20.0)]),
            )
        }
    };
    let passable = |(a, b): (usize, usize)| {
        move |o: Owner| match o {
            Owner::Node(n) => n == a || n == b,
            Owner::Group(gi) => group_of(a) == Some(gi) || group_of(b) == Some(gi),
            Owner::Title => false,
        }
    };
    let terminal = |n: usize, side: Side, d: f64, cost: f64| Terminal {
        stub: port(centre[n], &boxes[n], g.nodes[n].shape, side, d).1,
        side,
        cost,
    };

    // Pass 1: which side each end leaves by.
    let mut chosen: Vec<Option<(Side, Side)>> = vec![None; ends.len()];
    for &e in &order {
        let Some((a, b)) = ends[e] else { continue };
        let (from_sides, to_sides) = sides_for((a, b));
        let starts: Vec<Terminal> = from_sides.iter().map(|&(s, c)| terminal(a, s, 0.0, c)).collect();
        let goals: Vec<Terminal> = to_sides.iter().map(|&(s, c)| terminal(b, s, 0.0, c)).collect();
        if let Some(found) = router.route(&starts, &goals, &passable((a, b))) {
            chosen[e] = Some((starts[found.start].side, goals[found.goal].side));
            router.commit(&found.points);
        } else {
            chosen[e] = Some((from_sides[0].0, to_sides[0].0));
        }
    }

    // Spread the ends sharing a side, ordered by where the other end is.
    let mut on_side: HashMap<(usize, Side), SideUsers> = HashMap::new();
    for (e, pair) in chosen.iter().enumerate() {
        let (Some((fs, ts)), Some((a, b))) = (pair, ends[e]) else {
            continue;
        };
        let along = |side: Side, other: usize| {
            if side.horizontal() {
                centre[other].0
            } else {
                centre[other].1
            }
        };
        on_side
            .entry((a, *fs))
            .or_default()
            .push((along(*fs, b), e, true));
        on_side
            .entry((b, *ts))
            .or_default()
            .push((along(*ts, a), e, false));
    }
    let mut offset: HashMap<(usize, bool), f64> = HashMap::new();
    let mut alone: HashMap<(usize, bool), bool> = HashMap::new();
    for ((n, side), mut list) in on_side {
        list.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)).then(y.2.cmp(&x.2)));
        let span = if side.horizontal() { boxes[n].w } else { boxes[n].h } * 0.6;
        let k = list.len();
        let step = if k > 1 {
            PORT_GAP.min(span / (k - 1) as f64)
        } else {
            0.0
        };
        for (i, &(_, e, is_from)) in list.iter().enumerate() {
            offset.insert((e, is_from), (i as f64 - (k - 1) as f64 / 2.0) * step);
            alone.insert((e, is_from), k == 1);
        }
    }
    // Where along its side an end may sit: its spread slot, or — alone on its side — anywhere
    // in the middle 60% that lines up with the other end (saving the jog next to the node).
    let lateral = |n: usize, side: Side, p: Pt| {
        if side.horizontal() {
            p.0 - centre[n].0
        } else {
            p.1 - centre[n].1
        }
    };
    let slots = |n: usize, side: Side, fixed: f64, free: bool, other: Pt| -> Vec<(f64, f64)> {
        let mut v = vec![(fixed, 0.0)];
        let limit = if side.horizontal() { boxes[n].w } else { boxes[n].h } * 0.3;
        let d = lateral(n, side, other);
        if free && d.abs() <= limit && (d - fixed).abs() > 0.5 {
            v.push((d, 2.0 + d.abs() * 0.05));
        }
        v
    };

    // Pass 2: the final routes through the spread ports.
    router.clear_used();
    let mut routes: Vec<Vec<Pt>> = vec![Vec::new(); ends.len()];
    for &e in &order {
        let (Some((a, b)), Some((fs, ts))) = (ends[e], chosen[e]) else {
            continue;
        };
        let (da, db) = (offset[&(e, true)], offset[&(e, false)]);
        let (fa, fb) = (alone[&(e, true)], alone[&(e, false)]);
        // Each end may line up with the other's fixed slot, or with its centre when both float.
        let target_b = port(centre[b], &boxes[b], g.nodes[b].shape, ts, db).1;
        let target_a = port(centre[a], &boxes[a], g.nodes[a].shape, fs, da).1;
        let from_slots = slots(a, fs, da, fa, if fb { centre[b] } else { target_b });
        let to_slots = slots(b, ts, db, fb, if fa { centre[a] } else { target_a });
        let starts: Vec<Terminal> = from_slots.iter().map(|&(d, c)| terminal(a, fs, d, c)).collect();
        let goals: Vec<Terminal> = to_slots.iter().map(|&(d, c)| terminal(b, ts, d, c)).collect();
        let (middle, sa_d, sb_d) = match router.route(&starts, &goals, &passable((a, b))) {
            Some(f) => (f.points, from_slots[f.start].0, to_slots[f.goal].0),
            None => {
                let (sa, sb) = (target_a, target_b);
                (vec![sa, (sb.0, sa.1), sb], da, db)
            }
        };
        router.commit(&middle);
        let pa = port(centre[a], &boxes[a], g.nodes[a].shape, fs, sa_d).0;
        let pb = port(centre[b], &boxes[b], g.nodes[b].shape, ts, sb_d).0;
        let mut points = vec![pa];
        points.extend(middle);
        points.push(pb);
        routes[e] = simplify(points);
    }

    let wanted: Vec<(usize, f64, f64)> = g
        .edges
        .iter()
        .enumerate()
        .filter(|(e, _)| !routes[*e].is_empty())
        .filter_map(|(e, edge)| {
            let label = edge.label.as_deref().filter(|l| !l.trim().is_empty())?;
            let (w, h) = label_size(label);
            Some((e, w, h))
        })
        .collect();
    let hard: Vec<Rect> = nodes
        .iter()
        .map(|r| r.inflate(2.0))
        .chain(titles.iter().copied())
        .collect();
    let frame_rects: Vec<Rect> = frames.iter().map(|(_, f)| *f).collect();
    let placed = place_labels(&wanted, &routes, &hard, &frame_rects);
    let labels = wanted.iter().map(|w| w.0).zip(placed).collect();
    (
        Geometry {
            nodes,
            frames,
            titles,
            routes,
            labels,
        },
        boxes,
    )
}

fn draw_node(svg: &mut Svg, shape: Shape, (cx, cy): (f64, f64), b: &NodeBox) {
    let (x, y, w, h) = (cx - b.w / 2.0, cy - b.h / 2.0, b.w, b.h);
    let stroke = format!(r#"fill="{NODE_FILL}" stroke="{NODE_STROKE}" stroke-width="1.5""#);
    let mut text_y = cy;
    match shape {
        Shape::Box => svg.rect(x, y, w, h, 6.0, NODE_PAINT),
        Shape::Round => svg.rect(x, y, w, h, h / 2.0, NODE_PAINT),
        Shape::Diamond => svg.raw(&format!(
            r#"<polygon points="{},{} {},{} {},{} {},{}" {stroke}/>"#,
            num(cx),
            num(y),
            num(x + w),
            num(cy),
            num(cx),
            num(y + h),
            num(x),
            num(cy)
        )),
        Shape::Ellipse => svg.raw(&format!(
            r#"<ellipse cx="{}" cy="{}" rx="{}" ry="{}" {stroke}/>"#,
            num(cx),
            num(cy),
            num(w / 2.0),
            num(h / 2.0)
        )),
        Shape::Cylinder => {
            let (r, ry) = (num(w / 2.0), 7.0);
            svg.raw(&format!(
                r#"<path d="M{x0} {top} A{r} {ryn} 0 0 1 {x1} {top} L{x1} {bot} A{r} {ryn} 0 0 1 {x0} {bot} Z" {stroke}/>"#,
                x0 = num(x),
                x1 = num(x + w),
                top = num(y + ry),
                bot = num(y + h - ry),
                ryn = num(ry)
            ));
            svg.raw(&format!(
                r#"<path d="M{} {} A{r} {} 0 0 0 {} {}" fill="none" stroke="{NODE_STROKE}" stroke-width="1.5"/>"#,
                num(x),
                num(y + ry),
                num(ry),
                num(x + w),
                num(y + ry)
            ));
            text_y += ry / 2.0;
        }
    }
    svg.text(
        &b.lines,
        cx,
        text_y,
        Font {
            size: TEXT_SIZE,
            anchor: Anchor::Middle,
            color: INK,
            bold: false,
        },
    );
}

pub(crate) fn render(g: &GraphSpec) -> String {
    let (geo, boxes) = geometry(g);
    let mut bounds = Rect {
        x0: f64::INFINITY,
        y0: f64::INFINITY,
        x1: f64::NEG_INFINITY,
        y1: f64::NEG_INFINITY,
    };
    let mut grow = |r: &Rect| {
        bounds = Rect {
            x0: bounds.x0.min(r.x0),
            y0: bounds.y0.min(r.y0),
            x1: bounds.x1.max(r.x1),
            y1: bounds.y1.max(r.y1),
        };
    };
    geo.nodes.iter().for_each(&mut grow);
    geo.frames.iter().for_each(|(_, f)| grow(f));
    geo.labels.iter().for_each(|(_, l)| grow(l));
    for p in geo.routes.iter().flatten() {
        grow(&Rect::centred(*p, 4.0, 4.0));
    }
    let title_w = g
        .title
        .as_deref()
        .map_or(0.0, |t| text_width(t, crate::svg::TITLE_SIZE));
    let content_w = bounds.x1 - bounds.x0;
    let width = content_w.max(title_w) + 2.0 * MARGIN;
    let mut svg = Svg::default();
    let title_h = title(&mut svg, g.title.as_deref(), width / 2.0);
    let (dx, dy) = (
        MARGIN + (width - 2.0 * MARGIN - content_w) / 2.0 - bounds.x0,
        MARGIN + title_h - bounds.y0,
    );
    let height = bounds.y1 - bounds.y0 + 2.0 * MARGIN + title_h;

    for (gi, f) in &geo.frames {
        svg.rect(f.x0 + dx, f.y0 + dy, f.x1 - f.x0, f.y1 - f.y0, 10.0, GROUP_PAINT);
        let label = vec![g.groups[*gi].label.clone()];
        svg.text(
            &label,
            f.x0 + dx + 10.0,
            f.y0 + dy + GROUP_LABEL / 2.0 + 2.0,
            Font {
                size: SMALL_SIZE,
                anchor: Anchor::Start,
                color: MUTED,
                bold: true,
            },
        );
    }
    for (e, route) in g.edges.iter().zip(&geo.routes) {
        if route.len() < 2 {
            continue;
        }
        let points: Vec<Pt> = route.iter().map(|&(x, y)| (x + dx, y + dy)).collect();
        svg.polyline(
            &points,
            LINE,
            e.style == LineStyle::Dashed,
            e.both_ways.then_some("arrow"),
            Some("arrow"),
        );
    }
    for (n, node) in g.nodes.iter().enumerate() {
        let r = &geo.nodes[n];
        draw_node(
            &mut svg,
            node.shape,
            ((r.x0 + r.x1) / 2.0 + dx, (r.y0 + r.y1) / 2.0 + dy),
            &boxes[n],
        );
    }
    for (e, r) in &geo.labels {
        if let Some(label) = g.edges[*e].label.as_deref() {
            svg.label(
                label,
                (r.x0 + r.x1) / 2.0 + dx,
                (r.y0 + r.y1) / 2.0 + dy,
                SMALL_SIZE,
            );
        }
    }
    svg.finish(width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_are_broken_and_layers_follow_edges() {
        let edges = [(0, 1), (1, 2), (2, 0), (0, 3)];
        let back = back_edges(4, &edges);
        assert_eq!(back, [false, false, true, false]);
        let dag: Vec<_> = edges
            .iter()
            .zip(&back)
            .map(|(&(a, b), &r)| if r { (b, a) } else { (a, b) })
            .collect();
        let layer = layering(4, &dag);
        assert!(dag.iter().all(|&(a, b)| layer[b] > layer[a]));
    }

    #[test]
    fn placement_keeps_order_and_spacing() {
        let x = place(&[10.0, 10.0, 10.0], &[0.0, 50.0, 50.0]);
        assert!((x[1] - x[0] - 50.0).abs() < 1e-9 && (x[2] - x[1] - 50.0).abs() < 1e-9);
        assert!((x[1] - 10.0).abs() < 1e-9, "centred on the target: {x:?}");
        let free = place(&[0.0, 200.0], &[0.0, 50.0]);
        assert_eq!(free, [0.0, 200.0]);
    }

    #[test]
    fn ports_land_on_the_outline() {
        let b = NodeBox {
            lines: Vec::new(),
            w: 100.0,
            h: 40.0,
        };
        let (end, stub) = port((0.0, 0.0), &b, Shape::Box, Side::Right, 0.0);
        assert_eq!((end, stub), ((50.0, 0.0), (50.0 + STUB, 0.0)));
        let (end, _) = port((0.0, 0.0), &b, Shape::Diamond, Side::Bottom, 25.0);
        assert!(
            (end.0.abs() / 50.0 + end.1.abs() / 20.0 - 1.0).abs() < 1e-9,
            "{end:?}"
        );
        let (end, _) = port((0.0, 0.0), &b, Shape::Ellipse, Side::Top, 30.0);
        assert!(
            ((end.0 / 50.0).powi(2) + (end.1 / 20.0).powi(2) - 1.0).abs() < 1e-9,
            "{end:?}"
        );
    }

    fn spec(v: serde_json::Value) -> GraphSpec {
        match serde_json::from_value(v).unwrap() {
            crate::Diagram::Graph(g) => g,
            _ => panic!("not a graph"),
        }
    }

    /// The layout local reviewed on Windows (L7): groups, a loop back and edges both ways.
    fn loops(direction: &str) -> GraphSpec {
        spec(serde_json::json!({
            "kind": "graph", "direction": direction,
            "nodes": [
                { "id": "user", "label": "用户", "shape": "ellipse" },
                { "id": "ui", "label": "侧边面板（Slint）", "group": "app" },
                { "id": "agent", "label": "Agent 引擎", "group": "app" },
                { "id": "kernel", "label": "插件内核 oa-kernel", "group": "app" },
                { "id": "llm", "label": "模型服务", "shape": "round" },
                { "id": "office", "label": "Word / Excel / PowerPoint", "group": "office" },
                { "id": "kb", "label": "知识库", "shape": "cylinder" },
                { "id": "ok", "label": "校验通过？", "shape": "diamond" }
            ],
            "groups": [ { "id": "app", "label": "OctoAgent 进程" }, { "id": "office", "label": "Office（COM）" } ],
            "edges": [
                { "from": "user", "to": "ui", "label": "提问" },
                { "from": "ui", "to": "agent" },
                { "from": "agent", "to": "llm", "label": "HTTPS", "both_ways": true },
                { "from": "agent", "to": "kernel", "style": "dashed" },
                { "from": "agent", "to": "office", "label": "写入" },
                { "from": "office", "to": "agent", "label": "结果" },
                { "from": "office", "to": "ok" },
                { "from": "ok", "to": "agent", "label": "否，重试" },
                { "from": "llm", "to": "agent", "label": "流式回复" },
                { "from": "user", "to": "kb", "label": "导入资料" },
                { "from": "kb", "to": "agent" }
            ]
        }))
    }

    fn check(g: &GraphSpec) {
        let (geo, _) = geometry(g);
        let index: HashMap<&str, usize> = g
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.as_str(), i))
            .collect();
        let group = |n: usize| g.nodes[n].group.as_deref();
        for (e, route) in geo.routes.iter().enumerate() {
            let (a, b) = (index[g.edges[e].from.as_str()], index[g.edges[e].to.as_str()]);
            assert!(route.len() >= 2, "edge {e} not routed");
            for s in route.windows(2) {
                let orthogonal = (s[0].0 - s[1].0).abs() < 1e-6 || (s[0].1 - s[1].1).abs() < 1e-6;
                assert!(orthogonal, "edge {e} has a diagonal segment {s:?}");
                for (n, r) in geo.nodes.iter().enumerate() {
                    if n != a && n != b {
                        assert!(!r.cuts(s[0], s[1]), "edge {e} crosses node {n}");
                    }
                }
                for (gi, f) in &geo.frames {
                    let own = g.groups[*gi].id.as_str();
                    if group(a) != Some(own) && group(b) != Some(own) {
                        assert!(!f.cuts(s[0], s[1]), "edge {e} crosses group {own}");
                    }
                }
                for t in &geo.titles {
                    assert!(!t.cuts(s[0], s[1]), "edge {e} crosses a group title");
                }
            }
        }
        // Edges between the same two nodes never share a line.
        for (i, ri) in geo.routes.iter().enumerate() {
            for (j, rj) in geo.routes.iter().enumerate().skip(i + 1) {
                let same = |x: usize, y: usize| {
                    let (p, q) = (&g.edges[x], &g.edges[y]);
                    (p.from == q.from && p.to == q.to) || (p.from == q.to && p.to == q.from)
                };
                if !same(i, j) {
                    continue;
                }
                for s in ri.windows(2) {
                    for t in rj.windows(2) {
                        let shared = collinear_overlap(s, t);
                        assert!(shared < 1e-6, "edges {i} and {j} overlap by {shared}");
                    }
                }
            }
        }
        for (k, (e, r)) in geo.labels.iter().enumerate() {
            for n in &geo.nodes {
                assert!(!r.overlaps(n), "label of edge {e} covers a node");
            }
            for t in &geo.titles {
                assert!(!r.overlaps(t), "label of edge {e} covers a group title");
            }
            for (f, o) in geo.labels.iter().skip(k + 1) {
                assert!(!r.overlaps(o), "labels of edges {e} and {f} overlap");
            }
        }
    }

    fn collinear_overlap(s: &[Pt], t: &[Pt]) -> f64 {
        let h = |p: &[Pt]| (p[0].1 - p[1].1).abs() < 1e-6;
        if h(s) && h(t) && (s[0].1 - t[0].1).abs() < 1e-6 {
            (s[0].0.max(s[1].0).min(t[0].0.max(t[1].0)) - s[0].0.min(s[1].0).max(t[0].0.min(t[1].0))).max(0.0)
        } else if !h(s) && !h(t) && (s[0].0 - t[0].0).abs() < 1e-6 {
            (s[0].1.max(s[1].1).min(t[0].1.max(t[1].1)) - s[0].1.min(s[1].1).max(t[0].1.min(t[1].1))).max(0.0)
        } else {
            0.0
        }
    }

    #[test]
    fn routes_avoid_nodes_foreign_groups_and_titles_and_labels_do_not_collide() {
        check(&loops("down"));
        check(&loops("right"));
    }
}
