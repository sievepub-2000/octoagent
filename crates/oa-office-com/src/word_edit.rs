//! Word editing (§8.2): turn [`EditOp`]s into Word object-model calls.
//!
//! Every batch runs inside one `UndoRecord`, so a whole step is one Ctrl+Z for the user — that is
//! what `Application.UndoRecord.StartCustomRecord` exists for, and it is why the batch is applied here
//! rather than one operation at a time from the agent.
//!
//! Only documented members are used (Microsoft's Word VBA reference): `Range.InsertAfter`,
//! `Range.Style`, `TablesOfContents.Add`, `Tables.Add`, `Find.Execute`, `Range.InsertBreak`,
//! `Sections.Headers`, `PageSetup`, `Paragraphs.Range.ListFormat` and so on.
//!
//! Text can be written either instantly or at a human rhythm; the pacing lives in
//! [`crate::typing`], and the closure passed to it is the one object-model call that appends to a
//! range. That keeps "how fast" and "where" separate.

use oa_office::format_caps::{self, WORD};
use oa_office::{
    Alignment, BreakKind, EditOp, EditReport, Highlight, InsertAt, OfficeError, Orientation, ParagraphFormat,
    Target, TextFormat, UnderlineStyle, UndoToken, textspan,
};

use crate::dispatch::{Arg, Dispatch};
use crate::session::{ApplyCtx, Session};

/// `wdStory` / `wdCollapseEnd` / `wdCollapseStart` (`WdUnits`, `WdCollapseDirection`).
const WD_COLLAPSE_START: i32 = 1;
const WD_COLLAPSE_END: i32 = 0;
/// `wdStyleNormal` (`WdBuiltinStyle`): the Normal style whatever the UI language calls it.
const WD_STYLE_NORMAL: i32 = -1;
/// `WdBreakType`.
const WD_PAGE_BREAK: i32 = 7;
const WD_SECTION_BREAK_NEXT_PAGE: i32 = 2;
const WD_COLUMN_BREAK: i32 = 8;
/// `WdOrientation`.
const WD_ORIENT_PORTRAIT: i32 = 0;
const WD_ORIENT_LANDSCAPE: i32 = 1;
/// `WdParagraphAlignment`.
const WD_ALIGN_LEFT: i32 = 0;
const WD_ALIGN_CENTER: i32 = 1;
const WD_ALIGN_RIGHT: i32 = 2;
const WD_ALIGN_JUSTIFY: i32 = 3;
const WD_ALIGN_DISTRIBUTE: i32 = 4;
/// `WdUnderline`.
const WD_UNDERLINE_NONE: i32 = 0;
const WD_UNDERLINE_SINGLE: i32 = 1;
/// `WdHeaderFooterIndex.wdHeaderFooterPrimary`.
const WD_HEADER_FOOTER_PRIMARY: i32 = 1;
/// `WdFieldType.wdFieldPage`.
const WD_FIELD_PAGE: i32 = 33;
/// Centimetres to points: Word measures in points everywhere.
const POINTS_PER_CM: f32 = 28.346_46;

