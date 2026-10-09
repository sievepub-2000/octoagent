//! Word long documents (S1): styles, heading numbering, sections with their page setup, headers,
//! footers and page numbers, captions, bookmarks, cross-references, links, notes, field updates,
//! and the `layout` and `styles` reads that check them.
//!
//! Everything a document keeps stays in the document: numbering is a list template of the
//! document (`Document.ListTemplates.Add`), never Word's galleries; captions are typed SEQ fields,
//! never `Application.CaptionLabels` — both of those would change the user's Word for every other
//! document. Field codes are built here from a fixed set (PAGE, NUMPAGES, SECTION, SECTIONPAGES,
//! STYLEREF, SEQ, REF, PAGEREF), never taken from the model.
//!
//! Enumeration values were read from Word 2021's type library (`office.describe enum:…`,
//! 2026-10-09) and the numbering styles checked by their `ListString` in a hidden instance.

use oa_office::vocab::{
    CaptionPosition, HeaderFooterKind, Numerals, PageNumberStyle, RefShow, SectionStart, StyleKind,
    TabLeader, VerticalAlign,
};
use oa_office::wordkit::{self, FieldToken, LevelSpec, Piece};
use oa_office::{Change, ChangeAction, OfficeError, Orientation, ParagraphFormat, TextFormat};
use serde_json::{Value, json};

use crate::dispatch::{Arg, Dispatch};
use crate::session::Session;
use crate::word_format;

/// `wdFieldEmpty`: a field whose code is given as text.
const WD_FIELD_EMPTY: i32 = -1;
/// `wdStyleCaption`.
const WD_STYLE_CAPTION: i32 = -35;
/// `wdStyleNormal`.
const WD_STYLE_NORMAL: i32 = -1;
/// `wdCharacter` (`WdUnits`).
const WD_CHARACTER: i32 = 1;
/// `Range.Information(wdWithInTable)`.
const WD_WITHIN_TABLE: i32 = 12;
/// `WdCollapseDirection`.
const WD_COLLAPSE_START: i32 = 1;
const WD_COLLAPSE_END: i32 = 0;
/// Centimetres to points.
pub(crate) const POINTS_PER_CM: f64 = 28.346_456_692_913_385;
/// Main text story, and the last `WdStoryType` (Word 2013+: 17).
const STORY_TYPES: std::ops::RangeInclusive<i32> = 1..=17;
/// Most fields one update visits.
const MAX_FIELDS: usize = 5_000;
/// Field types refreshed by `update_fields` and before a save: numbers, references and tables
/// of contents. Fields that ask the user (ASK, FILLIN) or reach outside the document are never
/// updated by the agent.
const SAFE_FIELDS: &[i64] = &[
    3,  // REF
    5,  // FOOTNOTEREF
    10, // STYLEREF
    12, // SEQ
    13, // TOC
    26, // NUMPAGES
    33, // PAGE
    37, // PAGEREF
    65, // SECTION
    66, // SECTIONPAGES
    72, // NOTEREF
];
/// `wdFieldTOC`: tables of contents and of figures, updated after everything they list.
const WD_FIELD_TOC: i64 = 13;
/// Main-text length (positions) above which a save does not refresh fields itself: an update of
/// a few hundred pages can take longer than the hang detector waits.
pub(crate) const LONG_DOCUMENT: i64 = 400_000;

/// `Collection.Item(i)` as an object.
pub(crate) fn item(collection: &Dispatch, i: i64) -> Result<Dispatch, OfficeError> {
    collection
        .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
        .object("Item")
}

/// `Styles.Item(id)` of a built-in style (`WdBuiltinStyle`).
pub(crate) fn builtin(doc: &Dispatch, id: i32) -> Result<Dispatch, OfficeError> {
    doc.obj("Styles")?.call("Item", &[Arg::I32(id)])?.object("Item")
}

/// The style a name stands for: a built-in style by its English or Chinese name, otherwise the
/// document's style of that (local) name.
pub(crate) fn find_style(doc: &Dispatch, name: &str) -> Option<Dispatch> {
    if let Some(id) = crate::word_edit::builtin_style_id(name) {
        return builtin(doc, id).ok();
    }
    doc.obj("Styles")
        .ok()?
        .call("Item", &[Arg::Str(name)])
        .ok()?
        .object("Item")
        .ok()
}

/// A style's local name.
fn local_name(style: &Dispatch) -> String {
    style.string("NameLocal").unwrap_or_default()
}

/// A style that must exist, or the refusal naming it.
fn style_named(doc: &Dispatch, name: &str, what: &str) -> Result<Dispatch, OfficeError> {
    find_style(doc, name).ok_or_else(|| {
        OfficeError::InvalidArgument(format!(
            "{what}: there is no style “{name}” in this document (define_style creates one)"
        ))
    })
}

// ---------------------------------------------------------------------------
// Styles
// ---------------------------------------------------------------------------

/// `define_style`: change a style or create it, then set its base, next style and formats.
pub(crate) fn define_style(
    s: &Session,
    name: &str,
    kind: Option<StyleKind>,
    based_on: Option<&str>,
    next: Option<&str>,
    font: Option<&TextFormat>,
    paragraph: Option<&ParagraphFormat>,
) -> Result<Change, OfficeError> {
    let doc = &s.document;
    // Check everything that can fail before the style changes.
    let base = based_on.map(|b| style_named(doc, b, "based_on")).transpose()?;
    let following = next.map(|n| style_named(doc, n, "next")).transpose()?;
    if let Some(f) = font {
        word_format::check_word_text(f)?;
    }
    if let Some(p) = paragraph {
        oa_office::format_caps::check_paragraph(p, &oa_office::format_caps::WORD)?;
    }
    let existing = find_style(doc, name);
    // The refusals that depend on the kind of style come before anything is created or changed.
    let paragraph_kind = match &existing {
        Some(style) => style.int("Type").unwrap_or(1) == 1,
        None => !matches!(kind, Some(StyleKind::Character)),
    };
    if !paragraph_kind && following.is_some() {
        return Err(OfficeError::InvalidArgument(format!(
            "“{name}” is a character style; it has no next paragraph style"
        )));
    }
    if !paragraph_kind && paragraph.is_some() {
        return Err(OfficeError::InvalidArgument(format!(
            "“{name}” is a character style; it has no paragraph formatting"
        )));
    }
    // A relative size of an existing style is worked out (and checked) before its first change.
    let early_size = match (&existing, font) {
        (Some(style), Some(f)) => Some(word_format::style_size(&style.obj("Font")?, f)?),
        _ => None,
    };
    let (style, created) = match existing {
        Some(style) => (style, false),
        None => {
            let code = if paragraph_kind { 1 } else { 2 };
            let style = doc
                .obj("Styles")?
                .call("Add", &[Arg::Str(name), Arg::I32(code)])?
                .object("Add")?;
            (style, true)
        }
    };
    let paragraph_style = paragraph_kind;
    if created && paragraph_style && base.is_none() {
        let normal = local_name(&builtin(doc, WD_STYLE_NORMAL)?);
        style.put("BaseStyle", Arg::Str(&normal))?;
    }
    if let Some(base) = &base {
        style.put("BaseStyle", Arg::Str(&local_name(base)))?;
    }
    if let Some(following) = &following {
        style.put("NextParagraphStyle", Arg::Str(&local_name(following)))?;
    }
    if let Some(f) = font {
        let font_obj = style.obj("Font")?;
        let size = match early_size {
            Some(size) => size,
            None => word_format::style_size(&font_obj, f)?,
        };
        word_format::apply_font(&font_obj, f, size)?;
    }
    if let Some(p) = paragraph {
        word_format::apply_paragraph(&style.obj("ParagraphFormat")?, p)?;
    }
    if paragraph_style {
        // Typing over a styled paragraph must not redefine the style for the whole document.
        let _ = style.put("AutomaticallyUpdate", Arg::Bool(false));
    }
    if created {
        let _ = style.put("QuickStyle", Arg::Bool(true));
    }
    Ok(Change {
        action: if created {
            ChangeAction::Created
        } else {
            ChangeAction::Modified
        },
        reference: json!({ "style": local_name(&style) }),
        detail: None,
    })
}

