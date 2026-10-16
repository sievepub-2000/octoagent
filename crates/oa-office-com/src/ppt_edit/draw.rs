//! PowerPoint drawing (S3): the look of a shape ([`ShapeStyle`]) and its text frame, every
//! AutoShape by name, changing a shape, connectors, whole diagrams, arranging, freeforms,
//! backgrounds, theme colours and fonts, slide sizes in points, native charts and SmartArt.
//!
//! Constants come from PowerPoint's and Office's own type libraries (`MSPPT.OLB`, `MSO.DLL`,
//! read on 2026-10-17), not from memory: a wrong `MsoAutoShapeType` or `MsoBevelType` draws a
//! silently wrong picture.

use oa_office::pptkit::{
    self, DiagramEdge, DiagramNode, Gradient, PathStep, ShapeStyle, TextFrameSpec, ThemeColors,
};
use oa_office::vocab::{
    AlignTo, ArrangeAction, ArrowHead, AutoFit, Bevel, ConnectorKind, DashStyle, Flip, FlowDirection,
    GradientKind, Material, MergeMode, TextOrientation,
};
use oa_office::{ChartType, Color, OfficeError, ShapeRef, VerticalAlign};
use serde_json::Value;

use super::{MSO_FALSE, MSO_TRUE, Outcome, mso, shape_on, slide_at, slide_size};
use crate::dispatch::{Arg, Dispatch};
use crate::session::Session;

// ---------------------------------------------------------------------------
// AutoShapes
// ---------------------------------------------------------------------------

/// `MsoAutoShapeType` by name: every AutoShape PowerPoint has (from `MSO.DLL`), in snake case.
const AUTOSHAPES: &[(&str, i32)] = &[
    ("rectangle", 1),
    ("parallelogram", 2),
    ("trapezoid", 3),
    ("diamond", 4),
    ("rounded_rectangle", 5),
    ("octagon", 6),
    ("isosceles_triangle", 7),
    ("right_triangle", 8),
    ("oval", 9),
    ("hexagon", 10),
    ("cross", 11),
    ("regular_pentagon", 12),
    ("can", 13),
    ("cube", 14),
    ("bevel", 15),
    ("folded_corner", 16),
    ("smiley_face", 17),
    ("donut", 18),
    ("no_symbol", 19),
    ("block_arc", 20),
    ("heart", 21),
    ("lightning_bolt", 22),
    ("sun", 23),
    ("moon", 24),
    ("arc", 25),
    ("double_bracket", 26),
    ("double_brace", 27),
    ("plaque", 28),
    ("left_bracket", 29),
    ("right_bracket", 30),
    ("left_brace", 31),
    ("right_brace", 32),
    ("right_arrow", 33),
    ("left_arrow", 34),
    ("up_arrow", 35),
    ("down_arrow", 36),
    ("left_right_arrow", 37),
    ("up_down_arrow", 38),
    ("quad_arrow", 39),
    ("left_right_up_arrow", 40),
    ("bent_arrow", 41),
    ("u_turn_arrow", 42),
    ("left_up_arrow", 43),
    ("bent_up_arrow", 44),
    ("curved_right_arrow", 45),
    ("curved_left_arrow", 46),
    ("curved_up_arrow", 47),
    ("curved_down_arrow", 48),
    ("striped_right_arrow", 49),
    ("notched_right_arrow", 50),
    ("pentagon", 51),
    ("chevron", 52),
    ("right_arrow_callout", 53),
    ("left_arrow_callout", 54),
    ("up_arrow_callout", 55),
    ("down_arrow_callout", 56),
    ("left_right_arrow_callout", 57),
    ("up_down_arrow_callout", 58),
    ("quad_arrow_callout", 59),
    ("circular_arrow", 60),
    ("flowchart_process", 61),
    ("flowchart_alternate_process", 62),
    ("flowchart_decision", 63),
    ("flowchart_data", 64),
    ("flowchart_predefined_process", 65),
    ("flowchart_internal_storage", 66),
    ("flowchart_document", 67),
    ("flowchart_multidocument", 68),
    ("flowchart_terminator", 69),
    ("flowchart_preparation", 70),
    ("flowchart_manual_input", 71),
    ("flowchart_manual_operation", 72),
    ("flowchart_connector", 73),
    ("flowchart_offpage_connector", 74),
    ("flowchart_card", 75),
    ("flowchart_punched_tape", 76),
    ("flowchart_summing_junction", 77),
    ("flowchart_or", 78),
    ("flowchart_collate", 79),
    ("flowchart_sort", 80),
    ("flowchart_extract", 81),
    ("flowchart_merge", 82),
    ("flowchart_stored_data", 83),
    ("flowchart_delay", 84),
    ("flowchart_sequential_access_storage", 85),
    ("flowchart_magnetic_disk", 86),
    ("flowchart_direct_access_storage", 87),
    ("flowchart_display", 88),
    ("explosion_1", 89),
    ("explosion_2", 90),
    ("4_point_star", 91),
    ("5_point_star", 92),
    ("8_point_star", 93),
    ("16_point_star", 94),
    ("24_point_star", 95),
    ("32_point_star", 96),
    ("up_ribbon", 97),
    ("down_ribbon", 98),
    ("curved_up_ribbon", 99),
    ("curved_down_ribbon", 100),
    ("vertical_scroll", 101),
    ("horizontal_scroll", 102),
    ("wave", 103),
    ("double_wave", 104),
    ("rectangular_callout", 105),
    ("rounded_rectangular_callout", 106),
    ("oval_callout", 107),
    ("cloud_callout", 108),
    ("line_callout_1", 109),
    ("line_callout_2", 110),
    ("line_callout_3", 111),
    ("line_callout_4", 112),
    ("line_callout_1_accent_bar", 113),
    ("line_callout_2_accent_bar", 114),
    ("line_callout_3_accent_bar", 115),
    ("line_callout_4_accent_bar", 116),
    ("line_callout_1_no_border", 117),
    ("line_callout_2_no_border", 118),
    ("line_callout_3_no_border", 119),
    ("line_callout_4_no_border", 120),
    ("line_callout_1_border_and_accent_bar", 121),
    ("line_callout_2_border_and_accent_bar", 122),
    ("line_callout_3_border_and_accent_bar", 123),
    ("line_callout_4_border_and_accent_bar", 124),
    ("action_button_custom", 125),
    ("action_button_home", 126),
    ("action_button_help", 127),
    ("action_button_information", 128),
    ("action_button_back_or_previous", 129),
    ("action_button_forward_or_next", 130),
    ("action_button_beginning", 131),
    ("action_button_end", 132),
    ("action_button_return", 133),
    ("action_button_document", 134),
    ("action_button_sound", 135),
    ("action_button_movie", 136),
    ("balloon", 137),
    ("flowchart_offline_storage", 139),
    ("left_right_ribbon", 140),
    ("diagonal_stripe", 141),
    ("pie", 142),
    ("non_isosceles_trapezoid", 143),
    ("decagon", 144),
    ("heptagon", 145),
    ("dodecagon", 146),
    ("6_point_star", 147),
    ("7_point_star", 148),
    ("10_point_star", 149),
    ("12_point_star", 150),
    ("round_1_rectangle", 151),
    ("round_2_same_rectangle", 152),
    ("round_2_diag_rectangle", 153),
    ("snip_round_rectangle", 154),
    ("snip_1_rectangle", 155),
    ("snip_2_same_rectangle", 156),
    ("snip_2_diag_rectangle", 157),
    ("frame", 158),
    ("half_frame", 159),
    ("tear", 160),
    ("chord", 161),
    ("corner", 162),
    ("math_plus", 163),
    ("math_minus", 164),
    ("math_multiply", 165),
    ("math_divide", 166),
    ("math_equal", 167),
    ("math_not_equal", 168),
    ("corner_tabs", 169),
    ("square_tabs", 170),
    ("plaque_tabs", 171),
    ("gear_6", 172),
    ("gear_9", 173),
    ("funnel", 174),
    ("pie_wedge", 175),
    ("left_circular_arrow", 176),
    ("left_right_circular_arrow", 177),
    ("swoosh_arrow", 178),
    ("cloud", 179),
    ("chart_x", 180),
    ("chart_star", 181),
    ("chart_plus", 182),
    ("line_inverse", 183),
];

