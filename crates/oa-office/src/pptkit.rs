//! Pure logic of the PowerPoint vocabulary (S3): the look of a shape ([`ShapeStyle`]), its text
//! frame, diagram nodes and edges, SmartArt items, Morph changes, and what each PowerPoint
//! operation can be refused for without a presentation.
//!
//! The checks run in [`crate::EditOp::validate`], so a malformed call is refused before the
//! approval card and before anything changes; the driver (`oa-office-com/src/ppt_*.rs`) only meets
//! calls that make sense. Everything here is OS-independent and tested on every platform.

use serde::{Deserialize, Serialize};

use crate::edit::{EditOp, ShapeRef};
use crate::values::Color;
use crate::vocab::{
    AnimBy, AnimClass, AnimEffect, AnimKind, AnimTrigger, ArrangeAction, ArrowHead, AutoFit, Bevel,
    ConnectorKind, DashStyle, GradientKind, Material, TextOrientation, VerticalAlign,
};

/// Largest slide side PowerPoint accepts, in points (56 inches).
pub const SLIDE_MAX_PT: f32 = 4032.0;
/// Smallest slide side, in points (1 inch).
pub const SLIDE_MIN_PT: f32 = 72.0;
/// Most nodes of one freeform or motion path.
pub const MAX_PATH_NODES: usize = 500;
/// Most nodes of one diagram.
pub const MAX_DIAGRAM_NODES: usize = 100;

/// The look of a shape: fill, outline, shadow, glow, soft edges, reflection, 3-D; only what is given changes.
///
/// One fill at a time: fill (solid), gradient, picture or no_fill. Example (a raised button):
/// {"gradient":{"stops":[{"color":"#5B9BD5","position_pct":0},{"color":"#1F4E79","position_pct":100}],"angle_deg":90},"line":"white","line_width_pt":1.5,"shadow":{"blur_pt":8,"offset_y_pt":4,"transparency_pct":60},"bevel":"circle","bevel_width_pt":6}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShapeStyle {
    /// Solid fill colour.
    pub fill: Option<Color>,
    /// Gradient fill (two or more stops).
    pub gradient: Option<Gradient>,
    /// Picture fill: absolute path of a png / jpg / gif / bmp file.
    pub picture: Option<String>,
    /// No fill at all (the outline alone shows).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_fill: bool,
    /// Fill transparency, 0 (opaque) to 100.
    pub fill_transparency_pct: Option<f32>,
    /// Outline colour.
    pub line: Option<Color>,
    /// Outline width, pt (0-100).
    pub line_width_pt: Option<f32>,
    /// Outline dash pattern.
    pub dash: Option<DashStyle>,
    /// No outline.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_line: bool,
    /// Outline transparency, 0-100.
    pub line_transparency_pct: Option<f32>,
    /// Arrowhead at the start of a line or connector.
    pub arrow_begin: Option<ArrowHead>,
    /// Arrowhead at the end of a line or connector.
    pub arrow_end: Option<ArrowHead>,
    /// Shadow ({"visible":false} removes it).
    pub shadow: Option<ShadowSpec>,
    /// Glow around the shape (radius 0 removes it).
    pub glow: Option<GlowSpec>,
    /// Soft (feathered) edges, pt (0 removes them).
    pub soft_edge_pt: Option<f32>,
    /// Reflection preset 1-9 (0 removes it).
    #[schemars(range(min = 0, max = 9))]
    pub reflection: Option<u8>,
    /// 3-D bevel of the top face.
    pub bevel: Option<Bevel>,
    /// Bevel width, pt.
    pub bevel_width_pt: Option<f32>,
    /// Bevel height, pt.
    pub bevel_height_pt: Option<f32>,
    /// 3-D extrusion depth, pt (0 removes it).
    pub depth_pt: Option<f32>,
    /// Colour of the extrusion's sides.
    pub depth_color: Option<Color>,
    /// 3-D rotation [x, y, z] in degrees (tilt the shape in space).
    pub rotation_3d_deg: Option<[f32; 3]>,
    /// Surface material of a 3-D shape.
    pub material: Option<Material>,
}

/// A gradient fill.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Gradient {
    /// Colour stops in order (2-10).
    pub stops: Vec<GradientStop>,
    /// Direction of a linear gradient in degrees (0 = left to right, 90 = top to bottom).
    pub angle_deg: Option<f32>,
    /// linear (default), radial, rectangular or path.
    pub kind: Option<GradientKind>,
}

/// One stop of a gradient.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GradientStop {
    /// Colour at this stop.
    pub color: Color,
    /// Where it sits, 0-100 (% of the way).
    pub position_pct: f32,
    /// Transparency at this stop, 0-100.
    pub transparency_pct: Option<f32>,
}

/// A shadow.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShadowSpec {
    /// false removes the shadow (default true).
    pub visible: Option<bool>,
    /// Shadow colour (default black).
    pub color: Option<Color>,
    /// Blur radius, pt.
    pub blur_pt: Option<f32>,
    /// Offset to the right, pt (negative: left).
    pub offset_x_pt: Option<f32>,
    /// Offset down, pt (negative: up).
    pub offset_y_pt: Option<f32>,
    /// Transparency, 0-100.
    pub transparency_pct: Option<f32>,
    /// An inner shadow instead of an outer one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inner: bool,
}

/// A glow.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GlowSpec {
    /// Glow colour.
    pub color: Option<Color>,
    /// Glow radius, pt (0 removes the glow).
    pub radius_pt: f32,
    /// Transparency, 0-100.
    pub transparency_pct: Option<f32>,
}

/// The text frame of a shape or text box: margins, fit, anchor, direction, wrap, columns.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextFrameSpec {
    /// Inner margins [left, top, right, bottom], pt.
    pub margins_pt: Option<[f32; 4]>,
    /// none, shape_to_fit_text or shrink_text.
    pub autofit: Option<AutoFit>,
    /// Vertical position of the text: top, center (middle) or bottom.
    pub anchor: Option<VerticalAlign>,
    /// horizontal, vertical (竖排), upward, downward or stacked.
    pub orientation: Option<TextOrientation>,
    /// Wrap lines inside the shape.
    pub wrap: Option<bool>,
    /// Text columns, 1-16.
    #[schemars(range(min = 1, max = 16))]
    pub columns: Option<u8>,
}

/// A node of a diagram.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiagramNode {
    /// Unique key that edges refer to.
    pub key: String,
    /// Text shown in the node (default: the key).
    pub text: Option<String>,
    /// Shape name (default rounded_rectangle), e.g. oval, diamond, flowchart_decision.
    pub shape: Option<String>,
    /// Look of this node (over the diagram's style).
    pub style: Option<ShapeStyle>,
}

/// An edge of a diagram: a connector from one node to another.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiagramEdge {
    /// Key of the node it starts at.
    pub from: String,
    /// Key of the node it ends at.
    pub to: String,
    /// Text next to the connector.
    pub label: Option<String>,
    /// elbow (default), straight or curved.
    pub kind: Option<ConnectorKind>,
}

/// One SmartArt item: its text, or {text, level}.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum SmartArtItem {
    /// A top-level item.
    Text(String),
    /// An item at a level (1 = top).
    Node {
        /// Item text.
        text: String,
        /// 1 = top level, 2 = under the item before, … (at most one deeper than the item before).
        #[serde(default = "one_u8")]
        #[schemars(range(min = 1, max = 9))]
        level: u8,
    },
}

const fn one_u8() -> u8 {
    1
}

impl SmartArtItem {
    /// The item's text and level.
    pub fn parts(&self) -> (&str, u8) {
        match self {
            SmartArtItem::Text(t) => (t, 1),
            SmartArtItem::Node { text, level } => (text, *level),
        }
    }
}