// ---------------------------------------------------------------------------
// Heading numbering
// ---------------------------------------------------------------------------

/// `WdListNumberStyle` of a numeral kind (checked by `ListString` on Word 2021: 37 gives 第一章,
/// 38 第壹章, 18 第①章, 22 第01章, 253 "1.1" under 第一章).
pub(crate) fn numerals_code(n: Numerals) -> i32 {
    match n {
        Numerals::Arabic => 0,
        Numerals::UpperRoman => 1,
        Numerals::Roman => 2,
        Numerals::UpperLetter => 3,
        Numerals::Letter => 4,
        Numerals::Circled => 18,
        Numerals::ZeroPadded => 22,
        Numerals::Chinese => 37,
        Numerals::ChineseUpper => 38,
        Numerals::Legal => 253,
    }
}

/// `WdTrailingCharacter` after a number: none after a format that ends in punctuation
/// ("一、", "（一）", "1."), a space otherwise ("第1章 绪论").
pub(crate) fn trailing_code(format: &str) -> i32 {
    match format.chars().last() {
        Some('、' | '，' | '.' | '．' | ')' | '）' | '：' | ':') => 2,
        _ => 1,
    }
}

/// Unlink every heading style from the list template it is linked to.
fn unlink_headings(doc: &Dispatch) -> Result<(), OfficeError> {
    for level in 1..=9i32 {
        let style = builtin(doc, -1 - level)?;
        let name = local_name(&style);
        let Ok(template) = style.obj("ListTemplate") else {
            continue;
        };
        let Ok(levels) = template.obj("ListLevels") else {
            continue;
        };
        for i in 1..=levels.int("Count").unwrap_or(0) {
            if let Ok(lv) = item(&levels, i)
                && lv.string("LinkedStyle").unwrap_or_default() == name
            {
                lv.put("LinkedStyle", Arg::Str(""))?;
            }
        }
    }
    Ok(())
}

/// Remove the numbers of the paragraphs with an outline level in `levels`.
fn remove_numbers_of_headings(
    doc: &Dispatch,
    levels: std::ops::RangeInclusive<i64>,
) -> Result<(), OfficeError> {
    let paragraphs = doc.obj("Paragraphs")?;
    for i in 1..=paragraphs.int("Count")? {
        let p = item(&paragraphs, i)?;
        let level = p.int("OutlineLevel").unwrap_or(10);
        if levels.contains(&level) {
            let list = p.obj("Range")?.obj("ListFormat")?;
            if list.int("ListType").unwrap_or(0) != 0 {
                list.call("RemoveNumbers", &[])?;
            }
        }
    }
    Ok(())
}

/// `heading_numbering`: a document list template whose levels are linked to Heading 1..n, or no
/// numbering at all.
pub(crate) fn heading_numbering(s: &Session, levels: &[LevelSpec]) -> Result<Change, OfficeError> {
    let doc = &s.document;
    unlink_headings(doc)?;
    if levels.is_empty() {
        remove_numbers_of_headings(doc, 1..=9)?;
        return Ok(Change {
            action: ChangeAction::Modified,
            reference: json!({ "styles": "Heading 1-9" }),
            detail: Some("numbering removed".into()),
        });
    }
    let template = doc
        .obj("ListTemplates")?
        .call("Add", &[Arg::Bool(true)])?
        .object("Add")?;
    let list_levels = template.obj("ListLevels")?;
    let mut names = Vec::new();
    for (i, spec) in levels.iter().enumerate() {
        let n = i64::try_from(i + 1).unwrap_or(1);
        let lv = item(&list_levels, n)?;
        lv.put("NumberFormat", Arg::Str(&spec.format))?;
        lv.put("NumberStyle", Arg::I32(numerals_code(spec.numerals)))?;
        lv.put("TrailingCharacter", Arg::I32(trailing_code(&spec.format)))?;
        lv.put("Alignment", Arg::I32(0))?;
        lv.put("NumberPosition", Arg::F64(0.0))?;
        lv.put("TextPosition", Arg::F64(0.0))?;
        lv.put("StartAt", Arg::I32(1))?;
        let style = builtin(doc, -1 - i32::try_from(n).unwrap_or(1))?;
        let name = local_name(&style);
        // Linking the level to the style numbers every paragraph of that style as one list
        // (measured: `Style.LinkToListTemplate` per style made each style a list of its own, so
        // 1.3 followed 第2章).
        lv.put("LinkedStyle", Arg::Str(&name))?;
        names.push(name);
    }
    // Deeper headings the new scheme does not number lose an old number.
    let deepest = i64::try_from(levels.len()).unwrap_or(9);
    if deepest < 9 {
        remove_numbers_of_headings(doc, deepest + 1..=9)?;
    }
    Ok(Change {
        action: ChangeAction::Modified,
        reference: json!({ "styles": names }),
        detail: Some(format!("levels 1-{}", levels.len())),
    })
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

/// The sections an operation names (`None`: all), refusing a number past the end.
pub(crate) fn sections_of(doc: &Dispatch, section: Option<u32>) -> Result<Vec<(i64, Dispatch)>, OfficeError> {
    let sections = doc.obj("Sections")?;
    let count = sections.int("Count")?;
    let numbers: Vec<i64> = match section {
        Some(n) if i64::from(n) > count || n == 0 => {
            return Err(OfficeError::InvalidArgument(format!(
                "section {n}: the document has {count} section{} (read layout lists them)",
                if count == 1 { "" } else { "s" }
            )));
        }
        Some(n) => vec![i64::from(n)],
        None => (1..=count).collect(),
    };
    numbers
        .into_iter()
        .map(|n| item(&sections, n).map(|s| (n, s)))
        .collect()
}

/// `WdPaperSize` of a paper name, or its size in cm when Word has no constant for it.
#[derive(Debug)]
pub(crate) enum Paper {
    Code(i32),
    Cm(f64, f64),
}

/// The paper names Word's page and section setup take.
pub(crate) const WORD_PAPERS: &str = "a3, a4, a5, b5, 16k, 32k, letter or legal";

/// A paper name, or the refusal listing them.
pub(crate) fn paper_of(paper: &str) -> Result<Paper, OfficeError> {
    Ok(match oa_office::values::normalize_name(paper).as_str() {
        "letter" => Paper::Code(2),
        "legal" => Paper::Code(4),
        "a3" => Paper::Code(6),
        "a4" => Paper::Code(7),
        "a5" => Paper::Code(9),
        "b5" => Paper::Code(11),
        "16k" | "16开" => Paper::Cm(18.4, 26.0),
        "32k" | "32开" => Paper::Cm(13.0, 18.4),
        _ => {
            return Err(OfficeError::InvalidArgument(format!(
                "“{paper}” is not a paper size Word's page setup takes; use {WORD_PAPERS}, or size_cm"
            )));
        }
    })
}

/// `WdSectionStart` of a section start.
pub(crate) fn section_start_code(start: SectionStart) -> i32 {
    match start {
        SectionStart::Continuous => 0,
        SectionStart::NewPage => 2,
        SectionStart::EvenPage => 3,
        SectionStart::OddPage => 4,
    }
}

/// `WdPageNumberStyle` of a page number style.
pub(crate) fn page_number_code(style: PageNumberStyle) -> i32 {
    match style {
        PageNumberStyle::Arabic => 0,
        PageNumberStyle::UpperRoman => 1,
        PageNumberStyle::Roman => 2,
        PageNumberStyle::UpperLetter => 3,
        PageNumberStyle::Letter => 4,
        PageNumberStyle::Chinese => 37,
        PageNumberStyle::Dash => 57,
    }
}

/// `WdVerticalAlignment`.
fn vertical_code(v: VerticalAlign) -> i32 {
    match v {
        VerticalAlign::Top => 0,
        VerticalAlign::Center => 1,
        VerticalAlign::Justify => 2,
        VerticalAlign::Bottom => 3,
    }
}

/// The settings of a `section_setup` operation.
pub(crate) struct SectionSettings<'a> {
    pub(crate) section: Option<u32>,
    pub(crate) start: Option<SectionStart>,
    pub(crate) orientation: Option<Orientation>,
    pub(crate) paper: Option<&'a str>,
    pub(crate) size_cm: Option<[f32; 2]>,
    pub(crate) margins_cm: Option<[f32; 4]>,
    pub(crate) gutter_cm: Option<f32>,
    pub(crate) mirror_margins: Option<bool>,
    pub(crate) columns: Option<u8>,
    pub(crate) vertical_align: Option<VerticalAlign>,
    pub(crate) different_first_page: Option<bool>,
    pub(crate) odd_even_pages: Option<bool>,
    pub(crate) page_number_style: Option<PageNumberStyle>,
    pub(crate) page_number_start: Option<u32>,
}

