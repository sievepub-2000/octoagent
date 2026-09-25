//! `ExcelAdapter`: the Excel object model (§8.3).
//!
//! Documented members only, exactly as Microsoft's Excel VBA reference defines them:
//! `Application.Workbooks.Add`, `Workbook.Windows`, `Worksheet.UsedRange`, `Range.Value2`.
//!
//! One Excel quirk shapes the code below: `AccessibleObjectFromWindow` hands back an Excel
//! `Window`, and a `Window` has no documented way to reach its workbook directly. The route that
//! *is* documented is `Window.ActiveSheet.Parent` — a worksheet's parent is its workbook.

use oa_core::DocKind;
use oa_office::{DocInfo, EditOp, EditReport, OfficeError, ReadQuery, ReadResult, SaveTarget, Target, UndoToken};

use crate::dispatch::{Arg, Dispatch};
use crate::session::{Adapter, ApplyCtx, Session};

pub(crate) struct ExcelAdapter;
pub(crate) static EXCEL: ExcelAdapter = ExcelAdapter;

fn todo_op(what: &str) -> OfficeError {
    OfficeError::Unsupported(format!("excel.{what} not implemented yet"))
}

/// Cells read in one `Summary`. A used range can be millions of cells; the summary is a map.
const SUMMARY_CELLS: i64 = 2_000;

impl Adapter for ExcelAdapter {
    fn open(&self, window: &Dispatch) -> Result<(Dispatch, Dispatch), OfficeError> {
        // `Worksheet.Parent` is the workbook — the documented way up from a window.
        let workbook = window.obj("ActiveSheet")?.obj("Parent")?;
        let application = workbook.obj("Application")?;
        Ok((application, workbook))
    }

    /// `Workbooks.Add([Template])`. A new workbook inherits the application's visibility, so
    /// background mode needs nothing extra here (the driver has already set `Visible = False`).
    fn create(&self, application: &Dispatch, template: Option<&str>, _visible: bool) -> Result<(Dispatch, Dispatch), OfficeError> {
        let workbooks = application.obj("Workbooks")?;
        let workbook = match template {
            Some(path) => workbooks.call("Add", &[Arg::Str(path)])?.object("Add")?,
            None => workbooks.call("Add", &[])?.object("Add")?,
        };
        // A workbook always has at least one window; index 1 is the one Excel just showed.
        let window = workbook.obj("Windows")?.call("Item", &[Arg::I32(1)])?.object("Item")?;
        Ok((workbook, window))
    }

    fn info(&self, s: &Session) -> Result<DocInfo, OfficeError> {
        let book = &s.document;
        let path = book.string("Path").unwrap_or_default();
        Ok(DocInfo {
            app: s.app,
            kind: DocKind::Excel,
            app_version: s.application.string("Version").unwrap_or_default(),
            name: book.string("Name").unwrap_or_default(),
            path: (!path.is_empty()).then(|| path.clone()),
            saved: book.boolean("Saved").unwrap_or(false),
            read_only: book.boolean("ReadOnly").unwrap_or(false),
            protected_view: false,
            units: u32::try_from(book.obj("Worksheets").and_then(|w| w.int("Count")).unwrap_or(0)).unwrap_or(0),
            size_hint: u64::try_from(used_cells(book).unwrap_or(0)).unwrap_or(0),
        })
    }

    fn read(&self, s: &Session, q: &ReadQuery) -> Result<ReadResult, OfficeError> {
        match q {
            ReadQuery::Summary | ReadQuery::Sheets => summary(s),
            _ => Err(todo_op("read of this query")),
        }
    }

    fn apply(&self, s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError> {
        crate::excel_edit::apply(s, ops, ctx)
    }
    fn undo(&self, s: &Session, token: &UndoToken, snapshot: Option<&[u8]>) -> Result<(), OfficeError> {
        crate::excel_edit::undo(s, token, snapshot)
    }
    fn select(&self, s: &Session, target: &Target) -> Result<(), OfficeError> {
        crate::excel_edit::select(s, target)
    }
    fn save(&self, s: &Session, target: &SaveTarget) -> Result<(), OfficeError> {
        crate::save::excel(s, target)
    }
    fn close(&self, s: &Session, save: bool) -> Result<(), OfficeError> {
        // `Workbook.Close([SaveChanges])` takes a real VARIANT boolean.
        s.document.call("Close", &[Arg::Bool(save)]).map(|_| ())
    }
}

/// Cells in the active sheet's used range; `None` when Excel will not answer.
fn used_cells(book: &Dispatch) -> Option<i64> {
    book.obj("ActiveSheet").ok()?.obj("UsedRange").ok()?.obj("Cells").ok()?.int("Count").ok()
}

/// Every sheet with its used range, plus a text rendering of the first sheet's cells.
fn summary(s: &Session) -> Result<ReadResult, OfficeError> {
    let book = &s.document;
    let sheets = book.obj("Worksheets")?;
    let count = sheets.int("Count")?;
    let mut list = Vec::new();
    let mut text = String::new();
    let mut truncated = false;
    for i in 1..=count {
        let Ok(sheet) = sheets.call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?.object("Item") else {
            continue;
        };
        let name = sheet.string("Name").unwrap_or_default();
        let used = sheet.obj("UsedRange").ok();
        let address = used.as_ref().and_then(|u| u.string("Address").ok()).unwrap_or_default();
        let cells = used.as_ref().and_then(|u| u.obj("Cells").ok()).and_then(|c| c.int("Count").ok()).unwrap_or(0);
        list.push(serde_json::json!({ "name": name, "used_range": address, "cells": cells }));
        // Only the first sheet is rendered as text: the rest are named so the model can ask.
        if i == 1 {
            if let Some(used) = used {
                let (rendered, cut) = render(&used, SUMMARY_CELLS);
                text = rendered;
                truncated |= cut;
            }
        }
    }
    Ok(ReadResult {
        data: serde_json::json!({
            "name": book.string("Name").unwrap_or_default(),
            "sheets": list,
            "text": text,
        }),
        truncated,
    })
}

/// Render a range as tab-separated rows, stopping after `budget` cells.
fn render(range: &Dispatch, budget: i64) -> (String, bool) {
    let Ok(rows) = range.obj("Rows").and_then(|r| r.int("Count")) else {
        return (String::new(), false);
    };
    let Ok(columns) = range.obj("Columns").and_then(|c| c.int("Count")) else {
        return (String::new(), false);
    };
    let mut out = String::new();
    let mut seen = 0i64;
    for row in 1..=rows {
        if seen >= budget {
            return (out, true);
        }
        let mut line = String::new();
        for column in 1..=columns {
            // `Range.Cells(row, column).Text` is the displayed value: formatted the way the user
            // sees it, which is what a summary should carry (`Value2` is the raw number).
            let cell = range
                .call("Cells", &[Arg::I32(i32::try_from(row).unwrap_or(1)), Arg::I32(i32::try_from(column).unwrap_or(1))])
                .ok()
                .and_then(|out| out.object("Cells").ok());
            let value = cell.and_then(|c| c.string("Text").ok()).unwrap_or_default();
            if column > 1 {
                line.push('\t');
            }
            line.push_str(&value);
            seen += 1;
        }
        if !line.trim().is_empty() {
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    (out, false)
}
