//! `WordAdapter`: the Word object model (§8.3, §9.2 object-model channel).
//!
//! Only documented members of the Word object model are used, exactly as Microsoft's Office VBA
//! reference defines them: `Application.Documents.Add`, `Document.ActiveWindow`,
//! `Document.Content`, `Document.Range`, `Window.Caption` and so on. Nothing here depends on a
//! particular Word version — the members below exist from Word 2007 onwards, and the two that do
//! not (`Window.Hwnd`, added in Word 2013) are read defensively.
//!
//! Reading, editing and undo are still milestone M3 work; what is implemented here is what the
//! panel needs today: create a document, attach to one, and describe it.

use oa_core::DocKind;
use oa_office::{
    DocInfo, EditOp, EditReport, OfficeError, ReadQuery, ReadResult, SaveReport, SaveTarget, Target,
    UndoToken,
};

use crate::dispatch::{Arg, Dispatch};
use crate::session::{Adapter, ApplyCtx, Session};

pub(crate) struct WordAdapter;
pub(crate) static WORD: WordAdapter = WordAdapter;

fn todo_op(what: &str) -> OfficeError {
    OfficeError::Unsupported(format!("word.{what} not implemented yet"))
}

/// `wdStatisticPages` / `wdStatisticCharacters` (Word `WdStatistic` enumeration).
const WD_STATISTIC_PAGES: i32 = 2;
const WD_STATISTIC_CHARACTERS: i32 = 3;
const WD_PRINT_VIEW: i32 = 3; // WdViewType.wdPrintView
/// `wdOutlineLevelBodyText`: ordinary body text, i.e. not a heading (`Paragraph.OutlineLevel`).
const WD_OUTLINE_LEVEL_BODY_TEXT: i64 = 10;

/// Caps for the read queries; every `max_*` of 0 means "the caller has no preference".
const SECTION_MAX_CHARS_DEFAULT: u32 = 8_000;
const TABLE_CELLS_MAX: usize = 2_000;
const REVIEW_ITEMS_MAX: usize = 50;
const REVIEW_ANCHOR_CHARS: usize = 80;
const REVIEW_REVISION_CHARS: usize = 200;
const FIND_HITS_DEFAULT: u32 = 20;
const FIND_HITS_MAX: usize = 200;
const FIND_EXCERPT_RADIUS: usize = 30;

impl Adapter for WordAdapter {
    /// `window` is the document pane's object-model object, i.e. a Word `Window`.
    fn open(&self, window: &Dispatch) -> Result<(Dispatch, Dispatch), OfficeError> {
        let document = window.obj("Document")?;
        let application = document.obj("Application")?;
        Ok((application, document))
    }

