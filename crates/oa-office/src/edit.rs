//! Edit primitives (§8.2). Tools compose these; drivers translate them to
//! object-model calls. Every `Apply` of a batch runs inside one undo group.
//!
//! The doc comments here are the model's manual: schemars copies them into the `document.edit`
//! schema, so every field says its unit, range, default and which programs use it. Numbers that
//! name things (paragraphs, slides, columns) are 1-based. Unknown fields are refused, naming the
//! fields that exist, so a misspelt `colour` cannot silently do nothing.
//!
//! The first paragraph of each comment is the terse line the per-request tool schema shows (unit,
//! range, allowed values); later paragraphs (after a blank `///` line) hold the long explanation,
//! which only `document.capabilities` hands out. Keep the first paragraph to one short line.

use serde::{Deserialize, Serialize};

use crate::ladder::{SizeName, SizeSpec};
use crate::textspan::{CharSpan, FindSpan, TextSpan};
use crate::values::{
    Alignment, BorderWeight, Caps, Color, Emphasis, Highlight, LineRule, Orientation, Position, Underline,
};
use crate::vocab::{
    Aggregate, AlertStyle, AnimEffect, AnimTrigger, AxisGroup, BorderEdge, BorderLine, CaptionPosition,
    ChartType, CompareOp, ConditionKind, FilterKind, GroupBy, HeaderFooterKind, IconSet, LabelPosition,
    LegendPosition, MarkerStyle, NumberingPreset, Numerals, PageNumberStyle, PlotBy, RefShow, SectionStart,
    ShowAs, StatMeasure, StyleKind, TabLeader, TransitionEffect, TrendlineKind, ValidationKind,
    VerticalAlign,
};
use crate::wordkit;

const fn one() -> u32 {
    1
}
const fn yes() -> bool {
    true
}
const fn three() -> u8 {
    3
}
fn sum() -> Aggregate {
    Aggregate::Sum
}

/// A location inside a document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "target", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    /// The user's current selection (or the cursor).
    ///
    /// Word, Excel, PowerPoint: what is selected in the attached window right now.
    Selection,
    /// Paragraphs `from`-`to` (1-based, inclusive) as the last read numbered them.
    ///
    /// Word. Example: {"target":"paragraphs","from":3,"to":3}
    Paragraphs {
        /// First paragraph, 1-based.
        #[schemars(range(min = 1))]
        from: u32,
        /// Last paragraph, 1-based, inclusive (equal to `from` for one paragraph).
        #[schemars(range(min = 1))]
        to: u32,
    },
    /// The whole document body.
    ///
    /// Word.
    Document,
    /// The `occurrence`-th match of `text` in the body (Excel: in the active sheet's cells).
    ///
    /// Word; Excel (counted cell by cell along the rows, several matches in one cell each count).
    /// Short form of
    /// {"target":"text","in":{"target":"document"},"find":{"text":…,"occurrence":…}}.
    Find {
        /// Text to find, matched literally.
        text: String,
        /// Which match, 1 = first (default 1).
        #[serde(default = "one")]
        #[schemars(range(min = 1))]
        occurrence: u32,
    },
    /// Cells in A1 notation.
    ///
    /// Excel. Example: {"target":"range","sheet":"Sheet1","address":"B2:D9"}
    Range {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// A1 address of a cell or block, e.g. "A1" or "A1:C10".
        address: String,
    },
    /// One shape on a slide.
    ///
    /// PowerPoint. Example: {"target":"shape","slide":2,"shape":"Title 1"}
    Shape {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// The shape: its 1-based position on the slide or its name.
        shape: ShapeRef,
    },
    /// A whole slide (text operations: its main text placeholder).
    ///
    /// PowerPoint.
    Slide {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        index: u32,
    },
    /// Part of the text inside another target: cell, paragraph, sentence, word, match or chars.
    ///
    /// Narrowed in this order: cell, paragraph, sentence, word, find, chars (each step inside the
    /// previous one). Excel: in a range (or the selection, or document = the active sheet); cell is
    /// [row, column] inside the range, paragraph a line inside the cell; only literal text (not a
    /// formula or number) can be formatted in part. Example (2nd "重要" in paragraph 3):
    /// {"target":"text","in":{"target":"paragraphs","from":3,"to":3},"find":{"text":"重要","occurrence":2}}
    /// Excel ("合计" in B3 bold red):
    /// {"target":"text","in":{"target":"range","address":"B3"},"find":{"text":"合计"}}
    Text {
        /// The container: document, selection, paragraphs, range, shape or slide.
        #[serde(rename = "in")]
        within: Box<Target>,
        /// Cell [row, column], both 1-based: of a table (Word, PowerPoint) or of the range (Excel).
        cell: Option<[u32; 2]>,
        /// Paragraph inside the container, 1-based.
        #[schemars(range(min = 1))]
        paragraph: Option<u32>,
        /// Sentence, 1-based.
        #[schemars(range(min = 1))]
        sentence: Option<u32>,
        /// Word, 1-based.
        #[schemars(range(min = 1))]
        word: Option<u32>,
        /// A match of some text.
        find: Option<FindSpan>,
        /// Characters: start (0-based) and len, in Unicode characters.
        chars: Option<CharSpan>,
    },
}

impl Target {
    /// The target's tag, as written in JSON (`"paragraphs"`, `"text"` …).
    pub fn kind(&self) -> &'static str {
        match self {
            Target::Selection => "selection",
            Target::Paragraphs { .. } => "paragraphs",
            Target::Document => "document",
            Target::Find { .. } => "find",
            Target::Range { .. } => "range",
            Target::Shape { .. } => "shape",
            Target::Slide { .. } => "slide",
            Target::Text { .. } => "text",
        }
    }

    /// The container and refinements of a `text` target.
    pub fn text_span(&self) -> Option<(&Target, TextSpan)> {
        match self {
            Target::Text {
                within,
                cell,
                paragraph,
                sentence,
                word,
                find,
                chars,
            } => Some((
                within.as_ref(),
                TextSpan {
                    cell: *cell,
                    paragraph: *paragraph,
                    sentence: *sentence,
                    word: *word,
                    find: find.clone(),
                    chars: *chars,
                },
            )),
            _ => None,
        }
    }

    /// Whether this is a `text` target.
    pub fn is_text(&self) -> bool {
        matches!(self, Target::Text { .. })
    }

    /// Check what can be checked without the document (paragraph numbers, a text target's
    /// numbers and search).
    pub fn validate(&self) -> Result<(), String> {
        if let Target::Paragraphs { from, to } = self {
            if *from == 0 || *to == 0 {
                return Err(format!("paragraphs {from}-{to}: paragraphs are numbered from 1"));
            }
            if to < from {
                return Err(format!("paragraphs {from}-{to}: `to` must not be before `from`"));
            }
        }
        if let Some((within, span)) = self.text_span() {
            if matches!(within, Target::Text { .. } | Target::Find { .. }) {
                return Err(format!(
                    "a text target's \"in\" cannot be a {} target; put find, paragraph or chars on the text target itself",
                    within.kind()
                ));
            }
            within.validate()?;
            span.validate()?;
        }
        Ok(())
    }
}

/// A shape: its 1-based position on the slide, its name ("Title 1") or {"id": n}.
///
/// The position is the one `document.read` lists the slide's shapes in; names such as
/// "Rectangle 5" are PowerPoint's own; the id (`Shape.Id`, listed by the slide read) never
/// changes while shapes are added or removed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ShapeRef {
    /// 1-based position.
    Index(u32),
    /// Shape name.
    Name(String),
    /// PowerPoint's shape id.
    Id {
        /// `Shape.Id`, as the slide read lists it.
        id: u32,
    },
}

/// Where new text goes: replace the target, before/after it (own paragraphs), start/end of it.
///
/// before and after insert whole paragraphs next to the target paragraph (inline next to a found
/// phrase); start and end insert inline; end of the whole document adds new paragraphs.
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

/// Character formatting; only the fields given change.
///
/// Each program supports its own subset: a field the program cannot set is refused before
/// anything changes, with the list of such fields. At most one of size, size_name, size_steps and
/// size_delta.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextFormat {
    /// Font name, e.g. "微软雅黑".
    ///
    /// A Chinese, Japanese or Korean font ("宋体", "微软雅黑") sets the font of East Asian and
    /// Latin text alike; any other font ("Times New Roman") only the font of Latin letters and
    /// digits, as Word's font box does. latin_font and east_asian_font set one of them.
    pub font: Option<String>,
    /// Font for Latin letters and digits only.
    pub latin_font: Option<String>,
    /// Font for Chinese, Japanese and Korean characters only, e.g. "黑体".
    pub east_asian_font: Option<String>,
    /// Size in pt (Word 1-1638 in 0.5 steps, Excel 1-409, PowerPoint 1-4000).
    pub size: Option<f32>,
    /// Chinese named size (五号 = 10.5 pt, 小四 = 12 pt …).
    ///
    /// 初号 42, 小初 36, 一号 26, 小一 24, 二号 22, 小二 18, 三号 16, 小三 15, 四号 14, 小四 12,
    /// 五号 10.5, 小五 9, 六号 7.5, 小六 6.5, 七号 5.5, 八号 5 (points).
    pub size_name: Option<SizeName>,
    /// Named sizes up (+) or down (-) from each run's own size: "增大一号" = 1.
    ///
    /// A size between two names first lands on the next name in that direction.
    #[schemars(range(min = -15, max = 15))]
    pub size_steps: Option<i32>,
    /// Add this many points to each run's own size (negative = smaller).
    pub size_delta: Option<f32>,
    /// Bold on or off.
    pub bold: Option<bool>,
    /// Italic on or off.
    pub italic: Option<bool>,
    /// true (single), false (none) or a style name.
    ///
    /// Styles: none, single, double, thick, dotted, dash, wavy, words.
    pub underline: Option<Underline>,
    /// Colour of the underline.
    pub underline_color: Option<Color>,
    /// Strikethrough (one line).
    pub strike: Option<bool>,
    /// Double strikethrough.
    pub double_strike: Option<bool>,
    /// Superscript (not together with subscript).
    pub superscript: Option<bool>,
    /// Subscript.
    pub subscript: Option<bool>,
    /// Capitals: none, small (small capitals) or all.
    pub caps: Option<Caps>,
    /// Extra space between characters in points (negative = condensed).
    pub spacing_pt: Option<f32>,
    /// Character width in percent of normal (100), 1-600.
    #[schemars(range(min = 1, max = 600))]
    pub scale_percent: Option<f32>,
    /// Raise (+) or lower (-) the text from the baseline, in points.
    pub position_pt: Option<f32>,
    /// East Asian emphasis mark (着重号): none, dot, circle, comma, under_dot.
    pub emphasis: Option<Emphasis>,
    /// Text colour.
    pub color: Option<Color>,
    /// Highlighter colour (Word's marker pen).
    pub highlight: Option<Highlight>,
    /// Background shading behind the characters.
    pub shading: Option<Color>,
}

impl TextFormat {
    /// The JSON names of the fields this format sets, in declaration order.
    pub fn given(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        let mut add = |set: bool, name: &'static str| {
            if set {
                out.push(name);
            }
        };
        add(self.font.is_some(), "font");
        add(self.latin_font.is_some(), "latin_font");
        add(self.east_asian_font.is_some(), "east_asian_font");
        add(self.size.is_some(), "size");
        add(self.size_name.is_some(), "size_name");
        add(self.size_steps.is_some(), "size_steps");
        add(self.size_delta.is_some(), "size_delta");
        add(self.bold.is_some(), "bold");
        add(self.italic.is_some(), "italic");
        add(self.underline.is_some(), "underline");
        add(self.underline_color.is_some(), "underline_color");
        add(self.strike.is_some(), "strike");
        add(self.double_strike.is_some(), "double_strike");
        add(self.superscript.is_some(), "superscript");
        add(self.subscript.is_some(), "subscript");
        add(self.caps.is_some(), "caps");
        add(self.spacing_pt.is_some(), "spacing_pt");
        add(self.scale_percent.is_some(), "scale_percent");
        add(self.position_pt.is_some(), "position_pt");
        add(self.emphasis.is_some(), "emphasis");
        add(self.color.is_some(), "color");
        add(self.highlight.is_some(), "highlight");
        add(self.shading.is_some(), "shading");
        out
    }

    /// What the format asks the size to become, if anything (call [`TextFormat::validate`]
    /// first: with two size fields only the first is reported).
    pub fn size_spec(&self) -> Option<SizeSpec> {
        self.size
            .map(SizeSpec::Points)
            .or(self.size_name.map(SizeSpec::Named))
            .or(self.size_steps.map(SizeSpec::Steps))
            .or(self.size_delta.map(SizeSpec::Delta))
    }

    /// Check the format on its own: one way of giving the size, no contradictions, numbers in
    /// range. Program limits are checked by [`crate::format_caps`].
    pub fn validate(&self) -> Result<(), String> {
        let sizes: Vec<&str> = [
            (self.size.is_some(), "size"),
            (self.size_name.is_some(), "size_name"),
            (self.size_steps.is_some(), "size_steps"),
            (self.size_delta.is_some(), "size_delta"),
        ]
        .iter()
        .filter(|(set, _)| *set)
        .map(|(_, n)| *n)
        .collect();
        if sizes.len() > 1 {
            return Err(format!(
                "give only one of size, size_name, size_steps and size_delta (got {})",
                sizes.join(" and ")
            ));
        }
        for (name, value) in [
            ("font", &self.font),
            ("latin_font", &self.latin_font),
            ("east_asian_font", &self.east_asian_font),
        ] {
            if value.as_deref().is_some_and(|v| v.trim().is_empty()) {
                return Err(format!("{name} is empty; give a font name or leave it out"));
            }
        }
        if let Some(size) = self.size
            && (!size.is_finite() || size <= 0.0)
        {
            return Err(format!("size {size} pt: a size is a positive number of points"));
        }
        if let Some(steps) = self.size_steps {
            if steps == 0 {
                return Err(
                    "size_steps 0 changes nothing; give +1 to go one size up or -1 to go one down".into(),
                );
            }
            // `unsigned_abs`: `abs` of i32::MIN overflows (a panic in a debug build, inside the
            // argument check the engine runs on model input).
            if steps.unsigned_abs() > crate::ladder::MAX_STEPS.unsigned_abs() {
                return Err(format!(
                    "size_steps {steps}: the named sizes are only 16 steps long (-15 to 15)"
                ));
            }
        }
        if let Some(delta) = self.size_delta
            && (!delta.is_finite() || delta == 0.0)
        {
            return Err(format!("size_delta {delta}: give a non-zero number of points"));
        }
        if self.superscript == Some(true) && self.subscript == Some(true) {
            return Err("superscript and subscript cannot both be true".into());
        }
        if self.strike == Some(true) && self.double_strike == Some(true) {
            return Err("strike and double_strike cannot both be true".into());
        }
        if let Some(scale) = self.scale_percent
            && !(1.0..=600.0).contains(&scale)
        {
            return Err(format!("scale_percent {scale} is out of range: 1-600"));
        }
        for (name, value) in [("spacing_pt", self.spacing_pt), ("position_pt", self.position_pt)] {
            if value.is_some_and(|v| !v.is_finite()) {
                return Err(format!("{name} must be a number of points"));
            }
        }
        Ok(())
    }
}

