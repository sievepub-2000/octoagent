//! Text inside a PowerPoint shape (S3): text targets, the full character format and the format
//! read.
//!
//! A text target names a shape (or the slide's main text shape, or the selection) and narrows it
//! in the fixed order of [`oa_office::textspan`]: table cell → paragraph → sentence → word → find →
//! characters. Paragraphs, sentences and words are PowerPoint's own (`TextRange.Paragraphs`,
//! `Sentences`, `Words`); a search and character runs are worked out on the text in Unicode
//! characters and turned into PowerPoint's UTF-16 positions (`TextRange.Characters`).
//!
//! The character format goes through `TextRange.Font` (name, East Asian and Latin names, size,
//! bold, italic, colour, superscript, subscript) and, for what that lacks, `TextRange2.Font`
//! (underline styles and colour, single and double strikethrough, caps, letter spacing) over the
//! same characters. Relative sizes (one size up, +2 pt) start from each run's own size.

use oa_office::ladder;
use oa_office::{Caps, OfficeError, Target, TextFormat, TextSpan, UnderlineStyle, textspan};
use serde_json::{Value, json};

use super::{locate_shape, mso, tri_state};
use crate::dispatch::{Arg, Dispatch};
use crate::session::Session;

/// Most ranges one format read lists.
const READ_RANGES: usize = 50;