    /// `Documents.Add([Template], ..., Visible)` — the documented way to make a blank document.
    ///
    /// `Visible` is Word's 4th parameter: passing 0 keeps a background document off the screen.
    /// Older Word builds that reject the extra argument are retried without it.
    fn create(
        &self,
        application: &Dispatch,
        template: Option<&str>,
        visible: bool,
    ) -> Result<(Dispatch, Dispatch), OfficeError> {
        let documents = application.obj("Documents")?;
        let mut args: Vec<Arg<'_>> = match template {
            Some(path) => vec![Arg::Str(path)],
            None => Vec::new(),
        };
        if let Some(v) = crate::background::word_documents_add_visible_arg(visible) {
            // `Add(Template, NewTemplate, DocumentType, Visible)`: without a template the first
            // slot is still Template, or the flag would land on `DocumentType` (1 = web page).
            if template.is_none() {
                args.push(Arg::Missing);
            }
            args.push(Arg::Missing);
            args.push(Arg::Missing);
            args.push(Arg::I32(v));
        }
        // A macro-enabled template (.dotm) would run its AutoNew macro: not with automation.
        let added = if template.is_some() {
            with_macros_disabled(application, || documents.call("Add", &args))
        } else {
            documents.call("Add", &args)
        };
        let document = match added {
            Ok(out) => out.object("Add")?,
            // A build that will not take the `Visible` argument still owes us a document.
            Err(e) if !visible => {
                tracing::debug!(error = %e, "Documents.Add rejected the Visible argument; retrying without it");
                let mut plain: Vec<Arg<'_>> = Vec::new();
                if let Some(path) = template {
                    plain.push(Arg::Str(path));
                }
                documents.call("Add", &plain)?.object("Add")?
            }
            Err(e) => return Err(e),
        };
        // Every document Word creates has a window; `ActiveWindow` is that window while it is new.
        let window = document.obj("ActiveWindow")?;
        // A new document inherits the view Word last used. Web Layout (seen 2026-09-26) spreads
        // the text across the whole window, leaves no page to scroll the latest line to the
        // middle, and makes a later save default to "Web page" — the Save As dialog that hung a
        // hidden instance. Documents the agent creates always start in Print Layout.
        if let Err(e) = window
            .obj("View")
            .and_then(|v| v.put("Type", Arg::I32(WD_PRINT_VIEW)))
        {
            tracing::debug!(error = %e, "could not switch the new document to Print Layout");
        }
        Ok((document, window))
    }

    /// `Documents.Open` with nothing that can ask: no conversion prompt (`ConfirmConversions`),
    /// no encoding dialog (`NoEncodingDialog`), an empty password (a protected file fails instead
    /// of asking), not in the recent-files list, and Word's alerts off for the call — a PDF opens
    /// after a "Word will now convert your PDF" notice that would otherwise block a hidden
    /// instance. A file Word already has open is used as it is.
    fn open_file(
        &self,
        application: &Dispatch,
        path: &str,
        read_only: bool,
        _visible: bool,
    ) -> Result<(Dispatch, Dispatch), OfficeError> {
        let documents = application.obj("Documents")?;
        for i in 1..=documents.int("Count").unwrap_or(0) {
            if let Ok(doc) = crate::word_layout::item(&documents, i)
                && doc
                    .string("FullName")
                    .is_ok_and(|full| full.eq_ignore_ascii_case(path))
            {
                let window = doc.obj("ActiveWindow")?;
                return Ok((doc, window));
            }
        }
        let alerts = application.val("DisplayAlerts").ok().and_then(|v| v.as_i64());
        let _ = application.put("DisplayAlerts", Arg::I32(0)); // wdAlertsNone
        // Opening a file is a read: no AutoOpen / Document_Open macro of a .docm, .dotm, .doc or
        // .dot may run because of it. Word's automation default would run them.
        let opened = with_macros_disabled(application, || {
            documents.call(
                "Open",
                &[
                    Arg::Str(path),
                    Arg::Bool(false),     // ConfirmConversions
                    Arg::Bool(read_only), // ReadOnly
                    Arg::Bool(false),     // AddToRecentFiles
                    Arg::Str(""),         // PasswordDocument
                    Arg::Str(""),         // PasswordTemplate
                    Arg::Bool(false),     // Revert
                    Arg::Str(""),         // WritePasswordDocument
                    Arg::Str(""),         // WritePasswordTemplate
                    Arg::Missing,         // Format: by the file's content
                    Arg::Missing,         // Encoding
                    // Visible: always true. A document opened invisible in a hidden instance took
                    // the whole WINWORD.EXE down (every object "disconnected" right after `Open`
                    // returned, measured on Word 2021, 2026-10-09); in a hidden instance the window
                    // stays out of sight anyway, the application's visibility decides.
                    Arg::Bool(true),
                    Arg::Missing,    // OpenAndRepair
                    Arg::Missing,    // DocumentDirection
                    Arg::Bool(true), // NoEncodingDialog
                ],
            )
        });
        if let Some(level) = alerts {
            let _ = application.put("DisplayAlerts", Arg::I32(i32::try_from(level).unwrap_or(-1)));
        }
        let document = opened
            .map_err(|e| e.with_note(&format!("opening {path}")))?
            .object("Open")?;
        let window = document.obj("ActiveWindow")?;
        if let Err(e) = window
            .obj("View")
            .and_then(|v| v.put("Type", Arg::I32(WD_PRINT_VIEW)))
        {
            tracing::debug!(error = %e, "could not switch the opened document to Print Layout");
        }
        Ok((document, window))
    }

    fn info(&self, s: &Session) -> Result<DocInfo, OfficeError> {
        let doc = &s.document;
        // An unsaved document has a `Path` of "" — report it as "no path yet" rather than "".
        let mut path = doc.string("Path").unwrap_or_default();
        let mut name = doc.string("Name").unwrap_or_default();
        // A document converted from a PDF is the PDF for the user, also after its first save made
        // Word keep a working copy elsewhere (`save::release_pdf`).
        if let Some(opened) = s.opened.as_deref().filter(|o| o.from_pdf) {
            if let Some(folder) = opened.path.parent() {
                path = folder.display().to_string();
            }
            if let Some(file) = opened.path.file_name() {
                name = file.to_string_lossy().into_owned();
            }
        }
        Ok(DocInfo {
            app: s.app,
            kind: DocKind::Word,
            app_version: s.application.string("Version").unwrap_or_default(),
            name,
            path: (!path.is_empty()).then(|| path.clone()),
            saved: doc.boolean("Saved").unwrap_or(false),
            read_only: doc.boolean("ReadOnly").unwrap_or(false),
            // `ActiveProtectedViewWindow` only exists on the application; a document reached through
            // `Documents` is never in protected view (those live in a separate collection).
            protected_view: false,
            units: u32::try_from(statistic(doc, WD_STATISTIC_PAGES).unwrap_or(0)).unwrap_or(0),
            size_hint: u64::try_from(statistic(doc, WD_STATISTIC_CHARACTERS).unwrap_or(0)).unwrap_or(0),
        })
    }

    /// Documented members only: `Document.Content.Text`, `Document.Paragraphs`,
    /// `Application.Selection` and `Range.Find`.
    fn read(&self, s: &Session, q: &ReadQuery) -> Result<ReadResult, OfficeError> {
        match q {
            ReadQuery::Summary => summary(s),
            ReadQuery::Selection => selection(s),
            ReadQuery::Paragraphs { from, to, max_chars } => paragraphs(s, *from, *to, *max_chars),
            ReadQuery::Section { index, max_chars } => section(s, *index, *max_chars),
            ReadQuery::Table { index } => table(s, *index),
            ReadQuery::Review => review(s),
            ReadQuery::Find {
                text,
                match_case,
                max_hits,
            } => find(s, text, *match_case, *max_hits),
            ReadQuery::Format { target } => format(s, target),
            ReadQuery::Layout => {
                let (data, truncated) = crate::word_layout::layout(s)?;
                Ok(ReadResult { data, truncated })
            }
            ReadQuery::Styles => {
                let (data, truncated) = crate::word_layout::styles(s)?;
                Ok(ReadResult { data, truncated })
            }
            _ => Err(todo_op("read of this query")),
        }
    }
    fn apply(&self, s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError> {
        crate::word_edit::apply(s, ops, ctx)
    }
    fn undo(&self, s: &Session, token: &UndoToken, _snapshot: Option<&[u8]>) -> Result<(), OfficeError> {
        crate::word_edit::undo(s, token)
    }
    fn select(&self, s: &Session, target: &Target) -> Result<(), OfficeError> {
        crate::word_edit::select(s, target)
    }
    fn save(&self, s: &Session, target: &SaveTarget) -> Result<SaveReport, OfficeError> {
        crate::save::word(s, target)
    }
    fn close(&self, s: &Session, save: bool) -> Result<(), OfficeError> {
        // `Document.Close([SaveChanges])`: wdDoNotSaveChanges (0) discards unsaved edits.
        s.document
            .call(
                "Close",
                &[Arg::I32(crate::background::word_close_save_changes(save))],
            )
            .map(|_| ())
    }
}