/// Other names agents use for the same shapes.
const AUTOSHAPE_ALIASES: &[(&str, &str)] = &[
    ("rect", "rectangle"),
    ("box", "rectangle"),
    ("square", "rectangle"),
    ("rhombus", "diamond"),
    ("round_rectangle", "rounded_rectangle"),
    ("rounded_rect", "rounded_rectangle"),
    ("triangle", "isosceles_triangle"),
    ("ellipse", "oval"),
    ("circle", "oval"),
    ("plus", "cross"),
    ("cylinder", "can"),
    ("arrow", "right_arrow"),
    ("double_arrow", "left_right_arrow"),
    ("star", "5_point_star"),
    ("five_point_star", "5_point_star"),
    ("process", "flowchart_process"),
    ("decision", "flowchart_decision"),
    ("terminator", "flowchart_terminator"),
    ("start_end", "flowchart_terminator"),
    ("document", "flowchart_document"),
    ("data", "flowchart_data"),
    ("callout", "rectangular_callout"),
    ("speech_bubble", "rounded_rectangular_callout"),
    ("ribbon", "down_ribbon"),
    ("gear", "gear_6"),
    ("lightning", "lightning_bolt"),
    ("smiley", "smiley_face"),
    ("explosion", "explosion_1"),
    ("burst", "explosion_1"),
    ("snip_rectangle", "snip_1_rectangle"),
    ("round_corner_rectangle", "round_1_rectangle"),
];

/// The `MsoAutoShapeType` of a shape name (spaces, hyphens and case do not matter).
pub(crate) fn autoshape(name: &str) -> Option<i32> {
    let key = oa_office::values::normalize_name(name);
    let key = AUTOSHAPE_ALIASES
        .iter()
        .find(|(alias, _)| *alias == key)
        .map_or(key.as_str(), |(_, real)| real);
    AUTOSHAPES.iter().find(|(n, _)| *n == key).map(|(_, code)| *code)
}

/// The shape names, for an error message.
fn autoshape_names() -> String {
    oa_office::vocab::SHAPE_NAMES.to_owned()
}

pub(crate) fn known_autoshape(name: &str) -> Result<i32, OfficeError> {
    autoshape(name).ok_or_else(|| {
        OfficeError::InvalidArgument(format!(
            "“{name}” is not a shape PowerPoint knows by that name; use {}",
            autoshape_names()
        ))
    })
}

// ---------------------------------------------------------------------------
// The look of a shape
// ---------------------------------------------------------------------------

fn pt(v: f32) -> Arg<'static> {
    Arg::F64(f64::from(v))
}

fn fraction(pct: f32) -> Arg<'static> {
    Arg::F64(f64::from(pct) / 100.0)
}

fn rgb(c: Color) -> Arg<'static> {
    Arg::I32(c.bgr())
}

fn dash_code(d: DashStyle) -> i32 {
    match d {
        DashStyle::Solid => 1,
        DashStyle::SquareDot => 2,
        DashStyle::RoundDot => 3,
        DashStyle::Dash => 4,
        DashStyle::DashDot => 5,
        DashStyle::DashDotDot => 6,
        DashStyle::LongDash => 7,
        DashStyle::LongDashDot => 8,
    }
}

fn arrow_code(a: ArrowHead) -> i32 {
    match a {
        ArrowHead::None => 1,
        ArrowHead::Triangle => 2,
        ArrowHead::Open => 3,
        ArrowHead::Stealth => 4,
        ArrowHead::Diamond => 5,
        ArrowHead::Oval => 6,
    }
}

fn bevel_code(b: Bevel) -> i32 {
    match b {
        Bevel::None => 1,
        Bevel::RelaxedInset => 2,
        Bevel::Circle => 3,
        Bevel::Slope => 4,
        Bevel::Cross => 5,
        Bevel::Angle => 6,
        Bevel::SoftRound => 7,
        Bevel::Convex => 8,
        Bevel::CoolSlant => 9,
        Bevel::Divot => 10,
        Bevel::Riblet => 11,
        Bevel::HardEdge => 12,
        Bevel::ArtDeco => 13,
    }
}

fn material_code(m: Material) -> i32 {
    match m {
        Material::Matte => 1,
        Material::Plastic => 2,
        Material::Metal => 3,
        Material::WireFrame => 4,
        Material::WarmMatte => 8,
        Material::TranslucentPowder => 9,
        Material::Powder => 10,
        Material::DarkEdge => 11,
        Material::SoftEdge => 12,
        Material::Clear => 13,
        Material::Flat => 14,
        Material::SoftMetal => 15,
    }
}

/// A colour as CMYK, 0-255 each (the naive conversion; Publisher maps it back through its colour
/// profile, so the result is close to, not exactly, the RGB colour).
fn cmyk(c: Color) -> [i32; 4] {
    let (r, g, b) = c.rgb();
    let max = r.max(g).max(b);
    let k = 255 - i32::from(max);
    if max == 0 {
        return [0, 0, 0, 255];
    }
    let part = |v: u8| ((i32::from(max) - i32::from(v)) * 255) / i32::from(max);
    [part(r), part(g), part(b), k]
}

/// How a program's `FillFormat` takes gradients.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gradients {
    /// `GradientStops` and `GradientAngle` (PowerPoint).
    Stops,
    /// Two colours (`ForeColor`, `BackColor`) and a direction style only (Publisher).
    TwoColors,
}

/// A two-colour gradient (Publisher): the direction is the nearest `MsoGradientStyle`.
pub(crate) fn two_color_gradient(fill: &Dispatch, g: &Gradient) -> Result<(), OfficeError> {
    if g.stops.len() != 2 || g.stops.iter().any(|s| s.transparency_pct.is_some()) {
        return Err(OfficeError::InvalidArgument(
            "Publisher's gradients have exactly two colours and no transparency per stop; give two stops"
                .into(),
        ));
    }
    // `MsoGradientStyle`: horizontal bands 1 (top to bottom), vertical 2 (left to right), diagonal
    // up 3, diagonal down 4, from corner 5, from title 6, from centre 7.
    let style = match g.kind.unwrap_or(GradientKind::Linear) {
        GradientKind::Rectangular => 5,
        GradientKind::Path => 6,
        GradientKind::Radial => 7,
        GradientKind::Linear => match g.angle_deg.unwrap_or(90.0).rem_euclid(180.0).round() as i32 {
            23..=67 => 4,
            68..=112 => 1,
            113..=157 => 3,
            _ => 2,
        },
    };
    fill.put("Visible", Arg::I32(MSO_TRUE))?;
    fill.call("TwoColorGradient", &[Arg::I32(style), Arg::I32(1)])?;
    fill.obj("ForeColor")?.put("RGB", rgb(g.stops[0].color))?;
    fill.obj("BackColor")?.put("RGB", rgb(g.stops[1].color))?;
    Ok(())
}

