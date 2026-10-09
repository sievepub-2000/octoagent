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
use crate::vocab::{Aggregate, AnimEffect, AnimTrigger, ChartType, LegendPosition, TransitionEffect};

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
    /// The `occurrence`-th match of `text` in the body.
    ///
    /// Word. Short form of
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
    /// previous one). Example (2nd "重要" in paragraph 3):
    /// {"target":"text","in":{"target":"paragraphs","from":3,"to":3},"find":{"text":"重要","occurrence":2}}
    Text {
        /// The container: document, selection, paragraphs, range, shape or slide.
        #[serde(rename = "in")]
        within: Box<Target>,
        /// Table cell [row, column], both 1-based (a table shape in PowerPoint, a table in Word).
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

    /// Check what can be checked without the document (a text target's numbers and search).
    pub fn validate(&self) -> Result<(), String> {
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

/// A shape: its 1-based position on the slide or its name ("Title 1").
///
/// The position is the one `document.read` lists the slide's shapes in; names such as
/// "Rectangle 5" are PowerPoint's own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ShapeRef {
    /// 1-based position.
    Index(u32),
    /// Shape name.
    Name(String),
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
    /// Sets the Latin and the East Asian font alike, e.g. "微软雅黑" or "Times New Roman".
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
        Ok(())
    }
}

/// Excel cell formatting; only the fields given change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CellFormat {
    /// Excel number format code, e.g. "0.00", "#,##0", "0%", "yyyy-mm-dd", "@" (text).
    pub number_format: Option<String>,
    /// Font of the cells' text.
    ///
    /// Excel sets font, size, bold, italic, underline and color.
    pub text: Option<TextFormat>,
    /// Background fill of the cells.
    pub fill: Option<Color>,
    /// Border on every edge of every cell (none removes them).
    pub border: Option<BorderWeight>,
    /// Horizontal alignment: left, center, right, justify or distribute.
    pub h_align: Option<Alignment>,
    /// Wrap long text inside the cells.
    pub wrap: Option<bool>,
    /// Column width in characters of the standard font (Excel's own unit), 0-255.
    #[schemars(range(min = 0, max = 255))]
    pub column_width: Option<f32>,
    /// Fit the columns to their contents (applied after column_width).
    pub autofit: Option<bool>,
}