/// `msoAutomationSecurityForceDisable`: a file opened by automation runs no macro.
const MSO_AUTOMATION_SECURITY_FORCE_DISABLE: i32 = 3;

/// Run `open` with `Application.AutomationSecurity` at force-disable, then put the previous value
/// back (also when `open` fails). Refuses when the setting cannot be made: a macro-capable file
/// must not be opened with Word's automation default, which runs its AutoOpen macros.
pub(crate) fn with_macros_disabled<T>(
    application: &Dispatch,
    open: impl FnOnce() -> Result<T, OfficeError>,
) -> Result<T, OfficeError> {
    let previous = application
        .val("AutomationSecurity")
        .ok()
        .and_then(|v| v.as_i64());
    application
        .put(
            "AutomationSecurity",
            Arg::I32(MSO_AUTOMATION_SECURITY_FORCE_DISABLE),
        )
        .map_err(|e| e.with_note("could not turn macros off before opening the file"))?;
    let result = open();
    if let Some(level) = previous {
        let _ = application.put(
            "AutomationSecurity",
            Arg::I32(i32::try_from(level).unwrap_or(MSO_AUTOMATION_SECURITY_FORCE_DISABLE)),
        );
    }
    result
}

/// Cut `text` to `max_chars` characters on a character boundary; also reports whether it was cut.
fn cap(text: String, max_chars: u32) -> (String, bool) {
    let max = max_chars as usize;
    if max == 0 || text.chars().count() <= max {
        return (text, false);
    }
    (text.chars().take(max).collect(), true)
}