/// Paragraph formatting; only the fields given change; one unit per measure.
///
/// Indents and spacing come in two units: give one of each pair (`_chars` or `_pt`, `_pt` or
/// `_lines`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParagraphFormat {
    /// Alignment (justify = 两端对齐, distribute = 分散对齐).
    pub alignment: Option<Alignment>,
    /// First-line indent in characters: "首行缩进 2 字符" = 2 (negative: the first line hangs out
    /// to the left, Word's hanging indent).
    pub first_line_indent_chars: Option<f32>,
    /// First-line indent in points (negative: hanging).
    pub first_line_indent_pt: Option<f32>,
    /// Hanging indent (悬挂缩进) in characters: the first line starts this far left of the rest.
    pub hanging_indent_chars: Option<f32>,
    /// Hanging indent in points.
    pub hanging_indent_pt: Option<f32>,
    /// Indent of the whole paragraph from the left margin, in characters.
    pub left_indent_chars: Option<f32>,
    /// Indent from the left margin in points.
    pub left_indent_pt: Option<f32>,
    /// Indent from the right margin in characters.
    pub right_indent_chars: Option<f32>,
    /// Indent from the right margin in points.
    pub right_indent_pt: Option<f32>,
    /// Line spacing as a multiple of single, e.g. 1.5.
    ///
    /// Not together with line_spacing_pt.
    pub line_spacing: Option<f32>,
    /// Line spacing in points (固定值 28 磅 = 28); see line_rule.
    pub line_spacing_pt: Option<f32>,
    /// How line_spacing_pt applies: exact (default) or at_least.
    pub line_rule: Option<LineRule>,
    /// Space before the paragraph in points.
    pub space_before_pt: Option<f32>,
    /// Space before the paragraph in lines (段前 0.5 行 = 0.5).
    pub space_before_lines: Option<f32>,
    /// Space after the paragraph in points.
    pub space_after_pt: Option<f32>,
    /// Space after the paragraph in lines.
    pub space_after_lines: Option<f32>,
    /// Keep on the same page as the next paragraph (headings).
    pub keep_with_next: Option<bool>,
    /// Keep all lines of the paragraph on one page.
    pub keep_together: Option<bool>,
    /// Start the paragraph on a new page.
    pub page_break_before: Option<bool>,
    /// Avoid a single first or last line of the paragraph alone on a page.
    pub widow_control: Option<bool>,
    /// Outline level 1-9 (shown in the table of contents), 10 = body text.
    ///
    /// Word. A paragraph or style with level 1-9 is listed in a table of contents like a heading
    /// of that level without being one; 10 takes it out again.
    #[schemars(range(min = 1, max = 10))]
    pub outline_level: Option<u8>,
}

impl ParagraphFormat {
    /// The JSON names of the fields this format sets, in declaration order.
    pub fn given(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        let mut add = |set: bool, name: &'static str| {
            if set {
                out.push(name);
            }
        };
        add(self.alignment.is_some(), "alignment");
        add(self.first_line_indent_chars.is_some(), "first_line_indent_chars");
        add(self.first_line_indent_pt.is_some(), "first_line_indent_pt");
        add(self.hanging_indent_chars.is_some(), "hanging_indent_chars");
        add(self.hanging_indent_pt.is_some(), "hanging_indent_pt");
        add(self.left_indent_chars.is_some(), "left_indent_chars");
        add(self.left_indent_pt.is_some(), "left_indent_pt");
        add(self.right_indent_chars.is_some(), "right_indent_chars");
        add(self.right_indent_pt.is_some(), "right_indent_pt");
        add(self.line_spacing.is_some(), "line_spacing");
        add(self.line_spacing_pt.is_some(), "line_spacing_pt");
        add(self.line_rule.is_some(), "line_rule");
        add(self.space_before_pt.is_some(), "space_before_pt");
        add(self.space_before_lines.is_some(), "space_before_lines");
        add(self.space_after_pt.is_some(), "space_after_pt");
        add(self.space_after_lines.is_some(), "space_after_lines");
        add(self.keep_with_next.is_some(), "keep_with_next");
        add(self.keep_together.is_some(), "keep_together");
        add(self.page_break_before.is_some(), "page_break_before");
        add(self.widow_control.is_some(), "widow_control");
        add(self.outline_level.is_some(), "outline_level");
        out
    }

    /// Check the format on its own: one unit per measure, no negative spacing, a rule only with
    /// a point spacing.
    pub fn validate(&self) -> Result<(), String> {
        let groups: [&[(bool, &str)]; 6] = [
            &[
                (self.first_line_indent_chars.is_some(), "first_line_indent_chars"),
                (self.first_line_indent_pt.is_some(), "first_line_indent_pt"),
                (self.hanging_indent_chars.is_some(), "hanging_indent_chars"),
                (self.hanging_indent_pt.is_some(), "hanging_indent_pt"),
            ],
            &[
                (self.left_indent_chars.is_some(), "left_indent_chars"),
                (self.left_indent_pt.is_some(), "left_indent_pt"),
            ],
            &[
                (self.right_indent_chars.is_some(), "right_indent_chars"),
                (self.right_indent_pt.is_some(), "right_indent_pt"),
            ],
            &[
                (self.line_spacing.is_some(), "line_spacing"),
                (self.line_spacing_pt.is_some(), "line_spacing_pt"),
            ],
            &[
                (self.space_before_pt.is_some(), "space_before_pt"),
                (self.space_before_lines.is_some(), "space_before_lines"),
            ],
            &[
                (self.space_after_pt.is_some(), "space_after_pt"),
                (self.space_after_lines.is_some(), "space_after_lines"),
            ],
        ];
        for group in groups {
            let set: Vec<&str> = group.iter().filter(|(s, _)| *s).map(|(_, n)| *n).collect();
            if set.len() > 1 {
                return Err(format!(
                    "{} set the same thing; give only one of them",
                    set.join(" and ")
                ));
            }
        }
        if self.line_rule.is_some() && self.line_spacing_pt.is_none() {
            return Err("line_rule only applies to line_spacing_pt; give line_spacing_pt too".into());
        }
        // A negative first-line indent is Word's own way of writing a hanging indent
        // (`ParagraphFormat.FirstLineIndent`), and models have always sent it: it stays valid.
        for (name, value) in [
            ("first_line_indent_chars", self.first_line_indent_chars),
            ("first_line_indent_pt", self.first_line_indent_pt),
        ] {
            if value.is_some_and(|v| !v.is_finite()) {
                return Err(format!(
                    "{name} must be a number (negative = the first line hangs out to the left)"
                ));
            }
        }
        for (name, value) in [
            ("hanging_indent_chars", self.hanging_indent_chars),
            ("hanging_indent_pt", self.hanging_indent_pt),
        ] {
            if let Some(v) = value
                && (!v.is_finite() || v < 0.0)
            {
                return Err(format!(
                    "{name} {v}: must be 0 or more (an indented first line is first_line_indent_*)"
                ));
            }
        }
        for (name, value) in [
            ("space_before_pt", self.space_before_pt),
            ("space_before_lines", self.space_before_lines),
            ("space_after_pt", self.space_after_pt),
            ("space_after_lines", self.space_after_lines),
        ] {
            if let Some(v) = value
                && (!v.is_finite() || v < 0.0)
            {
                return Err(format!("{name} {v}: must be 0 or more"));
            }
        }
        for (name, value) in [
            ("line_spacing", self.line_spacing),
            ("line_spacing_pt", self.line_spacing_pt),
        ] {
            if let Some(v) = value
                && (!v.is_finite() || v <= 0.0)
            {
                return Err(format!("{name} {v}: must be more than 0"));
            }
        }
        for (name, value) in [
            ("left_indent_chars", self.left_indent_chars),
            ("left_indent_pt", self.left_indent_pt),
            ("right_indent_chars", self.right_indent_chars),
            ("right_indent_pt", self.right_indent_pt),
        ] {
            if value.is_some_and(|v| !v.is_finite()) {
                return Err(format!("{name} must be a number"));
            }
        }
        if let Some(level) = self.outline_level
            && !(1..=10).contains(&level)
        {
            return Err(format!(
                "outline_level {level} is out of range: 1-9 (a heading level) or 10 (body text)"
            ));
        }
        Ok(())
    }
}

/// Excel cell formatting; only the fields given change.
///
/// Every change is undoable (fonts, fills, borders, alignment, merging, sizes are kept in the
/// step's snapshot for ranges up to the snapshot limit).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CellFormat {
    /// Excel number format code, e.g. "0.00", "#,##0", "0%", "yyyy-mm-dd", "@" (text).
    ///
    /// More: "0.0%", "#,##0.00", "[$¥-804]#,##0.00" (yuan), "yyyy\"年\"m\"月\"d\"日\"", "0.00E+00".
    pub number_format: Option<String>,
    /// Font of the cells' text (size_steps works per cell).
    ///
    /// Excel sets font, size (or size_name, size_steps, size_delta), bold, italic, underline
    /// (single, double), strike, superscript, subscript and color. For part of a cell's text use
    /// format_text with a text target.
    pub text: Option<TextFormat>,
    /// Background fill of the cells.
    pub fill: Option<Color>,
    /// Two-colour gradient fill [from, to], left to right.
    pub gradient: Option<[Color; 2]>,
    /// Border on every edge of every cell (none removes them).
    pub border: Option<BorderWeight>,
    /// Colour of `border`.
    pub border_color: Option<Color>,
    /// Borders edge by edge, each with its own style, weight and colour.
    ///
    /// E.g. [{"edge":"outline","weight":"thick"},{"edge":"inside_horizontal","style":"dot"}].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub borders: Vec<EdgeBorder>,
    /// Horizontal alignment.
    pub h_align: Option<Alignment>,
    /// Vertical alignment.
    pub v_align: Option<VerticalAlign>,
    /// Indent level of the text, 0-15.
    #[schemars(range(min = 0, max = 15))]
    pub indent: Option<u8>,
    /// Wrap long text inside the cells.
    pub wrap: Option<bool>,
    /// Shrink the text to fit the cell.
    pub shrink_to_fit: Option<bool>,
    /// Text angle in degrees, -90 to 90.
    #[schemars(range(min = -90, max = 90))]
    pub orientation_deg: Option<i32>,
    /// true merges the range into one cell (only the top-left value stays), false unmerges.
    pub merge: Option<bool>,
    /// Row height in points, 0-409.
    #[schemars(range(min = 0, max = 409))]
    pub row_height_pt: Option<f32>,
    /// Column width in characters of the standard font, 0-255.
    #[schemars(range(min = 0, max = 255))]
    pub column_width_chars: Option<f32>,
    /// Column width in characters (older name of column_width_chars).
    #[schemars(range(min = 0, max = 255))]
    pub column_width: Option<f32>,
    /// Fit the columns to their contents (applied after the width).
    pub autofit: Option<bool>,
    /// Fit the rows' heights to their contents.
    pub autofit_rows: Option<bool>,
}

impl CellFormat {
    /// Check the format on its own (ranges, one width field, a text format that is valid).
    pub fn validate(&self) -> Result<(), String> {
        if let Some(text) = &self.text {
            text.validate()?;
        }
        if self.column_width.is_some() && self.column_width_chars.is_some() {
            return Err("give column_width_chars or column_width, not both".into());
        }
        if let Some(w) = self.column_width_chars.or(self.column_width)
            && (!w.is_finite() || !(0.0..=255.0).contains(&w))
        {
            return Err(format!(
                "format_cells column_width {w} is out of range: 0-255 characters"
            ));
        }
        if let Some(h) = self.row_height_pt
            && (!h.is_finite() || !(0.0..=409.0).contains(&h))
        {
            return Err(format!("row_height_pt {h} is out of range: 0-409 pt"));
        }
        if let Some(i) = self.indent
            && i > 15
        {
            return Err(format!("indent {i} is out of range: 0-15"));
        }
        if let Some(d) = self.orientation_deg
            && !(-90..=90).contains(&d)
        {
            return Err(format!("orientation_deg {d} is out of range: -90 to 90"));
        }
        if self.fill.is_some() && self.gradient.is_some() {
            return Err("give fill or gradient, not both".into());
        }
        if self.border.is_some() && !self.borders.is_empty() {
            return Err("give border (every edge) or borders (edge by edge), not both".into());
        }
        if self.border_color.is_some() && self.border.is_none() {
            return Err(
                "border_color colours `border`; give border too (borders carry their own color)".into(),
            );
        }
        for b in &self.borders {
            if b.style.is_none() && b.weight.is_none() && b.color.is_none() {
                return Err(format!(
                    "borders: the {} edge has no style, weight or color",
                    b.edge
                ));
            }
        }
        Ok(())
    }
}

/// A border on some edges of a range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EdgeBorder {
    /// Which edges of the range.
    pub edge: BorderEdge,
    /// Line style (default continuous; none removes the border).
    pub style: Option<BorderLine>,
    /// Line weight (default thin).
    pub weight: Option<BorderWeight>,
    /// Line colour.
    pub color: Option<Color>,
}

/// One series of a chart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeriesSpec {
    /// Legend name: text, or a cell starting with "=", e.g. "=数据!$C$1".
    pub name: Option<String>,
    /// Values, e.g. "C2:C13" (the chart's sheet) or "数据!C2:C13".
    pub values: String,
    /// Category labels (x values of a scatter), e.g. "A2:A13".
    pub x_values: Option<String>,
    /// This series' own chart type (combo charts, e.g. line on columns).
    pub chart_type: Option<ChartType>,
    /// primary (default) or secondary value axis.
    pub axis: Option<AxisGroup>,
}

/// Data labels of a chart or a series; only the fields given change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LabelSpec {
    /// Show the value.
    pub value: Option<bool>,
    /// Show the percentage (pie and doughnut charts).
    pub percent: Option<bool>,
    /// Show the category name.
    pub category: Option<bool>,
    /// Show the series name.
    pub series_name: Option<bool>,
    /// Number format of the labels, e.g. "0.0%", "#,##0".
    pub number_format: Option<String>,
    /// Where the labels sit.
    pub position: Option<LabelPosition>,
}

impl LabelSpec {
    /// Whether no field is given.
    pub fn is_empty(&self) -> bool {
        self == &LabelSpec::default()
    }
}

