//! Read queries (§8.6). Results are JSON so they can be handed to the model verbatim
//! (wrapped as untrusted content by the agent).
//!
//! As in [`crate::edit`], the first paragraph of each doc comment is the terse line of the
//! per-request tool schema; the rest is shown by `document.capabilities` only.

use serde::{Deserialize, Serialize};

use crate::edit::Target;

const fn twenty_thousand() -> u32 {
    20_000
}
const fn two_thousand() -> u32 {
    2_000
}
const fn twenty() -> u32 {
    20
}

/// What to read from an attached document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "query", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReadQuery {
    /// Structure and text: start here.
    ///
    /// All programs; shown on attach: Word outline and opening text, Excel sheets and the first
    /// sheet's cells, PowerPoint slide titles.
    Summary,
    /// The current selection or cursor and its surroundings.
    Selection,
    /// Paragraphs `from`-`to` (1-based, inclusive), each with its number.
    ///
    /// Word. A `to` past the end reads to the end; a `from` past the end is refused. Each
    /// paragraph comes with its style, its outline level when it is a heading, its generated
    /// number ("第1章", "1.2", a bullet) when it has one, and `table` when it sits in a table.
    /// Example: {"query":"paragraphs","from":1,"to":50}
    Paragraphs {
        /// First paragraph, 1-based.
        #[schemars(range(min = 1))]
        from: u32,
        /// Last paragraph, 1-based, inclusive.
        #[schemars(range(min = 1))]
        to: u32,
        /// Most characters returned (default 20000; 0 = no limit).
        ///
        /// `truncated` in the result says when the text was cut.
        #[serde(default = "twenty_thousand")]
        max_chars: u32,
    },
    /// One heading section by its 1-based outline index (as the summary lists it).
    ///
    /// Word. Up to the next heading of the same or a higher level.
    Section {
        /// Section number, 1-based.
        #[schemars(range(min = 1))]
        index: u32,
        /// Stop after this many characters (default 20000; 0 = no limit).
        #[serde(default = "twenty_thousand")]
        max_chars: u32,
    },
    /// Table `index` (1-based) as a 2-D array of cell texts.
    ///
    /// Word.
    Table {
        /// Table number, 1-based, in document order.
        #[schemars(range(min = 1))]
        index: u32,
    },
    /// Comments and tracked revisions.
    ///
    /// Word.
    Review,
    /// Cell values, displayed text or formulas of a range.
    ///
    /// Excel. values: value (default: the cells' values read in one call, numbers as numbers,
    /// dates of a date-formatted column as yyyy-mm-dd, errors as "#DIV/0!"), text (what the cells
    /// show, e.g. "12.5%", read cell by cell, at most 2000 cells) or formula (formulas as written,
    /// dynamic arrays without "@"; constants as they are). formulas true is the older way of
    /// asking for formula. Example: {"query":"range","sheet":"Sheet1","address":"A1:D20"}
    Range {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// A1 address, e.g. "A1:D20".
        address: String,
        /// Formulas instead of values (same as values formula). Default false.
        #[serde(default)]
        formulas: bool,
        /// value (default), text or formula.
        values: Option<RangeValues>,
        /// Most cells returned (default 2000, at most 10000; 0 = the default).
        #[serde(default = "two_thousand")]
        max_cells: u32,
    },
    /// Sheets with their tables, charts, pivots, names, validations and conditional formats.
    ///
    /// Excel. Per sheet: name, used_range, cells, frozen cell, tables [{name, range, style}],
    /// charts [{name, index, type, title, series [{name, chart_type, axis, values}], left/top/
    /// width/height pt}], pivots [{name, range, source, rows, columns, filters, values}],
    /// validations [{range, kind}], conditional_formats [{range, kind}]; then the chart sheets,
    /// the workbook's names [{name, refers_to}], its file format and whether it holds VBA code.
    /// Read it to check charts and pivots after creating them, and for the names format_chart and
    /// format_series take.
    Sheets,
    /// The texts, animations and notes of slide `index` (1-based).
    ///
    /// PowerPoint.
    Slide {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        index: u32,
    },
    /// Find text: up to `max_hits` places with a short excerpt each.
    ///
    /// Hits are numbered in the order a text target's `find.occurrence` counts them.
    Find {
        /// Text to find (not empty), matched literally.
        text: String,
        /// Upper and lower case must match. Default false.
        #[serde(default)]
        match_case: bool,
        /// Most hits returned (default 20, at most 200; 0 = the default).
        #[serde(default = "twenty")]
        max_hits: u32,
    },
    /// The formatting of a target's text (runs with font, size, colour …; paragraphs).
    ///
    /// Word. The text is split into runs of uniform formatting, each with its text and the
    /// format fields of document.edit (font, east_asian_font, size, size_name, bold, color,
    /// underline …; only what is set), followed by the paragraph format of every paragraph
    /// touched (alignment, indents in characters and points, line spacing, spacing, style,
    /// outline level). Check a change with it. Example:
    /// {"query":"format","target":{"target":"text","in":{"target":"paragraphs","from":3,"to":3},"find":{"text":"重要"}}}
    ///
    /// Excel: a range target lists each cell (at most 200) with its value, number_format, font
    /// (font, size, bold, italic, underline, strike, color …), fill, h_align, v_align, wrap,
    /// indent and merged; a cell whose text mixes formats also lists its runs (text and font
    /// fields). A text target lists the runs of the part it selects. Example:
    /// {"query":"format","target":{"target":"range","address":"B3"}}
    Format {
        /// What to read: any document.edit target.
        target: Target,
    },
    /// Sections (page setup, headers/footers, page numbers), tables of contents, bookmarks, notes.
    ///
    /// Word. Every section with its first paragraph, start, paper size and margins (cm),
    /// columns, page-number style and restart, and its primary / first-page / even-page header
    /// and footer (text, field codes, whether it continues the previous section's); then the
    /// tables of contents and of figures, the bookmarks with their paragraph, captions, footnotes
    /// and endnotes. Read it to check long-document work.
    Layout,
    /// The styles in use (and the built-in headings) with font, size and paragraph settings.
    ///
    /// Word. Each style with its type, base style, font (Latin and East Asian), size and named
    /// size, bold, alignment, line spacing, first-line indent in characters, outline level and,
    /// for numbered headings, its number format.
    Styles,
}