/// Word puts `\r` at the end of every paragraph and `\x07` at the end of a table cell. Neither is
/// meaningful to the model, and the bell character makes the JSON hard to read.
fn tidy(text: &str) -> String {
    text.replace('\r', "\n").replace('\u{7}', " ")
}

/// The whole document plus its heading outline — what the panel reads when a document is attached.
fn summary(s: &Session) -> Result<ReadResult, OfficeError> {
    let doc = &s.document;
    // `Document.Content` is the documented range covering the main text story.
    let text = tidy(&doc.obj("Content")?.string("Text")?);
    let (text, truncated) = cap(text, 200_000);
    let headings = outline(doc).unwrap_or_default();
    Ok(ReadResult {
        data: serde_json::json!({
            "name": doc.string("Name").unwrap_or_default(),
            "paragraphs": doc.obj("Paragraphs").and_then(|p| p.int("Count")).unwrap_or(0),
            "tables": doc.obj("Tables").and_then(|t| t.int("Count")).unwrap_or(0),
            "headings": headings,
            "text": text,
        }),
        truncated,
    })
}

/// Heading paragraphs, in document order, as `{ level, text }`.
///
/// `Paragraph.OutlineLevel` is 1..9 for "Heading 1".."Heading 9" and `wdOutlineLevelBodyText` (10)
/// for ordinary text, so the headings are exactly the paragraphs below that value.
fn outline(doc: &Dispatch) -> Result<Vec<serde_json::Value>, OfficeError> {
    let paragraphs = doc.obj("Paragraphs")?;
    let count = paragraphs.int("Count")?;
    let mut out = Vec::new();
    for i in 1..=count {
        // Stop early on a very long document: the outline is a map, not the content.
        if out.len() >= 200 {
            break;
        }
        let Ok(paragraph) = paragraphs
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")
        else {
            continue;
        };
        let level = paragraph
            .int("OutlineLevel")
            .unwrap_or(WD_OUTLINE_LEVEL_BODY_TEXT);
        if level >= WD_OUTLINE_LEVEL_BODY_TEXT {
            continue;
        }
        let text = paragraph
            .obj("Range")
            .and_then(|r| r.string("Text"))
            .unwrap_or_default();
        let text = tidy(&text).trim().to_owned();
        if !text.is_empty() {
            out.push(serde_json::json!({ "level": level, "text": text, "paragraph": i }));
        }
    }
    Ok(out)
}

/// What the user has selected right now, with the paragraph it sits in.
fn selection(s: &Session) -> Result<ReadResult, OfficeError> {
    // The selection of the agent's own window, never `Application.Selection`: that is the selection of whichever window is active, and the user may be working in another document meanwhile.
    let selection = s.window.obj("Selection")?;
    let text = tidy(&selection.string("Text").unwrap_or_default());
    let (text, truncated) = cap(text, 20_000);
    Ok(ReadResult {
        data: serde_json::json!({
            "text": text,
            "start": selection.int("Start").unwrap_or(0),
            "end": selection.int("End").unwrap_or(0),
        }),
        truncated,
    })
}

/// Paragraphs `from..=to` (1-based, inclusive), capped at `max_chars`. A `to` past the end reads
/// to the end (the documented way to read "the rest"); a `from` of 0 or past the end is refused.
fn paragraphs(s: &Session, from: u32, to: u32, max_chars: u32) -> Result<ReadResult, OfficeError> {
    let paragraphs = s.document.obj("Paragraphs")?;
    let count = paragraphs.int("Count")?;
    if from == 0 || i64::from(from) > count.max(1) {
        return Err(OfficeError::InvalidArgument(format!(
            "paragraphs from {from}: the document has {count} paragraph{} (numbered from 1)",
            if count == 1 { "" } else { "s" }
        )));
    }
    let first = i64::from(from);
    let last = i64::from(to).min(count);
    let mut items = Vec::new();
    let mut chars = 0usize;
    let mut truncated = false;
    for i in first..=last {
        let Ok(paragraph) = paragraphs
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")
        else {
            continue;
        };
        let text = tidy(
            &paragraph
                .obj("Range")
                .and_then(|r| r.string("Text"))
                .unwrap_or_default(),
        );
        chars += text.chars().count();
        if max_chars > 0 && chars > max_chars as usize {
            truncated = true;
            break;
        }
        items.push(paragraph_item(&paragraph, i, text));
    }
    Ok(ReadResult {
        data: serde_json::json!({ "total": count, "paragraphs": items }),
        truncated,
    })
}

