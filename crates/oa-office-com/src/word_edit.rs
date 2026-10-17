//! Word editing (§8.2): turn [`EditOp`]s into Word object-model calls.
//!
//! Every batch runs inside one `UndoRecord`, so a whole step is one Ctrl+Z for the user — that is
//! what `Application.UndoRecord.StartCustomRecord` exists for, and it is why the batch is applied here
//! rather than one operation at a time from the agent.
//!
//! Only documented members are used (Microsoft's Word VBA reference): `Range.InsertAfter`,
//! `Range.Style`, `TablesOfContents.Add`, `Tables.Add`, `Find.Execute`, `Range.InsertBreak`,
//! `Sections.Headers`, `PageSetup`, `Paragraphs.Range.ListFormat` and so on. Character and
//! paragraph formatting live in [`crate::word_format`], the long-document vocabulary (styles,
//! numbering, sections, captions, references, notes, fields) in [`crate::word_layout`], the
//! Markdown `write_text` reads in [`crate::word_markdown`].
//!
//! Text can be written either instantly or at a human rhythm; the pacing lives in
//! [`crate::typing`], and the closure passed to it is the one object-model call that appends to a
//! range. That keeps "how fast" and "where" separate.

use oa_office::format_caps::{self, WORD};
use oa_office::textspan::{self, CharSpan, FindSpan, TextSpan};
use oa_office::vocab::TabLeader;
use oa_office::{
    BreakKind, Change, ChangeAction, EditOp, EditReport, InsertAt, OfficeError, Target, TextFormat, UndoToken,
};
use serde_json::json;

use crate::dispatch::{Arg, Dispatch};
use crate::session::{ApplyCtx, Session};
use crate::word_layout::{self, item};
use crate::word_markdown::{self, LineKind, TableSpan};
use crate::{word_format, word_markdown::Parsed};

/// `wdCollapseEnd` / `wdCollapseStart` (`WdCollapseDirection`).
const WD_COLLAPSE_START: i32 = 1;
const WD_COLLAPSE_END: i32 = 0;
/// `wdCharacter` (`WdUnits`).
const WD_CHARACTER: i32 = 1;
/// `wdStyleNormal` (`WdBuiltinStyle`): the Normal style whatever the UI language calls it.
const WD_STYLE_NORMAL: i32 = -1;
/// `wdStyleQuote`.
const WD_STYLE_QUOTE: i32 = -181;
/// `wdSeparateByTabs` (`WdTableFieldSeparator`).
const WD_SEPARATE_BY_TABS: i32 = 1;
/// `Range.Information(wdActiveEndSectionNumber)`.
const WD_ACTIVE_END_SECTION_NUMBER: i32 = 2;
/// Word's `Find.Text` takes at most this many characters.
const FIND_MAX_CHARS: usize = 255;

/// Apply a batch of operations inside one undo record.
pub(crate) fn apply(s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError> {
    // Everything that can be refused without changing the document is refused before the first
    // change: an Excel or PowerPoint operation, an unknown paper, a picture that is not one, a
    // table style the document lacks, a format Word cannot take.
    for (i, op) in ops.iter().enumerate() {
        preflight(s, op).map_err(|e| e.with_note(&format!("operation {}; nothing was changed", i + 1)))?;
    }
    format_caps::preflight(ops, &WORD)?;
    // Paragraph numbers name the document the model last read. Resolved one operation at a time,
    // "delete 4, delete 8" deleted 4 and then the old 9 (2026-09-26: 43 steps of deleting the wrong
    // paragraphs and writing them back). Word ranges move with the edits around them, so resolving
    // every target up front keeps each one on the text it named.
    let _pins = Pins::resolve(s, ops)?;
    // The field updates of earlier saves are below this batch on Word's undo stack.
    take_field_refreshes(s.id);
    let record = UndoRecord::start(&s.application, ctx.label);
    let before = record.is_active().then(|| fingerprint(&s.document));
    let mut chars = 0u64;
    let mut affected = Vec::new();
    let mut cancelled = false;
    let mut out = Collected::default();

    for (i, op) in ops.iter().enumerate() {
        if ctx.control.is_cancelled() {
            cancelled = true;
            break;
        }
        let outcome = match one(s, op, ctx, &mut out) {
            Ok(outcome) => outcome,
            // A half-applied batch invites the model to retry the whole of it, writing the first
            // half twice. Undo what this batch did so the document is as the model last saw it.
            // The first operation can have changed things before it refused (a relative size is
            // checked on the text already written): only then is there something of ours to undo,
            // and an undo of nothing would take back the user's own last step.
            Err(e)
                if record.is_active()
                    && e.is_rejection()
                    && (i > 0 || before.is_some_and(|b| b != fingerprint(&s.document))) =>
            {
                record.end();
                s.document.call("Undo", &[Arg::I32(1)])?;
                return Err(e.with_note("the whole edit was undone; the document is unchanged"));
            }
            Err(e) => return Err(e.with_note(&format!("operation {} ({})", i + 1, op.tag()))),
        };
        // Keep what the agent just edited in the middle of the window the user is watching.
        if outcome.affected.is_some()
            && let Some(range) = op.target().and_then(|t| range_of(s, t).ok())
        {
            crate::view::center_word(s, &range);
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
        changes: out.changes,
        warnings: out.warnings,
    })
}

/// What a batch changed, as counts: the length of the text and how many of each thing that an
/// operation adds or removes the document holds.
fn fingerprint(doc: &Dispatch) -> [i64; 16] {
    let count = |parent: &Dispatch, name: &str| parent.obj(name).and_then(|c| c.int("Count")).unwrap_or(-1);
    [
        doc.obj("Content").and_then(|c| c.int("End")).unwrap_or(-1),
        count(doc, "Paragraphs"),
        count(doc, "Tables"),
        count(doc, "Sections"),
        count(doc, "Fields"),
        count(doc, "Bookmarks"),
        count(doc, "Comments"),
        count(doc, "Revisions"),
        count(doc, "InlineShapes"),
        count(doc, "Shapes"),
        count(doc, "Footnotes"),
        count(doc, "Endnotes"),
        count(doc, "Styles"),
        count(doc, "ListTemplates"),
        count(doc, "TablesOfContents"),
        count(doc, "Hyperlinks"),
    ]
}

/// What a batch made and what it should tell besides.
#[derive(Default)]
struct Collected {
    changes: Vec<Change>,
    warnings: Vec<String>,
}

/// The checks of one operation that need the document but change nothing.
fn preflight(s: &Session, op: &EditOp) -> Result<(), OfficeError> {
    if !word_supports(op) {
        return Err(OfficeError::Unsupported(format!(
            "Word cannot do {}: it is not a Word operation",
            op.tag()
        )));
    }
    for format in op.text_formats() {
        word_format::check_word_text(format)?;
    }
    let slide_only = oa_office::pptkit::slide_only_fields(op);
    if !slide_only.is_empty() {
        return Err(OfficeError::InvalidArgument(format!(
            "{} in Word takes no {} (that places it on a PowerPoint slide); leave {} out",
            op.tag(),
            slide_only.join(", "),
            if slide_only.len() == 1 { "it" } else { "them" }
        )));
    }
    match op {
        EditOp::PageSetup {
            paper: Some(paper), ..
        }
        | EditOp::SectionSetup {
            paper: Some(paper), ..
        } => word_layout::paper_of(paper).map(drop),
        EditOp::InsertImage { path, .. } => check_picture(path),
        EditOp::InsertTable {
            style: Some(style), ..
        } if !is_table_grid(style) => match word_layout::find_style(&s.document, style) {
            Some(_) => Ok(()),
            None => Err(OfficeError::InvalidArgument(format!(
                "there is no table style “{style}” in this document; leave style out for a plain bordered table"
            ))),
        },
        EditOp::HeadingNumbering { .. } => op
            .numbering_levels()
            .unwrap_or(Ok(Vec::new()))
            .map(drop)
            .map_err(OfficeError::InvalidArgument),
        _ => Ok(()),
    }
}

/// A picture file Word may insert: a local file (a network path would hand the user's Windows
/// sign-in to that server) whose first bytes are those of a picture.
fn check_picture(path: &str) -> Result<(), OfficeError> {
    let trimmed = path.trim();
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return Err(OfficeError::InvalidArgument(format!(
            "{path} is on a network share; copy the picture to this computer first"
        )));
    }
    let p = std::path::Path::new(trimmed);
    if !p.is_absolute() {
        return Err(OfficeError::InvalidArgument(format!(
            "{path}: give the picture's full path"
        )));
    }
    if !p.is_file() {
        return Err(OfficeError::InvalidArgument(format!("there is no file {path}")));
    }
    let mut head = [0u8; 512];
    let n = std::fs::File::open(p)
        .and_then(|mut f| std::io::Read::read(&mut f, &mut head))
        .map_err(|e| OfficeError::InvalidArgument(format!("{path}: {e}")))?;
    if !crate::ppt_batch::looks_like_image(&head[..n]) {
        return Err(OfficeError::InvalidArgument(format!(
            "{path} is not a picture (PNG, JPEG, GIF, BMP, TIFF, EMF, WMF or SVG)"
        )));
    }
    Ok(())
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
            | EditOp::DefineStyle { .. }
            | EditOp::HeadingNumbering { .. }
            | EditOp::SectionSetup { .. }
            | EditOp::InsertCaption { .. }
            | EditOp::InsertCrossReference { .. }
            | EditOp::Bookmark { .. }
            | EditOp::Hyperlink { .. }
            | EditOp::InsertNote { .. }
            | EditOp::UpdateFields {}
            | EditOp::RunMacro { .. }
            | EditOp::AddMacroModule { .. }
    )
}