fn cm(v: f32) -> Arg<'static> {
    Arg::F64(f64::from(v) * POINTS_PER_CM)
}

/// `section_setup`.
pub(crate) fn section_setup(s: &Session, set: &SectionSettings<'_>) -> Result<Change, OfficeError> {
    let doc = &s.document;
    let paper = set.paper.map(paper_of).transpose()?;
    let sections = sections_of(doc, set.section)?;
    if let Some(on) = set.odd_even_pages {
        doc.obj("PageSetup")?
            .put("OddAndEvenPagesHeaderFooter", Arg::I32(if on { -1 } else { 0 }))?;
    }
    for (_, section) in &sections {
        let ps = section.obj("PageSetup")?;
        if let Some(start) = set.start {
            ps.put("SectionStart", Arg::I32(section_start_code(start)))?;
        }
        match &paper {
            Some(Paper::Code(code)) => ps.put("PaperSize", Arg::I32(*code))?,
            Some(Paper::Cm(w, h)) => {
                ps.put("PageWidth", Arg::F64(w * POINTS_PER_CM))?;
                ps.put("PageHeight", Arg::F64(h * POINTS_PER_CM))?;
            }
            None => {}
        }
        if let Some(orientation) = set.orientation {
            let code = match orientation {
                Orientation::Portrait => 0,
                Orientation::Landscape => 1,
            };
            ps.put("Orientation", Arg::I32(code))?;
        }
        if let Some([w, h]) = set.size_cm {
            ps.put("PageWidth", cm(w))?;
            ps.put("PageHeight", cm(h))?;
        }
        if let Some([top, right, bottom, left]) = set.margins_cm {
            ps.put("TopMargin", cm(top))?;
            ps.put("RightMargin", cm(right))?;
            ps.put("BottomMargin", cm(bottom))?;
            ps.put("LeftMargin", cm(left))?;
        }
        if let Some(g) = set.gutter_cm {
            ps.put("Gutter", cm(g))?;
        }
        if let Some(on) = set.mirror_margins {
            ps.put("MirrorMargins", Arg::I32(if on { -1 } else { 0 }))?;
        }
        if let Some(n) = set.columns {
            ps.obj("TextColumns")?
                .call("SetCount", &[Arg::I32(i32::from(n))])?;
        }
        if let Some(v) = set.vertical_align {
            ps.put("VerticalAlignment", Arg::I32(vertical_code(v)))?;
        }
        if let Some(on) = set.different_first_page {
            ps.put(
                "DifferentFirstPageHeaderFooter",
                Arg::I32(if on { -1 } else { 0 }),
            )?;
        }
        if set.page_number_style.is_some() || set.page_number_start.is_some() {
            // Page-number settings belong to the section; any of its headers/footers carries them.
            let numbers = item(&section.obj("Footers")?, 1)?.obj("PageNumbers")?;
            if let Some(style) = set.page_number_style {
                numbers.put("NumberStyle", Arg::I32(page_number_code(style)))?;
            }
            if let Some(start) = set.page_number_start {
                numbers.put("RestartNumberingAtSection", Arg::Bool(true))?;
                numbers.put("StartingNumber", Arg::I32(i32::try_from(start).unwrap_or(1)))?;
            }
        }
    }
    let reference = match set.section {
        Some(n) => json!({ "section": n }),
        None => json!({ "sections": "all" }),
    };
    Ok(Change {
        action: ChangeAction::Modified,
        reference,
        detail: None,
    })
}

// ---------------------------------------------------------------------------
// Headers and footers
// ---------------------------------------------------------------------------

/// `WdHeaderFooterIndex`.
fn header_footer_index(which: HeaderFooterKind) -> i32 {
    match which {
        HeaderFooterKind::Primary => 1,
        HeaderFooterKind::FirstPage => 2,
        HeaderFooterKind::EvenPages => 3,
    }
}

/// A private-use character standing for a field while the text is written.
const MARK: char = '\u{E000}';

