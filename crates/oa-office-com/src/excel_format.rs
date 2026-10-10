//! Excel cell formats (`CellFormat` v2) and text inside a cell (S2).
//!
//! Two ways in. `format_cells` sets what a cell is — number format, font, fill, borders edge by
//! edge, alignment, indent, merging, row heights and column widths — through `Range` and its
//! `Font`, `Interior` and `Borders(i)`. A text target (`{"target":"text","in":{"target":"range",
//! "address":"B3"},"find":{"text":"合计"}}`, or `{"target":"find","text":"合计"}`) reaches part
//! of a cell's text through `Range.Characters(Start, Length).Font`: a line of the cell, a match, or
//! characters — Excel can do that for literal text only, not for a formula's or a number's result,
//! and says so.
//!
//! Every change is journalled before it is made ([`crate::excel_edit::capture_prop`]): the
//! properties are read on the whole range when they are uniform and cell by cell when they are
//! not, and inside a cell whose text mixes formats, run by run — so an undo puts back exactly the
//! formatting the user had. Relative sizes (`size_steps`, `size_delta`) start from each cell's —
//! each run's — own size.

use oa_office::excelkit::plan_cell_spans;
use oa_office::format_caps::{self, EXCEL};
use oa_office::ladder::{self, SizeName};
use oa_office::{
    Alignment, BorderEdge, BorderLine, BorderWeight, CellFormat, ChangeAction, Color, InsertAt, OfficeError,
    Target, TextFormat, TextSpan, UnderlineStyle, VerticalAlign, textspan,
};
use serde_json::{Map, Value, json};

use crate::dispatch::{Arg, Dispatch};
use crate::excel_edit::{
    AlertsOff, Entry, Outcome, PROP_ITEMS, Snapshot, Unit, address_of, capture, capture_prop, cell_text,
    describe, range_at, range_of, sheet_name_of,
};
use crate::session::Session;

/// `XlHAlign`.
const XL_LEFT: i32 = -4131;
const XL_CENTER: i32 = -4108;
const XL_RIGHT: i32 = -4152;
const XL_JUSTIFY: i32 = -4130;
const XL_DISTRIBUTED: i32 = -4117;
const XL_GENERAL: i32 = 1;
/// `XlVAlign`.
const XL_TOP: i32 = -4160;
const XL_BOTTOM: i32 = -4107;
/// `XlLineStyle`.
const XL_CONTINUOUS: i32 = 1;
const XL_DASH: i32 = -4115;
const XL_DOT: i32 = -4118;
const XL_DASH_DOT: i32 = 4;
const XL_DOUBLE: i32 = -4119;
const XL_LINE_STYLE_NONE: i32 = -4142;
/// `XlBorderWeight`.
const XL_HAIRLINE: i32 = 1;
const XL_THIN: i32 = 2;
const XL_MEDIUM: i32 = -4138;
const XL_THICK: i32 = 4;
/// `XlBordersIndex`.
const XL_DIAGONAL_DOWN: i32 = 5;
const XL_DIAGONAL_UP: i32 = 6;
const XL_EDGE_LEFT: i32 = 7;
const XL_EDGE_TOP: i32 = 8;
const XL_EDGE_BOTTOM: i32 = 9;
const XL_EDGE_RIGHT: i32 = 10;
const XL_INSIDE_VERTICAL: i32 = 11;
const XL_INSIDE_HORIZONTAL: i32 = 12;
/// `XlPattern`.
const XL_SOLID: i32 = 1;
const XL_PATTERN_LINEAR_GRADIENT: i32 = 4000;
/// `XlUnderlineStyle`.
const XL_UNDERLINE_SINGLE: i32 = 2;
const XL_UNDERLINE_DOUBLE: i32 = -4119;
const XL_UNDERLINE_NONE: i32 = -4142;
/// Most cells a block of a text target may hold (its values are read in one call).
const SPAN_CELLS: i64 = 100_000;
/// Most characters of one cell read character by character (runs of mixed formatting).
const RUN_CHARS: i64 = 1_000;
/// Most cells a format read lists.
const FORMAT_READ_CELLS: i64 = 200;
/// The `Font` members that can differ inside one cell's text.
const RUN_MEMBERS: [&str; 9] = [
    "Name",
    "Size",
    "Bold",
    "Italic",
    "Underline",
    "Strikethrough",
    "Superscript",
    "Subscript",
    "Color",
];

/// Refuse a target Excel cannot resolve before anything changes (called for every operation).
pub(crate) fn check_target(target: &Target) -> Result<(), OfficeError> {
    match target {
        Target::Selection | Target::Range { .. } | Target::Find { .. } => Ok(()),
        // The whole active sheet only as the container of a text target: an op on all of it (a
        // delete would empty it) names its range, and `catalog::TARGETS` lists no Excel document.
        Target::Document => Err(OfficeError::Unsupported(
            "Excel has no document target; name the cells with a range target (or search the active sheet with find / text)"
                .into(),
        )),
        Target::Text { within, .. } => {
            if !matches!(
                within.as_ref(),
                Target::Range { .. } | Target::Selection | Target::Document
            ) {
                return Err(OfficeError::InvalidArgument(format!(
                    "Excel: a text target's \"in\" is a range, the selection or the document (the active sheet), not {}",
                    within.kind()
                )));
            }
            let (_, span) = target.text_span().unwrap_or((target, TextSpan::default()));
            if span.sentence.is_some() || span.word.is_some() {
                return Err(OfficeError::InvalidArgument(
                    "Excel: sentence and word do not apply inside a cell; use find, paragraph (a line of the cell) or chars"
                        .into(),
                ));
            }
            Ok(())
        }
        other => Err(OfficeError::Unsupported(format!(
            "Excel has no {} target; use range, selection, find or text",
            other.kind()
        ))),
    }
}

/// A target that names text inside cells rather than whole cells.
pub(crate) fn is_span_target(target: &Target) -> bool {
    matches!(target, Target::Find { .. } | Target::Text { .. })
}

// ---------------------------------------------------------------------------
// Cell formats
// ---------------------------------------------------------------------------

