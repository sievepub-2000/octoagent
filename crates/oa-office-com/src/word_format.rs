//! Word character and paragraph formatting (S1): every field of [`TextFormat`] and
//! [`ParagraphFormat`] mapped onto `Font`, `Range` and `ParagraphFormat` (of a range or of a
//! style), relative sizes resolved run by run, and the `format` read that reports the same
//! vocabulary back.
//!
//! Word reports a property that differs across a range as `wdUndefined` (9999999, or "" for a
//! name), so a range splits into runs of uniform formatting by halving it until each half reads
//! as one value: a few dozen calls for a paragraph with a handful of runs.

use oa_office::format_caps::{self, WORD};
use oa_office::ladder::{self, SizeName};
use oa_office::{
    Alignment, Caps, Color, Emphasis, Highlight, LineRule, OfficeError, ParagraphFormat, TextFormat,
    UnderlineStyle,
};
use serde_json::{Map, Value, json};

use crate::dispatch::{Arg, Dispatch};

/// `wdUndefined`: what Word answers for a property that differs across a range.
const WD_UNDEFINED: i64 = 9_999_999;
/// `wdColorAutomatic`.
const WD_COLOR_AUTOMATIC: i64 = -16_777_216;
/// Most runs one relative size change may touch (each is a call).
const MAX_SIZE_RUNS: usize = 2_000;
/// Most runs a `format` read reports.
const MAX_READ_RUNS: usize = 200;
/// Most characters a `format` read looks at.
pub(crate) const MAX_READ_CHARS: i64 = 5_000;
/// Most paragraphs a `format` read reports.
const MAX_READ_PARAGRAPHS: i64 = 50;

/// Word's `True` for the tri-state properties.
fn tri(on: bool) -> Arg<'static> {
    Arg::I32(if on { -1 } else { 0 })
}

/// `WdUnderline` of an underline style.
pub(crate) fn underline_code(style: UnderlineStyle) -> i32 {
    match style {
        UnderlineStyle::None => 0,
        UnderlineStyle::Single => 1,
        UnderlineStyle::Words => 2,
        UnderlineStyle::Double => 3,
        UnderlineStyle::Dotted => 4,
        UnderlineStyle::Thick => 6,
        UnderlineStyle::Dash => 7,
        UnderlineStyle::Wavy => 11,
    }
}

/// The underline style of a `WdUnderline` value (`None` for the ones the vocabulary lacks).
fn underline_of(code: i64) -> Option<UnderlineStyle> {
    UnderlineStyle::ALL
        .iter()
        .copied()
        .find(|s| i64::from(underline_code(*s)) == code)
}

/// `WdEmphasisMark` of an emphasis mark.
pub(crate) fn emphasis_code(e: Emphasis) -> i32 {
    match e {
        Emphasis::None => 0,
        Emphasis::Dot => 1,
        Emphasis::Comma => 2,
        Emphasis::Circle => 3,
        Emphasis::UnderDot => 4,
    }
}

/// `WdColorIndex` of a highlighter colour.
pub(crate) fn highlight_index(highlight: Highlight) -> i32 {
    match highlight {
        Highlight::None => 0,
        Highlight::Black => 1,
        Highlight::Blue => 2,
        Highlight::Turquoise => 3,
        Highlight::BrightGreen => 4,
        Highlight::Pink => 5,
        Highlight::Red => 6,
        Highlight::Yellow => 7,
        Highlight::White => 8,
        Highlight::DarkBlue => 9,
        Highlight::Teal => 10,
        Highlight::DarkGreen => 11,
        Highlight::Violet => 12,
        Highlight::DarkRed => 13,
        Highlight::DarkYellow => 14,
        Highlight::Gray50 => 15,
        Highlight::Gray25 => 16,
    }
}

/// `WdParagraphAlignment` of an alignment.
pub(crate) fn alignment_code(alignment: Alignment) -> i32 {
    match alignment {
        Alignment::Left => 0,
        Alignment::Center => 1,
        Alignment::Right => 2,
        Alignment::Justify => 3,
        Alignment::Distribute => 4,
    }
}

/// What Word cannot take that the shared check lets through: whole-number scaling and raising.
pub(crate) fn check_word_text(format: &TextFormat) -> Result<(), OfficeError> {
    format_caps::check_text(format, &WORD)?;
    if let Some(scale) = format.scale_percent
        && scale.fract() != 0.0
    {
        return Err(OfficeError::InvalidArgument(format!(
            "scale_percent {scale}: Word scales characters in whole percent (e.g. {})",
            scale.round()
        )));
    }
    if let Some(pos) = format.position_pt {
        if pos.fract() != 0.0 {
            return Err(OfficeError::InvalidArgument(format!(
                "position_pt {pos}: Word raises or lowers text by whole points (e.g. {})",
                pos.round()
            )));
        }
        if !(-1584.0..=1584.0).contains(&pos) {
            return Err(OfficeError::InvalidArgument(format!(
                "position_pt {pos}: Word raises or lowers text by at most 1584 points"
            )));
        }
    }
    Ok(())
}

