//! `ExcelAdapter`: the Excel object model (§8.3).
//!
//! Documented members only, exactly as Microsoft's Excel VBA reference defines them:
//! `Application.Workbooks.Add` / `Open`, `Workbook.Windows`, `Worksheet.UsedRange`,
//! `Range.Value2`.
//!
//! One Excel quirk shapes the code below: `AccessibleObjectFromWindow` hands back an Excel
//! `Window`, and a `Window` has no documented way to reach its workbook directly. The route that
//! *is* documented is `Window.ActiveSheet.Parent` — a worksheet's parent is its workbook.
//!
//! Reads fetch a block's values in one call (`Range.Value2`, or `Formula2` for formulas) instead
//! of one call per cell; a date-formatted column comes back as dates. Only the displayed text
//! (`values: "text"`) is read cell by cell.

use oa_core::DocKind;
use oa_office::excelkit::{self, DateKind};
use oa_office::{
    DocInfo, EditOp, EditReport, OfficeError, RangeValues, ReadQuery, ReadResult, SaveTarget, Target,
    UndoToken,
};
use serde_json::{Value, json};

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
/// Most cells read one by one for `values: "text"` (each is a call).
const TEXT_CELLS_MAX: i64 = 2_000;
/// Cell budget of a `Selection` query: a selection is usually small, and it is read live.
const SELECTION_CELLS: i64 = 500;
/// Default hit budget of a `Find` query when the caller passes 0.
const FIND_HITS_DEFAULT: u32 = 20;
/// Hard ceiling of a `Find` query, whatever the caller asks for.
const FIND_HITS_MAX: u32 = 200;
/// Largest used range a `Find` reads in one call; a bigger sheet is searched with `Range.Find`.
const FIND_BULK_CELLS: i64 = 200_000;
/// `XlFindLookIn.xlValues`: search displayed values rather than formulas.
const XL_VALUES: i32 = -4163;
/// `XlLookAt.xlPart`: a hit is any cell whose text *contains* the needle.
const XL_PART: i32 = 2;
/// `XlSearchOrder.xlByRows`: scan a row, then the next row.
const XL_BY_ROWS: i32 = 1;
/// `XlUpdateLinks`: 0 = do not update external links while opening (no prompt either).
const XL_UPDATE_LINKS_NEVER: i32 = 0;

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
        let window = first_window(&workbook)?;
        Ok((workbook, window))
    }

    /// `Workbooks.Open` with nothing that can ask: links not updated (`UpdateLinks:=0`), no
    /// read-only recommendation, an empty password (a protected file fails instead of asking), not
    /// in the recent-files list, a CSV read with the system's separators (`Local:=True`), macros
    /// off while the file opens and Excel's alerts off for the call. A CSV with Chinese text and
    /// no byte order mark — UTF-8, or the ANSI code page (GBK) — is opened from a copy in UTF-8
    /// with the mark, the one encoding Excel never guesses wrong (it read a GBK file as UTF-8,
    /// every character a "?", 2026-10-10); saving it in place writes the original file in its own
    /// encoding. A workbook Excel already has open is used as it is.
    fn open_file(
        &self,
        application: &Dispatch,
        path: &str,
        read_only: bool,
        _visible: bool,
    ) -> Result<(Dispatch, Dispatch), OfficeError> {
        let workbooks = application.obj("Workbooks")?;
        for i in 1..=workbooks.int("Count").unwrap_or(0) {
            if let Ok(book) = workbooks
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                .and_then(|o| o.object("Item"))
                && book
                    .string("FullName")
                    .is_ok_and(|full| full.eq_ignore_ascii_case(path))
            {
                let window = first_window(&book)?;
                return Ok((book, window));
            }
        }
        let csv = std::path::Path::new(path)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("csv"));
        let source = if csv {
            utf8_csv_copy(path)?.unwrap_or_else(|| path.to_owned())
        } else {
            path.to_owned()
        };
        let opened = {
            let _alerts = crate::excel_edit::AlertsOff::new(application);
            crate::word::with_macros_disabled(application, || {
                workbooks.call(
                    "Open",
                    &[
                        Arg::Str(&source),
                        Arg::I32(XL_UPDATE_LINKS_NEVER), // UpdateLinks
                        Arg::Bool(read_only),            // ReadOnly
                        Arg::Missing,                    // Format
                        Arg::Str(""),                    // Password
                        Arg::Str(""),                    // WriteResPassword
                        Arg::Bool(true),                 // IgnoreReadOnlyRecommended
                        Arg::Missing,                    // Origin
                        Arg::Missing,                    // Delimiter
                        Arg::Missing,                    // Editable
                        Arg::Bool(false),                // Notify
                        Arg::Missing,                    // Converter
                        Arg::Bool(false),                // AddToMru
                        Arg::Bool(csv),                  // Local
                    ],
                )
            })
        };
        let book = opened
            .map_err(|e| e.with_note(&format!("opening {path}")))?
            .object("Open")?;
        let window = first_window(&book)?;
        Ok((book, window))
    }

    fn info(&self, s: &Session) -> Result<DocInfo, OfficeError> {
        let book = &s.document;
        let mut path = book.string("Path").unwrap_or_default();
        let mut name = book.string("Name").unwrap_or_default();
        // A CSV opened from a marked copy is the original file for the user (until a save as
        // gives the workbook a file of its own).
        if let Some(original) = csv_original(s) {
            if let Some(folder) = original.parent() {
                path = folder.display().to_string();
            }
            if let Some(file) = original.file_name() {
                name = file.to_string_lossy().into_owned();
            }
        }
        Ok(DocInfo {
            app: s.app,
            kind: DocKind::Excel,
            app_version: s.application.string("Version").unwrap_or_default(),
            name,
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
            ReadQuery::Summary => summary(s),
            ReadQuery::Sheets => sheets(s),
            ReadQuery::Range {
                sheet,
                address,
                formulas,
                values,
                max_cells,
            } => range_query(
                s,
                sheet.as_deref(),
                address,
                RangeValues::of(*values, *formulas),
                *max_cells,
            ),
            ReadQuery::Selection => selection(s),
            ReadQuery::Find {
                text,
                match_case,
                max_hits,
            } => find(s, text, *match_case, *max_hits),
            ReadQuery::Format { target } => {
                let (data, truncated) = crate::excel_format::read_format(s, target)?;
                Ok(ReadResult { data, truncated })
            }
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
        crate::save::excel(s, target)
    }
    fn close(&self, s: &Session, save: bool) -> Result<(), OfficeError> {
        // `Workbook.Close([SaveChanges])` takes a real VARIANT boolean.
        s.document.call("Close", &[Arg::Bool(save)]).map(|_| ())
    }
}

/// `Workbook.Windows(1)`.
fn first_window(book: &Dispatch) -> Result<Dispatch, OfficeError> {
    book.obj("Windows")?.call("Item", &[Arg::I32(1)])?.object("Item")
}

/// Where a UTF-8 CSV without a byte order mark is copied (with the mark) for Excel to open.
fn csv_copies() -> std::path::PathBuf {
    std::env::temp_dir().join("OctoAgent").join("csv-edits")
}

/// The original CSV while the workbook is still the marked copy Excel opened in its place;
/// `None` once the workbook has a file of its own (any save as) and for every other workbook.
pub(crate) fn csv_original(s: &Session) -> Option<std::path::PathBuf> {
    let opened = s.opened.as_deref()?;
    let full = s.document.string("FullName").ok()?;
    is_csv_copy(std::path::Path::new(&full), &opened.path, &csv_copies()).then(|| opened.path.clone())
}

/// Whether `full` (the workbook's file) is a marked copy of `original` in `copies`.
pub(crate) fn is_csv_copy(
    full: &std::path::Path,
    original: &std::path::Path,
    copies: &std::path::Path,
) -> bool {
    let same =
        |a: &std::path::Path, b: &std::path::Path| match (std::fs::canonicalize(a), std::fs::canonicalize(b))
        {
            (Ok(a), Ok(b)) => a == b,
            _ => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
        };
    !same(full, original) && full.parent().is_some_and(|folder| same(folder, copies))
}

/// A CSV without a byte order mark that holds non-ASCII text — UTF-8 or the ANSI code page — as
/// UTF-8 with the mark in the temp folder, whose path is returned; `None` for a file Excel reads
/// right as it is (marked, or plain ASCII).
fn utf8_csv_copy(path: &str) -> Result<Option<String>, OfficeError> {
    let bytes =
        std::fs::read(path).map_err(|e| OfficeError::InvalidArgument(format!("cannot read {path}: {e}")))?;
    let text: Vec<u8> = if needs_bom(&bytes) {
        bytes
    } else if is_ansi(&bytes) {
        ansi_to_utf8(&bytes).ok_or_else(|| {
            OfficeError::InvalidArgument(format!(
                "{path} is neither UTF-8 nor text in this computer's code page"
            ))
        })?
    } else {
        return Ok(None);
    };
    let bytes = text;
    let folder = csv_copies();
    std::fs::create_dir_all(&folder)
        .map_err(|e| OfficeError::Com(format!("cannot create {}: {e}", folder.display())))?;
    let name = std::path::Path::new(path)
        .file_name()
        .map_or_else(|| "data.csv".into(), |n| n.to_string_lossy().into_owned());
    let copy = crate::save::unique(&folder.join(name));
    let mut marked = vec![0xEF, 0xBB, 0xBF];
    marked.extend_from_slice(&bytes);
    std::fs::write(&copy, marked)
        .map_err(|e| OfficeError::Com(format!("cannot write {}: {e}", copy.display())))?;
    Ok(Some(copy.display().to_string()))
}

/// Text in the ANSI code page: no byte order mark (UTF-8 or UTF-16) and not UTF-8.
pub(crate) fn is_ansi(bytes: &[u8]) -> bool {
    !bytes.starts_with(&[0xEF, 0xBB, 0xBF])
        && !bytes.starts_with(&[0xFF, 0xFE])
        && !bytes.starts_with(&[0xFE, 0xFF])
        && std::str::from_utf8(bytes).is_err()
}

/// ANSI-code-page text (GBK on a Chinese system) as UTF-8; `None` when it does not decode.
fn ansi_to_utf8(bytes: &[u8]) -> Option<Vec<u8>> {
    use windows::Win32::Globalization::{CP_ACP, MB_ERR_INVALID_CHARS, MultiByteToWideChar};
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    // SAFETY: the first call only measures; the second writes into a buffer of that length.
    let wide = unsafe {
        let n = MultiByteToWideChar(CP_ACP, MB_ERR_INVALID_CHARS, bytes, None);
        if n <= 0 {
            return None;
        }
        let mut wide = vec![0u16; usize::try_from(n).ok()?];
        let written = MultiByteToWideChar(CP_ACP, MB_ERR_INVALID_CHARS, bytes, Some(&mut wide));
        if written != n {
            return None;
        }
        wide
    };
    String::from_utf16(&wide).ok().map(String::into_bytes)
}

/// UTF-8 with non-ASCII text and no byte order mark.
pub(crate) fn needs_bom(bytes: &[u8]) -> bool {
    !bytes.starts_with(&[0xEF, 0xBB, 0xBF]) && !bytes.is_ascii() && std::str::from_utf8(bytes).is_ok()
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

/// Every sheet with its used range and what it holds, plus a text rendering of the first
/// sheet's cells.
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
        let mut entry = json!({ "name": name, "used_range": address, "cells": cells });
        let count_of = |collection: &str| -> i64 {
            sheet
                .call(collection, &[])
                .and_then(|o| o.object(collection))
                .and_then(|c| c.int("Count"))
                .unwrap_or(0)
        };
        for (collection, key) in [
            ("ChartObjects", "charts"),
            ("ListObjects", "tables"),
            ("PivotTables", "pivots"),
        ] {
            let n = count_of(collection);
            if n > 0 {
                entry[key] = json!(n);
            }
        }
        list.push(entry);
        // Only the first sheet is rendered as text: the rest are named so the model can ask.
        if i == 1
            && let Some(used) = used
        {
            let (rows, cut) = block_values(&used, SUMMARY_CELLS)?;
            text = render(&rows);
            truncated |= cut;
        }
    }
    let charts = book.obj("Charts").and_then(|c| c.int("Count")).unwrap_or(0);
    let mut data = json!({
        "name": book.string("Name").unwrap_or_default(),
        "sheets": list,
        "text": text,
    });
    if charts > 0 {
        data["chart_sheets"] = json!(charts);
    }
    Ok(ReadResult { data, truncated })
}