/// What changes on the copy of a slide that Morph glides to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MorphChange {
    /// The shape (on the original slide; the copy keeps its name).
    pub shape: ShapeRef,
    /// New distance from the left edge, pt.
    pub left_pt: Option<f32>,
    /// New distance from the top edge, pt.
    pub top_pt: Option<f32>,
    /// New width, pt.
    pub width_pt: Option<f32>,
    /// New height, pt.
    pub height_pt: Option<f32>,
    /// New rotation, degrees.
    pub rotation_deg: Option<f32>,
    /// New look.
    pub style: Option<ShapeStyle>,
    /// New text.
    pub text: Option<String>,
    /// The shape leaves (it fades out during the Morph).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delete: bool,
}

/// A fill of one table cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CellFill {
    /// Row, 1-based.
    #[schemars(range(min = 1))]
    pub row: u32,
    /// Column, 1-based.
    #[schemars(range(min = 1))]
    pub col: u32,
    /// Fill colour.
    pub color: Color,
}

/// The twelve colours of a theme; only those given change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThemeColors {
    /// Text / background dark 1.
    pub dark1: Option<Color>,
    /// Text / background light 1.
    pub light1: Option<Color>,
    /// Text / background dark 2.
    pub dark2: Option<Color>,
    /// Text / background light 2.
    pub light2: Option<Color>,
    /// Accent 1 (the main colour of charts and SmartArt).
    pub accent1: Option<Color>,
    /// Accent 2.
    pub accent2: Option<Color>,
    /// Accent 3.
    pub accent3: Option<Color>,
    /// Accent 4.
    pub accent4: Option<Color>,
    /// Accent 5.
    pub accent5: Option<Color>,
    /// Accent 6.
    pub accent6: Option<Color>,
    /// Hyperlinks.
    pub hyperlink: Option<Color>,
    /// Visited hyperlinks.
    pub followed_hyperlink: Option<Color>,
}

impl ThemeColors {
    /// `(MsoThemeColorSchemeIndex, colour)` of every colour given.
    pub fn given(&self) -> Vec<(i32, Color)> {
        [
            self.dark1,
            self.light1,
            self.dark2,
            self.light2,
            self.accent1,
            self.accent2,
            self.accent3,
            self.accent4,
            self.accent5,
            self.accent6,
            self.hyperlink,
            self.followed_hyperlink,
        ]
        .into_iter()
        .zip(1..)
        .filter_map(|(c, i)| c.map(|c| (i, c)))
        .collect()
    }

    /// The names of the colours, in `MsoThemeColorSchemeIndex` order (1-based).
    pub const NAMES: [&'static str; 12] = [
        "dark1",
        "light1",
        "dark2",
        "light2",
        "accent1",
        "accent2",
        "accent3",
        "accent4",
        "accent5",
        "accent6",
        "hyperlink",
        "followed_hyperlink",
    ];
}

fn pct(field: &str, v: Option<f32>) -> Result<(), String> {
    match v {
        Some(x) if !x.is_finite() || !(0.0..=100.0).contains(&x) => {
            Err(format!("{field} {x} is out of range: 0-100"))
        }
        _ => Ok(()),
    }
}

fn pt(field: &str, v: Option<f32>, lo: f32, hi: f32) -> Result<(), String> {
    match v {
        Some(x) if !x.is_finite() || !(lo..=hi).contains(&x) => {
            Err(format!("{field} {x} is out of range: {lo}-{hi} pt"))
        }
        _ => Ok(()),
    }
}

fn finite(field: &str, v: Option<f32>) -> Result<(), String> {
    match v {
        Some(x) if !x.is_finite() => Err(format!("{field} must be a number")),
        _ => Ok(()),
    }
}

/// A picture path a fill or background may name: absolute, with a picture extension.
pub fn check_picture_path(field: &str, path: &str) -> Result<(), String> {
    let p = std::path::Path::new(path.trim());
    if path.trim().is_empty() {
        return Err(format!("{field} is empty; give the full path of a picture"));
    }
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "tif" | "tiff" | "emf" | "wmf" | "svg"
    ) {
        return Err(format!(
            "{field} “{path}” is not a picture file (png, jpg, gif, bmp, tif, emf, wmf, svg)"
        ));
    }
    Ok(())
}

impl ShapeStyle {
    /// Whether nothing is given.
    pub fn is_empty(&self) -> bool {
        self == &ShapeStyle::default()
    }

    /// Check the style on its own: one fill, ranges, gradient stops in order.
    pub fn validate(&self) -> Result<(), String> {
        let fills: Vec<&str> = [
            (self.fill.is_some(), "fill"),
            (self.gradient.is_some(), "gradient"),
            (self.picture.is_some(), "picture"),
            (self.no_fill, "no_fill"),
        ]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, n)| *n)
        .collect();
        if fills.len() > 1 {
            return Err(format!(
                "style: give one fill ({} set the same thing)",
                fills.join(" and ")
            ));
        }
        if self.no_line && (self.line.is_some() || self.line_width_pt.is_some() || self.dash.is_some()) {
            return Err("style: no_line contradicts line, line_width_pt and dash".into());
        }
        if let Some(g) = &self.gradient {
            g.validate()?;
        }
        if let Some(p) = &self.picture {
            check_picture_path("style picture", p)?;
        }
        pct("fill_transparency_pct", self.fill_transparency_pct)?;
        pct("line_transparency_pct", self.line_transparency_pct)?;
        pt("line_width_pt", self.line_width_pt, 0.0, 100.0)?;
        if let Some(s) = &self.shadow {
            pct("shadow transparency_pct", s.transparency_pct)?;
            pt("shadow blur_pt", s.blur_pt, 0.0, 200.0)?;
            finite("shadow offset_x_pt", s.offset_x_pt)?;
            finite("shadow offset_y_pt", s.offset_y_pt)?;
            if s.visible == Some(false)
                && (s.color.is_some()
                    || s.blur_pt.is_some()
                    || s.offset_x_pt.is_some()
                    || s.offset_y_pt.is_some()
                    || s.transparency_pct.is_some())
            {
                return Err("shadow visible false removes the shadow; leave its other fields out".into());
            }
        }
        if let Some(g) = &self.glow {
            pt("glow radius_pt", Some(g.radius_pt), 0.0, 150.0)?;
            pct("glow transparency_pct", g.transparency_pct)?;
        }
        pt("soft_edge_pt", self.soft_edge_pt, 0.0, 100.0)?;
        if let Some(r) = self.reflection
            && r > 9
        {
            return Err(format!("reflection {r} is out of range: 0 (none) to 9"));
        }
        pt("bevel_width_pt", self.bevel_width_pt, 0.0, 1584.0)?;
        pt("bevel_height_pt", self.bevel_height_pt, 0.0, 1584.0)?;
        pt("depth_pt", self.depth_pt, 0.0, 1584.0)?;
        if let Some(r) = self.rotation_3d_deg
            && r.iter().any(|x| !x.is_finite())
        {
            return Err("rotation_3d_deg must be three numbers [x, y, z]".into());
        }
        Ok(())
    }
}

