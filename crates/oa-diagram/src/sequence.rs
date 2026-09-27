//! Sequence diagrams: participants across the top, messages top to bottom.

use std::collections::HashMap;

use crate::{
    spec::{MessageStyle, SequenceSpec},
    svg::{
        Anchor, Font, INK, LINE, MARGIN, NODE_PAINT, SMALL_SIZE, Svg, TEXT_SIZE, TITLE_SIZE, block_height,
        block_width, text_width, title, wrap,
    },
};

const HEAD_MAX_TEXT: f64 = 130.0;
const HEAD_PAD: f64 = 12.0;
const MIN_SPACING: f64 = 140.0;
const ROW: f64 = 44.0;
const SELF_ROW: f64 = 64.0;
const SELF_LOOP: f64 = 34.0;

pub(crate) fn render(s: &SequenceSpec) -> String {
    let index: HashMap<&str, usize> = s
        .participants
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id.as_str(), i))
        .collect();
    let heads: Vec<Vec<String>> = s
        .participants
        .iter()
        .map(|p| wrap(&p.label, TEXT_SIZE, HEAD_MAX_TEXT))
        .collect();
    let head_w: Vec<f64> = heads
        .iter()
        .map(|l| block_width(l, TEXT_SIZE) + 2.0 * HEAD_PAD)
        .collect();
    let head_h = heads
        .iter()
        .map(|l| block_height(l.len(), TEXT_SIZE))
        .fold(0.0, f64::max)
        + 2.0 * HEAD_PAD;
    let messages: Vec<(usize, usize, &str, MessageStyle)> = s
        .messages
        .iter()
        .filter_map(|m| {
            Some((
                *index.get(m.from.as_str())?,
                *index.get(m.to.as_str())?,
                m.label.as_str(),
                m.style,
            ))
        })
        .collect();

    // Distance between neighbouring lifelines: wide enough for heads and for every label that
    // spans that gap (a label spanning k gaps needs 1/k of its width from each).
    let n = s.participants.len();
    let mut spacing = vec![MIN_SPACING; n.saturating_sub(1)];
    for k in 1..n {
        spacing[k - 1] = spacing[k - 1].max((head_w[k - 1] + head_w[k]) / 2.0 + 24.0);
    }
    for &(a, b, label, _) in &messages {
        let (lo, hi) = (a.min(b), a.max(b));
        let need = text_width(label, SMALL_SIZE) + 24.0;
        if lo == hi {
            if let Some(gap) = spacing.get_mut(lo) {
                *gap = gap.max(SELF_LOOP + need);
            }
        } else {
            let share = need / (hi - lo) as f64;
            for gap in &mut spacing[lo..hi] {
                *gap = gap.max(share);
            }
        }
    }
    let mut xs = vec![0.0; n];
    for k in 1..n {
        xs[k] = xs[k - 1] + spacing[k - 1];
    }
    let left = head_w.first().copied().unwrap_or(0.0) / 2.0;
    let last_self = messages.iter().any(|&(a, b, ..)| a == b && a + 1 == n);
    let right_extra = if last_self {
        messages
            .iter()
            .filter(|m| m.0 == m.1 && m.0 + 1 == n)
            .map(|m| SELF_LOOP + text_width(m.2, SMALL_SIZE) + 16.0)
            .fold(0.0, f64::max)
    } else {
        0.0
    };
    let right = (head_w.last().copied().unwrap_or(0.0) / 2.0).max(right_extra);
    let content_w = xs.last().copied().unwrap_or(0.0) + left + right;
    let title_w = s.title.as_deref().map_or(0.0, |t| text_width(t, TITLE_SIZE));
    let width = content_w.max(title_w) + 2.0 * MARGIN;
    let x0 = MARGIN + (width - 2.0 * MARGIN - content_w) / 2.0 + left;

    let mut svg = Svg::default();
    let top = MARGIN + title(&mut svg, s.title.as_deref(), width / 2.0);
    let rows: f64 = messages
        .iter()
        .map(|m| if m.0 == m.1 { SELF_ROW } else { ROW })
        .sum();
    let life_top = top + head_h;
    let life_bottom = life_top + 20.0 + rows + 12.0;

    for (k, lines) in heads.iter().enumerate() {
        let cx = x0 + xs[k];
        svg.polyline(&[(cx, life_top), (cx, life_bottom)], "#9ca3af", true, None, None);
        svg.rect(cx - head_w[k] / 2.0, top, head_w[k], head_h, 6.0, NODE_PAINT);
        svg.text(
            lines,
            cx,
            top + head_h / 2.0,
            Font {
                size: TEXT_SIZE,
                anchor: Anchor::Middle,
                color: INK,
                bold: false,
            },
        );
    }

    let mut y = life_top + 20.0;
    for &(a, b, label, style) in &messages {
        let (xa, xb) = (x0 + xs[a], x0 + xs[b]);
        let (dash, marker) = match style {
            MessageStyle::Call => (false, "arrow"),
            MessageStyle::Reply => (true, "arrow"),
            MessageStyle::Async => (false, "open"),
        };
        if a == b {
            let y1 = y + 16.0;
            let y2 = y1 + 26.0;
            svg.polyline(
                &[
                    (xa, y1),
                    (xa + SELF_LOOP, y1),
                    (xa + SELF_LOOP, y2),
                    (xa + 2.0, y2),
                ],
                LINE,
                dash,
                None,
                Some(marker),
            );
            svg.text(
                &[label.to_owned()],
                xa + SELF_LOOP + 6.0,
                (y1 + y2) / 2.0,
                Font {
                    size: SMALL_SIZE,
                    anchor: Anchor::Start,
                    color: INK,
                    bold: false,
                },
            );
            y += SELF_ROW;
        } else {
            let line_y = y + 22.0;
            svg.polyline(&[(xa, line_y), (xb, line_y)], LINE, dash, None, Some(marker));
            svg.text(
                &[label.to_owned()],
                (xa + xb) / 2.0,
                line_y - 11.0,
                Font {
                    size: SMALL_SIZE,
                    anchor: Anchor::Middle,
                    color: INK,
                    bold: false,
                },
            );
            y += ROW;
        }
    }
    let height = life_bottom + MARGIN;
    svg.finish(width, height)
}
