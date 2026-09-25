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
use oa_office::{DocInfo, EditOp, EditReport, OfficeError, ReadQuery, ReadResult, SaveTarget, Target, UndoToken};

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
    fn create(&self, application: &Dispatch, template: Option<&str>, visible: bool) -> Result<(Dispatch, Dispatch), OfficeError> {
        let documents = application.obj("Documents")?;
        let mut args: Vec<Arg<'_>> = match template {
            Some(path) => vec![Arg::Str(path)],
            None => Vec::new(),
        };
        if let Some(v) = crate::background::word_documents_add_visible_arg(visible) {
            args.push(Arg::Missing);
            args.push(Arg::Missing);
            args.push(Arg::I32(v));
        }
        let document = match documents.call("Add", &args) {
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
        Ok((document, window))
    }

    fn info(&self, s: &Session) -> Result<DocInfo, OfficeError> {
        let doc = &s.document;
        // An unsaved document has a `Path` of "" — report it as "no path yet" rather than "".
        let path = doc.string("Path").unwrap_or_default();
        Ok(DocInfo {
            app: s.app,
            kind: DocKind::Word,
            app_version: s.application.string("Version").unwrap_or_default(),
            name: doc.string("Name").unwrap_or_default(),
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
    fn save(&self, s: &Session, target: &SaveTarget) -> Result<(), OfficeError> {
        crate::save::word(s, target)
    }
    fn close(&self, s: &Session, save: bool) -> Result<(), OfficeError> {
        // `Document.Close([SaveChanges])`: wdDoNotSaveChanges (0) discards unsaved edits.
        s.document
            .call("Close", &[Arg::I32(crate::background::word_close_save_changes(save))])
            .map(|_| ())
    }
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
    const WD_OUTLINE_LEVEL_BODY_TEXT: i64 = 10;
    let paragraphs = doc.obj("Paragraphs")?;
    let count = paragraphs.int("Count")?;
    let mut out = Vec::new();
    for i in 1..=count {
        // Stop early on a very long document: the outline is a map, not the content.
        if out.len() >= 200 {
            break;
        }
        let Ok(paragraph) = paragraphs.call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?.object("Item") else {
            continue;
        };
        let level = paragraph.int("OutlineLevel").unwrap_or(WD_OUTLINE_LEVEL_BODY_TEXT);
        if level >= WD_OUTLINE_LEVEL_BODY_TEXT {
            continue;
        }
        let text = paragraph.obj("Range").and_then(|r| r.string("Text")).unwrap_or_default();
        let text = tidy(&text).trim().to_owned();
        if !text.is_empty() {
            out.push(serde_json::json!({ "level": level, "text": text, "paragraph": i }));
        }
    }
    Ok(out)
}

/// What the user has selected right now, with the paragraph it sits in.
fn selection(s: &Session) -> Result<ReadResult, OfficeError> {
    // `Selection` belongs to the application, not the document: it is whatever is selected in the
    // active window.
    let selection = s.application.obj("Selection")?;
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

/// Paragraphs `from..=to` (1-based, inclusive), capped at `max_chars`.
fn paragraphs(s: &Session, from: u32, to: u32, max_chars: u32) -> Result<ReadResult, OfficeError> {
    let paragraphs = s.document.obj("Paragraphs")?;
    let count = paragraphs.int("Count")?;
    let first = i64::from(from.max(1));
    let last = i64::from(to).min(count);
    let mut items = Vec::new();
    let mut chars = 0usize;
    let mut truncated = false;
    for i in first..=last {
        let Ok(paragraph) = paragraphs.call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?.object("Item") else {
            continue;
        };
        let text = tidy(&paragraph.obj("Range").and_then(|r| r.string("Text")).unwrap_or_default());
        chars += text.chars().count();
        if max_chars > 0 && chars > max_chars as usize {
            truncated = true;
            break;
        }
        items.push(serde_json::json!({ "index": i, "text": text }));
    }
    Ok(ReadResult {
        data: serde_json::json!({ "total": count, "paragraphs": items }),
        truncated,
    })
}

/// `Document.ComputeStatistics(Statistic)`; `None` when Word refuses (e.g. a document being closed).
fn statistic(doc: &Dispatch, which: i32) -> Option<i64> {
    doc.call("ComputeStatistics", &[Arg::I32(which)]).ok()?.value().as_i64()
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