/// A trendline of a series.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrendlineSpec {
    /// linear, exponential, logarithmic, polynomial, power or moving_average.
    pub kind: TrendlineKind,
    /// Polynomial order, 2-6.
    #[schemars(range(min = 2, max = 6))]
    pub order: Option<u8>,
    /// Moving-average period, at least 2 points.
    #[schemars(range(min = 2))]
    pub period: Option<u32>,
    /// Extend forward by this many periods.
    pub forward: Option<f64>,
    /// Extend backward by this many periods.
    pub backward: Option<f64>,
    /// Show the equation on the chart. Default false.
    #[serde(default)]
    pub show_equation: bool,
    /// Show R² on the chart. Default false.
    #[serde(default)]
    pub show_r2: bool,
}

/// One sort key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SortKey {
    /// Column inside the range, 1 = its first column.
    #[schemars(range(min = 1))]
    pub column: u32,
    /// Largest first. Default false.
    #[serde(default)]
    pub descending: bool,
}

/// A pivot value field: a header name (summarised by `aggregate`) or a full spec.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum PivotValue {
    /// Header name.
    Field(String),
    /// A field with its own summary.
    Spec(PivotValueSpec),
}

impl PivotValue {
    /// The header name of the field.
    pub fn field(&self) -> &str {
        match self {
            PivotValue::Field(f) => f,
            PivotValue::Spec(s) => &s.field,
        }
    }
}

/// A value field with its own aggregate, caption, number format and "show as".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PivotValueSpec {
    /// Header name.
    pub field: String,
    /// How it is summarised (default: the op's aggregate).
    pub aggregate: Option<Aggregate>,
    /// Column caption, e.g. "销售额合计".
    pub caption: Option<String>,
    /// Number format, e.g. "#,##0" or "0.0%".
    pub number_format: Option<String>,
    /// Show it as a share, running total or rank instead of the plain value.
    pub show_as: Option<ShowAs>,
}

/// Grouping of a pivot row or column field: by date parts or in numeric steps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PivotGroup {
    /// Header name of a row or column field.
    pub field: String,
    /// Date parts: days, months, quarters, years (a date field).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by: Vec<GroupBy>,
    /// Numeric step, e.g. 10 for 0-9, 10-19 … (a number field).
    pub step: Option<f64>,
}

/// A calculated pivot field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CalculatedField {
    /// Name of the new field.
    pub name: String,
    /// Formula over field names, e.g. "=利润/销售额".
    pub formula: String,
}

/// An A1 reference a chart or a validation can name: `B2:B9`, `$B$2`, `数据!B2:B9`, `'My data'!B2`.
pub(crate) fn check_series_address(what: &str, address: &str) -> Result<(), String> {
    let a = address.trim();
    if a.is_empty() {
        return Err(format!("{what} is empty; give an address such as B2:B13"));
    }
    if a.starts_with('=') {
        return Err(format!(
            "{what} “{a}”: give the address without “=”, e.g. 数据!B2:B13"
        ));
    }
    Ok(())
}