/// Write `pieces` into a story `range` (a header or footer, a caption paragraph): the literal text
/// first with a placeholder per field, then each placeholder replaced by its field, last first so
/// the earlier positions hold. Returns the fields, in text order.
pub(crate) fn write_pieces(
    doc: &Dispatch,
    range: &Dispatch,
    pieces: &[Piece],
    codes: &dyn Fn(FieldToken) -> String,
) -> Result<Vec<Dispatch>, OfficeError> {
    let mut text = String::new();
    let mut fields = Vec::new();
    for piece in pieces {
        match piece {
            Piece::Text(t) => text.push_str(t),
            Piece::Field(token) => {
                fields.push((utf16_len(&text), codes(*token)));
                text.push(MARK);
            }
        }
    }
    let start = range.int("Start")?;
    range.put("Text", Arg::Str(&text))?;
    let mut added = Vec::new();
    for (offset, code) in fields.iter().rev() {
        let mark = range.obj("Duplicate")?;
        let at = start + *offset;
        mark.call(
            "SetRange",
            &[
                Arg::I32(i32::try_from(at).unwrap_or(0)),
                Arg::I32(i32::try_from(at + 1).unwrap_or(0)),
            ],
        )?;
        let field = add_field(doc, &mark, code)?;
        added.push(field);
    }
    added.reverse();
    Ok(added)
}

/// `Fields.Add(range, wdFieldEmpty, code, PreserveFormatting:=False)`: the field replaces `range`
/// (or goes in at it when it is collapsed).
pub(crate) fn add_field(doc: &Dispatch, range: &Dispatch, code: &str) -> Result<Dispatch, OfficeError> {
    doc.obj("Fields")?
        .call(
            "Add",
            &[
                Arg::Obj(range),
                Arg::I32(WD_FIELD_EMPTY),
                Arg::Str(code),
                Arg::Bool(false),
            ],
        )?
        .object("Add")
}

fn utf16_len(s: &str) -> i64 {
    i64::try_from(s.encode_utf16().count()).unwrap_or(0)
}

/// The field code of a header/footer token.
pub(crate) fn token_code(token: FieldToken) -> String {
    token
        .code()
        .map_or_else(|| "STYLEREF 1".to_owned(), str::to_owned)
}

/// The settings of a Word `header_footer` operation.
pub(crate) struct HeaderFooterSettings<'a> {
    pub(crate) header: Option<&'a str>,
    pub(crate) footer: Option<&'a str>,
    pub(crate) page_numbers: bool,
    pub(crate) section: Option<u32>,
    pub(crate) which: Option<HeaderFooterKind>,
    pub(crate) link_to_previous: Option<bool>,
}

/// `header_footer` in Word: per section (or all), primary / first-page / even-page, with tokens.
pub(crate) fn header_footer(
    s: &Session,
    set: &HeaderFooterSettings<'_>,
    warnings: &mut Vec<String>,
) -> Result<Change, OfficeError> {
    let doc = &s.document;
    let mut unknown = Vec::new();
    let mut lenient = |text: &str| {
        let (pieces, names) = wordkit::parse_lenient(text);
        unknown.extend(names);
        pieces
    };
    let header = set.header.map(&mut lenient);
    let footer_text = match (set.footer, set.page_numbers) {
        (Some(f), true) if !f.trim().is_empty() && !f.contains("{page}") => Some(format!("{f} {{page}}")),
        (Some(f), _) => Some(f.to_owned()),
        (None, true) => Some("{page}".to_owned()),
        (None, false) => None,
    };
    let footer = footer_text.as_deref().map(&mut lenient);
    for name in unknown {
        warnings.push(format!("{} (written as text)", wordkit::unknown_token(&name)));
    }
    let index = header_footer_index(set.which.unwrap_or(HeaderFooterKind::Primary));
    for (n, section) in sections_of(doc, set.section)? {
        let headers = item(&section.obj("Headers")?, i64::from(index))?;
        let footers = item(&section.obj("Footers")?, i64::from(index))?;
        // A section named without `link_to_previous` gets header/footer text of its own: written
        // into a linked one it would replace the text of every earlier section too.
        let link = set
            .link_to_previous
            .or_else(|| set.section.is_some().then_some(false));
        if let Some(link) = link
            && n > 1
        {
            headers.put("LinkToPrevious", Arg::Bool(link))?;
            footers.put("LinkToPrevious", Arg::Bool(link))?;
        }
        if let Some(pieces) = &header {
            write_pieces(doc, &headers.obj("Range")?, pieces, &token_code)?;
        }
        if let Some(pieces) = &footer {
            let range = footers.obj("Range")?;
            write_pieces(doc, &range, pieces, &token_code)?;
            if wordkit::shows_page_number(pieces) {
                footers
                    .obj("Range")?
                    .obj("ParagraphFormat")?
                    .put("Alignment", Arg::I32(1))?;
            }
        }
    }
    Ok(Change {
        action: ChangeAction::Modified,
        reference: match set.section {
            Some(n) => json!({ "section": n }),
            None => json!({ "sections": "all" }),
        },
        detail: Some("header / footer".into()),
    })
}

// ---------------------------------------------------------------------------
// Captions, bookmarks, references, links, notes
// ---------------------------------------------------------------------------

/// Whether `range` lies in a table.
fn in_table(range: &Dispatch) -> bool {
    range
        .call("Information", &[Arg::I32(WD_WITHIN_TABLE)])
        .map(|o| o.value())
        .is_ok_and(|v| v.as_bool() == Some(true) || v.as_i64().is_some_and(|n| n != 0))
}

/// The first free bookmark name `stem_1`, `stem_2` …
fn free_bookmark(doc: &Dispatch, stem: &str) -> Result<String, OfficeError> {
    let bookmarks = doc.obj("Bookmarks")?;
    for n in 1..10_000 {
        let name = format!("{stem}_{n}");
        let taken = bookmarks
            .call("Exists", &[Arg::Str(&name)])?
            .value()
            .as_bool()
            .unwrap_or(false);
        if !taken {
            return Ok(name);
        }
    }
    Err(OfficeError::InvalidArgument(format!(
        "no free bookmark name {stem}_N; give bookmark"
    )))
}

/// The empty paragraph a caption goes into, made above or below `range`'s picture paragraph or
/// table.
fn caption_paragraph(doc: &Dispatch, range: &Dispatch, above: bool) -> Result<Dispatch, OfficeError> {
    if in_table(range) {
        let table = item(&range.obj("Tables")?, 1)?;
        let tr = table.obj("Range")?;
        if above {
            let start = tr.int("Start")?;
            if start == 0 {
                // A table at the very start: splitting before row 1 puts a paragraph above it.
                table.call("Split", &[Arg::I32(1)])?;
                return item(&doc.obj("Paragraphs")?, 1);
            }
            // A paragraph mark typed before the mark of the paragraph above the table: the old
            // mark then ends an empty paragraph right above the table. (`InsertParagraphAfter` on
            // that paragraph put the new one into the table's first cell, measured 2026-10-09.)
            word_format::doc_range(doc, start - 1, start - 1)?.call("InsertBefore", &[Arg::Str("\r")])?;
            let at = word_format::doc_range(doc, start, start)?;
            return item(&at.obj("Paragraphs")?, 1);
        }
        let end = tr.int("End")?;
        let after = word_format::doc_range(doc, end, end)?;
        after.call("InsertParagraphBefore", &[])?;
        let at = word_format::doc_range(doc, end, end)?;
        return item(&at.obj("Paragraphs")?, 1);
    }
    let p = item(&range.obj("Paragraphs")?, 1)?;
    let pr = p.obj("Range")?;
    if above {
        let start = pr.int("Start")?;
        pr.call("InsertParagraphBefore", &[])?;
        let at = word_format::doc_range(doc, start, start)?;
        item(&at.obj("Paragraphs")?, 1)
    } else {
        let last = {
            let ps = range.obj("Paragraphs")?;
            item(&ps, ps.int("Count")?)?
        };
        let lr = last.obj("Range")?;
        // Read before inserting: the range grows over the new paragraph.
        let end = lr.int("End")?;
        lr.call("InsertParagraphAfter", &[])?;
        let at = word_format::doc_range(doc, end, end)?;
        item(&at.obj("Paragraphs")?, 1)
    }
}

