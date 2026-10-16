//! What each program's driver can format today (D3), checked before anything changes.
//!
//! [`crate::TextFormat`] and [`crate::ParagraphFormat`] are one vocabulary for every program, but
//! no program implements all of it, and a field a driver does not map must not be dropped without
//! a word. [`check`] lists *every* field the program cannot set in one error — "Excel cannot set:
//! highlight (use format_cells fill), emphasis" — so one retry converges, and checks the size
//! against the program's own limits. Drivers call it before their first object-model call; a new
//! field stays refused on a program until that program's stage adds it to its table here.
//!
//! WPS Writer, Spreadsheets and Presentation run through the Word, Excel and PowerPoint drivers,
//! so they share those tables.

use crate::edit::{EditOp, ParagraphFormat, TextFormat};
use crate::values::{Alignment, UnderlineStyle};
use crate::{OfficeError, textspan};

/// One program's formatting capabilities.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FormatCaps {
    /// Program name, as error messages show it.
    pub program: &'static str,
    /// `TextFormat` fields the driver sets (JSON names).
    pub text: &'static [&'static str],
    /// `ParagraphFormat` fields the driver sets (JSON names).
    pub paragraph: &'static [&'static str],
    /// Underline styles the driver maps (when `underline` is supported).
    pub underline_styles: &'static [UnderlineStyle],
    /// Alignments the driver maps (when `alignment` is supported).
    pub alignments: &'static [Alignment],
    /// Smallest and largest font size in points.
    pub size_pt: (f32, f32),
    /// Sizes must be a multiple of this (Word: half points).
    pub size_step_pt: Option<f32>,
    /// What to do instead, for fields the program does not have at all.
    pub hints: &'static [(&'static str, &'static str)],
    /// The driver resolves `{"target":"text", …}` targets (part of a paragraph, words, characters).
    pub text_targets: bool,
}

const ALL_ALIGNMENTS: &[Alignment] = &[
    Alignment::Left,
    Alignment::Center,
    Alignment::Right,
    Alignment::Justify,
    Alignment::Distribute,
];

/// Every underline style (Word's `WdUnderline` has all of them).
const ALL_UNDERLINES: &[UnderlineStyle] = UnderlineStyle::ALL;

/// Word (and WPS Writer): `Range.Font` (names, size, styles, effects, spacing, emphasis marks,
/// shading), `Range.HighlightColorIndex` and `Range.ParagraphFormat` (alignment, indents in
/// characters or points, line spacing rules, spacing in points or lines, pagination, outline
/// level) — every field of the two formats (S1).
pub const WORD: FormatCaps = FormatCaps {
    program: "Word",
    text: &[
        "font",
        "latin_font",
        "east_asian_font",
        "size",
        "size_name",
        "size_steps",
        "size_delta",
        "bold",
        "italic",
        "underline",
        "underline_color",
        "strike",
        "double_strike",
        "superscript",
        "subscript",
        "caps",
        "spacing_pt",
        "scale_percent",
        "position_pt",
        "emphasis",
        "color",
        "highlight",
        "shading",
    ],
    paragraph: &[
        "alignment",
        "first_line_indent_chars",
        "first_line_indent_pt",
        "hanging_indent_chars",
        "hanging_indent_pt",
        "left_indent_chars",
        "left_indent_pt",
        "right_indent_chars",
        "right_indent_pt",
        "line_spacing",
        "line_spacing_pt",
        "line_rule",
        "space_before_pt",
        "space_before_lines",
        "space_after_pt",
        "space_after_lines",
        "keep_with_next",
        "keep_together",
        "page_break_before",
        "widow_control",
        "outline_level",
    ],
    underline_styles: ALL_UNDERLINES,
    alignments: ALL_ALIGNMENTS,
    size_pt: (1.0, 1638.0),
    size_step_pt: Some(0.5),
    hints: &[],
    text_targets: true,
};

/// Excel underlines (`XlUnderlineStyle`: none, single, double).
const EXCEL_UNDERLINES: &[UnderlineStyle] = &[
    UnderlineStyle::None,
    UnderlineStyle::Single,
    UnderlineStyle::Double,
];