/// One edit primitive.
///
/// Programs: Word, Excel, PowerPoint as noted; an operation a program does not have is refused
/// before anything changes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditOp {
    // ---- text (Word / PowerPoint shape / Excel cell text) ----
    /// Write text; "\n" starts a paragraph; Word reads Markdown (# headings, - lists, > quotes, | tables).
    ///
    /// Honours the request's WriteMode (typed/instant). Word, no `style` given: lines starting
    /// with "# " … "###### " become Heading 1-6 (markers removed); "- " or "* " lines become a
    /// bulleted list and "1. " lines a numbered list (two spaces of indent per extra level); "> "
    /// lines become quotes; consecutive "| a | b |" lines whose second line is "|---|---|" become
    /// a real table (first row as header); **bold** becomes bold; the rest is body text — a
    /// whole structured document can be written in one call. With `style`, every written
    /// paragraph gets that style and only **bold** is read. at end on a paragraphs target appends
    /// to the end of its last paragraph. Excel: writes into the target cell(s); PowerPoint: into
    /// the target shape.
    WriteText {
        /// Where to write.
        ///
        /// document, paragraphs, find, selection (Word); range (Excel); shape, slide (PowerPoint).
        target: Target,
        /// Placement relative to the target.
        at: InsertAt,
        /// The text; "\n" starts a new paragraph.
        text: String,
        /// Paragraph style for all written paragraphs, e.g. "Heading 1".
        ///
        /// A style name of the document ("Heading 1", "标题 1", "Title", "Normal"; English
        /// built-in names work in any language). Excel: a cell style; PowerPoint: title, body or
        /// default.
        style: Option<String>,
        /// Character formatting of what was written.
        format: Option<TextFormat>,
    },
    /// Delete the target (Excel: clears the cells).
    ///
    /// Word text (a table of contents inside it goes with it), Excel cell contents (cleared,
    /// cells do not shift), a PowerPoint shape or slide.
    Delete {
        /// What to delete.
        target: Target,
    },
    /// Character formatting of the target's text (font, size, colour …).
    ///
    /// Word, Excel, PowerPoint. Example: {"op":"format_text","target":{"target":"paragraphs","from":2,"to":2},"format":{"bold":true,"color":"#C00000"}}
    FormatText {
        /// The text to format.
        target: Target,
        /// What to change.
        format: TextFormat,
    },
    /// Paragraph formatting (alignment, indents, spacing).
    ///
    /// Word; PowerPoint (alignment, spacing).
    FormatParagraph {
        /// The paragraphs to format.
        target: Target,
        /// What to change.
        format: ParagraphFormat,
    },
    /// Apply a paragraph style by name.
    ///
    /// Word: any style of the document (English built-in names such as "Heading 1", "Title",
    /// "Quote" work in every language); PowerPoint: title, body or default (the slide master's
    /// text styles).
    ApplyStyle {
        /// The paragraphs.
        target: Target,
        /// Style name.
        style: String,
    },
    /// Bulleted or numbered list (or none).
    ///
    /// Word, PowerPoint.
    ListFormat {
        /// The paragraphs.
        target: Target,
        /// true = numbered, false = bulleted; left out = remove the list formatting.
        numbered: Option<bool>,
    },
    /// Find and replace text everywhere (Excel: the active sheet); at most 500 replacements.
    ///
    /// The whole document (Word), the active sheet (Excel) or every slide (PowerPoint). At most
    /// 500 replacements (50 for paragraph marks and breaks).
    FindReplace {
        /// Text to find (not empty), matched literally.
        ///
        /// Word special codes: ^p paragraph mark, ^t tab.
        find: String,
        /// Replacement text.
        replace: String,
        /// Upper and lower case must match. Default false.
        #[serde(default)]
        match_case: bool,
        /// Whole words only (Excel: the whole cell). Default false.
        #[serde(default)]
        whole_word: bool,
        /// Every match (default true); false replaces the first only.
        #[serde(default = "yes")]
        all: bool,
    },
    /// Insert a table filled with `rows`.
    ///
    /// Word: at the target; PowerPoint: on the target's slide.
    InsertTable {
        /// Where.
        target: Target,
        /// Placement relative to the target (Word).
        at: InsertAt,
        /// Cell texts, row by row; the widest row sets the column count.
        rows: Vec<Vec<String>>,
        /// The first row is a header (repeated on every page in Word). Default true.
        #[serde(default = "yes")]
        header: bool,
        /// Table style name.
        ///
        /// Word: e.g. "Table Grid", the default; PowerPoint: a style GUID.
        style: Option<String>,
        /// PowerPoint: distance from the slide's left edge, pt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left_pt: Option<f32>,
        /// PowerPoint: distance from the slide's top edge, pt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        top_pt: Option<f32>,
        /// PowerPoint: width of the table, pt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width_pt: Option<f32>,
        /// PowerPoint: height of the table, pt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height_pt: Option<f32>,
        /// PowerPoint: width of each column, pt (one per column).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        col_widths_pt: Vec<f32>,
        /// PowerPoint: merged cells, each [first row, first column, last row, last column].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        merges: Vec<[u32; 4]>,
        /// PowerPoint: cell fills, each {row, col, color}.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cell_fills: Vec<crate::pptkit::CellFill>,
        /// PowerPoint: a name for the new table shape.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Insert a picture file (png, jpg, gif, bmp, tif, emf, wmf, svg).
    ///
    /// Word: inline at the target; PowerPoint: on the target's slide.
    InsertImage {
        /// Where.
        target: Target,
        /// Placement relative to the target (Word).
        at: InsertAt,
        /// Absolute path of the picture.
        path: String,
        /// Width in points (height keeps the picture's proportions).
        width_pt: Option<f32>,
        /// PowerPoint: height in points (with width_pt: both, the picture is stretched).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height_pt: Option<f32>,
        /// PowerPoint: distance from the slide's left edge, pt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left_pt: Option<f32>,
        /// PowerPoint: distance from the slide's top edge, pt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        top_pt: Option<f32>,
        /// PowerPoint: crop [left, top, right, bottom] in points of the picture.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        crop_pt: Option<[f32; 4]>,
        /// PowerPoint: a name for the new picture shape.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// A page, column or section break after the target (at before: before it).
    ///
    /// Word. kind: page, column, or a section break that starts the new section on a new page
    /// (section, also called next_page), on the same page (continuous), or on the next odd or even
    /// page (odd_page, even_page: book chapters start on odd pages). The break goes after the
    /// target — on a paragraphs target, between its last paragraph and the next one; at before
    /// puts it in front of the target.
    InsertBreak {
        /// Where.
        target: Target,
        /// page, column, section (new page), continuous, odd_page or even_page.
        kind: BreakKind,
        /// after (default) or before the target.
        at: Option<InsertAt>,
    },
    /// Header and footer text ({page}, {pages} … become fields), optionally page (slide) numbers.
    ///
    /// Word: tokens in the text become fields: {page} the page number, {pages} the pages of the
    /// document, {section} the section number, {section_pages} the pages of the section,
    /// {chapter} the current Heading 1 (running heads), e.g. "第 {page} 页 共 {pages} 页"; a
    /// footer showing the page number is centred. Every section, or only `section`; `which` picks
    /// the primary, first-page or even-page header/footer (those need different_first_page or
    /// odd_even_pages of section_setup); link_to_previous false (the default with `section`) gives the
    /// section its own header/footer instead of continuing the previous section's. Page-number style and restart:
    /// section_setup. PowerPoint: the footer and slide numbers; a header goes on the notes pages.
    HeaderFooter {
        /// Header text.
        header: Option<String>,
        /// Footer text.
        footer: Option<String>,
        /// Add page (slide) numbers: centred in the Word footer. Default false.
        #[serde(default)]
        page_numbers: bool,
        /// Word: only this section (1-based); left out: every section.
        #[schemars(range(min = 1))]
        section: Option<u32>,
        /// Word: primary (default), first_page or even_pages.
        which: Option<HeaderFooterKind>,
        /// Word: false = the section's own text (default with section); true = continue the previous one's.
        link_to_previous: Option<bool>,
    },
    /// Page setup (Word) or slide size (PowerPoint).
    PageSetup {
        /// portrait or landscape.
        orientation: Option<Orientation>,
        /// Word: a3, a4, a5, b5, letter, legal; PowerPoint: 16:9, 16:10, 4:3, a4 …
        ///
        /// PowerPoint slide sizes: 16:9, 16:10, 4:3, a3, a4, b4, b5, letter, ledger, banner,
        /// overhead.
        paper: Option<String>,
        /// Word margins in centimetres, in the order [top, right, bottom, left].
        margins_cm: Option<[f32; 4]>,
        /// PowerPoint: slide width in points (with height_pt; 72-4032), e.g. a poster.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width_pt: Option<f32>,
        /// PowerPoint: slide height in points (with width_pt).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height_pt: Option<f32>,
    },
    /// Table of contents (or of figures) before `target`; an existing one is updated.
    ///
    /// Word. In its own paragraph *before* `target` — normally the first paragraph after the
    /// title page. If the document already has one (of the same kind) it is updated instead, so
    /// asking twice never produces two. title adds a centred title line ("目录") above it that
    /// is not listed itself; leader: dots (default), dashes, line or none; the entries are links.
    /// figures: a caption label (图, 表) makes a table of figures of those captions instead.
    InsertToc {
        /// The paragraph the table of contents goes before.
        target: Target,
        /// Heading levels listed, 1-9 (default 3).
        #[serde(default = "three")]
        #[schemars(range(min = 1, max = 9))]
        levels: u8,
        /// Title line above it, e.g. "目录".
        title: Option<String>,
        /// dots (default), dashes, line or none.
        leader: Option<TabLeader>,
        /// A caption label (图, 表): a table of figures instead.
        figures: Option<String>,
    },
    /// A review comment on the target.
    ///
    /// Word; PowerPoint (on the target's slide).
    Comment {
        /// What the comment is about.
        target: Target,
        /// Comment text.
        text: String,
    },
    /// Switch tracked changes on or off.
    ///
    /// Word.
    TrackChanges {
        /// true = record changes as revisions.
        on: bool,
    },
    // ---- Word long documents ----
    /// Create or change a style; every paragraph using it follows.
    ///
    /// Word. The way to typeset a whole document at once, e.g. body text 宋体 小四, 1.5 lines,
    /// first line indented 2 characters:
    /// {"op":"define_style","name":"Normal","font":{"font":"宋体","size_name":"小四"},"paragraph":{"line_spacing":1.5,"first_line_indent_chars":2}}.
    /// name: a built-in style by its English name (Normal, Heading 1-9, Title, Subtitle, Caption,
    /// TOC 1-9, Header, Footer, Quote, List Paragraph; these work in Word of any language) or by
    /// its own name, or a new name (a new style, based on Normal unless based_on says otherwise).
    /// A style has no highlight.
    DefineStyle {
        /// Style name, e.g. "Heading 1", "Normal" or a new one such as "摘要正文".
        name: String,
        /// paragraph (default) or character; only for a new style.
        kind: Option<StyleKind>,
        /// The style it builds on (a new style: Normal).
        based_on: Option<String>,
        /// The style of the paragraph that follows it.
        next: Option<String>,
        /// Character formatting.
        font: Option<TextFormat>,
        /// Paragraph formatting.
        paragraph: Option<ParagraphFormat>,
    },
    /// Number Heading 1-9 automatically (第1章 / 1.1 / 1.1.1 …).
    ///
    /// Word. A preset — chapter (第1章, 1.1, 1.1.1), chapter_cn (第一章, 1.1, 1.1.1), decimal (1,
    /// 1.1, 1.1.1), report_cn (一、, （一）, 1., （1）), none (remove the numbering) — or levels of
    /// your own from Heading 1 down, e.g. [{"format":"第%1章","numerals":"chinese"},{"format":"%1.%2","numerals":"legal"}]
    /// (%1 is the Heading 1 number, %2 the Heading 2 number …). Write heading text without
    /// numbers: the numbers are generated and appear in the table of contents and in
    /// cross-references. A heading that stays unnumbered (摘要, 参考文献): list_format without
    /// `numbered` on it afterwards.
    HeadingNumbering {
        /// chapter, chapter_cn, decimal, report_cn or none.
        preset: Option<NumberingPreset>,
        /// Levels from Heading 1 down, instead of a preset.
        #[serde(default)]
        levels: Vec<NumberLevel>,
    },
    /// Page setup, start, columns and page numbers of one section (or of all).
    ///
    /// Word. section: 1-based as the layout read lists them; left out: every section. start:
    /// new_page, continuous, odd_page or even_page. paper: a3, a4, a5, b5, 16k, 32k, letter or
    /// legal, or size_cm [width, height] for any trim size (a 16 开 book: [18.5, 26]). margins_cm
    /// [top, right, bottom, left]; gutter_cm: the binding margin; mirror_margins: inside/outside
    /// margins for double-sided printing. columns 1-12. vertical_align center for a cover page.
    /// different_first_page: own header/footer on the section's first page; odd_even_pages (whole
    /// document): own headers/footers on even pages. page_number_style roman for front matter,
    /// page_number_start 1 to restart the numbering in this section.
    SectionSetup {
        /// Section, 1-based; left out: every section.
        #[schemars(range(min = 1))]
        section: Option<u32>,
        /// new_page, continuous, odd_page or even_page.
        start: Option<SectionStart>,
        /// portrait or landscape.
        orientation: Option<Orientation>,
        /// a3, a4, a5, b5, 16k, 32k, letter or legal.
        paper: Option<String>,
        /// Page size [width, height] in cm.
        size_cm: Option<[f32; 2]>,
        /// Margins in cm: [top, right, bottom, left].
        margins_cm: Option<[f32; 4]>,
        /// Binding margin in cm.
        gutter_cm: Option<f32>,
        /// Mirror the margins (double-sided).
        mirror_margins: Option<bool>,
        /// Text columns, 1-12.
        #[schemars(range(min = 1, max = 12))]
        columns: Option<u8>,
        /// top, center, justify or bottom.
        vertical_align: Option<VerticalAlign>,
        /// Own header/footer on the section's first page.
        different_first_page: Option<bool>,
        /// Own headers/footers on even pages (whole document).
        odd_even_pages: Option<bool>,
        /// arabic, roman, upper_roman, letter, upper_letter, chinese or dash.
        page_number_style: Option<PageNumberStyle>,
        /// Restart the page numbers at this number.
        page_number_start: Option<u32>,
    },
    /// A numbered caption ("图 1 系统结构") above or below a picture or table.
    ///
    /// Word. target: the picture's paragraph or any paragraph of the table. The number is a SEQ
    /// field that renumbers itself; chapter true numbers by chapter ("图 2-1", needs
    /// heading_numbering). The label and number get a bookmark (`bookmark`, or fig_1, tab_1 …)
    /// for insert_cross_reference; the result names it. Default position: above a table, below
    /// anything else.
    InsertCaption {
        /// The picture's paragraph or a paragraph of the table.
        target: Target,
        /// Label: 图, 表, 公式, Figure, Table …
        label: String,
        /// Text after the number.
        text: Option<String>,
        /// above or below.
        position: Option<CaptionPosition>,
        /// Number by chapter (图 2-1). Default false.
        #[serde(default)]
        chapter: bool,
        /// Bookmark name for cross-references.
        bookmark: Option<String>,
    },
    /// A cross-reference to a bookmark ("如图 1 所示", "见第 5 页").
    ///
    /// Word. A field at the end of the target (at: start or replace also work). show: text (the
    /// bookmarked text — "图 1" for a caption, the heading for a heading), number (the heading's
    /// number), page, above_below. Captions get their bookmark from insert_caption, any place one
    /// from bookmark. It updates with update_fields and before saving.
    InsertCrossReference {
        /// Where the reference goes.
        target: Target,
        /// end (default), start or replace.
        at: Option<InsertAt>,
        /// The bookmark referred to.
        bookmark: String,
        /// text (default), number, page or above_below.
        show: Option<RefShow>,
    },
    /// Name a place (a bookmark) for cross-references and links.
    ///
    /// Word. Letters, digits and underscores, starting with a letter; a bookmark of that name
    /// that already exists moves here.
    Bookmark {
        /// The text or place.
        target: Target,
        /// Name, e.g. "结论".
        name: String,
    },
    /// Make the target text a link to a web address or a bookmark.
    ///
    /// Word. url: http, https or mailto; bookmark: a place in this document. Give one of them.
    Hyperlink {
        /// The text that becomes the link.
        target: Target,
        /// Web or mail address.
        url: Option<String>,
        /// Bookmark in this document.
        bookmark: Option<String>,
    },
    /// A footnote (or endnote) whose mark follows the target.
    ///
    /// Word. Numbered automatically, e.g. after {"target":"find","text":"龙山文化"}.
    InsertNote {
        /// The text the note is about; the mark follows it.
        target: Target,
        /// The note's text.
        text: String,
        /// An endnote instead. Default false.
        #[serde(default)]
        endnote: bool,
    },
    /// Update the fields: tables of contents, caption numbers, cross-references, page numbers.
    ///
    /// Word. Done before every save and PDF export too (unless tracked changes are on or the
    /// document is very long); call it after large changes to read the new numbers.
    UpdateFields {},
    // ---- Excel ----
    /// Write a block of values from `top_left`; "=…" strings are formulas, null clears.
    ///
    /// Excel. Example: {"op":"write_range","top_left":"A1","values":[["月份","销售额"],["7月",120]]}
    WriteRange {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// Top-left cell, e.g. "A1".
        top_left: String,
        /// Rows of cell values (text, numbers, booleans, null).
        values: Vec<Vec<serde_json::Value>>,
    },
    /// Set a formula in `address`, optionally filled to `fill_to`; dynamic arrays spill.
    ///
    /// Excel. English function names and commas ("=SUMIFS(C:C,A:A,\"华东\")"); written as Excel
    /// 365/2021 does (Range.Formula2): =UNIQUE(A2:A50), =FILTER(…), =SORT(…), =SEQUENCE(10) spill
    /// into the cells below without "@". array true writes a legacy array formula (Ctrl+Shift+Enter)
    /// over fill_to (or address), e.g. =FREQUENCY(B2:B101,E2:E6) over F2:F7 or =LINEST(…). r1c1:
    /// the formula is in R1C1 notation (=RC[-2]*RC[-1]). Use $ for references that must not move
    /// while filling. In a table, structured references work (=[@销售额]-[@成本]).
    SetFormula {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// Cell (or block) receiving the formula, e.g. "D2".
        address: String,
        /// Formula in English function names with a leading "=", e.g. "=SUM(B2:C2)".
        formula: String,
        /// Fill the formula over this block, references adjusting, e.g. "D2:D20".
        fill_to: Option<String>,
        /// A legacy array formula over fill_to or address. Default false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        array: bool,
        /// The formula uses R1C1 references. Default false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        r1c1: bool,
    },
    /// Format cells (number format, font, fill, border, alignment, wrap, width).
    ///
    /// Excel.
    FormatCells {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// Cells, e.g. "A1:D1".
        address: String,
        /// What to change.
        format: CellFormat,
    },
    /// Sort the rows of a range by one column (key_column) or several (keys).
    ///
    /// Excel. keys: e.g. [{"column":1},{"column":3,"descending":true}] — by the first column,
    /// then by the third, largest first.
    Sort {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// The whole block to sort, header included, e.g. "A1:D20".
        address: String,
        /// Sort key: column number inside the range, 1 = its first column.
        #[schemars(range(min = 1))]
        key_column: Option<u32>,
        /// Largest first. Default false (ascending).
        #[serde(default)]
        descending: bool,
        /// Several keys in order, instead of key_column.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        keys: Vec<SortKey>,
        /// The first row is a header and stays on top. Default true.
        #[serde(default = "yes")]
        has_header: bool,
    },
    /// Filter arrows on or off; with field and filter, filter that column.
    ///
    /// Excel. field: column inside the range (1 = first). filter values keeps rows whose cell is
    /// one of `values`; top / bottom the `count` largest / smallest (top_percent, bottom_percent:
    /// percent); above_average, below_average; between `min`..`max`; greater (> min); less (< max);
    /// contains / equals `text`. Filters on other columns of the range stay and combine (on false
    /// takes them all off); another range's filter on the sheet is replaced. Example:
    /// {"op":"auto_filter","address":"A1:D200","field":2,"filter":"values","values":["华东","华南"]}
    AutoFilter {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// The table range, header row first.
        address: String,
        /// true = show the filter arrows (default), false = remove them.
        #[serde(default = "yes")]
        on: bool,
        /// Column to filter, 1-based inside the range.
        #[schemars(range(min = 1))]
        field: Option<u32>,
        /// How the column is filtered.
        filter: Option<FilterKind>,
        /// The values kept (filter values).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        values: Vec<String>,
        /// How many items (or percent) for top / bottom.
        #[schemars(range(min = 1))]
        count: Option<u32>,
        /// Lower bound (between, greater).
        min: Option<f64>,
        /// Upper bound (between, less).
        max: Option<f64>,
        /// Text (contains, equals).
        text: Option<String>,
    },
    /// Highlight cells by a rule, or colour scale, data bars, icons, top-N …
    ///
    /// Excel. rule: a comparison (">100", "<=0", "=失败") or a formula ("=AND($B2>0,$C2<1)")
    /// written for the top-left cell of `address`; default look light red fill, dark red text, or
    /// fill / font_color / bold. kind instead of rule: color_scale (colors [low, high] or [low,
    /// mid, high]), data_bar (colors [bar]), icon_set (icons), duplicates, unique, top / bottom
    /// (count, percent), above_average, below_average, text_contains (text), between (min, max),
    /// blanks. Example: {"op":"conditional_format","address":"C2:C20","kind":"data_bar","colors":["#5B9BD5"]}
    ConditionalFormat {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// Cells the rule applies to.
        address: String,
        /// A comparison (">100", "<=0", "=失败") or a formula ("=AND($B2>0,$C2<1)").
        ///
        /// A formula starts with "=" and refers to the top-left cell of `address`.
        rule: Option<String>,
        /// A kind of rule other than a comparison or formula.
        kind: Option<ConditionKind>,
        /// Fill of the matching cells.
        fill: Option<Color>,
        /// Text colour of the matching cells.
        font_color: Option<Color>,
        /// Bold text in the matching cells.
        bold: Option<bool>,
        /// Colours of a color_scale (2-3) or data_bar (1).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        colors: Vec<Color>,
        /// Icon set of icon_set.
        icons: Option<IconSet>,
        /// N of top / bottom (default 10).
        #[schemars(range(min = 1))]
        count: Option<u32>,
        /// top / bottom count is a percentage. Default false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        percent: bool,
        /// Text of text_contains.
        text: Option<String>,
        /// Lower bound of between.
        min: Option<f64>,
        /// Upper bound of between.
        max: Option<f64>,
    },
    /// Turn a range into a real table (filters, banded rows).
    ///
    /// Excel.
    CreateTable {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// The block, header row first.
        address: String,
        /// Table name (no spaces).
        name: Option<String>,
        /// Table style, e.g. "TableStyleMedium2".
        style: Option<String>,
    },
    /// Chart from `source` (header row, first column as labels) or from `series`.
    ///
    /// Excel. The result's changes name the chart ({"sheet","chart"}) for format_chart and
    /// format_series. series: each {name, values, x_values, chart_type, axis}, e.g. a combo of
    /// amounts as columns and a rate as a line on the secondary axis (chart_type combo). plot_by
    /// rows when each row is a series. Size and place in pt (left_pt/top_pt or anchor);
    /// new_sheet puts the chart on a chart sheet of that name. Chart types: column,
    /// stacked_column, stacked_column_100, column_3d, bar, stacked_bar, stacked_bar_100, line,
    /// line_markers, stacked_line, stacked_line_100, pie, pie_exploded, pie_of_pie, bar_of_pie,
    /// pie_3d, doughnut, doughnut_exploded, scatter, scatter_lines, scatter_lines_no_markers,
    /// scatter_smooth, scatter_smooth_no_markers, area, stacked_area, stacked_area_100, radar,
    /// radar_markers, radar_filled, bubble, combo (Chinese names such as 饼图, 柱状图, 折线图 work).
    /// Example: {"op":"create_chart","source":"A1:B7","chart_type":"pie","title":"占比"}
    CreateChart {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// Data block, e.g. "A1:C13" (not needed with series).
        source: Option<String>,
        /// Chart type.
        chart_type: ChartType,
        /// Chart title.
        title: Option<String>,
        /// Cell the chart's top-left corner sits on, e.g. "E2".
        anchor: Option<String>,
        /// Name of the chart, e.g. "销售趋势" (default: Excel's "Chart 1").
        name: Option<String>,
        /// Series in rows or columns of `source`.
        plot_by: Option<PlotBy>,
        /// The series one by one, instead of (or replacing those of) source.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        series: Vec<SeriesSpec>,
        /// Distance from the sheet's left edge, pt.
        left_pt: Option<f32>,
        /// Distance from the sheet's top, pt.
        top_pt: Option<f32>,
        /// Width, pt (default 360).
        width_pt: Option<f32>,
        /// Height, pt (default 216).
        height_pt: Option<f32>,
        /// Put the chart on a new chart sheet of this name.
        new_sheet: Option<String>,
    },
    /// Format a chart: titles, legend, labels, axes, gaps, size; only the fields given.
    ///
    /// Excel. chart: its name (from create_chart's changes or read sheets) or 1-based index on
    /// the sheet (sheet: a chart sheet's name works too). labels: e.g. {"percent":true,
    /// "number_format":"0.0%","position":"best_fit"} on a pie. y_* set the value axis
    /// (axis secondary: the secondary one): y_min, y_max, y_major_unit, y_log, y_number_format.
    /// gap_width 0-500 and overlap -100..100 for columns and bars; hole_size 10-90 for doughnuts.
    FormatChart {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// The chart: 1-based position among the sheet's charts, or its name ("Chart 1").
        chart: ShapeRef,
        /// New chart type.
        chart_type: Option<ChartType>,
        /// Chart title.
        title: Option<String>,
        /// Category (x) axis title.
        x_title: Option<String>,
        /// Value (y) axis title.
        y_title: Option<String>,
        /// Legend placement; none hides it.
        legend: Option<LegendPosition>,
        /// Show (true) or hide (false) the data labels.
        data_labels: Option<bool>,
        /// Excel chart style number (e.g. 201-352 in Excel 2013+).
        style: Option<i32>,
        /// What the data labels of every series show.
        labels: Option<LabelSpec>,
        /// Which value axis y_* change (default primary).
        axis: Option<AxisGroup>,
        /// Value axis minimum.
        y_min: Option<f64>,
        /// Value axis maximum.
        y_max: Option<f64>,
        /// Value axis major unit.
        y_major_unit: Option<f64>,
        /// Logarithmic value axis.
        y_log: Option<bool>,
        /// Number format of the value axis, e.g. "0%".
        y_number_format: Option<String>,
        /// Major gridlines of the value axis on or off.
        gridlines: Option<bool>,
        /// Gap between columns or bars, 0-500 (% of a bar).
        #[schemars(range(min = 0, max = 500))]
        gap_width: Option<i32>,
        /// Overlap of columns or bars, -100..100.
        #[schemars(range(min = -100, max = 100))]
        overlap: Option<i32>,
        /// Doughnut hole, 10-90 (%).
        #[schemars(range(min = 10, max = 90))]
        hole_size: Option<i32>,
        /// Font of the chart title.
        title_font: Option<TextFormat>,
        /// Rename the chart.
        name: Option<String>,
        /// Move: distance from the left, pt.
        left_pt: Option<f32>,
        /// Move: distance from the top, pt.
        top_pt: Option<f32>,
        /// Resize: width, pt.
        width_pt: Option<f32>,
        /// Resize: height, pt.
        height_pt: Option<f32>,
    },
    /// Format one series of a chart: type, axis, colours, markers, labels, trendline.
    ///
    /// Excel. series: 1-based or its name. color fills columns, bars and slices; line_color and
    /// line_width_pt draw lines; marker, marker_size, smooth for lines; point_colors colour the
    /// points (pie slices) one by one; labels as in format_chart; trendline e.g.
    /// {"kind":"linear","show_r2":true} (polynomial: order 2-6; moving_average: period).
    FormatSeries {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// The chart: name or 1-based index.
        chart: ShapeRef,
        /// The series: 1-based or its name.
        series: ShapeRef,
        /// This series' chart type (makes a combo chart).
        chart_type: Option<ChartType>,
        /// primary or secondary value axis.
        axis: Option<AxisGroup>,
        /// Fill colour (columns, bars, areas, slices).
        color: Option<Color>,
        /// Line colour.
        line_color: Option<Color>,
        /// Line width, pt.
        line_width_pt: Option<f32>,
        /// Marker of each point.
        marker: Option<MarkerStyle>,
        /// Marker size, 2-72.
        #[schemars(range(min = 2, max = 72))]
        marker_size: Option<u32>,
        /// Smooth line.
        smooth: Option<bool>,
        /// Colours of the points one by one.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        point_colors: Vec<Color>,
        /// Data labels of this series.
        labels: Option<LabelSpec>,
        /// Add a trendline.
        trendline: Option<TrendlineSpec>,
    },
    /// Pivot table on `dest_sheet` (an existing sheet: add_sheet first), at dest_cell (A3).
    ///
    /// Excel. values: header names (summarised by aggregate) or {field, aggregate, caption,
    /// number_format, show_as} each, e.g. [{"field":"金额","aggregate":"sum"},
    /// {"field":"金额","show_as":"percent_of_total","caption":"占比"}]. filters: report filter
    /// fields. group: {field, by: [months, quarters, years]} for dates or {field, step} for numbers.
    /// calculated: [{name, formula: "=利润/销售额"}]. chart adds a pivot chart of that type. The
    /// result's changes name the pivot (and its chart).
    CreatePivot {
        /// Sheet of the source data; the active sheet when left out.
        source_sheet: Option<String>,
        /// Source block with a header row, e.g. "A1:D200".
        source: String,
        /// Existing sheet the pivot table goes on.
        dest_sheet: String,
        /// Header names placed as row fields.
        #[serde(default)]
        rows: Vec<String>,
        /// Header names placed as column fields.
        #[serde(default)]
        columns: Vec<String>,
        /// Value fields: header names or {field, aggregate, caption, number_format, show_as}.
        values: Vec<PivotValue>,
        /// How the values are summarised (default sum).
        #[serde(default = "sum")]
        aggregate: Aggregate,
        /// Header names placed as report filters.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        filters: Vec<String>,
        /// Top-left cell of the pivot table (default A3).
        dest_cell: Option<String>,
        /// Pivot table name.
        name: Option<String>,
        /// Grouping of row or column fields.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        group: Vec<PivotGroup>,
        /// Calculated fields.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        calculated: Vec<CalculatedField>,
        /// Add a pivot chart of this type.
        chart: Option<ChartType>,
    },
    /// Descriptive statistics of a range as live formulas in a block at `dest`.
    ///
    /// Excel. One column of results per source column (header names from the first row with
    /// has_header), one row per measure (default count, sum, mean, median, stdev, min, max, q1,
    /// q3), then percentiles (e.g. [0.1, 0.9]) and, with bins (ascending upper bounds), a
    /// frequency table (COUNTIFS) for a histogram. Labels in Chinese (english true: English).
    /// Example: {"op":"statistics","source":"B1:C101","dest":"F1","measures":["mean","median","stdev"],"bins":[60,70,80,90,100]}
    Statistics {
        /// Sheet of the source; the active sheet when left out.
        sheet: Option<String>,
        /// Source columns, e.g. "B1:C101".
        source: String,
        /// Top-left cell of the result block, e.g. "F1".
        dest: String,
        /// Sheet of the result block (default: the source's).
        dest_sheet: Option<String>,
        /// The first row of source names the columns. Default true.
        #[serde(default = "yes")]
        has_header: bool,
        /// Statistics, in order (default count, sum, mean, median, stdev, min, max, q1, q3).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        measures: Vec<StatMeasure>,
        /// Percentiles as fractions 0-1, e.g. [0.1, 0.9].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        percentiles: Vec<f64>,
        /// Histogram bin upper bounds, ascending.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        bins: Vec<f64>,
        /// English labels. Default false (Chinese).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        english: bool,
    },
    /// What cells accept: a drop-down list, numbers, dates, text length or a formula.
    ///
    /// Excel. kind list takes values (["是","否"]) or formula1 "=$H$2:$H$9"; whole, decimal,
    /// date, time, text_length take operator and formula1 (formula2 for between / not_between),
    /// e.g. {"kind":"whole","operator":"between","formula1":"1","formula2":"100"}; custom takes
    /// formula1 (=AND(B2>0,B2<1)); any removes the validation. Messages shown when a cell is
    /// selected (input_*) and when a wrong value is entered (error_*); alert stop, warning or
    /// information.
    DataValidation {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// Cells, e.g. "C2:C200".
        address: String,
        /// What the cells accept.
        kind: ValidationKind,
        /// Comparison of whole, decimal, date, time and text_length.
        operator: Option<CompareOp>,
        /// List items.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        values: Vec<String>,
        /// First bound, list source or custom formula.
        formula1: Option<String>,
        /// Second bound (between, not_between).
        formula2: Option<String>,
        /// Title of the input message.
        input_title: Option<String>,
        /// Input message.
        input_message: Option<String>,
        /// Title of the error message.
        error_title: Option<String>,
        /// Error message.
        error_message: Option<String>,
        /// stop (default), warning or information.
        alert: Option<AlertStyle>,
        /// Empty cells are allowed. Default true.
        allow_blank: Option<bool>,
    },
    /// Name a range ("销售额" = 数据!$C$2:$C$101) for formulas, charts and validation.
    ///
    /// Excel. refers_to: an address of `sheet` (B2:B101) or with its sheet (数据!B2:B101), or a
    /// formula or constant starting with "=". A name that exists is redefined.
    DefineName {
        /// The name: letters, digits, _ and ., starting with a letter or _ (Chinese works).
        name: String,
        /// What it refers to.
        refers_to: String,
        /// Sheet of refers_to when it names none; the active sheet when left out.
        sheet: Option<String>,
    },
    /// Delete a name.
    ///
    /// Excel. Formulas using it then show #NAME?.
    DeleteName {
        /// The name.
        name: String,
    },
    /// Add a sheet after the last one.
    ///
    /// Excel.
    AddSheet {
        /// Sheet name (31 characters at most, none of : \ / ? * [ ]).
        name: String,
    },
    /// Rename a sheet.
    ///
    /// Excel.
    RenameSheet {
        /// Current name.
        from: String,
        /// New name.
        to: String,
    },
    /// Delete a sheet (no undo; asks the user first).
    ///
    /// Excel.
    DeleteSheet {
        /// Sheet name.
        name: String,
    },
    /// Freeze the rows above and the columns left of `cell` ("B2": row 1 and column A).
    ///
    /// Excel.
    FreezePanes {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// The first cell that scrolls.
        cell: String,
    },
    // ---- PowerPoint ----
    /// Add a slide with a title, bullet points and notes.
    ///
    /// PowerPoint. Example: {"op":"add_slide","layout":"text","title":"回顾","body":["要点一","要点二"]}
    AddSlide {
        /// Insert after this slide (1-based; 0 = at the start) or "end" (the default).
        after: Option<Position>,
        /// title, text, two_content, comparison, table, title_only, section_header, blank …
        ///
        /// Layouts: title, text (title and content), two_content, comparison, table, title_only,
        /// section_header, blank, picture, content_only or vertical_text.
        layout: String,
        /// Title text.
        title: Option<String>,
        /// Bullet points of the content placeholder, one per entry.
        #[serde(default)]
        body: Vec<String>,
        /// Speaker notes.
        notes: Option<String>,
    },
    /// Add a text box; pt from the slide's top-left (16:9 slide: 960 x 540 pt).
    ///
    /// PowerPoint. A 16:9 slide is 960 x 540 pt, a 4:3 slide 720 x 540.
    AddTextBox {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// The text.
        text: String,
        /// Distance from the left edge, points.
        left_pt: f32,
        /// Distance from the top edge, points.
        top_pt: f32,
        /// Width, points.
        width_pt: f32,
        /// Height, points.
        height_pt: f32,
        /// Character formatting of the text.
        format: Option<TextFormat>,
        /// A name for the new shape (later calls can refer to it).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Look of the box: fill, outline, shadow, 3-D.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        style: Option<crate::pptkit::ShapeStyle>,
        /// Margins, autofit, anchor, direction, columns of its text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_frame: Option<crate::pptkit::TextFrameSpec>,
    },
    /// Draw a shape; pt from the slide's top-left.
    ///
    /// PowerPoint. Any AutoShape by name (see shape), with its look (style), text, rotation and
    /// adjustment handles.
    AddShape {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// rectangle, rounded_rectangle, oval, diamond, triangle, arrow, star, line …
        ///
        /// Shapes: rectangle, rounded_rectangle, oval (circle), diamond, triangle, right_triangle,
        /// parallelogram, trapezoid, pentagon, hexagon, octagon, cross, cylinder, cube, arrow,
        /// left_arrow, up_arrow, down_arrow, left_right_arrow, chevron, star, flowchart_process,
        /// flowchart_decision, line (the box's diagonal), heart, cloud, sun, moon, donut, wave,
        /// callouts, ribbons, explosion_1 … and every other AutoShape by its name.
        shape: String,
        /// Distance from the left edge, points.
        left_pt: f32,
        /// Distance from the top edge, points.
        top_pt: f32,
        /// Width, points.
        width_pt: f32,
        /// Height, points.
        height_pt: f32,
        /// Fill colour (a line's colour).
        fill: Option<Color>,
        /// Text inside the shape.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// A name for the new shape (later calls can refer to it).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Look: fill, gradient, outline, shadow, glow, 3-D.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        style: Option<crate::pptkit::ShapeStyle>,
        /// Margins, autofit, anchor, direction, columns of its text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_frame: Option<crate::pptkit::TextFrameSpec>,
        /// Rotation clockwise, degrees.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rotation_deg: Option<f32>,
        /// Adjustment handles of the shape (e.g. a rounded rectangle's corner, 0-1).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        adjustments: Vec<f32>,
    },
    /// Change a shape: move, resize, rotate, flip, restyle, rename, retext, hide, change its type.
    ///
    /// PowerPoint. Only what is given changes. Example: {"op":"format_shape","slide":2,"shape":"卡片","left_pt":80,"rotation_deg":-5,"style":{"gradient":{"stops":[{"color":"#5B9BD5","position_pct":0},{"color":"#1F4E79","position_pct":100}],"angle_deg":90},"shadow":{"blur_pt":8,"offset_y_pt":4}}}
    FormatShape {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// The shape: position, name or {"id": n}.
        shape: ShapeRef,
        /// New distance from the left edge, pt.
        left_pt: Option<f32>,
        /// New distance from the top edge, pt.
        top_pt: Option<f32>,
        /// New width, pt.
        width_pt: Option<f32>,
        /// New height, pt.
        height_pt: Option<f32>,
        /// New rotation clockwise, degrees.
        rotation_deg: Option<f32>,
        /// Mirror the shape: horizontal or vertical.
        flip: Option<crate::vocab::Flip>,
        /// Keep the proportions when resized.
        lock_aspect: Option<bool>,
        /// New name.
        name: Option<String>,
        /// Show (true) or hide (false) the shape.
        visible: Option<bool>,
        /// New text of the shape.
        text: Option<String>,
        /// Turn it into another AutoShape (keeps size, text and look).
        shape_type: Option<String>,
        /// New look.
        style: Option<crate::pptkit::ShapeStyle>,
        /// Text frame: margins, autofit, anchor, direction, columns.
        text_frame: Option<crate::pptkit::TextFrameSpec>,
        /// Adjustment handles.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        adjustments: Vec<f32>,
    },
    /// Connect two shapes with a connector that stays glued when they move.
    ///
    /// PowerPoint. Example: {"op":"add_connector","slide":2,"from":"开始","to":"审批","kind":"elbow","style":{"arrow_end":"triangle"}}
    AddConnector {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// Shape it starts at.
        from: ShapeRef,
        /// Shape it ends at.
        to: ShapeRef,
        /// elbow (default), straight or curved.
        kind: Option<crate::vocab::ConnectorKind>,
        /// Text next to the connector.
        label: Option<String>,
        /// Look of the line (line, line_width_pt, dash, arrow_begin, arrow_end).
        style: Option<crate::pptkit::ShapeStyle>,
        /// A name for the connector.
        name: Option<String>,
    },
    /// Draw a whole diagram in one call: nodes and the connectors between them, laid out in layers.
    ///
    /// PowerPoint. Back edges (loops) are drawn but do not push the layout. Example: {"op":"draw_diagram","slide":2,"direction":"right","nodes":[{"key":"a","text":"提交"},{"key":"b","text":"审批","shape":"flowchart_decision"},{"key":"c","text":"归档"}],"edges":[{"from":"a","to":"b"},{"from":"b","to":"c","label":"通过"},{"from":"b","to":"a","label":"退回"}]}
    DrawDiagram {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// The nodes (at most 100).
        nodes: Vec<crate::pptkit::DiagramNode>,
        /// The connectors.
        #[serde(default)]
        edges: Vec<crate::pptkit::DiagramEdge>,
        /// down (default, top to bottom) or right (left to right).
        direction: Option<crate::vocab::FlowDirection>,
        /// Area to lay it out in, [left, top, width, height] pt (default: the slide below the title).
        area: Option<[f32; 4]>,
        /// Width of each node, pt.
        node_width_pt: Option<f32>,
        /// Height of each node, pt.
        node_height_pt: Option<f32>,
        /// Look of every node (each node's own style comes over it).
        style: Option<crate::pptkit::ShapeStyle>,
        /// Group the diagram under this name.
        name: Option<String>,
    },
    /// Group, ungroup, align, distribute, merge shapes or change their stacking order.
    ///
    /// PowerPoint. Example: {"op":"arrange_shapes","slide":1,"shapes":["A","B","C"],"action":"distribute","direction":"horizontal"}
    ArrangeShapes {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// The shapes.
        shapes: Vec<ShapeRef>,
        /// group, ungroup, align, distribute, merge, bring_to_front, send_to_back, bring_forward, send_backward.
        action: crate::vocab::ArrangeAction,
        /// With align: left, center, right, top, middle or bottom.
        align: Option<crate::vocab::AlignTo>,
        /// With distribute: horizontal (right) or vertical (down).
        direction: Option<crate::vocab::FlowDirection>,
        /// With merge: union, combine, intersect, subtract or fragment.
        merge: Option<crate::vocab::MergeMode>,
        /// Name of the new group or merged shape.
        name: Option<String>,
    },
    /// Draw a freeform shape from an SVG-like path or a polygon.
    ///
    /// PowerPoint. path: "M x y L x y C x1 y1 x2 y2 x y Z" in pt from the slide's top-left; or
    /// points_pt [[x, y], …] for a closed polygon.
    AddFreeform {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// The path: M, L, C and Z with absolute pt coordinates.
        path: Option<String>,
        /// Or the corners of a polygon, [[x, y], …] pt.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        points_pt: Vec<[f32; 2]>,
        /// Look of the shape.
        style: Option<crate::pptkit::ShapeStyle>,
        /// A name for the shape.
        name: Option<String>,
    },
    /// Add a SmartArt graphic (process, cycle, hierarchy, org chart …) with its items.
    ///
    /// PowerPoint. items: texts, or {text, level} for levels under the item before.
    AddSmartArt {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// list, process, cycle, hierarchy, org_chart, venn, pyramid, radial, matrix, relationship,
        /// chevron, timeline, funnel, gear, target — or a layout's own name.
        layout: String,
        /// The items, top-level texts or {text, level}.
        items: Vec<crate::pptkit::SmartArtItem>,
        /// Distance from the left edge, pt.
        left_pt: Option<f32>,
        /// Distance from the top edge, pt.
        top_pt: Option<f32>,
        /// Width, pt.
        width_pt: Option<f32>,
        /// Height, pt.
        height_pt: Option<f32>,
        /// A name for the graphic.
        name: Option<String>,
    },
    /// Add a native PowerPoint chart from a table of data.
    ///
    /// PowerPoint. data: a header row (first cell empty, then the series names) and one row per
    /// category. Example: {"op":"add_chart","slide":4,"chart_type":"pie","data":[["","占比"],["A",40],["B",35],["C",25]]}
    AddChart {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// column, bar, line, pie, doughnut, area, scatter, radar …
        chart_type: crate::vocab::ChartType,
        /// The data, header row first.
        data: Vec<Vec<serde_json::Value>>,
        /// Distance from the left edge, pt.
        left_pt: Option<f32>,
        /// Distance from the top edge, pt.
        top_pt: Option<f32>,
        /// Width, pt.
        width_pt: Option<f32>,
        /// Height, pt.
        height_pt: Option<f32>,
        /// Chart title.
        title: Option<String>,
        /// A name for the chart shape.
        name: Option<String>,
    },
    /// Background of some slides or all: a colour, a gradient, a picture, or the master's again.
    ///
    /// PowerPoint.
    SetBackground {
        /// The slides, 1-based.
        #[serde(default)]
        slides: Vec<u32>,
        /// Every slide.
        #[serde(default)]
        all: bool,
        /// A solid colour.
        color: Option<Color>,
        /// A gradient.
        gradient: Option<crate::pptkit::Gradient>,
        /// A picture (absolute path).
        picture: Option<String>,
        /// Transparency of the colour or picture, 0-100.
        transparency_pct: Option<f32>,
        /// true: take the slide master's background again.
        follow_master: Option<bool>,
    },
    /// Make a Morph step: copy the slide, change shapes on the copy, and glide to it with Morph.
    ///
    /// PowerPoint. The copy follows the slide. Example: {"op":"morph_to","slide":2,"changes":[{"shape":"圆","left_pt":600,"width_pt":200,"height_pt":200,"style":{"fill":"orange"}}],"duration_s":1.5}
    MorphTo {
        /// The slide to start from, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// What changes on the copy.
        changes: Vec<crate::pptkit::MorphChange>,
        /// objects (default), words or characters.
        mode: Option<crate::vocab::MorphMode>,
        /// Duration of the Morph, seconds.
        duration_s: Option<f32>,
    },
    /// Move an animation within the slide's sequence (1-based, as the slide read lists them).
    ///
    /// PowerPoint.
    MoveAnimation {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// Position of the animation now.
        from: u32,
        /// Its new position.
        to: u32,
    },
    /// Replace a slide's speaker notes.
    ///
    /// PowerPoint.
    SetNotes {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// The notes text.
        notes: String,
    },
    /// Delete a slide (asks the user first).
    ///
    /// PowerPoint.
    DeleteSlide {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        index: u32,
    },
    /// Move a slide to another position.
    ///
    /// PowerPoint.
    MoveSlide {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        from: u32,
        /// New position among the slides that remain (1 = first) or "end".
        to: Position,
    },
    /// Copy a slide; the copy follows the original.
    ///
    /// PowerPoint.
    DuplicateSlide {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        index: u32,
    },
    /// Apply a theme or template file, theme colours and/or fonts to the whole deck.
    ///
    /// PowerPoint. font sets every text; heading_font / body_font set the theme fonts.
    ApplyDesign {
        /// Absolute path of a .thmx theme or .potx template.
        theme_path: Option<String>,
        /// Font for every text style and every shape.
        font: Option<String>,
        /// Theme colours to change (accent1 … accent6, dark1, light1 …).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        theme_colors: Option<crate::pptkit::ThemeColors>,
        /// Theme font of the headings.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        heading_font: Option<String>,
        /// Theme font of the body text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body_font: Option<String>,
    },
    /// Animate a shape: entrance, emphasis, exit or motion path, with its timing and trigger.
    ///
    /// PowerPoint. Example: {"op":"add_animation","slide":2,"shape":"Title 1","effect":"fly_in","direction":"left","trigger":"after_previous"}
    AddAnimation {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// The shape: 1-based position, name or {"id": n}.
        shape: ShapeRef,
        /// The effect: fade, fly_in, zoom, wipe … (entrance / exit), spin, pulse, grow_shrink … (emphasis), path_* or custom_path.
        effect: AnimEffect,
        /// entrance (default for entrance effects), exit, emphasis or path.
        kind: Option<crate::vocab::AnimKind>,
        /// Direction of fly_in, wipe, float_in …
        direction: Option<crate::vocab::AnimDirection>,
        /// When it starts (default on_click).
        trigger: Option<AnimTrigger>,
        /// With trigger on_shape_click: the shape that is clicked.
        trigger_shape: Option<ShapeRef>,
        /// Delay before it starts, seconds, 0-60.
        delay_s: Option<f32>,
        /// How long it runs, seconds, more than 0 and at most 60.
        duration_s: Option<f32>,
        /// Text built up by paragraph, word or letter (a chart by series or category is refused:
        /// PowerPoint does not let a program ask for it).
        by: Option<crate::vocab::AnimBy>,
        /// Repeat this many times.
        repeat: Option<f32>,
        /// Repeat until the next click.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        until_next_click: bool,
        /// Return to the start when done.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        rewind: bool,
        /// spin: degrees; grow_shrink / change_font_size / transparency: percent.
        amount: Option<f32>,
        /// Colour of the colour emphasis effects.
        color: Option<Color>,
        /// custom_path: the points the shape travels through, [[x, y], …] pt from where it is.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        path_pt: Vec<[f32; 2]>,
        /// After the animation: dim (to after_color), hide or hide_on_click.
        after: Option<crate::vocab::AfterEffect>,
        /// With after dim: the colour.
        after_color: Option<Color>,
    },
    /// Remove the animations of a slide (all, one shape's, or the one at index).
    ///
    /// PowerPoint.
    ClearAnimations {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// Only this shape's animations.
        shape: Option<ShapeRef>,
        /// Only the animation at this position (1-based, as the slide read lists them).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<u32>,
    },
    /// Slide transition of one slide or all (morph glides shapes between two slides).
    ///
    /// PowerPoint.
    SetTransition {
        /// Slide number, 1-based (or all true).
        #[schemars(range(min = 1))]
        slide: Option<u32>,
        /// Every slide.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        all: bool,
        /// Transition effect.
        effect: TransitionEffect,
        /// Duration, seconds, more than 0 and at most 60.
        duration_s: Option<f32>,
        /// Advance automatically after this many seconds (0-3600); left out = on click.
        advance_after_s: Option<f32>,
    },
    // ---- macros (Word / Excel / PowerPoint) ----
    /// Run an existing macro by name; only when the user asked for it.
    ///
    /// A macro of the document or its template (VBA `Application.Run`). `name` is the macro name,
    /// optionally qualified ("Module1.FormatReport"); up to 10 arguments.
    RunMacro {
        /// Macro name.
        name: String,
        /// Arguments (up to 10).
        #[serde(default)]
        args: Vec<serde_json::Value>,
    },
    /// Add a VBA module (needs VBA project access; save as .docm/.xlsm/.pptm).
    ///
    /// `code` is the full VBA source; no MsgBox / InputBox. To report a result, write a Function:
    /// `Public Function Name() As String` … `Name = "…"` … `End Function` (a Sub cannot return a
    /// value). Needs "Trust access to the VBA project object model" enabled by the user in the
    /// Trust Center; when it is off the call is refused and nothing changes — then do the work
    /// with document.edit operations, or loop over them in script.run. Excel saves a workbook
    /// with VBA as .xlsm (an in-place save of a .xlsx writes the .xlsm beside it). replace true
    /// replaces the code of a module of that name. Office Scripts and Python in Excel cannot be
    /// automated from here.
    AddMacroModule {
        /// Module name.
        module: String,
        /// Full VBA source.
        code: String,
        /// Replace the code of an existing module of that name. Default false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replace: bool,
    },
}

crate::lenient_enum! {
    /// Word break kinds.
    pub enum BreakKind {
        /// Page break.
        Page = "page" ["page_break", "分页符"],
        /// Section break; the new section starts on a new page.
        Section = "section" ["next_page", "section_next_page", "new_page", "分节符"],
        /// Section break; the new section starts on the same page.
        Continuous = "continuous" ["section_continuous", "连续"],
        /// Section break; the new section starts on the next odd (right-hand) page.
        OddPage = "odd_page" ["section_odd_page", "奇数页"],
        /// Section break; the new section starts on the next even page.
        EvenPage = "even_page" ["section_even_page", "偶数页"],
        /// Column break.
        Column = "column" ["column_break", "分栏符"],
    }
}

impl BreakKind {
    /// Whether the break starts a new section.
    pub fn is_section(self) -> bool {
        matches!(
            self,
            BreakKind::Section | BreakKind::Continuous | BreakKind::OddPage | BreakKind::EvenPage
        )
    }
}

/// One level of a heading numbering, from Heading 1 down.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NumberLevel {
    /// The number's text: %1 = Heading 1's number, %2 = Heading 2's …, e.g. "第%1章", "%1.%2".
    pub format: String,
    /// How this level's number is written (default arabic).
    pub numerals: Option<Numerals>,
}