/// The size a range gets: one absolute size, or one per run for a relative change.
pub(crate) enum SizePlan {
    /// Leave the size alone.
    Keep,
    /// One size for everything.
    All(f32),
    /// `(start, end, new size)` per run of uniform size.
    Runs(Vec<(i64, i64, f32)>),
}

/// Work out the new size(s) of `range` before anything changes: every run's size is checked
/// against Word's limits, so a step past 初号 or below 1 pt refuses the whole operation.
pub(crate) fn plan_size(range: &Dispatch, format: &TextFormat) -> Result<SizePlan, OfficeError> {
    let Some(spec) = format.size_spec() else {
        return Ok(SizePlan::Keep);
    };
    if !spec.is_relative() {
        let size = ladder::resolve(0.0, spec).map_err(OfficeError::InvalidArgument)?;
        format_caps::check_size(size, &WORD)?;
        return Ok(SizePlan::All(size));
    }
    let (start, end) = (range.int("Start")?, range.int("End")?);
    let mut runs = Vec::new();
    split_runs(range, start, end, &size_of, &mut runs, MAX_SIZE_RUNS)?;
    if runs.len() >= MAX_SIZE_RUNS {
        return Err(OfficeError::InvalidArgument(format!(
            "the text has more than {MAX_SIZE_RUNS} runs of different sizes; change a smaller part at a time"
        )));
    }
    let mut out = Vec::with_capacity(runs.len());
    for (a, b, current) in runs {
        let new = ladder::resolve(current, spec).map_err(OfficeError::InvalidArgument)?;
        format_caps::check_size(new, &WORD)
            .map_err(|e| e.with_note(&format!("the text at {current} pt would become {new} pt")))?;
        out.push((a, b, new));
    }
    Ok(SizePlan::Runs(out))
}

/// A style's new size (one value).
pub(crate) fn style_size(font: &Dispatch, format: &TextFormat) -> Result<Option<f32>, OfficeError> {
    let Some(spec) = format.size_spec() else {
        return Ok(None);
    };
    let current = font.val("Size")?.as_f64().unwrap_or(10.5) as f32;
    let size = ladder::resolve(current, spec).map_err(OfficeError::InvalidArgument)?;
    format_caps::check_size(size, &WORD)?;
    Ok(Some(size))
}

/// `Font.Size` of a range, `None` when it is mixed.
fn size_of(range: &Dispatch) -> Result<Option<f32>, OfficeError> {
    let v = range.obj("Font")?.val("Size")?;
    Ok(match v.as_f64() {
        Some(size) if (size as i64) < WD_UNDEFINED && size > 0.0 => Some(size as f32),
        _ => None,
    })
}

/// Split `start..end` into runs where `key` reads one value, appending `(start, end, key)` and
/// merging neighbours with equal keys. Stops after `max` runs. `start` and `end` are positions in
/// the story of `anchor` (any range of it).
pub(crate) fn split_runs<K: PartialEq + Clone>(
    anchor: &Dispatch,
    start: i64,
    end: i64,
    key: &dyn Fn(&Dispatch) -> Result<Option<K>, OfficeError>,
    out: &mut Vec<(i64, i64, K)>,
    max: usize,
) -> Result<(), OfficeError> {
    if end <= start || out.len() >= max {
        return Ok(());
    }
    let range = sub_range(anchor, start, end)?;
    match key(&range)? {
        Some(k) => {
            if let Some(last) = out.last_mut()
                && last.1 == start
                && last.2 == k
            {
                last.1 = end;
            } else {
                out.push((start, end, k));
            }
            Ok(())
        }
        None if end - start <= 1 => Ok(()),
        None => {
            let mid = start + (end - start) / 2;
            split_runs(anchor, start, mid, key, out, max)?;
            split_runs(anchor, mid, end, key, out, max)
        }
    }
}

