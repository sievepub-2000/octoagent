//! Bar, line and pie charts.

use std::f64::consts::PI;

use crate::{
    spec::{ChartSpec, ChartType},
    svg::{
        Anchor, Font, GRID, INK, LINE, MARGIN, MUTED, PALETTE, SMALL_SIZE, Svg, TITLE_SIZE, num, text_width,
        title, wrap,
    },
};

const MIN_WIDTH: f64 = 640.0;
const PLOT_HEIGHT: f64 = 300.0;
const PIE_SIZE: f64 = 300.0;

/// Round tick values covering `[lo, hi]` (roughly `target` intervals).
fn ticks(lo: f64, hi: f64, target: f64) -> Vec<f64> {
    let (lo, hi) = if (hi - lo).abs() < f64::EPSILON {
        (lo - 1.0, hi + 1.0)
    } else {
        (lo, hi)
    };
    let raw = (hi - lo) / target;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw)
        .unwrap_or(10.0 * mag);
    let first = (lo / step).floor() * step;
    let count = ((hi - first) / step).ceil() as usize;
    (0..=count).map(|k| first + k as f64 * step).collect()
}

/// Tick label: as many decimals as the step needs, no trailing zeros.
fn tick_label(v: f64, step: f64) -> String {
    // The decimals that write the step exactly: a 0.25 or 2.5 step needs two or one, not the
    // one or none its magnitude suggests.
    let decimals = (0..=12usize)
        .find(|d| {
            let scaled = step.abs() * 10f64.powi(*d as i32);
            (scaled - scaled.round()).abs() < 1e-6 * scaled.max(1.0)
        })
        .unwrap_or(12);
    let s = format!("{v:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        s
    }
}

/// Legend entries flowing left to right; returns the height used.
fn legend(svg: &mut Svg, names: &[&str], x0: f64, y0: f64, max_w: f64) -> f64 {
    let (mut x, mut y) = (x0, y0);
    for (i, name) in names.iter().enumerate() {
        let w = 14.0 + 6.0 + text_width(name, SMALL_SIZE) + 18.0;
        if x > x0 && x + w > x0 + max_w {
            x = x0;
            y += 20.0;
        }
        let color = PALETTE[i % PALETTE.len()];
        svg.raw(&format!(
            r#"<rect x="{}" y="{}" width="12" height="12" rx="2" fill="{color}"/>"#,
            num(x),
            num(y + 2.0)
        ));
        svg.text(
            &[(*name).to_owned()],
            x + 18.0,
            y + 8.0,
            Font {
                size: SMALL_SIZE,
                anchor: Anchor::Start,
                color: INK,
                bold: false,
            },
        );
        x += w;
    }
    y - y0 + 22.0
}

fn category_label(name: &str, width: f64) -> Vec<String> {
    let mut lines = wrap(name, SMALL_SIZE, width.max(24.0));
    if lines.len() > 2 {
        lines.truncate(2);
        lines[1].push('…');
    }
    lines
}

pub(crate) fn render(c: &ChartSpec) -> String {
    match c.chart {
        ChartType::Pie => pie(c),
        ChartType::Bar | ChartType::Line => axes(c),
    }
}