/// A bookmark a reference or link may name: a valid name, or one of Word's own hidden ones
/// (`_Toc…`, `_Ref…`).
fn check_reference(name: &str) -> Result<(), String> {
    match name.strip_prefix('_') {
        Some(rest) if !rest.is_empty() && rest.chars().all(|c| c.is_alphanumeric() || c == '_') => Ok(()),
        _ => wordkit::check_bookmark_name(name),
    }
}

impl EditOp {
    /// Destructive ops require approval regardless of policy (§10.5).
    pub fn is_destructive(&self) -> bool {
        matches!(
            self,
            Self::DeleteSheet { .. }
                | Self::DeleteSlide { .. }
                | Self::RunMacro { .. }
                | Self::AddMacroModule { .. }
        )
    }

    /// The operation's tag, as written in JSON (`"write_text"` …): what error messages name.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::WriteText { .. } => "write_text",
            Self::Delete { .. } => "delete",
            Self::FormatText { .. } => "format_text",
            Self::FormatParagraph { .. } => "format_paragraph",
            Self::ApplyStyle { .. } => "apply_style",
            Self::ListFormat { .. } => "list_format",
            Self::FindReplace { .. } => "find_replace",
            Self::InsertTable { .. } => "insert_table",
            Self::InsertImage { .. } => "insert_image",
            Self::InsertBreak { .. } => "insert_break",
            Self::HeaderFooter { .. } => "header_footer",
            Self::PageSetup { .. } => "page_setup",
            Self::InsertToc { .. } => "insert_toc",
            Self::Comment { .. } => "comment",
            Self::TrackChanges { .. } => "track_changes",
            Self::DefineStyle { .. } => "define_style",
            Self::HeadingNumbering { .. } => "heading_numbering",
            Self::SectionSetup { .. } => "section_setup",
            Self::InsertCaption { .. } => "insert_caption",
            Self::InsertCrossReference { .. } => "insert_cross_reference",
            Self::Bookmark { .. } => "bookmark",
            Self::Hyperlink { .. } => "hyperlink",
            Self::InsertNote { .. } => "insert_note",
            Self::UpdateFields {} => "update_fields",
            Self::WriteRange { .. } => "write_range",
            Self::SetFormula { .. } => "set_formula",
            Self::FormatCells { .. } => "format_cells",
            Self::Sort { .. } => "sort",
            Self::AutoFilter { .. } => "auto_filter",
            Self::ConditionalFormat { .. } => "conditional_format",
            Self::CreateTable { .. } => "create_table",
            Self::CreateChart { .. } => "create_chart",
            Self::FormatChart { .. } => "format_chart",
            Self::CreatePivot { .. } => "create_pivot",
            Self::FormatSeries { .. } => "format_series",
            Self::Statistics { .. } => "statistics",
            Self::DataValidation { .. } => "data_validation",
            Self::DefineName { .. } => "define_name",
            Self::DeleteName { .. } => "delete_name",
            Self::AddSheet { .. } => "add_sheet",
            Self::RenameSheet { .. } => "rename_sheet",
            Self::DeleteSheet { .. } => "delete_sheet",
            Self::FreezePanes { .. } => "freeze_panes",
            Self::AddSlide { .. } => "add_slide",
            Self::AddTextBox { .. } => "add_text_box",
            Self::AddShape { .. } => "add_shape",
            Self::SetNotes { .. } => "set_notes",
            Self::DeleteSlide { .. } => "delete_slide",
            Self::MoveSlide { .. } => "move_slide",
            Self::DuplicateSlide { .. } => "duplicate_slide",
            Self::ApplyDesign { .. } => "apply_design",
            Self::AddAnimation { .. } => "add_animation",
            Self::ClearAnimations { .. } => "clear_animations",
            Self::SetTransition { .. } => "set_transition",
            Self::FormatShape { .. } => "format_shape",
            Self::AddConnector { .. } => "add_connector",
            Self::DrawDiagram { .. } => "draw_diagram",
            Self::ArrangeShapes { .. } => "arrange_shapes",
            Self::AddFreeform { .. } => "add_freeform",
            Self::AddSmartArt { .. } => "add_smart_art",
            Self::AddChart { .. } => "add_chart",
            Self::SetBackground { .. } => "set_background",
            Self::MorphTo { .. } => "morph_to",
            Self::MoveAnimation { .. } => "move_animation",
            Self::RunMacro { .. } => "run_macro",
            Self::AddMacroModule { .. } => "add_macro_module",
        }
    }

    /// The target the operation works on, if it has one.
    pub fn target(&self) -> Option<&Target> {
        match self {
            Self::WriteText { target, .. }
            | Self::Delete { target }
            | Self::FormatText { target, .. }
            | Self::FormatParagraph { target, .. }
            | Self::ApplyStyle { target, .. }
            | Self::ListFormat { target, .. }
            | Self::InsertTable { target, .. }
            | Self::InsertImage { target, .. }
            | Self::InsertBreak { target, .. }
            | Self::InsertToc { target, .. }
            | Self::Comment { target, .. }
            | Self::InsertCaption { target, .. }
            | Self::InsertCrossReference { target, .. }
            | Self::Bookmark { target, .. }
            | Self::Hyperlink { target, .. }
            | Self::InsertNote { target, .. } => Some(target),
            _ => None,
        }
    }

    /// Every character format the operation carries (format_text, write_text's and
    /// add_text_box's format, format_cells' text, define_style's font).
    pub fn text_formats(&self) -> Vec<&TextFormat> {
        match self {
            Self::FormatText { format, .. } => vec![format],
            Self::WriteText { format, .. } | Self::AddTextBox { format, .. } => format.iter().collect(),
            Self::FormatCells { format, .. } => format.text.iter().collect(),
            Self::FormatChart { title_font, .. } => title_font.iter().collect(),
            Self::DefineStyle { font, .. } => font.iter().collect(),
            _ => Vec::new(),
        }
    }

    /// The paragraph format the operation carries.
    pub fn paragraph_format(&self) -> Option<&ParagraphFormat> {
        match self {
            Self::FormatParagraph { format, .. } => Some(format),
            Self::DefineStyle { paragraph, .. } => paragraph.as_ref(),
            _ => None,
        }
    }

    /// The levels a heading numbering asks for (a preset's or its own), checked.
    pub fn numbering_levels(&self) -> Option<Result<Vec<wordkit::LevelSpec>, String>> {
        let Self::HeadingNumbering { preset, levels } = self else {
            return None;
        };
        Some(match (preset, levels.is_empty()) {
            (Some(_), false) => Err("heading_numbering: give a preset or levels, not both".into()),
            (None, true) => Err(
                "heading_numbering: give a preset (chapter, chapter_cn, decimal, report_cn, none) or levels"
                    .into(),
            ),
            (Some(p), true) => Ok(wordkit::preset_levels(*p)),
            (None, false) => {
                if levels.len() > 9 {
                    Err(format!(
                        "heading_numbering: {} levels; Word has 9 heading levels",
                        levels.len()
                    ))
                } else {
                    levels
                        .iter()
                        .enumerate()
                        .map(|(i, l)| {
                            wordkit::check_level_format(i + 1, &l.format).map(|()| wordkit::LevelSpec {
                                format: l.format.clone(),
                                numerals: l.numerals.unwrap_or(Numerals::Arabic),
                            })
                        })
                        .collect()
                }
            }
        })
    }

    /// Check what can be checked without the document: targets, formats, numbers that must be
    /// in a range. The message names the operation's field and the allowed values.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(target) = self.target() {
            target.validate()?;
        }
        for format in self.text_formats() {
            format.validate()?;
        }
        if let Some(format) = self.paragraph_format() {
            format.validate()?;
        }
        if let Some(levels) = self.numbering_levels() {
            levels?;
        }
        match self {
            Self::InsertToc { levels, .. } if !(1..=9).contains(levels) => {
                Err(format!("insert_toc levels {levels} is out of range: 1-9"))
            }
            Self::InsertToc { title, figures, .. } => {
                if title.as_deref().is_some_and(|t| t.trim().is_empty()) {
                    return Err("insert_toc title is empty; leave it out for no title".into());
                }
                figures.as_deref().map_or(Ok(()), wordkit::check_caption_label)
            }
            Self::InsertBreak {
                at: Some(InsertAt::Replace),
                ..
            } => Err("insert_break at replace: a break goes before or after the target".into()),
            // An unknown {name} in the text is not refused: calls written before the tokens existed
            // have such text, and the driver writes it literally and says so.
            Self::HeaderFooter { section, .. } => {
                if *section == Some(0) {
                    return Err("header_footer section 0: sections count from 1".into());
                }
                Ok(())
            }
            Self::DefineStyle {
                name,
                kind,
                font,
                paragraph,
                ..
            } => {
                if name.trim().is_empty() || name.chars().count() > 100 {
                    return Err("define_style name: 1-100 characters, e.g. \"Heading 1\"".into());
                }
                if *kind == Some(StyleKind::Character) && paragraph.is_some() {
                    return Err(
                        "define_style: a character style has no paragraph formatting; use kind paragraph"
                            .into(),
                    );
                }
                if font.as_ref().is_some_and(|f| f.highlight.is_some()) {
                    return Err(
                        "define_style: a style cannot carry a highlight; use shading, or format_text with highlight on the text".into(),
                    );
                }
                Ok(())
            }
            Self::SectionSetup {
                section,
                start,
                orientation,
                paper,
                size_cm,
                margins_cm,
                gutter_cm,
                mirror_margins,
                columns,
                vertical_align,
                different_first_page,
                odd_even_pages,
                page_number_style,
                page_number_start,
            } => {
                if *section == Some(0) {
                    return Err("section_setup section 0: sections count from 1".into());
                }
                let anything = start.is_some()
                    || orientation.is_some()
                    || paper.is_some()
                    || size_cm.is_some()
                    || margins_cm.is_some()
                    || gutter_cm.is_some()
                    || mirror_margins.is_some()
                    || columns.is_some()
                    || vertical_align.is_some()
                    || different_first_page.is_some()
                    || odd_even_pages.is_some()
                    || page_number_style.is_some()
                    || page_number_start.is_some();
                if !anything {
                    return Err("section_setup changes nothing; give at least one setting".into());
                }
                if paper.is_some() && size_cm.is_some() {
                    return Err("section_setup: give paper or size_cm, not both".into());
                }
                if let Some([w, h]) = size_cm
                    && (!(1.0..=55.8).contains(w) || !(1.0..=55.8).contains(h))
                {
                    return Err(format!(
                        "section_setup size_cm [{w}, {h}]: width and height are 1-55.8 cm"
                    ));
                }
                if let Some(m) = margins_cm
                    && m.iter().any(|v| !(0.0..=50.0).contains(v))
                {
                    return Err("section_setup margins_cm: each 0-50 cm".into());
                }
                if let Some(g) = gutter_cm
                    && !(0.0..=20.0).contains(g)
                {
                    return Err(format!("section_setup gutter_cm {g}: 0-20 cm"));
                }
                if let Some(c) = columns
                    && !(1..=12).contains(c)
                {
                    return Err(format!("section_setup columns {c} is out of range: 1-12"));
                }
                if let Some(n) = page_number_start
                    && *n > 32_767
                {
                    return Err(format!("section_setup page_number_start {n}: at most 32767"));
                }
                Ok(())
            }
            Self::InsertCaption {
                label,
                text,
                bookmark,
                ..
            } => {
                wordkit::check_caption_label(label)?;
                if text.as_deref().is_some_and(|t| t.contains(['\r', '\n'])) {
                    return Err("insert_caption text is one line".into());
                }
                bookmark.as_deref().map_or(Ok(()), wordkit::check_bookmark_name)
            }
            Self::InsertCrossReference { bookmark, .. } => check_reference(bookmark),
            Self::Bookmark { name, .. } => wordkit::check_bookmark_name(name),
            Self::Hyperlink { url, bookmark, .. } => match (url, bookmark) {
                (Some(u), None) => wordkit::check_url(u),
                (None, Some(b)) => check_reference(b),
                _ => Err("hyperlink: give url or bookmark (one of them)".into()),
            },
            Self::InsertNote { text, .. } if text.trim().is_empty() => {
                Err("insert_note text is empty".into())
            }
            Self::FindReplace { find, .. } if find.is_empty() => {
                Err("find_replace find is empty; give the text to find".into())
            }
            _ => crate::excelkit::validate(self),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macros_always_need_approval() {
        assert!(
            EditOp::RunMacro {
                name: "Module1.Report".into(),
                args: vec![serde_json::json!(1)]
            }
            .is_destructive()
        );
        assert!(
            EditOp::AddMacroModule {
                module: "Mod".into(),
                code: "Sub X(): End Sub".into(),
                replace: false,
            }
            .is_destructive()
        );
        assert!(
            !EditOp::WriteText {
                target: Target::Document,
                at: InsertAt::End,
                text: "hi".into(),
                style: None,
                format: None,
            }
            .is_destructive()
        );
    }

    #[test]
    fn macro_ops_round_trip_through_serde() {
        let run = EditOp::RunMacro {
            name: "'Book1.xlsm'!Foo".into(),
            args: vec![serde_json::json!(3), serde_json::json!("x")],
        };
        let json = serde_json::to_string(&run).unwrap();
        assert!(json.contains("\"op\":\"run_macro\""), "{json}");
        assert_eq!(serde_json::from_str::<EditOp>(&json).unwrap(), run);

        let add = EditOp::AddMacroModule {
            module: "ModUtil".into(),
            code: "Sub Hi()\nEnd Sub".into(),
            replace: false,
        };
        let json = serde_json::to_string(&add).unwrap();
        assert!(json.contains("\"op\":\"add_macro_module\""), "{json}");
        assert_eq!(serde_json::from_str::<EditOp>(&json).unwrap(), add);
    }

    #[test]
    fn macro_serde_rejects_missing_fields() {
        // A malformed call must fail loudly rather than defaulting a macro name to empty.
        assert!(serde_json::from_str::<EditOp>("{\"op\":\"run_macro\"}").is_err());
        assert!(serde_json::from_str::<EditOp>("{\"op\":\"add_macro_module\",\"module\":\"M\"}").is_err());
    }

    fn op(v: serde_json::Value) -> EditOp {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_text_target_reads_its_container_and_refinements() {
        let t: Target = serde_json::from_value(serde_json::json!({
            "target": "text",
            "in": { "target": "paragraphs", "from": 3, "to": 3 },
            "paragraph": 2,
            "find": { "text": "重要", "occurrence": 2 },
            "chars": { "start": 0, "len": 1 },
            "sentence": 1,
            "word": 3,
            "cell": [1, 2]
        }))
        .unwrap();
        let (within, span) = t.text_span().unwrap();
        assert_eq!(within, &Target::Paragraphs { from: 3, to: 3 });
        assert_eq!(span.paragraph, Some(2));
        assert_eq!(span.cell, Some([1, 2]));
        assert_eq!(span.find.as_ref().map(|f| f.occurrence), Some(2));
        assert_eq!(span.chars, Some(CharSpan { start: 0, len: 1 }));
        assert!(t.validate().is_ok());
        assert_eq!(t.kind(), "text");
        let back: Target = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert_eq!(back, t, "round trip keeps \"in\"");
    }

    #[test]
    fn a_text_target_cannot_nest_and_refuses_bad_numbers() {
        let nested: Target = serde_json::from_value(serde_json::json!({
            "target": "text",
            "in": { "target": "text", "in": { "target": "document" }, "word": 1 },
            "chars": { "start": 0, "len": 1 }
        }))
        .unwrap();
        assert!(nested.validate().unwrap_err().contains("cannot be a text target"));
        let zero: Target = serde_json::from_value(serde_json::json!({
            "target": "text", "in": { "target": "document" }, "paragraph": 0
        }))
        .unwrap();
        assert!(zero.validate().is_err());
        let typo = serde_json::from_value::<Target>(serde_json::json!({
            "target": "text", "in": { "target": "document" }, "paragrph": 2
        }));
        let e = typo.unwrap_err().to_string();
        assert!(e.contains("unknown field `paragrph`"), "{e}");
    }

    #[test]
    fn find_is_the_short_form_and_occurrence_defaults_to_one() {
        let t: Target =
            serde_json::from_value(serde_json::json!({ "target": "find", "text": "预算" })).unwrap();
        assert_eq!(
            t,
            Target::Find {
                text: "预算".into(),
                occurrence: 1
            }
        );
    }

    #[test]
    fn unknown_fields_are_refused_naming_the_real_ones() {
        let e = serde_json::from_value::<EditOp>(serde_json::json!({
            "op": "format_text",
            "target": { "target": "document" },
            "format": { "colour": "#C00000" }
        }))
        .unwrap_err()
        .to_string();
        assert!(e.contains("unknown field `colour`"), "{e}");
        assert!(e.contains("color"), "the real names are listed: {e}");
        let e = serde_json::from_value::<EditOp>(serde_json::json!({
            "op": "add_sheet", "name": "x", "position": 2
        }))
        .unwrap_err()
        .to_string();
        assert!(e.contains("unknown field `position`"), "{e}");
        let e = serde_json::from_value::<Target>(serde_json::json!({
            "target": "paragraphs", "from": 1, "to": 2, "find": { "text": "x" }
        }))
        .unwrap_err()
        .to_string();
        assert!(e.contains("unknown field `find`"), "{e}");
    }

    #[test]
    fn defaults_fill_the_fields_models_leave_out() {
        let fr = op(serde_json::json!({ "op": "find_replace", "find": "a", "replace": "b" }));
        assert_eq!(
            fr,
            EditOp::FindReplace {
                find: "a".into(),
                replace: "b".into(),
                match_case: false,
                whole_word: false,
                all: true
            }
        );
        let toc = op(serde_json::json!({ "op": "insert_toc", "target": { "target": "document" } }));
        assert!(matches!(toc, EditOp::InsertToc { levels: 3, .. }));
        let sort = op(serde_json::json!({ "op": "sort", "address": "A1:C9", "key_column": 2 }));
        assert!(matches!(
            sort,
            EditOp::Sort {
                descending: false,
                has_header: true,
                ..
            }
        ));
        let table = op(serde_json::json!({
            "op": "insert_table", "target": { "target": "document" }, "at": "end", "rows": [["a"]]
        }));
        assert!(matches!(table, EditOp::InsertTable { header: true, .. }));
        let hf = op(serde_json::json!({ "op": "header_footer", "footer": "x" }));
        assert!(matches!(
            hf,
            EditOp::HeaderFooter {
                page_numbers: false,
                ..
            }
        ));
        let pivot = op(serde_json::json!({
            "op": "create_pivot", "source": "A1:C9", "dest_sheet": "汇总", "values": ["金额"]
        }));
        assert!(matches!(
            pivot,
            EditOp::CreatePivot {
                aggregate: Aggregate::Sum,
                ..
            }
        ));
    }

    #[test]
    fn text_format_v2_keeps_the_old_fields_and_adds_new_ones() {
        let old: TextFormat = serde_json::from_value(serde_json::json!({
            "font": "宋体", "size": 12.0, "bold": true, "italic": false, "underline": true,
            "color": "#FF0000", "highlight": "yellow"
        }))
        .unwrap();
        assert_eq!(
            old.underline.map(Underline::style),
            Some(crate::values::UnderlineStyle::Single)
        );
        assert_eq!(old.color.map(|c| c.bgr()), Some(0x0000_00FF));
        assert_eq!(old.highlight, Some(Highlight::Yellow));
        assert_eq!(old.validate(), Ok(()));
        let new: TextFormat = serde_json::from_value(serde_json::json!({
            "east_asian_font": "黑体", "size_steps": 1, "underline": "double",
            "caps": "small", "emphasis": "dot", "shading": "浅蓝"
        }))
        .unwrap();
        assert_eq!(new.size_spec(), Some(SizeSpec::Steps(1)));
        assert_eq!(
            new.given(),
            vec![
                "east_asian_font",
                "size_steps",
                "underline",
                "caps",
                "emphasis",
                "shading"
            ]
        );
    }

    #[test]
    fn text_format_refuses_two_sizes_and_contradictions() {
        let two = TextFormat {
            size: Some(12.0),
            size_steps: Some(1),
            ..TextFormat::default()
        };
        assert!(two.validate().unwrap_err().contains("only one of size"));
        let updown = TextFormat {
            superscript: Some(true),
            subscript: Some(true),
            ..TextFormat::default()
        };
        assert!(updown.validate().is_err());
        let zero = TextFormat {
            size_steps: Some(0),
            ..TextFormat::default()
        };
        assert!(zero.validate().is_err());
        // Any i32 parses (the schema's -15..15 is advisory): the extremes are refused, never a
        // panic or a wrap-around.
        for steps in [i32::MIN, i32::MIN + 1, -16, 16, i32::MAX] {
            let far = TextFormat {
                size_steps: Some(steps),
                ..TextFormat::default()
            };
            assert!(far.validate().unwrap_err().contains("-15 to 15"), "{steps}");
        }
        for steps in [-15, 15] {
            let edge = TextFormat {
                size_steps: Some(steps),
                ..TextFormat::default()
            };
            assert_eq!(edge.validate(), Ok(()), "{steps}");
        }
        let scale = TextFormat {
            scale_percent: Some(900.0),
            ..TextFormat::default()
        };
        assert!(scale.validate().unwrap_err().contains("1-600"));
        let bad = serde_json::from_value::<TextFormat>(serde_json::json!({ "color": "reddish" }));
        assert!(bad.is_err(), "an invalid colour is refused at parse time");
    }

    #[test]
    fn paragraph_format_v2_parses_old_alignment_strings_and_checks_units() {
        let p: ParagraphFormat = serde_json::from_value(serde_json::json!({
            "alignment": "centre", "first_line_indent_chars": 2.0, "line_spacing": 1.5
        }))
        .unwrap();
        assert_eq!(p.alignment, Some(Alignment::Center));
        assert_eq!(p.validate(), Ok(()));
        assert!(
            serde_json::from_value::<ParagraphFormat>(serde_json::json!({ "alignment": "middle" })).is_err()
        );
        let both = ParagraphFormat {
            first_line_indent_chars: Some(2.0),
            hanging_indent_pt: Some(10.0),
            ..ParagraphFormat::default()
        };
        assert!(both.validate().unwrap_err().contains("give only one"));
        let rule = ParagraphFormat {
            line_rule: Some(LineRule::Exact),
            ..ParagraphFormat::default()
        };
        assert!(rule.validate().is_err());
        // A negative first-line indent is a hanging indent, as Word writes it: still valid.
        let hanging = ParagraphFormat {
            first_line_indent_chars: Some(-2.0),
            left_indent_pt: Some(21.0),
            ..ParagraphFormat::default()
        };
        assert_eq!(hanging.validate(), Ok(()));
        let negative = ParagraphFormat {
            hanging_indent_pt: Some(-4.0),
            ..ParagraphFormat::default()
        };
        assert!(negative.validate().unwrap_err().contains("first_line_indent"));
        let spacing = ParagraphFormat {
            space_after_pt: Some(-1.0),
            ..ParagraphFormat::default()
        };
        assert!(spacing.validate().unwrap_err().contains("0 or more"));
        let nan = ParagraphFormat {
            first_line_indent_chars: Some(f32::NAN),
            ..ParagraphFormat::default()
        };
        assert!(nan.validate().is_err());
    }

    #[test]
    fn operations_validate_their_ranges() {
        let toc =
            op(serde_json::json!({ "op": "insert_toc", "target": { "target": "document" }, "levels": 12 }));
        assert!(toc.validate().unwrap_err().contains("1-9"));
        let sort = op(serde_json::json!({ "op": "sort", "address": "A1:B2", "key_column": 0 }));
        assert!(sort.validate().unwrap_err().contains("count from 1"));
        let width = op(serde_json::json!({
            "op": "format_cells", "address": "A:A", "format": { "column_width": 300 }
        }));
        assert!(width.validate().unwrap_err().contains("0-255"));
        assert_eq!(
            op(serde_json::json!({ "op": "add_sheet", "name": "x" })).tag(),
            "add_sheet"
        );
    }

    #[test]
    fn every_variant_and_field_is_documented_in_the_schema() {
        let schema = serde_json::to_value(schemars::schema_for!(EditOp)).unwrap();
        let variants = schema["oneOf"].as_array().unwrap();
        assert_eq!(variants.len(), 66);
        for v in variants {
            let tag = v["properties"]["op"]["const"].as_str().unwrap();
            assert!(
                v["description"].as_str().is_some_and(|d| !d.is_empty()),
                "{tag} has no description"
            );
            for (name, prop) in v["properties"].as_object().unwrap() {
                if name == "op" {
                    continue;
                }
                assert!(
                    prop.get("description").is_some(),
                    "{tag}.{name} has no description"
                );
            }
        }
        let defs = schema["$defs"].as_object().unwrap();
        for def in ["TextFormat", "ParagraphFormat", "CellFormat", "NumberLevel"] {
            for (name, prop) in defs[def]["properties"].as_object().unwrap() {
                assert!(
                    prop.get("description").is_some(),
                    "{def}.{name} has no description"
                );
            }
            assert_eq!(
                defs[def]["additionalProperties"],
                serde_json::json!(false),
                "{def}"
            );
        }
        assert!(
            defs["ChartType"]["enum"]
                .as_array()
                .is_some_and(|e| e.len() >= 12),
            "chart types are listed"
        );
    }

    #[test]
    fn paragraph_targets_refuse_zero_and_backwards_ranges_before_the_document() {
        let zero = Target::Paragraphs { from: 0, to: 2 };
        assert!(zero.validate().unwrap_err().contains("numbered from 1"));
        let back = Target::Paragraphs { from: 5, to: 3 };
        assert!(back.validate().unwrap_err().contains("must not be before"));
        assert!(Target::Paragraphs { from: 3, to: 3 }.validate().is_ok());
        let op = op(serde_json::json!({
            "op": "format_text", "target": { "target": "paragraphs", "from": 0, "to": 0 }, "format": { "bold": true }
        }));
        assert!(op.validate().is_err());
    }

    #[test]
    fn old_break_and_header_footer_calls_still_parse_and_new_kinds_too() {
        let b = op(serde_json::json!({
            "op": "insert_break", "target": { "target": "document" }, "kind": "section"
        }));
        assert!(matches!(
            b,
            EditOp::InsertBreak {
                kind: BreakKind::Section,
                at: None,
                ..
            }
        ));
        for (raw, want) in [
            ("next_page", BreakKind::Section),
            ("odd page", BreakKind::OddPage),
            ("continuous", BreakKind::Continuous),
            ("even_page", BreakKind::EvenPage),
        ] {
            assert_eq!(BreakKind::parse(raw), Ok(want), "{raw}");
        }
        assert!(BreakKind::OddPage.is_section() && !BreakKind::Page.is_section());
        let replace = op(serde_json::json!({
            "op": "insert_break", "target": { "target": "document" }, "kind": "page", "at": "replace"
        }));
        assert!(replace.validate().is_err());
        let hf = op(serde_json::json!({
            "op": "header_footer", "footer": "第 {page} 页 共 {pages} 页", "section": 3,
            "which": "first_page", "link_to_previous": false
        }));
        assert_eq!(hf.validate(), Ok(()));
        // Old text with a brace word is not an error: it is written as it is (the driver warns).
        let old = op(serde_json::json!({ "op": "header_footer", "footer": "{Confidential} 2025" }));
        assert_eq!(old.validate(), Ok(()));
    }

    #[test]
    fn long_document_operations_check_their_arguments() {
        let ok = [
            serde_json::json!({ "op": "define_style", "name": "Heading 1", "font": { "east_asian_font": "黑体", "size_name": "三号" }, "paragraph": { "alignment": "center", "page_break_before": true } }),
            serde_json::json!({ "op": "heading_numbering", "preset": "chapter" }),
            serde_json::json!({ "op": "heading_numbering", "levels": [{ "format": "第%1章", "numerals": "chinese" }, { "format": "%1.%2", "numerals": "legal" }] }),
            serde_json::json!({ "op": "section_setup", "section": 2, "page_number_style": "roman", "page_number_start": 1 }),
            serde_json::json!({ "op": "insert_caption", "target": { "target": "paragraphs", "from": 4, "to": 4 }, "label": "图", "text": "系统结构" }),
            serde_json::json!({ "op": "insert_cross_reference", "target": { "target": "find", "text": "如" }, "bookmark": "fig_1", "show": "text" }),
            serde_json::json!({ "op": "insert_cross_reference", "target": { "target": "document" }, "bookmark": "_Toc123" }),
            serde_json::json!({ "op": "bookmark", "target": { "target": "paragraphs", "from": 9, "to": 9 }, "name": "结论" }),
            serde_json::json!({ "op": "hyperlink", "target": { "target": "find", "text": "官网" }, "url": "https://example.com" }),
            serde_json::json!({ "op": "insert_note", "target": { "target": "find", "text": "龙山文化" }, "text": "见《考古》1990 年第 3 期。" }),
            serde_json::json!({ "op": "update_fields" }),
            serde_json::json!({ "op": "insert_toc", "target": { "target": "paragraphs", "from": 3, "to": 3 }, "title": "目录", "leader": "dots", "figures": "图" }),
        ];
        for raw in ok {
            let parsed = op(raw.clone());
            assert_eq!(parsed.validate(), Ok(()), "{raw}");
            let again: EditOp = serde_json::from_str(&serde_json::to_string(&parsed).unwrap()).unwrap();
            assert_eq!(again, parsed, "round trip {raw}");
        }
        let refused = [
            (serde_json::json!({ "op": "heading_numbering" }), "give a preset"),
            (
                serde_json::json!({ "op": "heading_numbering", "preset": "chapter", "levels": [{ "format": "%1" }] }),
                "not both",
            ),
            (
                serde_json::json!({ "op": "heading_numbering", "levels": [{ "format": "%1" }, { "format": "%1" }] }),
                "lacks %2",
            ),
            (
                serde_json::json!({ "op": "section_setup", "section": 1 }),
                "changes nothing",
            ),
            (
                serde_json::json!({ "op": "section_setup", "paper": "a4", "size_cm": [18.5, 26] }),
                "not both",
            ),
            (
                serde_json::json!({ "op": "section_setup", "size_cm": [0.2, 26] }),
                "1-55.8",
            ),
            (
                serde_json::json!({ "op": "section_setup", "columns": 20 }),
                "1-12",
            ),
            (
                serde_json::json!({ "op": "insert_caption", "target": { "target": "document" }, "label": "My Figure" }),
                "without spaces",
            ),
            (
                serde_json::json!({ "op": "bookmark", "target": { "target": "document" }, "name": "1x" }),
                "starting with a letter",
            ),
            (
                serde_json::json!({ "op": "hyperlink", "target": { "target": "document" }, "url": "file:///c:/x" }),
                "http",
            ),
            (
                serde_json::json!({ "op": "hyperlink", "target": { "target": "document" } }),
                "one of them",
            ),
            (
                serde_json::json!({ "op": "insert_note", "target": { "target": "document" }, "text": " " }),
                "empty",
            ),
            (
                serde_json::json!({ "op": "define_style", "name": "x", "font": { "highlight": "yellow" } }),
                "highlight",
            ),
            (
                serde_json::json!({ "op": "define_style", "name": "x", "kind": "character", "paragraph": { "alignment": "center" } }),
                "character style",
            ),
            (
                serde_json::json!({ "op": "insert_toc", "target": { "target": "document" }, "figures": "a b" }),
                "without spaces",
            ),
        ];
        for (raw, why) in refused {
            let e = op(raw.clone()).validate().unwrap_err();
            assert!(e.contains(why), "{raw}: {e}");
        }
        assert!(
            serde_json::from_value::<EditOp>(serde_json::json!({ "op": "update_fields", "all": true }))
                .is_err(),
            "unknown fields of an empty operation are refused"
        );
    }

    #[test]
    fn outline_levels_are_one_to_ten() {
        let p = ParagraphFormat {
            outline_level: Some(11),
            ..ParagraphFormat::default()
        };
        assert!(p.validate().unwrap_err().contains("1-9"));
        let p = ParagraphFormat {
            outline_level: Some(10),
            ..ParagraphFormat::default()
        };
        assert_eq!(p.validate(), Ok(()));
        assert_eq!(p.given(), vec!["outline_level"]);
    }
}