/// Excel (and WPS Spreadsheets): `Range.Font` of whole cells and `Range.Characters(…).Font` of
/// part of a cell's text (S2): name, size (named sizes and steps per cell or run), bold, italic,
/// underline (single, double), strikethrough, superscript, subscript, colour.
pub const EXCEL: FormatCaps = FormatCaps {
    program: "Excel",
    text: &[
        "font",
        "size",
        "size_name",
        "size_steps",
        "size_delta",
        "bold",
        "italic",
        "underline",
        "strike",
        "superscript",
        "subscript",
        "color",
    ],
    paragraph: &[],
    underline_styles: EXCEL_UNDERLINES,
    alignments: &[],
    size_pt: (1.0, 409.0),
    size_step_pt: None,
    hints: &[
        ("highlight", "use format_cells with a fill"),
        ("shading", "use format_cells with a fill"),
        ("alignment", "use format_cells h_align"),
        ("latin_font", "Excel has one font per character; use font"),
        ("east_asian_font", "Excel has one font per character; use font"),
        ("double_strike", "Excel has one strikethrough; use strike"),
        ("left_indent_chars", "use format_cells indent"),
        ("first_line_indent_chars", "use format_cells indent"),
    ],
    text_targets: true,
};

/// PowerPoint (and WPS Presentation): `TextRange.Font`, `TextRange.ParagraphFormat`.
pub const POWERPOINT: FormatCaps = FormatCaps {
    program: "PowerPoint",
    // S3: `TextRange.Font` and, for underline styles, strikethrough, caps and spacing,
    // `TextRange2.Font` over the same characters; any part of a shape's text (text targets).
    text: &[
        "font",
        "latin_font",
        "east_asian_font",
        "size",
        "size_name",
        "size_steps",
        "size_delta",
        "bold",
        "italic",
        "underline",
        "underline_color",
        "strike",
        "double_strike",
        "superscript",
        "subscript",
        "caps",
        "spacing_pt",
        "color",
    ],
    paragraph: &["alignment", "line_spacing", "space_before_pt", "space_after_pt"],
    underline_styles: ALL_UNDERLINES,
    alignments: ALL_ALIGNMENTS,
    size_pt: (1.0, 4000.0),
    size_step_pt: Some(0.5),
    hints: &[
        ("highlight", "PowerPoint cannot highlight text; use a shape fill"),
        (
            "first_line_indent_chars",
            "PowerPoint indents by outline level; paragraph indents arrive in a later version",
        ),
        (
            "left_indent_pt",
            "PowerPoint indents by outline level; paragraph indents arrive in a later version",
        ),
    ],
    text_targets: true,
};

/// Publisher (`publisher.format_text`): `TextRange.Font`, `ParagraphFormat.Alignment`.
pub const PUBLISHER: FormatCaps = FormatCaps {
    program: "Publisher",
    text: &["font", "size", "bold", "italic", "color"],
    paragraph: &["alignment"],
    underline_styles: &[],
    alignments: &[
        Alignment::Left,
        Alignment::Center,
        Alignment::Right,
        Alignment::Justify,
    ],
    size_pt: (0.5, 999.9),
    size_step_pt: None,
    hints: &[],
    text_targets: false,
};

/// Visio (`visio.format_shape`): the shape's `Char.Size`, `Char.Style` and `Char.Color` cells.
pub const VISIO: FormatCaps = FormatCaps {
    program: "Visio",
    text: &["size", "bold", "color"],
    paragraph: &[],
    underline_styles: &[],
    alignments: &[],
    size_pt: (1.0, 400.0),
    size_step_pt: None,
    hints: &[],
    text_targets: false,
};

/// OneNote: no formatting tool yet.
pub const ONENOTE: FormatCaps = FormatCaps {
    program: "OneNote",
    text: &[],
    paragraph: &[],
    underline_styles: &[],
    alignments: &[],
    size_pt: (1.0, 400.0),
    size_step_pt: None,
    hints: &[],
    text_targets: false,
};

/// Outlook drafts: no formatting tool yet.
pub const OUTLOOK: FormatCaps = FormatCaps {
    program: "Outlook",
    text: &[],
    paragraph: &[],
    underline_styles: &[],
    alignments: &[],
    size_pt: (1.0, 1638.0),
    size_step_pt: None,
    hints: &[],
    text_targets: false,
};