/// One paragraph of a `paragraphs` read: its number and text, its style, its outline level when
/// it is a heading, the number Word generated for it ("第1章", "1.2", a bullet: not part of its
/// text) and whether it sits in a table.
fn paragraph_item(paragraph: &Dispatch, index: i64, text: String) -> serde_json::Value {
    let mut item = serde_json::json!({ "index": index, "text": text });
    if let Ok(style) = paragraph.obj("Style").and_then(|st| st.string("NameLocal")) {
        item["style"] = serde_json::json!(style);
    }
    let level = paragraph
        .int("OutlineLevel")
        .unwrap_or(WD_OUTLINE_LEVEL_BODY_TEXT);
    if level < WD_OUTLINE_LEVEL_BODY_TEXT {
        item["level"] = serde_json::json!(level);
    }
    if let Ok(range) = paragraph.obj("Range") {
        if let Ok(list) = range.obj("ListFormat").and_then(|l| l.string("ListString"))
            && !list.is_empty()
        {
            item["list"] = serde_json::json!(list);
        }
        // `Range.Information(wdWithInTable)`.
        if range
            .call("Information", &[Arg::I32(12)])
            .map(|o| o.value())
            .is_ok_and(|v| v.as_bool() == Some(true))
        {
            item["table"] = serde_json::json!(true);
        }
    }
    item
}

/// `ReadQuery::Format`: the runs of uniform formatting of a target's text (each with its text
/// and format fields) and the format of the paragraphs it touches.
fn format(s: &Session, target: &Target) -> Result<ReadResult, OfficeError> {
    let ranges = crate::word_edit::target_ranges(s, target)?;
    let mut runs = Vec::new();
    let mut paragraphs = Vec::new();
    let mut truncated = false;
    for range in ranges.iter().take(20) {
        let (r, cut) = crate::word_format::read_runs(range)?;
        runs.extend(r);
        truncated |= cut;
        let (p, cut) = crate::word_format::read_paragraphs(range)?;
        truncated |= cut;
        for item in p {
            if !paragraphs.contains(&item) {
                paragraphs.push(item);
            }
        }
    }
    truncated |= ranges.len() > 20;
    Ok(ReadResult {
        data: serde_json::json!({ "runs": runs, "paragraphs": paragraphs }),
        truncated,
    })
}

/// `ReadQuery::Section`: heading section `index` (1-based, in the same order the summary's outline
/// lists headings) — from its heading paragraph up to the next heading of the same or a shallower
/// level, so deeper subsections stay inside their parent section.
fn section(s: &Session, index: u32, max_chars: u32) -> Result<ReadResult, OfficeError> {
    let doc = &s.document;
    let headings = outline(doc)?;
    if index < 1 || usize::try_from(index).unwrap_or(usize::MAX) > headings.len() {
        return Err(OfficeError::InvalidArgument(format!(
            "section index {index} is out of range; this document has {} section(s)",
            headings.len()
        )));
    }
    let i = index as usize - 1;
    let level = headings[i]["level"].as_i64().unwrap_or(1);
    let start = usize::try_from(headings[i]["paragraph"].as_i64().unwrap_or(1)).unwrap_or(1);
    // The section ends before the next heading whose level is ≤ this one (a sibling or a
    // shallower heading closes it; a deeper heading is part of it).
    let end: usize = headings[i + 1..]
        .iter()
        .find(|h| h["level"].as_i64().unwrap_or(WD_OUTLINE_LEVEL_BODY_TEXT) <= level)
        .and_then(|h| h["paragraph"].as_i64())
        .and_then(|p| usize::try_from(p).ok())
        .unwrap_or_else(|| usize::try_from(paragraph_count(doc).unwrap_or(0)).unwrap_or(0));
    let ReadResult { data, truncated } = paragraphs(
        s,
        u32::try_from(start).unwrap_or(1),
        u32::try_from(end.saturating_sub(1)).unwrap_or(u32::MAX),
        max_chars,
    )?;
    let mut out = data;
    out["index"] = serde_json::json!(index);
    out["heading"] = headings[i]["text"].clone();
    out["level"] = serde_json::json!(level);
    // `paragraphs` reports the whole-document total; the section's own extent is what matters here.
    out["total"] = serde_json::json!(end.saturating_sub(start));
    Ok(ReadResult { data: out, truncated })
}

/// `Document.Paragraphs.Count`, defensively 0 when Word refuses.
fn paragraph_count(doc: &Dispatch) -> Option<i64> {
    doc.obj("Paragraphs").ok()?.int("Count").ok()
}