/// A gradient on a `FillFormat` (a shape's or a background's): the kind, its stops, its angle.
fn gradient_fill(fill: &Dispatch, g: &Gradient) -> Result<(), OfficeError> {
    // `MsoGradientStyle`: horizontal 1 (then the angle), from corner 5, from title 6, from centre 7.
    let style = match g.kind.unwrap_or(GradientKind::Linear) {
        GradientKind::Linear => 1,
        GradientKind::Rectangular => 5,
        GradientKind::Path => 6,
        GradientKind::Radial => 7,
    };
    fill.put("Visible", Arg::I32(MSO_TRUE))?;
    fill.call("TwoColorGradient", &[Arg::I32(style), Arg::I32(1)])?;
    let stops = fill.obj("GradientStops")?;
    // Two stops exist now: take them over, then insert the rest.
    for (i, stop) in g.stops.iter().enumerate() {
        let position = f64::from(stop.position_pct) / 100.0;
        let transparency = f64::from(stop.transparency_pct.unwrap_or(0.0)) / 100.0;
        if i < 2 {
            let s = stops
                .call("Item", &[Arg::I32(i32::try_from(i + 1).unwrap_or(1))])?
                .object("Item")?;
            s.obj("Color")?.put("RGB", rgb(stop.color))?;
            s.put("Position", Arg::F64(position))?;
            s.put("Transparency", Arg::F64(transparency))?;
        } else {
            stops.call(
                "Insert",
                &[
                    rgb(stop.color),
                    Arg::F64(position),
                    Arg::F64(transparency),
                    Arg::I32(i32::try_from(i + 1).unwrap_or(1)),
                ],
            )?;
        }
    }
    if let Some(angle) = g.angle_deg {
        fill.put("GradientAngle", Arg::F64(f64::from(angle).rem_euclid(360.0)))?;
    }
    Ok(())
}

/// Apply a [`ShapeStyle`] to a shape (or a connector, a line): only what is given changes.
pub(super) fn apply_style(shape: &Dispatch, st: &ShapeStyle) -> Result<(), OfficeError> {
    apply_style_with(shape, st, Gradients::Stops)
}

/// [`apply_style`] for a program whose gradients are [`Gradients::TwoColors`] (Publisher).
pub(crate) fn apply_style_with(
    shape: &Dispatch,
    st: &ShapeStyle,
    gradients: Gradients,
) -> Result<(), OfficeError> {
    if st.fill.is_some()
        || st.gradient.is_some()
        || st.picture.is_some()
        || st.no_fill
        || st.fill_transparency_pct.is_some()
    {
        let fill = shape.obj("Fill")?;
        if let Some(c) = st.fill {
            fill.put("Visible", Arg::I32(MSO_TRUE))?;
            fill.call("Solid", &[])?;
            fill.obj("ForeColor")?.put("RGB", rgb(c))?;
        }
        if let Some(g) = &st.gradient {
            match gradients {
                Gradients::Stops => gradient_fill(&fill, g)?,
                Gradients::TwoColors => two_color_gradient(&fill, g)?,
            }
        }
        if let Some(p) = &st.picture {
            fill.put("Visible", Arg::I32(MSO_TRUE))?;
            fill.call("UserPicture", &[Arg::Str(p)])?;
        }
        if st.no_fill {
            fill.put("Visible", Arg::I32(MSO_FALSE))?;
        }
        if let Some(t) = st.fill_transparency_pct {
            fill.put("Transparency", fraction(t))?;
        }
    }
    let line_given = st.line.is_some()
        || st.line_width_pt.is_some()
        || st.dash.is_some()
        || st.no_line
        || st.line_transparency_pct.is_some()
        || st.arrow_begin.is_some()
        || st.arrow_end.is_some();
    if line_given {
        let line = shape.obj("Line")?;
        if st.no_line {
            line.put("Visible", Arg::I32(MSO_FALSE))?;
        } else if st.line.is_some() || st.line_width_pt.is_some() || st.dash.is_some() {
            line.put("Visible", Arg::I32(MSO_TRUE))?;
        }
        if let Some(c) = st.line {
            line.obj("ForeColor")?.put("RGB", rgb(c))?;
        }
        if let Some(w) = st.line_width_pt {
            line.put("Weight", pt(w))?;
        }
        if let Some(d) = st.dash {
            line.put("DashStyle", Arg::I32(dash_code(d)))?;
        }
        if let Some(t) = st.line_transparency_pct {
            line.put("Transparency", fraction(t))?;
        }
        if let Some(a) = st.arrow_begin {
            line.put("BeginArrowheadStyle", Arg::I32(arrow_code(a)))?;
        }
        if let Some(a) = st.arrow_end {
            line.put("EndArrowheadStyle", Arg::I32(arrow_code(a)))?;
        }
    }
    if let Some(sh) = &st.shadow {
        let shadow = shape.obj("Shadow")?;
        if sh.visible == Some(false) {
            shadow.put("Visible", Arg::I32(MSO_FALSE))?;
        } else {
            shadow.put("Visible", Arg::I32(MSO_TRUE))?;
            // `MsoShadowStyle`: inner 1, outer 2.
            let _ = shadow.put("Style", Arg::I32(if sh.inner { 1 } else { 2 }));
            if let Some(c) = sh.color {
                shadow.obj("ForeColor")?.put("RGB", rgb(c))?;
            }
            if let Some(b) = sh.blur_pt {
                shadow.put("Blur", pt(b))?;
            }
            if let Some(x) = sh.offset_x_pt {
                shadow.put("OffsetX", pt(x))?;
            }
            if let Some(y) = sh.offset_y_pt {
                shadow.put("OffsetY", pt(y))?;
            }
            if let Some(t) = sh.transparency_pct {
                shadow.put("Transparency", fraction(t))?;
            }
        }
    }
    if let Some(g) = &st.glow {
        let glow = shape.obj("Glow")?;
        glow.put("Radius", pt(g.radius_pt))?;
        if g.radius_pt > 0.0 {
            if let Some(c) = g.color {
                let color = glow.obj("Color")?;
                if color.put("RGB", rgb(c)).is_err() {
                    // Publisher refuses RGB (and scheme colours) on a shape's glow with
                    // E_ACCESSDENIED but takes the same colour as CMYK.
                    let [cy, m, y, k] = cmyk(c);
                    color
                        .obj("CMYK")?
                        .call("SetCMYK", &[Arg::I32(cy), Arg::I32(m), Arg::I32(y), Arg::I32(k)])?;
                }
            }
            if let Some(t) = g.transparency_pct {
                glow.put("Transparency", fraction(t))?;
            }
        }
    }
    if let Some(r) = st.soft_edge_pt {
        shape.obj("SoftEdge")?.put("Radius", pt(r))?;
    }
    if let Some(r) = st.reflection {
        shape.obj("Reflection")?.put("Type", Arg::I32(i32::from(r)))?;
    }
    let three_d = st.bevel.is_some()
        || st.bevel_width_pt.is_some()
        || st.bevel_height_pt.is_some()
        || st.depth_pt.is_some()
        || st.depth_color.is_some()
        || st.rotation_3d_deg.is_some()
        || st.material.is_some();
    if three_d {
        let td = shape.obj("ThreeD")?;
        if let Some(b) = st.bevel {
            td.put("BevelTopType", Arg::I32(bevel_code(b)))?;
        }
        if let Some(w) = st.bevel_width_pt {
            td.put("BevelTopInset", pt(w))?;
        }
        if let Some(h) = st.bevel_height_pt {
            td.put("BevelTopDepth", pt(h))?;
        }
        if let Some(d) = st.depth_pt {
            td.put("Depth", pt(d))?;
        }
        if let Some(c) = st.depth_color {
            td.obj("ExtrusionColor")?.put("RGB", rgb(c))?;
        }
        if let Some([x, y, z]) = st.rotation_3d_deg {
            td.put("RotationX", pt(x))?;
            td.put("RotationY", pt(y))?;
            td.put("RotationZ", pt(z))?;
        }
        if let Some(m) = st.material {
            td.put("PresetMaterial", Arg::I32(material_code(m)))?;
        }
    }
    Ok(())
}