/// `format_cells`: every field given, each journalled first. Returns warnings for the model.
#[allow(clippy::too_many_lines)] // one block per CellFormat field
pub(crate) fn format_cells(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    format: &CellFormat,
    shots: &mut Snapshot,
) -> Result<Vec<String>, OfficeError> {
    format.validate().map_err(OfficeError::InvalidArgument)?;
    let range = range_at(s, sheet, address)?;
    let one_cell = range.int("Count").unwrap_or(1) <= 1;
    let mut warnings = Vec::new();
    if let Some(number_format) = &format.number_format {
        capture_prop(
            shots,
            &range,
            None,
            "NumberFormat",
            Unit::Cells,
            "a number format",
        );
        range
            .put("NumberFormat", Arg::Str(number_format))
            .map_err(|e| e.with_note(&format!("“{number_format}” is not a number format Excel accepts")))?;
    }
    if let Some(text) = &format.text {
        format_range_font(&range, text, shots, "the font")?;
    }
    if format.fill.is_some() || format.gradient.is_some() {
        // Captured in this order so the undo sets the colour before the pattern: a colour makes
        // the pattern solid, and a cell that had no fill gets its "none" back last.
        capture_prop(shots, &range, Some("Interior"), "Pattern", Unit::Cells, "a fill");
        capture_prop(shots, &range, Some("Interior"), "Color", Unit::Cells, "a fill");
        let interior = range.obj("Interior")?;
        if let Some(fill) = format.fill {
            // A cell with no fill has `xlPatternNone`; setting the colour alone would leave it
            // invisible, so the pattern is made solid first.
            interior.put("Pattern", Arg::I32(XL_SOLID))?;
            interior.put("Color", Arg::I32(fill.bgr()))?;
        }
        if let Some([from, to]) = format.gradient {
            interior.put("Pattern", Arg::I32(XL_PATTERN_LINEAR_GRADIENT))?;
            let gradient = interior.obj("Gradient")?;
            let _ = gradient.put("Degree", Arg::I32(0));
            let stops = gradient.obj("ColorStops")?;
            stops.call("Clear", &[])?;
            for (position, color) in [(0.0, from), (1.0, to)] {
                stops
                    .call("Add", &[Arg::F64(position)])?
                    .object("Add")?
                    .put("Color", Arg::I32(color.bgr()))?;
            }
        }
    }
    if let Some(weight) = format.border {
        let edges = edges_of(BorderEdge::All, one_cell);
        capture_borders(shots, &range, &edges);
        let borders = range.obj("Borders")?;
        match border_weight(weight) {
            // Assigning to the `Borders` collection sets every edge of the range at once.
            Some(w) => {
                borders.put("LineStyle", Arg::I32(XL_CONTINUOUS))?;
                borders.put("Weight", Arg::I32(w))?;
                if let Some(color) = format.border_color {
                    borders.put("Color", Arg::I32(color.bgr()))?;
                }
            }
            None => borders.put("LineStyle", Arg::I32(XL_LINE_STYLE_NONE))?,
        }
    }
    for b in &format.borders {
        let edges = edges_of(b.edge, one_cell);
        capture_borders(shots, &range, &edges);
        for index in edges {
            let border = range.call("Borders", &[Arg::I32(index)])?.object("Borders")?;
            if b.style == Some(BorderLine::None) || b.weight == Some(BorderWeight::None) {
                border.put("LineStyle", Arg::I32(XL_LINE_STYLE_NONE))?;
                continue;
            }
            border.put(
                "LineStyle",
                Arg::I32(line_style(b.style.unwrap_or(BorderLine::Continuous))),
            )?;
            if b.style != Some(BorderLine::Double) {
                let w = b.weight.and_then(border_weight).unwrap_or(XL_THIN);
                border.put("Weight", Arg::I32(w))?;
            }
            if let Some(color) = b.color {
                border.put("Color", Arg::I32(color.bgr()))?;
            }
        }
    }
    if let Some(align) = format.h_align {
        capture_prop(
            shots,
            &range,
            None,
            "HorizontalAlignment",
            Unit::Cells,
            "the alignment",
        );
        range.put("HorizontalAlignment", Arg::I32(h_align_code(align)))?;
    }
    if let Some(align) = format.v_align {
        capture_prop(
            shots,
            &range,
            None,
            "VerticalAlignment",
            Unit::Cells,
            "the alignment",
        );
        range.put("VerticalAlignment", Arg::I32(v_align_code(align)))?;
    }
    if let Some(indent) = format.indent {
        // An indent moves "general" text to the left, so the alignment is journalled too.
        capture_prop(
            shots,
            &range,
            None,
            "HorizontalAlignment",
            Unit::Cells,
            "the alignment",
        );
        capture_prop(shots, &range, None, "IndentLevel", Unit::Cells, "the indent");
        if format.h_align.is_none()
            && matches!(
                range.val("HorizontalAlignment").ok().and_then(|v| v.as_i64()),
                Some(1 | -4108) | None
            )
        {
            range.put("HorizontalAlignment", Arg::I32(XL_LEFT))?;
        }
        range.put("IndentLevel", Arg::I32(i32::from(indent)))?;
    }
    if let Some(wrap) = format.wrap {
        capture_prop(shots, &range, None, "WrapText", Unit::Cells, "wrapping");
        range.put("WrapText", Arg::Bool(wrap))?;
    }
    if let Some(shrink) = format.shrink_to_fit {
        capture_prop(shots, &range, None, "ShrinkToFit", Unit::Cells, "shrink to fit");
        range.put("ShrinkToFit", Arg::Bool(shrink))?;
    }
    if let Some(deg) = format.orientation_deg {
        capture_prop(shots, &range, None, "Orientation", Unit::Cells, "the text angle");
        range.put("Orientation", Arg::I32(deg))?;
    }
    if let Some(merge) = format.merge {
        warnings.extend(merge_cells(s, &range, merge, shots)?);
    }
    if let Some(height) = format.row_height_pt {
        capture_prop(shots, &range, None, "RowHeight", Unit::Rows, "row heights");
        range.put("RowHeight", Arg::F64(f64::from(height)))?;
    }
    if let Some(width) = format.column_width_chars.or(format.column_width) {
        // `Range.ColumnWidth` is in characters of the standard font, not points — Excel's own unit
        // for column width, and the one the number in a request means.
        capture_prop(shots, &range, None, "ColumnWidth", Unit::Columns, "column widths");
        range.put("ColumnWidth", Arg::F64(f64::from(width)))?;
    }
    if format.autofit == Some(true) {
        // AutoFit after the width so an explicit width plus autofit behaves like the ribbon does.
        capture_prop(shots, &range, None, "ColumnWidth", Unit::Columns, "column widths");
        range.obj("EntireColumn")?.call("AutoFit", &[])?;
    }
    if format.autofit_rows == Some(true) {
        capture_prop(shots, &range, None, "RowHeight", Unit::Rows, "row heights");
        range.obj("EntireRow")?.call("AutoFit", &[])?;
    }
    Ok(warnings)
}