/// Apply a batch of operations inside one undo record.
pub(crate) fn apply(s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError> {
    // Everything that can be refused without Word is refused before the first change: a format
    // field Word's driver does not set yet, a text target, a level out of range, an Excel or
    // PowerPoint operation, an unknown paper.
    for (i, op) in ops.iter().enumerate() {
        let at = |e: OfficeError| e.with_note(&format!("operation {}; nothing was changed", i + 1));
        if !word_supports(op) {
            return Err(at(OfficeError::Unsupported(format!(
                "Word cannot do {}: it is not a Word operation",
                op.tag()
            ))));
        }
        if let EditOp::PageSetup {
            paper: Some(paper), ..
        } = op
        {
            paper_code(paper).map_err(at)?;
        }
    }
    format_caps::preflight(ops, &WORD)?;
    // Paragraph numbers name the document the model last read. Resolved one operation at a time,
    // "delete 4, delete 8" deleted 4 and then the old 9 (2026-09-26: 43 steps of deleting the wrong
    // paragraphs and writing them back). Word ranges move with the edits around them, so resolving
    // every target up front keeps each one on the text it named.
    let _pins = Pins::resolve(s, ops)?;
    let record = UndoRecord::start(&s.application, ctx.label);
    let mut chars = 0u64;
    let mut affected = Vec::new();
    let mut cancelled = false;

    for (i, op) in ops.iter().enumerate() {
        if ctx.control.is_cancelled() {
            cancelled = true;
            break;
        }
        let outcome = match one(s, op, ctx) {
            Ok(outcome) => outcome,
            // A half-applied batch invites the model to retry the whole of it, writing the first
            // half twice. Undo what this batch did so the document is as the model last saw it.
            Err(e) if i > 0 && record.is_active() && e.is_rejection() => {
                record.end();
                s.document.call("Undo", &[Arg::I32(1)])?;
                return Err(e.with_note("the whole edit was undone; the document is unchanged"));
            }
            Err(e) => return Err(e),
        };
        // Keep what the agent just edited in the middle of the window the user is watching.
        if outcome.affected.is_some() {
            if let Some(range) = op_target(op).and_then(|t| range_of(s, t).ok()) {
                crate::view::center_word(s, &range);
            }
        }
        chars += outcome.chars;
        cancelled |= outcome.cancelled;
        if let Some(where_) = outcome.affected {
            affected.push(where_);
        }
        if cancelled {
            break;
        }
    }
    // The record is closed even on the early exits above: a record left open would swallow the
    // user's own next edit into our undo group.
    record.end();

    Ok(EditReport {
        undo: UndoToken::UndoGroup {
            session: s.id,
            label: ctx.label.to_owned(),
            count: 1,
        },
        summary: summarize(ops, chars),
        chars_written: chars,
        cancelled,
        affected,
        snapshot: None,
        changes: Vec::new(),
        warnings: Vec::new(),
    })
}

/// The operations Word's driver carries out; the others belong to Excel or PowerPoint and are
/// refused before the batch changes anything. `oa_office::catalog::OPS` must say the same (a
/// test compares them).
pub(crate) fn word_supports(op: &EditOp) -> bool {
    matches!(
        op,
        EditOp::WriteText { .. }
            | EditOp::Delete { .. }
            | EditOp::FormatText { .. }
            | EditOp::FormatParagraph { .. }
            | EditOp::ApplyStyle { .. }
            | EditOp::ListFormat { .. }
            | EditOp::FindReplace { .. }
            | EditOp::InsertTable { .. }
            | EditOp::InsertImage { .. }
            | EditOp::InsertBreak { .. }
            | EditOp::HeaderFooter { .. }
            | EditOp::PageSetup { .. }
            | EditOp::InsertToc { .. }
            | EditOp::Comment { .. }
            | EditOp::TrackChanges { .. }
            | EditOp::RunMacro { .. }
            | EditOp::AddMacroModule { .. }
    )
}

/// Undo a batch: Word's `Document.Undo` takes the number of *records* to roll back.
pub(crate) fn undo(s: &Session, token: &UndoToken) -> Result<(), OfficeError> {
    let count = match token {
        UndoToken::UndoGroup { count, .. } => i32::try_from(*count).unwrap_or(1),
        _ => 1,
    };
    s.document.call("Undo", &[Arg::I32(count)])?;
    Ok(())
}

/// An open `UndoRecord`, closed on `end` (and on drop, so an error cannot leave it open).
pub(crate) struct UndoRecord {
    record: Option<Dispatch>,
}

impl UndoRecord {
    /// `Application.UndoRecord.StartCustomRecord(Name)` — Word 2010 and later. It lives on the
    /// *application*: `Document.UndoRecord` does not exist (measured 2026-09-26: it returned
    /// nothing, so no batch was ever grouped and "undo" rolled back only the last write). Older
    /// versions have no undo record at all; there the batch becomes several undo steps. A record
    /// someone else already opened (a running macro) is left alone rather than nested.
    pub(crate) fn start(application: &Dispatch, label: &str) -> UndoRecord {
        let Ok(record) = application.obj("UndoRecord") else {
            return UndoRecord { record: None };
        };
        if record.boolean("IsRecordingCustomRecord").unwrap_or(false) {
            return UndoRecord { record: None };
        }
        // Word caps the name at 64 characters.
        let name: String = label.chars().take(64).collect();
        match record.call("StartCustomRecord", &[Arg::Str(&name)]) {
            Ok(_) => UndoRecord { record: Some(record) },
            Err(_) => UndoRecord { record: None },
        }
    }

    pub(crate) fn end(mut self) {
        self.close();
    }

    /// Whether the batch is grouped, i.e. one `Document.Undo` takes all of it back.
    pub(crate) fn is_active(&self) -> bool {
        self.record.is_some()
    }

    fn close(&mut self) {
        if let Some(record) = self.record.take() {
            let _ = record.call("EndCustomRecord", &[]);
        }
    }
}

impl Drop for UndoRecord {
    fn drop(&mut self) {
        self.close();
    }
}

/// What one operation did.
struct Outcome {
    chars: u64,
    cancelled: bool,
    /// Human-readable location, for the step card's "locate" button.
    affected: Option<String>,
}

impl Outcome {
    fn none() -> Outcome {
        Outcome {
            chars: 0,
            cancelled: false,
            affected: None,
        }
    }
    fn at(where_: impl Into<String>) -> Outcome {
        Outcome {
            chars: 0,
            cancelled: false,
            affected: Some(where_.into()),
        }
    }
}

fn one(s: &Session, op: &EditOp, ctx: &ApplyCtx<'_>) -> Result<Outcome, OfficeError> {
    match op {
        EditOp::WriteText {
            target,
            at,
            text,
            style,
            format,
        } => write_text(s, target, *at, text, style.as_deref(), format.as_ref(), ctx),
        EditOp::Delete { target } => {
            let range = range_of(s, target)?;
            // Word refuses `Range.Delete` over a table of contents (0x800A1710 "cannot edit Range",
            // measured 2026-09-25): the TOC is a field and goes through its own `Delete` first.
            delete_tocs_within(s, &range)?;
            range.call("Delete", &[])?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::FormatText { target, format } => {
            let range = range_of(s, target)?;
            format_text(&range, format)?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::FormatParagraph { target, format } => {
            let range = range_of(s, target)?;
            format_paragraph(&range, format)?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::ApplyStyle { target, style } => {
            let range = range_of(s, target)?;
            set_style(&range, style)?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::ListFormat { target, numbered } => {
            list_format(&range_of(s, target)?, *numbered)?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::FindReplace {
            find,
            replace,
            match_case,
            whole_word,
            all,
        } => {
            let n = find_replace(s, find, replace, *match_case, *whole_word, *all)?;
            Ok(Outcome::at(format!("replaced “{find}” ×{n}")))
        }
        EditOp::InsertTable {
            target,
            at,
            rows,
            header,
            style,
        } => {
            insert_table(s, target, *at, rows, *header, style.as_deref())?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::InsertImage {
            target,
            at,
            path,
            width_pt,
        } => {
            insert_image(s, target, *at, path, *width_pt)?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::InsertBreak { target, kind } => {
            let range = collapsed(s, target, InsertAt::End)?;
            let code = match kind {
                BreakKind::Page => WD_PAGE_BREAK,
                BreakKind::Section => WD_SECTION_BREAK_NEXT_PAGE,
                BreakKind::Column => WD_COLUMN_BREAK,
            };
            range.call("InsertBreak", &[Arg::I32(code)])?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::InsertToc { target, levels } => {
            insert_toc(s, target, *levels)?;
            Ok(Outcome::at("table of contents"))
        }
        EditOp::HeaderFooter {
            header,
            footer,
            page_numbers,
        } => {
            header_footer(s, header.as_deref(), footer.as_deref(), *page_numbers)?;
            Ok(Outcome::at("header / footer"))
        }
        EditOp::PageSetup {
            orientation,
            paper,
            margins_cm,
        } => {
            page_setup(s, *orientation, paper.as_deref(), margins_cm.as_ref())?;
            Ok(Outcome::at("page setup"))
        }
        EditOp::Comment { target, text } => {
            let range = range_of(s, target)?;
            s.document
                .obj("Comments")?
                .call("Add", &[Arg::Obj(&range), Arg::Str(text)])?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::TrackChanges { on } => {
            s.document.put("TrackRevisions", Arg::Bool(*on))?;
            Ok(Outcome::none())
        }
        EditOp::RunMacro { name, args } => Ok(Outcome::at(crate::macro_ops::run(s, name, args)?)),
        EditOp::AddMacroModule { module, code } => Ok(Outcome::at(crate::macro_ops::add_module(
            &s.document,
            module,
            code,
        )?)),
        other => Err(OfficeError::Unsupported(format!(
            "Word cannot do {}: it is not a Word operation",
            other.tag()
        ))),
    }
}

// ---------------------------------------------------------------------------
// Ranges
// ---------------------------------------------------------------------------

thread_local! {
    /// Paragraph targets of the batch being applied, resolved before its first operation (see
    /// [`apply`]). Keyed by the target's address in the batch; each STA worker applies one batch
    /// at a time, so a thread-local is the batch's own state.
    static PINNED: std::cell::RefCell<Vec<Pin>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct Pin {
    target: *const Target,
    range: Dispatch,
    /// The paragraphs had text when pinned: an empty range later means an earlier operation of
    /// the batch deleted them.
    had_text: bool,
}

/// Holds the batch's pinned ranges; dropping it unpins them.
struct Pins;

impl Pins {
    fn resolve(s: &Session, ops: &[EditOp]) -> Result<Pins, OfficeError> {
        let mut pins = Vec::new();
        let targets = ops.iter().filter_map(|op| match op {
            EditOp::Delete { target } => Some(target),
            other => op_target(other),
        });
        for target in targets {
            if matches!(target, Target::Paragraphs { .. }) {
                let range = range_of(s, target)?;
                let had_text = range.int("End")? > range.int("Start")?;
                pins.push(Pin {
                    target: std::ptr::from_ref(target),
                    range,
                    had_text,
                });
            }
        }
        PINNED.with(|p| *p.borrow_mut() = pins);
        Ok(Pins)
    }
}

impl Drop for Pins {
    fn drop(&mut self) {
        PINNED.with(|p| p.borrow_mut().clear());
    }
}

/// The pinned range of `target`, as a fresh copy (callers collapse and move what they get).
fn pinned(target: &Target) -> Option<Result<Dispatch, OfficeError>> {
    PINNED.with(|p| {
        let pins = p.borrow();
        let pin = pins.iter().find(|pin| std::ptr::eq(pin.target, target))?;
        Some((|| {
            let range = pin.range.obj("Duplicate")?;
            if pin.had_text && range.int("End")? <= range.int("Start")? {
                return Err(OfficeError::InvalidArgument(format!(
                    "{} no longer exists: an earlier operation in this edit deleted it",
                    describe(target)
                )));
            }
            Ok(range)
        })())
    })
}

/// The `Range` a target denotes.
fn range_of(s: &Session, target: &Target) -> Result<Dispatch, OfficeError> {
    if let Some(range) = pinned(target) {
        return range;
    }
    match target {
        // The selection of the agent's own window, never `Application.Selection`: that is the selection of whichever window is active, and the user may be working in another document meanwhile.
        Target::Selection => s.window.obj("Selection")?.obj("Range"),
        Target::Document => s.document.obj("Content"),
        Target::Paragraphs { from, to } => {
            let paragraphs = s.document.obj("Paragraphs")?;
            let count = paragraphs.int("Count")?;
            let (first, last) = paragraph_bounds(*from, *to, count)?;
            let start = paragraphs
                .call("Item", &[Arg::I32(i32::try_from(first).unwrap_or(1))])?
                .object("Item")?
                .obj("Range")?
                .int("Start")?;
            let end = paragraphs
                .call("Item", &[Arg::I32(i32::try_from(last).unwrap_or(1))])?
                .object("Item")?
                .obj("Range")?
                .int("End")?;
            s.document
                .call(
                    "Range",
                    &[
                        Arg::I32(i32::try_from(start).unwrap_or(0)),
                        Arg::I32(i32::try_from(end).unwrap_or(0)),
                    ],
                )?
                .object("Range")
        }
        Target::Find { text, occurrence } => find_range(s, text, *occurrence),
        Target::Text { .. } => Err(textspan::not_yet("Word")),
        other => Err(OfficeError::Unsupported(format!(
            "Word has no {} target; use document, paragraphs, find or selection",
            other.kind()
        ))),
    }
}

/// The paragraphs `from`-`to` of a document with `count` paragraphs, or the refusal (TC-07): a
/// number past the end is never moved onto the last paragraph, where the change would land
/// somewhere the model did not mean. Batches resolve their paragraph targets before the first
/// change ([`Pins::resolve`]), so a refused batch leaves the document untouched.
fn paragraph_bounds(from: u32, to: u32, count: i64) -> Result<(i64, i64), OfficeError> {
    let (first, last) = (i64::from(from), i64::from(to));
    let span = if from == to {
        format!("paragraph {from}")
    } else {
        format!("paragraphs {from}-{to}")
    };
    if first < 1 || last < 1 {
        return Err(OfficeError::InvalidArgument(format!(
            "{span}: paragraphs are numbered from 1"
        )));
    }
    if last < first {
        return Err(OfficeError::InvalidArgument(format!(
            "{span}: `to` must not be before `from`"
        )));
    }
    if last > count {
        let has = if count == 1 {
            "1 paragraph".to_owned()
        } else {
            format!("{count} paragraphs")
        };
        return Err(OfficeError::InvalidArgument(format!(
            "{span}: the document has {has} (read it again for the current numbers)"
        )));
    }
    Ok((first, last))
}

/// A range collapsed to where an insertion should happen.
fn collapsed(s: &Session, target: &Target, at: InsertAt) -> Result<Dispatch, OfficeError> {
    let range = range_of(s, target)?;
    match at {
        InsertAt::Replace => Ok(range),
        InsertAt::Before | InsertAt::Start => {
            range.call("Collapse", &[Arg::I32(WD_COLLAPSE_START)])?;
            Ok(range)
        }
        InsertAt::After | InsertAt::End => {
            range.call("Collapse", &[Arg::I32(WD_COLLAPSE_END)])?;
            Ok(range)
        }
    }
}

/// The n-th occurrence of `text`, using `Find.Execute` on a document-wide range.
fn find_range(s: &Session, text: &str, occurrence: u32) -> Result<Dispatch, OfficeError> {
    let range = s.document.obj("Content")?;
    let find = range.obj("Find")?;
    find.call("ClearFormatting", &[])?;
    find.put("Text", Arg::Str(text))?;
    find.put("Forward", Arg::Bool(true))?;
    find.put("Wrap", Arg::I32(0))?; // wdFindStop
    for _ in 0..occurrence.max(1) {
        let found = find.call("Execute", &[])?.value();
        if found.as_bool() != Some(true) {
            return Err(OfficeError::InvalidArgument(format!(
                "“{text}” is not in the document"
            )));
        }
    }
    // After a successful Execute the range *is* the match.
    Ok(range)
}

/// Short description of a target, for the step card.
fn describe(target: &Target) -> String {
    match target {
        Target::Selection => "the selection".into(),
        Target::Document => "the whole document".into(),
        Target::Paragraphs { from, to } if from == to => format!("paragraph {from}"),
        Target::Paragraphs { from, to } => format!("paragraphs {from}–{to}"),
        Target::Find { text, .. } => format!("“{text}”"),
        Target::Text { within, .. } => format!("text in {}", describe(within)),
        other => other.kind().to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------

/// Write text, optionally at a human rhythm, optionally styled.
///
/// `InsertAt::Replace` clears the range first; everything else collapses to an edge. The typed
/// path appends chunk by chunk through `Range.InsertAfter`, moving the range end each time so the
/// next chunk lands after the last — that is what makes the text appear letter by letter.
fn write_text(
    s: &Session,
    target: &Target,
    at: InsertAt,
    text: &str,
    style: Option<&str>,
    format: Option<&TextFormat>,
    ctx: &ApplyCtx<'_>,
) -> Result<Outcome, OfficeError> {
    let range = range_of(s, target)?;
    let mut text = text.to_owned();
    if at == InsertAt::Replace {
        // Replacing paragraphs replaces their text, not the mark that ends the last one: deleting
        // it joined the new text to the next paragraph ("P5 newP6", measured 2026-09-27).
        if matches!(target, Target::Paragraphs { .. }) {
            let end = range.int("End")?;
            if end > range.int("Start")? && char_at(s, end - 1).is_some_and(|c| c == "\r") {
                range.put("End", Arg::I32(i32::try_from(end - 1).unwrap_or(0)))?;
                while text.ends_with('\n') || text.ends_with('\r') {
                    text.pop();
                }
            }
        }
        range.call("Delete", &[])?;
    } else {
        let collapse = matches!(at, InsertAt::Before | InsertAt::Start);
        range.call(
            "Collapse",
            &[Arg::I32(if collapse {
                WD_COLLAPSE_START
            } else {
                WD_COLLAPSE_END
            })],
        )?;
    }
    // Word paragraphs end with \r; \n alone does not start a new paragraph.
    let mut text = text.replace("\r\n", "\r").replace('\n', "\r");
    // Markdown headings ("# ", "## ", "### ") become real Word headings: the markers are removed
    // here and the styles applied after writing. A model that writes a whole structured document
    // in one call (the natural thing to do) then still gets its headings.
    let headings = if style.is_none() {
        let (plain, levels) = markdown_headings(&text);
        text = plain;
        levels
    } else {
        Vec::new()
    };
    // Inline **bold** loses its markers and becomes real bold (2026-09-26: "**关键词：**" was
    // written literally into a paper).
    let (plain, bold) = markdown_bold(&text);
    text = plain;
    // Paragraph-level placements write paragraphs of their own. Without this, "end of the
    // document" lands before Word's final paragraph mark and joins the last paragraph — and a
    // heading style then restyles that whole merged paragraph (measured 2026-09-25).
    if own_paragraphs(target, at) {
        let pos = range.int("Start")?;
        if char_at(s, pos - 1).is_some_and(|c| c != "\r") {
            range.call("InsertAfter", &[Arg::Str("\r")])?;
            range.call("Collapse", &[Arg::I32(WD_COLLAPSE_END)])?;
        }
        let pos = range.int("Start")?;
        if !text.ends_with('\r') && char_at(s, pos).is_some_and(|c| c != "\r") {
            text.push('\r');
        }
    }
    let start = range.int("End").unwrap_or(0);

    let chunks = std::cell::Cell::new(0u32);
    let typed = crate::typing::run(
        &text,
        ctx.mode,
        ctx.control,
        ctx.progress,
        oa_office::pace::WORD_PAGE_CHARS_PER_SEC,
        |chunk| {
            range.call("InsertAfter", &[Arg::Str(chunk)])?;
            // InsertAfter extends the range; collapse so the next chunk appends rather than replaces.
            range.call("Collapse", &[Arg::I32(WD_COLLAPSE_END)])?;
            // About once a second keep the text being written on screen and painted.
            chunks.set(chunks.get() + 1);
            if chunks.get() % 10 == 0 && s.application.boolean("Visible").unwrap_or(false) {
                crate::view::center_word(s, &range);
            }
            Ok(())
        },
    )?;

    // Style and format apply to everything just written.
    let end = range.int("End").unwrap_or(start);
    if end > start {
        let written = s
            .document
            .call(
                "Range",
                &[
                    Arg::I32(i32::try_from(start).unwrap_or(0)),
                    Arg::I32(i32::try_from(end).unwrap_or(0)),
                ],
            )?
            .object("Range")?;
        match style {
            Some(style) => set_style(&written, style)?,
            None => {
                // New paragraphs inherit the style of the paragraph they were inserted after —
                // Word only switches to the "next" style when a person presses Enter. After the
                // title, every paragraph the agent wrote used to become "Title" (2026-09-26).
                if own_paragraphs(target, at) && inherits_display_style(&s.document, &written) {
                    let _ = written.put("Style", Arg::I32(WD_STYLE_NORMAL));
                }
                apply_heading_levels(&written, &headings);
            }
        }
        apply_bold_spans(s, start, end, &bold);
        if let Some(format) = format {
            format_text(&written, format)?;
        }
    }
    Ok(Outcome {
        chars: typed.chars,
        cancelled: typed.cancelled,
        affected: Some(describe(target)),
    })
}

/// Heading level (1..=3) of each paragraph of `text` (paragraphs split on `\r`) that is written as
/// a Markdown heading, with the markers removed from the returned text. `0` = not a heading.
fn markdown_headings(text: &str) -> (String, Vec<u8>) {
    let mut levels = Vec::new();
    let lines: Vec<String> = text
        .split('\r')
        .map(|line| {
            let trimmed = line.trim_start();
            let hashes = trimmed.chars().take_while(|c| *c == '#').count();
            let rest = &trimmed[hashes.min(trimmed.len())..];
            if (1..=3).contains(&hashes) && rest.starts_with(' ') && !rest.trim().is_empty() {
                levels.push(u8::try_from(hashes).unwrap_or(1));
                rest.trim().trim_end_matches('#').trim_end().to_owned()
            } else {
                levels.push(0);
                line.to_owned()
            }
        })
        .collect();
    (lines.join("\r"), levels)
}

/// `text` with Markdown `**bold**` markers removed, plus the bold spans as (offset, length) in
/// UTF-16 units (Word's character positions) of the returned text. A pair must close within the
/// same paragraph and enclose something; anything else is left as written.
fn markdown_bold(text: &str) -> (String, Vec<(i64, i64)>) {
    let mut out = String::with_capacity(text.len());
    let mut spans = Vec::new();
    let mut pos: i64 = 0; // UTF-16 offset in `out`
    let mut rest = text;
    while let Some(open) = rest.find("**") {
        let after = &rest[open + 2..];
        let close = after.find("**").filter(|c| *c > 0 && !after[..*c].contains('\r'));
        let Some(close) = close else {
            let keep = &rest[..open + 2];
            out.push_str(keep);
            pos += utf16_len(keep);
            rest = after;
            continue;
        };
        let before = &rest[..open];
        out.push_str(before);
        pos += utf16_len(before);
        let inner = &after[..close];
        out.push_str(inner);
        spans.push((pos, utf16_len(inner)));
        pos += utf16_len(inner);
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    (out, spans)
}

fn utf16_len(s: &str) -> i64 {
    i64::try_from(s.encode_utf16().count()).unwrap_or(0)
}

/// Bold the `spans` (offsets from `start`) of what was just written, clipped to `end`.
fn apply_bold_spans(s: &Session, start: i64, end: i64, spans: &[(i64, i64)]) {
    for (off, len) in spans {
        let (a, b) = (start + off, (start + off + len).min(end));
        if b <= a {
            continue;
        }
        let (Ok(a), Ok(b)) = (i32::try_from(a), i32::try_from(b)) else {
            continue;
        };
        if let Ok(r) = s
            .document
            .call("Range", &[Arg::I32(a), Arg::I32(b)])
            .and_then(|o| o.object("Range"))
        {
            if let Ok(font) = r.obj("Font") {
                let _ = font.put("Bold", Arg::I32(-1));
            }
        }
    }
}

/// Style the paragraphs of `written` whose `levels` entry is a heading level.
fn apply_heading_levels(written: &Dispatch, levels: &[u8]) {
    if !levels.iter().any(|l| *l > 0) {
        return;
    }
    let Ok(paragraphs) = written.obj("Paragraphs") else {
        return;
    };
    for (i, level) in levels.iter().enumerate() {
        if *level == 0 {
            continue;
        }
        let Ok(index) = i32::try_from(i + 1) else { return };
        if let Ok(p) = paragraphs
            .call("Item", &[Arg::I32(index)])
            .and_then(|o| o.object("Item"))
        {
            // wdStyleHeading1 = -2, Heading2 = -3, Heading3 = -4.
            let _ = p.put("Style", Arg::I32(-1 - i32::from(*level)));
        }
    }
}

/// Whether the first paragraph just written carries a display style it can only have inherited:
/// Title, Subtitle or a heading (the caller asked for no style).
fn inherits_display_style(document: &Dispatch, written: &Dispatch) -> bool {
    let name_of = |d: &Dispatch| d.obj("Style").and_then(|st| st.string("NameLocal")).ok();
    let Some(current) = written
        .obj("Paragraphs")
        .and_then(|ps| ps.call("Item", &[Arg::I32(1)]))
        .and_then(|o| o.object("Item"))
        .ok()
        .and_then(|p| name_of(&p))
    else {
        return false;
    };
    let Ok(styles) = document.obj("Styles") else {
        return false;
    };
    // Title, Subtitle, Heading 1..9 (WdBuiltinStyle).
    [-63, -75, -2, -3, -4, -5, -6, -7, -8, -9, -10].iter().any(|id| {
        styles
            .call("Item", &[Arg::I32(*id)])
            .and_then(|o| o.object("Item"))
            .and_then(|st| st.string("NameLocal"))
            .is_ok_and(|n| n == current)
    })
}

/// Whether `at` places the text as paragraph(s) of its own rather than inline: before/after a
/// paragraph-type target, or at the end of the whole document.
fn own_paragraphs(target: &Target, at: InsertAt) -> bool {
    match at {
        InsertAt::Before | InsertAt::After => matches!(target, Target::Document | Target::Paragraphs { .. }),
        InsertAt::End => matches!(target, Target::Document),
        InsertAt::Start | InsertAt::Replace => false,
    }
}

/// The character at document position `pos`, or `None` outside the document.
fn char_at(s: &Session, pos: i64) -> Option<String> {
    let (a, b) = (i32::try_from(pos).ok()?, i32::try_from(pos + 1).ok()?);
    if a < 0 {
        return None;
    }
    let r = s
        .document
        .call("Range", &[Arg::I32(a), Arg::I32(b)])
        .ok()?
        .object("Range")
        .ok()?;
    r.string("Text").ok().filter(|t| !t.is_empty())
}

/// `Range.Style = name`.
///
/// Word rejects a style name that does not exist in the document's language ("Heading 1" in a
/// Chinese Word is "标题 1"), so a failed name is retried against the built-in style id.
fn set_style(range: &Dispatch, style: &str) -> Result<(), OfficeError> {
    if range.put("Style", Arg::Str(style)).is_ok() {
        return Ok(());
    }
    if let Some(id) = builtin_style_id(style) {
        range.put("Style", Arg::I32(id))?;
        return Ok(());
    }
    Err(OfficeError::InvalidArgument(format!(
        "no style called “{style}” in this document"
    )))
}

/// `WdBuiltinStyle` ids for the styles an agent asks for by their English names.
///
/// Using the id instead of the name is what makes the same request work on a Word installed in any
/// language — the localized name is looked up by Word itself.
fn builtin_style_id(style: &str) -> Option<i32> {
    let key = style.trim().to_ascii_lowercase();
    let id = match key.as_str() {
        "normal" | "body" | "body text" => -1,
        "heading 1" | "h1" | "title 1" => -2,
        "heading 2" | "h2" => -3,
        "heading 3" | "h3" => -4,
        "heading 4" | "h4" => -5,
        "heading 5" | "h5" => -6,
        "heading 6" | "h6" => -7,
        "heading 7" | "h7" => -8,
        "heading 8" | "h8" => -9,
        "heading 9" | "h9" => -10,
        "title" => -63,
        "subtitle" => -75,
        "quote" | "block quote" => -85,
        "caption" => -35,
        "list paragraph" => -78,
        _ => return None,
    };
    Some(id)
}

/// Character formatting. The fields Word's driver sets are listed in `format_caps::WORD`; the
/// batch's preflight has refused every other field already, so none is dropped here.
fn format_text(range: &Dispatch, format: &TextFormat) -> Result<(), OfficeError> {
    format_caps::check_text(format, &WORD)?;
    let font = range.obj("Font")?;
    if let Some(name) = &format.font {
        font.put("Name", Arg::Str(name))?;
    }
    if let Some(size) = format.size {
        font.put("Size", Arg::F64(f64::from(size)))?;
    }
    if let Some(bold) = format.bold {
        font.put("Bold", Arg::I32(i32::from(bold)))?;
    }
    if let Some(italic) = format.italic {
        font.put("Italic", Arg::I32(i32::from(italic)))?;
    }
    if let Some(underline) = format.underline {
        let code = match underline.style() {
            UnderlineStyle::None => WD_UNDERLINE_NONE,
            UnderlineStyle::Single => WD_UNDERLINE_SINGLE,
            other => {
                return Err(OfficeError::Unsupported(format!(
                    "Word cannot set underline \"{other}\" yet; use true or false"
                )));
            }
        };
        font.put("Underline", Arg::I32(code))?;
    }
    if let Some(color) = format.color {
        // Word's Color property is a COLORREF (BGR), not RGB — the byte order is reversed.
        font.put("Color", Arg::I32(color.bgr()))?;
    }
    if let Some(highlight) = format.highlight {
        range.put("HighlightColorIndex", Arg::I32(highlight_index(highlight)))?;
    }
    Ok(())
}

/// `WdColorIndex` of a highlighter colour.
fn highlight_index(highlight: Highlight) -> i32 {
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
fn alignment_code(alignment: Alignment) -> i32 {
    match alignment {
        Alignment::Left => WD_ALIGN_LEFT,
        Alignment::Center => WD_ALIGN_CENTER,
        Alignment::Right => WD_ALIGN_RIGHT,
        Alignment::Justify => WD_ALIGN_JUSTIFY,
        Alignment::Distribute => WD_ALIGN_DISTRIBUTE,
    }
}

fn format_paragraph(range: &Dispatch, format: &ParagraphFormat) -> Result<(), OfficeError> {
    format_caps::check_paragraph(format, &WORD)?;
    let paragraphs = range.obj("ParagraphFormat")?;
    if let Some(alignment) = format.alignment {
        paragraphs.put("Alignment", Arg::I32(alignment_code(alignment)))?;
    }
    if let Some(line) = format.line_spacing {
        // `LineSpacingRule = wdLineSpaceMultiple (5)` makes LineSpacing a multiplier × 12 pt.
        paragraphs.put("LineSpacingRule", Arg::I32(5))?;
        paragraphs.put("LineSpacing", Arg::F64(f64::from(line) * 12.0))?;
    }
    if let Some(before) = format.space_before_pt {
        paragraphs.put("SpaceBefore", Arg::F64(f64::from(before)))?;
    }
    if let Some(after) = format.space_after_pt {
        paragraphs.put("SpaceAfter", Arg::F64(f64::from(after)))?;
    }
    if let Some(chars) = format.first_line_indent_chars {
        // Chinese typesetting indents by characters ("首行缩进 2 字符"); Word measures in points, so
        // the conversion goes through the paragraph's own font size — that is what a "character"
        // means here. A missing size falls back to Word's 12 pt default.
        let size = paragraphs
            .obj("Parent")
            .and_then(|p| p.obj("Font"))
            .and_then(|f| f.int("Size"))
            .map_or(12.0, |s| s as f64);
        paragraphs.put("FirstLineIndent", Arg::F64(f64::from(chars) * size))?;
    }
    if let Some(points) = format.left_indent_pt {
        paragraphs.put("LeftIndent", Arg::F64(f64::from(points)))?;
    }
    Ok(())
}

/// Bulleted / numbered list, or plain text when `numbered` is `None`.
fn list_format(range: &Dispatch, numbered: Option<bool>) -> Result<(), OfficeError> {
    let list = range.obj("ListFormat")?;
    match numbered {
        None => list.call("RemoveNumbers", &[])?,
        Some(false) => list.call("ApplyBulletDefault", &[])?,
        Some(true) => list.call("ApplyNumberDefault", &[])?,
    };
    Ok(())
}

/// Most matches one replace-all may touch. A replace-all is one opaque call: over a long document
/// it holds Word for minutes, and a wrong pattern rewrites every page at once.
const REPLACE_ALL_LIMIT: u32 = 500;
/// The same for patterns that change the document's structure (paragraph marks, breaks):
/// replacing `^p` with nothing merges every paragraph into one.
const STRUCTURAL_REPLACE_LIMIT: u32 = 50;

/// Word's special search codes that stand for structure rather than text.
fn is_structural(pattern: &str) -> bool {
    ["^p", "^13", "^m", "^12", "^b", "^n", "^14", "^l", "^11", "^w"]
        .iter()
        .any(|code| pattern.contains(code))
}

/// Replace `find_text` (the first match, or every match) and return how many were replaced.
fn find_replace(
    s: &Session,
    find_text: &str,
    replace: &str,
    match_case: bool,
    whole_word: bool,
    all: bool,
) -> Result<u32, OfficeError> {
    if find_text.is_empty() {
        return Err(OfficeError::InvalidArgument("the text to find is empty".into()));
    }
    // `^c` pastes whatever the user last copied — never what the model meant.
    if replace.contains("^c") {
        return Err(OfficeError::InvalidArgument(
            "“^c” (the clipboard) cannot be used in a replacement; write the text instead".into(),
        ));
    }
    let limit = if is_structural(find_text) || is_structural(replace) {
        STRUCTURAL_REPLACE_LIMIT
    } else {
        REPLACE_ALL_LIMIT
    };
    // Each search runs on a fresh document-wide range: `Find` narrows the range it runs on to the
    // match, so reusing one range would search only what the previous call found.
    let prepare = |range: &Dispatch| -> Result<Dispatch, OfficeError> {
        let find = range.obj("Find")?;
        find.call("ClearFormatting", &[])?;
        find.obj("Replacement")?.call("ClearFormatting", &[])?;
        find.put("Text", Arg::Str(find_text))?;
        find.obj("Replacement")?.put("Text", Arg::Str(replace))?;
        find.put("MatchCase", Arg::Bool(match_case))?;
        find.put("MatchWholeWord", Arg::Bool(whole_word))?;
        find.put("MatchWildcards", Arg::Bool(false))?;
        find.put("Forward", Arg::Bool(true))?;
        find.put("Wrap", Arg::I32(0))?; // wdFindStop: once through the document, no wrapping
        Ok(find)
    };
    let counter = s.document.obj("Content")?;
    let find = prepare(&counter)?;
    let mut matches = 0u32;
    while matches <= limit && find.call("Execute", &[])?.value().as_bool() == Some(true) {
        matches += 1;
    }
    if matches == 0 {
        return Err(OfficeError::InvalidArgument(format!(
            "“{find_text}” is not in the document"
        )));
    }
    if all && matches > limit {
        return Err(OfficeError::InvalidArgument(format!(
            "“{find_text}” occurs more than {limit} times; replace it in smaller parts (a paragraph range with write_text) or make the search more specific"
        )));
    }
    let range = s.document.obj("Content")?;
    let find = prepare(&range)?;
    // `Find.Execute(Replace:=wdReplaceAll (2) / wdReplaceOne (1))`: the 11th positional argument.
    let mode = if all { 2 } else { 1 };
    let missing = || Arg::Missing;
    find.call(
        "Execute",
        &[
            missing(),
            missing(),
            missing(),
            missing(),
            missing(),
            missing(),
            missing(),
            missing(),
            missing(),
            missing(),
            Arg::I32(mode),
        ],
    )?;
    Ok(if all { matches } else { 1 })
}

/// `Tables.Add` then fill the cells; the first row becomes a header when asked.
fn insert_table(
    s: &Session,
    target: &Target,
    at: InsertAt,
    rows: &[Vec<String>],
    header: bool,
    style: Option<&str>,
) -> Result<(), OfficeError> {
    if rows.is_empty() {
        return Err(OfficeError::InvalidArgument(
            "a table needs at least one row".into(),
        ));
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let range = collapsed(s, target, at)?;
    let table = s
        .document
        .obj("Tables")?
        .call(
            "Add",
            &[
                Arg::Obj(&range),
                Arg::I32(i32::try_from(rows.len()).unwrap_or(1)),
                Arg::I32(i32::try_from(columns).unwrap_or(1)),
            ],
        )?
        .object("Add")?;
    for (r, row) in rows.iter().enumerate() {
        for (c, value) in row.iter().enumerate() {
            if value.is_empty() {
                continue;
            }
            let cell = table
                .call(
                    "Cell",
                    &[
                        Arg::I32(i32::try_from(r + 1).unwrap_or(1)),
                        Arg::I32(i32::try_from(c + 1).unwrap_or(1)),
                    ],
                )?
                .object("Cell")?;
            cell.obj("Range")?.put("Text", Arg::Str(value))?;
        }
    }
    if header {
        // `Rows(1).HeadingFormat` repeats the row on every page — what a header row means in Word.
        if let Ok(first) = table
            .obj("Rows")
            .and_then(|r| r.call("Item", &[Arg::I32(1)])?.object("Item"))
        {
            let _ = first.put("HeadingFormat", Arg::Bool(true));
            let _ = first
                .obj("Range")
                .and_then(|r| r.obj("Font"))
                .and_then(|f| f.put("Bold", Arg::I32(1)));
        }
    }
    if let Some(style) = style {
        let _ = table.put("Style", Arg::Str(style));
    } else {
        // Without a style a Word table has no gridlines when printed; the built-in "Table Grid"
        // is the plain bordered table users expect.
        let _ = table.put("Style", Arg::Str("Table Grid"));
    }
    Ok(())
}

fn insert_image(
    s: &Session,
    target: &Target,
    at: InsertAt,
    path: &str,
    width_pt: Option<f32>,
) -> Result<(), OfficeError> {
    let range = collapsed(s, target, at)?;
    let shape = s
        .document
        .obj("InlineShapes")?
        .call(
            "AddPicture",
            &[
                Arg::Str(path),
                Arg::Bool(false),
                Arg::Bool(true),
                Arg::Obj(&range),
            ],
        )?
        .object("AddPicture")?;
    if let Some(width) = width_pt {
        // Lock the aspect ratio first, so setting the width scales the height with it.
        let _ = shape.put("LockAspectRatio", Arg::I32(-1));
        shape.put("Width", Arg::F64(f64::from(width)))?;
    }
    Ok(())
}

/// `TablesOfContents.Add` — the real Word table of contents, built from the heading styles.
///
/// This is why headings matter: a TOC is generated from `Heading 1..n`, so text written with those
/// styles turns into entries here. The field is updated immediately, otherwise it shows as empty
/// until the user presses F9.
fn insert_toc(s: &Session, target: &Target, levels: u8) -> Result<(), OfficeError> {
    if !(1..=9).contains(&levels) {
        return Err(OfficeError::InvalidArgument(format!(
            "insert_toc levels {levels} is out of range: 1-9"
        )));
    }
    let levels = i32::from(levels);
    let tocs = s.document.obj("TablesOfContents")?;
    // Asking for a table of contents twice must not produce two: refresh the one that exists.
    if tocs.int("Count")? > 0 {
        let toc = tocs.call("Item", &[Arg::I32(1)])?.object("Item")?;
        let _ = toc.put("LowerHeadingLevel", Arg::I32(levels));
        toc.call("Update", &[])?;
        return Ok(());
    }
    // The TOC gets a paragraph of its own before the target. Added straight onto a collapsed range
    // it would land inside the target paragraph — a heading's, typically — and take its style.
    let range = collapsed(s, target, InsertAt::Start)?;
    range.call("InsertParagraphBefore", &[])?;
    range.call("Collapse", &[Arg::I32(WD_COLLAPSE_START)])?;
    let _ = range.put("Style", Arg::I32(WD_STYLE_NORMAL));
    let toc = tocs
        .call(
            "Add",
            &[
                Arg::Obj(&range),
                Arg::Bool(true),  // UseHeadingStyles
                Arg::I32(1),      // UpperHeadingLevel
                Arg::I32(levels), // LowerHeadingLevel
            ],
        )?
        .object("Add")?;
    let _ = toc.call("Update", &[]);
    Ok(())
}

/// Delete every table of contents that overlaps `range` (see `EditOp::Delete`).
fn delete_tocs_within(s: &Session, range: &Dispatch) -> Result<(), OfficeError> {
    let (start, end) = (range.int("Start")?, range.int("End")?);
    let tocs = s.document.obj("TablesOfContents")?;
    // Backwards, so deleting one does not shift the indices still to visit.
    for i in (1..=tocs.int("Count")?).rev() {
        let toc = tocs
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")?;
        let r = toc.obj("Range")?;
        if r.int("Start")? < end && r.int("End")? > start {
            toc.call("Delete", &[])?;
        }
    }
    Ok(())
}

/// Primary header / footer text, and page numbers in the footer.
fn header_footer(
    s: &Session,
    header: Option<&str>,
    footer: Option<&str>,
    page_numbers: bool,
) -> Result<(), OfficeError> {
    let sections = s.document.obj("Sections")?;
    let count = sections.int("Count")?;
    for i in 1..=count {
        let section = sections
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")?;
        if let Some(text) = header {
            let range = section
                .obj("Headers")?
                .call("Item", &[Arg::I32(WD_HEADER_FOOTER_PRIMARY)])?
                .object("Item")?
                .obj("Range")?;
            range.put("Text", Arg::Str(text))?;
        }
        if footer.is_some() || page_numbers {
            let primary = section
                .obj("Footers")?
                .call("Item", &[Arg::I32(WD_HEADER_FOOTER_PRIMARY)])?
                .object("Item")?;
            let range = primary.obj("Range")?;
            range.put("Text", Arg::Str(footer.unwrap_or("")))?;
            if page_numbers {
                // A PAGE field, not a typed number: it renumbers itself as the document grows.
                range.call("Collapse", &[Arg::I32(WD_COLLAPSE_END)])?;
                s.document
                    .obj("Fields")?
                    .call("Add", &[Arg::Obj(&range), Arg::I32(WD_FIELD_PAGE)])?;
                let _ = range
                    .obj("ParagraphFormat")
                    .and_then(|p| p.put("Alignment", Arg::I32(WD_ALIGN_CENTER)));
            }
        }
    }
    Ok(())
}

/// The paper names Word's page setup takes.
const WORD_PAPERS: &str = "a3, a4, a5, b5, letter or legal";

/// `WdPaperSize` of a paper name.
fn paper_code(paper: &str) -> Result<i32, OfficeError> {
    Ok(match paper.trim().to_ascii_lowercase().as_str() {
        "letter" => 2,
        "legal" => 4,
        "a3" => 6,
        "a4" => 7,
        "a5" => 9,
        "b5" => 11,
        _ => {
            return Err(OfficeError::InvalidArgument(format!(
                "“{paper}” is not a paper size Word's page setup takes; use {WORD_PAPERS}"
            )));
        }
    })
}

fn page_setup(
    s: &Session,
    orientation: Option<Orientation>,
    paper: Option<&str>,
    margins_cm: Option<&[f32; 4]>,
) -> Result<(), OfficeError> {
    // Checked before the first change: an unknown paper must not leave the orientation changed.
    let paper = paper.map(paper_code).transpose()?;
    let setup = s.document.obj("PageSetup")?;
    if let Some(orientation) = orientation {
        let code = match orientation {
            Orientation::Landscape => WD_ORIENT_LANDSCAPE,
            Orientation::Portrait => WD_ORIENT_PORTRAIT,
        };
        setup.put("Orientation", Arg::I32(code))?;
    }
    if let Some(code) = paper {
        setup.put("PaperSize", Arg::I32(code))?;
    }
    if let Some([top, right, bottom, left]) = margins_cm {
        setup.put("TopMargin", Arg::F64(f64::from(top * POINTS_PER_CM)))?;
        setup.put("RightMargin", Arg::F64(f64::from(right * POINTS_PER_CM)))?;
        setup.put("BottomMargin", Arg::F64(f64::from(bottom * POINTS_PER_CM)))?;
        setup.put("LeftMargin", Arg::F64(f64::from(left * POINTS_PER_CM)))?;
    }
    Ok(())
}

/// Reveal a target in the window (the step card's "locate" button).
pub(crate) fn select(s: &Session, target: &Target) -> Result<(), OfficeError> {
    let range = range_of(s, target)?;
    range.call("Select", &[])?;
    let _ = s.window.call("ScrollIntoView", &[Arg::Obj(&range)]);
    Ok(())
}

/// One-line description of a batch, shown on the step card and fed back to the model.
fn summarize(ops: &[EditOp], chars: u64) -> String {
    if ops.len() == 1 {
        return match &ops[0] {
            EditOp::WriteText { .. } => format!("wrote {chars} characters"),
            EditOp::InsertToc { levels, .. } => format!("inserted a table of contents ({levels} levels)"),
            EditOp::InsertTable { rows, .. } => format!("inserted a {}-row table", rows.len()),
            EditOp::FindReplace { find, .. } => format!("replaced “{find}”"),
            EditOp::ApplyStyle { style, .. } => format!("applied the style “{style}”"),
            other => op_name(other).to_owned(),
        };
    }
    format!("{} changes, {chars} characters written", ops.len())
}

/// The place in the document an edit happened, to keep it in view (`crate::view`).
fn op_target(op: &EditOp) -> Option<&Target> {
    match op {
        EditOp::WriteText { target, .. }
        | EditOp::FormatText { target, .. }
        | EditOp::FormatParagraph { target, .. }
        | EditOp::ApplyStyle { target, .. }
        | EditOp::ListFormat { target, .. }
        | EditOp::InsertTable { target, .. }
        | EditOp::InsertImage { target, .. }
        | EditOp::InsertBreak { target, .. }
        | EditOp::InsertToc { target, .. }
        | EditOp::Comment { target, .. } => Some(target),
        _ => None,
    }
}

/// Operation name without its payload, for summaries.
fn op_name(op: &EditOp) -> &'static str {
    match op {
        EditOp::WriteText { .. } => "wrote text",
        EditOp::Delete { .. } => "deleted a range",
        EditOp::FormatText { .. } => "formatted text",
        EditOp::FormatParagraph { .. } => "formatted paragraphs",
        EditOp::ApplyStyle { .. } => "applied a style",
        EditOp::ListFormat { .. } => "changed list formatting",
        EditOp::FindReplace { .. } => "replaced text",
        EditOp::InsertTable { .. } => "inserted a table",
        EditOp::InsertImage { .. } => "inserted an image",
        EditOp::InsertBreak { .. } => "inserted a break",
        EditOp::InsertToc { .. } => "inserted a table of contents",
        EditOp::HeaderFooter { .. } => "set the header / footer",
        EditOp::PageSetup { .. } => "changed the page setup",
        EditOp::Comment { .. } => "added a comment",
        EditOp::TrackChanges { .. } => "switched tracked changes",
        EditOp::RunMacro { .. } => "ran a macro",
        EditOp::AddMacroModule { .. } => "added a VBA module",
        _ => "changed the document",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_headings_become_levels_and_lose_their_markers() {
        let (plain, levels) =
            markdown_headings("# 年度总结\r正文一段\r## 工作回顾\r### 细节 ###\r#不是标题\r#### 太深");
        assert_eq!(plain, "年度总结\r正文一段\r工作回顾\r细节\r#不是标题\r#### 太深");
        assert_eq!(levels, vec![1, 0, 2, 3, 0, 0]);
    }

    #[test]
    fn markdown_bold_loses_its_markers_and_keeps_utf16_spans() {
        let (plain, spans) = markdown_bold("**关键词：** 龙山文化\r普通 **粗** 与 ** 孤立");
        assert_eq!(plain, "关键词： 龙山文化\r普通 粗 与 ** 孤立");
        assert_eq!(spans, vec![(0, 4), (13, 1)]);
        let (plain, spans) = markdown_bold("跨段 **不\r闭合** 不算");
        assert_eq!(plain, "跨段 **不\r闭合** 不算");
        assert!(spans.is_empty());
    }

    #[test]
    fn text_without_markdown_is_left_alone() {
        let (plain, levels) = markdown_headings("第一段\r  第二段 # 井号在中间");
        assert_eq!(plain, "第一段\r  第二段 # 井号在中间");
        assert!(levels.iter().all(|l| *l == 0));
    }

    #[test]
    fn builtin_styles_cover_the_names_an_agent_uses() {
        assert_eq!(builtin_style_id("Heading 1"), Some(-2));
        assert_eq!(builtin_style_id("heading 3"), Some(-4));
        assert_eq!(builtin_style_id("H2"), Some(-3));
        assert_eq!(builtin_style_id("Title"), Some(-63));
        assert_eq!(builtin_style_id("Normal"), Some(-1));
        assert_eq!(
            builtin_style_id("我的自定义样式"),
            None,
            "an unknown name falls through to Word"
        );
    }

    #[test]
    fn highlight_names_map_to_word_indices() {
        let index = |name: &str| Highlight::parse(name).map(highlight_index);
        assert_eq!(index("yellow"), Ok(7));
        assert_eq!(index("None"), Ok(0));
        assert_eq!(index("green"), Ok(4), "green was always the bright green pen");
        assert_eq!(index("gray"), Ok(15));
        assert_eq!(index("dark_blue"), Ok(9));
        assert!(
            index("chartreuse").is_err(),
            "an unknown pen is refused, not ignored"
        );
    }

    #[test]
    fn excel_and_powerpoint_operations_are_not_word_operations() {
        let parse = |v: serde_json::Value| serde_json::from_value::<EditOp>(v).unwrap();
        assert!(word_supports(&parse(
            serde_json::json!({ "op": "insert_toc", "target": { "target": "document" } })
        )));
        assert!(!word_supports(&parse(
            serde_json::json!({ "op": "add_sheet", "name": "x" })
        )));
        assert!(!word_supports(&parse(
            serde_json::json!({ "op": "delete_slide", "index": 1 })
        )));
    }

    #[test]
    fn alignments_and_papers_map_to_word_constants_or_are_refused() {
        assert_eq!(alignment_code(Alignment::Left), 0);
        assert_eq!(alignment_code(Alignment::Justify), 3);
        assert_eq!(alignment_code(Alignment::Distribute), 4);
        assert_eq!(paper_code("A4").ok(), Some(7));
        assert_eq!(paper_code("letter").ok(), Some(2));
        let e = paper_code("foolscap").unwrap_err().to_string();
        assert!(e.contains("foolscap") && e.contains("a4"), "{e}");
    }

    #[test]
    fn paragraph_numbers_past_the_end_are_refused_not_moved_onto_the_last_one() {
        assert_eq!(paragraph_bounds(1, 10, 10).ok(), Some((1, 10)));
        assert_eq!(paragraph_bounds(4, 4, 10).ok(), Some((4, 4)));
        for (from, to) in [(50, 60), (10, 11), (11, 11)] {
            let e = paragraph_bounds(from, to, 10).unwrap_err();
            assert!(matches!(e, OfficeError::InvalidArgument(_)), "{e:?}");
            assert!(e.to_string().contains("the document has 10 paragraphs"), "{e}");
        }
        assert!(
            paragraph_bounds(2, 2, 1)
                .unwrap_err()
                .to_string()
                .contains("has 1 paragraph ")
        );
        assert!(
            paragraph_bounds(0, 3, 10)
                .unwrap_err()
                .to_string()
                .contains("numbered from 1")
        );
        assert!(
            paragraph_bounds(5, 3, 10)
                .unwrap_err()
                .to_string()
                .contains("must not be before")
        );
    }

    #[test]
    fn targets_describe_themselves_for_the_step_card() {
        assert_eq!(describe(&Target::Paragraphs { from: 3, to: 3 }), "paragraph 3");
        assert_eq!(describe(&Target::Paragraphs { from: 1, to: 4 }), "paragraphs 1–4");
        assert_eq!(describe(&Target::Document), "the whole document");
        assert_eq!(
            describe(&Target::Find {
                text: "abc".into(),
                occurrence: 1
            }),
            "“abc”"
        );
        assert_eq!(
            describe(&Target::Slide { index: 2 }),
            "slide",
            "no Rust debug output on the step card"
        );
    }

    #[test]
    fn a_batch_summary_says_what_happened() {
        let write = EditOp::WriteText {
            target: Target::Document,
            at: InsertAt::End,
            text: "x".into(),
            style: None,
            format: None,
        };
        assert_eq!(summarize(std::slice::from_ref(&write), 12), "wrote 12 characters");
        let toc = EditOp::InsertToc {
            target: Target::Document,
            levels: 3,
        };
        assert_eq!(summarize(&[toc], 0), "inserted a table of contents (3 levels)");
        assert_eq!(
            summarize(&[write.clone(), write], 5),
            "2 changes, 5 characters written"
        );
    }

    #[test]
    fn centimetres_convert_to_points() {
        // 2.54 cm is one inch, which is 72 points.
        assert!(
            (2.54 * POINTS_PER_CM - 72.0).abs() < 0.01,
            "{}",
            2.54 * POINTS_PER_CM
        );
    }
}
