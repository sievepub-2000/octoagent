//! Read queries (§8.6). Results are JSON so they can be handed to the model verbatim
//! (wrapped as untrusted content by the agent).

use serde::{Deserialize, Serialize};

/// What to read from an attached document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "query", rename_all = "snake_case")]
pub enum ReadQuery {
    /// Structure summary shown on attach (all apps).
    Summary,
    /// Current selection / cursor context.
    Selection,
    /// Word: paragraphs `[from, to]` (1-based, inclusive), capped at `max_chars`.
    Paragraphs { from: u32, to: u32, max_chars: u32 },
    /// Word: one heading section by its outline index (1-based, as listed in the summary).
    Section { index: u32, max_chars: u32 },
    /// Word: table `index` (1-based) as a 2-D array of cell texts.
    Table { index: u32 },
    /// Word: comments and tracked revisions.
    Review,
    /// Excel: range values (`Value2`) or formulas, e.g. sheet "Sheet1", address "A1:D20"; capped at `max_cells`.
    Range {
        sheet: Option<String>,
        address: String,
        formulas: bool,
        max_cells: u32,
    },
    /// Excel: list sheets with used ranges, tables, charts, pivots.
    Sheets,
    /// PowerPoint: all shapes and notes of slide `index` (1-based).
    Slide { index: u32 },
    /// Find text; returns up to `max_hits` locations with a short excerpt each.
    Find {
        text: String,
        match_case: bool,
        max_hits: u32,
    },
}

/// Result of a read (already JSON-shaped for the model).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadResult {
    pub data: serde_json::Value,
    /// True when output was cut to respect the caps; the model may page with a narrower query.
    pub truncated: bool,
}
