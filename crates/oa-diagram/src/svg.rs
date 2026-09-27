//! Text measuring and a tiny SVG writer shared by the layouts.

use std::fmt::Write as _;

/// CJK-capable families first; resvg falls back through the list.
pub(crate) const FONT: &str =
    "Microsoft YaHei, PingFang SC, Noto Sans CJK SC, Source Han Sans SC, WenQuanYi Zen Hei, sans-serif";

pub(crate) const INK: &str = "#1f2937";
pub(crate) const MUTED: &str = "#6b7280";
pub(crate) const LINE: &str = "#4b5563";
pub(crate) const NODE_FILL: &str = "#eef3fb";
pub(crate) const NODE_STROKE: &str = "#3b6fb6";
pub(crate) const GROUP_FILL: &str = "#f6f7f9";
pub(crate) const GROUP_STROKE: &str = "#aab2bf";
pub(crate) const GRID: &str = "#e5e7eb";

/// Series colours, distinguishable in print and for common colour-vision deficiencies.
pub(crate) const PALETTE: [&str; 8] = [
    "#3b6fb6", "#e0833a", "#4a9d5b", "#c8483e", "#8a63b8", "#2f9fae", "#b58b2a", "#7a7f87",
];

pub(crate) const MARGIN: f64 = 24.0;
pub(crate) const TITLE_SIZE: f64 = 18.0;
pub(crate) const TEXT_SIZE: f64 = 14.0;
pub(crate) const SMALL_SIZE: f64 = 12.0;
pub(crate) const LINE_HEIGHT: f64 = 1.4;

fn is_wide(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6 | 0x20000..=0x3FFFD)
}

/// Estimated rendered width; generous so text never overflows its box.
pub(crate) fn text_width(text: &str, size: f64) -> f64 {
    text.chars()
        .map(|c| match c {
            c if is_wide(c) => 1.0,
            ' ' => 0.32,
            'i' | 'l' | 'j' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' => 0.3,
            'm' | 'w' | 'M' | 'W' => 0.9,
            c if c.is_ascii_uppercase() => 0.68,
            _ => 0.58,
        })
        .sum::<f64>()
        * size
}

/// Greedy wrap to `max_width`: breaks at spaces between Latin words and between any two CJK
/// characters; a single over-long word is broken by characters.
pub(crate) fn wrap(text: &str, size: f64, max_width: f64) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for c in text.chars() {
        let glue = !is_wide(c)
            && c != ' '
            && tokens
                .last()
                .is_some_and(|t| t.chars().last().is_some_and(|p| !is_wide(p) && p != ' '));
        match tokens.last_mut() {
            Some(last) if glue => last.push(c),
            _ => tokens.push(c.to_string()),
        }
    }
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for token in tokens {
        let candidate = format!("{line}{token}");
        if line.is_empty() || text_width(candidate.trim_end(), size) <= max_width {
            line = candidate;
        } else {
            lines.push(line.trim_end().to_owned());
            line = token.trim_start().to_owned();
        }
        while text_width(&line, size) > max_width && line.chars().count() > 1 {
            let (head, tail) = split_to_width(&line, size, max_width);
            lines.push(head);
            line = tail;
        }
    }
    if !line.trim().is_empty() {
        lines.push(line.trim_end().to_owned());
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn split_to_width(text: &str, size: f64, max_width: f64) -> (String, String) {
    let mut head = String::new();
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        if !head.is_empty() && text_width(&format!("{head}{c}"), size) > max_width {
            break;
        }
        head.push(c);
        chars.next();
    }
    (head, chars.collect())
}

/// Width of the widest line.
pub(crate) fn block_width(lines: &[String], size: f64) -> f64 {
    lines.iter().map(|l| text_width(l, size)).fold(0.0, f64::max)
}

pub(crate) fn block_height(lines: usize, size: f64) -> f64 {
    lines.max(1) as f64 * size * LINE_HEIGHT
}

pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// Formats a coordinate compactly (two decimals, no trailing zeros).
pub(crate) fn num(v: f64) -> String {
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_owned() } else { s.to_owned() }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Anchor {
    Start,
    Middle,
    End,
}

impl Anchor {
    fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Middle => "middle",
            Self::End => "end",
        }
    }
}

/// How a block of text is set.
#[derive(Clone, Copy)]
pub(crate) struct Font<'a> {
    pub(crate) size: f64,
    pub(crate) anchor: Anchor,
    pub(crate) color: &'a str,
    pub(crate) bold: bool,
}

/// Fill, stroke and dashing of a shape.
#[derive(Clone, Copy)]
pub(crate) struct Paint<'a> {
    pub(crate) fill: &'a str,
    pub(crate) stroke: &'a str,
    pub(crate) dash: bool,
}

pub(crate) const NODE_PAINT: Paint<'static> = Paint {
    fill: NODE_FILL,
    stroke: NODE_STROKE,
    dash: false,
};
pub(crate) const GROUP_PAINT: Paint<'static> = Paint {
    fill: GROUP_FILL,
    stroke: GROUP_STROKE,
    dash: true,
};

/// Accumulates SVG elements; `finish` wraps them with the canvas, background and markers.
#[derive(Default)]
pub(crate) struct Svg {
    body: String,
}

impl Svg {
    pub(crate) fn raw(&mut self, element: &str) {
        self.body.push_str(element);
        self.body.push('\n');
    }