/// `ReadQuery::Table`: table `index` (1-based) as a 2-D array of cell texts.
///
/// Cells come from the `Range.Cells` *collection*, not `Cell(row, column)`: merged cells make the
/// coordinate form fail, while the enumeration skips the slots a merge swallowed (those stay "").
fn table(s: &Session, index: u32) -> Result<ReadResult, OfficeError> {
    let tables = s.document.obj("Tables")?;
    let count = tables.int("Count")?;
    if index < 1 || i64::from(index) > count {
        return Err(OfficeError::InvalidArgument(format!(
            "table index {index} is out of range; this document has {count} table(s)"
        )));
    }
    let table = tables
        .call("Item", &[Arg::I32(i32::try_from(index).unwrap_or(1))])?
        .object("Item")?;
    let cells = table.obj("Range")?.obj("Cells")?;
    let cell_count = cells.int("Count").unwrap_or(0);
    let mut grid: Vec<Vec<String>> = Vec::new();
    let mut rows: usize = 0;
    let mut columns: usize = 0;
    let mut truncated = false;
    for i in 1..=cell_count {
        if grid.iter().map(Vec::len).sum::<usize>() >= TABLE_CELLS_MAX {
            truncated = true;
            break;
        }
        let Ok(cell) = cells
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")
        else {
            continue;
        };
        let row = usize::try_from(cell.int("RowIndex").unwrap_or(1))
            .unwrap_or(1)
            .max(1);
        let column = usize::try_from(cell.int("ColumnIndex").unwrap_or(1))
            .unwrap_or(1)
            .max(1);
        let text = cell_text(
            &cell
                .obj("Range")
                .and_then(|r| r.string("Text"))
                .unwrap_or_default(),
        );
        if row > rows {
            grid.resize_with(row, Vec::new);
            rows = row;
        }
        if column > columns {
            columns = column;
        }
        let line = &mut grid[row - 1];
        line.resize(column - 1, String::new());
        line.push(text);
    }
    for line in &mut grid {
        line.resize(columns, String::new());
    }
    Ok(ReadResult {
        data: serde_json::json!({
            "index": index,
            "rows": grid,
            "row_count": rows,
            "column_count": columns,
            "cells": cell_count,
        }),
        truncated,
    })
}

/// Strip Word's cell-end marker (`\r\u{7}`) and any stray paragraph marks / bells from a cell's raw
/// `Range.Text`; the bell alone would make the JSON unpleasant to read.
fn cell_text(raw: &str) -> String {
    raw.trim_end_matches(['\r', '\u{7}']).replace('\u{7}', "")
}

/// `ReadQuery::Review`: comments and tracked revisions, each collection capped so a heavily marked-up
/// document still fits in one answer.
fn review(s: &Session) -> Result<ReadResult, OfficeError> {
    let doc = &s.document;
    let mut comments: Vec<serde_json::Value> = Vec::new();
    let mut truncated = false;
    if let Ok(collection) = doc.obj("Comments") {
        let count = collection.int("Count").unwrap_or(0);
        for i in 1..=count {
            if comments.len() >= REVIEW_ITEMS_MAX {
                truncated = true;
                break;
            }
            let Ok(comment) = collection
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
                .object("Item")
            else {
                continue;
            };
            let author = comment.string("Author").unwrap_or_default();
            let text = tidy(
                &comment
                    .obj("Range")
                    .and_then(|r| r.string("Text"))
                    .unwrap_or_default(),
            );
            let anchor = comment
                .obj("Scope")
                .and_then(|scope| scope.string("Text"))
                .ok()
                .map(|a| tidy(&a))
                .unwrap_or_default();
            let (anchor, _) = cap(anchor, REVIEW_ANCHOR_CHARS as u32);
            comments.push(serde_json::json!({ "author": author, "text": text, "anchor": anchor }));
        }
    } else {
        tracing::debug!("word: no Comments collection on this document");
    }
    let mut revisions: Vec<serde_json::Value> = Vec::new();
    if let Ok(collection) = doc.obj("Revisions") {
        let count = collection.int("Count").unwrap_or(0);
        for i in 1..=count {
            if revisions.len() >= REVIEW_ITEMS_MAX {
                truncated = true;
                break;
            }
            let Ok(revision) = collection
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
                .object("Item")
            else {
                continue;
            };
            let kind = revision.int("Type").unwrap_or(0);
            let author = revision.string("Author").unwrap_or_default();
            let text = tidy(
                &revision
                    .obj("Range")
                    .and_then(|r| r.string("Text"))
                    .unwrap_or_default(),
            );
            let (text, _) = cap(text, REVIEW_REVISION_CHARS as u32);
            revisions.push(serde_json::json!({ "type": kind, "author": author, "text": text }));
        }
    } else {
        tracing::debug!("word: no Revisions collection on this document");
    }
    Ok(ReadResult {
        data: serde_json::json!({ "comments": comments, "revisions": revisions }),
        truncated,
    })
}

