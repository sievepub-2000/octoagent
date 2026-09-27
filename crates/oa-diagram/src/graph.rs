//! Layered layout for box-and-arrow diagrams (a compact Sugiyama variant): break cycles, assign
//! layers by longest path, route long edges through virtual points, order each layer by
//! barycentre keeping groups together, then place nodes as close to their neighbours as the
//! minimum spacing allows (isotonic regression).

use std::collections::HashMap;

use crate::{
    spec::{Direction, GraphSpec, LineStyle, Shape},
    svg::{
        Anchor, Font, GROUP_PAINT, INK, LINE, MARGIN, MUTED, NODE_FILL, NODE_PAINT, NODE_STROKE, SMALL_SIZE,
        Svg, TEXT_SIZE, block_height, block_width, num, text_width, title, wrap,
    },
};

const TEXT_MAX: f64 = 150.0;
const PAD_X: f64 = 14.0;
const PAD_Y: f64 = 9.0;
const LAYER_GAP: f64 = 64.0;
const NODE_GAP: f64 = 36.0;
const VIRTUAL_GAP: f64 = 14.0;
const GROUP_PAD: f64 = 14.0;
const GROUP_LABEL: f64 = 22.0;
const SWEEPS: usize = 6;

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

struct NodeBox {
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
fn position(layout: &mut Layout, up: &[Vec<usize>], down: &[Vec<usize>]) {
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
    let pad = |s: usize| if s % 2 == 1 { GROUP_PAD } else { 0.0 };
    let width: Vec<f64> = (0..segs)
        .map(|s| {
            let inner = runs
                .iter()
                .map(|r| span(&layout.items, &r[s]))
                .fold(0.0, f64::max);
            if inner > 0.0 { inner + 2.0 * pad(s) } else { 0.0 }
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
            let mut at = start[s] + (width[s] - span(&layout.items, run)) / 2.0;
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
                let lo = start[s] + pad(s) + items[first].cross / 2.0;
                let hi = start[s] + width[s] - pad(s) - items[last].cross / 2.0;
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

/// Where the line from the centre toward `to` leaves the shape.
fn clip(cx: f64, cy: f64, w: f64, h: f64, shape: Shape, to: (f64, f64)) -> (f64, f64) {
    let (dx, dy) = (to.0 - cx, to.1 - cy);
    if dx.abs() < f64::EPSILON && dy.abs() < f64::EPSILON {
        return (cx, cy);
    }
    let (rx, ry) = (w / 2.0, h / 2.0);
    let t = match shape {
        Shape::Ellipse => 1.0 / ((dx / rx).powi(2) + (dy / ry).powi(2)).sqrt(),
        Shape::Diamond => 1.0 / (dx.abs() / rx + dy.abs() / ry),
        _ => 1.0 / (dx.abs() / rx).max(dy.abs() / ry),
    };
    (cx + dx * t, cy + dy * t)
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

/// Point halfway along a polyline, for its label.
fn midpoint(points: &[(f64, f64)]) -> (f64, f64) {
    let lengths: Vec<f64> = points
        .windows(2)
        .map(|p| (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1))
        .collect();
    let mut left = lengths.iter().sum::<f64>() / 2.0;
    for (p, len) in points.windows(2).zip(&lengths) {
        if left <= *len && *len > 0.0 {
            let t = left / len;
            return (p[0].0 + (p[1].0 - p[0].0) * t, p[0].1 + (p[1].1 - p[0].1) * t);
        }
        left -= len;
    }
    points.first().copied().unwrap_or_default()
}

pub(crate) fn render(g: &GraphSpec) -> String {
    let boxes: Vec<NodeBox> = g.nodes.iter().map(|n| node_box(&n.label, n.shape)).collect();
    let mut layout = build(g, &boxes);
    let (up, down) = neighbours(&layout);
    order_layers(&mut layout, &up, &down);
    assign_segments(&mut layout);
    position(&mut layout, &up, &down);

    let right = g.direction == Direction::Right;
    let xy = |item: &Item| {
        if right {
            (item.at_main, item.at_cross)
        } else {
            (item.at_cross, item.at_main)
        }
    };
    let node_at: Vec<(f64, f64)> = {
        let mut at = vec![(0.0, 0.0); g.nodes.len()];
        for item in &layout.items {
            if let Some(n) = item.node {
                at[n] = xy(item);
            }
        }
        at
    };

    // Group frames around their member nodes.
    let frames: Vec<(usize, [f64; 4])> = (0..g.groups.len())
        .filter_map(|gi| {
            let members: Vec<usize> = (0..g.nodes.len())
                .filter(|&n| layout.items[n].group == Some(gi))
                .collect();
            let x0 = members
                .iter()
                .map(|&n| node_at[n].0 - boxes[n].w / 2.0)
                .fold(f64::INFINITY, f64::min);
            let y0 = members
                .iter()
                .map(|&n| node_at[n].1 - boxes[n].h / 2.0)
                .fold(f64::INFINITY, f64::min);
            let x1 = members
                .iter()
                .map(|&n| node_at[n].0 + boxes[n].w / 2.0)
                .fold(f64::NEG_INFINITY, f64::max);
            let y1 = members
                .iter()
                .map(|&n| node_at[n].1 + boxes[n].h / 2.0)
                .fold(f64::NEG_INFINITY, f64::max);
            (!members.is_empty()).then_some((
                gi,
                [
                    x0 - GROUP_PAD,
                    y0 - GROUP_PAD - GROUP_LABEL,
                    x1 + GROUP_PAD,
                    y1 + GROUP_PAD,
                ],
            ))
        })
        .collect();

    // Bounding box of everything, then shift into the canvas.
    let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    let mut grow = |x0: f64, y0: f64, x1: f64, y1: f64| {
        bounds = [
            bounds[0].min(x0),
            bounds[1].min(y0),
            bounds[2].max(x1),
            bounds[3].max(y1),
        ];
    };
    for (n, &(x, y)) in node_at.iter().enumerate() {
        grow(
            x - boxes[n].w / 2.0,
            y - boxes[n].h / 2.0,
            x + boxes[n].w / 2.0,
            y + boxes[n].h / 2.0,
        );
    }
    for item in layout.items.iter().filter(|i| i.node.is_none()) {
        let (x, y) = xy(item);
        grow(x, y, x, y);
    }
    for (_, f) in &frames {
        grow(f[0], f[1], f[2], f[3]);
    }
    let title_w = g
        .title
        .as_deref()
        .map_or(0.0, |t| text_width(t, crate::svg::TITLE_SIZE));
    let content_w = bounds[2] - bounds[0];
    let width = content_w.max(title_w) + 2.0 * MARGIN;
    let mut svg = Svg::default();
    let title_h = title(&mut svg, g.title.as_deref(), width / 2.0);
    let (dx, dy) = (
        MARGIN + (width - 2.0 * MARGIN - content_w) / 2.0 - bounds[0],
        MARGIN + title_h - bounds[1],
    );
    let height = bounds[3] - bounds[1] + 2.0 * MARGIN + title_h;

    for (gi, f) in &frames {
        svg.rect(f[0] + dx, f[1] + dy, f[2] - f[0], f[3] - f[1], 10.0, GROUP_PAINT);
        let label = vec![g.groups[*gi].label.clone()];
        svg.text(
            &label,
            f[0] + dx + 10.0,
            f[1] + dy + GROUP_LABEL / 2.0 + 2.0,
            Font {
                size: SMALL_SIZE,
                anchor: Anchor::Start,
                color: MUTED,
                bold: true,
            },
        );
    }
    let mut labels = Vec::new();
    for (e, chain) in g.edges.iter().zip(&layout.chains) {
        let mut points: Vec<(f64, f64)> = chain
            .iter()
            .map(|&i| xy(&layout.items[i]))
            .map(|(x, y)| (x + dx, y + dy))
            .collect();
        let (first, last) = (chain[0], chain[chain.len() - 1]);
        if let (Some(a), Some(b)) = (layout.items[first].node, layout.items[last].node) {
            let n = points.len();
            points[0] = clip(
                points[0].0,
                points[0].1,
                boxes[a].w,
                boxes[a].h,
                g.nodes[a].shape,
                points[1],
            );
            points[n - 1] = clip(
                points[n - 1].0,
                points[n - 1].1,
                boxes[b].w,
                boxes[b].h,
                g.nodes[b].shape,
                points[n - 2],
            );
        }
        let dashed = e.style == LineStyle::Dashed;
        svg.polyline(
            &points,
            LINE,
            dashed,
            e.both_ways.then_some("arrow"),
            Some("arrow"),
        );
        if let Some(label) = e.label.as_deref().filter(|l| !l.trim().is_empty()) {
            labels.push((label.to_owned(), midpoint(&points)));
        }
    }
    for (n, node) in g.nodes.iter().enumerate() {
        draw_node(
            &mut svg,
            node.shape,
            (node_at[n].0 + dx, node_at[n].1 + dy),
            &boxes[n],
        );
    }
    for (label, (x, y)) in labels {
        svg.label(&label, x, y, SMALL_SIZE);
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
    fn clipping_lands_on_the_outline() {
        let (x, y) = clip(0.0, 0.0, 100.0, 40.0, Shape::Box, (200.0, 0.0));
        assert!((x - 50.0).abs() < 1e-9 && y.abs() < 1e-9);
        let (x, y) = clip(0.0, 0.0, 100.0, 40.0, Shape::Diamond, (100.0, 40.0));
        assert!((x.abs() / 50.0 + y.abs() / 20.0 - 1.0).abs() < 1e-9);
    }
}
