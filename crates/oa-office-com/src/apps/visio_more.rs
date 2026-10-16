//! S5 Visio fine-tuning: a few characters of a shape's text formatted on their own
//! (`visio.format_text`), everything about one shape read back (`visio.read_shape`), shape data
//! written (`visio.set_data`), and the finer look of a shape — italic and underline that keep the
//! other text styles, font, rotation, dashed lines, arrowheads, fill transparency, shadow
//! (`visio.style_shape`).
//!
//! Constants come from Visio's type library (VISLIB.DLL): `visSectionCharacter` 3,
//! `visSectionParagraph` 4, `visSectionProp` 243; character cells font 0, colour 1, style 2 (bold 1,
//! italic 2, underline 4, small caps 8), size 7, Asian font 51; paragraph `visHorzAlign` 6.

use oa_office::{Alignment, Color, OfficeError};
use serde::Deserialize;
use serde_json::{Value, json};

use super::visio::{cell_inches, page, set_formula, shape_by_id, undo_scope};
use super::{Done, args, ok};
use crate::dispatch::{Arg, Dispatch};

const VIS_SECTION_CHARACTER: i32 = 3;
const VIS_SECTION_PARAGRAPH: i32 = 4;
const VIS_SECTION_PROP: i32 = 243;
const VIS_CHAR_FONT: i32 = 0;
const VIS_CHAR_COLOR: i32 = 1;
const VIS_CHAR_STYLE: i32 = 2;
const VIS_CHAR_SIZE: i32 = 7;
const VIS_CHAR_ASIAN_FONT: i32 = 51;
const VIS_HORZ_ALIGN: i32 = 6;
/// `Characters.CharPropsRow(BiasLetter)`: `visBiasLeft` 1 (the row of the range's first character).
const VIS_BIAS_LEFT: i32 = 1;
/// Character style bits.
const STYLE_BOLD: i64 = 1;
const STYLE_ITALIC: i64 = 2;
const STYLE_UNDERLINE: i64 = 4;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormatTextArgs {
    /// Shape id (from visio.list_shapes).
    id: i64,
    /// Page number, 1 = first (default: the page shown).
    #[serde(default)]
    page: Option<u32>,
    /// First character to change, 1-based (default 1).
    #[serde(default)]
    start: Option<u32>,
    /// How many characters (default: to the end).
    #[serde(default)]
    length: Option<u32>,
    /// Change this text instead of start/length (every occurrence with all true).
    #[serde(default)]
    find: Option<String>,
    /// With find: every occurrence.
    #[serde(default)]
    all: bool,
    /// Font name (Latin text).
    #[serde(default)]
    font: Option<String>,
    /// Font of Chinese / Japanese / Korean text.
    #[serde(default)]
    font_east_asian: Option<String>,
    /// Size, pt (1-400).
    #[serde(default)]
    size: Option<f64>,
    /// Bold on or off.
    #[serde(default)]
    bold: Option<bool>,
    /// Italic on or off.
    #[serde(default)]
    italic: Option<bool>,
    /// Underline on or off.
    #[serde(default)]
    underline: Option<bool>,
    /// Text colour.
    #[serde(default)]
    color: Option<Color>,
    /// Paragraph alignment of the paragraphs touched: left, center, right, justify, distribute.
    #[serde(default)]
    align: Option<Alignment>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShapeArgs {
    /// Shape id (from visio.list_shapes).
    id: i64,
    /// Page number, 1 = first (default: the page shown).
    #[serde(default)]
    page: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DataArgs {
    /// Shape id (from visio.list_shapes).
    id: i64,
    /// Page number, 1 = first (default: the page shown).
    #[serde(default)]
    page: Option<u32>,
    /// Shape data as {"label": "value"}: rows are added or changed; an empty value clears one.
    data: serde_json::Map<String, Value>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct StyleArgs {
    /// Shape id (from visio.list_shapes).
    id: i64,
    /// Page number, 1 = first (default: the page shown).
    #[serde(default)]
    page: Option<u32>,
    /// Rotation, degrees counter-clockwise (Visio's direction).
    #[serde(default)]
    angle_deg: Option<f64>,
    /// Line: solid, dash, dot, dash_dot or none.
    #[serde(default)]
    line_dash: Option<String>,
    /// Arrowhead at the start of a line or connector: none, arrow, triangle, open.
    #[serde(default)]
    arrow_begin: Option<String>,
    /// Arrowhead at the end: none, arrow, triangle, open.
    #[serde(default)]
    arrow_end: Option<String>,
    /// Fill transparency, 0-100.
    #[serde(default)]
    fill_transparency_pct: Option<f64>,
    /// A soft shadow under the shape (false removes it).
    #[serde(default)]
    shadow: Option<bool>,
    /// Font of all the shape's text.
    #[serde(default)]
    font: Option<String>,
    /// Italic for all the text (other text styles stay).
    #[serde(default)]
    italic: Option<bool>,
    /// Underline for all the text (other text styles stay).
    #[serde(default)]
    underline: Option<bool>,
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn cell_src(shape: &Dispatch, section: i32, row: i64, cell: i32) -> Result<Dispatch, OfficeError> {
    shape
        .get(
            "CellsSRC",
            &[
                Arg::I32(section),
                Arg::I32(i32::try_from(row).unwrap_or(0)),
                Arg::I32(cell),
            ],
        )?
        .object("CellsSRC")
}

/// Character ranges `[begin, end)` (0-based) a format_text call names, in the shape's text.
fn ranges(text: &str, a: &FormatTextArgs) -> Result<Vec<(i64, i64)>, OfficeError> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let len = units.len() as i64;
    if let Some(find) = a.find.as_deref() {
        if a.start.is_some() || a.length.is_some() {
            return Err(OfficeError::InvalidArgument(
                "give find or start/length, not both".into(),
            ));
        }
        let needle: Vec<u16> = find.encode_utf16().collect();
        if needle.is_empty() {
            return Err(OfficeError::InvalidArgument("find is empty".into()));
        }
        let mut out = Vec::new();
        let mut i = 0usize;
        while i + needle.len() <= units.len() {
            if units[i..i + needle.len()] == needle[..] {
                out.push((i as i64, (i + needle.len()) as i64));
                if !a.all {
                    break;
                }
                i += needle.len();
            } else {
                i += 1;
            }
        }
        if out.is_empty() {
            return Err(OfficeError::InvalidArgument(format!(
                "“{find}” is not in the shape's text"
            )));
        }
        return Ok(out);
    }
    if a.all {
        return Err(OfficeError::InvalidArgument("all goes with find".into()));
    }
    let start = i64::from(a.start.unwrap_or(1));
    if start < 1 || start > len.max(1) {
        return Err(OfficeError::InvalidArgument(format!(
            "start {start} is outside the text (1-{len})"
        )));
    }
    let end = match a.length {
        Some(0) => return Err(OfficeError::InvalidArgument("length must be 1 or more".into())),
        Some(n) => start - 1 + i64::from(n),
        None => len,
    };
    if end > len {
        return Err(OfficeError::InvalidArgument(format!(
            "start {start} and length {} run past the end of the text ({len} characters)",
            a.length.unwrap_or(0)
        )));
    }
    Ok(vec![(start - 1, end)])
}

/// `FONT("name")`, the formula a character font cell takes.
fn font_formula(name: &str) -> String {
    format!("FONT({})", quote(name))
}

pub(crate) fn format_text(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: FormatTextArgs = args(v)?;
    if a.font.is_none()
        && a.font_east_asian.is_none()
        && a.size.is_none()
        && a.bold.is_none()
        && a.italic.is_none()
        && a.underline.is_none()
        && a.color.is_none()
        && a.align.is_none()
    {
        return Err(OfficeError::InvalidArgument(
            "give at least one field to change".into(),
        ));
    }
    if let Some(s) = a.size {
        super::number_in("size", s, 1.0, 400.0, "pt")?;
    }
    let page = page(app, a.page)?;
    let shape = shape_by_id(&page, a.id)?;
    let text = shape.string("Text").unwrap_or_default();
    let spans = ranges(&text, &a)?;
    undo_scope(app, "OctoAgent: format text", || {
        for &(begin, end) in &spans {
            let chars = shape.obj("Characters")?;
            chars.put("Begin", Arg::I32(i32::try_from(begin).unwrap_or(0)))?;
            chars.put("End", Arg::I32(i32::try_from(end).unwrap_or(0)))?;
            // Writing the range's own style back gives it a character row of its own; the
            // formulas then go into that row, so the rest of the text keeps its look.
            // `CharProps` can only be written: the current style comes from the range's row.
            let current = chars
                .get("CharPropsRow", &[Arg::I32(VIS_BIAS_LEFT)])?
                .value()
                .as_i64()
                .unwrap_or(0);
            let style = cell_src(&shape, VIS_SECTION_CHARACTER, current, VIS_CHAR_STYLE)?
                .val("ResultIU")?
                .as_f64()
                .unwrap_or(0.0) as i64;
            let mut new_style = style;
            for (on, bit) in [
                (a.bold, STYLE_BOLD),
                (a.italic, STYLE_ITALIC),
                (a.underline, STYLE_UNDERLINE),
            ] {
                match on {
                    Some(true) => new_style |= bit,
                    Some(false) => new_style &= !bit,
                    None => {}
                }
            }
            chars.put_with(
                "CharProps",
                &[
                    Arg::I32(VIS_CHAR_STYLE),
                    Arg::I32(i32::try_from(new_style).unwrap_or(0)),
                ],
            )?;
            let row = chars
                .get("CharPropsRow", &[Arg::I32(VIS_BIAS_LEFT)])?
                .value()
                .as_i64()
                .unwrap_or(0);
            let set = |cell: i32, formula: &str| -> Result<(), OfficeError> {
                cell_src(&shape, VIS_SECTION_CHARACTER, row, cell)?.put("FormulaU", Arg::Str(formula))
            };
            if let Some(f) = &a.font {
                set(VIS_CHAR_FONT, &font_formula(f))?;
            }
            if let Some(f) = &a.font_east_asian {
                set(VIS_CHAR_ASIAN_FONT, &font_formula(f))?;
            }
            if let Some(s) = a.size {
                set(VIS_CHAR_SIZE, &format!("{s} pt"))?;
            }
            if let Some(c) = a.color {
                set(VIS_CHAR_COLOR, &c.visio_formula())?;
            }
            if let Some(al) = a.align {
                // visHorzAlign: left 0, center 1, right 2, justify 3, distribute 4.
                let code = match al {
                    Alignment::Left => 0,
                    Alignment::Center => 1,
                    Alignment::Right => 2,
                    Alignment::Justify => 3,
                    Alignment::Distribute => 4,
                };
                chars.put_with("ParaProps", &[Arg::I32(VIS_HORZ_ALIGN), Arg::I32(code)])?;
            }
        }
        Ok(())
    })?;
    Ok(Done::new(ok(&[
        ("id", json!(a.id)),
        ("ranges", json!(spans.len())),
    ])))
}

/// One character row as JSON: where it starts and how it looks.
fn char_row(shape: &Dispatch, row: i64) -> Value {
    let get = |cell: i32, unit: &str| {
        cell_src(shape, VIS_SECTION_CHARACTER, row, cell)
            .and_then(|c| c.call("ResultStr", &[Arg::Str(unit)]))
            .map(|o| o.value())
            .unwrap_or(Value::Null)
    };
    let style = cell_src(shape, VIS_SECTION_CHARACTER, row, VIS_CHAR_STYLE)
        .and_then(|c| c.val("ResultIU"))
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as i64;
    let font = cell_src(shape, VIS_SECTION_CHARACTER, row, VIS_CHAR_FONT)
        .and_then(|c| c.string("FormulaU"))
        .unwrap_or_default();
    json!({
        "size": get(VIS_CHAR_SIZE, "pt"),
        "color": cell_src(shape, VIS_SECTION_CHARACTER, row, VIS_CHAR_COLOR).and_then(|c| c.string("FormulaU")).unwrap_or_default(),
        "font": font,
        "bold": style & STYLE_BOLD != 0,
        "italic": style & STYLE_ITALIC != 0,
        "underline": style & STYLE_UNDERLINE != 0,
    })
}

pub(crate) fn read_shape(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ShapeArgs = args(v)?;
    let page = page(app, a.page)?;
    let shape = shape_by_id(&page, a.id)?;
    let formula = |cell: &str| {
        shape
            .get("CellsU", &[Arg::Str(cell)])
            .and_then(|c| c.object(cell))
            .and_then(|c| c.string("FormulaU"))
            .unwrap_or_default()
    };
    let text = shape.string("Text").unwrap_or_default();
    // Character runs: each row of the Character section covers the characters up to the next.
    let mut runs = Vec::new();
    let rows = shape
        .get("RowCount", &[Arg::I32(VIS_SECTION_CHARACTER)])
        .map(|o| o.value().as_i64().unwrap_or(0))
        .unwrap_or(0);
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut pos = 0usize;
    for row in 0..rows {
        let chars = shape.obj("Characters")?;
        let mut end = pos;
        // Walk forward while the characters stay in this row.
        while end < units.len() {
            chars.put("Begin", Arg::I32(i32::try_from(end).unwrap_or(0)))?;
            chars.put("End", Arg::I32(i32::try_from(end + 1).unwrap_or(0)))?;
            let r = chars
                .get("CharPropsRow", &[Arg::I32(VIS_BIAS_LEFT)])?
                .value()
                .as_i64()
                .unwrap_or(0);
            if r != row {
                break;
            }
            end += 1;
        }
        let mut run = char_row(&shape, row);
        run["text"] = json!(String::from_utf16_lossy(&units[pos..end]));
        runs.push(run);
        pos = end;
        if runs.len() >= 50 {
            break;
        }
    }
    let mut data = serde_json::Map::new();
    let props = shape
        .get("RowCount", &[Arg::I32(VIS_SECTION_PROP)])
        .map(|o| o.value().as_i64().unwrap_or(0))
        .unwrap_or(0);
    for row in 0..props.min(100) {
        let value = cell_src(&shape, VIS_SECTION_PROP, row, 0)?;
        let name = value.string("RowNameU").unwrap_or_default();
        let label = shape
            .get("CellsU", &[Arg::Str(&format!("Prop.{name}.Label"))])
            .and_then(|c| c.object("Label"))
            .and_then(|c| c.call("ResultStr", &[Arg::Str("")]))
            .map(|o| o.value().as_str().unwrap_or_default().to_owned())
            .unwrap_or_default();
        let shown = value
            .call("ResultStr", &[Arg::Str("")])
            .map(|o| o.value())
            .unwrap_or(Value::Null);
        data.insert(if label.is_empty() { name } else { label }, shown);
    }
    let connects: Vec<i64> = shape
        .obj("Connects")
        .ok()
        .map(|c| {
            (1..=c.int("Count").unwrap_or(0))
                .filter_map(|k| {
                    super::item(&c, Arg::I32(i32::try_from(k).unwrap_or(1)))
                        .ok()
                        .flatten()
                })
                .filter_map(|c| c.obj("ToSheet").ok())
                .filter_map(|s| s.int("ID").ok())
                .collect()
        })
        .unwrap_or_default();
    Ok(Done::new(json!({
        "id": a.id,
        "name": shape.string("Name").unwrap_or_default(),
        "text": text,
        "x": cell_inches(&shape, "PinX"),
        "y": cell_inches(&shape, "PinY"),
        "width": cell_inches(&shape, "Width"),
        "height": cell_inches(&shape, "Height"),
        "angle": formula("Angle"),
        "fill": formula("FillForegnd"),
        "fill_transparency": formula("FillForegndTrans"),
        "line": formula("LineColor"),
        "line_weight": formula("LineWeight"),
        "line_pattern": formula("LinePattern"),
        "text_runs": runs,
        "data": data,
        "connects": connects,
    })))
}

/// A shape data row name from its label: letters, digits and `_` only (Visio's rule), never empty.
fn row_name(label: &str) -> String {
    let name: String = label
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' })
        .collect();
    if name.chars().next().is_none_or(|c| c.is_ascii_digit()) {
        format!("P_{name}")
    } else {
        name
    }
}

pub(crate) fn set_data(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: DataArgs = args(v)?;
    if a.data.is_empty() || a.data.len() > 100 {
        return Err(OfficeError::InvalidArgument(
            "data: give 1-100 {label: value} pairs".into(),
        ));
    }
    let page = page(app, a.page)?;
    let shape = shape_by_id(&page, a.id)?;
    undo_scope(app, "OctoAgent: shape data", || {
        for (label, value) in &a.data {
            if label.trim().is_empty() {
                return Err(OfficeError::InvalidArgument("a shape data label is empty".into()));
            }
            let name = row_name(label.trim());
            let cell = format!("Prop.{name}");
            let exists = shape
                .get("CellExistsU", &[Arg::Str(&cell), Arg::I32(0)])
                .map(|o| o.value().as_i64().unwrap_or(0) != 0)
                .unwrap_or(false);
            if !exists {
                shape.call(
                    "AddNamedRow",
                    &[Arg::I32(VIS_SECTION_PROP), Arg::Str(&name), Arg::I32(0)],
                )?;
                set_formula(&shape, &format!("{cell}.Label"), &quote(label.trim()))?;
            }
            let text = match value {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            set_formula(&shape, &cell, &quote(&text))?;
        }
        Ok(())
    })?;
    Ok(Done::new(ok(&[
        ("id", json!(a.id)),
        ("rows", json!(a.data.len())),
    ])))
}

/// `LinePattern` of a dash name.
fn dash(name: &str) -> Result<&'static str, OfficeError> {
    Ok(match oa_office::values::normalize_name(name).as_str() {
        "solid" => "1",
        "dash" | "dashed" => "2",
        "dot" | "dotted" => "3",
        "dash_dot" | "dashdot" => "4",
        "none" => "0",
        _ => {
            return Err(OfficeError::InvalidArgument(format!(
                "line_dash “{name}”: solid, dash, dot, dash_dot or none"
            )));
        }
    })
}

/// `BeginArrow` / `EndArrow` of an arrowhead name.
fn arrow(name: &str) -> Result<&'static str, OfficeError> {
    Ok(match oa_office::values::normalize_name(name).as_str() {
        "none" => "0",
        "arrow" => "4",
        "triangle" => "13",
        "open" => "1",
        _ => {
            return Err(OfficeError::InvalidArgument(format!(
                "arrowhead “{name}”: none, arrow, triangle or open"
            )));
        }
    })
}

pub(crate) fn style_shape(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: StyleArgs = args(v)?;
    let mut cells: Vec<(&str, String)> = Vec::new();
    if let Some(d) = a.angle_deg {
        if !d.is_finite() {
            return Err(OfficeError::InvalidArgument("angle_deg must be a number".into()));
        }
        cells.push(("Angle", format!("{d} deg")));
    }
    if let Some(d) = &a.line_dash {
        cells.push(("LinePattern", dash(d)?.into()));
    }
    if let Some(b) = &a.arrow_begin {
        cells.push(("BeginArrow", arrow(b)?.into()));
    }
    if let Some(e) = &a.arrow_end {
        cells.push(("EndArrow", arrow(e)?.into()));
    }
    if let Some(t) = a.fill_transparency_pct {
        super::number_in("fill_transparency_pct", t, 0.0, 100.0, "%")?;
        cells.push(("FillForegndTrans", format!("{t}%")));
    }
    if let Some(s) = a.shadow {
        cells.push(("ShdwPattern", if s { "1" } else { "0" }.into()));
    }
    if let Some(f) = &a.font {
        cells.push(("Char.Font", font_formula(f)));
    }
    if cells.is_empty() && a.italic.is_none() && a.underline.is_none() {
        return Err(OfficeError::InvalidArgument(
            "give at least one field to change".into(),
        ));
    }
    let page = page(app, a.page)?;
    let shape = shape_by_id(&page, a.id)?;
    undo_scope(app, "OctoAgent: style shape", || {
        for (cell, formula) in &cells {
            set_formula(&shape, cell, formula)?;
        }
        if a.italic.is_some() || a.underline.is_some() {
            let rows = shape
                .get("RowCount", &[Arg::I32(VIS_SECTION_CHARACTER)])
                .map(|o| o.value().as_i64().unwrap_or(1))
                .unwrap_or(1);
            for row in 0..rows.max(1) {
                let cell = cell_src(&shape, VIS_SECTION_CHARACTER, row, VIS_CHAR_STYLE)?;
                let mut style = cell.val("ResultIU")?.as_f64().unwrap_or(0.0) as i64;
                for (on, bit) in [(a.italic, STYLE_ITALIC), (a.underline, STYLE_UNDERLINE)] {
                    match on {
                        Some(true) => style |= bit,
                        Some(false) => style &= !bit,
                        None => {}
                    }
                }
                cell.put("FormulaU", Arg::Str(&style.to_string()))?;
            }
        }
        Ok(())
    })?;
    let changed: Vec<&str> = cells.iter().map(|(c, _)| *c).collect();
    Ok(Done::new(ok(&[("id", json!(a.id)), ("changed", json!(changed))])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(v: Value) -> FormatTextArgs {
        args(&v).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn text_ranges_come_from_start_length_or_find() {
        let a = fmt(json!({"id": 1, "start": 7, "length": 5, "bold": true}));
        assert_eq!(ranges("Hello World", &a).ok(), Some(vec![(6, 11)]));
        let a = fmt(json!({"id": 1, "find": "o", "all": true, "bold": true}));
        assert_eq!(ranges("Hello World", &a).ok(), Some(vec![(4, 5), (7, 8)]));
        let a = fmt(json!({"id": 1, "find": "你好", "bold": true}));
        assert_eq!(ranges("Hi 你好", &a).ok(), Some(vec![(3, 5)]));
        let a = fmt(json!({"id": 1, "start": 9, "length": 5, "bold": true}));
        assert!(ranges("Hello World", &a).is_err());
        let a = fmt(json!({"id": 1, "find": "x", "bold": true}));
        assert!(ranges("Hello", &a).is_err());
        let a = fmt(json!({"id": 1, "all": true, "bold": true}));
        assert!(ranges("Hello", &a).is_err());
    }

    #[test]
    fn data_labels_become_row_names() {
        assert_eq!(row_name("Owner"), "Owner");
        assert_eq!(row_name("Due date"), "Due_date");
        assert_eq!(row_name("负责人"), "负责人");
        assert_eq!(row_name("2026"), "P_2026");
    }

    #[test]
    fn dashes_and_arrows_have_names() {
        assert_eq!(dash("dashed").ok(), Some("2"));
        assert!(dash("wavy").is_err());
        assert_eq!(arrow("triangle").ok(), Some("13"));
        assert!(arrow("big").is_err());
    }
}