/// The range `start..end` in the story `anchor` belongs to (the main text, a header, a footnote,
/// a text box): `Document.Range` only reaches the main text, so a target in another story would
/// be read and changed at the same positions of the body.
pub(crate) fn sub_range(anchor: &Dispatch, start: i64, end: i64) -> Result<Dispatch, OfficeError> {
    let range = anchor.obj("Duplicate")?;
    range.call(
        "SetRange",
        &[
            Arg::I32(i32::try_from(start).unwrap_or(0)),
            Arg::I32(i32::try_from(end).unwrap_or(0)),
        ],
    )?;
    Ok(range)
}

/// `Document.Range(start, end)`: a range of the main text.
pub(crate) fn doc_range(doc: &Dispatch, start: i64, end: i64) -> Result<Dispatch, OfficeError> {
    doc.call(
        "Range",
        &[
            Arg::I32(i32::try_from(start).unwrap_or(0)),
            Arg::I32(i32::try_from(end).unwrap_or(0)),
        ],
    )?
    .object("Range")
}

/// The 1-based number of the main-text paragraph that starts at or contains position `pos`.
pub(crate) fn paragraph_number(doc: &Dispatch, pos: i64) -> Result<i64, OfficeError> {
    if pos <= 0 {
        return Ok(1);
    }
    let before = doc_range(doc, 0, pos)?.obj("Paragraphs")?.int("Count")?;
    // `pos` right after a paragraph mark starts the next paragraph; inside a paragraph, the
    // range up to it already counts that paragraph.
    let at_start = doc_range(doc, pos - 1, pos)?
        .string("Text")
        .is_ok_and(|t| matches!(t.as_str(), "\r" | "\u{c}" | "\u{7}"));
    Ok(before + i64::from(at_start))
}

/// Apply a character format to `range`: the font fields to the whole
/// range, the size as planned, the highlight on the range.
pub(crate) fn format_range(
    range: &Dispatch,
    format: &TextFormat,
    plan: &SizePlan,
) -> Result<(), OfficeError> {
    let font = range.obj("Font")?;
    apply_font(&font, format, None)?;
    match plan {
        SizePlan::Keep => {}
        SizePlan::All(size) => font.put("Size", Arg::F64(f64::from(*size)))?,
        SizePlan::Runs(runs) => {
            for (a, b, size) in runs {
                sub_range(range, *a, *b)?
                    .obj("Font")?
                    .put("Size", Arg::F64(f64::from(*size)))?;
            }
        }
    }
    if let Some(highlight) = format.highlight {
        range.put("HighlightColorIndex", Arg::I32(highlight_index(highlight)))?;
    }
    Ok(())
}

/// Apply the font fields of `format` to a `Font` (of a range or a style). The size only when
/// `size` is given (relative sizes are resolved by the caller); the highlight is a range property
/// and is left to the caller.
pub(crate) fn apply_font(font: &Dispatch, format: &TextFormat, size: Option<f32>) -> Result<(), OfficeError> {
    // `Font.Name` is Word's own font box: an East Asian font sets both scripts, any other font the
    // Latin one only (measured 2026-10-09: "Times New Roman" left NameFarEast alone, "黑体" set
    // all four names).
    if let Some(name) = &format.font {
        font.put("Name", Arg::Str(name))?;
    }
    if let Some(name) = &format.latin_font {
        font.put("NameAscii", Arg::Str(name))?;
        font.put("NameOther", Arg::Str(name))?;
    }
    if let Some(name) = &format.east_asian_font {
        font.put("NameFarEast", Arg::Str(name))?;
    }
    if let Some(size) = size {
        font.put("Size", Arg::F64(f64::from(size)))?;
    }
    if let Some(bold) = format.bold {
        font.put("Bold", tri(bold))?;
    }
    if let Some(italic) = format.italic {
        font.put("Italic", tri(italic))?;
    }
    if let Some(underline) = format.underline {
        font.put("Underline", Arg::I32(underline_code(underline.style())))?;
    }
    if let Some(color) = format.underline_color {
        font.put("UnderlineColor", Arg::I32(color.bgr()))?;
    }
    if let Some(on) = format.strike {
        font.put("StrikeThrough", tri(on))?;
    }
    if let Some(on) = format.double_strike {
        font.put("DoubleStrikeThrough", tri(on))?;
    }
    if let Some(on) = format.superscript {
        font.put("Superscript", tri(on))?;
    }
    if let Some(on) = format.subscript {
        font.put("Subscript", tri(on))?;
    }
    if let Some(caps) = format.caps {
        let (small, all) = match caps {
            Caps::None => (false, false),
            Caps::Small => (true, false),
            Caps::All => (false, true),
        };
        font.put("AllCaps", tri(all))?;
        font.put("SmallCaps", tri(small))?;
    }
    if let Some(pt) = format.spacing_pt {
        font.put("Spacing", Arg::F64(f64::from(pt)))?;
    }
    if let Some(scale) = format.scale_percent {
        font.put("Scaling", Arg::I32(scale.round() as i32))?;
    }
    if let Some(pt) = format.position_pt {
        font.put("Position", Arg::I32(pt.round() as i32))?;
    }
    if let Some(mark) = format.emphasis {
        font.put("EmphasisMark", Arg::I32(emphasis_code(mark)))?;
    }
    if let Some(color) = format.color {
        // A COLORREF (BGR), not RGB.
        font.put("Color", Arg::I32(color.bgr()))?;
    }
    if let Some(color) = format.shading {
        font.obj("Shading")?
            .put("BackgroundPatternColor", Arg::I32(color.bgr()))?;
    }
    Ok(())
}