/// The settings of an `insert_caption` operation.
pub(crate) struct CaptionSettings<'a> {
    pub(crate) label: &'a str,
    pub(crate) text: Option<&'a str>,
    pub(crate) position: Option<CaptionPosition>,
    pub(crate) chapter: bool,
    pub(crate) bookmark: Option<&'a str>,
}

/// `insert_caption`: "label N text" in a Caption paragraph, the label and number bookmarked.
pub(crate) fn insert_caption(
    s: &Session,
    range: &Dispatch,
    set: &CaptionSettings<'_>,
) -> Result<Change, OfficeError> {
    let doc = &s.document;
    let table = in_table(range);
    let above = match set.position {
        Some(CaptionPosition::Above) => true,
        Some(CaptionPosition::Below) => false,
        None => table,
    };
    let bookmark = match set.bookmark {
        Some(name) => name.to_owned(),
        None => free_bookmark(doc, &wordkit::caption_bookmark_stem(set.label))?,
    };
    let paragraph = caption_paragraph(doc, range, above)?;
    paragraph.put("Style", Arg::I32(WD_STYLE_CAPTION))?;
    let pf = paragraph.obj("Range")?.obj("ParagraphFormat")?;
    pf.put("Alignment", Arg::I32(1))?;
    let _ = pf.put("CharacterUnitFirstLineIndent", Arg::F64(0.0));
    let _ = pf.put("FirstLineIndent", Arg::F64(0.0));
    // The caption's text: "图 " [STYLEREF "-"] SEQ [" " text]. The paragraph mark stays out of
    // the range written into.
    let target = paragraph.obj("Range")?;
    let end = target.int("End")?;
    target.put("End", Arg::I32(i32::try_from(end - 1).unwrap_or(0)))?;
    let seq = if set.chapter {
        format!("SEQ {} \\* ARABIC \\s 1", set.label)
    } else {
        format!("SEQ {} \\* ARABIC", set.label)
    };
    let mut pieces = vec![Piece::Text(format!("{} ", set.label))];
    let mut codes = Vec::new();
    if set.chapter {
        pieces.push(Piece::Field(FieldToken::Chapter));
        codes.push("STYLEREF 1 \\s".to_owned());
        pieces.push(Piece::Text("-".into()));
    }
    pieces.push(Piece::Field(FieldToken::Page));
    codes.push(seq);
    if let Some(text) = set.text.filter(|t| !t.trim().is_empty()) {
        pieces.push(Piece::Text(format!(" {}", text.trim())));
    }
    // The tokens stand for the codes in order here, not for their usual meaning.
    let order = std::cell::Cell::new(0usize);
    let fields = write_pieces(doc, &target, &pieces, &|_| {
        let i = order.get();
        order.set(i + 1);
        codes.get(i).cloned().unwrap_or_default()
    })?;
    let seq_field = fields
        .last()
        .ok_or_else(|| OfficeError::Com("the caption number was not inserted".into()))?;
    // The bookmark covers the label and the number (with the field's closing mark).
    let start = paragraph.obj("Range")?.int("Start")?;
    let seq_end = seq_field.obj("Result")?.int("End")? + 1;
    let marked = word_format::doc_range(doc, start, seq_end)?;
    let label_text = marked.string("Text").unwrap_or_default();
    doc.obj("Bookmarks")?
        .call("Add", &[Arg::Str(&bookmark), Arg::Obj(&marked)])?;
    let number = doc_paragraph_number(doc, start)?;
    Ok(Change {
        action: ChangeAction::Created,
        reference: json!({ "bookmark": bookmark, "paragraphs": [number, number] }),
        detail: Some(clean_field_text(&label_text)),
    })
}

/// A field's displayed text without Word's field marks.
fn clean_field_text(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(*c, '\u{13}' | '\u{14}' | '\u{15}'))
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The 1-based number of the main-text paragraph that starts at or contains `pos`.
pub(crate) fn doc_paragraph_number(doc: &Dispatch, pos: i64) -> Result<i64, OfficeError> {
    word_format::paragraph_number(doc, pos)
}

/// Every bookmark name (hidden ones too when `hidden`), for messages and the layout read.
fn bookmark_names(doc: &Dispatch, hidden: bool) -> Vec<String> {
    let Ok(bookmarks) = doc.obj("Bookmarks") else {
        return Vec::new();
    };
    let _ = bookmarks.put("ShowHidden", Arg::Bool(hidden));
    let names = (1..=bookmarks.int("Count").unwrap_or(0))
        .filter_map(|i| item(&bookmarks, i).ok()?.string("Name").ok())
        .collect();
    let _ = bookmarks.put("ShowHidden", Arg::Bool(false));
    names
}

/// A bookmark that must exist (hidden ones included).
fn require_bookmark(doc: &Dispatch, name: &str) -> Result<(), OfficeError> {
    let bookmarks = doc.obj("Bookmarks")?;
    let _ = bookmarks.put("ShowHidden", Arg::Bool(true));
    let exists = bookmarks
        .call("Exists", &[Arg::Str(name)])?
        .value()
        .as_bool()
        .unwrap_or(false);
    let _ = bookmarks.put("ShowHidden", Arg::Bool(false));
    if exists {
        return Ok(());
    }
    let mut known = bookmark_names(doc, false);
    known.truncate(30);
    Err(OfficeError::InvalidArgument(format!(
        "there is no bookmark “{name}”; {}",
        if known.is_empty() {
            "the document has none (insert_caption and bookmark make them)".to_owned()
        } else {
            format!("the bookmarks are: {}", known.join(", "))
        }
    )))
}

/// `insert_cross_reference` at `range` (already placed: collapsed, or the text it replaces).
pub(crate) fn insert_cross_reference(
    s: &Session,
    range: &Dispatch,
    bookmark: &str,
    show: Option<RefShow>,
) -> Result<Change, OfficeError> {
    let doc = &s.document;
    require_bookmark(doc, bookmark)?;
    let code = match show.unwrap_or(RefShow::Text) {
        RefShow::Text => format!("REF {bookmark} \\h"),
        RefShow::Number => format!("REF {bookmark} \\r \\h"),
        RefShow::Page => format!("PAGEREF {bookmark} \\h"),
        RefShow::AboveBelow => format!("REF {bookmark} \\p \\h"),
    };
    let field = add_field(doc, range, &code)?;
    let shown = field
        .obj("Result")
        .and_then(|r| r.string("Text"))
        .unwrap_or_default();
    Ok(Change {
        action: ChangeAction::Created,
        reference: json!({ "bookmark": bookmark }),
        detail: Some(format!("shows “{}”", clean_field_text(&shown))),
    })
}