fn i32_of(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// The whole text of a shape, or of one table cell of it.
fn container_range(shape: &Dispatch, cell: Option<[u32; 2]>) -> Result<Dispatch, OfficeError> {
    match cell {
        Some([row, column]) => {
            if !tri_state(shape, "HasTable") {
                return Err(OfficeError::InvalidArgument(format!(
                    "cell [{row}, {column}]: this shape is not a table"
                )));
            }
            let table = shape.obj("Table")?;
            let rows = table.obj("Rows")?.int("Count").unwrap_or(0);
            let columns = table.obj("Columns")?.int("Count").unwrap_or(0);
            if i64::from(row) > rows || i64::from(column) > columns {
                return Err(OfficeError::InvalidArgument(format!(
                    "cell [{row}, {column}] is outside the {rows}×{columns} table"
                )));
            }
            table
                .call(
                    "Cell",
                    &[
                        Arg::I32(i32::try_from(row).unwrap_or(1)),
                        Arg::I32(i32::try_from(column).unwrap_or(1)),
                    ],
                )?
                .object("Cell")?
                .obj("Shape")?
                .obj("TextFrame")?
                .obj("TextRange")
        }
        None => {
            if !tri_state(shape, "HasTextFrame") {
                return Err(OfficeError::InvalidArgument("this shape cannot hold text".into()));
            }
            shape.obj("TextFrame")?.obj("TextRange")
        }
    }
}

/// Item `n` (1-based) of a `TextRange` unit collection (`Paragraphs`, `Sentences`, `Words`),
/// refused with the real count.
fn unit(range: &Dispatch, member: &str, what: &str, n: u32) -> Result<Dispatch, OfficeError> {
    let all = range.call(member, &[])?.object(member)?;
    let count = all.int("Count").unwrap_or(0);
    if i64::from(n) > count {
        return Err(OfficeError::InvalidArgument(format!(
            "{what} {n}: the text has {count} {what}{}",
            if count == 1 { "" } else { "s" }
        )));
    }
    range
        .call(member, &[Arg::I32(i32::try_from(n).unwrap_or(1)), Arg::I32(1)])?
        .object(member)
}

/// Characters `start..start+len` (0-based, Unicode characters) of a range.
fn characters(range: &Dispatch, text: &str, start: usize, len: usize) -> Result<Dispatch, OfficeError> {
    let (a, n) = textspan::chars_to_utf16(
        text,
        textspan::CharSpan {
            start: u32::try_from(start).unwrap_or(u32::MAX),
            len: u32::try_from(len).unwrap_or(u32::MAX),
        },
    )
    .map_err(OfficeError::InvalidArgument)?;
    range
        .call("Characters", &[Arg::I32(i32_of(a + 1)), Arg::I32(i32_of(n))])?
        .object("Characters")
}

/// PowerPoint's text: paragraphs end in `\r`, line breaks are `\v`.
fn text_of(range: &Dispatch) -> String {
    range.string("Text").unwrap_or_default()
}

/// The `TextRange`s a text target selects (several for `find.all`).
pub(super) fn ranges(s: &Session, target: &Target) -> Result<Vec<Dispatch>, OfficeError> {
    let Some((container, span)) = target.text_span() else {
        return Ok(vec![super::text_range_of(s, target)?]);
    };
    span.validate().map_err(OfficeError::InvalidArgument)?;
    if !matches!(
        container,
        Target::Shape { .. } | Target::Slide { .. } | Target::Selection
    ) {
        return Err(OfficeError::InvalidArgument(format!(
            "PowerPoint: a text target's \"in\" is a shape, a slide (its main text) or the selection, not {}",
            container.kind()
        )));
    }
    let shape = locate_shape(s, container)?;
    let TextSpan {
        cell,
        paragraph,
        sentence,
        word,
        find,
        chars,
    } = span;
    let mut cur = container_range(&shape, cell)?;
    if let Some(p) = paragraph {
        cur = unit(&cur, "Paragraphs", "paragraph", p)?;
    }
    if let Some(n) = sentence {
        cur = unit(&cur, "Sentences", "sentence", n)?;
    }
    if let Some(w) = word {
        cur = unit(&cur, "Words", "word", w)?;
    }
    let mut out = match &find {
        Some(f) => {
            let text = text_of(&cur);
            let hits = textspan::plan_find(&text, f).map_err(OfficeError::InvalidArgument)?;
            hits.into_iter()
                .map(|(start, len)| characters(&cur, &text, start, len))
                .collect::<Result<Vec<_>, _>>()?
        }
        None => vec![cur],
    };
    if let Some(c) = chars {
        out = out
            .iter()
            .map(|r| {
                let text = text_of(r);
                characters(r, &text, c.start as usize, c.len as usize)
            })
            .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(out)
}

/// The same characters as `TextRange2` (the Office text model), for the font members the
/// PowerPoint `Font` lacks.
fn as_range2(range: &Dispatch) -> Result<Dispatch, OfficeError> {
    let start = range.int("Start")?;
    let length = range.int("Length")?;
    let shape = range.obj("Parent")?.obj("Parent")?;
    shape
        .obj("TextFrame2")?
        .obj("TextRange")?
        .call(
            "Characters",
            &[
                Arg::I32(i32::try_from(start).unwrap_or(1)),
                Arg::I32(i32::try_from(length).unwrap_or(0)),
            ],
        )?
        .object("Characters")
}

/// `MsoTextUnderlineType` of an underline style.
fn underline_code(style: UnderlineStyle) -> i32 {
    match style {
        UnderlineStyle::None => 0,
        UnderlineStyle::Single => 2,
        UnderlineStyle::Double => 3,
        UnderlineStyle::Thick => 4,
        UnderlineStyle::Dotted => 5,
        UnderlineStyle::Dash => 7,
        UnderlineStyle::Wavy => 15,
        _ => 1,
    }
}

/// Apply a character format to one range.
pub(super) fn format(range: &Dispatch, f: &TextFormat) -> Result<(), OfficeError> {
    let font = range.obj("Font")?;
    if let Some(name) = &f.font {
        font.put("Name", Arg::Str(name))?;
        let _ = font.put("NameFarEast", Arg::Str(name));
    }
    if let Some(name) = &f.latin_font {
        font.put("NameAscii", Arg::Str(name))?;
        let _ = font.put("NameOther", Arg::Str(name));
    }
    if let Some(name) = &f.east_asian_font {
        font.put("NameFarEast", Arg::Str(name))?;
    }
    if let Some(spec) = f.size_spec() {
        if spec.is_relative() {
            // Each run from its own size: "one size up" on a title and its subtitle keeps them apart.
            let runs = range.call("Runs", &[])?.object("Runs")?;
            let count = runs.int("Count").unwrap_or(0);
            for i in 1..=count {
                let run = range
                    .call("Runs", &[Arg::I32(i32::try_from(i).unwrap_or(1)), Arg::I32(1)])?
                    .object("Runs")?;
                let rf = run.obj("Font")?;
                let now = rf.val("Size")?.as_f64().unwrap_or(18.0) as f32;
                let size = ladder::resolve(now, spec).map_err(OfficeError::InvalidArgument)?;
                rf.put("Size", Arg::F64(f64::from(size)))?;
            }
        } else {
            let size = ladder::resolve(18.0, spec).map_err(OfficeError::InvalidArgument)?;
            font.put("Size", Arg::F64(f64::from(size)))?;
        }
    }
    if let Some(b) = f.bold {
        font.put("Bold", Arg::I32(mso(b)))?;
    }
    if let Some(i) = f.italic {
        font.put("Italic", Arg::I32(mso(i)))?;
    }
    if let Some(c) = f.color {
        font.obj("Color")?.put("RGB", Arg::I32(c.bgr()))?;
    }
    if let Some(on) = f.superscript {
        font.put("Superscript", Arg::I32(mso(on)))?;
    }
    if let Some(on) = f.subscript {
        font.put("Subscript", Arg::I32(mso(on)))?;
    }
    let needs2 = f.underline.is_some()
        || f.underline_color.is_some()
        || f.strike.is_some()
        || f.double_strike.is_some()
        || f.caps.is_some()
        || f.spacing_pt.is_some();
    if needs2 {
        let font2 = as_range2(range)?.obj("Font")?;
        if let Some(u) = f.underline {
            font2.put("UnderlineStyle", Arg::I32(underline_code(u.style())))?;
        }
        if let Some(c) = f.underline_color {
            let uc = font2.obj("UnderlineColor")?;
            let _ = uc.put("Visible", Arg::I32(mso(true)));
            uc.put("RGB", Arg::I32(c.bgr()))?;
        }
        if let Some(on) = f.strike {
            font2.put("Strike", Arg::I32(i32::from(on)))?;
        }
        if let Some(on) = f.double_strike {
            font2.put("Strike", Arg::I32(if on { 2 } else { 0 }))?;
        }
        if let Some(c) = f.caps {
            let code = match c {
                Caps::Small => 1,
                Caps::All => 2,
                _ => 0,
            };
            font2.put("Caps", Arg::I32(code))?;
        }
        if let Some(sp) = f.spacing_pt {
            font2.put("Spacing", Arg::F64(f64::from(sp)))?;
        }
    }
    Ok(())
}

/// The runs of a range, each with its font: what format_text changed, read back.
fn runs_json(range: &Dispatch) -> Vec<Value> {
    let Ok(runs) = range.call("Runs", &[]).and_then(|r| r.object("Runs")) else {
        return Vec::new();
    };
    let count = runs.int("Count").unwrap_or(0);
    (1..=count.min(200))
        .filter_map(|i| {
            let run = range
                .call("Runs", &[Arg::I32(i32::try_from(i).unwrap_or(1)), Arg::I32(1)])
                .and_then(|r| r.object("Runs"))
                .ok()?;
            let font = run.obj("Font").ok()?;
            let rgb = font.obj("Color").and_then(|c| c.int("RGB")).unwrap_or(0);
            let font2 = as_range2(&run).and_then(|r| r.obj("Font")).ok();
            let n2 = |name: &str| font2.as_ref().and_then(|f| f.int(name).ok()).unwrap_or(0);
            let mut row = json!({
                "text": text_of(&run).replace('\r', "\n"),
                "font": font.string("Name").unwrap_or_default(),
                "east_asian_font": font.string("NameFarEast").unwrap_or_default(),
                "size": font.val("Size").ok().and_then(|v| v.as_f64()),
                "bold": tri_state(&font, "Bold"),
                "italic": tri_state(&font, "Italic"),
                "color": format!("#{:02X}{:02X}{:02X}", rgb & 0xFF, (rgb >> 8) & 0xFF, (rgb >> 16) & 0xFF),
            });
            let underline = n2("UnderlineStyle");
            if underline != 0 {
                row["underline"] = underline.into();
            }
            match n2("Strike") {
                1 => row["strike"] = true.into(),
                2 => row["double_strike"] = true.into(),
                _ => {}
            }
            match n2("Caps") {
                1 => row["caps"] = "small".into(),
                2 => row["caps"] = "all".into(),
                _ => {}
            }
            if tri_state(&font, "Superscript") {
                row["superscript"] = true.into();
            }
            if tri_state(&font, "Subscript") {
                row["subscript"] = true.into();
            }
            Some(row)
        })
        .collect()
}

/// `ReadQuery::Format` for PowerPoint: the runs of what the target selects, with the paragraph
/// alignment and spacing of each range.
pub(crate) fn read_format(s: &Session, target: &Target) -> Result<(Value, bool), OfficeError> {
    let found = ranges(s, target)?;
    let truncated = found.len() > READ_RANGES;
    let parts: Vec<Value> = found
        .iter()
        .take(READ_RANGES)
        .map(|r| {
            let pf = r.obj("ParagraphFormat").ok();
            json!({
                "text": text_of(r).replace('\r', "\n"),
                "alignment": pf.as_ref().and_then(|p| p.int("Alignment").ok()).map(|a| match a {
                    1 => "left", 2 => "center", 3 => "right", 4 => "justify", 5 => "distribute", _ => "mixed",
                }),
                "runs": runs_json(r),
            })
        })
        .collect();
    Ok((json!({ "ranges": parts }), truncated))
}