fn axes(c: &ChartSpec) -> String {
    let n = c.categories.len().max(1);
    let per_cat = if c.chart == ChartType::Bar {
        (c.series.len() as f64 * 16.0 + 20.0).max(44.0)
    } else {
        44.0
    };
    let values = c.series.iter().flat_map(|s| s.values.iter().copied());
    let (lo, hi) = values.fold((0.0f64, 0.0f64), |(lo, hi), v| (lo.min(v), hi.max(v)));
    let ticks = ticks(lo, hi, 5.0);
    let step = if ticks.len() > 1 { ticks[1] - ticks[0] } else { 1.0 };
    let (t0, t1) = (ticks[0], ticks[ticks.len() - 1]);
    let labels: Vec<String> = ticks.iter().map(|t| tick_label(*t, step)).collect();
    let axis_w = labels
        .iter()
        .map(|l| text_width(l, SMALL_SIZE))
        .fold(0.0, f64::max)
        + 12.0;

    let plot_w = (n as f64 * per_cat).max(MIN_WIDTH - 2.0 * MARGIN - axis_w);
    let width = (axis_w + plot_w + 2.0 * MARGIN)
        .max(c.title.as_deref().map_or(0.0, |t| text_width(t, TITLE_SIZE)) + 2.0 * MARGIN);
    let mut svg = Svg::default();
    let mut top = MARGIN + title(&mut svg, c.title.as_deref(), width / 2.0);
    let names: Vec<&str> = c.series.iter().map(|s| s.name.as_str()).collect();
    if names.len() > 1 {
        top += legend(&mut svg, &names, MARGIN + axis_w, top, plot_w);
    }
    if let Some(unit) = &c.unit {
        svg.text(
            std::slice::from_ref(unit),
            MARGIN + axis_w,
            top + 6.0,
            Font {
                size: SMALL_SIZE,
                anchor: Anchor::Start,
                color: MUTED,
                bold: false,
            },
        );
        top += 18.0;
    }
    let left = MARGIN + axis_w;
    let bottom = top + PLOT_HEIGHT;
    let y = |v: f64| bottom - (v - t0) / (t1 - t0) * PLOT_HEIGHT;

    for (t, label) in ticks.iter().zip(&labels) {
        let color = if t.abs() < step / 1e6 { LINE } else { GRID };
        svg.polyline(&[(left, y(*t)), (left + plot_w, y(*t))], color, false, None, None);
        svg.text(
            std::slice::from_ref(label),
            left - 8.0,
            y(*t),
            Font {
                size: SMALL_SIZE,
                anchor: Anchor::End,
                color: MUTED,
                bold: false,
            },
        );
    }
    let cw = plot_w / n as f64;
    for (i, name) in c.categories.iter().enumerate() {
        let lines = category_label(name, cw - 6.0);
        let cy = bottom + 10.0 + lines.len() as f64 * SMALL_SIZE * 0.7;
        svg.text(
            &lines,
            left + cw * (i as f64 + 0.5),
            cy,
            Font {
                size: SMALL_SIZE,
                anchor: Anchor::Middle,
                color: INK,
                bold: false,
            },
        );
    }
    let zero = y(0.0f64.clamp(t0, t1));
    for (si, series) in c.series.iter().enumerate() {
        let color = PALETTE[si % PALETTE.len()];
        match c.chart {
            ChartType::Bar => {
                let bw = cw * 0.72 / c.series.len() as f64;
                for (i, v) in series.values.iter().enumerate() {
                    let x = left + cw * i as f64 + cw * 0.14 + bw * si as f64;
                    let (a, b) = (y(*v).min(zero), y(*v).max(zero));
                    svg.raw(&format!(
                        r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{color}"/>"#,
                        num(x),
                        num(a),
                        num((bw - 2.0).max(1.0)),
                        num((b - a).max(0.5))
                    ));
                }
            }
            _ => {
                let points: Vec<(f64, f64)> = series
                    .values
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (left + cw * (i as f64 + 0.5), y(*v)))
                    .collect();
                svg.polyline(&points, color, false, None, None);
                for (x, py) in points {
                    svg.raw(&format!(
                        r#"<circle cx="{}" cy="{}" r="3" fill="{color}"/>"#,
                        num(x),
                        num(py)
                    ));
                }
            }
        }
    }
    let height = bottom + 12.0 + 2.0 * SMALL_SIZE * 1.4 + MARGIN;
    svg.finish(width, height)
}