/// `bookmark`: name `range`.
pub(crate) fn add_bookmark(s: &Session, range: &Dispatch, name: &str) -> Result<Change, OfficeError> {
    s.document
        .obj("Bookmarks")?
        .call("Add", &[Arg::Str(name), Arg::Obj(range)])?;
    Ok(Change {
        action: ChangeAction::Created,
        reference: json!({ "bookmark": name }),
        detail: None,
    })
}

/// `hyperlink`: make `range` a link.
pub(crate) fn add_hyperlink(
    s: &Session,
    range: &Dispatch,
    url: Option<&str>,
    bookmark: Option<&str>,
) -> Result<Change, OfficeError> {
    let doc = &s.document;
    if let Some(b) = bookmark {
        require_bookmark(doc, b)?;
    }
    let address = url.unwrap_or("");
    let sub = bookmark.map_or(Arg::Missing, Arg::Str);
    doc.obj("Hyperlinks")?
        .call("Add", &[Arg::Obj(range), Arg::Str(address), sub])?;
    Ok(Change {
        action: ChangeAction::Created,
        reference: match (url, bookmark) {
            (Some(u), _) => json!({ "hyperlink": u }),
            (None, Some(b)) => json!({ "hyperlink": format!("#{b}") }),
            _ => Value::Null,
        },
        detail: None,
    })
}

/// `insert_note`: a footnote or endnote whose mark goes at the end of `range`.
pub(crate) fn insert_note(
    s: &Session,
    range: &Dispatch,
    text: &str,
    endnote: bool,
) -> Result<Change, OfficeError> {
    let at = range.obj("Duplicate")?;
    at.call("Collapse", &[Arg::I32(WD_COLLAPSE_END)])?;
    let collection = if endnote { "Endnotes" } else { "Footnotes" };
    let note = s
        .document
        .obj(collection)?
        .call("Add", &[Arg::Obj(&at), Arg::Missing, Arg::Str(text)])?
        .object("Add")?;
    let index = note.int("Index").unwrap_or(0);
    let mut reference = serde_json::Map::new();
    reference.insert(if endnote { "endnote" } else { "footnote" }.into(), json!(index));
    Ok(Change {
        action: ChangeAction::Created,
        reference: Value::Object(reference),
        detail: None,
    })
}

/// Move a collapsed or whole range to where a reference or note goes (`at`).
pub(crate) fn place(range: &Dispatch, at: oa_office::InsertAt) -> Result<(), OfficeError> {
    use oa_office::InsertAt;
    match at {
        InsertAt::Replace => Ok(()),
        InsertAt::Before | InsertAt::Start => {
            range.call("Collapse", &[Arg::I32(WD_COLLAPSE_START)]).map(drop)
        }
        InsertAt::After | InsertAt::End => range.call("Collapse", &[Arg::I32(WD_COLLAPSE_END)]).map(drop),
    }
}