/// Merge (or unmerge) a range, journalling the merged areas it had and, for a merge, its values
/// (Excel keeps only the top-left one).
fn merge_cells(
    s: &Session,
    range: &Dispatch,
    merge: bool,
    shots: &mut Snapshot,
) -> Result<Vec<String>, OfficeError> {
    let mut warnings = Vec::new();
    let before = range.val("MergeCells").ok();
    if merge {
        capture(shots, range, "merging cells");
    }
    if before == Some(Value::Bool(false)) {
        capture_prop(shots, range, None, "MergeCells", Unit::Cells, "merging");
    } else {
        // Some areas were merged already: each comes back merged after the whole range is split.
        let mut areas: Vec<String> = Vec::new();
        if let Ok(cells) = range.obj("Cells") {
            let count = cells.int("Count").unwrap_or(0);
            if count > PROP_ITEMS {
                shots.note("the merged areas of a large range are not put back by an undo");
            } else {
                for i in 1..=count {
                    let Some(cell) = cells
                        .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                        .ok()
                        .and_then(|o| o.object("Item").ok())
                    else {
                        continue;
                    };
                    if cell.boolean("MergeCells").unwrap_or(false)
                        && let Some(area) = cell.obj("MergeArea").ok().and_then(|a| address_of(&a))
                        && !areas.contains(&area)
                    {
                        areas.push(area);
                    }
                }
            }
        }
        let sheet = sheet_name_of(range).unwrap_or_default();
        for area in &areas {
            if let Ok(a) = range_at(s, Some(&sheet), area) {
                capture_prop(shots, &a, None, "MergeCells", Unit::Cells, "merging");
            }
        }
        if let Some(whole) = address_of(range) {
            shots.push(Entry::Prop(crate::excel_edit::prop_shot(
                &sheet,
                &whole,
                None,
                "MergeCells",
                Value::Bool(false),
            )));
        }
    }
    let _alerts = AlertsOff::new(&s.application);
    if merge {
        let filled = range
            .val("Value2")
            .ok()
            .and_then(|v| v.as_array().cloned())
            .map_or(0, |rows| {
                rows.iter()
                    .filter_map(Value::as_array)
                    .flatten()
                    .filter(|v| !v.is_null() && v.as_str() != Some(""))
                    .count()
            });
        if filled > 1 {
            warnings.push("merging kept only the top-left value; the others are back after an undo".into());
        }
        range.call("Merge", &[])?;
    } else {
        range.call("UnMerge", &[])?;
    }
    Ok(warnings)
}

/// `XlBordersIndex` of the edges a border names.
fn edges_of(edge: BorderEdge, one_cell: bool) -> Vec<i32> {
    let inside: &[i32] = if one_cell {
        &[]
    } else {
        &[XL_INSIDE_VERTICAL, XL_INSIDE_HORIZONTAL]
    };
    let outline = [XL_EDGE_LEFT, XL_EDGE_TOP, XL_EDGE_BOTTOM, XL_EDGE_RIGHT];
    match edge {
        BorderEdge::All => outline.iter().chain(inside).copied().collect(),
        BorderEdge::Outline => outline.to_vec(),
        BorderEdge::Inside => inside.to_vec(),
        BorderEdge::Top => vec![XL_EDGE_TOP],
        BorderEdge::Bottom => vec![XL_EDGE_BOTTOM],
        BorderEdge::Left => vec![XL_EDGE_LEFT],
        BorderEdge::Right => vec![XL_EDGE_RIGHT],
        BorderEdge::InsideHorizontal if one_cell => Vec::new(),
        BorderEdge::InsideHorizontal => vec![XL_INSIDE_HORIZONTAL],
        BorderEdge::InsideVertical if one_cell => Vec::new(),
        BorderEdge::InsideVertical => vec![XL_INSIDE_VERTICAL],
        BorderEdge::DiagonalDown => vec![XL_DIAGONAL_DOWN],
        BorderEdge::DiagonalUp => vec![XL_DIAGONAL_UP],
    }
}

/// Journal the edges' line style, weight and colour (in that order, so the undo sets the colour
/// and weight before the style that may remove the line again).
fn capture_borders(shots: &mut Snapshot, range: &Dispatch, edges: &[i32]) {
    for index in edges {
        let path = format!("Borders({index})");
        for member in ["LineStyle", "Weight", "Color"] {
            capture_prop(shots, range, Some(&path), member, Unit::Cells, "borders");
        }
    }
}

/// `XlBorderWeight` of a border; `None` means "no border" (the lines are removed).
pub(crate) fn border_weight(border: BorderWeight) -> Option<i32> {
    match border {
        BorderWeight::Hairline => Some(XL_HAIRLINE),
        BorderWeight::Thin => Some(XL_THIN),
        BorderWeight::Medium => Some(XL_MEDIUM),
        BorderWeight::Thick => Some(XL_THICK),
        BorderWeight::None => None,
    }
}

/// `XlLineStyle` of a border line.
fn line_style(line: BorderLine) -> i32 {
    match line {
        BorderLine::Continuous => XL_CONTINUOUS,
        BorderLine::Dash => XL_DASH,
        BorderLine::Dot => XL_DOT,
        BorderLine::DashDot => XL_DASH_DOT,
        BorderLine::Double => XL_DOUBLE,
        BorderLine::None => XL_LINE_STYLE_NONE,
    }
}

/// `XlHAlign` of an alignment.
pub(crate) fn h_align_code(align: Alignment) -> i32 {
    match align {
        Alignment::Left => XL_LEFT,
        Alignment::Center => XL_CENTER,
        Alignment::Right => XL_RIGHT,
        Alignment::Justify => XL_JUSTIFY,
        Alignment::Distribute => XL_DISTRIBUTED,
    }
}

/// `XlVAlign` of a vertical alignment.
fn v_align_code(align: VerticalAlign) -> i32 {
    match align {
        VerticalAlign::Top => XL_TOP,
        VerticalAlign::Center => XL_CENTER,
        VerticalAlign::Justify => XL_JUSTIFY,
        VerticalAlign::Bottom => XL_BOTTOM,
    }
}

fn h_align_name(code: i64) -> Option<&'static str> {
    Some(match i32::try_from(code).ok()? {
        XL_LEFT => "left",
        XL_CENTER => "center",
        XL_RIGHT => "right",
        XL_JUSTIFY => "justify",
        XL_DISTRIBUTED => "distribute",
        XL_GENERAL => "general",
        _ => return None,
    })
}

fn v_align_name(code: i64) -> Option<&'static str> {
    Some(match i32::try_from(code).ok()? {
        XL_TOP => "top",
        XL_CENTER => "center",
        XL_JUSTIFY => "justify",
        XL_BOTTOM => "bottom",
        XL_DISTRIBUTED => "distribute",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------

/// The `Font` members a format changes, in the order they are journalled.
fn font_members(format: &TextFormat) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut add = |set: bool, member: &'static str| {
        if set && !out.contains(&member) {
            out.push(member);
        }
    };
    add(format.font.is_some(), "Name");
    add(format.size_spec().is_some(), "Size");
    add(format.bold.is_some(), "Bold");
    add(format.italic.is_some(), "Italic");
    add(format.underline.is_some(), "Underline");
    add(format.strike.is_some(), "Strikethrough");
    // Superscript and subscript switch each other off.
    add(
        format.superscript.is_some() || format.subscript.is_some(),
        "Superscript",
    );
    add(
        format.superscript.is_some() || format.subscript.is_some(),
        "Subscript",
    );
    add(format.color.is_some(), "Color");
    out
}