/// `WdLineSpacing` and `LineSpacing` for a multiple of single spacing: the named rules for 1, 1.5
/// and 2 (what Word's own dialog writes), `wdLineSpaceMultiple` with 12 pt per line otherwise.
pub(crate) fn line_spacing_of(multiple: f32) -> (i32, Option<f64>) {
    if (multiple - 1.0).abs() < 1e-3 {
        (0, None)
    } else if (multiple - 1.5).abs() < 1e-3 {
        (1, None)
    } else if (multiple - 2.0).abs() < 1e-3 {
        (2, None)
    } else {
        (5, Some(f64::from(multiple) * 12.0))
    }
}

/// Apply a paragraph format to a `ParagraphFormat` object (of a range or of a style).
///
/// Indents in characters use Word's character units (`CharacterUnit…Indent`), which follow the
/// font size of each paragraph — the old points-from-`Font.Size` conversion broke on 10.5 pt text
/// and on mixed sizes. A unit in points clears the character unit first, which would otherwise
/// win. A hanging indent keeps the first line where it was and moves the other lines right, as
/// Word's own 悬挂缩进 does.
pub(crate) fn apply_paragraph(pf: &Dispatch, format: &ParagraphFormat) -> Result<(), OfficeError> {
    if let Some(alignment) = format.alignment {
        pf.put("Alignment", Arg::I32(alignment_code(alignment)))?;
    }
    if let Some(chars) = format.left_indent_chars {
        pf.put("CharacterUnitLeftIndent", Arg::F64(f64::from(chars)))?;
    }
    if let Some(pt) = format.left_indent_pt {
        pf.put("CharacterUnitLeftIndent", Arg::F64(0.0))?;
        pf.put("LeftIndent", Arg::F64(f64::from(pt)))?;
    }
    if let Some(chars) = format.right_indent_chars {
        pf.put("CharacterUnitRightIndent", Arg::F64(f64::from(chars)))?;
    }
    if let Some(pt) = format.right_indent_pt {
        pf.put("CharacterUnitRightIndent", Arg::F64(0.0))?;
        pf.put("RightIndent", Arg::F64(f64::from(pt)))?;
    }
    if let Some(chars) = format.first_line_indent_chars {
        pf.put("CharacterUnitFirstLineIndent", Arg::F64(f64::from(chars)))?;
    }
    if let Some(pt) = format.first_line_indent_pt {
        pf.put("CharacterUnitFirstLineIndent", Arg::F64(0.0))?;
        pf.put("FirstLineIndent", Arg::F64(f64::from(pt)))?;
    }
    if let Some(chars) = format.hanging_indent_chars {
        pf.put("CharacterUnitFirstLineIndent", Arg::F64(-f64::from(chars)))?;
    }
    if let Some(pt) = format.hanging_indent_pt {
        pf.put("CharacterUnitFirstLineIndent", Arg::F64(0.0))?;
        let left = pf.val("LeftIndent")?.as_f64().unwrap_or(0.0);
        let first = pf.val("FirstLineIndent")?.as_f64().unwrap_or(0.0);
        // Where the first line starts now stays where it starts.
        let first_line_at = if format.left_indent_pt.is_some() {
            left
        } else {
            left + first.min(0.0)
        };
        pf.put("LeftIndent", Arg::F64(first_line_at + f64::from(pt)))?;
        pf.put("FirstLineIndent", Arg::F64(-f64::from(pt)))?;
    }
    if let Some(multiple) = format.line_spacing {
        let (rule, points) = line_spacing_of(multiple);
        pf.put("LineSpacingRule", Arg::I32(rule))?;
        if let Some(points) = points {
            pf.put("LineSpacing", Arg::F64(points))?;
        }
    }
    if let Some(pt) = format.line_spacing_pt {
        let rule = match format.line_rule.unwrap_or(LineRule::Exact) {
            LineRule::Exact => 4,
            LineRule::AtLeast => 3,
        };
        pf.put("LineSpacingRule", Arg::I32(rule))?;
        pf.put("LineSpacing", Arg::F64(f64::from(pt)))?;
    }
    if let Some(pt) = format.space_before_pt {
        pf.put("LineUnitBefore", Arg::F64(0.0))?;
        pf.put("SpaceBefore", Arg::F64(f64::from(pt)))?;
    }
    if let Some(lines) = format.space_before_lines {
        pf.put("LineUnitBefore", Arg::F64(f64::from(lines)))?;
    }
    if let Some(pt) = format.space_after_pt {
        pf.put("LineUnitAfter", Arg::F64(0.0))?;
        pf.put("SpaceAfter", Arg::F64(f64::from(pt)))?;
    }
    if let Some(lines) = format.space_after_lines {
        pf.put("LineUnitAfter", Arg::F64(f64::from(lines)))?;
    }
    for (value, name) in [
        (format.keep_with_next, "KeepWithNext"),
        (format.keep_together, "KeepTogether"),
        (format.page_break_before, "PageBreakBefore"),
        (format.widow_control, "WidowControl"),
    ] {
        if let Some(on) = value {
            pf.put(name, tri(on))?;
        }
    }
    if let Some(level) = format.outline_level {
        pf.put("OutlineLevel", Arg::I32(i32::from(level)))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Reading formatting back
// ---------------------------------------------------------------------------

/// The font properties a run is compared on, in this order.
const FONT_PROPS: &[&str] = &[
    "NameAscii",
    "NameFarEast",
    "Size",
    "Bold",
    "Italic",
    "Underline",
    "UnderlineColor",
    "Color",
    "StrikeThrough",
    "DoubleStrikeThrough",
    "Superscript",
    "Subscript",
    "SmallCaps",
    "AllCaps",
    "Spacing",
    "Scaling",
    "Position",
    "EmphasisMark",
];

/// Whether a value Word read for a range means "differs across the range".
fn mixed(v: &Value) -> bool {
    match v {
        Value::String(s) => s.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|f| f as i64 == WD_UNDEFINED),
        Value::Null => true,
        _ => false,
    }
}

/// Whether every space of `range` has the highlight `highlight`, which Word read for the whole
/// range. Word leaves spaces (and tabs) out of that read: " Apple" with only the word highlighted
/// reads as highlighted (measured 2026-10-09), so a run could swallow an unhighlighted space.
/// A single character is read exactly, so a disagreeing range is called mixed and gets split.
fn spaces_agree(range: &Dispatch, highlight: &Value) -> Result<bool, OfficeError> {
    let (start, end) = (range.int("Start")?, range.int("End")?);
    if end - start <= 1 {
        return Ok(true);
    }
    let text = range.string("Text").unwrap_or_default();
    if !text.chars().any(|c| c.is_whitespace()) {
        return Ok(true);
    }
    // Positions follow the text one to one only when nothing hidden (field codes, pictures) is in
    // the range; otherwise it is split until the pieces are plain.
    if i64::try_from(text.encode_utf16().count()).ok() != Some(end - start) {
        return Ok(false);
    }
    let mut pos = start;
    for c in text.chars() {
        let width = i64::try_from(c.len_utf16()).unwrap_or(1);
        if c.is_whitespace() {
            let one = sub_range(range, pos, pos + width)?.val("HighlightColorIndex")?;
            if int(&one) != int(highlight) {
                return Ok(false);
            }
        }
        pos += width;
    }
    Ok(true)
}

/// Every property of a run (the font's, the highlight and the shading), `None` when one is mixed.
fn signature(range: &Dispatch) -> Result<Option<Vec<Value>>, OfficeError> {
    let font = range.obj("Font")?;
    let mut out = Vec::with_capacity(FONT_PROPS.len() + 2);
    for prop in FONT_PROPS {
        let v = font.val(prop)?;
        if mixed(&v) {
            return Ok(None);
        }
        out.push(v);
    }
    let highlight = range.val("HighlightColorIndex")?;
    if mixed(&highlight) || !spaces_agree(range, &highlight)? {
        return Ok(None);
    }
    out.push(highlight);
    let shading = font
        .obj("Shading")
        .and_then(|s| s.val("BackgroundPatternColor"))
        .unwrap_or(Value::Null);
    if shading.as_i64().is_some_and(|n| n == WD_UNDEFINED) {
        return Ok(None);
    }
    out.push(shading);
    Ok(Some(out))
}

fn int(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0)
}