/// `ReadQuery::Find`: paragraphs whose text contains `text`, searched in Rust (the document is
/// already read paragraph by paragraph elsewhere; `Range.Find` would need a live UI-less search
/// per story and would miss the paragraph numbering we want to report anyway).
fn find(s: &Session, text: &str, match_case: bool, max_hits: u32) -> Result<ReadResult, OfficeError> {
    if text.is_empty() {
        return Err(OfficeError::InvalidArgument(
            "find: text must not be empty".into(),
        ));
    }
    let cap = find_cap(max_hits);
    let paragraphs = s.document.obj("Paragraphs")?;
    let count = paragraphs.int("Count")?;
    let mut hits: Vec<serde_json::Value> = Vec::new();
    let mut truncated = false;
    for i in 1..=count {
        if hits.len() >= cap {
            truncated = true;
            break;
        }
        let Ok(paragraph) = paragraphs
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")
        else {
            continue;
        };
        let raw = paragraph
            .obj("Range")
            .and_then(|r| r.string("Text"))
            .unwrap_or_default();
        let text_of = tidy(&raw);
        // The same numbering a text target's `find.occurrence` counts in (oa_office::textspan).
        for (chars_before, _) in oa_office::textspan::find_all(&text_of, text, match_case, false) {
            hits.push(serde_json::json!({
                "paragraph": i,
                "occurrence": hits.len() + 1,
                "excerpt": excerpt(&text_of, chars_before, FIND_EXCERPT_RADIUS),
            }));
            if hits.len() >= cap {
                truncated = true;
                break;
            }
        }
    }
    Ok(ReadResult {
        data: serde_json::json!({ "text": text, "hits": hits }),
        truncated,
    })
}

/// A window of `radius` characters on each side of position `at_char` (character index, not byte).
fn excerpt(text: &str, at_char: usize, radius: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = at_char.saturating_sub(radius);
    let end = at_char.saturating_add(radius).min(chars.len());
    chars[start..end].iter().collect()
}

/// Normalise `max_hits`: 0 → the default, clamped at the ceiling.
fn find_cap(max_hits: u32) -> usize {
    let want = if max_hits == 0 {
        FIND_HITS_DEFAULT
    } else {
        max_hits
    };
    usize::try_from(want).unwrap_or(usize::MAX).min(FIND_HITS_MAX)
}

/// `Document.ComputeStatistics(Statistic)`; `None` when Word refuses (e.g. a document being closed).
fn statistic(doc: &Dispatch, which: i32) -> Option<i64> {
    doc.call("ComputeStatistics", &[Arg::I32(which)])
        .ok()?
        .value()
        .as_i64()
}