/// Set the fields of `format` on a `Font` object, `size` already resolved.
fn set_font(font: &Dispatch, format: &TextFormat, size: Option<f32>) -> Result<(), OfficeError> {
    if let Some(name) = &format.font {
        font.put("Name", Arg::Str(name))?;
    }
    if let Some(size) = size {
        format_caps::check_size(size, &EXCEL)?;
        font.put("Size", Arg::F64(f64::from(size)))?;
    }
    if let Some(bold) = format.bold {
        font.put("Bold", Arg::Bool(bold))?;
    }
    if let Some(italic) = format.italic {
        font.put("Italic", Arg::Bool(italic))?;
    }
    if let Some(underline) = format.underline {
        let style = match underline.style() {
            UnderlineStyle::Single => XL_UNDERLINE_SINGLE,
            UnderlineStyle::Double => XL_UNDERLINE_DOUBLE,
            UnderlineStyle::None => XL_UNDERLINE_NONE,
            // Refused by the batch's preflight (format_caps::EXCEL); kept as a guard.
            other => {
                return Err(OfficeError::Unsupported(format!(
                    "Excel cannot set underline \"{other}\"; use single, double or none"
                )));
            }
        };
        font.put("Underline", Arg::I32(style))?;
    }
    if let Some(strike) = format.strike {
        font.put("Strikethrough", Arg::Bool(strike))?;
    }
    if let Some(sup) = format.superscript {
        font.put("Superscript", Arg::Bool(sup))?;
    }
    if let Some(sub) = format.subscript {
        font.put("Subscript", Arg::Bool(sub))?;
    }
    if let Some(color) = format.color {
        // `Font.Color` is a COLORREF (`&HBBGGRR`), like every Excel colour property.
        font.put("Color", Arg::I32(color.bgr()))?;
    }
    Ok(())
}

/// The size a format gives text that is `current` points now.
fn resolve_size(format: &TextFormat, current: Option<f64>) -> Result<Option<f32>, OfficeError> {
    let Some(spec) = format.size_spec() else {
        return Ok(None);
    };
    #[allow(clippy::cast_possible_truncation)] // font sizes are small
    let current = current.unwrap_or(11.0) as f32;
    ladder::resolve(current, spec)
        .map(Some)
        .map_err(OfficeError::InvalidArgument)
}

/// Format a `Font` object that is not a cell's (a chart title's): relative sizes from its size.
pub(crate) fn format_font_object(font: &Dispatch, format: &TextFormat) -> Result<(), OfficeError> {
    format_caps::check_text(format, &EXCEL)?;
    let current = font.val("Size").ok().and_then(|v| v.as_f64());
    set_font(font, format, resolve_size(format, current)?)
}

/// Format the font of whole cells: journal the members first (run by run inside cells that mix
/// formats), then set them — relative sizes cell by cell when the cells differ.
pub(crate) fn format_range_font(
    range: &Dispatch,
    format: &TextFormat,
    shots: &mut Snapshot,
    what: &str,
) -> Result<(), OfficeError> {
    format_caps::check_text(format, &EXCEL)?;
    let members = font_members(format);
    capture_font(shots, range, &members, what);
    apply_range_font(range, format)
}

fn apply_range_font(range: &Dispatch, format: &TextFormat) -> Result<(), OfficeError> {
    let relative = format.size_spec().is_some_and(|s| s.is_relative());
    let font = range.obj("Font")?;
    if !relative {
        let size = resolve_size(format, None)?;
        return set_font(&font, format, size);
    }
    if let Some(current) = font.val("Size")?.as_f64() {
        return set_font(&font, format, resolve_size(format, Some(current))?);
    }
    // Sizes differ: cell by cell, and run by run inside a cell that mixes them.
    let cells = range.obj("Cells")?;
    let count = cells.int("Count")?;
    if count > PROP_ITEMS {
        return Err(OfficeError::InvalidArgument(format!(
            "the {count} cells mix font sizes; size_steps and size_delta work on at most {PROP_ITEMS} such cells at once — give a size, or a smaller range"
        )));
    }
    for i in 1..=count {
        let cell = cells
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")?;
        let cell_font = cell.obj("Font")?;
        match cell_font.val("Size")?.as_f64() {
            Some(current) => set_font(&cell_font, format, resolve_size(format, Some(current))?)?,
            None => {
                let length = cell.obj("Characters")?.int("Count")?;
                format_part(&cell, 1, length, format)?;
            }
        }
    }
    Ok(())
}

/// Format characters `start`..`start + len` (1-based UTF-16 positions, Excel's own) of one cell,
/// a relative size run by run.
fn format_part(cell: &Dispatch, start: i64, len: i64, format: &TextFormat) -> Result<(), OfficeError> {
    let chars = characters(cell, start, len)?;
    let font = chars.obj("Font")?;
    let relative = format.size_spec().is_some_and(|s| s.is_relative());
    if !relative {
        return set_font(&font, format, resolve_size(format, None)?);
    }
    if let Some(current) = font.val("Size")?.as_f64() {
        return set_font(&font, format, resolve_size(format, Some(current))?);
    }
    if len > RUN_CHARS {
        return Err(OfficeError::InvalidArgument(format!(
            "this text mixes font sizes over {len} characters; size_steps works on at most {RUN_CHARS} of them"
        )));
    }
    let sizes: Vec<Value> = (start..start + len)
        .map(|i| {
            characters(cell, i, 1)
                .and_then(|c| c.obj("Font"))
                .and_then(|f| f.val("Size"))
                .unwrap_or(Value::Null)
        })
        .collect();
    for (offset, run, size) in runs_of(&sizes) {
        let part = characters(cell, start + offset, run)?.obj("Font")?;
        set_font(&part, format, resolve_size(format, size.as_f64())?)?;
    }
    Ok(())
}

/// `Range.Characters(Start, Length)`.
fn characters(cell: &Dispatch, start: i64, len: i64) -> Result<Dispatch, OfficeError> {
    cell.get(
        "Characters",
        &[
            Arg::I32(i32::try_from(start).unwrap_or(1)),
            Arg::I32(i32::try_from(len).unwrap_or(1)),
        ],
    )?
    .object("Characters")
}

/// Runs of equal values: `(offset, length, value)`, offsets 0-based.
fn runs_of(values: &[Value]) -> Vec<(i64, i64, Value)> {
    let mut out: Vec<(i64, i64, Value)> = Vec::new();
    for (i, v) in values.iter().enumerate() {
        let i = i64::try_from(i).unwrap_or(0);
        match out.last_mut() {
            Some((_, len, last)) if last == v => *len += 1,
            _ => out.push((i, 1, v.clone())),
        }
    }
    out
}