fn on(v: &Value) -> bool {
    int(v) != 0
}

fn colour(v: &Value) -> Option<String> {
    let n = int(v);
    if n == WD_COLOR_AUTOMATIC {
        return Some("auto".into());
    }
    Color::from_bgr(n).map(Color::hex)
}

/// One run's format in `TextFormat`'s vocabulary: the fonts, size and colour always, the rest
/// only when set.
pub(crate) fn run_json(sig: &[Value]) -> Map<String, Value> {
    let mut m = Map::new();
    let get = |name: &str| -> &Value {
        let i = FONT_PROPS.iter().position(|p| *p == name).unwrap_or(0);
        &sig[i]
    };
    m.insert("font".into(), get("NameAscii").clone());
    m.insert("east_asian_font".into(), get("NameFarEast").clone());
    let size = get("Size").as_f64().unwrap_or(0.0) as f32;
    m.insert("size".into(), json!(size));
    if let Some(name) = SizeName::of_points(size) {
        m.insert("size_name".into(), json!(name.as_str()));
    }
    if let Some(c) = colour(get("Color")) {
        m.insert("color".into(), json!(c));
    }
    for (prop, field) in [
        ("Bold", "bold"),
        ("Italic", "italic"),
        ("StrikeThrough", "strike"),
        ("DoubleStrikeThrough", "double_strike"),
        ("Superscript", "superscript"),
        ("Subscript", "subscript"),
    ] {
        if on(get(prop)) {
            m.insert(field.into(), json!(true));
        }
    }
    let underline = int(get("Underline"));
    if underline != 0 {
        let name =
            underline_of(underline).map_or_else(|| format!("other ({underline})"), |s| s.as_str().to_owned());
        m.insert("underline".into(), json!(name));
        if let Some(c) = colour(get("UnderlineColor")).filter(|c| c != "auto") {
            m.insert("underline_color".into(), json!(c));
        }
    }
    if on(get("SmallCaps")) {
        m.insert("caps".into(), json!(Caps::Small.as_str()));
    } else if on(get("AllCaps")) {
        m.insert("caps".into(), json!(Caps::All.as_str()));
    }
    let spacing = get("Spacing").as_f64().unwrap_or(0.0);
    if spacing.abs() > 1e-3 {
        m.insert("spacing_pt".into(), json!(spacing));
    }
    let scaling = int(get("Scaling"));
    if scaling != 100 && scaling != 0 {
        m.insert("scale_percent".into(), json!(scaling));
    }
    let position = int(get("Position"));
    if position != 0 {
        m.insert("position_pt".into(), json!(position));
    }
    let emphasis = int(get("EmphasisMark"));
    if let Some(e) = Emphasis::ALL
        .iter()
        .copied()
        .find(|e| i64::from(emphasis_code(*e)) == emphasis && *e != Emphasis::None)
    {
        m.insert("emphasis".into(), json!(e.as_str()));
    }
    let highlight = int(&sig[FONT_PROPS.len()]);
    if let Some(h) = Highlight::ALL
        .iter()
        .copied()
        .find(|h| i64::from(highlight_index(*h)) == highlight && *h != Highlight::None)
    {
        m.insert("highlight".into(), json!(h.as_str()));
    }
    if let Some(c) = colour(&sig[FONT_PROPS.len() + 1]).filter(|c| c != "auto") {
        m.insert("shading".into(), json!(c));
    }
    m
}