crate::lenient_enum! {
    /// What a range read returns for each cell.
    pub enum RangeValues {
        /// The value: numbers as numbers, text as text (one call for the whole block).
        Value = "value" ["values", "raw", "value2", "值"],
        /// The text the cell shows, formatted ("12.5%", "2026/10/1").
        Text = "text" ["displayed", "display", "shown", "显示", "文本"],
        /// The formula (a constant as it is).
        Formula = "formula" ["formulas", "公式"],
    }
}

impl RangeValues {
    /// What a `Range` query asks for: `values` when given, else `formulas`' choice (the older
    /// field), else plain values.
    pub fn of(values: Option<RangeValues>, formulas: bool) -> RangeValues {
        match (values, formulas) {
            (Some(v), _) => v,
            (None, true) => RangeValues::Formula,
            (None, false) => RangeValues::Value,
        }
    }
}

/// Result of a read (already JSON-shaped for the model).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadResult {
    pub data: serde_json::Value,
    /// True when output was cut to respect the caps; the model may page with a narrower query.
    pub truncated: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_default_when_left_out_and_old_explicit_values_still_parse() {
        let q: ReadQuery =
            serde_json::from_value(serde_json::json!({ "query": "paragraphs", "from": 1, "to": 5 })).unwrap();
        assert_eq!(
            q,
            ReadQuery::Paragraphs {
                from: 1,
                to: 5,
                max_chars: 20_000
            }
        );
        let q: ReadQuery = serde_json::from_value(serde_json::json!({
            "query": "range", "sheet": null, "address": "A1:B2", "formulas": false, "max_cells": 100
        }))
        .unwrap();
        assert!(matches!(q, ReadQuery::Range { max_cells: 100, .. }));
        let q: ReadQuery =
            serde_json::from_value(serde_json::json!({ "query": "find", "text": "预算" })).unwrap();
        assert_eq!(
            q,
            ReadQuery::Find {
                text: "预算".into(),
                match_case: false,
                max_hits: 20
            }
        );
        let q: ReadQuery = serde_json::from_value(serde_json::json!({
            "query": "format", "target": { "target": "paragraphs", "from": 2, "to": 2 }
        }))
        .unwrap();
        assert!(matches!(q, ReadQuery::Format { .. }));
        for (raw, want) in [("layout", ReadQuery::Layout), ("styles", ReadQuery::Styles)] {
            let q: ReadQuery = serde_json::from_value(serde_json::json!({ "query": raw })).unwrap();
            assert_eq!(q, want);
            assert_eq!(serde_json::to_value(&q).unwrap()["query"], raw);
        }
    }

    #[test]
    fn every_query_and_field_is_documented_in_the_schema() {
        let schema = serde_json::to_value(schemars::schema_for!(ReadQuery)).unwrap();
        for v in schema["oneOf"].as_array().unwrap() {
            let tag = v["properties"]["query"]["const"].as_str().unwrap();
            assert!(v["description"].as_str().is_some_and(|d| !d.is_empty()), "{tag}");
            for (name, prop) in v["properties"].as_object().unwrap() {
                if name != "query" {
                    assert!(prop.get("description").is_some(), "{tag}.{name}");
                }
            }
        }
    }

    #[test]
    fn unknown_fields_of_a_query_are_refused() {
        let e = serde_json::from_value::<ReadQuery>(serde_json::json!({
            "query": "paragraphs", "from": 1, "to": 5, "limit": 3
        }))
        .unwrap_err();
        assert!(e.to_string().contains("unknown field `limit`"), "{e}");
    }
}