/// Journal `members` of the range's font: on the whole range when uniform, per cell otherwise,
/// and run by run inside a cell whose text mixes them.
fn capture_font(shots: &mut Snapshot, range: &Dispatch, members: &[&str], what: &str) {
    let Ok(font) = range.obj("Font") else {
        shots.note(format!("{what}: Excel would not read the font"));
        return;
    };
    let one = range.int("Count").unwrap_or(2) == 1;
    for member in members {
        match font.val(member) {
            Ok(v) if !v.is_null() => capture_prop(shots, range, Some("Font"), member, Unit::Cells, what),
            Ok(_) if one => capture_runs(shots, range, member, what),
            Ok(_) => {
                let Ok(cells) = range.obj("Cells") else { continue };
                let count = cells.int("Count").unwrap_or(i64::MAX);
                if count > PROP_ITEMS {
                    shots.note(format!(
                        "{what}: the {count} cells mix {member}; more than the {PROP_ITEMS} kept for undo"
                    ));
                    continue;
                }
                for i in 1..=count {
                    let Some(cell) = cells
                        .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                        .ok()
                        .and_then(|o| o.object("Item").ok())
                    else {
                        continue;
                    };
                    let mixed = cell
                        .obj("Font")
                        .and_then(|f| f.val(member))
                        .is_ok_and(|v| v.is_null());
                    if mixed {
                        capture_runs(shots, &cell, member, what);
                    } else {
                        capture_prop(shots, &cell, Some("Font"), member, Unit::Cells, what);
                    }
                }
            }
            Err(_) => shots.note(format!("{what}: Excel would not read the font's {member}")),
        }
    }
}

/// Journal one font member of one cell run by run.
fn capture_runs(shots: &mut Snapshot, cell: &Dispatch, member: &str, what: &str) {
    let length = cell.obj("Characters").and_then(|c| c.int("Count")).unwrap_or(0);
    if length > RUN_CHARS {
        shots.note(format!(
            "{what}: a cell of {length} characters with mixed {member} is not put back by an undo"
        ));
        return;
    }
    let (Some(sheet), Some(address)) = (sheet_name_of(cell), address_of(cell)) else {
        return;
    };
    let values: Vec<Value> = (1..=length)
        .map(|i| {
            characters(cell, i, 1)
                .and_then(|c| c.obj("Font"))
                .and_then(|f| f.val(member))
                .unwrap_or(Value::Null)
        })
        .collect();
    for (offset, run, value) in runs_of(&values) {
        if value.is_null() {
            continue;
        }
        let path = format!("Characters({},{run}).Font", offset + 1);
        shots.push(Entry::Prop(crate::excel_edit::prop_shot(
            &sheet,
            &address,
            Some(&path),
            member,
            value,
        )));
    }
}

// ---------------------------------------------------------------------------
// Text inside cells
// ---------------------------------------------------------------------------

/// Part of one cell's text.
pub(crate) struct CellSpan {
    pub(crate) cell: Dispatch,
    pub(crate) address: String,
    /// The cell's text (a string constant, or a number or formula result as Excel holds it).
    pub(crate) text: String,
    /// The cell holds literal text (no formula, a string value): only such text can be
    /// formatted in part.
    pub(crate) literal: bool,
    /// Characters, 0-based.
    pub(crate) start: usize,
    pub(crate) len: usize,
}

impl CellSpan {
    fn whole(&self) -> bool {
        self.start == 0 && self.len == self.text.chars().count()
    }

    /// 1-based UTF-16 start and length, as `Characters` counts.
    fn utf16(&self) -> (i64, i64) {
        let a = textspan::char_to_utf16(&self.text, self.start).unwrap_or(0);
        let b = textspan::char_to_utf16(&self.text, self.start + self.len).unwrap_or(a);
        (
            i64::try_from(a).unwrap_or(0) + 1,
            i64::try_from(b - a).unwrap_or(0),
        )
    }

    fn part(&self) -> String {
        self.text.chars().skip(self.start).take(self.len).collect()
    }
}

/// The container block and the refinements of a span target.
fn container_of(s: &Session, target: &Target) -> Result<(Dispatch, TextSpan), OfficeError> {
    match target {
        Target::Find { text, occurrence } => Ok((
            s.document
                .obj("ActiveSheet")?
                .obj("UsedRange")
                .map_err(|_| {
                    OfficeError::InvalidArgument(
                        "a find target searches the active sheet, which is a chart sheet now; name the sheet with a text target: {\"target\":\"text\",\"in\":{\"target\":\"range\",\"sheet\":\"…\",\"address\":\"A1:D20\"},\"find\":{\"text\":\"…\"}}"
                            .into(),
                    )
                })?,
            TextSpan {
                find: Some(oa_office::FindSpan {
                    text: text.clone(),
                    occurrence: *occurrence,
                    all: false,
                    match_case: false,
                    whole_word: false,
                }),
                ..TextSpan::default()
            },
        )),
        Target::Text { .. } => {
            check_target(target)?;
            let (within, span) = target
                .text_span()
                .ok_or_else(|| OfficeError::InvalidArgument("not a text target".into()))?;
            let mut block = range_of(s, within)?;
            if let Some([row, column]) = span.cell {
                let rows = block.obj("Rows")?.int("Count")?;
                let columns = block.obj("Columns")?.int("Count")?;
                if i64::from(row) > rows || i64::from(column) > columns {
                    return Err(OfficeError::InvalidArgument(format!(
                        "cell [{row}, {column}] is outside {} ({rows} rows × {columns} columns)",
                        address_of(&block).unwrap_or_default()
                    )));
                }
                block = block
                    .get(
                        "Cells",
                        &[
                            Arg::I32(i32::try_from(row).unwrap_or(1)),
                            Arg::I32(i32::try_from(column).unwrap_or(1)),
                        ],
                    )?
                    .object("Cells")?;
            }
            Ok((block, span))
        }
        other => Err(OfficeError::InvalidArgument(format!(
            "{} is not a text target",
            other.kind()
        ))),
    }
}