/// The runs of `range`, each with its text and format; `true` when cut short.
pub(crate) fn read_runs(range: &Dispatch) -> Result<(Vec<Value>, bool), OfficeError> {
    let (start, end) = (range.int("Start")?, range.int("End")?);
    let mut truncated = false;
    let stop = if end - start > MAX_READ_CHARS {
        truncated = true;
        start + MAX_READ_CHARS
    } else {
        end
    };
    let mut runs: Vec<(i64, i64, Vec<Value>)> = Vec::new();
    split_runs(range, start, stop, &signature, &mut runs, MAX_READ_RUNS)?;
    if runs.len() >= MAX_READ_RUNS {
        truncated = true;
    }
    let mut out = Vec::with_capacity(runs.len());
    for (a, b, sig) in runs {
        let text = sub_range(range, a, b)?
            .string("Text")
            .unwrap_or_default()
            .replace('\r', "\n")
            .replace('\u{7}', "");
        let mut m = Map::new();
        m.insert("text".into(), json!(text));
        m.extend(run_json(&sig));
        out.push(Value::Object(m));
    }
    Ok((out, truncated))
}

/// The paragraph format of every paragraph `range` touches, in `ParagraphFormat`'s vocabulary.
pub(crate) fn read_paragraphs(range: &Dispatch) -> Result<(Vec<Value>, bool), OfficeError> {
    // Paragraph numbers are those of the main text; in another story they count within the story.
    let main = range.int("StoryType").map_or(true, |t| t == 1);
    let doc = range.obj("Document")?;
    let paragraphs = range.obj("Paragraphs")?;
    let count = paragraphs.int("Count")?;
    let mut out = Vec::new();
    for i in 1..=count.min(MAX_READ_PARAGRAPHS) {
        let p = paragraphs
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")?;
        let r = p.obj("Range")?;
        let number = if main {
            paragraph_number(&doc, r.int("Start")?)?
        } else {
            i
        };
        out.push(paragraph_json(&r, number)?);
    }
    Ok((out, count > MAX_READ_PARAGRAPHS))
}