/// Undo a batch: Word's `Document.Undo` takes the number of *records* to roll back. The field
/// updates a save made after the batch ([`note_field_refresh`]) sit above it on Word's undo stack
/// and go first.
pub(crate) fn undo(s: &Session, token: &UndoToken) -> Result<(), OfficeError> {
    let count = match token {
        UndoToken::UndoGroup { count, .. } => i32::try_from(*count).unwrap_or(1),
        _ => 1,
    };
    let refreshes = i32::try_from(take_field_refreshes(s.id)).unwrap_or(0);
    s.document
        .call("Undo", &[Arg::I32(count.saturating_add(refreshes))])?;
    Ok(())
}

thread_local! {
    /// Per document: the undo records of field updates made by saves since the last batch.
    static FIELD_REFRESHES: std::cell::RefCell<std::collections::HashMap<oa_office::DocSession, u32>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// A save refreshed the fields inside an undo record of its own: one more step above the batch.
pub(crate) fn note_field_refresh(id: oa_office::DocSession) {
    FIELD_REFRESHES.with(|m| *m.borrow_mut().entry(id).or_insert(0) += 1);
}

fn take_field_refreshes(id: oa_office::DocSession) -> u32 {
    FIELD_REFRESHES.with(|m| m.borrow_mut().remove(&id).unwrap_or(0))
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

fn one(s: &Session, op: &EditOp, ctx: &ApplyCtx<'_>, out: &mut Collected) -> Result<Outcome, OfficeError> {
    let doc = &s.document;
    match op {
        EditOp::WriteText {
            target,
            at,
            text,
            style,
            format,
        } => write_text(s, target, *at, text, style.as_deref(), format.as_ref(), ctx, out),
        EditOp::Delete { target } => {
            // Backwards, so deleting one match does not move the next.
            for range in ranges_of(s, target)?.iter().rev() {
                // Word refuses `Range.Delete` over a table of contents (0x800A1710 "cannot edit
                // Range", measured 2026-09-25): the TOC is a field and goes through its own
                // `Delete` first.
                delete_tocs_within(s, range)?;
                range.call("Delete", &[])?;
            }
            Ok(Outcome::at(describe(target)))
        }
        EditOp::FormatText { target, format } => {
            let ranges = ranges_of(s, target)?;
            // Every new size is worked out (and checked) before the first one is set.
            let plans = ranges
                .iter()
                .map(|r| word_format::plan_size(r, format))
                .collect::<Result<Vec<_>, _>>()?;
            for (range, plan) in ranges.iter().zip(&plans) {
                word_format::format_range(range, format, plan)?;
            }
            Ok(Outcome::at(describe(target)))
        }
        EditOp::FormatParagraph { target, format } => {
            for range in ranges_of(s, target)? {
                word_format::apply_paragraph(&range.obj("ParagraphFormat")?, format)?;
            }
            Ok(Outcome::at(describe(target)))
        }
        EditOp::ApplyStyle { target, style } => {
            for range in ranges_of(s, target)? {
                set_style(&range, style)?;
            }
            Ok(Outcome::at(describe(target)))
        }
        EditOp::ListFormat { target, numbered } => {
            for range in ranges_of(s, target)? {
                list_format(&range, *numbered)?;
            }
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
            ..
        } => {
            out.changes
                .push(insert_table(s, target, *at, rows, *header, style.as_deref())?);
            Ok(Outcome::at(describe(target)))
        }
        EditOp::InsertImage {
            target,
            at,
            path,
            width_pt,
            ..
        } => {
            out.changes.push(insert_image(s, target, *at, path, *width_pt)?);
            Ok(Outcome::at(describe(target)))
        }
        EditOp::InsertBreak { target, kind, at } => {
            if let Some(change) = insert_break(s, target, *kind, at.unwrap_or(InsertAt::After))? {
                out.changes.push(change);
            }
            Ok(Outcome::at(describe(target)))
        }
        EditOp::InsertToc {
            target,
            levels,
            title,
            leader,
            figures,
        } => {
            let toc = TocSettings {
                levels: *levels,
                title: title.as_deref(),
                leader: *leader,
                figures: figures.as_deref(),
            };
            out.changes.push(insert_toc(s, target, &toc)?);
            Ok(Outcome::at(if figures.is_some() {
                "table of figures"
            } else {
                "table of contents"
            }))
        }
        EditOp::HeaderFooter {
            header,
            footer,
            page_numbers,
            section,
            which,
            link_to_previous,
        } => {
            let set = word_layout::HeaderFooterSettings {
                header: header.as_deref(),
                footer: footer.as_deref(),
                page_numbers: *page_numbers,
                section: *section,
                which: *which,
                link_to_previous: *link_to_previous,
            };
            out.changes
                .push(word_layout::header_footer(s, &set, &mut out.warnings)?);
            Ok(Outcome::at("header / footer"))
        }
        EditOp::PageSetup {
            orientation,
            paper,
            margins_cm,
            ..
        } => {
            let set = word_layout::SectionSettings {
                section: None,
                start: None,
                orientation: *orientation,
                paper: paper.as_deref(),
                size_cm: None,
                margins_cm: *margins_cm,
                gutter_cm: None,
                mirror_margins: None,
                columns: None,
                vertical_align: None,
                different_first_page: None,
                odd_even_pages: None,
                page_number_style: None,
                page_number_start: None,
            };
            word_layout::section_setup(s, &set)?;
            Ok(Outcome::at("page setup"))
        }
        EditOp::Comment { target, text } => {
            let range = range_of(s, target)?;
            doc.obj("Comments")?
                .call("Add", &[Arg::Obj(&range), Arg::Str(text)])?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::TrackChanges { on } => {
            doc.put("TrackRevisions", Arg::Bool(*on))?;
            Ok(Outcome::none())
        }
        EditOp::DefineStyle {
            name,
            kind,
            based_on,
            next,
            font,
            paragraph,
        } => {
            out.changes.push(word_layout::define_style(
                s,
                name,
                *kind,
                based_on.as_deref(),
                next.as_deref(),
                font.as_ref(),
                paragraph.as_ref(),
            )?);
            Ok(Outcome::at(format!("style “{name}”")))
        }
        EditOp::HeadingNumbering { .. } => {
            let levels = op
                .numbering_levels()
                .unwrap_or(Ok(Vec::new()))
                .map_err(OfficeError::InvalidArgument)?;
            out.changes.push(word_layout::heading_numbering(s, &levels)?);
            Ok(Outcome::at("heading numbering"))
        }
        EditOp::SectionSetup {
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
            let set = word_layout::SectionSettings {
                section: *section,
                start: *start,
                orientation: *orientation,
                paper: paper.as_deref(),
                size_cm: *size_cm,
                margins_cm: *margins_cm,
                gutter_cm: *gutter_cm,
                mirror_margins: *mirror_margins,
                columns: *columns,
                vertical_align: *vertical_align,
                different_first_page: *different_first_page,
                odd_even_pages: *odd_even_pages,
                page_number_style: *page_number_style,
                page_number_start: *page_number_start,
            };
            out.changes.push(word_layout::section_setup(s, &set)?);
            Ok(Outcome::at(match section {
                Some(n) => format!("section {n}"),
                None => "every section".into(),
            }))
        }
        EditOp::InsertCaption {
            target,
            label,
            text,
            position,
            chapter,
            bookmark,
        } => {
            let range = range_of(s, target)?;
            let set = word_layout::CaptionSettings {
                label,
                text: text.as_deref(),
                position: *position,
                chapter: *chapter,
                bookmark: bookmark.as_deref(),
            };
            out.changes.push(word_layout::insert_caption(s, &range, &set)?);
            Ok(Outcome::at(describe(target)))
        }
        EditOp::InsertCrossReference {
            target,
            at,
            bookmark,
            show,
        } => {
            let range = range_of(s, target)?;
            word_layout::without_mark(&range)?;
            word_layout::place(&range, at.unwrap_or(InsertAt::End))?;
            out.changes
                .push(word_layout::insert_cross_reference(s, &range, bookmark, *show)?);
            Ok(Outcome::at(describe(target)))
        }
        EditOp::Bookmark { target, name } => {
            let range = range_of(s, target)?;
            word_layout::without_mark(&range)?;
            out.changes.push(word_layout::add_bookmark(s, &range, name)?);
            Ok(Outcome::at(describe(target)))
        }
        EditOp::Hyperlink {
            target,
            url,
            bookmark,
        } => {
            let range = range_of(s, target)?;
            word_layout::without_mark(&range)?;
            out.changes.push(word_layout::add_hyperlink(
                s,
                &range,
                url.as_deref(),
                bookmark.as_deref(),
            )?);
            Ok(Outcome::at(describe(target)))
        }
        EditOp::InsertNote {
            target,
            text,
            endnote,
        } => {
            let range = range_of(s, target)?;
            word_layout::without_mark(&range)?;
            out.changes
                .push(word_layout::insert_note(s, &range, text, *endnote)?);
            Ok(Outcome::at(describe(target)))
        }
        EditOp::UpdateFields {} => {
            out.warnings.extend(word_layout::update_fields(doc)?.0);
            Ok(Outcome::at("fields"))
        }
        EditOp::RunMacro { name, args } => Ok(Outcome::at(crate::macro_ops::run(s, name, args)?)),
        EditOp::AddMacroModule {
            module,
            code,
            replace,
        } => Ok(Outcome::at(crate::macro_ops::add_module(
            &s.document,
            s.kind,
            module,
            code,
            *replace,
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
    /// For a text target that names a paragraph (or a cell): the label of `range`, which is then
    /// the container narrowed to that cell and paragraph, not the target's own place.
    narrowed: Option<String>,
}

/// Holds the batch's pinned ranges; dropping it unpins them.
struct Pins;

impl Pins {
    /// Pin every paragraphs target of the batch, and the paragraphs a text target narrows.
    fn resolve(s: &Session, ops: &[EditOp]) -> Result<Pins, OfficeError> {
        let mut pins = Vec::new();
        for target in ops.iter().filter_map(EditOp::target) {
            let paragraphs = match target {
                Target::Paragraphs { .. } => Some(target),
                Target::Text { within, .. } if matches!(**within, Target::Paragraphs { .. }) => {
                    Some(within.as_ref())
                }
                _ => None,
            };
            if let Some(target) = paragraphs {
                let range = range_of(s, target)?;
                let had_text = range.int("End")? > range.int("Start")?;
                pins.push(Pin {
                    target: std::ptr::from_ref(target),
                    range,
                    had_text,
                    narrowed: None,
                });
            }
            // "Paragraph 5 of the document" names the document the model last read, too.
            if let Some((within, span)) = target.text_span()
                && span.paragraph.is_some()
            {
                let (range, label) = narrow_to_paragraph(s, within, &span)?;
                let had_text = range.int("End")? > range.int("Start")?;
                pins.push(Pin {
                    target: std::ptr::from_ref(target),
                    range,
                    had_text,
                    narrowed: Some(label),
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
    pinned_where(target, false).map(|r| r.map(|(range, _)| range))
}

/// The pinned cell and paragraph of a text target, and the label that names them.
fn pinned_narrowed(target: &Target) -> Option<Result<(Dispatch, String), OfficeError>> {
    pinned_where(target, true)
}

fn pinned_where(target: &Target, narrowed: bool) -> Option<Result<(Dispatch, String), OfficeError>> {
    PINNED.with(|p| {
        let pins = p.borrow();
        let pin = pins
            .iter()
            .find(|pin| std::ptr::eq(pin.target, target) && pin.narrowed.is_some() == narrowed)?;
        Some((|| {
            let range = pin.range.obj("Duplicate")?;
            if pin.had_text && range.int("End")? <= range.int("Start")? {
                return Err(OfficeError::InvalidArgument(format!(
                    "{} no longer exists: an earlier operation in this edit deleted it",
                    describe(target)
                )));
            }
            Ok((range, pin.narrowed.clone().unwrap_or_default()))
        })())
    })
}

/// The `Range` a target denotes (exactly one place).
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
            let start = item(&paragraphs, first)?.obj("Range")?.int("Start")?;
            let end = item(&paragraphs, last)?.obj("Range")?.int("End")?;
            word_format::doc_range(&s.document, start, end)
        }
        Target::Find { text, occurrence } => {
            let find = FindSpan {
                text: text.clone(),
                occurrence: *occurrence,
                all: false,
                match_case: false,
                whole_word: false,
            };
            let content = s.document.obj("Content")?;
            let mut hits = find_in(&content, &find, "the document")?;
            hits.pop()
                .ok_or_else(|| OfficeError::Com("the match was lost".into()))
        }
        Target::Text { .. } => {
            let mut ranges = ranges_of(s, target)?;
            if ranges.len() > 1 {
                return Err(OfficeError::InvalidArgument(format!(
                    "the text target selects {} places (find.all); this operation needs one — give find.occurrence instead",
                    ranges.len()
                )));
            }
            ranges
                .pop()
                .ok_or_else(|| OfficeError::Com("the text target selected nothing".into()))
        }
        other => Err(OfficeError::Unsupported(format!(
            "Word has no {} target; use document, paragraphs, find, text or selection",
            other.kind()
        ))),
    }
}

/// The ranges a target denotes, for a read (`ReadQuery::Format`): one, or every match of a text
/// target's `find.all`.
pub(crate) fn target_ranges(s: &Session, target: &Target) -> Result<Vec<Dispatch>, OfficeError> {
    target.validate().map_err(OfficeError::InvalidArgument)?;
    ranges_of(s, target)
}

/// The ranges a target denotes: one, or every match of a text target's `find.all`.
fn ranges_of(s: &Session, target: &Target) -> Result<Vec<Dispatch>, OfficeError> {
    match target.text_span() {
        Some((within, span)) => text_ranges(s, target, within, &span),
        None => Ok(vec![range_of(s, target)?]),
    }
}

/// The container of a text target narrowed to its cell and paragraph, with the label that names
/// them. A batch resolves these two steps before its first change ([`Pins::resolve`]): their
/// numbers name the document as the model last read it.
fn narrow_to_paragraph(
    s: &Session,
    within: &Target,
    span: &TextSpan,
) -> Result<(Dispatch, String), OfficeError> {
    let mut range = range_of(s, within)?;
    let mut label = describe(within);
    if let Some([row, column]) = span.cell {
        let tables = range.obj("Tables")?;
        if tables.int("Count")? == 0 {
            return Err(OfficeError::InvalidArgument(format!(
                "cell [{row}, {column}]: {label} holds no table"
            )));
        }
        let table = item(&tables, 1)?;
        let rows = table.obj("Rows")?.int("Count")?;
        let columns = table.obj("Columns")?.int("Count")?;
        if i64::from(row) > rows || i64::from(column) > columns {
            return Err(OfficeError::InvalidArgument(format!(
                "cell [{row}, {column}]: the table in {label} has {rows} rows and {columns} columns"
            )));
        }
        range = table
            .call(
                "Cell",
                &[
                    Arg::I32(i32::try_from(row).unwrap_or(1)),
                    Arg::I32(i32::try_from(column).unwrap_or(1)),
                ],
            )?
            .object("Cell")?
            .obj("Range")?;
        word_layout::without_mark(&range)?;
        label = format!("cell [{row}, {column}]");
    }
    if let Some(n) = span.paragraph {
        (range, label) = narrow_step(&range, &label, "Paragraphs", "paragraph", n)?;
    }
    Ok((range, label))
}

/// Part `n` of a collection of `range` (paragraphs, sentences, words), refused past the end.
fn narrow_step(
    range: &Dispatch,
    label: &str,
    collection: &str,
    what: &str,
    n: u32,
) -> Result<(Dispatch, String), OfficeError> {
    let parts = range.obj(collection)?;
    let count = parts.int("Count")?;
    if i64::from(n) > count {
        return Err(OfficeError::InvalidArgument(format!(
            "{what} {n}: {label} has {count} {what}{}",
            if count == 1 { "" } else { "s" }
        )));
    }
    let part = item(&parts, i64::from(n))?.obj("Range")?;
    word_layout::without_mark(&part)?;
    Ok((part, format!("{what} {n} of {label}")))
}

/// A text target narrowed step by step: container, cell, paragraph, sentence, word, find, chars.
/// Every number is checked against the real count first; the refusal names it.
fn text_ranges(
    s: &Session,
    target: &Target,
    within: &Target,
    span: &TextSpan,
) -> Result<Vec<Dispatch>, OfficeError> {
    let (mut range, mut label) = match pinned_narrowed(target) {
        Some(pin) => pin?,
        None => narrow_to_paragraph(s, within, span)?,
    };
    for (n, collection, what) in [
        (span.sentence, "Sentences", "sentence"),
        (span.word, "Words", "word"),
    ] {
        let Some(n) = n else { continue };
        (range, label) = narrow_step(&range, &label, collection, what, n)?;
    }
    let mut ranges = vec![range];
    if let Some(find) = &span.find {
        ranges = find_in(&ranges[0], find, &label)?;
    }
    if let Some(chars) = span.chars {
        ranges = vec![chars_in(&ranges[0], chars)?];
    }
    Ok(ranges)
}

/// The matches of `find` inside `container`, picked as `find` says (one occurrence, or all).
///
/// `Find` runs on a duplicate with every option set explicitly — Word keeps `Find` settings
/// between calls (wildcards switched on by the user would turn "[1]" into a pattern) — and each
/// match is checked to end inside the container.
fn find_in(container: &Dispatch, find: &FindSpan, label: &str) -> Result<Vec<Dispatch>, OfficeError> {
    if find.text.chars().count() > FIND_MAX_CHARS {
        return Err(OfficeError::InvalidArgument(format!(
            "the text to find is longer than {FIND_MAX_CHARS} characters (Word's limit); search for a shorter part of it that occurs once"
        )));
    }
    // `^` starts Word's special codes (^p, ^t); a literal caret is `^^`.
    let pattern = find.text.replace('^', "^^");
    let end = container.int("End")?;
    let mut pos = container.int("Start")?;
    let want = if find.all {
        textspan::MAX_HITS + 1
    } else {
        usize::try_from(find.occurrence).unwrap_or(usize::MAX)
    };
    let mut hits = Vec::new();
    while hits.len() < want {
        let r = container.obj("Duplicate")?;
        r.put("Start", Arg::I32(i32::try_from(pos).unwrap_or(0)))?;
        let f = r.obj("Find")?;
        f.call("ClearFormatting", &[])?;
        f.put("Text", Arg::Str(&pattern))?;
        f.put("Forward", Arg::Bool(true))?;
        f.put("Wrap", Arg::I32(0))?; // wdFindStop
        f.put("Format", Arg::Bool(false))?;
        f.put("MatchCase", Arg::Bool(find.match_case))?;
        f.put("MatchWholeWord", Arg::Bool(find.whole_word))?;
        f.put("MatchWildcards", Arg::Bool(false))?;
        f.put("MatchSoundsLike", Arg::Bool(false))?;
        f.put("MatchAllWordForms", Arg::Bool(false))?;
        if f.call("Execute", &[])?.value().as_bool() != Some(true) {
            break;
        }
        let (a, b) = (r.int("Start")?, r.int("End")?);
        if b > end || b <= a || a < pos {
            break;
        }
        hits.push(r);
        pos = b;
    }
    let picked = textspan::select_hits(hits.len(), find).map_err(|m| {
        OfficeError::InvalidArgument(if hits.is_empty() {
            format!("“{}” is not in {label}", find.text)
        } else {
            format!("{m} in {label}")
        })
    })?;
    Ok(hits
        .into_iter()
        .enumerate()
        .filter(|(i, _)| picked.contains(i))
        .map(|(_, r)| r)
        .collect())
}

/// Characters `start..start+len` of `range`, counted as Word moves (a surrogate pair — an emoji —
/// is one character, measured 2026-10-09), refused when the text is shorter. The mark that ends a
/// paragraph or a cell is not counted: `document.read` does not show it, so a span that reaches it
/// is one past the text and is refused rather than moved onto the mark.
fn chars_in(range: &Dispatch, chars: CharSpan) -> Result<Dispatch, OfficeError> {
    let bounded = range.obj("Duplicate")?;
    let full = bounded.string("Text").unwrap_or_default();
    if full.ends_with(['\r', '\u{7}', '\u{c}']) {
        bounded.call("MoveEnd", &[Arg::I32(WD_CHARACTER), Arg::I32(-1)])?;
    }
    let text = bounded.string("Text").unwrap_or_default();
    // The same check and message as everywhere else characters are counted.
    textspan::chars_to_utf16(&text, chars).map_err(OfficeError::InvalidArgument)?;
    let bound = bounded.int("End")?;
    let r = bounded.obj("Duplicate")?;
    r.call("Collapse", &[Arg::I32(WD_COLLAPSE_START)])?;
    let start = i32::try_from(chars.start).unwrap_or(i32::MAX);
    let len = i32::try_from(chars.len).unwrap_or(i32::MAX);
    if start > 0 {
        let moved = r
            .call("Move", &[Arg::I32(WD_CHARACTER), Arg::I32(start)])?
            .value()
            .as_i64()
            .unwrap_or(0);
        if moved != i64::from(start) {
            return Err(OfficeError::InvalidArgument(format!(
                "chars start {start}: only {moved} characters could be passed"
            )));
        }
    }
    let moved = r
        .call("MoveEnd", &[Arg::I32(WD_CHARACTER), Arg::I32(len)])?
        .value()
        .as_i64()
        .unwrap_or(0);
    if moved != i64::from(len) || r.int("End")? > bound {
        return Err(OfficeError::InvalidArgument(format!(
            "chars {}..{}: the text has {} characters",
            chars.start,
            u64::from(chars.start) + u64::from(chars.len),
            text.chars().count()
        )));
    }
    Ok(r)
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

/// Short description of a target, for the step card.
fn describe(target: &Target) -> String {
    match target {
        Target::Selection => "the selection".into(),
        Target::Document => "the whole document".into(),
        Target::Paragraphs { from, to } if from == to => format!("paragraph {from}"),
        Target::Paragraphs { from, to } => format!("paragraphs {from}–{to}"),
        Target::Find { text, .. } => format!("“{text}”"),
        Target::Text { within, find, .. } => match find {
            Some(f) => format!("“{}” in {}", f.text, describe(within)),
            None => format!("text in {}", describe(within)),
        },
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
#[allow(clippy::too_many_arguments)]
fn write_text(
    s: &Session,
    target: &Target,
    at: InsertAt,
    text: &str,
    style: Option<&str>,
    format: Option<&TextFormat>,
    ctx: &ApplyCtx<'_>,
    out: &mut Collected,
) -> Result<Outcome, OfficeError> {
    if target.is_text() {
        let ranges = ranges_of(s, target)?;
        if ranges.len() > 1 {
            return write_at_every_match(target, &ranges, at, text, format);
        }
    }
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
        // "At the end of paragraph 3" is before its paragraph mark: collapsing the whole
        // paragraph's range to its end lands at the start of paragraph 4 (word.json defect).
        if at == InsertAt::End && matches!(target, Target::Paragraphs { .. }) {
            let end = range.int("End")?;
            if end > range.int("Start")? && char_at(s, end - 1).is_some_and(|c| c == "\r") {
                range.put("End", Arg::I32(i32::try_from(end - 1).unwrap_or(0)))?;
            }
        }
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
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    // Markdown (headings, lists, quotes, tables) becomes real Word structure when no style is
    // given: the markers are removed here and the styles applied after writing. A model that
    // writes a whole structured document in one call (the natural thing to do) then still gets
    // its headings.
    let parsed = if style.is_none() {
        word_markdown::parse(&text)
    } else {
        let lines: Vec<String> = text.split('\r').map(str::to_owned).collect();
        Parsed {
            kinds: vec![LineKind::Body; lines.len()],
            lines,
            tables: Vec::new(),
        }
    };
    // Inline **bold** loses its markers and becomes real bold (2026-09-26: "**关键词：**" was
    // written literally into a paper).
    let (mut text, bold) = markdown_bold(&parsed.text());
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
        let written = word_format::sub_range(&range, start, end)?;
        match style {
            Some(style) => set_style(&written, style)?,
            None => {
                // New paragraphs inherit the style of the paragraph they were inserted after —
                // Word only switches to the "next" style when a person presses Enter. After the
                // title, every paragraph the agent wrote used to become "Title" (2026-09-26).
                if own_paragraphs(target, at) && inherits_display_style(&s.document, &written) {
                    let _ = written.put("Style", Arg::I32(WD_STYLE_NORMAL));
                }
                apply_kinds(&written, &parsed.kinds)?;
            }
        }
        apply_bold_spans(&written, start, end, &bold);
        if let Some(format) = format {
            let plan = word_format::plan_size(&written, format)?;
            word_format::format_range(&written, format, &plan)?;
        }
        // Tables last: converting text to a table changes the paragraphs after it. A typed write
        // the user stopped may have left a table half written: it stays text.
        let tables = if typed.cancelled {
            Vec::new()
        } else {
            table_ranges(&written, &parsed.tables)?
        };
        for (span, (a, b)) in parsed.tables.iter().zip(tables).rev() {
            let table = word_format::sub_range(&written, a, b)?
                .call(
                    "ConvertToTable",
                    &[
                        Arg::I32(WD_SEPARATE_BY_TABS),
                        Arg::I32(i32::try_from(span.rows).unwrap_or(1)),
                        Arg::I32(i32::try_from(span.columns).unwrap_or(1)),
                    ],
                )?
                .object("ConvertToTable")?;
            style_table(&table, true, None);
            out.changes.push(table_change(&s.document, &table)?);
        }
    }
    Ok(Outcome {
        chars: typed.chars,
        cancelled: typed.cancelled,
        affected: Some(describe(target)),
    })
}

/// `write_text` at every match of a text target's `find.all`: plain text, last match first.
fn write_at_every_match(
    target: &Target,
    ranges: &[Dispatch],
    at: InsertAt,
    text: &str,
    format: Option<&TextFormat>,
) -> Result<Outcome, OfficeError> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    let mut chars = 0u64;
    for range in ranges.iter().rev() {
        word_layout::place(range, at)?;
        range.put("Text", Arg::Str(&text))?;
        chars += text.chars().count() as u64;
        if let Some(format) = format {
            let plan = word_format::plan_size(range, format)?;
            word_format::format_range(range, format, &plan)?;
        }
    }
    Ok(Outcome {
        chars,
        cancelled: false,
        affected: Some(describe(target)),
    })
}

/// Give the written paragraphs the structure their Markdown asked for: heading and quote styles,
/// lists (one list per run of consecutive items, nested by level).
fn apply_kinds(written: &Dispatch, kinds: &[LineKind]) -> Result<(), OfficeError> {
    if !kinds.iter().any(|k| *k != LineKind::Body) {
        return Ok(());
    }
    let paragraphs = written.obj("Paragraphs")?;
    let count = usize::try_from(paragraphs.int("Count")?).unwrap_or(0);
    let para = |i: usize| item(&paragraphs, i64::try_from(i + 1).unwrap_or(1));
    let mut i = 0;
    while i < kinds.len().min(count) {
        match kinds[i] {
            LineKind::Heading(level) => {
                // wdStyleHeading1 = -2 … Heading6 = -7.
                para(i)?.put("Style", Arg::I32(-1 - i32::from(level)))?;
                i += 1;
            }
            LineKind::Quote => {
                para(i)?.put("Style", Arg::I32(WD_STYLE_QUOTE))?;
                i += 1;
            }
            LineKind::Bullet(_) | LineKind::Numbered(_) => {
                let numbered = matches!(kinds[i], LineKind::Numbered(_));
                let mut j = i;
                while j < kinds.len().min(count)
                    && matches!(
                        (kinds[j], numbered),
                        (LineKind::Numbered(_), true) | (LineKind::Bullet(_), false)
                    )
                {
                    j += 1;
                }
                let a = para(i)?.obj("Range")?.int("Start")?;
                let b = para(j - 1)?.obj("Range")?.int("End")?;
                list_format(&word_format::sub_range(written, a, b)?, Some(numbered))?;
                for (k, kind) in kinds.iter().enumerate().take(j).skip(i) {
                    if let LineKind::Bullet(level) | LineKind::Numbered(level) = kind
                        && *level > 1
                    {
                        para(k)?
                            .obj("Range")?
                            .obj("ListFormat")?
                            .put("ListLevelNumber", Arg::I32(i32::from(*level)))?;
                    }
                }
                i = j;
            }
            LineKind::Body | LineKind::TableRow => i += 1,
        }
    }
    Ok(())
}

/// Main-text positions `(start, end)` of the rows of each table, read before any is converted.
fn table_ranges(written: &Dispatch, tables: &[TableSpan]) -> Result<Vec<(i64, i64)>, OfficeError> {
    if tables.is_empty() {
        return Ok(Vec::new());
    }
    let paragraphs = written.obj("Paragraphs")?;
    tables
        .iter()
        .map(|t| {
            let first = item(&paragraphs, i64::try_from(t.first + 1).unwrap_or(1))?;
            let last = item(&paragraphs, i64::try_from(t.first + t.rows).unwrap_or(1))?;
            Ok((first.obj("Range")?.int("Start")?, last.obj("Range")?.int("End")?))
        })
        .collect()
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
fn apply_bold_spans(written: &Dispatch, start: i64, end: i64, spans: &[(i64, i64)]) {
    for (off, len) in spans {
        let (a, b) = (start + off, (start + off + len).min(end));
        if b <= a {
            continue;
        }
        if let Ok(r) = word_format::sub_range(written, a, b)
            && let Ok(font) = r.obj("Font")
        {
            let _ = font.put("Bold", Arg::I32(-1));
        }
    }
}

/// Whether the first paragraph just written carries a display style it can only have inherited:
/// Title, Subtitle or a heading (the caller asked for no style).
fn inherits_display_style(document: &Dispatch, written: &Dispatch) -> bool {
    let name_of = |d: &Dispatch| d.obj("Style").and_then(|st| st.string("NameLocal")).ok();
    let Some(current) = written
        .obj("Paragraphs")
        .and_then(|ps| item(&ps, 1))
        .ok()
        .and_then(|p| name_of(&p))
    else {
        return false;
    };
    // Title, Subtitle, Heading 1..9 (WdBuiltinStyle).
    [-63, -75, -2, -3, -4, -5, -6, -7, -8, -9, -10].iter().any(|id| {
        word_layout::builtin(document, *id)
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
    if pos < 0 {
        return None;
    }
    let r = word_format::doc_range(&s.document, pos, pos + 1).ok()?;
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
        "no style called “{style}” in this document (define_style creates one)"
    )))
}

/// `WdBuiltinStyle` ids for the styles an agent asks for by their English (or Chinese) names.
///
/// Using the id instead of the name is what makes the same request work on a Word installed in any
/// language — the localized name is looked up by Word itself. Values read from Word 2021's type
/// library: List Paragraph is -180 and Quote -181 (-78 and -85 are Body Text First Indent and
/// Block Text, which the table used to name wrongly).
pub(crate) fn builtin_style_id(style: &str) -> Option<i32> {
    let key: String = style
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, ' ' | '_' | '-' | '\u{3000}'))
        .collect();
    let level = |prefix: &str| -> Option<i32> {
        key.strip_prefix(prefix)
            .and_then(|n| n.parse::<i32>().ok())
            .filter(|n| (1..=9).contains(n))
    };
    if let Some(n) = level("heading").or_else(|| level("标题")).or_else(|| level("h")) {
        return Some(-1 - n);
    }
    if let Some(n) = level("toc").or_else(|| level("目录")) {
        return Some(-19 - n);
    }
    let id = match key.as_str() {
        "normal" | "body" | "bodytext" | "正文" => -1,
        "title" | "标题" => -63,
        "subtitle" | "副标题" => -75,
        "caption" | "题注" => -35,
        "quote" | "引用" => -181,
        "intensequote" | "明显引用" => -182,
        "blocktext" | "blockquote" | "文本块" => -85,
        "listparagraph" | "列表段落" => -180,
        "header" | "页眉" => -32,
        "footer" | "页脚" => -33,
        "footnotetext" | "脚注文本" => -30,
        "endnotetext" | "尾注文本" => -44,
        "tableoffigures" | "图表目录" => -36,
        "hyperlink" | "超链接" => -86,
        "nospacing" | "无间隔" => -158,
        _ => return None,
    };
    Some(id)
}

/// Bulleted / numbered list, or plain text when `numbered` is `None`.
///
/// `ApplyBulletDefault` / `ApplyNumberDefault` toggle: on paragraphs that already have that kind
/// of list they remove it (word.json defect: asking twice removed the numbers). So nothing
/// happens when every paragraph already is what was asked, and a mixed range is cleared first.
fn list_format(range: &Dispatch, numbered: Option<bool>) -> Result<(), OfficeError> {
    let list = range.obj("ListFormat")?;
    let Some(numbered) = numbered else {
        list.call("RemoveNumbers", &[])?;
        return Ok(());
    };
    // WdListType: 2 bullets, 6 picture bullets; 1, 3, 4, 5 numbers.
    let wanted = |t: i64| {
        if numbered {
            matches!(t, 1 | 3 | 4 | 5)
        } else {
            matches!(t, 2 | 6)
        }
    };
    let paragraphs = range.obj("Paragraphs")?;
    let mut all = true;
    let mut any = false;
    for i in 1..=paragraphs.int("Count")? {
        let t = item(&paragraphs, i)?
            .obj("Range")?
            .obj("ListFormat")?
            .int("ListType")?;
        all &= wanted(t);
        any |= t != 0;
    }
    if all {
        return Ok(());
    }
    if any {
        list.call("RemoveNumbers", &[])?;
    }
    if numbered {
        list.call("ApplyNumberDefault", &[])?;
    } else {
        list.call("ApplyBulletDefault", &[])?;
    }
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
    if find_text.chars().count() > FIND_MAX_CHARS || replace.chars().count() > FIND_MAX_CHARS {
        return Err(OfficeError::InvalidArgument(format!(
            "find_replace: Word finds and replaces at most {FIND_MAX_CHARS} characters at a time; use write_text on the paragraph instead"
        )));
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
        find.put("Format", Arg::Bool(false))?;
        find.put("MatchCase", Arg::Bool(match_case))?;
        find.put("MatchWholeWord", Arg::Bool(whole_word))?;
        find.put("MatchWildcards", Arg::Bool(false))?;
        find.put("MatchSoundsLike", Arg::Bool(false))?;
        find.put("MatchAllWordForms", Arg::Bool(false))?;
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

/// "Table Grid" in the names Word gives it: English, and the Chinese, Japanese and Korean UI.
fn is_table_grid(style: &str) -> bool {
    matches!(
        oa_office::values::normalize_name(style).as_str(),
        "table_grid" | "tablegrid" | "网格型" | "表_(格子)" | "표_눈금"
    )
}

/// Header row and borders of a new table. `style`: the table style asked for (checked to exist
/// before the batch started); left out, the plain bordered "Table Grid" — and where Word does not
/// take that name (a localized Word calls it 网格型), every border switched on, so the table never
/// prints without lines.
fn style_table(table: &Dispatch, header: bool, style: Option<&str>) {
    if header && let Ok(first) = table.obj("Rows").and_then(|r| item(&r, 1)) {
        // `Rows(1).HeadingFormat` repeats the row on every page — what a header row means in Word.
        let _ = first.put("HeadingFormat", Arg::Bool(true));
        let _ = first
            .obj("Range")
            .and_then(|r| r.obj("Font"))
            .and_then(|f| f.put("Bold", Arg::I32(-1)));
    }
    // Cells do not take the body's first-line indent.
    if let Ok(pf) = table.obj("Range").and_then(|r| r.obj("ParagraphFormat")) {
        let _ = pf.put("CharacterUnitFirstLineIndent", Arg::F64(0.0));
        let _ = pf.put("FirstLineIndent", Arg::F64(0.0));
    }
    let named = match style {
        Some(style) if !is_table_grid(style) => table.put("Style", Arg::Str(style)).is_ok(),
        _ => table.put("Style", Arg::Str("Table Grid")).is_ok(),
    };
    let bordered = table
        .obj("Borders")
        .and_then(|b| b.int("InsideLineStyle"))
        .is_ok_and(|s| s != 0);
    if !named || !bordered {
        let _ = table.obj("Borders").and_then(|b| b.put("Enable", Arg::I32(-1)));
    }
}

/// The change record of a table: its 1-based number in the document, as `read table` counts.
fn table_change(doc: &Dispatch, table: &Dispatch) -> Result<Change, OfficeError> {
    let start = table.obj("Range")?.int("Start")?;
    let before = word_format::doc_range(doc, 0, start)?
        .obj("Tables")?
        .int("Count")?;
    Ok(Change {
        action: ChangeAction::Created,
        reference: json!({ "table": before + 1 }),
        detail: Some(format!(
            "{} rows",
            table.obj("Rows").and_then(|r| r.int("Count")).unwrap_or(0)
        )),
    })
}

/// `Tables.Add` then fill the cells; the first row becomes a header when asked.
fn insert_table(
    s: &Session,
    target: &Target,
    at: InsertAt,
    rows: &[Vec<String>],
    header: bool,
    style: Option<&str>,
) -> Result<Change, OfficeError> {
    if rows.is_empty() {
        return Err(OfficeError::InvalidArgument(
            "a table needs at least one row".into(),
        ));
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
    // Before or after a paragraph (or at the end of the document) the table stands between
    // paragraphs. Added on the collapsed range it took the style of the paragraph it was put in
    // front of — every cell a numbered Heading 1 after a chapter title (measured 2026-10-09) — so
    // it is made in an empty Normal paragraph of its own, which is removed again after it.
    let own = match at {
        InsertAt::Before | InsertAt::After => matches!(target, Target::Document | Target::Paragraphs { .. }),
        InsertAt::End => matches!(target, Target::Document),
        InsertAt::Start | InsertAt::Replace => false,
    };
    let range = if own {
        let pos = own_paragraph(s, target, at)?;
        word_format::doc_range(&s.document, pos, pos)?
    } else {
        collapsed(s, target, at)?
    };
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
    style_table(&table, header, style);
    if own {
        // The holder paragraph is left after the table: remove it when something follows.
        let end = table.obj("Range")?.int("End")?;
        let content_end = s.document.obj("Content")?.int("End")?;
        if end + 1 < content_end
            && let Ok(holder) = item(
                &word_format::doc_range(&s.document, end, end)?.obj("Paragraphs")?,
                1,
            )
            && let Ok(r) = holder.obj("Range")
            && r.string("Text").is_ok_and(|t| t == "\r")
            && r.int("Start").is_ok_and(|a| a == end)
        {
            let _ = r.call("Delete", &[]);
        }
    }
    table_change(&s.document, &table)
}

/// An empty Normal paragraph (no number, no indent) before the target's first paragraph or after
/// its last one; its start position.
fn own_paragraph(s: &Session, target: &Target, at: InsertAt) -> Result<i64, OfficeError> {
    let doc = &s.document;
    let range = range_of(s, target)?;
    let paragraphs = range.obj("Paragraphs")?;
    let pos = if at == InsertAt::Before {
        let first = item(&paragraphs, 1)?.obj("Range")?;
        let start = first.int("Start")?;
        first.call("InsertParagraphBefore", &[])?;
        start
    } else {
        let last = item(&paragraphs, paragraphs.int("Count")?)?.obj("Range")?;
        let end = last.int("End")?;
        last.call("InsertParagraphAfter", &[])?;
        end
    };
    let p = item(&word_format::doc_range(doc, pos, pos)?.obj("Paragraphs")?, 1)?;
    p.put("Style", Arg::I32(WD_STYLE_NORMAL))?;
    let r = p.obj("Range")?;
    let _ = r.obj("ListFormat").and_then(|l| l.call("RemoveNumbers", &[]));
    let pf = r.obj("ParagraphFormat")?;
    let _ = pf.put("PageBreakBefore", Arg::I32(0));
    let _ = pf.put("CharacterUnitFirstLineIndent", Arg::F64(0.0));
    let _ = pf.put("FirstLineIndent", Arg::F64(0.0));
    Ok(pos)
}

/// A picture: in a paragraph of its own (centred, Normal style) when placed before or after a
/// paragraph or at the end of the document — glued into the neighbouring text before
/// (word.json defect) — inline otherwise.
fn insert_image(
    s: &Session,
    target: &Target,
    at: InsertAt,
    path: &str,
    width_pt: Option<f32>,
) -> Result<Change, OfficeError> {
    let doc = &s.document;
    let own = match at {
        InsertAt::Before | InsertAt::After => matches!(target, Target::Document | Target::Paragraphs { .. }),
        InsertAt::End => matches!(target, Target::Document),
        InsertAt::Start | InsertAt::Replace => false,
    };
    let (anchor, paragraph) = if own {
        let pos = own_paragraph(s, target, at)?;
        let p = item(&word_format::doc_range(doc, pos, pos)?.obj("Paragraphs")?, 1)?;
        p.obj("Range")?
            .obj("ParagraphFormat")?
            .put("Alignment", Arg::I32(1))?;
        let anchor = word_format::doc_range(doc, pos, pos)?;
        (anchor, Some(pos))
    } else {
        (collapsed(s, target, at)?, None)
    };
    let shape = doc
        .obj("InlineShapes")?
        .call(
            "AddPicture",
            &[
                Arg::Str(path.trim()),
                Arg::Bool(false),
                Arg::Bool(true),
                Arg::Obj(&anchor),
            ],
        )?
        .object("AddPicture")?;
    if let Some(width) = width_pt {
        // Lock the aspect ratio first, so setting the width scales the height with it.
        let _ = shape.put("LockAspectRatio", Arg::I32(-1));
        shape.put("Width", Arg::F64(f64::from(width)))?;
    }
    let reference = match paragraph {
        Some(pos) => {
            let n = word_format::paragraph_number(doc, pos)?;
            json!({ "paragraphs": [n, n] })
        }
        None => json!({ "picture": describe(target) }),
    };
    Ok(Change {
        action: ChangeAction::Created,
        reference,
        detail: None,
    })
}

/// `WdBreakType` of a break kind.
fn break_code(kind: BreakKind) -> i32 {
    match kind {
        BreakKind::Section => 2,
        BreakKind::Continuous => 3,
        BreakKind::EvenPage => 4,
        BreakKind::OddPage => 5,
        BreakKind::Page => 7,
        BreakKind::Column => 8,
    }
}

/// A break after the target (between its last paragraph and the next one) or before it.
fn insert_break(
    s: &Session,
    target: &Target,
    kind: BreakKind,
    at: InsertAt,
) -> Result<Option<Change>, OfficeError> {
    let range = collapsed(s, target, at)?;
    let pos = range.int("Start")?;
    range.call("InsertBreak", &[Arg::I32(break_code(kind))])?;
    if !kind.is_section() {
        return Ok(None);
    }
    // A section break ends a paragraph of its own, made at the start of the paragraph after it,
    // whose style it takes: before a numbered heading that was an empty "第2章" at the foot of
    // the previous section (measured 2026-10-09). It is plain text, without a number.
    if let Ok(p) = item(
        &word_format::doc_range(&s.document, pos, pos)?.obj("Paragraphs")?,
        1,
    ) && p
        .obj("Range")
        .and_then(|r| r.string("Text"))
        .is_ok_and(|t| t.trim_end_matches(['\r', '\u{c}']).is_empty())
    {
        p.put("Style", Arg::I32(WD_STYLE_NORMAL))?;
        let r = p.obj("Range")?;
        r.obj("ListFormat")?.call("RemoveNumbers", &[])?;
        let pf = r.obj("ParagraphFormat")?;
        let _ = pf.put("PageBreakBefore", Arg::I32(0));
        let _ = pf.put("CharacterUnitFirstLineIndent", Arg::F64(0.0));
        let _ = pf.put("FirstLineIndent", Arg::F64(0.0));
    }
    let after = range.obj("Duplicate")?;
    after.call("Collapse", &[Arg::I32(WD_COLLAPSE_END)])?;
    let section = after
        .call("Information", &[Arg::I32(WD_ACTIVE_END_SECTION_NUMBER)])?
        .value()
        .as_i64()
        .unwrap_or(0);
    Ok(Some(Change {
        action: ChangeAction::Created,
        reference: json!({ "section": section }),
        detail: Some(format!("{kind} section break")),
    }))
}

/// The options of an `insert_toc` operation.
struct TocSettings<'a> {
    levels: u8,
    title: Option<&'a str>,
    leader: Option<TabLeader>,
    figures: Option<&'a str>,
}

/// `TablesOfContents.Add` (or `TablesOfFigures.Add`) — the real Word table, built from the
/// heading styles and outline levels (or the captions of one label).
///
/// This is why headings matter: a TOC is generated from `Heading 1..n`, so text written with those
/// styles turns into entries here. The field is updated immediately, otherwise it shows as empty
/// until the user presses F9. Asking for one that exists updates it instead of adding another.
fn insert_toc(s: &Session, target: &Target, toc: &TocSettings<'_>) -> Result<Change, OfficeError> {
    let doc = &s.document;
    let levels = i32::from(toc.levels);
    let leader = toc.leader.map(word_layout::leader_code);
    if let Some(label) = toc.figures {
        let tofs = doc.obj("TablesOfFigures")?;
        for i in 1..=tofs.int("Count")? {
            let tof = item(&tofs, i)?;
            if tof.string("Caption").unwrap_or_default() == label {
                if let Some(code) = leader {
                    tof.put("TabLeader", Arg::I32(code))?;
                }
                tof.call("Update", &[])?;
                return Ok(Change {
                    action: ChangeAction::Modified,
                    reference: json!({ "table_of_figures": i }),
                    detail: Some(label.to_owned()),
                });
            }
        }
    } else {
        let tocs = doc.obj("TablesOfContents")?;
        // Asking for a table of contents twice must not produce two: refresh the one that exists.
        if tocs.int("Count")? > 0 {
            let existing = item(&tocs, 1)?;
            existing.put("LowerHeadingLevel", Arg::I32(levels))?;
            if let Some(code) = leader {
                existing.put("TabLeader", Arg::I32(code))?;
            }
            existing.call("Update", &[])?;
            return Ok(Change {
                action: ChangeAction::Modified,
                reference: json!({ "toc": 1 }),
                detail: Some(format!("levels 1-{levels}")),
            });
        }
    }
    // The table gets a paragraph of its own before the target (and the title one before that).
    // Added straight onto a collapsed range it would land inside the target paragraph — a
    // heading's, typically — and take its style.
    let range = range_of(s, target)?;
    let start = item(&range.obj("Paragraphs")?, 1)?.obj("Range")?.int("Start")?;
    let room = if toc.title.is_some() { 2 } else { 1 };
    for _ in 0..room {
        word_format::doc_range(doc, start, start)?.call("InsertParagraphBefore", &[])?;
    }
    let paragraphs = word_format::doc_range(doc, start, start + room)?.obj("Paragraphs")?;
    if let Some(title) = toc.title {
        let p = item(&paragraphs, 1)?;
        p.put("Style", Arg::I32(WD_STYLE_NORMAL))?;
        let r = p.obj("Range")?;
        r.call("InsertBefore", &[Arg::Str(title.trim())])?;
        let pf = r.obj("ParagraphFormat")?;
        pf.put("Alignment", Arg::I32(1))?;
        let _ = pf.put("CharacterUnitFirstLineIndent", Arg::F64(0.0));
        let _ = pf.put("FirstLineIndent", Arg::F64(0.0));
        pf.put("KeepWithNext", Arg::I32(-1))?;
        let font = r.obj("Font")?;
        font.put("Bold", Arg::I32(-1))?;
        font.put("Size", Arg::F64(16.0))?;
    }
    let holder = item(&paragraphs, room)?;
    holder.put("Style", Arg::I32(WD_STYLE_NORMAL))?;
    let at = holder.obj("Range")?;
    at.call("Collapse", &[Arg::I32(WD_COLLAPSE_START)])?;
    let (added, reference) = if let Some(label) = toc.figures {
        let tof = doc
            .obj("TablesOfFigures")?
            .call(
                "Add",
                &[
                    Arg::Obj(&at),
                    Arg::Str(label),  // Caption
                    Arg::Bool(true),  // IncludeLabel
                    Arg::Bool(false), // UseHeadingStyles
                    Arg::Missing,     // UpperHeadingLevel
                    Arg::Missing,     // LowerHeadingLevel
                    Arg::Bool(false), // UseFields
                    Arg::Missing,     // TableID
                    Arg::Bool(true),  // RightAlignPageNumbers
                ],
            )?
            .object("Add")?;
        // `TablesOfFigures.Add` has no `IncludePageNumbers` parameter (unlike
        // `TablesOfContents.Add`): passed positionally, the rest shifted one place and the call had
        // one argument too many. The other switches are properties of the table.
        let _ = tof.put("IncludePageNumbers", Arg::Bool(true));
        let _ = tof.put("UseHyperlinks", Arg::Bool(true));
        let _ = tof.put("HidePageNumbersInWeb", Arg::Bool(true));
        let n = doc.obj("TablesOfFigures")?.int("Count")?;
        (tof, json!({ "table_of_figures": n }))
    } else {
        let toc = doc
            .obj("TablesOfContents")?
            .call(
                "Add",
                &[
                    Arg::Obj(&at),
                    Arg::Bool(true),  // UseHeadingStyles
                    Arg::I32(1),      // UpperHeadingLevel
                    Arg::I32(levels), // LowerHeadingLevel
                    Arg::Bool(false), // UseFields
                    Arg::Missing,     // TableID
                    Arg::Bool(true),  // RightAlignPageNumbers
                    Arg::Bool(true),  // IncludePageNumbers
                    Arg::Missing,     // AddedStyles
                    Arg::Bool(true),  // UseHyperlinks
                    Arg::Bool(true),  // HidePageNumbersInWeb
                    Arg::Bool(true),  // UseOutlineLevels
                ],
            )?
            .object("Add")?;
        (toc, json!({ "toc": 1 }))
    };
    if let Some(code) = leader {
        added.put("TabLeader", Arg::I32(code))?;
    }
    let _ = added.call("Update", &[]);
    // The holder paragraph's own mark is left after the table's last entry: an empty line
    // between the table of contents and the text (measured 2026-10-09).
    if let Ok(end) = added.obj("Range").and_then(|r| r.int("End"))
        && let Ok(next) = item(&word_format::doc_range(doc, end, end)?.obj("Paragraphs")?, 1)
        && let Ok(r) = next.obj("Range")
        && r.string("Text").is_ok_and(|t| t == "\r")
        && r.int("Start").is_ok_and(|a| a == end)
        && r.int("End")
            .is_ok_and(|b| b < doc.obj("Content").and_then(|c| c.int("End")).unwrap_or(0))
    {
        let _ = r.call("Delete", &[]);
    }
    Ok(Change {
        action: ChangeAction::Created,
        reference,
        detail: Some(match toc.figures {
            Some(label) => format!("figures “{label}”"),
            None => format!("levels 1-{levels}"),
        }),
    })
}

/// Delete every table of contents or of figures that overlaps `range` (see `EditOp::Delete`).
fn delete_tocs_within(s: &Session, range: &Dispatch) -> Result<(), OfficeError> {
    let (start, end) = (range.int("Start")?, range.int("End")?);
    for collection in ["TablesOfContents", "TablesOfFigures"] {
        let tocs = s.document.obj(collection)?;
        // Backwards, so deleting one does not shift the indices still to visit.
        for i in (1..=tocs.int("Count")?).rev() {
            let toc = item(&tocs, i)?;
            let r = toc.obj("Range")?;
            if r.int("Start")? < end && r.int("End")? > start {
                toc.call("Delete", &[])?;
            }
        }
    }
    Ok(())
}

/// Reveal a target in the window (the step card's "locate" button): exactly the span a text
/// target selects (its first match for `find.all`).
pub(crate) fn select(s: &Session, target: &Target) -> Result<(), OfficeError> {
    let ranges = ranges_of(s, target)?;
    let range = ranges
        .first()
        .ok_or_else(|| OfficeError::InvalidArgument("the target selects nothing".into()))?;
    range.call("Select", &[])?;
    let _ = s.window.call("ScrollIntoView", &[Arg::Obj(range)]);
    Ok(())
}

/// One-line description of a batch, shown on the step card and fed back to the model.
fn summarize(ops: &[EditOp], chars: u64) -> String {
    if ops.len() == 1 {
        return match &ops[0] {
            EditOp::WriteText { .. } => format!("wrote {chars} characters"),
            EditOp::InsertToc {
                levels,
                figures: None,
                ..
            } => format!("inserted a table of contents ({levels} levels)"),
            EditOp::InsertTable { rows, .. } => format!("inserted a {}-row table", rows.len()),
            EditOp::FindReplace { find, .. } => format!("replaced “{find}”"),
            EditOp::ApplyStyle { style, .. } => format!("applied the style “{style}”"),
            EditOp::DefineStyle { name, .. } => format!("defined the style “{name}”"),
            other => op_name(other).to_owned(),
        };
    }
    format!("{} changes, {chars} characters written", ops.len())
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
        EditOp::DefineStyle { .. } => "defined a style",
        EditOp::HeadingNumbering { .. } => "numbered the headings",
        EditOp::SectionSetup { .. } => "set up the section",
        EditOp::InsertCaption { .. } => "inserted a caption",
        EditOp::InsertCrossReference { .. } => "inserted a cross-reference",
        EditOp::Bookmark { .. } => "added a bookmark",
        EditOp::Hyperlink { .. } => "added a link",
        EditOp::InsertNote { .. } => "inserted a note",
        EditOp::UpdateFields {} => "updated the fields",
        EditOp::RunMacro { .. } => "ran a macro",
        EditOp::AddMacroModule { .. } => "added a VBA module",
        _ => "changed the document",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oa_office::Highlight;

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
    fn builtin_styles_cover_the_names_an_agent_uses() {
        assert_eq!(builtin_style_id("Heading 1"), Some(-2));
        assert_eq!(builtin_style_id("heading 3"), Some(-4));
        assert_eq!(builtin_style_id("H2"), Some(-3));
        assert_eq!(builtin_style_id("Heading6"), Some(-7));
        assert_eq!(builtin_style_id("标题 1"), Some(-2), "Chinese Word's own name");
        assert_eq!(builtin_style_id("标题"), Some(-63), "标题 alone is Title");
        assert_eq!(builtin_style_id("Title"), Some(-63));
        assert_eq!(builtin_style_id("Normal"), Some(-1));
        assert_eq!(builtin_style_id("正文"), Some(-1));
        assert_eq!(builtin_style_id("TOC 1"), Some(-20));
        assert_eq!(builtin_style_id("目录 3"), Some(-22));
        assert_eq!(builtin_style_id("Caption"), Some(-35));
        assert_eq!(builtin_style_id("Header"), Some(-32));
        assert_eq!(builtin_style_id("Footnote Text"), Some(-30));
        // Read from Word 2021's type library (word.json defect: -78 and -85 were wrong).
        assert_eq!(builtin_style_id("List Paragraph"), Some(-180));
        assert_eq!(builtin_style_id("Quote"), Some(-181));
        assert_eq!(builtin_style_id("heading 10"), None);
        assert_eq!(
            builtin_style_id("我的自定义样式"),
            None,
            "an unknown name falls through to Word"
        );
    }

    #[test]
    fn excel_and_powerpoint_operations_are_not_word_operations() {
        let parse = |v: serde_json::Value| serde_json::from_value::<EditOp>(v).unwrap();
        assert!(word_supports(&parse(
            serde_json::json!({ "op": "insert_toc", "target": { "target": "document" } })
        )));
        assert!(word_supports(&parse(
            serde_json::json!({ "op": "heading_numbering", "preset": "chapter" })
        )));
        assert!(!word_supports(&parse(
            serde_json::json!({ "op": "add_sheet", "name": "x" })
        )));
        assert!(!word_supports(&parse(
            serde_json::json!({ "op": "delete_slide", "index": 1 })
        )));
    }

    #[test]
    fn breaks_map_to_word_constants() {
        // WdBreakType, read from Word 2021's type library.
        assert_eq!(break_code(BreakKind::Section), 2);
        assert_eq!(break_code(BreakKind::Continuous), 3);
        assert_eq!(break_code(BreakKind::EvenPage), 4);
        assert_eq!(break_code(BreakKind::OddPage), 5);
        assert_eq!(break_code(BreakKind::Page), 7);
        assert_eq!(break_code(BreakKind::Column), 8);
        let index = |name: &str| Highlight::parse(name).map(word_format::highlight_index);
        assert_eq!(index("yellow"), Ok(7));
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
        let text: Target = serde_json::from_value(serde_json::json!({
            "target": "text", "in": { "target": "paragraphs", "from": 3, "to": 3 }, "find": { "text": "重要" }
        }))
        .unwrap();
        assert_eq!(describe(&text), "“重要” in paragraph 3");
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
            title: None,
            leader: None,
            figures: None,
        };
        assert_eq!(summarize(&[toc], 0), "inserted a table of contents (3 levels)");
        assert_eq!(
            summarize(&[write.clone(), write], 5),
            "2 changes, 5 characters written"
        );
        assert_eq!(summarize(&[EditOp::UpdateFields {}], 0), "updated the fields");
    }

    #[test]
    fn pictures_are_local_files_that_are_pictures() {
        let dir = tempfile::tempdir().expect("temp dir");
        let png = dir.path().join("a.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n0000").expect("write");
        assert!(check_picture(&png.display().to_string()).is_ok());
        let txt = dir.path().join("a.txt");
        std::fs::write(&txt, b"hello").expect("write");
        assert!(
            check_picture(&txt.display().to_string())
                .unwrap_err()
                .to_string()
                .contains("not a picture")
        );
        assert!(
            check_picture(r"\\server\share\a.png")
                .unwrap_err()
                .to_string()
                .contains("network")
        );
        assert!(
            check_picture("a.png")
                .unwrap_err()
                .to_string()
                .contains("full path")
        );
        assert!(
            check_picture(&dir.path().join("missing.png").display().to_string())
                .unwrap_err()
                .to_string()
                .contains("no file")
        );
    }

    #[test]
    fn table_grid_is_known_by_its_localized_names() {
        assert!(is_table_grid("Table Grid"));
        assert!(is_table_grid("网格型"));
        assert!(!is_table_grid("Light Grid"));
    }
}