/// Every span a text or find target selects, in reading order.
pub(crate) fn resolve_spans(s: &Session, target: &Target) -> Result<Vec<CellSpan>, OfficeError> {
    let (block, span) = container_of(s, target)?;
    let count = block.int("Count")?;
    if count > SPAN_CELLS {
        return Err(OfficeError::InvalidArgument(format!(
            "{} has {count} cells; a text target searches at most {SPAN_CELLS} — give a smaller range",
            address_of(&block).unwrap_or_default()
        )));
    }
    let columns = usize::try_from(block.obj("Columns")?.int("Count")?)
        .unwrap_or(1)
        .max(1);
    let values = block.val("Value2")?;
    let rows: Vec<Vec<Value>> = match values {
        Value::Array(rows) => rows
            .into_iter()
            .map(|r| r.as_array().cloned().unwrap_or_default())
            .collect(),
        scalar => vec![vec![scalar]],
    };
    let top = block.int("Row")?;
    let left = block.int("Column")?;
    // Non-empty cells in reading order: (row offset, column offset, text, literal). A search
    // reads a number, date or percentage the way the cell shows it (as the find read does).
    let mut cells: Vec<(usize, usize, String, bool)> = Vec::new();
    let searched: Option<std::collections::HashMap<(usize, usize), String>> = span.find.as_ref().map(|f| {
        crate::excel_edit::displayed_hits(&block, &rows, &f.text, f.match_case)
            .0
            .into_iter()
            .map(|(r, c, t)| ((r, c), t))
            .collect()
    });
    for (r, row) in rows.iter().enumerate() {
        for (c, v) in row.iter().enumerate().take(columns) {
            let text = match (&searched, v.is_string()) {
                (Some(shown), false) => shown.get(&(r, c)).cloned().unwrap_or_default(),
                _ => cell_text(v),
            };
            if !text.is_empty() {
                cells.push((r, c, text, v.is_string()));
            }
        }
    }
    let labels: Vec<(String, String)> = cells
        .iter()
        .map(|(r, c, text, _)| {
            let column = u32::try_from(left).unwrap_or(1) + u32::try_from(*c).unwrap_or(0);
            let row = u32::try_from(top).unwrap_or(1) + u32::try_from(*r).unwrap_or(0);
            (crate::excel_edit::a1_of(column, row), text.clone())
        })
        .collect();
    if labels.is_empty() {
        return Err(OfficeError::InvalidArgument(format!(
            "{} holds no text",
            address_of(&block).unwrap_or_default()
        )));
    }
    let sheet = block.obj("Worksheet")?;
    let planned = plan_cell_spans(&labels, &span).map_err(|m| {
        if matches!(target, Target::Find { .. }) {
            // The find read lists every sheet; this target looks at the active one only.
            OfficeError::InvalidArgument(format!(
                "{m} on the active sheet “{}”; for another sheet use a text target such as {{\"target\":\"text\",\"in\":{{\"target\":\"range\",\"sheet\":\"…\",\"address\":\"A1:H200\"}},\"find\":{{\"text\":\"…\",\"occurrence\":2}}}} (occurrences counted as the find read counts them on that sheet)",
                sheet.string("Name").unwrap_or_default()
            ))
        } else {
            OfficeError::InvalidArgument(m)
        }
    })?;
    planned
        .into_iter()
        .map(|(i, start, len)| {
            let (address, text) = labels[i].clone();
            let cell = crate::excel_edit::range_in(&sheet, &address)?;
            // A string value from a formula is not literal text either.
            let literal = cells[i].3 && !cell.boolean("HasFormula").unwrap_or(true);
            Ok(CellSpan {
                cell,
                address,
                text,
                literal,
                start,
                len,
            })
        })
        .collect()
}

/// The cell of the first span (the step card's "locate").
pub(crate) fn first_span_cell(s: &Session, target: &Target) -> Result<Dispatch, OfficeError> {
    resolve_spans(s, target)?
        .into_iter()
        .next()
        .map(|span| span.cell)
        .ok_or_else(|| OfficeError::InvalidArgument("the target selects nothing".into()))
}

/// `format_text` on a text or find target: `Characters(…).Font` of each span (the cell's font
/// when the span is the whole cell).
pub(crate) fn format_spans(
    s: &Session,
    target: &Target,
    format: &TextFormat,
    shots: &mut Snapshot,
) -> Result<Outcome, OfficeError> {
    format_caps::check_text(format, &EXCEL)?;
    let spans = resolve_spans(s, target)?;
    for span in &spans {
        if !span.whole() && !span.literal {
            return Err(OfficeError::InvalidArgument(format!(
                "{} holds a formula or a number; Excel formats part of a cell only in literal text — format the whole cell (a range target) instead",
                span.address
            )));
        }
    }
    let members = font_members(format);
    let mut journalled: Vec<String> = Vec::new();
    let mut outcome = Outcome::at(describe(target));
    for span in &spans {
        if !journalled.contains(&span.address) {
            capture_font(shots, &span.cell, &members, "formatting text in a cell");
            journalled.push(span.address.clone());
        }
        if span.whole() {
            apply_range_font(&span.cell, format)?;
        } else {
            let (start, len) = span.utf16();
            format_part(&span.cell, start, len, format)?;
        }
        let sheet = sheet_name_of(&span.cell).unwrap_or_default();
        outcome = outcome.with(
            ChangeAction::Modified,
            json!({ "sheet": sheet, "range": span.address }),
            Some(format!("“{}”", span.part())),
        );
    }
    Ok(outcome)
}

/// `write_text` on a text or find target: the cell's text with the span replaced (or text added
/// before / after it). A cell holds one value, so the whole text is written again — formatting of
/// part of that cell is lost, which the result says.
pub(crate) fn write_spans(
    s: &Session,
    target: &Target,
    at: InsertAt,
    text: &str,
    format: Option<&TextFormat>,
    shots: &mut Snapshot,
) -> Result<Outcome, OfficeError> {
    if let Some(f) = format {
        format_caps::check_text(f, &EXCEL)?;
    }
    let spans = resolve_spans(s, target)?;
    let mut outcome = Outcome::at(describe(target));
    // Spans of one cell are applied from the last to the first so earlier offsets stay right.
    let mut order: Vec<usize> = (0..spans.len()).collect();
    order.sort_by(|a, b| {
        spans[*a]
            .address
            .cmp(&spans[*b].address)
            .then(spans[*b].start.cmp(&spans[*a].start))
    });
    let mut texts: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for i in order {
        let span = &spans[i];
        if span.cell.boolean("HasFormula").unwrap_or(false) {
            return Err(OfficeError::InvalidArgument(format!(
                "{} holds a formula; change the formula with set_formula instead",
                span.address
            )));
        }
        let current = texts
            .entry(span.address.clone())
            .or_insert_with(|| span.text.clone());
        let chars: Vec<char> = current.chars().collect();
        let (before, after) = match at {
            InsertAt::Replace => (span.start, span.start + span.len),
            InsertAt::Before | InsertAt::Start => (span.start, span.start),
            InsertAt::After | InsertAt::End => (span.start + span.len, span.start + span.len),
        };
        let mut next: String = chars[..before].iter().collect();
        next.push_str(text);
        next.extend(chars[after..].iter());
        *current = next;
    }
    let mut mixed = false;
    for span in &spans {
        let Some(new_text) = texts.remove(&span.address) else {
            continue;
        };
        // Writing the text again resets formatting of part of the cell. The runs are journalled
        // before the text, so the undo writes the text back first and then the runs over it.
        let runs: Vec<&str> = span.cell.obj("Font").map_or_else(
            |_| Vec::new(),
            |font| {
                RUN_MEMBERS
                    .iter()
                    .copied()
                    .filter(|m| font.val(m).is_ok_and(|v| v.is_null()))
                    .collect()
            },
        );
        if !runs.is_empty() {
            mixed = true;
            capture_font(shots, &span.cell, &runs, "writing text in a cell");
        }
        capture(shots, &span.cell, "writing text in a cell");
        span.cell.put("Value2", Arg::Str(&new_text))?;
        let sheet = sheet_name_of(&span.cell).unwrap_or_default();
        outcome = outcome.with(
            ChangeAction::Modified,
            json!({ "sheet": sheet, "range": span.address }),
            None,
        );
        if let Some(f) = format {
            // The written text is where the span was (replace, before) or after it.
            let start = match at {
                InsertAt::After | InsertAt::End => span.start + span.len,
                _ => span.start,
            };
            if spans.iter().filter(|o| o.address == span.address).count() == 1 {
                let probe = CellSpan {
                    cell: span.cell.clone(),
                    address: span.address.clone(),
                    text: new_text.clone(),
                    literal: true,
                    start,
                    len: text.chars().count(),
                };
                let (a, n) = probe.utf16();
                capture_font(shots, &span.cell, &font_members(f), "formatting written text");
                format_part(&span.cell, a, n, f)?;
            }
        }
        outcome.chars += text.chars().count() as u64;
    }
    if mixed {
        outcome.warnings.push(
            "the cell's text was written again, so formatting of part of it was reset (an undo puts it back)"
                .into(),
        );
    }
    Ok(outcome)
}