/// One paragraph's format.
pub(crate) fn paragraph_json(r: &Dispatch, number: i64) -> Result<Value, OfficeError> {
    let pf = r.obj("ParagraphFormat")?;
    let mut m = Map::new();
    m.insert("paragraph".into(), json!(number));
    if let Ok(style) = r.obj("Style").and_then(|s| s.string("NameLocal")) {
        m.insert("style".into(), json!(style));
    }
    let alignment = int(&pf.val("Alignment")?);
    if let Some(a) = Alignment::ALL
        .iter()
        .copied()
        .find(|a| i64::from(alignment_code(*a)) == alignment)
    {
        m.insert("alignment".into(), json!(a.as_str()));
    }
    let f64_of = |name: &str| pf.val(name).ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
    let cu_first = f64_of("CharacterUnitFirstLineIndent");
    if cu_first.abs() > 1e-3 {
        m.insert("first_line_indent_chars".into(), json!(cu_first));
    } else {
        let first = f64_of("FirstLineIndent");
        if first.abs() > 1e-3 {
            m.insert("first_line_indent_pt".into(), json!(first));
        }
    }
    for (prop, cu, field_pt, field_chars) in [
        (
            "LeftIndent",
            "CharacterUnitLeftIndent",
            "left_indent_pt",
            "left_indent_chars",
        ),
        (
            "RightIndent",
            "CharacterUnitRightIndent",
            "right_indent_pt",
            "right_indent_chars",
        ),
    ] {
        let chars = f64_of(cu);
        if chars.abs() > 1e-3 {
            m.insert(field_chars.into(), json!(chars));
        } else {
            let pt = f64_of(prop);
            if pt.abs() > 1e-3 {
                m.insert(field_pt.into(), json!(pt));
            }
        }
    }
    let rule = int(&pf.val("LineSpacingRule")?);
    let spacing = f64_of("LineSpacing");
    match rule {
        0 => {
            m.insert("line_spacing".into(), json!(1.0));
        }
        1 => {
            m.insert("line_spacing".into(), json!(1.5));
        }
        2 => {
            m.insert("line_spacing".into(), json!(2.0));
        }
        3 | 4 => {
            m.insert("line_spacing_pt".into(), json!(spacing));
            m.insert(
                "line_rule".into(),
                json!(if rule == 4 { "exact" } else { "at_least" }),
            );
        }
        _ => {
            m.insert(
                "line_spacing".into(),
                json!((spacing / 12.0 * 100.0).round() / 100.0),
            );
        }
    }
    for (lines, pt, field_lines, field_pt) in [
        (
            "LineUnitBefore",
            "SpaceBefore",
            "space_before_lines",
            "space_before_pt",
        ),
        (
            "LineUnitAfter",
            "SpaceAfter",
            "space_after_lines",
            "space_after_pt",
        ),
    ] {
        let l = f64_of(lines);
        if l.abs() > 1e-3 {
            m.insert(field_lines.into(), json!(l));
        } else {
            m.insert(field_pt.into(), json!(f64_of(pt)));
        }
    }
    for (prop, field) in [
        ("KeepWithNext", "keep_with_next"),
        ("KeepTogether", "keep_together"),
        ("PageBreakBefore", "page_break_before"),
    ] {
        if pf.val(prop).is_ok_and(|v| on(&v) && !mixed(&v)) {
            m.insert(field.into(), json!(true));
        }
    }
    let level = int(&pf.val("OutlineLevel")?);
    if (1..10).contains(&level) {
        m.insert("outline_level".into(), json!(level));
    }
    if let Ok(list) = r.obj("ListFormat").and_then(|l| l.string("ListString"))
        && !list.is_empty()
    {
        m.insert("list".into(), json!(list));
    }
    Ok(Value::Object(m))
}