impl Gradient {
    /// 2-10 stops, positions 0-100 and not going back.
    pub fn validate(&self) -> Result<(), String> {
        if !(2..=10).contains(&self.stops.len()) {
            return Err(format!("gradient: {} stops; give 2 to 10", self.stops.len()));
        }
        let mut last = -1.0f32;
        for (i, s) in self.stops.iter().enumerate() {
            pct("gradient position_pct", Some(s.position_pct))?;
            pct("gradient transparency_pct", s.transparency_pct)?;
            if s.position_pct < last {
                return Err(format!(
                    "gradient stop {}: position_pct {} comes before the stop ahead of it ({last}); list the stops in order",
                    i + 1,
                    s.position_pct
                ));
            }
            last = s.position_pct;
        }
        finite("gradient angle_deg", self.angle_deg)?;
        if self.angle_deg.is_some() && self.kind.is_some_and(|k| k != GradientKind::Linear) {
            return Err("gradient angle_deg applies to a linear gradient only".into());
        }
        Ok(())
    }
}

impl TextFrameSpec {
    /// Ranges and the anchors PowerPoint has.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(m) = self.margins_pt
            && m.iter().any(|x| !x.is_finite() || !(0.0..=1000.0).contains(x))
        {
            return Err("text_frame margins_pt: four numbers 0-1000 pt [left, top, right, bottom]".into());
        }
        if self.anchor == Some(VerticalAlign::Justify) {
            return Err("text_frame anchor: top, center or bottom (PowerPoint has no justify)".into());
        }
        if let Some(c) = self.columns
            && !(1..=16).contains(&c)
        {
            return Err(format!("text_frame columns {c} is out of range: 1-16"));
        }
        Ok(())
    }
}

/// A shape name (or text) given as the empty string is refused.
fn non_empty(field: &str, v: Option<&str>) -> Result<(), String> {
    if v.is_some_and(|s| s.trim().is_empty()) {
        return Err(format!("{field} is empty; leave it out or give a value"));
    }
    Ok(())
}

/// A shape name a batch may give a new shape: 1-255 characters.
pub fn check_shape_name(field: &str, name: Option<&str>) -> Result<(), String> {
    non_empty(field, name)?;
    if let Some(n) = name
        && n.chars().count() > 255
    {
        return Err(format!("{field}: at most 255 characters"));
    }
    Ok(())
}