/// `delete` on a text or find target: the span's characters leave the cell's text.
pub(crate) fn delete_spans(
    s: &Session,
    target: &Target,
    shots: &mut Snapshot,
) -> Result<Outcome, OfficeError> {
    write_spans(s, target, InsertAt::Replace, "", None, shots)
}

// ---------------------------------------------------------------------------
// Reading formats
// ---------------------------------------------------------------------------

/// The `Font` fields of `font` as document.edit names them (booleans only when on).
fn font_json(font: &Dispatch) -> Map<String, Value> {
    let mut out = Map::new();
    if let Ok(name) = font.string("Name")
        && !name.is_empty()
    {
        out.insert("font".into(), json!(name));
    }
    if let Some(size) = font.val("Size").ok().and_then(|v| v.as_f64()) {
        out.insert("size".into(), json!(size));
        #[allow(clippy::cast_possible_truncation)] // font sizes are small
        if let Some(name) = SizeName::of_points(size as f32) {
            out.insert("size_name".into(), json!(name.as_str()));
        }
    }
    for (member, key) in [
        ("Bold", "bold"),
        ("Italic", "italic"),
        ("Strikethrough", "strike"),
        ("Superscript", "superscript"),
        ("Subscript", "subscript"),
    ] {
        if font.val(member).ok().and_then(|v| v.as_bool()) == Some(true) {
            out.insert(key.into(), json!(true));
        }
    }
    match font.val("Underline").ok().and_then(|v| v.as_i64()) {
        Some(2) => {
            out.insert("underline".into(), json!("single"));
        }
        Some(-4119) => {
            out.insert("underline".into(), json!("double"));
        }
        Some(4 | 5) => {
            out.insert("underline".into(), json!("accounting"));
        }
        _ => {}
    }
    if let Some(color) = font
        .val("Color")
        .ok()
        .and_then(|v| v.as_f64())
        .and_then(|c| Color::from_bgr(c as i64))
    {
        out.insert("color".into(), json!(color.hex()));
    }
    out
}

/// The runs of uniform font of characters `start`..`start + len` (1-based UTF-16) of a cell whose
/// text is `text`: `[{text, font fields…}]`.
fn runs_json(cell: &Dispatch, text: &str, start: i64, len: i64) -> Vec<Value> {
    let fonts: Vec<Value> = (start..start + len)
        .map(|i| {
            characters(cell, i, 1)
                .and_then(|c| c.obj("Font"))
                .map(|f| Value::Object(font_json(&f)))
                .unwrap_or(Value::Null)
        })
        .collect();
    let units: Vec<u16> = text.encode_utf16().collect();
    runs_of(&fonts)
        .into_iter()
        .map(|(offset, run, font)| {
            let from = usize::try_from(start - 1 + offset).unwrap_or(0);
            let to = (from + usize::try_from(run).unwrap_or(0)).min(units.len());
            let piece = String::from_utf16_lossy(&units[from.min(to)..to]);
            let mut entry = font.as_object().cloned().unwrap_or_default();
            entry.insert("text".into(), json!(piece));
            Value::Object(entry)
        })
        .collect()
}

/// `ReadQuery::Format` for Excel: cells (a range target) or runs (a text target).
pub(crate) fn read_format(s: &Session, target: &Target) -> Result<(Value, bool), OfficeError> {
    check_target(target)?;
    if is_span_target(target) {
        let spans = resolve_spans(s, target)?;
        let truncated = spans.len() > 50;
        let parts: Vec<Value> = spans
            .iter()
            .take(50)
            .map(|span| {
                let (a, n) = span.utf16();
                json!({
                    "address": span.address,
                    "text": span.part(),
                    "runs": if n <= RUN_CHARS { runs_json(&span.cell, &span.text, a, n) } else { Vec::new() },
                })
            })
            .collect();
        let runs: Vec<Value> = parts
            .iter()
            .flat_map(|p| p["runs"].as_array().cloned().unwrap_or_default())
            .collect();
        return Ok((json!({ "spans": parts, "runs": runs }), truncated));
    }
    let range = range_of(s, target)?;
    let cells = range.obj("Cells")?;
    let count = cells.int("Count")?;
    let truncated = count > FORMAT_READ_CELLS;
    let mut out = Vec::new();
    for i in 1..=count.min(FORMAT_READ_CELLS) {
        let cell = cells
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")?;
        out.push(cell_format_json(&cell));
    }
    Ok((
        json!({
            "sheet": sheet_name_of(&range),
            "address": address_of(&range),
            "cells": out,
        }),
        truncated,
    ))
}