/// Apply a [`TextFrameSpec`]: margins, autofit, anchor, direction, wrap, columns.
pub(super) fn apply_text_frame(shape: &Dispatch, tf: &TextFrameSpec) -> Result<(), OfficeError> {
    if !super::tri_state(shape, "HasTextFrame") {
        return Err(OfficeError::InvalidArgument(
            "this shape has no text frame".into(),
        ));
    }
    let frame = shape.obj("TextFrame")?;
    if let Some([l, t, r, b]) = tf.margins_pt {
        frame.put("MarginLeft", pt(l))?;
        frame.put("MarginTop", pt(t))?;
        frame.put("MarginRight", pt(r))?;
        frame.put("MarginBottom", pt(b))?;
    }
    if let Some(a) = tf.anchor {
        // `MsoVerticalAnchor`: top 1, middle 3, bottom 4.
        let code = match a {
            VerticalAlign::Top => 1,
            VerticalAlign::Bottom => 4,
            _ => 3,
        };
        frame.put("VerticalAnchor", Arg::I32(code))?;
    }
    if let Some(o) = tf.orientation {
        // `MsoTextOrientation`: horizontal 1, upward 2, downward 3, vertical (East Asian, 竖排) 4,
        // stacked letters 5.
        let code = match o {
            TextOrientation::Horizontal => 1,
            TextOrientation::Upward => 2,
            TextOrientation::Downward => 3,
            TextOrientation::Vertical => 4,
            TextOrientation::Stacked => 5,
        };
        frame.put("Orientation", Arg::I32(code))?;
    }
    if let Some(w) = tf.wrap {
        frame.put("WordWrap", Arg::I32(mso(w)))?;
    }
    if tf.autofit.is_some() || tf.columns.is_some() {
        let frame2 = shape.obj("TextFrame2")?;
        if let Some(a) = tf.autofit {
            // `MsoAutoSize`: none 0, shape to fit text 1, text to fit shape (shrink) 2.
            let code = match a {
                AutoFit::None => 0,
                AutoFit::ShapeToFitText => 1,
                AutoFit::ShrinkText => 2,
            };
            frame2.put("AutoSize", Arg::I32(code))?;
        }
        if let Some(c) = tf.columns {
            frame2.obj("Column")?.put("Number", Arg::I32(i32::from(c)))?;
        }
    }
    Ok(())
}

/// Set `Adjustments.Item(i)` for every value given.
fn set_adjustments(shape: &Dispatch, values: &[f32]) -> Result<(), OfficeError> {
    if values.is_empty() {
        return Ok(());
    }
    let adj = shape.obj("Adjustments")?;
    let count = adj.int("Count").unwrap_or(0);
    if i64::try_from(values.len()).unwrap_or(i64::MAX) > count {
        return Err(OfficeError::InvalidArgument(format!(
            "this shape has {count} adjustment handle{}; {} values were given",
            if count == 1 { "" } else { "s" },
            values.len()
        )));
    }
    for (i, v) in values.iter().enumerate() {
        adj.put_with(
            "Item",
            &[
                Arg::I32(i32::try_from(i + 1).unwrap_or(1)),
                Arg::F64(f64::from(*v)),
            ],
        )?;
    }
    Ok(())
}

/// Name, style, text frame, rotation and adjustments of a shape just made.
pub(super) struct Finish<'a> {
    pub(super) name: Option<&'a str>,
    pub(super) style: Option<&'a ShapeStyle>,
    pub(super) text_frame: Option<&'a TextFrameSpec>,
    pub(super) rotation_deg: Option<f32>,
    pub(super) adjustments: &'a [f32],
}

pub(super) fn finish(shape: &Dispatch, f: &Finish<'_>) -> Result<(), OfficeError> {
    if let Some(n) = f.name {
        shape.put("Name", Arg::Str(n))?;
    }
    if let Some(st) = f.style {
        apply_style(shape, st)?;
    }
    if let Some(tf) = f.text_frame {
        apply_text_frame(shape, tf)?;
    }
    if let Some(r) = f.rotation_deg {
        shape.put("Rotation", Arg::F64(f64::from(r).rem_euclid(360.0)))?;
    }
    set_adjustments(shape, f.adjustments)
}

// ---------------------------------------------------------------------------
// format_shape
// ---------------------------------------------------------------------------

/// What `format_shape` changes.
pub(super) struct ShapeChange<'a> {
    pub(super) left_pt: Option<f32>,
    pub(super) top_pt: Option<f32>,
    pub(super) width_pt: Option<f32>,
    pub(super) height_pt: Option<f32>,
    pub(super) rotation_deg: Option<f32>,
    pub(super) flip: Option<Flip>,
    pub(super) lock_aspect: Option<bool>,
    pub(super) name: Option<&'a str>,
    pub(super) visible: Option<bool>,
    pub(super) text: Option<&'a str>,
    pub(super) shape_type: Option<&'a str>,
    pub(super) style: Option<&'a ShapeStyle>,
    pub(super) text_frame: Option<&'a TextFrameSpec>,
    pub(super) adjustments: &'a [f32],
}

pub(super) fn format_shape(
    s: &Session,
    slide: u32,
    shape: &ShapeRef,
    c: &ShapeChange<'_>,
) -> Result<Outcome, OfficeError> {
    let sh = shape_on(&slide_at(s, slide)?, shape)?;
    if let Some(t) = c.shape_type {
        sh.put("AutoShapeType", Arg::I32(known_autoshape(t)?))?;
    }
    if let Some(l) = c.lock_aspect {
        sh.put("LockAspectRatio", Arg::I32(mso(l)))?;
    }
    for (prop, v) in [
        ("Left", c.left_pt),
        ("Top", c.top_pt),
        ("Width", c.width_pt),
        ("Height", c.height_pt),
    ] {
        if let Some(v) = v {
            sh.put(prop, pt(v))?;
        }
    }
    if let Some(r) = c.rotation_deg {
        sh.put("Rotation", Arg::F64(f64::from(r).rem_euclid(360.0)))?;
    }
    if let Some(f) = c.flip {
        // `MsoFlipCmd`: horizontal 0, vertical 1.
        sh.call(
            "Flip",
            &[Arg::I32(match f {
                Flip::Horizontal => 0,
                Flip::Vertical => 1,
            })],
        )?;
    }
    if let Some(v) = c.visible {
        sh.put("Visible", Arg::I32(mso(v)))?;
    }
    if let Some(t) = c.text {
        if !super::tri_state(&sh, "HasTextFrame") {
            return Err(OfficeError::InvalidArgument("this shape cannot hold text".into()));
        }
        sh.obj("TextFrame")?
            .obj("TextRange")?
            .put("Text", Arg::Str(&super::ppt_text(t)))?;
    }
    finish(
        &sh,
        &Finish {
            name: c.name,
            style: c.style,
            text_frame: c.text_frame,
            rotation_deg: None,
            adjustments: c.adjustments,
        },
    )?;
    Ok(Outcome::at(format!(
        "{} on slide {slide}",
        sh.string("Name").unwrap_or_default()
    )))
}

// ---------------------------------------------------------------------------
// Connectors and diagrams
// ---------------------------------------------------------------------------

fn connector_code(k: Option<ConnectorKind>) -> i32 {
    // `MsoConnectorType`: straight 1, elbow 2, curve 3.
    match k.unwrap_or(ConnectorKind::Elbow) {
        ConnectorKind::Straight => 1,
        ConnectorKind::Elbow => 2,
        ConnectorKind::Curved => 3,
    }
}