/// One edit primitive.
///
/// Programs: Word, Excel, PowerPoint as noted; an operation a program does not have is refused
/// before anything changes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditOp {
    // ---- text (Word / PowerPoint shape / Excel cell text) ----
    /// Write text; "\n" starts a paragraph; Word: "# "/"## "/"### " lines become headings.
    ///
    /// Honours the request's WriteMode (typed/instant). Word, no `style` given: lines starting
    /// with "# ", "## ", "### " become Heading 1/2/3 (markers removed), **bold** becomes bold, the
    /// rest is body text — a whole structured document can be written in one call. With `style`,
    /// every written paragraph gets that style. Excel: writes into the target cell(s); PowerPoint:
    /// into the target shape.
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
    },
    /// A page, section (new page) or column break at the end of the target.
    ///
    /// Word.
    InsertBreak {
        /// Where.
        target: Target,
        /// page, section or column.
        kind: BreakKind,
    },
    /// Header and footer text, optionally page (slide) numbers.
    ///
    /// Word: every section. PowerPoint: the footer and slide numbers; a header goes on the notes
    /// pages.
    HeaderFooter {
        /// Header text.
        header: Option<String>,
        /// Footer text.
        footer: Option<String>,
        /// Add page (slide) numbers: centred in the Word footer. Default false.
        #[serde(default)]
        page_numbers: bool,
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
    },
    /// Table of contents from the headings, before `target` (an existing one is updated).
    ///
    /// Word. In its own paragraph *before* `target` — normally the first paragraph after the
    /// document title. If the document already has one it is updated instead, so asking twice
    /// never produces two.
    InsertToc {
        /// The paragraph the table of contents goes before.
        target: Target,
        /// Heading levels listed, 1-9 (default 3).
        #[serde(default = "three")]
        #[schemars(range(min = 1, max = 9))]
        levels: u8,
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
    /// Set a formula in `address`, optionally filled down/right to `fill_to`.
    ///
    /// Excel.
    SetFormula {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// Cell (or block) receiving the formula, e.g. "D2".
        address: String,
        /// Formula in English function names with a leading "=", e.g. "=SUM(B2:C2)".
        formula: String,
        /// Fill the formula over this block, references adjusting, e.g. "D2:D20".
        fill_to: Option<String>,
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
    /// Sort the rows of a range by one column.
    ///
    /// Excel.
    Sort {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// The whole block to sort, header included, e.g. "A1:D20".
        address: String,
        /// Sort key: column number inside the range, 1 = its first column.
        #[schemars(range(min = 1))]
        key_column: u32,
        /// Largest first. Default false (ascending).
        #[serde(default)]
        descending: bool,
        /// The first row is a header and stays on top. Default true.
        #[serde(default = "yes")]
        has_header: bool,
    },
    /// Switch the filter arrows of a range on or off.
    ///
    /// Excel.
    AutoFilter {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// The table range, header row first.
        address: String,
        /// true = show the filter arrows (default), false = remove them.
        #[serde(default = "yes")]
        on: bool,
    },
    /// Highlight cells that meet a rule (light red fill, dark red text).
    ///
    /// Excel.
    ConditionalFormat {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// Cells the rule applies to.
        address: String,
        /// A comparison (">100", "<=0", "=失败") or a formula ("=AND($B2>0,$C2<1)").
        ///
        /// A formula starts with "=" and refers to the top-left cell of `address`.
        rule: String,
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
    /// Chart from `source` (header row and first column become the labels).
    ///
    /// Excel. Example: {"op":"create_chart","source":"A1:B7","chart_type":"pie","title":"占比"}
    CreateChart {
        /// Sheet name; the active sheet when left out.
        sheet: Option<String>,
        /// Data block, e.g. "A1:C13".
        source: String,
        /// Chart type.
        chart_type: ChartType,
        /// Chart title.
        title: Option<String>,
        /// Cell the chart's top-left corner sits on, e.g. "E2".
        anchor: Option<String>,
    },
    /// Format an existing chart; only the fields given change.
    ///
    /// Excel. The chart by its 1-based index on the sheet or by its shape name; everything not
    /// given is left as it is.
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
    },
    /// Pivot table at A3 of `dest_sheet` (an existing sheet: add_sheet first).
    ///
    /// Excel.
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
        /// Header names summarised as value fields (at least one).
        values: Vec<String>,
        /// How the values are summarised (default sum).
        #[serde(default = "sum")]
        aggregate: Aggregate,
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
    },
    /// Draw a shape; pt from the slide's top-left.
    ///
    /// PowerPoint.
    AddShape {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// rectangle, rounded_rectangle, oval, diamond, triangle, arrow, star, line …
        ///
        /// Shapes: rectangle, rounded_rectangle, oval (circle), diamond, triangle, right_triangle,
        /// parallelogram, trapezoid, pentagon, hexagon, octagon, cross, cylinder, cube, arrow,
        /// left_arrow, up_arrow, down_arrow, left_right_arrow, chevron, star, flowchart_process,
        /// flowchart_decision, line (the box's diagonal).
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
    /// Apply a theme or template file and/or one font to the whole deck.
    ///
    /// PowerPoint.
    ApplyDesign {
        /// Absolute path of a .thmx theme or .potx template.
        theme_path: Option<String>,
        /// Font for every text style and every shape.
        font: Option<String>,
    },
    /// Animate a shape (entrance effect) when the slide is shown.
    ///
    /// PowerPoint. Example: {"op":"add_animation","slide":2,"shape":"Title 1","effect":"fly_in","trigger":"after_previous"}
    AddAnimation {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// The shape: 1-based position or name.
        shape: ShapeRef,
        /// Entrance effect.
        effect: AnimEffect,
        /// When it starts (default on_click).
        trigger: Option<AnimTrigger>,
        /// Delay before it starts, seconds, 0-60.
        delay_s: Option<f32>,
        /// How long it runs, seconds, more than 0 and at most 60.
        duration_s: Option<f32>,
    },
    /// Remove every animation of a slide (or of one shape).
    ///
    /// PowerPoint.
    ClearAnimations {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
        /// Only this shape's animations.
        shape: Option<ShapeRef>,
    },
    /// Slide transition.
    ///
    /// PowerPoint.
    SetTransition {
        /// Slide number, 1-based.
        #[schemars(range(min = 1))]
        slide: u32,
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
    /// Trust Center; the document must be saved as a macro-enabled file (.docm / .xlsm / .pptm).
    AddMacroModule {
        /// Module name.
        module: String,
        /// Full VBA source.
        code: String,
    },
}

/// Word break kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BreakKind {
    /// Page break.
    Page,
    /// Section break that starts a new page.
    Section,
    /// Column break.
    Column,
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
            | Self::Comment { target, .. } => Some(target),
            _ => None,
        }
    }

    /// Every character format the operation carries (format_text, write_text's and
    /// add_text_box's format, format_cells' text).
    pub fn text_formats(&self) -> Vec<&TextFormat> {
        match self {
            Self::FormatText { format, .. } => vec![format],
            Self::WriteText { format, .. } | Self::AddTextBox { format, .. } => format.iter().collect(),
            Self::FormatCells { format, .. } => format.text.iter().collect(),
            _ => Vec::new(),
        }
    }

    /// The paragraph format the operation carries.
    pub fn paragraph_format(&self) -> Option<&ParagraphFormat> {
        match self {
            Self::FormatParagraph { format, .. } => Some(format),
            _ => None,
        }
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
        match self {
            Self::InsertToc { levels, .. } if !(1..=9).contains(levels) => {
                Err(format!("insert_toc levels {levels} is out of range: 1-9"))
            }
            Self::Sort { key_column: 0, .. } => {
                Err("sort key_column 0: columns count from 1 (1 = the range's first column)".into())
            }
            Self::FormatCells { format, .. } => match format.column_width {
                Some(w) if !(0.0..=255.0).contains(&w) => Err(format!(
                    "format_cells column_width {w} is out of range: 0-255 characters"
                )),
                _ => Ok(()),
            },
            Self::FindReplace { find, .. } if find.is_empty() => {
                Err("find_replace find is empty; give the text to find".into())
            }
            _ => Ok(()),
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
                code: "Sub X(): End Sub".into()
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
        assert_eq!(variants.len(), 42);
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
        for def in ["TextFormat", "ParagraphFormat", "CellFormat"] {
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
}