/// The size a [`SizeSpec`] gives a run of `current` points (for tests).
#[cfg(test)]
fn resolved(current: f32, spec: oa_office::SizeSpec) -> Result<f32, String> {
    ladder::resolve(current, spec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oa_office::{SizeSpec, Underline};

    #[test]
    fn underline_styles_map_to_word_and_back() {
        for style in UnderlineStyle::ALL {
            assert_eq!(underline_of(i64::from(underline_code(*style))), Some(*style));
        }
        assert_eq!(underline_code(UnderlineStyle::Wavy), 11, "wdUnderlineWavy");
        assert_eq!(underline_code(UnderlineStyle::Dash), 7, "wdUnderlineDash");
        assert_eq!(underline_of(27), None, "heavy wavy has no name here");
        assert_eq!(Underline::On(true).style(), UnderlineStyle::Single);
    }

    #[test]
    fn emphasis_highlight_and_alignment_codes_follow_the_type_library() {
        // WdEmphasisMark, read with office.describe on Word 2021 (2026-10-09).
        assert_eq!(emphasis_code(Emphasis::Dot), 1);
        assert_eq!(emphasis_code(Emphasis::Comma), 2);
        assert_eq!(emphasis_code(Emphasis::Circle), 3);
        assert_eq!(emphasis_code(Emphasis::UnderDot), 4);
        assert_eq!(highlight_index(Highlight::Yellow), 7);
        assert_eq!(alignment_code(Alignment::Distribute), 4);
        let index = |name: &str| Highlight::parse(name).map(highlight_index);
        assert_eq!(index("green"), Ok(4), "green was always the bright green pen");
        assert!(index("chartreuse").is_err());
    }

    #[test]
    fn line_spacing_uses_the_named_rules_where_word_has_them() {
        assert_eq!(line_spacing_of(1.0), (0, None));
        assert_eq!(line_spacing_of(1.5), (1, None));
        assert_eq!(line_spacing_of(2.0), (2, None));
        assert_eq!(line_spacing_of(1.25), (5, Some(15.0)));
    }

    #[test]
    fn whole_percent_and_whole_points_only() {
        let f = TextFormat {
            scale_percent: Some(150.5),
            ..TextFormat::default()
        };
        assert!(
            check_word_text(&f)
                .unwrap_err()
                .to_string()
                .contains("whole percent")
        );
        let f = TextFormat {
            position_pt: Some(1.5),
            ..TextFormat::default()
        };
        assert!(
            check_word_text(&f)
                .unwrap_err()
                .to_string()
                .contains("whole points")
        );
        let f = TextFormat {
            scale_percent: Some(150.0),
            position_pt: Some(-2.0),
            ..TextFormat::default()
        };
        assert!(check_word_text(&f).is_ok());
        for pos in [1585.0, -1585.0] {
            let f = TextFormat {
                position_pt: Some(pos),
                ..TextFormat::default()
            };
            assert!(
                check_word_text(&f).unwrap_err().to_string().contains("1584"),
                "{pos} is past Word's range"
            );
        }
        let f = TextFormat {
            position_pt: Some(-1584.0),
            ..TextFormat::default()
        };
        assert!(check_word_text(&f).is_ok());
    }

    #[test]
    fn a_run_reads_back_in_the_edit_vocabulary() {
        let mut sig: Vec<Value> = vec![
            json!("Times New Roman"),
            json!("宋体"),
            json!(12.0),
            json!(-1),
            json!(0),
            json!(11),
            json!(WD_COLOR_AUTOMATIC),
            json!(0x0000_00FF),
            json!(0),
            json!(0),
            json!(0),
            json!(0),
            json!(0),
            json!(0),
            json!(0.0),
            json!(100),
            json!(0),
            json!(1),
        ];
        sig.push(json!(7));
        sig.push(json!(WD_COLOR_AUTOMATIC));
        let m = run_json(&sig);
        assert_eq!(m["font"], "Times New Roman");
        assert_eq!(m["east_asian_font"], "宋体");
        assert_eq!(m["size_name"], "小四");
        assert_eq!(m["bold"], true);
        assert!(m.get("italic").is_none(), "only what is set");
        assert_eq!(m["underline"], "wavy");
        assert_eq!(m["color"], "#FF0000");
        assert_eq!(m["emphasis"], "dot");
        assert_eq!(m["highlight"], "yellow");
        assert!(m.get("shading").is_none());
        assert!(mixed(&json!(WD_UNDEFINED)) && mixed(&json!("")) && !mixed(&json!(0)));
        assert_eq!(resolved(10.5, SizeSpec::Steps(1)), Ok(12.0));
    }
}
