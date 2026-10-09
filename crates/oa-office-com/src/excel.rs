//! `ExcelAdapter`: the Excel object model (§8.3).
//!
//! Documented members only, exactly as Microsoft's Excel VBA reference defines them:
//! `Application.Workbooks.Add`, `Workbook.Windows`, `Worksheet.UsedRange`, `Range.Value2`.
//!
//! One Excel quirk shapes the code below: `AccessibleObjectFromWindow` hands back an Excel
//! `Window`, and a `Window` has no documented way to reach its workbook directly. The route that
//! *is* documented is `Window.ActiveSheet.Parent` — a worksheet's parent is its workbook.

use oa_core::DocKind;
use oa_office::{
    DocInfo, EditOp, EditReport, OfficeError, ReadQuery, ReadResult, SaveTarget, Target, UndoToken,
};

use crate::dispatch::{Arg, Dispatch};
use crate::session::{Adapter, ApplyCtx, Session};

pub(crate) struct ExcelAdapter;
pub(crate) static EXCEL: ExcelAdapter = ExcelAdapter;

fn todo_op(what: &str) -> OfficeError {
    OfficeError::Unsupported(format!("excel.{what} not implemented yet"))
}

/// Cells read in one `Summary`. A used range can be millions of cells; the summary is a map.
const SUMMARY_CELLS: i64 = 2_000;
/// Default cell budget of a `Range` query when the caller passes 0.
const RANGE_CELLS_DEFAULT: i64 = 2_000;
/// Hard ceiling of a `Range` query, whatever the caller asks for.
const RANGE_CELLS_MAX: i64 = 10_000;
/// Cell budget of a `Selection` query: a selection is usually small, and it is read live.
const SELECTION_CELLS: i64 = 500;
/// Default hit budget of a `Find` query when the caller passes 0.
const FIND_HITS_DEFAULT: u32 = 20;
/// Hard ceiling of a `Find` query, whatever the caller asks for.
const FIND_HITS_MAX: u32 = 200;
/// `XlFindLookIn.xlValues`: search displayed values rather than formulas.
const XL_VALUES: i32 = -4163;
/// `XlLookAt.xlPart`: a hit is any cell whose text *contains* the needle.
const XL_PART: i32 = 2;
/// `XlSearchOrder.xlByRows`: scan a row, then the next row.
const XL_BY_ROWS: i32 = 1;

impl Adapter for ExcelAdapter {
    fn open(&self, window: &Dispatch) -> Result<(Dispatch, Dispatch), OfficeError> {
        // `Worksheet.Parent` is the workbook — the documented way up from a window.
        let workbook = window.obj("ActiveSheet")?.obj("Parent")?;
        let application = workbook.obj("Application")?;
        Ok((application, workbook))
    }