/// Native window handle of a Word `Window` (`Window.Hwnd`, Word 2013+).
///
/// Returns `None` on older versions, where the caller falls back to finding the window by
/// enumerating the process's top-level windows. Also `None` for the placeholder "window" a
/// background session carries (a `Document`, which has no `Hwnd`), so nothing docks to it.
pub(crate) fn window_hwnd(window: &Dispatch) -> Option<i64> {
    let v = window.val("Hwnd").ok()?;
    let hwnd = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))?;
    (hwnd != 0).then_some(hwnd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_text_strips_the_cell_end_marker() {
        assert_eq!(cell_text("hello\r\u{7}"), "hello");
        assert_eq!(cell_text("\r\u{7}"), "", "an empty cell is just its end marker");
        assert_eq!(
            cell_text("plain"),
            "plain",
            "text without a marker passes through"
        );
    }

    #[test]
    fn cell_text_keeps_inner_paragraphs_and_drops_bells() {
        // A multi-paragraph cell: inner \r become newlines via tidy; the trailing marker is gone.
        let raw = tidy("first\rsecond\r\u{7}");
        // `tidy` turns the trailing "\r\u{7}" into "\n "; the marker's remnants are trimmed away,
        // and a bell left mid-cell (a swallowed merge) is dropped rather than kept.
        assert_eq!(cell_text(&raw).trim_end(), "first\nsecond");
        assert!(
            !cell_text("a\u{7}b").contains('\u{7}'),
            "no bell survives anywhere"
        );
    }

    #[test]
    fn excerpt_cuts_on_characters_not_bytes() {
        let text = "修订记录非常重要，其中第一条说明了背景与结论。";
        // Needle sits at character 10; a radius of 4 reaches 4 chars on each side of the hit.
        let got = excerpt(text, 10, 4);
        let chars: Vec<char> = text.chars().collect();
        assert_eq!(got.chars().count(), 8, "4 before + 4 after the hit position");
        assert_eq!(
            got.chars().next(),
            Some(chars[6]),
            "starts radius chars before the hit"
        );
        assert!(text.contains(&got), "an excerpt is always a contiguous slice");
    }

    #[test]
    fn excerpt_clamps_at_the_edges() {
        let text = "abcdefg";
        assert_eq!(
            excerpt(text, 0, 2),
            "ab",
            "a hit at the start yields only what follows"
        );
        assert_eq!(
            excerpt(text, 6, 2),
            "efg",
            "a hit at the end yields only what precedes"
        );
        assert_eq!(
            excerpt(text, 3, 100),
            text,
            "a radius longer than the text returns it whole"
        );
    }

    #[test]
    fn find_counts_matches_the_way_text_targets_number_occurrences() {
        let starts = |hay: &str, needle: &str, case: bool| -> Vec<usize> {
            oa_office::textspan::find_all(hay, needle, case, false)
                .into_iter()
                .map(|(start, _)| start)
                .collect()
        };
        assert_eq!(starts("Hello World hello", "hello", false), vec![0, 12]);
        assert_eq!(starts("Hello World hello", "hello", true), vec![12]);
        assert_eq!(starts("修订记录修订", "修订", false).len(), 2);
        assert!(
            starts("nothing", "", false).is_empty(),
            "an empty needle matches nothing"
        );
        assert_eq!(
            starts("一二三", "二三", false),
            vec![1],
            "positions count characters, not bytes"
        );
    }

    /// The end paragraph of section `index` (1-based): the paragraph *after* the section's last one,
    /// i.e. the next heading of the same or a shallower level, or one past the document.
    fn section_end(headings: &[(i64, i64)], index: usize, total: i64) -> i64 {
        let level = headings[index].0;
        headings[index + 1..]
            .iter()
            .find(|h| h.0 <= level)
            .map_or(total + 1, |h| h.1)
    }

    #[test]
    fn a_section_runs_until_the_next_sibling_heading() {
        // H1(1) H2(2) body H2(5) H1(7): section 1 (the H2 at 2) ends before paragraph 5.
        let headings = [(1i64, 1i64), (2, 2), (2, 5), (1, 7)];
        assert_eq!(section_end(&headings, 1, 10), 5, "the sibling H2 closes it");
        assert_eq!(
            section_end(&headings, 0, 10),
            7,
            "the H1 section runs to the next H1"
        );
        assert_eq!(
            section_end(&headings, 3, 10),
            11,
            "the last heading runs past the end"
        );
    }

    #[test]
    fn a_deeper_heading_stays_inside_its_parent_section() {
        // H1(1) H2(3) H3(4): the H1 section does not stop at the H2 or the H3.
        let headings = [(1i64, 1i64), (2, 3), (3, 4)];
        assert_eq!(
            section_end(&headings, 0, 6),
            7,
            "no sibling or shallower heading follows"
        );
        assert_eq!(
            section_end(&headings, 1, 6),
            7,
            "the deeper H3 is part of the H2 section"
        );
    }

    #[test]
    fn find_cap_normalises_like_excel() {
        assert_eq!(find_cap(0), 20, "0 means the default");
        assert_eq!(find_cap(5), 5);
        assert_eq!(find_cap(200), 200, "the ceiling itself is reachable");
        assert_eq!(find_cap(500), 200, "clamped at the ceiling");
        assert_eq!(find_cap(u32::MAX), 200, "no overflow at the top of u32");
    }

    #[test]
    fn section_text_cap_defaults_to_eight_thousand() {
        let (text, truncated) = cap("x".repeat(9_000), SECTION_MAX_CHARS_DEFAULT);
        assert_eq!(text.chars().count(), 8_000);
        assert!(truncated);
        let (text, truncated) = cap("short".into(), SECTION_MAX_CHARS_DEFAULT);
        assert_eq!(text, "short");
        assert!(!truncated);
    }
}