fn pie(c: &ChartSpec) -> String {
    let values: Vec<f64> = c.series.first().map(|s| s.values.clone()).unwrap_or_default();
    let total: f64 = values.iter().filter(|v| **v > 0.0).sum();
    let labels: Vec<String> = c
        .categories
        .iter()
        .zip(&values)
        .map(|(name, v)| format!("{name} {}%", tick_label(v / total * 100.0, 0.1)))
        .collect();
    let label_w = labels
        .iter()
        .map(|l| text_width(l, SMALL_SIZE))
        .fold(0.0, f64::max);
    let content_w = PIE_SIZE + 2.0 * (label_w + 24.0);
    let width = content_w
        .max(MIN_WIDTH)
        .max(c.title.as_deref().map_or(0.0, |t| text_width(t, TITLE_SIZE)) + 2.0 * MARGIN);
    let mut svg = Svg::default();
    let top = MARGIN + title(&mut svg, c.title.as_deref(), width / 2.0) + 16.0;
    let (cx, cy, r) = (width / 2.0, top + PIE_SIZE / 2.0, PIE_SIZE / 2.0 - 10.0);

    let mut angle = -PI / 2.0;
    for (i, (v, label)) in values.iter().zip(&labels).enumerate() {
        if *v <= 0.0 {
            continue;
        }
        let color = PALETTE[i % PALETTE.len()];
        let sweep = v / total * 2.0 * PI;
        if sweep >= 2.0 * PI - 1e-9 {
            svg.raw(&format!(
                r##"<circle cx="{}" cy="{}" r="{}" fill="{color}" stroke="#ffffff" stroke-width="2"/>"##,
                num(cx),
                num(cy),
                num(r)
            ));
        } else {
            let (a0, a1) = (angle, angle + sweep);
            let large = i32::from(sweep > PI);
            svg.raw(&format!(
                r##"<path d="M{} {} L{} {} A{} {} 0 {large} 1 {} {} Z" fill="{color}" stroke="#ffffff" stroke-width="2"/>"##,
                num(cx),
                num(cy),
                num(cx + r * a0.cos()),
                num(cy + r * a0.sin()),
                num(r),
                num(r),
                num(cx + r * a1.cos()),
                num(cy + r * a1.sin())
            ));
        }
        let mid = angle + sweep / 2.0;
        let (lx, ly) = (cx + (r + 14.0) * mid.cos(), cy + (r + 14.0) * mid.sin());
        let anchor = if mid.cos() >= 0.0 {
            Anchor::Start
        } else {
            Anchor::End
        };
        svg.text(
            std::slice::from_ref(label),
            lx,
            ly,
            Font {
                size: SMALL_SIZE,
                anchor,
                color: INK,
                bold: false,
            },
        );
        angle += sweep;
    }
    svg.finish(width, top + PIE_SIZE + MARGIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_are_round_and_cover_the_range() {
        let t = ticks(0.0, 87.0, 5.0);
        assert_eq!(t.first().copied(), Some(0.0));
        assert!(t.last().copied().unwrap_or_default() >= 87.0);
        assert_eq!(t[1] - t[0], 20.0);
        let neg = ticks(-12.0, 30.0, 5.0);
        assert!(neg[0] <= -12.0 && neg.contains(&0.0));
        assert!(ticks(0.0, 0.0, 5.0).len() > 1);
    }

    #[test]
    fn tick_labels_drop_needless_decimals() {
        assert_eq!(tick_label(20.0, 20.0), "20");
        assert_eq!(tick_label(0.25, 0.05), "0.25");
        assert_eq!(tick_label(1.5, 0.5), "1.5");
        assert_eq!(
            tick_label(0.75, 0.25),
            "0.75",
            "a quarter step keeps two decimals"
        );
        assert_eq!(tick_label(7.5, 2.5), "7.5");
        assert_eq!(tick_label(0.3, 0.1), "0.3");
        let t = ticks(0.0, 1.2, 5.0);
        let step = t[1] - t[0];
        let labels: Vec<String> = t.iter().map(|v| tick_label(*v, step)).collect();
        assert_eq!(labels, ["0", "0.25", "0.5", "0.75", "1", "1.25"]);
    }
}