/// One cell's value and formatting.
fn cell_format_json(cell: &Dispatch) -> Value {
    let mut out = Map::new();
    out.insert("address".into(), json!(address_of(cell)));
    let value = cell.val("Value2").unwrap_or(Value::Null);
    out.insert("value".into(), value.clone());
    if let Ok(text) = cell.string("Text") {
        out.insert("text".into(), json!(text));
    }
    if let Ok(f) = cell.string("NumberFormat") {
        out.insert("number_format".into(), json!(f));
    }
    let font = cell.obj("Font");
    let mixed = font.as_ref().ok().is_some_and(|f| {
        ["Bold", "Color", "Size", "Name", "Italic"]
            .iter()
            .any(|m| f.val(m).is_ok_and(|v| v.is_null()))
    });
    if let Ok(font) = &font {
        out.insert("font".into(), Value::Object(font_json(font)));
    }
    if let Ok(interior) = cell.obj("Interior") {
        let pattern = interior.val("Pattern").ok().and_then(|v| v.as_i64());
        let fill = match pattern {
            Some(-4142) | None => Value::Null,
            Some(XL_PATTERN_LINEAR_GRADIENT_I64) => json!("gradient"),
            _ => interior
                .val("Color")
                .ok()
                .and_then(|v| v.as_f64())
                .and_then(|c| Color::from_bgr(c as i64))
                .map_or(Value::Null, |c| json!(c.hex())),
        };
        out.insert("fill".into(), fill);
    }
    if let Some(name) = cell
        .val("HorizontalAlignment")
        .ok()
        .and_then(|v| v.as_i64())
        .and_then(h_align_name)
    {
        out.insert("h_align".into(), json!(name));
    }
    if let Some(name) = cell
        .val("VerticalAlignment")
        .ok()
        .and_then(|v| v.as_i64())
        .and_then(v_align_name)
    {
        out.insert("v_align".into(), json!(name));
    }
    for (member, key) in [("WrapText", "wrap"), ("MergeCells", "merged")] {
        if cell.val(member).ok().and_then(|v| v.as_bool()) == Some(true) {
            out.insert(key.into(), json!(true));
        }
    }
    if let Some(indent) = cell
        .val("IndentLevel")
        .ok()
        .and_then(|v| v.as_i64())
        .filter(|i| *i > 0)
    {
        out.insert("indent".into(), json!(indent));
    }
    if mixed && let Some(text) = value.as_str() {
        let length = cell.obj("Characters").and_then(|c| c.int("Count")).unwrap_or(0);
        if length <= RUN_CHARS {
            out.insert("runs".into(), json!(runs_json(cell, text, 1, length)));
        }
    }
    Value::Object(out)
}

const XL_PATTERN_LINEAR_GRADIENT_I64: i64 = 4000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn border_alignment_and_line_names_map_to_constants() {
        let weight = |name: &str| BorderWeight::parse(name).map(border_weight);
        assert_eq!(weight("thin"), Ok(Some(2)));
        assert_eq!(weight(" Medium "), Ok(Some(-4138)));
        assert_eq!(
            weight("thick"),
            Ok(Some(4)),
            "xlThick, no longer “remove the borders”"
        );
        assert_eq!(weight("hairline"), Ok(Some(1)));
        assert_eq!(weight("none"), Ok(None), "“none” means no border, not a weight");
        assert!(weight("thick-dashed").is_err(), "an unknown border is refused");
        let align = |name: &str| Alignment::parse(name).map(h_align_code);
        assert_eq!(align("center"), Ok(-4108));
        assert_eq!(align("distribute"), Ok(-4117));
        assert!(align("anything else").is_err(), "no silent fallback to left");
        assert_eq!(v_align_code(VerticalAlign::Top), -4160);
        assert_eq!(v_align_code(VerticalAlign::Bottom), -4107);
        assert_eq!(line_style(BorderLine::Double), -4119);
        assert_eq!(line_style(BorderLine::Dot), -4118);
        assert_eq!(h_align_name(-4108), Some("center"));
        assert_eq!(v_align_name(-4160), Some("top"));
    }

    #[test]
    fn edges_name_the_borders_index_and_inside_edges_skip_one_cell() {
        assert_eq!(edges_of(BorderEdge::All, false), vec![7, 8, 9, 10, 11, 12]);
        assert_eq!(edges_of(BorderEdge::All, true), vec![7, 8, 9, 10]);
        assert_eq!(edges_of(BorderEdge::Outline, false), vec![7, 8, 9, 10]);
        assert_eq!(edges_of(BorderEdge::InsideHorizontal, false), vec![12]);
        assert!(edges_of(BorderEdge::Inside, true).is_empty());
        assert_eq!(edges_of(BorderEdge::DiagonalDown, true), vec![5]);
    }

    #[test]
    fn a_format_journals_only_the_font_members_it_changes() {
        let f: TextFormat = serde_json::from_value(serde_json::json!({
            "bold": true, "color": "red", "size_steps": 1, "superscript": true
        }))
        .unwrap();
        assert_eq!(
            font_members(&f),
            vec!["Size", "Bold", "Superscript", "Subscript", "Color"]
        );
        let none = TextFormat::default();
        assert!(font_members(&none).is_empty());
    }

    #[test]
    fn runs_group_equal_neighbours() {
        let v = |b: bool| Value::Bool(b);
        assert_eq!(
            runs_of(&[v(true), v(true), v(false), v(true)]),
            vec![(0, 2, v(true)), (2, 1, v(false)), (3, 1, v(true))]
        );
        assert!(runs_of(&[]).is_empty());
    }

    #[test]
    fn sizes_step_from_each_run_and_stay_in_excel_s_range() {
        let up: TextFormat = serde_json::from_value(serde_json::json!({ "size_steps": 1 })).unwrap();
        assert_eq!(
            resolve_size(&up, Some(11.0)).unwrap(),
            Some(12.0),
            "11 pt is between 10.5 and 12"
        );
        assert_eq!(resolve_size(&up, Some(12.0)).unwrap(), Some(14.0));
        let named: TextFormat = serde_json::from_value(serde_json::json!({ "size_name": "小四" })).unwrap();
        assert_eq!(resolve_size(&named, None).unwrap(), Some(12.0));
        let top: TextFormat = serde_json::from_value(serde_json::json!({ "size_steps": 3 })).unwrap();
        assert!(resolve_size(&top, Some(36.0)).is_err(), "past 初号");
    }

    #[test]
    fn only_excel_s_targets_pass_the_check() {
        let t = |v: serde_json::Value| serde_json::from_value::<Target>(v).unwrap();
        assert!(check_target(&t(json!({ "target": "range", "address": "A1" }))).is_ok());
        assert!(check_target(&t(json!({ "target": "find", "text": "合计" }))).is_ok());
        assert!(
            check_target(&t(json!({ "target": "text", "in": { "target": "range", "address": "B3" }, "find": { "text": "合计" } })))
                .is_ok()
        );
        let e = check_target(&t(
            json!({ "target": "text", "in": { "target": "range", "address": "B3" }, "sentence": 1 }),
        ))
        .unwrap_err();
        assert!(e.to_string().contains("sentence and word"), "{e}");
        let e = check_target(&t(
            json!({ "target": "text", "in": { "target": "paragraphs", "from": 1, "to": 1 } }),
        ))
        .unwrap_err();
        assert!(e.to_string().contains("a range, the selection"), "{e}");
        assert!(check_target(&t(json!({ "target": "slide", "index": 1 }))).is_err());
        // A bare document target would be the whole active sheet (a delete would empty it): it
        // is refused, as before S2; as the container of a text target it still means that sheet.
        let e = check_target(&t(json!({ "target": "document" }))).unwrap_err();
        assert!(matches!(e, OfficeError::Unsupported(_)), "{e}");
        assert!(e.to_string().contains("range target"), "{e}");
        assert!(
            check_target(&t(
                json!({ "target": "text", "in": { "target": "document" }, "find": { "text": "合计" } })
            ))
            .is_ok()
        );
        assert!(is_span_target(&t(json!({ "target": "find", "text": "x" }))));
        assert!(!is_span_target(&t(json!({ "target": "selection" }))));
    }
}