/// A connector glued from `a` to `b` (PowerPoint picks the nearest sites), with an optional label
/// beside its middle.
fn connect(
    shapes: &Dispatch,
    a: &Dispatch,
    b: &Dispatch,
    kind: Option<ConnectorKind>,
    label: Option<&str>,
    style: Option<&ShapeStyle>,
) -> Result<(Dispatch, Option<Dispatch>), OfficeError> {
    let c = shapes
        .call(
            "AddConnector",
            &[
                Arg::I32(connector_code(kind)),
                Arg::F64(0.0),
                Arg::F64(0.0),
                Arg::F64(10.0),
                Arg::F64(10.0),
            ],
        )?
        .object("AddConnector")?;
    let cf = c.obj("ConnectorFormat")?;
    cf.call("BeginConnect", &[Arg::Obj(a), Arg::I32(1)])?;
    cf.call("EndConnect", &[Arg::Obj(b), Arg::I32(1)])?;
    // The shortest route between the two shapes, with the sites that give it.
    let _ = c.call("RerouteConnections", &[]);
    if let Some(st) = style {
        apply_style(&c, st)?;
    }
    let text = match label {
        Some(t) if !t.trim().is_empty() => {
            let (l, tp, w, h) = (
                c.val("Left")?.as_f64().unwrap_or(0.0),
                c.val("Top")?.as_f64().unwrap_or(0.0),
                c.val("Width")?.as_f64().unwrap_or(0.0),
                c.val("Height")?.as_f64().unwrap_or(0.0),
            );
            let width = 18.0 + 12.0 * t.chars().count() as f64;
            let tb = shapes
                .call(
                    "AddTextbox",
                    &[
                        Arg::I32(1),
                        Arg::F64(l + w / 2.0 - width / 2.0),
                        Arg::F64(tp + h / 2.0 - 12.0),
                        Arg::F64(width),
                        Arg::F64(24.0),
                    ],
                )?
                .object("AddTextbox")?;
            let range = tb.obj("TextFrame")?.obj("TextRange")?;
            range.put("Text", Arg::Str(t))?;
            let _ = range.obj("Font")?.put("Size", Arg::F64(12.0));
            let _ = range.obj("ParagraphFormat")?.put("Alignment", Arg::I32(2));
            Some(tb)
        }
        _ => None,
    };
    Ok((c, text))
}

pub(super) struct ConnectorSpec<'a> {
    pub(super) from: &'a ShapeRef,
    pub(super) to: &'a ShapeRef,
    pub(super) kind: Option<ConnectorKind>,
    pub(super) label: Option<&'a str>,
    pub(super) style: Option<&'a ShapeStyle>,
    pub(super) name: Option<&'a str>,
}

pub(super) fn add_connector(s: &Session, slide: u32, c: &ConnectorSpec<'_>) -> Result<Outcome, OfficeError> {
    let sl = slide_at(s, slide)?;
    let a = shape_on(&sl, c.from)?;
    let b = shape_on(&sl, c.to)?;
    let shapes = sl.obj("Shapes")?;
    let (line, _) = connect(&shapes, &a, &b, c.kind, c.label, c.style)?;
    if let Some(n) = c.name {
        line.put("Name", Arg::Str(n))?;
    }
    Ok(Outcome::at(format!("a connector on slide {slide}")))
}

/// Where each node of a diagram goes: (left, top) in points.
pub(crate) fn diagram_positions(
    layers: &[usize],
    across: bool,
    area: [f32; 4],
    node: (f32, f32),
) -> Vec<(f32, f32)> {
    let [left, top, width, height] = area;
    let depth = layers.iter().copied().max().unwrap_or(0) + 1;
    let mut per_layer = vec![0usize; depth];
    let mut rank = vec![0usize; layers.len()];
    for (i, &l) in layers.iter().enumerate() {
        rank[i] = per_layer[l];
        per_layer[l] += 1;
    }
    let (nw, nh) = node;
    layers
        .iter()
        .enumerate()
        .map(|(i, &l)| {
            let count = per_layer[l] as f32;
            let r = rank[i] as f32;
            // The layer's own axis: evenly spaced steps; across it: the nodes of the layer centred.
            let step_main = |extent: f32, size: f32| {
                if depth == 1 {
                    (extent - size) / 2.0
                } else {
                    (extent - size) * l as f32 / (depth - 1) as f32
                }
            };
            let step_cross = |extent: f32, size: f32| {
                let slot = extent / count;
                slot * r + (slot - size) / 2.0
            };
            if across {
                (left + step_main(width, nw), top + step_cross(height, nh))
            } else {
                (left + step_cross(width, nw), top + step_main(height, nh))
            }
        })
        .collect()
}

pub(super) struct DiagramSpec<'a> {
    pub(super) nodes: &'a [DiagramNode],
    pub(super) edges: &'a [DiagramEdge],
    pub(super) direction: Option<FlowDirection>,
    pub(super) area: Option<[f32; 4]>,
    pub(super) node_width_pt: Option<f32>,
    pub(super) node_height_pt: Option<f32>,
    pub(super) style: Option<&'a ShapeStyle>,
    pub(super) name: Option<&'a str>,
}

pub(super) fn draw_diagram(s: &Session, slide: u32, d: &DiagramSpec<'_>) -> Result<Outcome, OfficeError> {
    for n in d.nodes {
        if let Some(sh) = &n.shape {
            known_autoshape(sh)?;
        }
    }
    let sl = slide_at(s, slide)?;
    let shapes = sl.obj("Shapes")?;
    let (sw, sh) = slide_size(s);
    let (sw, sh) = (sw as f32, sh as f32);
    let area = d.area.unwrap_or([sw * 0.05, sh * 0.2, sw * 0.9, sh * 0.72]);
    let keys: Vec<&str> = d.nodes.iter().map(|n| n.key.as_str()).collect();
    let pairs: Vec<(&str, &str)> = d.edges.iter().map(|e| (e.from.as_str(), e.to.as_str())).collect();
    let layers = crate::apps::visio::layers(&keys, &pairs);
    let across = d.direction == Some(FlowDirection::Right);
    let depth = layers.iter().copied().max().unwrap_or(0) + 1;
    let widest = (0..depth)
        .map(|l| layers.iter().filter(|x| **x == l).count())
        .max()
        .unwrap_or(1);
    let (main_n, cross_n) = (depth as f32, widest as f32);
    let (main_extent, cross_extent) = if across {
        (area[2], area[3])
    } else {
        (area[3], area[2])
    };
    // Nodes take most of their slot, leaving room for the connectors between layers.
    let main_size = (main_extent / main_n * 0.55).min(if across { 180.0 } else { 70.0 });
    let cross_size = (cross_extent / cross_n * 0.8).min(if across { 70.0 } else { 180.0 });
    let default = if across {
        (main_size, cross_size)
    } else {
        (cross_size, main_size)
    };
    let node = (
        d.node_width_pt.unwrap_or(default.0),
        d.node_height_pt.unwrap_or(default.1),
    );
    let at = diagram_positions(&layers, across, area, node);
    let prefix = d.name.unwrap_or("diagram");
    let mut made: Vec<Dispatch> = Vec::new();
    let mut names: Vec<Value> = Vec::new();
    for (n, (x, y)) in d.nodes.iter().zip(&at) {
        let code = known_autoshape(n.shape.as_deref().unwrap_or("rounded_rectangle"))?;
        let shape = shapes
            .call(
                "AddShape",
                &[Arg::I32(code), pt(*x), pt(*y), pt(node.0), pt(node.1)],
            )?
            .object("AddShape")?;
        let name = format!("{prefix}-{}", n.key);
        shape.put("Name", Arg::Str(&name))?;
        shape
            .obj("TextFrame")?
            .obj("TextRange")?
            .put("Text", Arg::Str(n.text.as_deref().unwrap_or(&n.key)))?;
        if let Some(st) = d.style {
            apply_style(&shape, st)?;
        }
        if let Some(st) = &n.style {
            apply_style(&shape, st)?;
        }
        names.push(Value::from(name));
        made.push(shape);
    }
    let arrow = ShapeStyle {
        arrow_end: Some(ArrowHead::Triangle),
        ..ShapeStyle::default()
    };
    for e in d.edges {
        let (Some(a), Some(b)) = (
            keys.iter().position(|k| *k == e.from),
            keys.iter().position(|k| *k == e.to),
        ) else {
            continue;
        };
        let (line, label) = connect(
            &shapes,
            &made[a],
            &made[b],
            e.kind,
            e.label.as_deref(),
            Some(&arrow),
        )?;
        let n = format!("{prefix}-{}-{}", e.from, e.to);
        let _ = line.put("Name", Arg::Str(&n));
        names.push(Value::from(n));
        if let Some(l) = label {
            let ln = format!("{prefix}-{}-{}-label", e.from, e.to);
            let _ = l.put("Name", Arg::Str(&ln));
            names.push(Value::from(ln));
        }
    }
    if let Some(group) = d.name {
        let g = shapes
            .call("Range", &[Arg::Array1(&names)])?
            .object("Range")?
            .call("Group", &[])?
            .object("Group")?;
        g.put("Name", Arg::Str(group))?;
    }
    Ok(Outcome::at(format!(
        "a diagram of {} nodes and {} connectors on slide {slide}",
        d.nodes.len(),
        d.edges.len()
    )))
}