/// Leave a final paragraph mark (or a cell's end mark) out of `range`: a bookmark or link over a
/// whole paragraph must not carry its mark into a reference.
pub(crate) fn without_mark(range: &Dispatch) -> Result<(), OfficeError> {
    let text = range.string("Text").unwrap_or_default();
    if text.chars().count() > 1 && (text.ends_with('\r') || text.ends_with('\u{7}')) {
        range.call("MoveEnd", &[Arg::I32(WD_CHARACTER), Arg::I32(-1)])?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tables of contents
// ---------------------------------------------------------------------------

/// `WdTabLeader`.
pub(crate) fn leader_code(leader: TabLeader) -> i32 {
    match leader {
        TabLeader::None => 0,
        TabLeader::Dots => 1,
        TabLeader::Dashes => 2,
        TabLeader::Line => 3,
    }
}

// ---------------------------------------------------------------------------
// Fields
// ---------------------------------------------------------------------------

/// Update the numbering, reference and table-of-contents fields of every story (main text,
/// headers, footers, notes): first everything else, then the tables of contents and figures that
/// list it. Returns warnings (nothing updated with tracked changes on; too many fields) and how
/// many fields were updated: each update is a step on Word's undo stack.
pub(crate) fn update_fields(doc: &Dispatch) -> Result<(Vec<String>, usize), OfficeError> {
    if doc.boolean("TrackRevisions").unwrap_or(false) {
        return Ok((
            vec![
                "fields were not updated: tracked changes are on, and an update would be recorded as revisions"
                    .into(),
            ],
            0,
        ));
    }
    let mut tocs = Vec::new();
    let mut visited = 0usize;
    let mut updated = 0usize;
    let stories = doc.obj("StoryRanges")?;
    for story_type in STORY_TYPES {
        let Ok(mut story) = stories
            .call("Item", &[Arg::I32(story_type)])
            .and_then(|o| o.object("Item"))
        else {
            continue;
        };
        for _ in 0..1_000 {
            if let Ok(fields) = story.obj("Fields") {
                for i in 1..=fields.int("Count").unwrap_or(0) {
                    visited += 1;
                    if visited > MAX_FIELDS {
                        break;
                    }
                    let Ok(field) = item(&fields, i) else { continue };
                    let kind = field.int("Type").unwrap_or(-1);
                    if kind == WD_FIELD_TOC {
                        tocs.push(field);
                    } else if SAFE_FIELDS.contains(&kind) {
                        updated += usize::from(field.call("Update", &[]).is_ok());
                    }
                }
            }
            match story.get("NextStoryRange", &[]) {
                Ok(crate::dispatch::Out::Object(next)) => story = next,
                _ => break,
            }
        }
    }
    for toc in tocs {
        updated += usize::from(toc.call("Update", &[]).is_ok());
    }
    let mut warnings = Vec::new();
    if visited > MAX_FIELDS {
        warnings.push(format!("only the first {MAX_FIELDS} fields were updated"));
    }
    Ok((warnings, updated))
}

// ---------------------------------------------------------------------------
// Reads: layout, styles
// ---------------------------------------------------------------------------

fn cm_of(points: f64) -> f64 {
    (points / POINTS_PER_CM * 100.0).round() / 100.0
}

fn name_of_code<T: Copy>(all: &[T], code: i64, f: fn(T) -> i32, name: fn(T) -> &'static str) -> Value {
    all.iter()
        .copied()
        .find(|v| i64::from(f(*v)) == code)
        .map_or_else(|| json!(code), |v| json!(name(v)))
}

/// One header or footer: its text, field codes and link.
fn header_footer_json(hf: &Dispatch, section: i64) -> Value {
    let exists = hf.boolean("Exists").unwrap_or(true);
    let range = hf.obj("Range").ok();
    let text = range
        .as_ref()
        .and_then(|r| r.string("Text").ok())
        .unwrap_or_default();
    let fields: Vec<String> = range
        .as_ref()
        .and_then(|r| r.obj("Fields").ok())
        .map(|fs| {
            (1..=fs.int("Count").unwrap_or(0))
                .filter_map(|i| item(&fs, i).ok()?.obj("Code").ok()?.string("Text").ok())
                .map(|c| c.trim().to_owned())
                .collect()
        })
        .unwrap_or_default();
    let mut m = serde_json::Map::new();
    m.insert("text".into(), json!(clean_field_text(&text.replace('\r', "\n"))));
    if !fields.is_empty() {
        m.insert("fields".into(), json!(fields));
    }
    if section > 1 {
        m.insert(
            "linked".into(),
            json!(hf.boolean("LinkToPrevious").unwrap_or(false)),
        );
    }
    if !exists {
        m.insert("exists".into(), json!(false));
    }
    Value::Object(m)
}

/// `ReadQuery::Layout`.
pub(crate) fn layout(s: &Session) -> Result<(Value, bool), OfficeError> {
    let doc = &s.document;
    let mut sections_out = Vec::new();
    let sections = doc.obj("Sections")?;
    let count = sections.int("Count")?;
    let odd_even = doc
        .obj("PageSetup")
        .and_then(|p| p.int("OddAndEvenPagesHeaderFooter"))
        .unwrap_or(0)
        != 0;
    for n in 1..=count.min(50) {
        let section = item(&sections, n)?;
        let ps = section.obj("PageSetup")?;
        let f = |name: &str| ps.val(name).ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
        let start = ps.int("SectionStart").unwrap_or(2);
        let first_paragraph = doc_paragraph_number(doc, section.obj("Range")?.int("Start")?)?;
        let numbers = item(&section.obj("Footers")?, 1)?.obj("PageNumbers")?;
        let mut m = serde_json::Map::new();
        m.insert("section".into(), json!(n));
        m.insert("first_paragraph".into(), json!(first_paragraph));
        m.insert(
            "start".into(),
            name_of_code(SectionStart::ALL, start, section_start_code, SectionStart::as_str),
        );
        m.insert(
            "orientation".into(),
            json!(if ps.int("Orientation").unwrap_or(0) == 1 {
                "landscape"
            } else {
                "portrait"
            }),
        );
        m.insert(
            "size_cm".into(),
            json!([cm_of(f("PageWidth")), cm_of(f("PageHeight"))]),
        );
        m.insert(
            "margins_cm".into(),
            json!([
                cm_of(f("TopMargin")),
                cm_of(f("RightMargin")),
                cm_of(f("BottomMargin")),
                cm_of(f("LeftMargin"))
            ]),
        );
        if f("Gutter") > 0.0 {
            m.insert("gutter_cm".into(), json!(cm_of(f("Gutter"))));
        }
        if ps.int("MirrorMargins").unwrap_or(0) != 0 {
            m.insert("mirror_margins".into(), json!(true));
        }
        let columns = ps.obj("TextColumns").and_then(|c| c.int("Count")).unwrap_or(1);
        if columns > 1 {
            m.insert("columns".into(), json!(columns));
        }
        let vertical = ps.int("VerticalAlignment").unwrap_or(0);
        if vertical != 0 {
            m.insert(
                "vertical_align".into(),
                name_of_code(VerticalAlign::ALL, vertical, vertical_code, VerticalAlign::as_str),
            );
        }
        let different_first = ps.int("DifferentFirstPageHeaderFooter").unwrap_or(0) != 0;
        if different_first {
            m.insert("different_first_page".into(), json!(true));
        }
        m.insert(
            "page_number_style".into(),
            name_of_code(
                PageNumberStyle::ALL,
                numbers.int("NumberStyle").unwrap_or(0),
                page_number_code,
                PageNumberStyle::as_str,
            ),
        );
        if numbers.boolean("RestartNumberingAtSection").unwrap_or(false) {
            m.insert(
                "page_number_start".into(),
                json!(numbers.int("StartingNumber").unwrap_or(1)),
            );
        }
        for (key, collection) in [("headers", "Headers"), ("footers", "Footers")] {
            let hfs = section.obj(collection)?;
            let mut kinds = serde_json::Map::new();
            kinds.insert("primary".into(), header_footer_json(&item(&hfs, 1)?, n));
            if different_first {
                kinds.insert("first_page".into(), header_footer_json(&item(&hfs, 2)?, n));
            }
            if odd_even {
                kinds.insert("even_pages".into(), header_footer_json(&item(&hfs, 3)?, n));
            }
            m.insert(key.into(), Value::Object(kinds));
        }
        sections_out.push(Value::Object(m));
    }
    let mut tocs = Vec::new();
    if let Ok(collection) = doc.obj("TablesOfContents") {
        for i in 1..=collection.int("Count").unwrap_or(0) {
            let toc = item(&collection, i)?;
            let start = toc.obj("Range")?.int("Start")?;
            tocs.push(json!({
                "kind": "contents",
                "levels": [toc.int("UpperHeadingLevel").unwrap_or(1), toc.int("LowerHeadingLevel").unwrap_or(3)],
                "paragraph": doc_paragraph_number(doc, start)?,
            }));
        }
    }
    if let Ok(collection) = doc.obj("TablesOfFigures") {
        for i in 1..=collection.int("Count").unwrap_or(0) {
            let tof = item(&collection, i)?;
            let start = tof.obj("Range")?.int("Start")?;
            tocs.push(json!({
                "kind": "figures",
                "label": tof.string("Caption").unwrap_or_default(),
                "paragraph": doc_paragraph_number(doc, start)?,
            }));
        }
    }
    let mut bookmarks = Vec::new();
    if let Ok(collection) = doc.obj("Bookmarks") {
        for i in 1..=collection.int("Count").unwrap_or(0).min(200) {
            let b = item(&collection, i)?;
            let r = b.obj("Range")?;
            bookmarks.push(json!({
                "name": b.string("Name").unwrap_or_default(),
                "paragraph": doc_paragraph_number(doc, r.int("Start")?)?,
                "text": clean_field_text(&r.string("Text").unwrap_or_default()).chars().take(60).collect::<String>(),
            }));
        }
    }
    let mut notes = Vec::new();
    let mut truncated = count > 50;
    for (kind, collection) in [("footnote", "Footnotes"), ("endnote", "Endnotes")] {
        if let Ok(c) = doc.obj(collection) {
            let total = c.int("Count").unwrap_or(0);
            truncated |= total > 100;
            for i in 1..=total.min(100) {
                let note = item(&c, i)?;
                let at = note.obj("Reference")?.int("Start")?;
                notes.push(json!({
                    "kind": kind,
                    "index": i,
                    "paragraph": doc_paragraph_number(doc, at)?,
                    "text": note.obj("Range")?.string("Text").unwrap_or_default().chars().take(120).collect::<String>(),
                }));
            }
        }
    }
    Ok((
        json!({
            "sections": sections_out,
            "odd_even_pages": odd_even,
            "tocs": tocs,
            "bookmarks": bookmarks,
            "notes": notes,
        }),
        truncated,
    ))
}

/// `ReadQuery::Styles`: the styles in use plus Normal and Heading 1-3.
pub(crate) fn styles(s: &Session) -> Result<(Value, bool), OfficeError> {
    let doc = &s.document;
    let collection = doc.obj("Styles")?;
    let count = collection.int("Count")?;
    let mut keep: Vec<Dispatch> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for id in [-1, -2, -3, -4] {
        if let Ok(st) = builtin(doc, id) {
            seen.insert(local_name(&st));
            keep.push(st);
        }
    }
    for i in 1..=count {
        let Ok(st) = item(&collection, i) else { continue };
        // `InUse` is true for styles defined or used in the document; built-in styles that were
        // never touched are false.
        if !st.boolean("InUse").unwrap_or(false) {
            continue;
        }
        let kind = st.int("Type").unwrap_or(0);
        if kind != 1 && kind != 2 {
            continue;
        }
        let name = local_name(&st);
        if seen.insert(name) {
            keep.push(st);
        }
    }
    let truncated = keep.len() > 80;
    let mut out = Vec::new();
    for st in keep.into_iter().take(80) {
        out.push(style_json(&st));
    }
    Ok((json!({ "styles": out }), truncated))
}

/// One style.
fn style_json(st: &Dispatch) -> Value {
    let mut m = serde_json::Map::new();
    m.insert("name".into(), json!(local_name(st)));
    let kind = st.int("Type").unwrap_or(1);
    m.insert(
        "type".into(),
        json!(if kind == 2 { "character" } else { "paragraph" }),
    );
    if let Ok(base) = st.obj("BaseStyle").and_then(|b| b.string("NameLocal"))
        && !base.is_empty()
    {
        m.insert("based_on".into(), json!(base));
    }
    if let Ok(font) = st.obj("Font") {
        let s = |n: &str| font.string(n).unwrap_or_default();
        m.insert("font".into(), json!(s("NameAscii")));
        m.insert("east_asian_font".into(), json!(s("NameFarEast")));
        let size = font.val("Size").ok().and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
        m.insert("size".into(), json!(size));
        if let Some(name) = oa_office::SizeName::of_points(size) {
            m.insert("size_name".into(), json!(name.as_str()));
        }
        if font.int("Bold").unwrap_or(0) != 0 {
            m.insert("bold".into(), json!(true));
        }
    }
    if kind == 1
        && let Ok(pf) = st.obj("ParagraphFormat")
    {
        let alignment = pf.int("Alignment").unwrap_or(0);
        if let Some(a) = oa_office::Alignment::ALL
            .iter()
            .copied()
            .find(|a| i64::from(word_format::alignment_code(*a)) == alignment)
        {
            m.insert("alignment".into(), json!(a.as_str()));
        }
        let cu = pf
            .val("CharacterUnitFirstLineIndent")
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        if cu.abs() > 1e-3 {
            m.insert("first_line_indent_chars".into(), json!(cu));
        }
        let rule = pf.int("LineSpacingRule").unwrap_or(0);
        let spacing = pf
            .val("LineSpacing")
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(12.0);
        let line = match rule {
            0 => json!(1.0),
            1 => json!(1.5),
            2 => json!(2.0),
            5 => json!((spacing / 12.0 * 100.0).round() / 100.0),
            _ => json!(format!("{spacing} pt")),
        };
        m.insert("line_spacing".into(), line);
        let level = pf.int("OutlineLevel").unwrap_or(10);
        if (1..10).contains(&level) {
            m.insert("outline_level".into(), json!(level));
        }
        if let Ok(template) = st.obj("ListTemplate") {
            let n = st.int("ListLevelNumber").unwrap_or(0);
            if n > 0
                && let Ok(lv) = template.obj("ListLevels").and_then(|l| item(&l, n))
            {
                m.insert(
                    "number_format".into(),
                    json!(lv.string("NumberFormat").unwrap_or_default()),
                );
            }
        }
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oa_office::vocab::NumberingPreset;

    #[test]
    fn numeral_codes_are_the_ones_word_showed() {
        assert_eq!(numerals_code(Numerals::Arabic), 0);
        assert_eq!(numerals_code(Numerals::Chinese), 37, "第一章");
        assert_eq!(numerals_code(Numerals::ChineseUpper), 38, "第壹章");
        assert_eq!(numerals_code(Numerals::Circled), 18);
        assert_eq!(numerals_code(Numerals::ZeroPadded), 22);
        assert_eq!(numerals_code(Numerals::Legal), 253);
        assert_eq!(numerals_code(Numerals::Roman), 2);
        let mut codes: Vec<i32> = Numerals::ALL.iter().map(|n| numerals_code(*n)).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), Numerals::ALL.len(), "every kind has its own code");
    }

    #[test]
    fn punctuation_ends_a_number_without_a_space() {
        assert_eq!(trailing_code("第%1章"), 1);
        assert_eq!(trailing_code("%1、"), 2);
        assert_eq!(trailing_code("（%2）"), 2);
        assert_eq!(trailing_code("%3."), 2);
        assert_eq!(trailing_code("%1.%2"), 1);
        for spec in oa_office::wordkit::preset_levels(NumberingPreset::ReportCn) {
            assert_eq!(trailing_code(&spec.format), 2, "{}", spec.format);
        }
    }

    #[test]
    fn section_and_page_number_constants_follow_the_type_library() {
        // WdSectionStart: wdSectionContinuous 0, NewPage 2, EvenPage 3, OddPage 4.
        assert_eq!(section_start_code(SectionStart::Continuous), 0);
        assert_eq!(section_start_code(SectionStart::NewPage), 2);
        assert_eq!(section_start_code(SectionStart::EvenPage), 3);
        assert_eq!(section_start_code(SectionStart::OddPage), 4);
        // WdPageNumberStyle: LowercaseRoman 2, UppercaseRoman 1, NumberInDash 57.
        assert_eq!(page_number_code(PageNumberStyle::Roman), 2);
        assert_eq!(page_number_code(PageNumberStyle::UpperRoman), 1);
        assert_eq!(page_number_code(PageNumberStyle::Dash), 57);
        assert_eq!(page_number_code(PageNumberStyle::Chinese), 37);
        assert_eq!(leader_code(TabLeader::Dots), 1);
        assert_eq!(leader_code(TabLeader::Line), 3);
        assert_eq!(vertical_code(VerticalAlign::Center), 1);
        assert_eq!(header_footer_index(HeaderFooterKind::EvenPages), 3);
    }

    #[test]
    fn papers_are_named_or_measured_and_others_refused() {
        assert!(matches!(paper_of("A4"), Ok(Paper::Code(7))));
        assert!(matches!(paper_of("b5"), Ok(Paper::Code(11))));
        assert!(
            matches!(paper_of("16K"), Ok(Paper::Cm(w, h)) if (w - 18.4).abs() < 1e-9 && (h - 26.0).abs() < 1e-9)
        );
        let e = paper_of("foolscap").unwrap_err().to_string();
        assert!(e.contains("foolscap") && e.contains("16k"), "{e}");
        assert!((2.54 * POINTS_PER_CM - 72.0).abs() < 1e-9);
        assert_eq!(cm_of(72.0), 2.54);
    }

    #[test]
    fn field_marks_are_dropped_from_shown_text() {
        assert_eq!(clean_field_text("图 \u{13}SEQ 图\u{14}1\u{15} "), "图 SEQ 图1");
        assert_eq!(token_code(FieldToken::Page), "PAGE");
        assert_eq!(token_code(FieldToken::Chapter), "STYLEREF 1");
    }
}