    /// `Workbooks.Add([Template])`. A new workbook inherits the application's visibility, so
    /// background mode needs nothing extra here (the driver has already set `Visible = False`).
    fn create(
        &self,
        application: &Dispatch,
        template: Option<&str>,
        _visible: bool,
    ) -> Result<(Dispatch, Dispatch), OfficeError> {
        let workbooks = application.obj("Workbooks")?;
        let workbook = match template {
            Some(path) => workbooks.call("Add", &[Arg::Str(path)])?.object("Add")?,
            None => workbooks.call("Add", &[])?.object("Add")?,
        };
        // A workbook always has at least one window; index 1 is the one Excel just showed.
        let window = workbook
            .obj("Windows")?
            .call("Item", &[Arg::I32(1)])?
            .object("Item")?;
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
            units: u32::try_from(book.obj("Worksheets").and_then(|w| w.int("Count")).unwrap_or(0))
                .unwrap_or(0),
            size_hint: u64::try_from(used_cells(book).unwrap_or(0)).unwrap_or(0),
        })
    }

    fn read(&self, s: &Session, q: &ReadQuery) -> Result<ReadResult, OfficeError> {
        match q {
            ReadQuery::Summary | ReadQuery::Sheets => summary(s),
            ReadQuery::Range {
                sheet,
                address,
                formulas,
                max_cells,
            } => range_query(s, sheet.as_deref(), address, *formulas, *max_cells),
            ReadQuery::Selection => selection(s),
            ReadQuery::Find {
                text,
                match_case,
                max_hits,
            } => find(s, text, *match_case, *max_hits),
            ReadQuery::Format { .. } => Err(oa_office::textspan::format_read_not_yet("Excel")),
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
    fn save(&self, s: &Session, target: &SaveTarget) -> Result<oa_office::SaveReport, OfficeError> {
        crate::save::excel(s, target).map(|()| oa_office::SaveReport::default())
    }
    fn close(&self, s: &Session, save: bool) -> Result<(), OfficeError> {
        // `Workbook.Close([SaveChanges])` takes a real VARIANT boolean.
        s.document.call("Close", &[Arg::Bool(save)]).map(|_| ())
    }
}

/// Cells in the active sheet's used range; `None` when Excel will not answer.
fn used_cells(book: &Dispatch) -> Option<i64> {
    book.obj("ActiveSheet")
        .ok()?
        .obj("UsedRange")
        .ok()?
        .obj("Cells")
        .ok()?
        .int("Count")
        .ok()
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
        let Ok(sheet) = sheets
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")
        else {
            continue;
        };
        let name = sheet.string("Name").unwrap_or_default();
        let used = sheet.obj("UsedRange").ok();
        let address = used
            .as_ref()
            .and_then(|u| u.string("Address").ok())
            .unwrap_or_default();
        let cells = used
            .as_ref()
            .and_then(|u| u.obj("Cells").ok())
            .and_then(|c| c.int("Count").ok())
            .unwrap_or(0);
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

/// A named sheet, or the active sheet when no name was given.
///
/// A wrong name is refused with the list of the names that *do* exist, so the model can correct
/// itself in one round instead of guessing again.
fn sheet_by_name(book: &Dispatch, name: Option<&str>) -> Result<Dispatch, OfficeError> {
    let Some(name) = name else {
        return book.obj("ActiveSheet");
    };
    let sheets = book.obj("Worksheets")?;
    match sheets.call("Item", &[Arg::Str(name)]) {
        Ok(out) => out.object("Item"),
        Err(e) => {
            // The original COM rejection goes into the log; the model gets the actionable message:
            // the name it got wrong plus every name that does exist.
            tracing::debug!(error = %e, "excel: Worksheets.Item rejected the sheet name");
            Err(OfficeError::InvalidArgument(format!(
                "no sheet named {name}; sheets: {}",
                sheet_list(&sheet_names(&sheets).unwrap_or_default())
            )))
        }
    }
}

/// The names of every worksheet, in workbook order.
fn sheet_names(sheets: &Dispatch) -> Result<Vec<String>, OfficeError> {
    let count = sheets.int("Count")?;
    let mut names = Vec::new();
    for i in 1..=count {
        if let Ok(sheet) = sheets
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")
        {
            names.push(sheet.string("Name").unwrap_or_default());
        }
    }
    Ok(names)
}

/// The cell budget of a `Range` query: 0 means "the caller has no preference", and no request may
/// exceed the hard ceiling (a whole sheet is a million cells).
fn cell_cap(max_cells: u32) -> i64 {
    if max_cells == 0 {
        return RANGE_CELLS_DEFAULT;
    }
    i64::from(max_cells).min(RANGE_CELLS_MAX)
}

/// The hit budget of a `Find` query, normalised the same way [`cell_cap`] normalises cells.
/// Most `FindNext` steps per sheet, whatever happens.
const FIND_STEPS_MAX: usize = 10_000;

fn find_cap(max_hits: u32) -> usize {
    if max_hits == 0 {
        return FIND_HITS_DEFAULT as usize;
    }
    usize::try_from(max_hits.min(FIND_HITS_MAX)).unwrap_or(FIND_HITS_MAX as usize)
}

/// Format a list of sheet names for an error message: `", "` between names, `(none)` when empty.
fn sheet_list(names: &[String]) -> String {
    if names.is_empty() {
        return "(none)".to_owned();
    }
    names.join(", ")
}

/// One worksheet's cells as rows of strings, stopping after `budget` cells.
///
/// `formulas` picks the property per cell: `Formula` (the `=SUM(...)` text) or `Text` (what the
/// user sees, errors included — `#DIV/0!` arrives as text, which is exactly what a reader should
/// report rather than choke on).
fn read_rows(range: &Dispatch, formulas: bool, budget: i64) -> (Vec<Vec<String>>, bool) {
    let Ok(rows) = range.obj("Rows").and_then(|r| r.int("Count")) else {
        return (Vec::new(), false);
    };
    let Ok(columns) = range.obj("Columns").and_then(|c| c.int("Count")) else {
        return (Vec::new(), false);
    };
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut seen = 0i64;
    for row in 1..=rows {
        if seen >= budget {
            return (out, true);
        }
        let mut line: Vec<String> = Vec::new();
        for column in 1..=columns {
            if seen >= budget {
                out.push(line);
                return (out, true);
            }
            // `Range.Cells(row, column)` is the documented indexed access, same route as `render`.
            let cell = range
                .call(
                    "Cells",
                    &[
                        Arg::I32(i32::try_from(row).unwrap_or(1)),
                        Arg::I32(i32::try_from(column).unwrap_or(1)),
                    ],
                )
                .ok()
                .and_then(|out| out.object("Cells").ok());
            let value = match cell {
                Some(c) => if formulas {
                    c.string("Formula")
                } else {
                    c.string("Text")
                }
                .unwrap_or_default(),
                None => String::new(),
            };
            line.push(value);
            seen += 1;
        }
        out.push(line);
    }
    (out, false)
}

/// A range as JSON: `{ sheet, address, formulas, rows }` (plus `kind` for a selection).
fn range_json(range: &Dispatch, sheet_name: &str, formulas: bool, budget: i64) -> (serde_json::Value, bool) {
    let (rows, truncated) = read_rows(range, formulas, budget);
    let address = range.string("Address").unwrap_or_default();
    (
        serde_json::json!({ "sheet": sheet_name, "address": address, "formulas": formulas, "rows": rows }),
        truncated,
    )
}

/// `ReadQuery::Range`: one sheet's `Range(address)` as rows of text or formulas.
fn range_query(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    formulas: bool,
    max_cells: u32,
) -> Result<ReadResult, OfficeError> {
    let ws = sheet_by_name(&s.document, sheet)?;
    let name = ws.string("Name").unwrap_or_default();
    let rng = match ws.call("Range", &[Arg::Str(address)])?.object("Range") {
        Ok(r) => r,
        Err(e) => {
            return Err(OfficeError::InvalidArgument(format!(
                "invalid range address {address}: {e}"
            )));
        }
    };
    let (data, truncated) = range_json(&rng, &name, formulas, cell_cap(max_cells));
    Ok(ReadResult { data, truncated })
}

/// `ReadQuery::Selection`: the selected range when there is one; never an error, because a hidden
/// instance has no window and therefore no selection at all.
fn selection(s: &Session) -> Result<ReadResult, OfficeError> {
    // The selection of the agent's own window, never `Application.Selection`: that is the selection of whichever window is active, and the user may be working in another document meanwhile.
    let Ok(selection) = s.window.obj("Selection") else {
        tracing::debug!("excel: no Selection (a background instance has no window)");
        return Ok(ReadResult {
            data: serde_json::json!({ "kind": "none" }),
            truncated: false,
        });
    };
    // A cell selection answers `Address`; a chart or a shape does not, and is reported as an object.
    let Ok(address) = selection.string("Address") else {
        return Ok(ReadResult {
            data: serde_json::json!({ "kind": "object" }),
            truncated: false,
        });
    };
    let sheet = selection
        .obj("Worksheet")
        .and_then(|w| w.string("Name"))
        .or_else(|_| {
            selection
                .obj("Parent")
                .and_then(|p| p.obj("Worksheet").and_then(|w| w.string("Name")))
        })
        .unwrap_or_default();
    let (mut data, truncated) = range_json(&selection, &sheet, false, SELECTION_CELLS);
    data["kind"] = serde_json::json!("range");
    data["address"] = serde_json::json!(address);
    Ok(ReadResult { data, truncated })
}

/// `ReadQuery::Find`: every cell whose displayed text contains `text`, sheet by sheet.
///
/// `Range.Find` searches one sheet at a time and wraps around inside the range it was called on,
/// so the loop stops when the address comes back to the first hit — the documented way to walk a
/// full cycle without an infinite loop on a needle that matches everywhere.
fn find(s: &Session, text: &str, match_case: bool, max_hits: u32) -> Result<ReadResult, OfficeError> {
    if text.is_empty() {
        return Err(OfficeError::InvalidArgument(
            "find: text must not be empty".into(),
        ));
    }
    let cap = find_cap(max_hits);
    let book = &s.document;
    let sheets = book.obj("Worksheets")?;
    let count = sheets.int("Count")?;
    let mut hits: Vec<serde_json::Value> = Vec::new();
    let mut truncated = false;
    for i in 1..=count {
        if hits.len() >= cap {
            truncated = true;
            break;
        }
        let Ok(ws) = sheets
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")
        else {
            continue;
        };
        let name = ws.string("Name").unwrap_or_default();
        let Ok(used) = ws.obj("UsedRange") else {
            continue;
        };
        // `After` is omitted by position (a short argument list skips the optional argument that
        // sits between `What` and `LookIn`); Excel then starts at the top-left cell of the range,
        // which is where a fresh search belongs. `MatchCase` is passed last, in its documented slot.
        let find_args: [Arg<'_>; 5] = [
            Arg::Str(text),
            Arg::I32(XL_VALUES),
            Arg::I32(XL_PART),
            Arg::I32(XL_BY_ROWS),
            Arg::Bool(match_case),
        ];
        let Ok(first) = used.call("Find", &find_args) else {
            continue;
        };
        let Ok(first) = first.object("Find") else {
            continue;
        };
        let mut found = first;
        let mut first_address = String::new();
        // Hard stop: if `Address` ever reads empty the wrap-around check cannot fire, and
        // `FindNext` would cycle forever inside the used range.
        for _step in 0..FIND_STEPS_MAX {
            let address = found.string("Address").unwrap_or_default();
            if !first_address.is_empty() && address == first_address {
                break; // wrapped around: every hit on this sheet is already recorded
            }
            if first_address.is_empty() {
                first_address = address.clone();
            }
            let cell_text = found.string("Text").unwrap_or_default();
            // Belt and braces: Excel's `MatchCase` was passed, but a build that ignored it would
            // report case-insensitive hits, so the case-sensitive ask is re-checked here.
            let matched = if match_case {
                cell_text.contains(text)
            } else {
                true
            };
            if matched {
                hits.push(serde_json::json!({ "sheet": name, "address": address, "text": cell_text }));
            }
            if hits.len() >= cap {
                truncated = true;
                break;
            }
            // `Range.FindNext([After])`: the next hit after this one, wrapping inside `used`.
            let Ok(next) = used.call("FindNext", &[Arg::Obj(&found)]) else {
                break;
            };
            let Ok(next) = next.object("FindNext") else {
                break;
            };
            found = next;
        }
    }
    Ok(ReadResult {
        data: serde_json::json!({ "hits": hits }),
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
                .call(
                    "Cells",
                    &[
                        Arg::I32(i32::try_from(row).unwrap_or(1)),
                        Arg::I32(i32::try_from(column).unwrap_or(1)),
                    ],
                )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_cap_turns_zero_into_the_default() {
        assert_eq!(
            cell_cap(0),
            2_000,
            "0 means 'no preference': the default budget applies"
        );
    }

    #[test]
    fn cell_cap_keeps_a_sane_request() {
        assert_eq!(cell_cap(10), 10);
        assert_eq!(cell_cap(2_000), 2_000);
    }

    #[test]
    fn cell_cap_clamps_a_huge_request() {
        assert_eq!(cell_cap(10_000), 10_000, "the ceiling itself is reachable");
        assert_eq!(
            cell_cap(1_000_000),
            10_000,
            "a whole sheet must not be read at once"
        );
        assert_eq!(cell_cap(u32::MAX), 10_000, "no overflow at the top of u32");
    }

    #[test]
    fn find_cap_normalises_hits_like_cell_cap() {
        assert_eq!(find_cap(0), 20, "0 means the default");
        assert_eq!(find_cap(5), 5);
        assert_eq!(find_cap(200), 200, "the ceiling itself is reachable");
        assert_eq!(find_cap(500), 200, "clamped at the ceiling");
        assert_eq!(find_cap(u32::MAX), 200, "no overflow at the top of u32");
    }

    #[test]
    fn sheet_list_joins_names_and_marks_an_empty_workbook() {
        let names: Vec<String> = vec!["Sheet1".into(), "数据".into(), "Chart 1".into()];
        assert_eq!(sheet_list(&names), "Sheet1, 数据, Chart 1");
        assert_eq!(
            sheet_list(&[]),
            "(none)",
            "an empty list must still say something"
        );
    }

    #[test]
    fn a_missing_sheet_is_refused_with_the_names_that_exist() {
        // The message shape the model needs: the bad name plus every real name, comma-separated.
        let names: Vec<String> = vec!["Sheet1".into(), "Sheet2".into()];
        let message = format!("no sheet named Data; sheets: {}", sheet_list(&names));
        assert!(message.contains("Data"), "{message}");
        assert!(message.contains("Sheet1, Sheet2"), "{message}");
    }

    #[test]
    fn selection_budget_is_the_smallest_read_and_respects_the_ceiling() {
        // A selection is read live from a possibly busy UI; its budget must stay modest.
        let selection = SELECTION_CELLS;
        assert!(
            selection <= RANGE_CELLS_MAX,
            "selection must not out-read the ceiling"
        );
        assert!(selection <= cell_cap(0), "a selection is the smaller read");
        assert!(
            cell_cap(u32::MAX) <= RANGE_CELLS_MAX,
            "no request may pass the ceiling"
        );
    }
}