// ---------------------------------------------------------------------------
// Arranging
// ---------------------------------------------------------------------------

pub(super) struct ArrangeSpec<'a> {
    pub(super) shapes: &'a [ShapeRef],
    pub(super) action: ArrangeAction,
    pub(super) align: Option<AlignTo>,
    pub(super) direction: Option<FlowDirection>,
    pub(super) merge: Option<MergeMode>,
    pub(super) name: Option<&'a str>,
}

pub(super) fn arrange(s: &Session, slide: u32, a: &ArrangeSpec<'_>) -> Result<Outcome, OfficeError> {
    let sl = slide_at(s, slide)?;
    let shapes = sl.obj("Shapes")?;
    let found: Vec<Dispatch> = a
        .shapes
        .iter()
        .map(|r| shape_on(&sl, r))
        .collect::<Result<_, _>>()?;
    let names: Vec<Value> = found
        .iter()
        .map(|sh| sh.string("Name").map(Value::from))
        .collect::<Result<_, _>>()?;
    let range =
        || -> Result<Dispatch, OfficeError> { shapes.call("Range", &[Arg::Array1(&names)])?.object("Range") };
    match a.action {
        ArrangeAction::Group => {
            let g = range()?.call("Group", &[])?.object("Group")?;
            if let Some(n) = a.name {
                g.put("Name", Arg::Str(n))?;
            }
        }
        ArrangeAction::Ungroup => {
            found[0].call("Ungroup", &[])?;
        }
        ArrangeAction::Align => {
            // `MsoAlignCmd`; one shape aligns to the slide, several to each other.
            let cmd = match a.align.unwrap_or(AlignTo::Left) {
                AlignTo::Left => 0,
                AlignTo::Center => 1,
                AlignTo::Right => 2,
                AlignTo::Top => 3,
                AlignTo::Middle => 4,
                AlignTo::Bottom => 5,
            };
            range()?.call("Align", &[Arg::I32(cmd), Arg::I32(mso(found.len() == 1))])?;
        }
        ArrangeAction::Distribute => {
            let cmd = i32::from(a.direction == Some(FlowDirection::Down));
            range()?.call("Distribute", &[Arg::I32(cmd), Arg::I32(MSO_FALSE)])?;
        }
        ArrangeAction::Merge => {
            let before = super::shape_ids(&sl)?;
            let cmd = match a.merge.unwrap_or(MergeMode::Union) {
                MergeMode::Union => 1,
                MergeMode::Combine => 2,
                MergeMode::Intersect => 3,
                MergeMode::Subtract => 4,
                MergeMode::Fragment => 5,
            };
            range()?.call("MergeShapes", &[Arg::I32(cmd), Arg::Obj(&found[0])])?;
            if let Some(n) = a.name {
                let count = shapes.int("Count").unwrap_or(0);
                for i in 1..=count {
                    let sh = shapes
                        .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
                        .object("Item")?;
                    if !before.contains(&sh.int("Id")?) {
                        sh.put("Name", Arg::Str(n))?;
                        break;
                    }
                }
            }
        }
        ArrangeAction::BringToFront
        | ArrangeAction::SendToBack
        | ArrangeAction::BringForward
        | ArrangeAction::SendBackward => {
            let cmd = match a.action {
                ArrangeAction::BringToFront => 0,
                ArrangeAction::SendToBack => 1,
                ArrangeAction::BringForward => 2,
                _ => 3,
            };
            for sh in &found {
                sh.call("ZOrder", &[Arg::I32(cmd)])?;
            }
        }
    }
    Ok(Outcome::at(format!(
        "{} shapes on slide {slide} ({})",
        found.len(),
        a.action
    )))
}

// ---------------------------------------------------------------------------
// Freeforms
// ---------------------------------------------------------------------------

pub(super) fn add_freeform(
    s: &Session,
    slide: u32,
    path: Option<&str>,
    points: &[[f32; 2]],
    style: Option<&ShapeStyle>,
    name: Option<&str>,
) -> Result<Outcome, OfficeError> {
    let steps = match path {
        Some(p) => pptkit::parse_path(p),
        None => pptkit::polygon(points, true),
    }
    .map_err(OfficeError::InvalidArgument)?;
    let Some(PathStep::Move(x0, y0)) = steps.first().copied() else {
        return Err(OfficeError::InvalidArgument("a path starts with M x y".into()));
    };
    let shapes = slide_at(s, slide)?.obj("Shapes")?;
    // `MsoEditingType`: auto 0, corner 1; `MsoSegmentType`: line 0, curve 1.
    let builder = shapes
        .call("BuildFreeform", &[Arg::I32(1), pt(x0), pt(y0)])?
        .object("BuildFreeform")?;
    for step in &steps[1..] {
        match *step {
            PathStep::Line(x, y) | PathStep::Move(x, y) => {
                builder.call("AddNodes", &[Arg::I32(0), Arg::I32(0), pt(x), pt(y)])?;
            }
            PathStep::Curve([x1, y1], [x2, y2], [x, y]) => {
                builder.call(
                    "AddNodes",
                    &[
                        Arg::I32(1),
                        Arg::I32(1),
                        pt(x1),
                        pt(y1),
                        pt(x2),
                        pt(y2),
                        pt(x),
                        pt(y),
                    ],
                )?;
            }
            PathStep::Close => {
                builder.call("AddNodes", &[Arg::I32(0), Arg::I32(0), pt(x0), pt(y0)])?;
            }
        }
    }
    let shape = builder.call("ConvertToShape", &[])?.object("ConvertToShape")?;
    finish(
        &shape,
        &Finish {
            name,
            style,
            text_frame: None,
            rotation_deg: None,
            adjustments: &[],
        },
    )?;
    Ok(Outcome::at(format!("a freeform on slide {slide}")))
}

// ---------------------------------------------------------------------------
// Backgrounds, design, slide size
// ---------------------------------------------------------------------------

pub(super) struct BackgroundSpec<'a> {
    pub(super) slides: &'a [u32],
    pub(super) all: bool,
    pub(super) color: Option<Color>,
    pub(super) gradient: Option<&'a Gradient>,
    pub(super) picture: Option<&'a str>,
    pub(super) transparency_pct: Option<f32>,
    pub(super) follow_master: Option<bool>,
}

pub(super) fn set_background(s: &Session, b: &BackgroundSpec<'_>) -> Result<Outcome, OfficeError> {
    let numbers: Vec<u32> = if b.all {
        (1..=u32::try_from(super::slide_count(s)?).unwrap_or(0)).collect()
    } else {
        b.slides.to_vec()
    };
    for n in &numbers {
        let slide = slide_at(s, *n)?;
        if b.follow_master == Some(true) {
            slide.put("FollowMasterBackground", Arg::I32(MSO_TRUE))?;
            continue;
        }
        slide.put("FollowMasterBackground", Arg::I32(MSO_FALSE))?;
        let fill = slide.obj("Background")?.obj("Fill")?;
        if let Some(c) = b.color {
            fill.put("Visible", Arg::I32(MSO_TRUE))?;
            fill.call("Solid", &[])?;
            fill.obj("ForeColor")?.put("RGB", rgb(c))?;
        }
        if let Some(g) = b.gradient {
            gradient_fill(&fill, g)?;
        }
        if let Some(p) = b.picture {
            fill.call("UserPicture", &[Arg::Str(p)])?;
        }
        if let Some(t) = b.transparency_pct {
            fill.put("Transparency", fraction(t))?;
        }
    }
    Ok(Outcome::at(if b.all {
        "the background of every slide".to_owned()
    } else {
        format!(
            "the background of slide {}",
            numbers.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
        )
    }))
}