    pub(crate) fn rect(&mut self, x: f64, y: f64, w: f64, h: f64, rx: f64, paint: Paint<'_>) {
        let Paint { fill, stroke, dash } = paint;
        let dash = if dash { r#" stroke-dasharray="6 4""# } else { "" };
        self.raw(&format!(
            r#"<rect x="{}" y="{}" width="{}" height="{}" rx="{}" fill="{fill}" stroke="{stroke}" stroke-width="1.5"{dash}/>"#,
            num(x),
            num(y),
            num(w),
            num(h),
            num(rx)
        ));
    }

    /// Lines of text whose block is vertically centred on `cy`.
    pub(crate) fn text(&mut self, lines: &[String], x: f64, cy: f64, font: Font<'_>) {
        let Font {
            size,
            anchor,
            color,
            bold,
        } = font;
        let line_h = size * LINE_HEIGHT;
        let first = cy - line_h * (lines.len() as f64 - 1.0) / 2.0;
        let weight = if bold { r#" font-weight="bold""# } else { "" };
        for (i, line) in lines.iter().enumerate() {
            // dominant-baseline is not honoured everywhere; shift by ~0.35em instead.
            let y = first + i as f64 * line_h + size * 0.35;
            self.raw(&format!(
                r#"<text x="{}" y="{}" font-size="{}" text-anchor="{}" fill="{color}"{weight}>{}</text>"#,
                num(x),
                num(y),
                num(size),
                anchor.as_str(),
                escape(line)
            ));
        }
    }

    /// A text label on a white plate, centred on (`cx`, `cy`).
    pub(crate) fn label(&mut self, text: &str, cx: f64, cy: f64, size: f64) {
        let w = text_width(text, size) + 8.0;
        let h = size * LINE_HEIGHT;
        self.raw(&format!(
            r##"<rect x="{}" y="{}" width="{}" height="{}" rx="3" fill="#ffffff" fill-opacity="0.92"/>"##,
            num(cx - w / 2.0),
            num(cy - h / 2.0),
            num(w),
            num(h)
        ));
        self.text(
            &[text.to_owned()],
            cx,
            cy,
            Font {
                size,
                anchor: Anchor::Middle,
                color: INK,
                bold: false,
            },
        );
    }

    pub(crate) fn polyline(
        &mut self,
        points: &[(f64, f64)],
        color: &str,
        dash: bool,
        start: Option<&str>,
        end: Option<&str>,
    ) {
        let Some(((x0, y0), rest)) = points.split_first() else {
            return;
        };
        let mut d = format!("M{} {}", num(*x0), num(*y0));
        for (x, y) in rest {
            let _ = write!(d, " L{} {}", num(*x), num(*y));
        }
        let dash = if dash { r#" stroke-dasharray="6 4""# } else { "" };
        let start = start
            .map(|m| format!(r#" marker-start="url(#{m})""#))
            .unwrap_or_default();
        let end = end
            .map(|m| format!(r#" marker-end="url(#{m})""#))
            .unwrap_or_default();
        self.raw(&format!(
            r#"<path d="{d}" fill="none" stroke="{color}" stroke-width="1.5" stroke-linejoin="round"{dash}{start}{end}/>"#
        ));
    }

    pub(crate) fn finish(self, width: f64, height: f64) -> String {
        let (w, h) = (num(width.ceil()), num(height.ceil()));
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="{FONT}">
<defs>
<marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto-start-reverse"><path d="M0 0 L10 5 L0 10 z" fill="{LINE}"/></marker>
<marker id="open" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto-start-reverse"><path d="M0 0 L10 5 L0 10" fill="none" stroke="{LINE}" stroke-width="1.5"/></marker>
</defs>
<rect width="100%" height="100%" fill="#ffffff"/>
{body}</svg>
"##,
            body = self.body
        )
    }
}

/// Title text and the vertical space it takes (0 without a title).
pub(crate) fn title(svg: &mut Svg, title: Option<&str>, center_x: f64) -> f64 {
    match title {
        Some(t) if !t.trim().is_empty() => {
            let h = TITLE_SIZE * LINE_HEIGHT;
            svg.text(
                &[t.to_owned()],
                center_x,
                MARGIN + h / 2.0,
                Font {
                    size: TITLE_SIZE,
                    anchor: Anchor::Middle,
                    color: INK,
                    bold: true,
                },
            );
            h + 12.0
        }
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_characters_count_double() {
        assert!(text_width("数据库", 10.0) > text_width("abc", 10.0));
        assert!((text_width("数据库", 10.0) - 30.0).abs() < f64::EPSILON);
    }

    #[test]
    fn wraps_cjk_anywhere_and_latin_at_spaces() {
        let lines = wrap("用户通过浏览器访问前端页面", 14.0, 70.0);
        assert!(lines.len() > 1 && lines.iter().all(|l| text_width(l, 14.0) <= 70.0));
        assert_eq!(wrap("load balancer", 14.0, 80.0), ["load", "balancer"]);
        let long = wrap("supercalifragilistic", 14.0, 50.0);
        assert!(long.len() > 1 && long.iter().all(|l| text_width(l, 14.0) <= 50.0));
        assert_eq!(wrap("", 14.0, 50.0), [""]);
    }

    #[test]
    fn escapes_markup_and_drops_control_characters() {
        assert_eq!(escape("a<b & \"c\"\u{1}"), "a&lt;b &amp; &quot;c&quot;");
    }

    #[test]
    fn numbers_are_compact() {
        assert_eq!(num(12.0), "12");
        assert_eq!(num(12.345), "12.35");
        assert_eq!(num(-0.001), "0");
    }
}