/// The table of a document family's driver.
pub fn for_kind(kind: oa_core::DocKind) -> &'static FormatCaps {
    match kind {
        oa_core::DocKind::Word => &WORD,
        oa_core::DocKind::Excel => &EXCEL,
        oa_core::DocKind::PowerPoint => &POWERPOINT,
    }
}

impl FormatCaps {
    fn hint(&self, field: &str) -> Option<&'static str> {
        self.hints.iter().find(|(f, _)| *f == field).map(|(_, h)| *h)
    }

    fn unsupported_entry(&self, field: &str) -> String {
        match self.hint(field) {
            Some(h) => format!("{field} ({h})"),
            None => field.to_owned(),
        }
    }
}

/// Fields of `text` / `paragraph` the program cannot set, each with its hint.
fn unsupported(
    text: Option<&TextFormat>,
    paragraph: Option<&ParagraphFormat>,
    caps: &FormatCaps,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(format) = text {
        for field in format.given() {
            if !caps.text.contains(&field) {
                out.push(caps.unsupported_entry(field));
            }
        }
        if let Some(u) = format.underline
            && caps.text.contains(&"underline")
            && !caps.underline_styles.contains(&u.style())
        {
            out.push(format!(
                "underline \"{}\" ({} underlines: {})",
                u.style(),
                caps.program,
                caps.underline_styles
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    if let Some(format) = paragraph {
        for field in format.given() {
            if !caps.paragraph.contains(&field) {
                out.push(caps.unsupported_entry(field));
            }
        }
        if let Some(a) = format.alignment
            && caps.paragraph.contains(&"alignment")
            && !caps.alignments.contains(&a)
        {
            out.push(format!(
                "alignment \"{a}\" ({} aligns: {})",
                caps.program,
                caps.alignments
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    out
}

/// Check a character and/or paragraph format against a program before anything changes:
/// every field the program cannot set is listed in one `Unsupported` error; a format that
/// contradicts itself or a size outside the program's limits is an `InvalidArgument`.
pub fn check(
    text: Option<&TextFormat>,
    paragraph: Option<&ParagraphFormat>,
    caps: &FormatCaps,
) -> Result<(), OfficeError> {
    let missing = unsupported(text, paragraph, caps);
    if !missing.is_empty() {
        return Err(OfficeError::Unsupported(format!(
            "{} cannot set: {}",
            caps.program,
            missing.join(", ")
        )));
    }
    if let Some(format) = text {
        format.validate().map_err(OfficeError::InvalidArgument)?;
        if let Some(size) = format.size {
            check_size(size, caps)?;
        }
    }
    if let Some(format) = paragraph {
        format.validate().map_err(OfficeError::InvalidArgument)?;
    }
    Ok(())
}

/// [`check`] for a character format alone.
pub fn check_text(format: &TextFormat, caps: &FormatCaps) -> Result<(), OfficeError> {
    check(Some(format), None, caps)
}

/// [`check`] for a paragraph format alone.
pub fn check_paragraph(format: &ParagraphFormat, caps: &FormatCaps) -> Result<(), OfficeError> {
    check(None, Some(format), caps)
}

/// A font size against the program's limits (and Word's half-point grid).
pub fn check_size(size: f32, caps: &FormatCaps) -> Result<(), OfficeError> {
    let (min, max) = caps.size_pt;
    if !size.is_finite() || size < min || size > max {
        return Err(OfficeError::InvalidArgument(format!(
            "size {size} pt is out of range for {}: {min}-{max} pt",
            caps.program
        )));
    }
    if let Some(step) = caps.size_step_pt {
        let steps = size / step;
        if (steps - steps.round()).abs() > 1e-3 {
            return Err(OfficeError::InvalidArgument(format!(
                "size {size} pt: {} sizes go in steps of {step} pt (e.g. {} or {})",
                caps.program,
                (steps.floor() * step),
                (steps.ceil() * step)
            )));
        }
    }
    Ok(())
}

/// Check a whole batch before its first change: what [`EditOp::validate`] checks, every format
/// against `caps`, and a clean refusal of text targets the driver does not handle yet.
/// Errors name the operation's position in the batch.
pub fn preflight(ops: &[EditOp], caps: &FormatCaps) -> Result<(), OfficeError> {
    let at = |i: usize, e: OfficeError| e.with_note(&format!("operation {}; nothing was changed", i + 1));
    for (i, op) in ops.iter().enumerate() {
        op.validate()
            .map_err(|m| at(i, OfficeError::InvalidArgument(m)))?;
        if !caps.text_targets && op.target().is_some_and(crate::edit::Target::is_text) {
            return Err(at(i, textspan::not_yet(caps.program)));
        }
        let mut texts = op.text_formats().into_iter();
        let first = texts.next();
        check(first, op.paragraph_format(), caps).map_err(|e| at(i, e))?;
        for format in texts {
            check_text(format, caps).map_err(|e| at(i, e))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Target;
    use crate::values::{Highlight, Underline};

    fn text(v: serde_json::Value) -> TextFormat {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn excel_refuses_highlight_with_the_fill_hint_and_lists_everything_at_once() {
        let f = text(serde_json::json!({ "bold": true, "highlight": "yellow", "emphasis": "dot" }));
        let e = check_text(&f, &EXCEL).unwrap_err();
        assert!(matches!(e, OfficeError::Unsupported(_)), "{e:?}");
        let m = e.to_string();
        assert!(
            m.contains("Excel cannot set: emphasis, highlight (use format_cells with a fill)"),
            "{m}"
        );
    }

    #[test]
    fn today_s_fields_pass_and_new_ones_wait_for_their_stage() {
        let old = text(serde_json::json!({
            "font": "宋体", "size": 12, "bold": true, "italic": true, "underline": true, "color": "red"
        }));
        for caps in [&WORD, &EXCEL, &POWERPOINT] {
            assert_eq!(
                check_text(&old, caps).map_err(|e| e.to_string()),
                Ok(()),
                "{}",
                caps.program
            );
        }
        let steps = text(serde_json::json!({ "size_steps": 1 }));
        assert!(check_text(&steps, &WORD).is_ok(), "Word has size_steps (S1)");
        assert!(check_text(&steps, &EXCEL).is_ok(), "Excel has size_steps (S2)");
        assert!(
            check_text(&steps, &POWERPOINT).is_ok(),
            "PowerPoint has size_steps (S3)"
        );
        for caps in [&PUBLISHER, &VISIO] {
            assert!(
                check_text(&steps, caps).is_err(),
                "{} has no size_steps yet",
                caps.program
            );
        }
        let double = TextFormat {
            underline: Some(Underline::Style(UnderlineStyle::Double)),
            ..TextFormat::default()
        };
        assert!(check_text(&double, &WORD).is_ok(), "Word has every underline");
        assert!(
            check_text(&double, &POWERPOINT).is_ok(),
            "PowerPoint has underline styles (S3)"
        );
        let m = check_text(&double, &EXCEL).map_err(|e| e.to_string());
        assert!(m.is_ok(), "Excel has double underlines: {m:?}");
        let highlight = TextFormat {
            highlight: Some(Highlight::DarkBlue),
            ..TextFormat::default()
        };
        assert!(check_text(&highlight, &WORD).is_ok());
        assert!(
            check_text(&highlight, &POWERPOINT)
                .unwrap_err()
                .to_string()
                .contains("shape fill")
        );
    }

    #[test]
    fn word_sets_every_field_of_both_formats() {
        let text = crate::catalog::text_fields_for(Some(oa_core::DocKind::Word));
        let all_text = TextFormat {
            size: Some(12.0),
            ..TextFormat::default()
        };
        assert!(check_text(&all_text, &WORD).is_ok());
        for field in serde_json::to_value(schemars::schema_for!(TextFormat)).unwrap()["properties"]
            .as_object()
            .unwrap()
            .keys()
        {
            assert!(WORD.text.contains(&field.as_str()), "Word lacks {field}");
            assert!(text.contains(field), "{field}");
        }
        for field in serde_json::to_value(schemars::schema_for!(ParagraphFormat)).unwrap()["properties"]
            .as_object()
            .unwrap()
            .keys()
        {
            assert!(WORD.paragraph.contains(&field.as_str()), "Word lacks {field}");
        }
    }

    #[test]
    fn excel_sets_the_cell_font_fields_and_names_the_rest() {
        let ok = text(serde_json::json!({
            "font": "等线", "size_name": "小四", "bold": true, "underline": "double",
            "strike": true, "superscript": true, "color": "red"
        }));
        assert_eq!(check_text(&ok, &EXCEL).map_err(|e| e.to_string()), Ok(()));
        let wavy = text(serde_json::json!({ "underline": "wavy" }));
        let m = check_text(&wavy, &EXCEL).unwrap_err().to_string();
        assert!(
            m.contains("underline \"wavy\"") && m.contains("none, single, double"),
            "{m}"
        );
        let fonts = text(serde_json::json!({ "east_asian_font": "黑体", "double_strike": true }));
        let m = check_text(&fonts, &EXCEL).unwrap_err().to_string();
        assert!(
            m.contains("east_asian_font (Excel has one font") && m.contains("use strike"),
            "{m}"
        );
    }

    #[test]
    fn sizes_are_checked_against_each_program() {
        assert!(check_size(1638.0, &WORD).is_ok());
        let e = check_size(1638.5, &WORD).unwrap_err().to_string();
        assert!(e.contains("1-1638"), "{e}");
        let e = check_size(10.3, &WORD).unwrap_err().to_string();
        assert!(e.contains("steps of 0.5") && e.contains("10.5"), "{e}");
        assert!(check_size(10.5, &WORD).is_ok());
        assert!(check_size(409.0, &EXCEL).is_ok());
        assert!(check_size(410.0, &EXCEL).is_err());
        assert!(
            check_size(1000.0, &VISIO)
                .unwrap_err()
                .to_string()
                .contains("1-400")
        );
        assert!(check_size(0.5, &PUBLISHER).is_ok());
        assert!(check_size(1200.0, &PUBLISHER).is_err());
    }

    #[test]
    fn paragraph_fields_and_values_are_checked_too() {
        let p: ParagraphFormat =
            serde_json::from_value(serde_json::json!({ "alignment": "distribute", "left_indent_pt": 10 }))
                .unwrap();
        assert!(check_paragraph(&p, &WORD).is_ok());
        let m = check_paragraph(&p, &POWERPOINT).unwrap_err().to_string();
        assert!(m.contains("left_indent_pt (PowerPoint indents"), "{m}");
        let m = check_paragraph(&p, &PUBLISHER).unwrap_err().to_string();
        assert!(m.contains("alignment \"distribute\""), "{m}");
        let m = check_paragraph(&p, &EXCEL).unwrap_err().to_string();
        assert!(m.contains("format_cells h_align"), "{m}");
    }

    #[test]
    fn a_batch_is_refused_whole_before_anything_changes() {
        let ops: Vec<EditOp> = serde_json::from_value(serde_json::json!([
            { "op": "write_text", "target": { "target": "document" }, "at": "end", "text": "x" },
            { "op": "format_text", "target": { "target": "document" }, "format": { "emphasis": "dot" } }
        ]))
        .unwrap();
        let e = preflight(&ops, &EXCEL).unwrap_err().to_string();
        assert!(e.contains("operation 2") && e.contains("emphasis"), "{e}");
        assert!(preflight(&ops, &WORD).is_ok(), "Word has emphasis marks (S1)");
        let text_target: Vec<EditOp> = serde_json::from_value(serde_json::json!([{
            "op": "format_text",
            "target": { "target": "text", "in": { "target": "document" }, "find": { "text": "重要" } },
            "format": { "bold": true }
        }]))
        .unwrap();
        assert!(
            preflight(&text_target, &POWERPOINT).is_ok(),
            "PowerPoint resolves text targets inside shapes (S3)"
        );
        let e = preflight(&text_target, &PUBLISHER).unwrap_err();
        assert!(matches!(e, OfficeError::Unsupported(_)));
        assert!(
            preflight(&text_target, &WORD).is_ok(),
            "Word resolves text targets (S1)"
        );
        assert!(
            preflight(&text_target, &EXCEL).is_ok(),
            "Excel resolves text targets inside cells (S2)"
        );
        const { assert!(WORD.text_targets && POWERPOINT.text_targets && EXCEL.text_targets) };
        let fine: Vec<EditOp> = vec![EditOp::Delete {
            target: Target::Selection,
        }];
        assert!(preflight(&fine, &POWERPOINT).is_ok());
    }
}