/// Geometry in points: left/top may be negative (off the slide's edge) but finite; sizes positive.
pub fn check_box(
    left: Option<f32>,
    top: Option<f32>,
    width: Option<f32>,
    height: Option<f32>,
) -> Result<(), String> {
    for (field, v) in [("left_pt", left), ("top_pt", top)] {
        if let Some(x) = v
            && (!x.is_finite() || x.abs() > 2.0 * SLIDE_MAX_PT)
        {
            return Err(format!(
                "{field} {x} is out of range (±{} pt)",
                2.0 * SLIDE_MAX_PT
            ));
        }
    }
    for (field, v) in [("width_pt", width), ("height_pt", height)] {
        if let Some(x) = v
            && (!x.is_finite() || x < 0.0 || x > 2.0 * SLIDE_MAX_PT)
        {
            return Err(format!(
                "{field} {x} is out of range: 0-{} pt",
                2.0 * SLIDE_MAX_PT
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Paths: freeforms and custom motion paths
// ---------------------------------------------------------------------------

/// One drawing step of a path, in points from the slide's top-left (a freeform) or from the
/// shape's centre (a motion path).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathStep {
    /// Start a figure at (x, y).
    Move(f32, f32),
    /// A straight line to (x, y).
    Line(f32, f32),
    /// A cubic Bézier curve through two control points to (x, y).
    Curve([f32; 2], [f32; 2], [f32; 2]),
    /// Close the figure (back to its start).
    Close,
}

/// Read an SVG-like path: `M x y`, `L x y`, `C x1 y1 x2 y2 x y`, `Z` (absolute coordinates,
/// commas or spaces between numbers, several pairs after one `L` or `C`). One figure: a second `M`
/// is refused (draw two freeforms). At most [`MAX_PATH_NODES`] nodes.
pub fn parse_path(path: &str) -> Result<Vec<PathStep>, String> {
    let mut tokens = Vec::new();
    let mut number = String::new();
    let flush = |number: &mut String, tokens: &mut Vec<String>| {
        if !number.is_empty() {
            tokens.push(std::mem::take(number));
        }
    };
    for c in path.chars() {
        match c {
            'M' | 'm' | 'L' | 'l' | 'C' | 'c' | 'Z' | 'z' => {
                flush(&mut number, &mut tokens);
                tokens.push(c.to_ascii_uppercase().to_string());
            }
            ' ' | ',' | '\t' | '\n' | '\r' => flush(&mut number, &mut tokens),
            '-' if !number.is_empty() && !number.ends_with(['e', 'E']) => {
                flush(&mut number, &mut tokens);
                number.push(c);
            }
            c if c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E') => number.push(c),
            other => {
                return Err(format!(
                    "path: “{other}” is not part of the path language (M, L, C, Z and numbers)"
                ));
            }
        }
    }
    flush(&mut number, &mut tokens);
    let mut steps = Vec::new();
    let mut command: Option<char> = None;
    let mut i = 0usize;
    let num = |tokens: &[String], i: usize| -> Result<f32, String> {
        let t = tokens
            .get(i)
            .ok_or_else(|| "path: a command is missing its numbers".to_owned())?;
        let v: f32 = t.parse().map_err(|_| format!("path: “{t}” is not a number"))?;
        if !v.is_finite() || v.abs() > 4.0 * SLIDE_MAX_PT {
            return Err(format!("path: {t} is out of range"));
        }
        Ok(v)
    };
    while i < tokens.len() {
        let t = &tokens[i];
        let letter = t
            .chars()
            .next()
            .filter(|c| c.is_ascii_alphabetic() && t.len() == 1);
        if let Some(c) = letter {
            command = Some(c);
            i += 1;
            if c == 'Z' {
                steps.push(PathStep::Close);
                command = None;
            }
            continue;
        }
        match command {
            Some('M') => {
                if steps.iter().any(|s| matches!(s, PathStep::Move(..))) {
                    return Err("path: one figure per freeform; draw a second freeform for another M".into());
                }
                steps.push(PathStep::Move(num(&tokens, i)?, num(&tokens, i + 1)?));
                i += 2;
                // Further pairs after M are lines, as in SVG.
                command = Some('L');
            }
            Some('L') => {
                steps.push(PathStep::Line(num(&tokens, i)?, num(&tokens, i + 1)?));
                i += 2;
            }
            Some('C') => {
                let mut p = [0f32; 6];
                for (k, slot) in p.iter_mut().enumerate() {
                    *slot = num(&tokens, i + k)?;
                }
                steps.push(PathStep::Curve([p[0], p[1]], [p[2], p[3]], [p[4], p[5]]));
                i += 6;
            }
            _ => return Err(format!("path: “{t}” comes before any M, L or C")),
        }
        if steps.len() > MAX_PATH_NODES {
            return Err(format!("path: more than {MAX_PATH_NODES} nodes; simplify it"));
        }
    }
    match steps.first() {
        Some(PathStep::Move(..)) => {}
        _ => return Err("path: start with M x y".into()),
    }
    if steps.iter().filter(|s| !matches!(s, PathStep::Close)).count() < 2 {
        return Err("path: give at least two points (M and an L or C)".into());
    }
    Ok(steps)
}

/// The steps of a polygon through `points` (closed when `closed`).
pub fn polygon(points: &[[f32; 2]], closed: bool) -> Result<Vec<PathStep>, String> {
    if points.len() < 2 {
        return Err("points_pt: give at least two points".into());
    }
    if points.len() > MAX_PATH_NODES {
        return Err(format!("points_pt: more than {MAX_PATH_NODES} points"));
    }
    if points.iter().flatten().any(|v| !v.is_finite()) {
        return Err("points_pt: every point is two numbers [x, y]".into());
    }
    let mut steps = vec![PathStep::Move(points[0][0], points[0][1])];
    steps.extend(points[1..].iter().map(|p| PathStep::Line(p[0], p[1])));
    if closed {
        steps.push(PathStep::Close);
    }
    Ok(steps)
}

/// A custom motion path as PowerPoint's `MotionEffect.Path` (VML: `M 0 0 L x y … E`, in
/// fractions of the slide's width and height): `points` are offsets in points from where the
/// shape starts; the first one is the start itself unless it is not [0, 0].
pub fn motion_path_vml(points: &[[f32; 2]], slide_w: f32, slide_h: f32) -> Result<String, String> {
    if points.is_empty() {
        return Err(
            "custom_path needs path_pt: offsets in pt from the shape's place, e.g. [[0,0],[200,-80],[400,0]]"
                .into(),
        );
    }
    if points.len() > MAX_PATH_NODES {
        return Err(format!("path_pt: more than {MAX_PATH_NODES} points"));
    }
    if points.iter().flatten().any(|v| !v.is_finite()) {
        return Err("path_pt: every point is two numbers [x, y]".into());
    }
    if slide_w <= 0.0 || slide_h <= 0.0 {
        return Err("the slide has no size".into());
    }
    let mut out = String::from("M 0 0");
    let start = usize::from(points[0] == [0.0, 0.0]);
    if points.len() - start == 0 {
        return Err("path_pt: give at least one point besides the start [0,0]".into());
    }
    for p in &points[start..] {
        out.push_str(&format!(" L {:.5} {:.5}", p[0] / slide_w, p[1] / slide_h));
    }
    out.push_str(" E");
    Ok(out)
}

// ---------------------------------------------------------------------------
// Checking the PowerPoint operations
// ---------------------------------------------------------------------------

/// Check a PowerPoint operation as far as it can be checked without the presentation.
#[allow(clippy::too_many_lines)] // one arm per operation
pub fn validate(op: &EditOp) -> Result<(), String> {
    match op {
        EditOp::AddTextBox {
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            name,
            style,
            text_frame,
            ..
        } => {
            check_box(Some(*left_pt), Some(*top_pt), Some(*width_pt), Some(*height_pt))?;
            check_shape_name("add_text_box name", name.as_deref())?;
            style.as_ref().map_or(Ok(()), ShapeStyle::validate)?;
            text_frame.as_ref().map_or(Ok(()), TextFrameSpec::validate)
        }
        EditOp::AddShape {
            shape,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            fill,
            name,
            style,
            text_frame,
            rotation_deg,
            adjustments,
            ..
        } => {
            if shape.trim().is_empty() {
                return Err("add_shape shape is empty; give a shape name such as rectangle".into());
            }
            check_box(Some(*left_pt), Some(*top_pt), Some(*width_pt), Some(*height_pt))?;
            check_shape_name("add_shape name", name.as_deref())?;
            if let Some(s) = style {
                s.validate()?;
                if fill.is_some()
                    && (s.fill.is_some() || s.gradient.is_some() || s.picture.is_some() || s.no_fill)
                {
                    return Err("add_shape: give fill or style's fill, not both".into());
                }
            }
            text_frame.as_ref().map_or(Ok(()), TextFrameSpec::validate)?;
            finite("rotation_deg", *rotation_deg)?;
            check_adjustments(adjustments)
        }
        EditOp::FormatShape {
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            rotation_deg,
            name,
            style,
            text_frame,
            adjustments,
            text,
            shape_type,
            flip,
            lock_aspect,
            visible,
            ..
        } => {
            check_box(*left_pt, *top_pt, *width_pt, *height_pt)?;
            finite("rotation_deg", *rotation_deg)?;
            check_shape_name("format_shape name", name.as_deref())?;
            non_empty("format_shape shape_type", shape_type.as_deref())?;
            style.as_ref().map_or(Ok(()), ShapeStyle::validate)?;
            text_frame.as_ref().map_or(Ok(()), TextFrameSpec::validate)?;
            check_adjustments(adjustments)?;
            let anything = left_pt.is_some()
                || top_pt.is_some()
                || width_pt.is_some()
                || height_pt.is_some()
                || rotation_deg.is_some()
                || flip.is_some()
                || lock_aspect.is_some()
                || name.is_some()
                || visible.is_some()
                || text.is_some()
                || shape_type.is_some()
                || style.as_ref().is_some_and(|s| !s.is_empty())
                || text_frame.is_some()
                || !adjustments.is_empty();
            if !anything {
                return Err("format_shape changes nothing; give at least one field".into());
            }
            Ok(())
        }
        EditOp::AddConnector {
            from,
            to,
            style,
            name,
            ..
        } => {
            if from == to {
                return Err("add_connector: from and to are the same shape".into());
            }
            check_shape_name("add_connector name", name.as_deref())?;
            style.as_ref().map_or(Ok(()), ShapeStyle::validate)
        }
        EditOp::DrawDiagram {
            nodes,
            edges,
            area,
            node_width_pt,
            node_height_pt,
            style,
            name,
            ..
        } => {
            check_diagram(nodes, edges)?;
            if let Some([l, t, w, h]) = area {
                check_box(Some(*l), Some(*t), Some(*w), Some(*h))?;
                if *w < 10.0 || *h < 10.0 {
                    return Err("draw_diagram area: width and height of at least 10 pt".into());
                }
            }
            pt("node_width_pt", *node_width_pt, 10.0, SLIDE_MAX_PT)?;
            pt("node_height_pt", *node_height_pt, 10.0, SLIDE_MAX_PT)?;
            check_shape_name("draw_diagram name", name.as_deref())?;
            style.as_ref().map_or(Ok(()), ShapeStyle::validate)?;
            for n in nodes {
                n.style.as_ref().map_or(Ok(()), ShapeStyle::validate)?;
                non_empty("node shape", n.shape.as_deref())?;
            }
            Ok(())
        }
        EditOp::ArrangeShapes {
            shapes,
            action,
            align,
            direction,
            merge,
            name,
            ..
        } => {
            check_shape_name("arrange_shapes name", name.as_deref())?;
            let need = match action {
                ArrangeAction::Ungroup
                | ArrangeAction::BringToFront
                | ArrangeAction::SendToBack
                | ArrangeAction::BringForward
                | ArrangeAction::SendBackward => 1,
                ArrangeAction::Align => 1,
                ArrangeAction::Group | ArrangeAction::Merge => 2,
                ArrangeAction::Distribute => 3,
            };
            if shapes.len() < need {
                return Err(format!(
                    "arrange_shapes {action}: give at least {need} shape{}",
                    if need == 1 { "" } else { "s" }
                ));
            }
            if *action == ArrangeAction::Ungroup && shapes.len() != 1 {
                return Err("arrange_shapes ungroup: one group at a time".into());
            }
            if (*action == ArrangeAction::Align) != align.is_some() {
                return Err("arrange_shapes: align (left, center, right, top, middle, bottom) goes with action align, and only with it".into());
            }
            if (*action == ArrangeAction::Distribute) != direction.is_some() {
                return Err("arrange_shapes: direction (horizontal, vertical) goes with action distribute, and only with it".into());
            }
            if (*action == ArrangeAction::Merge) != merge.is_some() {
                return Err("arrange_shapes: merge (union, combine, intersect, subtract, fragment) goes with action merge, and only with it".into());
            }
            if name.is_some() && !matches!(action, ArrangeAction::Group | ArrangeAction::Merge) {
                return Err(
                    "arrange_shapes name names a new group or merged shape; leave it out for this action"
                        .into(),
                );
            }
            Ok(())
        }
        EditOp::AddFreeform {
            path,
            points_pt,
            style,
            name,
            ..
        } => {
            match (path, points_pt.is_empty()) {
                (Some(p), true) => parse_path(p).map(|_| ())?,
                (None, false) => polygon(points_pt, true).map(|_| ())?,
                _ => return Err("add_freeform: give path or points_pt (one of them)".into()),
            }
            check_shape_name("add_freeform name", name.as_deref())?;
            style.as_ref().map_or(Ok(()), ShapeStyle::validate)
        }
        EditOp::AddSmartArt {
            layout,
            items,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            name,
            ..
        } => {
            if layout.trim().is_empty() {
                return Err(format!(
                    "add_smart_art layout is empty; use {}",
                    crate::vocab::SMART_ART_LAYOUTS
                ));
            }
            check_box(*left_pt, *top_pt, *width_pt, *height_pt)?;
            check_shape_name("add_smart_art name", name.as_deref())?;
            check_smart_art_items(items)
        }
        EditOp::AddChart {
            data,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            name,
            chart_type,
            ..
        } => {
            check_box(*left_pt, *top_pt, *width_pt, *height_pt)?;
            check_shape_name("add_chart name", name.as_deref())?;
            if *chart_type == crate::vocab::ChartType::Combo {
                return Err(
                    "add_chart: build a combo chart with format_series chart_type after adding it".into(),
                );
            }
            check_chart_data(data)
        }
        EditOp::SetBackground {
            slides,
            all,
            color,
            gradient,
            picture,
            transparency_pct,
            follow_master,
        } => {
            if slides.is_empty() != *all {
                return Err("set_background: give slides or all true (one of them)".into());
            }
            if slides.contains(&0) {
                return Err("set_background slides: slides count from 1".into());
            }
            let looks = [
                color.is_some(),
                gradient.is_some(),
                picture.is_some(),
                *follow_master == Some(true),
            ];
            if looks.iter().filter(|x| **x).count() != 1 {
                return Err(
                    "set_background: give one of color, gradient, picture or follow_master true".into(),
                );
            }
            if *follow_master == Some(false) {
                return Err("set_background follow_master false: give the background instead (color, gradient or picture)".into());
            }
            if *all && *follow_master == Some(true) {
                return Err("set_background: all slides follow the slide master once their own backgrounds are removed; give slides".into());
            }
            if let Some(g) = gradient {
                g.validate()?;
            }
            if let Some(p) = picture {
                check_picture_path("set_background picture", p)?;
            }
            pct("transparency_pct", *transparency_pct)
        }
        EditOp::MorphTo {
            changes, duration_s, ..
        } => {
            if changes.is_empty() {
                return Err(
                    "morph_to: give at least one change (a shape that moves, resizes, recolours or leaves)"
                        .into(),
                );
            }
            for c in changes {
                check_box(c.left_pt, c.top_pt, c.width_pt, c.height_pt)?;
                finite("rotation_deg", c.rotation_deg)?;
                c.style.as_ref().map_or(Ok(()), ShapeStyle::validate)?;
                if c.delete
                    && (c.left_pt.is_some()
                        || c.top_pt.is_some()
                        || c.width_pt.is_some()
                        || c.height_pt.is_some()
                        || c.rotation_deg.is_some()
                        || c.style.is_some()
                        || c.text.is_some())
                {
                    return Err("morph_to: a shape that is deleted takes no other change".into());
                }
            }
            check_duration(*duration_s)
        }
        EditOp::MoveAnimation { from, to, .. } => {
            if *from == 0 || *to == 0 {
                return Err("move_animation: animations count from 1 (as the slide read lists them)".into());
            }
            Ok(())
        }
        EditOp::ClearAnimations { index: Some(0), .. } => {
            Err("clear_animations index 0: animations count from 1".into())
        }
        EditOp::AddAnimation {
            effect,
            kind,
            trigger,
            trigger_shape,
            delay_s,
            duration_s,
            by,
            repeat,
            until_next_click,
            amount,
            path_pt,
            after,
            after_color,
            ..
        } => {
            let class = effect.class();
            match (kind, class) {
                (Some(AnimKind::Exit | AnimKind::Entrance), AnimClass::Emphasis) => {
                    return Err(format!(
                        "add_animation: {effect} is an emphasis effect; leave kind out or write emphasis"
                    ));
                }
                (Some(AnimKind::Emphasis), AnimClass::EntranceExit) => {
                    return Err(format!(
                        "add_animation: {effect} is an entrance/exit effect; emphasis effects are spin, grow_shrink, transparency, teeter, pulse …"
                    ));
                }
                (Some(k), AnimClass::Path) if *k != AnimKind::Path => {
                    return Err(format!(
                        "add_animation: {effect} is a motion path; leave kind out or write path"
                    ));
                }
                (Some(AnimKind::Path), c) if c != AnimClass::Path => {
                    return Err(format!(
                        "add_animation kind path: use a path_* effect or custom_path (not {effect})"
                    ));
                }
                _ => {}
            }
            if (*effect == AnimEffect::CustomPath) == path_pt.is_empty() {
                return Err(
                    "add_animation: path_pt goes with effect custom_path, and custom_path needs path_pt"
                        .into(),
                );
            }
            if (*trigger == Some(AnimTrigger::OnShapeClick)) != trigger_shape.is_some() {
                return Err("add_animation: trigger on_shape_click needs trigger_shape (the shape clicked), and trigger_shape needs that trigger".into());
            }
            if let Some(d) = delay_s
                && (!d.is_finite() || !(0.0..=60.0).contains(d))
            {
                return Err(format!("delay_s must be between 0 and 60 seconds, got {d}"));
            }
            check_duration(*duration_s)?;
            if let Some(r) = repeat
                && (!r.is_finite() || *r <= 0.0 || *r > 1000.0)
            {
                return Err(format!("repeat {r}: more than 0 and at most 1000 times"));
            }
            if *until_next_click && repeat.is_some() {
                return Err(
                    "add_animation: repeat and until_next_click contradict each other; give one".into(),
                );
            }
            if let Some(a) = amount
                && !a.is_finite()
            {
                return Err("amount must be a number".into());
            }
            if amount.is_some()
                && !matches!(
                    effect,
                    AnimEffect::Spin
                        | AnimEffect::GrowShrink
                        | AnimEffect::Transparency
                        | AnimEffect::ChangeFontSize
                )
            {
                return Err("amount applies to spin (degrees), grow_shrink and change_font_size (percent) and transparency (percent)".into());
            }
            if matches!(
                by,
                Some(AnimBy::Series | AnimBy::Category | AnimBy::SeriesElement | AnimBy::CategoryElement)
            ) && class == AnimClass::Path
            {
                return Err("add_animation: a chart is built up by series or category with an entrance or emphasis effect, not a motion path".into());
            }
            if after_color.is_some() && *after != Some(crate::vocab::AfterEffect::Dim) {
                return Err("after_color goes with after dim".into());
            }
            Ok(())
        }
        EditOp::SetTransition {
            slide,
            all,
            duration_s,
            advance_after_s,
            ..
        } => {
            if slide.is_some() == *all {
                return Err("set_transition: give slide or all true (one of them)".into());
            }
            if *slide == Some(0) {
                return Err("set_transition slide 0: slides count from 1".into());
            }
            check_duration(*duration_s)?;
            if let Some(a) = advance_after_s
                && (!a.is_finite() || *a <= 0.0 || *a > 3600.0)
            {
                return Err(format!(
                    "advance_after_s must be between 0 and 3600 seconds, got {a}"
                ));
            }
            Ok(())
        }
        EditOp::ApplyDesign {
            theme_path,
            font,
            theme_colors,
            heading_font,
            body_font,
        } => {
            non_empty("apply_design font", font.as_deref())?;
            non_empty("apply_design heading_font", heading_font.as_deref())?;
            non_empty("apply_design body_font", body_font.as_deref())?;
            if theme_path.is_none()
                && font.is_none()
                && heading_font.is_none()
                && body_font.is_none()
                && theme_colors.as_ref().is_none_or(|c| c.given().is_empty())
            {
                return Err("apply_design changes nothing; give theme_path, font, heading_font, body_font or theme_colors".into());
            }
            if font.is_some() && (heading_font.is_some() || body_font.is_some()) {
                return Err(
                    "apply_design: font sets every text; give it or heading_font/body_font, not both".into(),
                );
            }
            Ok(())
        }
        EditOp::PageSetup {
            width_pt,
            height_pt,
            paper,
            ..
        } => {
            if width_pt.is_some() != height_pt.is_some() {
                return Err("page_setup: give width_pt and height_pt together".into());
            }
            if width_pt.is_some() && paper.is_some() {
                return Err("page_setup: give paper or width_pt/height_pt, not both".into());
            }
            for (field, v) in [("width_pt", width_pt), ("height_pt", height_pt)] {
                if let Some(x) = v
                    && (!x.is_finite() || !(SLIDE_MIN_PT..=SLIDE_MAX_PT).contains(x))
                {
                    return Err(format!(
                        "page_setup {field} {x} is out of range: {SLIDE_MIN_PT}-{SLIDE_MAX_PT} pt (1-56 inches)"
                    ));
                }
            }
            Ok(())
        }
        EditOp::InsertImage {
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            crop_pt,
            name,
            ..
        } => {
            check_box(*left_pt, *top_pt, *width_pt, *height_pt)?;
            check_shape_name("insert_image name", name.as_deref())?;
            if let Some(c) = crop_pt
                && c.iter().any(|x| !x.is_finite() || *x < 0.0)
            {
                return Err(
                    "insert_image crop_pt: four numbers of 0 or more [left, top, right, bottom]".into(),
                );
            }
            Ok(())
        }
        EditOp::InsertTable {
            rows,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            col_widths_pt,
            merges,
            cell_fills,
            name,
            ..
        } => {
            check_box(*left_pt, *top_pt, *width_pt, *height_pt)?;
            check_shape_name("insert_table name", name.as_deref())?;
            let n_rows = u32::try_from(rows.len()).unwrap_or(u32::MAX);
            let n_cols = u32::try_from(rows.iter().map(Vec::len).max().unwrap_or(0)).unwrap_or(u32::MAX);
            if !col_widths_pt.is_empty() && u32::try_from(col_widths_pt.len()).unwrap_or(u32::MAX) != n_cols {
                return Err(format!(
                    "insert_table col_widths_pt: {} widths for {n_cols} columns",
                    col_widths_pt.len()
                ));
            }
            if col_widths_pt.iter().any(|w| !w.is_finite() || *w <= 0.0) {
                return Err("insert_table col_widths_pt: widths are positive points".into());
            }
            for m in merges {
                let [r1, c1, r2, c2] = *m;
                if r1 == 0
                    || c1 == 0
                    || r2 < r1
                    || c2 < c1
                    || r2 > n_rows
                    || c2 > n_cols
                    || (r1 == r2 && c1 == c2)
                {
                    return Err(format!(
                        "insert_table merges [{r1},{c1},{r2},{c2}]: [first row, first column, last row, last column] inside the {n_rows}x{n_cols} table, more than one cell"
                    ));
                }
            }
            for f in cell_fills {
                if f.row == 0 || f.col == 0 || f.row > n_rows || f.col > n_cols {
                    return Err(format!(
                        "insert_table cell_fills [{}, {}]: outside the {n_rows}x{n_cols} table",
                        f.row, f.col
                    ));
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Fields of a shared operation (`insert_table`, `insert_image`, `page_setup`) that only
/// PowerPoint reads, given in this call: Word refuses them rather than dropping them unseen.
pub fn slide_only_fields(op: &EditOp) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut flag = |on: bool, name: &'static str| {
        if on {
            out.push(name);
        }
    };
    match op {
        EditOp::InsertTable {
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            col_widths_pt,
            merges,
            cell_fills,
            name,
            ..
        } => {
            flag(left_pt.is_some(), "left_pt");
            flag(top_pt.is_some(), "top_pt");
            flag(width_pt.is_some(), "width_pt");
            flag(height_pt.is_some(), "height_pt");
            flag(!col_widths_pt.is_empty(), "col_widths_pt");
            flag(!merges.is_empty(), "merges");
            flag(!cell_fills.is_empty(), "cell_fills");
            flag(name.is_some(), "name");
        }
        EditOp::InsertImage {
            left_pt,
            top_pt,
            height_pt,
            crop_pt,
            name,
            ..
        } => {
            flag(left_pt.is_some(), "left_pt");
            flag(top_pt.is_some(), "top_pt");
            flag(height_pt.is_some(), "height_pt");
            flag(crop_pt.is_some(), "crop_pt");
            flag(name.is_some(), "name");
        }
        EditOp::PageSetup {
            width_pt, height_pt, ..
        } => {
            flag(width_pt.is_some(), "width_pt");
            flag(height_pt.is_some(), "height_pt");
        }
        _ => {}
    }
    out
}

fn check_duration(duration_s: Option<f32>) -> Result<(), String> {
    match duration_s {
        Some(d) if !d.is_finite() || d <= 0.0 || d > 60.0 => {
            Err(format!("duration_s must be between 0 and 60 seconds, got {d}"))
        }
        _ => Ok(()),
    }
}

fn check_adjustments(adjustments: &[f32]) -> Result<(), String> {
    if adjustments.len() > 8 {
        return Err("adjustments: at most 8 values".into());
    }
    if adjustments.iter().any(|v| !v.is_finite()) {
        return Err("adjustments: numbers (fractions of the shape's size, usually 0-1)".into());
    }
    Ok(())
}

/// Keys unique and not empty, edges between known keys, at most [`MAX_DIAGRAM_NODES`] nodes.
pub fn check_diagram(nodes: &[DiagramNode], edges: &[DiagramEdge]) -> Result<(), String> {
    if nodes.is_empty() {
        return Err("draw_diagram: give at least one node".into());
    }
    if nodes.len() > MAX_DIAGRAM_NODES {
        return Err(format!(
            "draw_diagram: {} nodes; at most {MAX_DIAGRAM_NODES} in one call",
            nodes.len()
        ));
    }
    for (i, n) in nodes.iter().enumerate() {
        if n.key.trim().is_empty() || nodes[..i].iter().any(|m| m.key == n.key) {
            return Err(format!(
                "draw_diagram: node key “{}” is empty or used twice",
                n.key
            ));
        }
    }
    for e in edges {
        for end in [&e.from, &e.to] {
            if !nodes.iter().any(|n| &n.key == end) {
                return Err(format!(
                    "draw_diagram: an edge refers to the unknown node “{end}”; the keys are {}",
                    nodes
                        .iter()
                        .map(|n| n.key.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        if e.from == e.to {
            return Err(format!("draw_diagram: the edge from “{}” to itself", e.from));
        }
    }
    Ok(())
}

/// At least one item, the first at level 1, each at most one level deeper than the one before.
pub fn check_smart_art_items(items: &[SmartArtItem]) -> Result<(), String> {
    if items.is_empty() {
        return Err("add_smart_art: give at least one item".into());
    }
    if items.len() > 100 {
        return Err("add_smart_art: at most 100 items".into());
    }
    let mut previous = 0u8;
    for (i, item) in items.iter().enumerate() {
        let (text, level) = item.parts();
        if text.trim().is_empty() {
            return Err(format!("add_smart_art item {}: empty text", i + 1));
        }
        if level == 0 || level > 9 {
            return Err(format!(
                "add_smart_art item {}: level {level} is out of range: 1-9",
                i + 1
            ));
        }
        if level > previous + 1 {
            return Err(format!(
                "add_smart_art item {} (“{text}”): level {level} jumps more than one level below the item before (level {previous})",
                i + 1
            ));
        }
        previous = level;
    }
    Ok(())
}

/// A chart's data: a header row (an empty first cell, then the series names) and one row per
/// category (its name, then a number per series).
pub fn check_chart_data(data: &[Vec<serde_json::Value>]) -> Result<(), String> {
    if data.len() < 2 {
        return Err("add_chart data: a header row (\"\", series names …) and at least one row of a category and its numbers".into());
    }
    let width = data[0].len();
    if width < 2 {
        return Err(
            "add_chart data: the header row has the category column and at least one series name".into(),
        );
    }
    if data.len() > 1000 || width > 100 {
        return Err("add_chart data: at most 1000 rows and 100 columns".into());
    }
    for (c, name) in data[0].iter().enumerate().skip(1) {
        if !(name.is_string() || name.is_number()) || name.as_str().is_some_and(|s| s.trim().is_empty()) {
            return Err(format!("add_chart data: series name {c} (row 1) is empty"));
        }
    }
    for (r, row) in data.iter().enumerate().skip(1) {
        if row.len() != width {
            return Err(format!(
                "add_chart data row {}: {} cells; every row has {width} (a category and a number per series)",
                r + 1,
                row.len()
            ));
        }
        for (c, cell) in row.iter().enumerate().skip(1) {
            if !(cell.is_number() || cell.is_null()) {
                return Err(format!(
                    "add_chart data row {}, column {}: {cell} is not a number",
                    r + 1,
                    c + 1
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(v: serde_json::Value) -> EditOp {
        serde_json::from_value(v).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn a_style_takes_one_fill_and_checks_its_ranges() {
        let s: ShapeStyle = serde_json::from_value(serde_json::json!({
            "gradient": { "stops": [{ "color": "#5B9BD5", "position_pct": 0 }, { "color": "深蓝", "position_pct": 100, "transparency_pct": 20 }], "angle_deg": 45 },
            "line": "white", "line_width_pt": 1.5, "dash": "dash",
            "shadow": { "blur_pt": 8, "offset_y_pt": 4, "transparency_pct": 60 },
            "glow": { "color": "orange", "radius_pt": 6 },
            "bevel": "circle", "bevel_width_pt": 6, "depth_pt": 12, "rotation_3d_deg": [20, 10, 0], "material": "metal"
        }))
        .unwrap();
        assert_eq!(s.validate(), Ok(()));
        let two = ShapeStyle {
            fill: Some(Color::from_rgb(1, 2, 3)),
            no_fill: true,
            ..ShapeStyle::default()
        };
        assert!(two.validate().unwrap_err().contains("one fill"));
        let backwards = Gradient {
            stops: vec![
                GradientStop {
                    color: Color::from_rgb(0, 0, 0),
                    position_pct: 60.0,
                    transparency_pct: None,
                },
                GradientStop {
                    color: Color::from_rgb(9, 9, 9),
                    position_pct: 10.0,
                    transparency_pct: None,
                },
            ],
            angle_deg: None,
            kind: None,
        };
        assert!(backwards.validate().unwrap_err().contains("in order"));
        let one = Gradient {
            stops: backwards.stops[..1].to_vec(),
            ..backwards.clone()
        };
        assert!(one.validate().unwrap_err().contains("2 to 10"));
        let t = ShapeStyle {
            fill_transparency_pct: Some(130.0),
            ..ShapeStyle::default()
        };
        assert!(t.validate().unwrap_err().contains("0-100"));
        let e = serde_json::from_value::<ShapeStyle>(serde_json::json!({ "dash": "wiggly" })).unwrap_err();
        assert!(e.to_string().contains("long_dash"), "the dashes are listed: {e}");
        let e = serde_json::from_value::<ShapeStyle>(serde_json::json!({ "colour": "red" })).unwrap_err();
        assert!(e.to_string().contains("unknown field `colour`"), "{e}");
        let pic = ShapeStyle {
            picture: Some("C:\\x\\notes.txt".into()),
            ..ShapeStyle::default()
        };
        assert!(pic.validate().unwrap_err().contains("not a picture"));
    }

    #[test]
    fn paths_parse_lines_curves_and_close_and_refuse_garbage() {
        let steps = parse_path("M 100 100 L 200 100 L 150,180 Z").unwrap();
        assert_eq!(
            steps,
            vec![
                PathStep::Move(100.0, 100.0),
                PathStep::Line(200.0, 100.0),
                PathStep::Line(150.0, 180.0),
                PathStep::Close
            ]
        );
        let curve = parse_path("M0 0 C 10 -20 30 -20 40 0 L 40 40").unwrap();
        assert!(matches!(
            curve[1],
            PathStep::Curve([10.0, -20.0], [30.0, -20.0], [40.0, 0.0])
        ));
        assert_eq!(
            parse_path("M 0 0 10 10 20 0").unwrap().len(),
            3,
            "pairs after M are lines"
        );
        for (bad, why) in [
            ("L 1 1", "start with M"),
            ("M 1 1", "at least two points"),
            ("M 1 1 L 2 x", "not part of the path"),
            ("M 1 1 L 2", "missing its numbers"),
            ("M 0 0 L 1 1 M 5 5 L 6 6", "one figure"),
            ("M 0 0 L 1e9 1", "out of range"),
        ] {
            let e = parse_path(bad).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
        let many = format!("M 0 0 {}", "L 1 1 ".repeat(MAX_PATH_NODES + 1));
        assert!(parse_path(&many).unwrap_err().contains("more than"));
        assert_eq!(
            polygon(&[[0.0, 0.0], [10.0, 0.0], [5.0, 8.0]], true)
                .unwrap()
                .len(),
            4
        );
        assert!(polygon(&[[0.0, 0.0]], true).is_err());
    }

    #[test]
    fn a_custom_motion_path_becomes_vml_in_fractions_of_the_slide() {
        let vml = motion_path_vml(&[[0.0, 0.0], [480.0, -54.0], [960.0, 0.0]], 960.0, 540.0).unwrap();
        assert_eq!(vml, "M 0 0 L 0.50000 -0.10000 L 1.00000 0.00000 E");
        let vml = motion_path_vml(&[[96.0, 0.0]], 960.0, 540.0).unwrap();
        assert_eq!(
            vml, "M 0 0 L 0.10000 0.00000 E",
            "a first point other than [0,0] is a step"
        );
        assert!(motion_path_vml(&[], 960.0, 540.0).is_err());
        assert!(motion_path_vml(&[[0.0, 0.0]], 960.0, 540.0).is_err());
    }

    #[test]
    fn animations_check_kinds_paths_triggers_and_timing() {
        let ok = [
            serde_json::json!({ "op": "add_animation", "slide": 1, "shape": "Hero", "effect": "fly_in", "direction": "left" }),
            serde_json::json!({ "op": "add_animation", "slide": 1, "shape": "Hero", "effect": "fade", "kind": "exit", "trigger": "after_previous" }),
            serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "spin", "amount": 360, "repeat": 3, "rewind": true }),
            serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "path_circle" }),
            serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "custom_path", "path_pt": [[0, 0], [200, -80], [400, 0]] }),
            serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "wipe", "by": "paragraph", "after": "dim", "after_color": "gray" }),
            serde_json::json!({ "op": "add_animation", "slide": 1, "shape": "图表", "effect": "wipe", "by": "series" }),
            serde_json::json!({ "op": "add_animation", "slide": 1, "shape": "答案", "effect": "appear", "trigger": "on_shape_click", "trigger_shape": "问题" }),
            serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "pulse", "until_next_click": true }),
        ];
        for raw in ok {
            assert_eq!(op(raw.clone()).validate(), Ok(()), "{raw}");
        }
        let refused = [
            (
                serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "spin", "kind": "exit" }),
                "emphasis effect",
            ),
            (
                serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "fade", "kind": "emphasis" }),
                "entrance/exit",
            ),
            (
                serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "custom_path" }),
                "path_pt",
            ),
            (
                serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "appear", "trigger": "on_shape_click" }),
                "trigger_shape",
            ),
            (
                serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "fade", "amount": 3 }),
                "amount applies",
            ),
            (
                serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "spin", "repeat": 0 }),
                "more than 0",
            ),
            (
                serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "spin", "repeat": 2, "until_next_click": true }),
                "contradict",
            ),
            (
                serde_json::json!({ "op": "add_animation", "slide": 1, "shape": 2, "effect": "fade", "duration_s": 0 }),
                "between 0 and 60",
            ),
        ];
        for (raw, why) in refused {
            let e = op(raw.clone()).validate().unwrap_err();
            assert!(e.contains(why), "{raw}: {e}");
        }
        // Old calls keep working.
        let old = op(
            serde_json::json!({ "op": "add_animation", "slide": 2, "shape": "Title 1", "effect": "fly_in", "trigger": "after_previous" }),
        );
        assert_eq!(old.validate(), Ok(()));
    }

    #[test]
    fn transitions_take_a_slide_or_all_and_morph_parses() {
        let morph = op(serde_json::json!({ "op": "set_transition", "slide": 3, "effect": "平滑" }));
        assert!(matches!(
            morph,
            EditOp::SetTransition {
                effect: crate::vocab::TransitionEffect::Morph,
                ..
            }
        ));
        assert_eq!(morph.validate(), Ok(()));
        let all = op(serde_json::json!({ "op": "set_transition", "all": true, "effect": "fade" }));
        assert_eq!(all.validate(), Ok(()));
        let neither = op(serde_json::json!({ "op": "set_transition", "effect": "fade" }));
        assert!(neither.validate().unwrap_err().contains("slide or all"));
        let both =
            op(serde_json::json!({ "op": "set_transition", "slide": 1, "all": true, "effect": "fade" }));
        assert!(both.validate().is_err());
    }

    #[test]
    fn diagrams_smart_art_and_chart_data_are_checked_before_powerpoint() {
        let d = op(serde_json::json!({
            "op": "draw_diagram", "slide": 2,
            "nodes": [{ "key": "a", "text": "开始" }, { "key": "b", "shape": "flowchart_decision" }, { "key": "c" }],
            "edges": [{ "from": "a", "to": "b" }, { "from": "b", "to": "c", "label": "是" }, { "from": "c", "to": "a", "kind": "curved" }],
            "direction": "right", "area": [40, 100, 880, 380]
        }));
        assert_eq!(d.validate(), Ok(()));
        let bad = op(serde_json::json!({
            "op": "draw_diagram", "slide": 2, "nodes": [{ "key": "a" }], "edges": [{ "from": "a", "to": "z" }]
        }));
        assert!(bad.validate().unwrap_err().contains("unknown node “z”"));
        let twice = op(
            serde_json::json!({ "op": "draw_diagram", "slide": 2, "nodes": [{ "key": "a" }, { "key": "a" }] }),
        );
        assert!(twice.validate().unwrap_err().contains("used twice"));
        let s = op(serde_json::json!({
            "op": "add_smart_art", "slide": 3, "layout": "hierarchy",
            "items": ["总经理", { "text": "市场部", "level": 2 }, { "text": "研发部", "level": 2 }]
        }));
        assert_eq!(s.validate(), Ok(()));
        let jump = op(serde_json::json!({
            "op": "add_smart_art", "slide": 3, "layout": "hierarchy", "items": ["A", { "text": "A1", "level": 3 }]
        }));
        assert!(jump.validate().unwrap_err().contains("jumps"));
        let c = op(serde_json::json!({
            "op": "add_chart", "slide": 4, "chart_type": "pie",
            "data": [["", "占比"], ["A", 40], ["B", 35], ["C", 25]]
        }));
        assert_eq!(c.validate(), Ok(()));
        for (data, why) in [
            (serde_json::json!([["", "x"]]), "header row"),
            (serde_json::json!([["", "x"], ["A", 1, 2]]), "every row has 2"),
            (serde_json::json!([["", "x"], ["A", "lots"]]), "not a number"),
            (serde_json::json!([["", ""], ["A", 1]]), "empty"),
        ] {
            let e = op(
                serde_json::json!({ "op": "add_chart", "slide": 1, "chart_type": "column", "data": data }),
            )
            .validate()
            .unwrap_err();
            assert!(e.contains(why), "{e}");
        }
    }

    #[test]
    fn arranging_backgrounds_morphs_and_slide_sizes_are_checked() {
        let g = op(
            serde_json::json!({ "op": "arrange_shapes", "slide": 1, "shapes": ["A", "B"], "action": "group", "name": "组" }),
        );
        assert_eq!(g.validate(), Ok(()));
        let a = op(
            serde_json::json!({ "op": "arrange_shapes", "slide": 1, "shapes": ["A", "B"], "action": "align" }),
        );
        assert!(a.validate().unwrap_err().contains("align"));
        let d = op(
            serde_json::json!({ "op": "arrange_shapes", "slide": 1, "shapes": ["A", "B"], "action": "distribute", "direction": "horizontal" }),
        );
        assert!(d.validate().unwrap_err().contains("at least 3"));
        let m = op(
            serde_json::json!({ "op": "arrange_shapes", "slide": 1, "shapes": [{ "id": 4 }, "B"], "action": "merge", "merge": "subtract" }),
        );
        assert_eq!(m.validate(), Ok(()));
        let bg = op(serde_json::json!({ "op": "set_background", "slides": [2], "color": "#102030" }));
        assert_eq!(bg.validate(), Ok(()));
        let two = op(
            serde_json::json!({ "op": "set_background", "slides": [2], "color": "#102030", "picture": "C:\\a.png" }),
        );
        assert!(two.validate().is_err());
        let morph = op(serde_json::json!({
            "op": "morph_to", "slide": 2, "changes": [{ "shape": "Circle", "left_pt": 600, "width_pt": 200, "height_pt": 200 }]
        }));
        assert_eq!(morph.validate(), Ok(()));
        let empty = op(serde_json::json!({ "op": "morph_to", "slide": 2, "changes": [] }));
        assert!(empty.validate().is_err());
        let poster = op(serde_json::json!({ "op": "page_setup", "width_pt": 1296, "height_pt": 1728 }));
        assert_eq!(poster.validate(), Ok(()));
        let huge = op(serde_json::json!({ "op": "page_setup", "width_pt": 5000, "height_pt": 1728 }));
        assert!(huge.validate().unwrap_err().contains("4032"));
        let half = op(serde_json::json!({ "op": "page_setup", "width_pt": 1296 }));
        assert!(half.validate().is_err());
    }

    #[test]
    fn theme_colours_are_listed_in_scheme_order() {
        let c = ThemeColors {
            accent1: Some(Color::from_rgb(0xC0, 0x39, 0x2B)),
            dark1: Some(Color::from_rgb(0, 0, 0)),
            ..ThemeColors::default()
        };
        assert_eq!(c.given().iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![1, 5]);
        assert_eq!(ThemeColors::NAMES[4], "accent1");
    }
}
