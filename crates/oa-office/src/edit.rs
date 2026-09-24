//! Edit primitives (§8.2). Tools compose these; drivers translate them to
//! object-model calls. Every `Apply` of a batch runs inside one undo group.

use serde::{Deserialize, Serialize};

/// A location inside a document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum Target {
    /// Current selection (or cursor).
    Selection,
    /// Word: paragraphs `[from, to]`, 1-based inclusive.
    Paragraphs { from: u32, to: u32 },
    /// Word: whole document body.
    Document,
    /// Word: first occurrence of `text` (after `occurrence - 1` skips).
    Find { text: String, occurrence: u32 },
    /// Excel: range on a sheet (active sheet when `sheet` is None).
    Range { sheet: Option<String>, address: String },
    /// PowerPoint: a shape on a slide (by 1-based index or name).
    Shape { slide: u32, shape: ShapeRef },
    /// PowerPoint: a whole slide.
    Slide { index: u32 },
}

/// PowerPoint shape reference.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ShapeRef {
    Index(u32),
    Name(String),
}

/// Where new text goes relative to a target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InsertAt {
    /// Replace the target.
    Replace,
    /// As paragraph(s) of their own before the target paragraph (inline before a found phrase).
    Before,
    /// As paragraph(s) of their own after the target paragraph (inline after a found phrase).
    After,
    /// Inline at the start of the target.
    Start,
    /// Inline at the end of the target; at the end of the whole document, as new paragraph(s).
    End,
}

/// Character formatting; `None` fields are left unchanged.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TextFormat {
    pub font: Option<String>,
    pub size: Option<f32>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    /// `#RRGGBB`
    pub color: Option<String>,
    /// Word highlight color name, e.g. "yellow".
    pub highlight: Option<String>,
}

/// Paragraph formatting; `None` fields are left unchanged.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ParagraphFormat {
    /// "left" | "center" | "right" | "justify"
    pub alignment: Option<String>,
    pub first_line_indent_chars: Option<f32>,
    pub left_indent_pt: Option<f32>,
    pub space_before_pt: Option<f32>,
    pub space_after_pt: Option<f32>,
    /// Multiple of single spacing, e.g. 1.5
    pub line_spacing: Option<f32>,
}

/// Excel cell formatting; `None` fields are left unchanged.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CellFormat {
    pub number_format: Option<String>,
    pub text: Option<TextFormat>,
    /// `#RRGGBB`
    pub fill: Option<String>,
    /// "thin" | "medium" | "none"
    pub border: Option<String>,
    /// "left" | "center" | "right"
    pub h_align: Option<String>,
    pub wrap: Option<bool>,
    pub column_width: Option<f32>,
    pub autofit: Option<bool>,
}

/// One edit primitive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EditOp {
    // ---- text (Word / PowerPoint shape / Excel cell text) ----
    /// Write text. Newlines start new paragraphs. Honours the request's WriteMode (typed/instant).
    WriteText { target: Target, at: InsertAt, text: String, style: Option<String>, format: Option<TextFormat> },
    /// Delete the target range (a table of contents inside it is removed with it).
    Delete { target: Target },
    FormatText { target: Target, format: TextFormat },
    FormatParagraph { target: Target, format: ParagraphFormat },
    ApplyStyle { target: Target, style: String },
    /// Bulleted or numbered list; `None` removes list formatting.
    ListFormat { target: Target, numbered: Option<bool> },
    FindReplace { find: String, replace: String, match_case: bool, whole_word: bool, all: bool },
    InsertTable { target: Target, at: InsertAt, rows: Vec<Vec<String>>, header: bool, style: Option<String> },
    InsertImage { target: Target, at: InsertAt, path: String, width_pt: Option<f32> },
    InsertBreak { target: Target, kind: BreakKind },
    HeaderFooter { header: Option<String>, footer: Option<String>, page_numbers: bool },
    PageSetup { orientation: Option<String>, paper: Option<String>, margins_cm: Option<[f32; 4]> },
    /// Word: table of contents built from the heading styles, in its own paragraph *before*
    /// `target` — normally the first paragraph after the document title. If the document already
    /// has one it is updated instead, so asking twice never produces two.
    InsertToc { target: Target, levels: u8 },
    Comment { target: Target, text: String },
    TrackChanges { on: bool },
    // ---- Excel ----
    WriteRange { sheet: Option<String>, top_left: String, values: Vec<Vec<serde_json::Value>> },
    SetFormula { sheet: Option<String>, address: String, formula: String, fill_to: Option<String> },
    FormatCells { sheet: Option<String>, address: String, format: CellFormat },
    Sort { sheet: Option<String>, address: String, key_column: u32, descending: bool, has_header: bool },
    AutoFilter { sheet: Option<String>, address: String, on: bool },
    ConditionalFormat { sheet: Option<String>, address: String, rule: String },
    CreateTable { sheet: Option<String>, address: String, name: Option<String>, style: Option<String> },
    CreateChart { sheet: Option<String>, source: String, chart_type: String, title: Option<String>, anchor: Option<String> },
    CreatePivot { source_sheet: Option<String>, source: String, dest_sheet: String, rows: Vec<String>, columns: Vec<String>, values: Vec<String>, aggregate: String },
    AddSheet { name: String },
    RenameSheet { from: String, to: String },
    DeleteSheet { name: String },
    FreezePanes { sheet: Option<String>, cell: String },
    // ---- PowerPoint ----
    AddSlide { after: Option<u32>, layout: String, title: Option<String>, body: Vec<String>, notes: Option<String> },
    AddTextBox { slide: u32, text: String, left_pt: f32, top_pt: f32, width_pt: f32, height_pt: f32, format: Option<TextFormat> },
    AddShape { slide: u32, shape: String, left_pt: f32, top_pt: f32, width_pt: f32, height_pt: f32, fill: Option<String> },
    SetNotes { slide: u32, notes: String },
    DeleteSlide { index: u32 },
    MoveSlide { from: u32, to: u32 },
    DuplicateSlide { index: u32 },
    ApplyDesign { theme_path: Option<String>, font: Option<String> },
}

/// Word break kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BreakKind {
    Page,
    Section,
    Column,
}

impl EditOp {
    /// Destructive ops require approval regardless of policy (§10.5).
    pub fn is_destructive(&self) -> bool {
        matches!(self, Self::DeleteSheet { .. } | Self::DeleteSlide { .. })
    }
}