/// Theme colours and theme fonts of every design (slide master) of the deck.
pub(super) fn theme(
    s: &Session,
    colors: Option<&ThemeColors>,
    heading_font: Option<&str>,
    body_font: Option<&str>,
) -> Result<(), OfficeError> {
    let designs = s.document.obj("Designs")?;
    let count = designs.int("Count").unwrap_or(0);
    for i in 1..=count {
        let design = designs
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")?;
        let theme = design.obj("SlideMaster")?.obj("Theme")?;
        if let Some(c) = colors {
            let scheme = theme.obj("ThemeColorScheme")?;
            for (index, color) in c.given() {
                scheme
                    .call("Colors", &[Arg::I32(index)])?
                    .object("Colors")?
                    .put("RGB", rgb(color))?;
            }
        }
        if heading_font.is_some() || body_font.is_some() {
            let fonts = theme.obj("ThemeFontScheme")?;
            for (which, font) in [("MajorFont", heading_font), ("MinorFont", body_font)] {
                let Some(font) = font else { continue };
                let set = fonts.obj(which)?;
                // `MsoFontLanguageIndex`: Latin 1, East Asian 2.
                for lang in [1, 2] {
                    set.call("Item", &[Arg::I32(lang)])?
                        .object("Item")?
                        .put("Name", Arg::Str(font))?;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn slide_size_pt(s: &Session, width: f32, height: f32) -> Result<(), OfficeError> {
    let setup = s.document.obj("PageSetup")?;
    setup.put("SlideWidth", pt(width))?;
    setup.put("SlideHeight", pt(height))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Pictures and tables: geometry, crop, merges, fills
// ---------------------------------------------------------------------------

pub(super) struct PictureLayout {
    pub(super) left_pt: Option<f32>,
    pub(super) top_pt: Option<f32>,
    pub(super) width_pt: Option<f32>,
    pub(super) height_pt: Option<f32>,
    pub(super) crop_pt: Option<[f32; 4]>,
}

pub(super) fn picture_layout(
    picture: &Dispatch,
    l: &PictureLayout,
    name: Option<&str>,
) -> Result<(), OfficeError> {
    if let Some([left, top, right, bottom]) = l.crop_pt {
        let pf = picture.obj("PictureFormat")?;
        pf.put("CropLeft", pt(left))?;
        pf.put("CropTop", pt(top))?;
        pf.put("CropRight", pt(right))?;
        pf.put("CropBottom", pt(bottom))?;
    }
    if l.width_pt.is_some() && l.height_pt.is_some() {
        picture.put("LockAspectRatio", Arg::I32(MSO_FALSE))?;
    }
    if let Some(w) = l.width_pt {
        picture.put("Width", pt(w))?;
    }
    if let Some(h) = l.height_pt {
        picture.put("Height", pt(h))?;
    }
    if let Some(x) = l.left_pt {
        picture.put("Left", pt(x))?;
    }
    if let Some(y) = l.top_pt {
        picture.put("Top", pt(y))?;
    }
    if let Some(n) = name {
        picture.put("Name", Arg::Str(n))?;
    }
    Ok(())
}

pub(super) struct TableLayout<'a> {
    pub(super) left_pt: Option<f32>,
    pub(super) top_pt: Option<f32>,
    pub(super) width_pt: Option<f32>,
    pub(super) height_pt: Option<f32>,
    pub(super) col_widths_pt: &'a [f32],
    pub(super) merges: &'a [[u32; 4]],
    pub(super) cell_fills: &'a [oa_office::CellFill],
    pub(super) name: Option<&'a str>,
}

pub(super) fn table_layout(shape: &Dispatch, l: &TableLayout<'_>) -> Result<(), OfficeError> {
    let table = shape.obj("Table")?;
    for (i, w) in l.col_widths_pt.iter().enumerate() {
        table
            .call("Columns", &[Arg::I32(i32::try_from(i + 1).unwrap_or(1))])?
            .object("Columns")?
            .put("Width", pt(*w))?;
    }
    let cell = |r: u32, c: u32| -> Result<Dispatch, OfficeError> {
        table
            .call(
                "Cell",
                &[
                    Arg::I32(i32::try_from(r).unwrap_or(1)),
                    Arg::I32(i32::try_from(c).unwrap_or(1)),
                ],
            )?
            .object("Cell")
    };
    for f in l.cell_fills {
        let fill = cell(f.row, f.col)?.obj("Shape")?.obj("Fill")?;
        fill.put("Visible", Arg::I32(MSO_TRUE))?;
        fill.call("Solid", &[])?;
        fill.obj("ForeColor")?.put("RGB", rgb(f.color))?;
    }
    for [r1, c1, r2, c2] in l.merges {
        let end = cell(*r2, *c2)?;
        cell(*r1, *c1)?.call("Merge", &[Arg::Obj(&end)])?;
    }
    if let Some(w) = l.width_pt {
        shape.put("Width", pt(w))?;
    }
    if let Some(h) = l.height_pt {
        shape.put("Height", pt(h))?;
    }
    if let Some(x) = l.left_pt {
        shape.put("Left", pt(x))?;
    }
    if let Some(y) = l.top_pt {
        shape.put("Top", pt(y))?;
    }
    if let Some(n) = l.name {
        shape.put("Name", Arg::Str(n))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Charts and SmartArt
// ---------------------------------------------------------------------------

/// "A", "B" … "AA" for a 1-based column.
fn column_letters(mut n: usize) -> String {
    let mut out = Vec::new();
    while n > 0 {
        let r = (n - 1) % 26;
        out.push(char::from(b'A' + u8::try_from(r).unwrap_or(0)));
        n = (n - 1) / 26;
    }
    out.iter().rev().collect()
}

pub(super) struct ChartSpec<'a> {
    pub(super) chart_type: ChartType,
    pub(super) data: &'a [Vec<Value>],
    pub(super) left_pt: Option<f32>,
    pub(super) top_pt: Option<f32>,
    pub(super) width_pt: Option<f32>,
    pub(super) height_pt: Option<f32>,
    pub(super) title: Option<&'a str>,
    pub(super) name: Option<&'a str>,
}

/// `Shapes.AddChart2`, then its data written into the chart's own workbook (`ChartData`), which is
/// closed again so no Excel is left open.
pub(super) fn add_chart(s: &Session, slide: u32, c: &ChartSpec<'_>) -> Result<Outcome, OfficeError> {
    let code = crate::excel_chart::chart_type_code(c.chart_type).ok_or_else(|| {
        OfficeError::InvalidArgument(format!(
            "PowerPoint cannot add a {} chart in one step",
            c.chart_type
        ))
    })?;
    let (sw, sh) = slide_size(s);
    let (sw, sh) = (sw as f32, sh as f32);
    let shape = slide_at(s, slide)?
        .obj("Shapes")?
        .call(
            "AddChart2",
            &[
                Arg::I32(-1),
                Arg::I32(code),
                pt(c.left_pt.unwrap_or(sw * 0.1)),
                pt(c.top_pt.unwrap_or(sh * 0.2)),
                pt(c.width_pt.unwrap_or(sw * 0.8)),
                pt(c.height_pt.unwrap_or(sh * 0.7)),
                Arg::Bool(true),
            ],
        )?
        .object("AddChart2")?;
    let chart = shape.obj("Chart")?;
    let data = chart.obj("ChartData")?;
    // The small data window rather than the whole of Excel.
    if data.call("ActivateChartDataWindow", &[]).is_err() {
        data.call("Activate", &[])?;
    }
    let book = data.obj("Workbook")?;
    let written = (|| -> Result<(), OfficeError> {
        let sheet = book
            .obj("Worksheets")?
            .call("Item", &[Arg::I32(1)])?
            .object("Item")?;
        let rows = c.data.len();
        let cols = c.data.iter().map(Vec::len).max().unwrap_or(1);
        sheet.obj("Cells")?.call("Clear", &[])?;
        let address = format!("A1:{}{}", column_letters(cols), rows);
        let block = Value::Array(c.data.iter().map(|r| Value::Array(r.clone())).collect());
        sheet
            .call("Range", &[Arg::Str(&address)])?
            .object("Range")?
            .put("Value", Arg::Json(&block))?;
        let source = format!(
            "='{}'!${}$1:${}${rows}",
            sheet.string("Name")?,
            "A",
            column_letters(cols)
        );
        chart.call("SetSourceData", &[Arg::Str(&source)])?;
        Ok(())
    })();
    let _ = book.call("Close", &[]);
    written?;
    if let Some(t) = c.title {
        chart.put("HasTitle", Arg::Bool(true))?;
        chart.obj("ChartTitle")?.put("Text", Arg::Str(t))?;
    }
    if let Some(n) = c.name {
        shape.put("Name", Arg::Str(n))?;
    }
    Ok(Outcome::at(format!("a {} chart on slide {slide}", c.chart_type)))
}

/// Our SmartArt names → the layout ids PowerPoint lists (`Application.SmartArtLayouts`).
const SMART_ART: &[(&str, &str)] = &[
    ("list", "2005/8/layout/default"),
    ("process", "2005/8/layout/process1"),
    ("cycle", "2005/8/layout/cycle2"),
    ("hierarchy", "2005/8/layout/hierarchy1"),
    ("org_chart", "2005/8/layout/orgChart1"),
    ("venn", "2005/8/layout/venn1"),
    ("pyramid", "2005/8/layout/pyramid1"),
    ("radial", "2005/8/layout/radial1"),
    ("matrix", "2005/8/layout/matrix3"),
    ("relationship", "2005/8/layout/balance1"),
    ("chevron", "2005/8/layout/chevron1"),
    ("timeline", "2005/8/layout/hProcess11"),
    ("funnel", "2005/8/layout/funnel1"),
    ("gear", "2005/8/layout/gear1"),
    ("target", "2005/8/layout/target1"),
];

/// The SmartArt layout for a name: one of [`SMART_ART`], or a layout's own id or name.
fn smart_art_layout(s: &Session, layout: &str) -> Result<Dispatch, OfficeError> {
    let layouts = s.application.obj("SmartArtLayouts").map_err(|_| {
        OfficeError::Unsupported(
            "SmartArt layouts are only available while the presentation has a window".into(),
        )
    })?;
    let key = oa_office::values::normalize_name(layout);
    let want = SMART_ART.iter().find(|(n, _)| *n == key).map(|(_, id)| *id);
    let count = layouts.int("Count").unwrap_or(0);
    for i in 1..=count {
        let l = layouts
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")?;
        let id = l.string("Id").unwrap_or_default();
        let name = l.string("Name").unwrap_or_default();
        let hit = match want {
            Some(w) => id.ends_with(w),
            None => id.ends_with(layout.trim()) || name.trim() == layout.trim(),
        };
        if hit {
            return Ok(l);
        }
    }
    Err(OfficeError::InvalidArgument(format!(
        "no SmartArt layout “{layout}”; use {}",
        oa_office::vocab::SMART_ART_LAYOUTS
    )))
}

pub(super) struct SmartArtSpec<'a> {
    pub(super) layout: &'a str,
    pub(super) items: &'a [oa_office::SmartArtItem],
    pub(super) left_pt: Option<f32>,
    pub(super) top_pt: Option<f32>,
    pub(super) width_pt: Option<f32>,
    pub(super) height_pt: Option<f32>,
    pub(super) name: Option<&'a str>,
}

pub(super) fn add_smart_art(s: &Session, slide: u32, a: &SmartArtSpec<'_>) -> Result<Outcome, OfficeError> {
    let layout = smart_art_layout(s, a.layout)?;
    let (sw, sh) = slide_size(s);
    let (sw, sh) = (sw as f32, sh as f32);
    let shape = slide_at(s, slide)?
        .obj("Shapes")?
        .call(
            "AddSmartArt",
            &[
                Arg::Obj(&layout),
                pt(a.left_pt.unwrap_or(sw * 0.1)),
                pt(a.top_pt.unwrap_or(sh * 0.2)),
                pt(a.width_pt.unwrap_or(sw * 0.8)),
                pt(a.height_pt.unwrap_or(sh * 0.7)),
            ],
        )?
        .object("AddSmartArt")?;
    let art = shape.obj("SmartArt")?;
    // A new graphic comes with sample nodes: remove them, then add the items level by level.
    let all = art.obj("AllNodes")?;
    for i in (1..=all.int("Count").unwrap_or(0)).rev() {
        let _ = all
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
            .and_then(|n| n.object("Item"))
            .and_then(|n| n.call("Delete", &[]));
    }
    // The last node seen at each level, to add children under.
    let mut parents: Vec<Dispatch> = Vec::new();
    for item in a.items {
        let (text, level) = item.parts();
        let level = usize::from(level.max(1));
        parents.truncate(level - 1);
        let node = match parents.last() {
            None => art.obj("AllNodes")?.call("Add", &[])?.object("Add")?,
            Some(parent) => parent.obj("Nodes")?.call("Add", &[])?.object("Add")?,
        };
        node.obj("TextFrame2")?
            .obj("TextRange")?
            .put("Text", Arg::Str(text))?;
        parents.push(node);
    }
    if let Some(n) = a.name {
        shape.put("Name", Arg::Str(n))?;
    }
    Ok(Outcome::at(format!("a {} SmartArt on slide {slide}", a.layout)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_autoshape_name_and_alias_resolves() {
        assert_eq!(autoshape("rounded rectangle"), Some(5));
        assert_eq!(autoshape("Circle"), Some(9));
        assert_eq!(autoshape("heart"), Some(21));
        assert_eq!(autoshape("cloud"), Some(179));
        assert_eq!(autoshape("star"), Some(92));
        assert_eq!(autoshape("flowchart-decision"), Some(63));
        assert_eq!(autoshape("gear"), Some(172));
        assert_eq!(autoshape("wobbly"), None);
        for (alias, real) in AUTOSHAPE_ALIASES {
            assert!(autoshape(real).is_some(), "{alias} → {real}");
        }
        assert!(AUTOSHAPES.len() > 170);
    }

    #[test]
    fn diagram_layers_run_down_or_across_inside_the_area() {
        let at = diagram_positions(&[0, 1, 1, 2], false, [0.0, 0.0, 800.0, 400.0], (100.0, 50.0));
        assert_eq!(at[0], (350.0, 0.0), "the top layer, centred");
        assert_eq!(at[3].1, 350.0, "the last layer at the bottom");
        assert!(at[1].0 < at[2].0 && at[1].1 == at[2].1, "a layer side by side");
        let across = diagram_positions(&[0, 1], true, [10.0, 20.0, 600.0, 300.0], (100.0, 50.0));
        assert_eq!(across[0], (10.0, 145.0));
        assert_eq!(across[1], (510.0, 145.0));
    }

    #[test]
    fn columns_are_lettered_like_excel() {
        assert_eq!(column_letters(1), "A");
        assert_eq!(column_letters(26), "Z");
        assert_eq!(column_letters(27), "AA");
    }
}