/// `ReadQuery::Sheets`: each sheet with its tables, charts, pivots, validations and conditional
/// formats; the chart sheets; the names; the file format and whether the workbook holds VBA.
fn sheets(s: &Session) -> Result<ReadResult, OfficeError> {
    let book = &s.document;
    let worksheets = book.obj("Worksheets")?;
    let mut list = Vec::new();
    for i in 1..=worksheets.int("Count")? {
        let Ok(sheet) = worksheets
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")
        else {
            continue;
        };
        let used = sheet.obj("UsedRange").ok();
        let mut entry = json!({
            "name": sheet.string("Name").unwrap_or_default(),
            "used_range": used.as_ref().and_then(|u| u.string("Address").ok()),
            "cells": used.as_ref().and_then(|u| u.obj("Cells").ok()).and_then(|c| c.int("Count").ok()),
        });
        if let Some(cell) = crate::excel_data::frozen_cell(s, &sheet) {
            entry["frozen"] = json!(cell);
        }
        for (key, items) in [
            ("tables", crate::excel_data::tables_json(&sheet)),
            ("charts", crate::excel_chart::charts_json(&sheet)),
            ("pivots", crate::excel_data::pivots_json(&sheet)),
            ("validations", crate::excel_data::validations_json(&sheet)),
            ("conditional_formats", crate::excel_data::conditions_json(&sheet)),
        ] {
            if !items.is_empty() {
                entry[key] = json!(items);
            }
        }
        list.push(entry);
    }
    let chart_sheets: Vec<Value> = book
        .obj("Charts")
        .map(|charts| {
            (1..=charts.int("Count").unwrap_or(0))
                .filter_map(|i| {
                    let chart = charts
                        .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                        .ok()?
                        .object("Item")
                        .ok()?;
                    let mut entry = crate::excel_chart::chart_json(&chart);
                    entry["name"] = json!(chart.string("Name").unwrap_or_default());
                    Some(entry)
                })
                .collect()
        })
        .unwrap_or_default();
    let mut data = json!({
        "name": book.string("Name").unwrap_or_default(),
        "sheets": list,
        "names": crate::excel_data::names_json(book),
        "file_format": book.int("FileFormat").ok(),
        "has_vba": book.boolean("HasVBProject").unwrap_or(false),
        // Reading `VBProject` fails while "Trust access to the VBA project object model" is off:
        // a read, never a change of the setting.
        "vba_access": book.obj("VBProject").is_ok(),
    });
    if !chart_sheets.is_empty() {
        data["chart_sheets"] = json!(chart_sheets);
    }
    Ok(ReadResult {
        data,
        truncated: false,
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
pub(crate) fn sheet_names(sheets: &Dispatch) -> Result<Vec<String>, OfficeError> {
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

/// Most `FindNext` steps per sheet, whatever happens.
const FIND_STEPS_MAX: usize = 10_000;

/// The hit budget of a `Find` query, normalised the same way [`cell_cap`] normalises cells.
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

/// `Value2` (or another bulk property) as rows: a block is an array of rows, one cell a scalar.
fn to_rows(v: Value) -> Vec<Vec<Value>> {
    match v {
        Value::Array(rows) => rows
            .into_iter()
            .map(|r| match r {
                Value::Array(cells) => cells,
                other => vec![other],
            })
            .collect(),
        scalar => vec![vec![scalar]],
    }
}

/// The first rows of `range` that fit in `budget` cells, and whether it was cut.
fn within_budget(range: &Dispatch, budget: i64) -> Result<(Dispatch, bool), OfficeError> {
    let rows = range.obj("Rows")?.int("Count")?;
    let columns = range.obj("Columns")?.int("Count")?;
    if rows.saturating_mul(columns) <= budget {
        return Ok((range.clone(), false));
    }
    let (keep_rows, keep_columns) = if columns > budget {
        (1, budget.max(1))
    } else {
        ((budget / columns.max(1)).max(1), columns)
    };
    let part = range
        .call(
            "Resize",
            &[
                Arg::I32(i32::try_from(keep_rows).unwrap_or(1)),
                Arg::I32(i32::try_from(keep_columns).unwrap_or(1)),
            ],
        )?
        .object("Resize")?;
    Ok((part, true))
}

/// A block's values in one call, a date-formatted column's numbers as dates.
fn block_values(range: &Dispatch, budget: i64) -> Result<(Vec<Vec<Value>>, bool), OfficeError> {
    let (block, cut) = within_budget(range, budget)?;
    let mut rows = to_rows(block.val("Value2")?);
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    for c in 0..columns {
        if !rows.iter().any(|r| r.get(c).is_some_and(Value::is_number)) {
            continue;
        }
        // One call per column: a column formatted as dates (or with one date cell among numbers,
        // which reads as no common format and stays numbers).
        let kind = block
            .get("Columns", &[Arg::I32(i32::try_from(c + 1).unwrap_or(1))])
            .and_then(|o| o.object("Columns"))
            .and_then(|col| col.string("NumberFormat"))
            .ok()
            .and_then(|f| excelkit::date_kind(&f));
        let Some(kind) = kind else { continue };
        for row in &mut rows {
            if let Some(cell) = row.get_mut(c)
                && let Some(text) = cell.as_f64().and_then(|n| excelkit::serial_to_text(n, kind))
            {
                *cell = Value::String(text);
            }
        }
    }
    Ok((rows, cut))
}

/// `ReadQuery::Range`: one sheet's `Range(address)` as rows of values, displayed text or formulas.
fn range_query(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    mode: RangeValues,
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
    let budget = cell_cap(max_cells);
    let (rows, truncated) = match mode {
        RangeValues::Value => block_values(&rng, budget)?,
        RangeValues::Formula => {
            let (block, cut) = within_budget(&rng, budget)?;
            let formulas = block.val("Formula2").or_else(|_| block.val("Formula"))?;
            (to_rows(formulas), cut)
        }
        RangeValues::Text => {
            let (rows, cut) = read_text(&rng, budget.min(TEXT_CELLS_MAX));
            (
                rows.into_iter()
                    .map(|r| r.into_iter().map(Value::String).collect())
                    .collect(),
                cut,
            )
        }
    };
    let data = json!({
        "sheet": name,
        "address": rng.string("Address").unwrap_or_default(),
        "values": mode.as_str(),
        "formulas": mode == RangeValues::Formula,
        "rows": rows,
    });
    Ok(ReadResult { data, truncated })
}

/// One block's displayed text, cell by cell, stopping after `budget` cells.
fn read_text(range: &Dispatch, budget: i64) -> (Vec<Vec<String>>, bool) {
    let Ok(rows) = range.obj("Rows").and_then(|r| r.int("Count")) else {
        return (Vec::new(), false);
    };
    let Ok(columns) = range.obj("Columns").and_then(|c| c.int("Count")) else {
        return (Vec::new(), false);
    };
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut seen = 0i64;
    for row in 1..=rows {
        let mut line: Vec<String> = Vec::new();
        for column in 1..=columns {
            if seen >= budget {
                if !line.is_empty() {
                    out.push(line);
                }
                return (out, true);
            }
            // `Range.Cells(row, column).Text` is what the user sees, errors included.
            let value = range
                .call(
                    "Cells",
                    &[
                        Arg::I32(i32::try_from(row).unwrap_or(1)),
                        Arg::I32(i32::try_from(column).unwrap_or(1)),
                    ],
                )
                .ok()
                .and_then(|out| out.object("Cells").ok())
                .and_then(|c| c.string("Text").ok())
                .unwrap_or_default();
            line.push(value);
            seen += 1;
        }
        out.push(line);
    }
    (out, false)
}

/// `ReadQuery::Selection`: the selected range when there is one; never an error, because a hidden
/// instance has no window and therefore no selection at all.
fn selection(s: &Session) -> Result<ReadResult, OfficeError> {
    // The selection of the agent's own window, never `Application.Selection`: that is the
    // selection of whichever window is active, and the user may be working in another document.
    let Ok(selection) = s.window.obj("Selection") else {
        tracing::debug!("excel: no Selection (a background instance has no window)");
        return Ok(ReadResult {
            data: json!({ "kind": "none" }),
            truncated: false,
        });
    };
    // A cell selection answers `Address`; a chart or a shape does not, and is reported as an object.
    let Ok(address) = selection.string("Address") else {
        return Ok(ReadResult {
            data: json!({ "kind": "object" }),
            truncated: false,
        });
    };
    let sheet = selection
        .obj("Worksheet")
        .and_then(|w| w.string("Name"))
        .unwrap_or_default();
    let (rows, truncated) = block_values(&selection, SELECTION_CELLS)?;
    Ok(ReadResult {
        data: json!({ "kind": "range", "sheet": sheet, "address": address, "rows": rows }),
        truncated,
    })
}

/// `ReadQuery::Find`: every match of `text` in the cells — text as it is, numbers, dates and
/// percentages as the cells show them (what Excel's own Find over values sees) — sheet by sheet, numbered within
/// its sheet the way a find target on that sheet counts them (cell by cell along the rows,
/// several matches in one cell each counting).
fn find(s: &Session, text: &str, match_case: bool, max_hits: u32) -> Result<ReadResult, OfficeError> {
    if text.is_empty() {
        return Err(OfficeError::InvalidArgument(
            "find: text must not be empty".into(),
        ));
    }
    let cap = find_cap(max_hits);
    let sheets = s.document.obj("Worksheets")?;
    let mut hits: Vec<Value> = Vec::new();
    let mut truncated = false;
    'sheets: for i in 1..=sheets.int("Count")? {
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
        if used.int("Count").unwrap_or(0) > FIND_BULK_CELLS {
            truncated |= find_by_range(&used, &name, text, match_case, cap, &mut hits);
            if hits.len() >= cap {
                break;
            }
            continue;
        }
        let top = u32::try_from(used.int("Row").unwrap_or(1)).unwrap_or(1);
        let left = u32::try_from(used.int("Column").unwrap_or(1)).unwrap_or(1);
        let rows = to_rows(used.val("Value2").unwrap_or(Value::Null));
        // Text cells by their value; numbers, dates, percentages … by what they show (12.5%,
        // 2026/10/1), which Excel's own search over displayed values finds.
        let (shown, complete) = crate::excel_edit::displayed_hits(&used, &rows, text, match_case);
        truncated |= !complete;
        let mut cells: Vec<(usize, usize, String)> = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                if let Value::String(t) = v {
                    cells.push((r, c, t.clone()));
                }
            }
        }
        cells.extend(shown);
        cells.sort_by_key(|(r, c, _)| (*r, *c));
        let mut occurrence = 0u32;
        for (r, c, cell) in cells {
            for (at, _) in oa_office::textspan::find_all(&cell, text, match_case, false) {
                occurrence += 1;
                if hits.len() >= cap {
                    truncated = true;
                    break 'sheets;
                }
                let address = crate::excel_edit::a1_of(
                    left + u32::try_from(c).unwrap_or(0),
                    top + u32::try_from(r).unwrap_or(0),
                );
                hits.push(json!({
                    "sheet": name, "address": address, "text": cell,
                    "occurrence": occurrence, "at": at,
                }));
            }
        }
    }
    Ok(ReadResult {
        data: json!({ "hits": hits }),
        truncated,
    })
}

/// A sheet too large to read at once, searched with `Range.Find` / `FindNext` (one hit per cell).
/// Returns whether the hit budget was reached.
fn find_by_range(
    used: &Dispatch,
    name: &str,
    text: &str,
    match_case: bool,
    cap: usize,
    hits: &mut Vec<Value>,
) -> bool {
    // `Find(What, After, LookIn, LookAt, SearchOrder, SearchDirection, MatchCase)`: arguments
    // are positional, so the ones left out are passed as missing. What the cells show is
    // searched, as on a smaller sheet, with Excel's wildcards escaped.
    let what = crate::excel_edit::find_literal(text);
    let find_args: [Arg<'_>; 7] = [
        Arg::Str(&what),
        Arg::Missing, // After
        Arg::I32(XL_VALUES),
        Arg::I32(XL_PART),
        Arg::I32(XL_BY_ROWS),
        Arg::Missing, // SearchDirection
        Arg::Bool(match_case),
    ];
    let Ok(first) = used.call("Find", &find_args).and_then(|o| o.object("Find")) else {
        return false;
    };
    let mut found = first;
    let mut first_address = String::new();
    // Hard stop: if `Address` ever reads empty the wrap-around check cannot fire.
    for _step in 0..FIND_STEPS_MAX {
        let address = found.string("Address").unwrap_or_default();
        if !first_address.is_empty() && address == first_address {
            break; // wrapped around: every hit on this sheet is already recorded
        }
        if first_address.is_empty() {
            first_address = address.clone();
        }
        hits.push(json!({
            "sheet": name,
            "address": address.replace('$', ""),
            "text": found.string("Text").unwrap_or_default()
        }));
        if hits.len() >= cap {
            return true;
        }
        let Ok(next) = used
            .call("FindNext", &[Arg::Obj(&found)])
            .and_then(|o| o.object("FindNext"))
        else {
            break;
        };
        found = next;
    }
    false
}

/// Rows of values as tab-separated lines (empty lines left out).
fn render(rows: &[Vec<Value>]) -> String {
    let mut out = String::new();
    for row in rows {
        let line = row
            .iter()
            .map(crate::excel_edit::cell_text)
            .collect::<Vec<_>>()
            .join("\t");
        if !line.trim().is_empty() {
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    out
}

/// What `values: value` turns a date-formatted number into (for tests and callers).
#[allow(dead_code)]
pub(crate) fn date_text(serial: f64, format: &str) -> Option<String> {
    excelkit::date_kind(format).and_then(|k: DateKind| excelkit::serial_to_text(serial, k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_cap_turns_zero_into_the_default_and_clamps_a_huge_request() {
        assert_eq!(
            cell_cap(0),
            2_000,
            "0 means 'no preference': the default budget applies"
        );
        assert_eq!(cell_cap(10), 10);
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
    fn selection_budget_is_the_smallest_read_and_respects_the_ceiling() {
        const { assert!(SELECTION_CELLS <= RANGE_CELLS_MAX) };
        assert!(SELECTION_CELLS <= cell_cap(0), "a selection is the smaller read");
    }

    #[test]
    fn a_block_or_a_single_value_becomes_rows() {
        assert_eq!(
            to_rows(json!([[1, "a"], [2, null]])),
            vec![vec![json!(1), json!("a")], vec![json!(2), Value::Null]]
        );
        assert_eq!(
            to_rows(json!(5)),
            vec![vec![json!(5)]],
            "one cell's Value2 is a scalar"
        );
        assert_eq!(
            render(&to_rows(json!([["月份", 7], [null, null], ["合计", 1.5]]))),
            "月份\t7\n合计\t1.5\n"
        );
        assert_eq!(date_text(46_023.0, "yyyy/m/d").as_deref(), Some("2026-01-01"));
        assert_eq!(date_text(46_023.0, "0.00"), None);
    }

    #[test]
    fn only_unmarked_utf8_with_non_ascii_text_is_copied_with_a_mark() {
        assert!(needs_bom("地区,金额\n华东,1".as_bytes()));
        assert!(
            !needs_bom(b"a,b\n1,2"),
            "plain ASCII reads the same in any code page"
        );
        let mut marked = vec![0xEF, 0xBB, 0xBF];
        marked.extend_from_slice("地区".as_bytes());
        assert!(!needs_bom(&marked));
        assert!(!needs_bom(&[0xB5, 0xD8, 0xC7, 0xF8]), "GBK text is not UTF-8");
        assert!(crate::save::EXCEL_OPENS.contains(&"ods") && crate::save::EXCEL_OPENS.contains(&"csv"));
    }

    #[test]
    fn an_ansi_csv_is_copied_as_marked_utf8() {
        let gbk = [0xB5, 0xD8, 0xC7, 0xF8, b',', b'1'];
        assert!(is_ansi(&gbk));
        assert!(!is_ansi("地区,1".as_bytes()), "UTF-8 is not ANSI");
        assert!(!is_ansi(b"a,b"), "nor is plain ASCII");
        assert!(!is_ansi(&[0xEF, 0xBB, 0xBF, 0xB5]), "nor a marked file");
        assert_eq!(ansi_to_utf8(b"a,1").as_deref(), Some(&b"a,1"[..]));
        // SAFETY: GetACP only returns the active code page.
        if unsafe { windows::Win32::Globalization::GetACP() } == 936 {
            assert_eq!(ansi_to_utf8(&gbk).as_deref(), Some("地区,1".as_bytes()));
            let dir = tempfile::tempdir().expect("temp dir");
            let file = dir.path().join("国标.csv");
            std::fs::write(&file, gbk).expect("gbk");
            let copy = utf8_csv_copy(&file.display().to_string())
                .expect("copied")
                .expect("a copy");
            let bytes = std::fs::read(&copy).expect("copy");
            let _ = std::fs::remove_file(&copy);
            assert_eq!(bytes[..3], [0xEF, 0xBB, 0xBF]);
            assert_eq!(&bytes[3..], "地区,1".as_bytes());
        }
    }
}
