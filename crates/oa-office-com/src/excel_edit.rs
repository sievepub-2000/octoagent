//! Excel editing (§8.2): turn [`EditOp`]s into Excel object-model calls.
//!
//! Excel differs from Word in the one place that matters most here: **it has no programmatic
//! undo.** `Application.Undo` replays the last *user interface* action and does nothing at all for
//! a change made through the object model, and `Worksheet` has no undo record of its own. So the
//! undo of a batch cannot be "ask Excel to undo it"; it has to be "put back what was there".
//!
//! That is why [`apply`] keeps a journal ([`Snapshot`]) of what every operation is about to
//! change *before* changing it, serialises it into [`EditReport::snapshot`] for the caller to
//! persist, and [`undo`] plays it back, newest entry first:
//!
//! * cell contents and number formats (`Range.Formula2` — or `Formula` before Excel 2021 — reads
//!   both a constant and the formula, so `=SUM(A1:A9)` comes back as the formula);
//! * single properties of a range — fonts, fills, borders, alignment, merging, row heights and
//!   column widths, and the font runs inside one cell — read on the whole range when they are
//!   uniform and cell by cell (row by row, column by column) when they are not (S2);
//! * objects the batch created — charts, chart sheets, pivot tables, tables, sheets, conditional
//!   formats, validations — which the undo removes again (a sheet only while it is empty), and the
//!   names, sheet names it changed.
//!
//! The same journal is what makes a *failing* batch safe. Word can abandon a half-applied batch
//! because its undo record covers it; here a half-applied batch would be permanent damage, so an
//! op that fails rolls the whole batch back before the error is returned.
//!
//! What no journal can reverse — a deleted sheet, a changed filter, chart formatting — is
//! recorded in [`Snapshot::unrestorable`] so the step card can say so instead of promising an
//! undo that silently does half the job.
//!
//! The operations live in four modules: this one (values, formulas, text, sorting, filters,
//! sheets, the journal), [`crate::excel_format`] (cell formats and text inside a cell),
//! [`crate::excel_chart`] (charts) and [`crate::excel_data`] (pivots, statistics, validation,
//! names, conditional formats, tables, panes). Only documented members are used (Microsoft's Excel
//! VBA reference).

use std::sync::atomic::{AtomicU64, Ordering};

use oa_office::format_caps::{self, EXCEL};
use oa_office::{
    Change, ChangeAction, EditOp, EditReport, FilterKind, InsertAt, OfficeError, ShapeRef, SortKey, Target,
    TextFormat, UndoToken,
};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value, json};

use crate::dispatch::{Arg, Dispatch};
use crate::session::{ApplyCtx, Session};

/// `XlSortOrder`.
const XL_ASCENDING: i32 = 1;
const XL_DESCENDING: i32 = 2;
/// `XlYesNoGuess`.
pub(crate) const XL_YES: i32 = 1;
pub(crate) const XL_NO: i32 = 2;
/// `XlSortOn.xlSortOnValues`.
const XL_SORT_ON_VALUES: i32 = 0;
/// `XlLookAt`.
const XL_WHOLE: i32 = 1;
const XL_PART: i32 = 2;
/// `XlFindLookIn.xlValues` (what the cells show).
const XL_VALUES: i32 = -4163;
/// `XlFindLookIn.xlFormulas` (what the cells hold; Excel's default).
const XL_FORMULAS: i32 = -4123;
/// `XlSearchOrder.xlByRows`.
const XL_BY_ROWS: i32 = 1;
/// `XlAutoFillType.xlFillDefault`.
const XL_FILL_DEFAULT: i32 = 0;
/// `XlAutoFilterOperator`.
const XL_AND: i32 = 1;
const XL_TOP10_ITEMS: i32 = 3;
const XL_BOTTOM10_ITEMS: i32 = 4;
const XL_TOP10_PERCENT: i32 = 5;
const XL_BOTTOM10_PERCENT: i32 = 6;
const XL_FILTER_VALUES: i32 = 7;
const XL_FILTER_DYNAMIC: i32 = 11;
/// `XlDynamicFilterCriteria`.
const XL_FILTER_ABOVE_AVERAGE: i32 = 33;
const XL_FILTER_BELOW_AVERAGE: i32 = 34;
/// Sheet limits since Excel 2007 (`.xlsx`): 1 048 576 rows × 16 384 columns.
pub(crate) const MAX_ROW: u32 = 1_048_576;
pub(crate) const MAX_COLUMN: u32 = 16_384;
/// How many cells one range may contribute to an undo snapshot when the caller names no limit
/// (`office.excel_snapshot_limit` sets it per driver).
///
/// A snapshot crosses the process boundary and is persisted by the caller, and `Range.Formula` of
/// a whole-column reference is a million entries. Past this size the contents are *not* captured
/// and the step honestly reports that it cannot be undone, which is better than a step that takes
/// thirty seconds and a megabyte to describe itself.
const SNAPSHOT_CELLS: i64 = 50_000;
/// Most cells (rows, columns) a property that differs from cell to cell is read one by one for
/// the journal; a larger range of mixed fonts or borders is reported as not undoable instead.
pub(crate) const PROP_ITEMS: i64 = 2_000;

/// Ids handed out for the snapshots of this process; the caller persists the bytes under this id
/// and hands both back to [`undo`].
static NEXT_SNAPSHOT: AtomicU64 = AtomicU64::new(1);

/// What a batch recorded before it changed anything: the journal its undo plays back.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    /// Bumped when the shape below changes, so an old persisted snapshot is rejected rather than
    /// misread into the wrong cells. Version 1 kept `ranges` only; version 2 keeps `entries`.
    version: u32,
    /// Version 1: the ranges as they were (still read, so an undo across an update works).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ranges: Vec<RangeShot>,
    /// Version 2: everything the batch is about to change, oldest first.
    #[serde(default)]
    entries: Vec<Entry>,
    /// Human-readable reasons parts of this batch cannot be put back.
    unrestorable: Vec<String>,
    /// Most cells one range may contribute; not part of the persisted shape.
    #[serde(skip, default = "default_limit")]
    limit: i64,
}

/// One journal entry.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Entry {
    /// Contents and number format of a range.
    Cells(RangeShot),
    /// One property of a range (or of an object below it: `Font`, `Borders(7)`, `Characters(3,2).Font`).
    Prop(PropShot),
    /// An object the batch created, removed again by the undo.
    Created(Created),
    /// A sheet the batch renamed.
    Renamed { from: String, to: String },
    /// A name as it was: `refers_to` `None` when the batch created it.
    Name { name: String, refers_to: Option<String> },
}

/// One range as it was before the batch touched it.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RangeShot {
    /// Resolved at capture time: "the active sheet" is not a stable address once the user clicks
    /// another tab between the edit and the undo.
    sheet: String,
    /// `Range.Address`, which is absolute (`$A$1:$C$3`) and so survives inserted rows badly but
    /// re-resolves exactly when nothing moved — the case an undo is for.
    address: String,
    formula: Value,
    /// Omitted when Excel reports `Null`, which is what a range with mixed formats returns; writing
    /// that back would raise rather than restore anything.
    number_format: Option<Value>,
    /// The contents were read as `Formula2` (dynamic arrays without "@") and go back the same way.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    formula2: bool,
}

/// One property as it was.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct PropShot {
    sheet: String,
    address: String,
    /// Object path below the range (`Font`, `Borders(7)`, `Characters(3,2).Font`); none: the range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    member: String,
    value: Value,
}

/// An object a batch created.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "object", rename_all = "snake_case")]
pub(crate) enum Created {
    /// An embedded chart (`ChartObject`) on a worksheet.
    Chart {
        sheet: String,
        name: String,
    },
    /// A chart sheet.
    ChartSheet {
        name: String,
    },
    Pivot {
        sheet: String,
        name: String,
    },
    Table {
        sheet: String,
        name: String,
    },
    Sheet {
        name: String,
    },
    /// The `index`-th conditional format of a range (the one the batch added).
    Condition {
        sheet: String,
        address: String,
        index: i64,
    },
    /// A validation the batch put on cells that had none.
    Validation {
        sheet: String,
        address: String,
    },
}

/// Current snapshot layout.
const SNAPSHOT_VERSION: u32 = 2;

fn default_limit() -> i64 {
    SNAPSHOT_CELLS
}

impl Snapshot {
    pub(crate) fn new() -> Snapshot {
        Snapshot {
            version: SNAPSHOT_VERSION,
            ranges: Vec::new(),
            entries: Vec::new(),
            unrestorable: Vec::new(),
            limit: SNAPSHOT_CELLS,
        }
    }

    fn with_limit(cells: u32) -> Snapshot {
        Snapshot {
            limit: i64::from(cells),
            ..Snapshot::new()
        }
    }

    /// Most cells one range may contribute.
    pub(crate) fn limit(&self) -> i64 {
        if self.limit > 0 {
            self.limit
        } else {
            SNAPSHOT_CELLS
        }
    }

    /// Something this batch did that no undo takes back.
    pub(crate) fn note(&mut self, why: impl Into<String>) {
        self.unrestorable.push(why.into());
    }

    /// An object the undo removes again.
    pub(crate) fn created(&mut self, c: Created) {
        self.entries.push(Entry::Created(c));
    }

    pub(crate) fn push(&mut self, e: Entry) {
        self.entries.push(e);
    }

    /// Whether this batch created the chart `name` (its formatting goes with it on undo).
    pub(crate) fn created_chart(&self, name: &str) -> bool {
        self.entries.iter().any(|e| {
            matches!(e, Entry::Created(Created::Chart { name: n, .. } | Created::ChartSheet { name: n }) if n == name)
        })
    }

    /// Where the journal stands: entries and notes so far.
    pub(crate) fn mark(&self) -> (usize, usize) {
        (self.entries.len(), self.unrestorable.len())
    }

    /// Take back what was journalled between two marks (a precaution that turned out unneeded);
    /// what came after `to` stays.
    pub(crate) fn unjournal(&mut self, from: (usize, usize), to: (usize, usize)) {
        if from.0 <= to.0 && to.0 <= self.entries.len() {
            self.entries.drain(from.0..to.0);
        }
        if from.1 <= to.1 && to.1 <= self.unrestorable.len() {
            self.unrestorable.drain(from.1..to.1);
        }
    }

    /// A chart created in this batch was renamed: its entry follows, so the undo still finds it.
    pub(crate) fn rename_chart(&mut self, sheet: &str, from: &str, to: &str) {
        for e in &mut self.entries {
            if let Entry::Created(Created::Chart { sheet: s, name }) = e
                && s == sheet
                && name == from
            {
                to.clone_into(name);
            }
        }
    }

    /// Drop the journal entry of a chart created in this batch (it moved to a chart sheet, which
    /// has an entry of its own).
    pub(crate) fn forget_chart(&mut self, name: &str) {
        self.entries
            .retain(|e| !matches!(e, Entry::Created(Created::Chart { name: n, .. }) if n == name));
    }

    /// Drop the journal entry of a table created in this batch (it was renamed and has a new one).
    pub(crate) fn forget_table(&mut self, name: &str) {
        self.entries
            .retain(|e| !matches!(e, Entry::Created(Created::Table { name: n, .. }) if n == name));
    }

    /// Whether there is anything to undo.
    fn has_undo(&self) -> bool {
        !self.entries.is_empty() || !self.ranges.is_empty()
    }
}

/// Apply a batch, capturing what it overwrites so that it can be undone.
pub(crate) fn apply(s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError> {
    // What can be refused without Excel is refused before the first change (Word and PowerPoint
    // operations, unsupported format fields, a key column of 0 …).
    for (i, op) in ops.iter().enumerate() {
        if let Some(why) = excel_lacks(op) {
            return Err(
                OfficeError::Unsupported(why).with_note(&format!("operation {}; nothing was changed", i + 1))
            );
        }
        if let Some(target) = op.target()
            && let Err(e) = crate::excel_format::check_target(target)
        {
            return Err(e.with_note(&format!("operation {}; nothing was changed", i + 1)));
        }
    }
    format_caps::preflight(ops, &EXCEL)?;
    // Screen updating is deliberately left on: the user is watching their workbook fill in, which
    // is the point of driving a live Excel instead of writing a file.
    let mut shots = Snapshot::with_limit(ctx.snapshot_cells);
    let mut chars = 0u64;
    let mut affected = Vec::new();
    let mut changes = Vec::new();
    let mut warnings = Vec::new();
    let mut cancelled = false;

    for op in ops {
        if ctx.control.is_cancelled() {
            cancelled = true;
            break;
        }
        let outcome = match one(s, op, ctx, &mut shots) {
            Ok(outcome) => outcome,
            Err(e) => {
                // Nothing else will roll this back, so roll it back here before reporting.
                let rolled_back = restore(s, &shots);
                if let Err(second) = &rolled_back {
                    tracing::warn!(error = %second, "excel: rollback after a failed op did not finish");
                }
                return Err(e.with_note(&failure_note(&shots, rolled_back.as_ref().err())));
            }
        };
        // Keep what the agent just filled in the middle of the window the user is watching.
        if outcome.affected.is_some()
            && let Some(range) = excel_op_range(s, op)
        {
            crate::view::center_excel(s, &range);
        }
        chars += outcome.chars;
        cancelled |= outcome.cancelled;
        if let Some(where_) = outcome.affected {
            affected.push(where_);
        }
        changes.extend(outcome.changes);
        warnings.extend(outcome.warnings);
        if cancelled {
            break;
        }
    }

    // No journal means no honest undo, so no token either — the UI must not offer a button that
    // would do nothing.
    let payload = serde_json::to_vec(&shots).ok();
    let undo = match (&payload, shots.has_undo()) {
        (Some(_), true) => UndoToken::Snapshot {
            session: s.id,
            snapshot_id: format!("xl-{}-{}", s.id.0, NEXT_SNAPSHOT.fetch_add(1, Ordering::Relaxed)),
        },
        _ => UndoToken::None,
    };

    Ok(EditReport {
        undo,
        summary: summarize(ops, chars, &shots),
        chars_written: chars,
        cancelled,
        affected,
        snapshot: payload,
        changes,
        warnings,
    })
}

/// Why Excel's driver cannot do `op` (a Word or PowerPoint operation), or `None` when it can.
/// `oa_office::catalog::OPS` must say the same (a test compares them).
pub(crate) fn excel_lacks(op: &EditOp) -> Option<String> {
    match op {
        EditOp::WriteRange { .. }
        | EditOp::SetFormula { .. }
        | EditOp::FormatCells { .. }
        | EditOp::Sort { .. }
        | EditOp::AutoFilter { .. }
        | EditOp::ConditionalFormat { .. }
        | EditOp::CreateTable { .. }
        | EditOp::CreateChart { .. }
        | EditOp::FormatChart { .. }
        | EditOp::FormatSeries { .. }
        | EditOp::CreatePivot { .. }
        | EditOp::Statistics { .. }
        | EditOp::DataValidation { .. }
        | EditOp::DefineName { .. }
        | EditOp::DeleteName { .. }
        | EditOp::AddSheet { .. }
        | EditOp::RenameSheet { .. }
        | EditOp::DeleteSheet { .. }
        | EditOp::FreezePanes { .. }
        | EditOp::WriteText { .. }
        | EditOp::Delete { .. }
        | EditOp::FindReplace { .. }
        | EditOp::FormatText { .. }
        | EditOp::RunMacro { .. }
        | EditOp::AddMacroModule { .. } => None,
        EditOp::FormatParagraph { .. } => Some(
            "Excel has no paragraph formatting; use format_cells (h_align, v_align, indent, wrap) instead of format_paragraph"
                .into(),
        ),
        other => Some(format!(
            "Excel cannot do {}: it is not an Excel operation",
            other.tag()
        )),
    }
}

/// What the error of a failed batch adds about the rollback: the whole edit undone, undone but
/// for what no journal can put back, or a rollback that itself failed.
fn failure_note(shots: &Snapshot, rollback: Option<&OfficeError>) -> String {
    match rollback {
        Some(e) => format!("rolling the edit back failed: {e}; check the workbook"),
        None if shots.unrestorable.is_empty() => {
            "the whole edit was undone; the workbook is unchanged".to_owned()
        }
        None => format!("the edit was undone except: {}", shots.unrestorable.join("; ")),
    }
}

/// Undo a batch by playing its journal back; see the module comment for why this is not `Undo`.
pub(crate) fn undo(s: &Session, token: &UndoToken, snapshot: Option<&[u8]>) -> Result<(), OfficeError> {
    let Some(bytes) = snapshot else {
        return Err(OfficeError::Unsupported(
            "Excel cannot undo an object-model change; this step can only be reversed with the \
             before-snapshot taken when it ran, and none was supplied"
                .into(),
        ));
    };
    if let UndoToken::Snapshot { session, .. } = token
        && *session != s.id
    {
        return Err(OfficeError::InvalidArgument(
            "this snapshot belongs to another workbook".into(),
        ));
    }
    let shot: Snapshot = serde_json::from_slice(bytes)
        .map_err(|e| OfficeError::InvalidArgument(format!("this undo snapshot cannot be read: {e}")))?;
    if !(1..=SNAPSHOT_VERSION).contains(&shot.version) {
        return Err(OfficeError::InvalidArgument(format!(
            "this undo snapshot was written by another version of OctoAgent (format {})",
            shot.version
        )));
    }
    restore(s, &shot)
}

/// Play the journal back, newest entry first.
///
/// The order matters: two ops in one batch may overlap, and the older capture holds the values the
/// user actually started from — applying it last is what makes overlapping edits come out right.
/// Every entry is tried even when one fails (a chart the user deleted meanwhile must not keep the
/// cells from coming back); the failures are reported together.
fn restore(s: &Session, shot: &Snapshot) -> Result<(), OfficeError> {
    let mut failed = Vec::new();
    for range_shot in shot.ranges.iter().rev() {
        if let Err(e) = restore_cells(s, range_shot) {
            failed.push(e.to_string());
        }
    }
    for entry in shot.entries.iter().rev() {
        let result = match entry {
            Entry::Cells(r) => restore_cells(s, r),
            Entry::Prop(p) => restore_prop(s, p),
            Entry::Created(c) => remove_created(s, c),
            Entry::Renamed { from, to } => sheet_of(s, Some(to)).and_then(|w| w.put("Name", Arg::Str(from))),
            Entry::Name { name, refers_to } => crate::excel_data::restore_name(s, name, refers_to.as_deref()),
        };
        if let Err(e) = result {
            failed.push(e.to_string());
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(OfficeError::Com(failed.join("; ")))
    }
}

fn restore_cells(s: &Session, r: &RangeShot) -> Result<(), OfficeError> {
    let range = range_at(s, Some(&r.sheet), &r.address)?;
    if r.formula2 {
        range.put("Formula2", Arg::Json(&r.formula))?;
    } else {
        range.put("Formula", Arg::Json(&r.formula))?;
    }
    if let Some(format) = &r.number_format {
        // A number format that Excel no longer accepts must not block the values coming back.
        let _ = range.put("NumberFormat", Arg::Json(format));
    }
    Ok(())
}

fn restore_prop(s: &Session, p: &PropShot) -> Result<(), OfficeError> {
    let range = range_at(s, Some(&p.sheet), &p.address)?;
    let object = match &p.path {
        Some(path) => range.walk(path)?,
        None => range,
    };
    let _alerts = AlertsOff::new(&s.application);
    object.put(&p.member, Arg::Json(&p.value))
}

/// Remove what a batch created — only what is still there, and a sheet only while it is empty.
fn remove_created(s: &Session, c: &Created) -> Result<(), OfficeError> {
    let _alerts = AlertsOff::new(&s.application);
    match c {
        Created::Chart { sheet, name } => {
            let Ok(objects) = sheet_of(s, Some(sheet)).and_then(|w| w.obj("ChartObjects")) else {
                return Ok(());
            };
            if let Ok(chart) = objects
                .call("Item", &[Arg::Str(name)])
                .and_then(|o| o.object("Item"))
            {
                chart.call("Delete", &[])?;
            }
            Ok(())
        }
        Created::ChartSheet { name } => {
            if let Ok(chart) = s
                .document
                .obj("Charts")
                .and_then(|c| c.call("Item", &[Arg::Str(name)]))
                .and_then(|o| o.object("Item"))
            {
                chart.call("Delete", &[])?;
            }
            Ok(())
        }
        Created::Pivot { sheet, name } => {
            let Ok(pivot) = sheet_of(s, Some(sheet))
                .and_then(|w| w.call("PivotTables", &[Arg::Str(name)]))
                .and_then(|o| o.object("PivotTables"))
            else {
                return Ok(());
            };
            pivot.obj("TableRange2")?.call("Clear", &[]).map(drop)
        }
        Created::Table { sheet, name } => {
            let Ok(table) = sheet_of(s, Some(sheet))
                .and_then(|w| w.obj("ListObjects"))
                .and_then(|l| l.call("Item", &[Arg::Str(name)]))
                .and_then(|o| o.object("Item"))
            else {
                return Ok(());
            };
            let _ = table.put("TableStyle", Arg::Str(""));
            table.call("Unlist", &[]).map(drop)
        }
        Created::Sheet { name } => {
            let Ok(sheet) = sheet_of(s, Some(name)) else {
                return Ok(());
            };
            if !sheet_is_empty(s, &sheet) {
                return Err(OfficeError::InvalidArgument(format!(
                    "the sheet “{name}” holds data now, so the undo left it in place"
                )));
            }
            if s.document.obj("Sheets")?.int("Count")? <= 1 {
                return Ok(());
            }
            sheet.call("Delete", &[]).map(drop)
        }
        Created::Condition {
            sheet,
            address,
            index,
        } => {
            let conditions = range_at(s, Some(sheet), address)?.obj("FormatConditions")?;
            if conditions.int("Count").unwrap_or(0) >= *index {
                conditions
                    .call("Item", &[Arg::I32(i32::try_from(*index).unwrap_or(1))])?
                    .object("Item")?
                    .call("Delete", &[])?;
            }
            Ok(())
        }
        Created::Validation { sheet, address } => range_at(s, Some(sheet), address)?
            .obj("Validation")?
            .call("Delete", &[])
            .map(drop),
    }
}

/// A sheet with no values, charts, pivots or tables.
fn sheet_is_empty(s: &Session, sheet: &Dispatch) -> bool {
    let count = |name: &str| sheet.obj(name).and_then(|c| c.int("Count")).unwrap_or(1);
    let used = sheet.obj("UsedRange").ok();
    let filled = used
        .and_then(|u| {
            s.application
                .obj("WorksheetFunction")
                .ok()?
                .call("CountA", &[Arg::Obj(&u)])
                .ok()
        })
        .map_or(1.0, |v| v.value().as_f64().unwrap_or(1.0));
    filled == 0.0 && count("ChartObjects") == 0 && count("PivotTables") == 0 && count("ListObjects") == 0
}

/// Record what a range holds right now, or say why it could not be recorded.
///
/// Infallible on purpose: a range Excel will not describe should cost the batch its undo, not its
/// execution.
pub(crate) fn capture(shots: &mut Snapshot, range: &Dispatch, what: &str) {
    let cells = range.int("Count").unwrap_or(i64::MAX);
    let limit = shots.limit();
    if cells > limit {
        shots.note(format!(
            "{what}: {cells} cells is more than the {limit} kept for undo (Settings → Office → Excel snapshot limit)"
        ));
        return;
    }
    let (Some(sheet), Some(address)) = (sheet_name_of(range), address_of(range)) else {
        shots.note(format!("{what}: Excel would not name this range"));
        return;
    };
    // `Formula2` (Excel 2021 / 365) keeps a dynamic-array formula as written; `Formula` would
    // come back with an "@" that stops it spilling.
    let (formula, formula2) = match range.val("Formula2") {
        Ok(v) => (v, true),
        Err(_) => match range.val("Formula") {
            Ok(v) => (v, false),
            Err(_) => {
                shots.note(format!("{what}: Excel would not read these cells"));
                return;
            }
        },
    };
    shots.entries.push(Entry::Cells(RangeShot {
        sheet,
        address,
        formula,
        number_format: range.val("NumberFormat").ok().filter(|v| !v.is_null()),
        formula2,
    }));
}

/// How a property that differs across a range is read item by item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Cells,
    Rows,
    Columns,
}

/// Record one property of `range` (of the object at `path` below it) for the undo: one entry
/// when the whole range has one value, one per cell / row / column when it does not (up to
/// [`PROP_ITEMS`]), otherwise a note that it cannot be undone.
pub(crate) fn capture_prop(
    shots: &mut Snapshot,
    range: &Dispatch,
    path: Option<&str>,
    member: &str,
    unit: Unit,
    what: &str,
) {
    let read = |r: &Dispatch| -> Option<Value> {
        let object = match path {
            Some(p) => r.walk(p).ok()?,
            None => r.clone(),
        };
        object.val(member).ok()
    };
    let (Some(sheet), Some(address)) = (sheet_name_of(range), address_of(range)) else {
        shots.note(format!("{what}: Excel would not name this range"));
        return;
    };
    match read(range) {
        Some(v) if !v.is_null() => {
            shots.entries.push(Entry::Prop(PropShot {
                sheet,
                address,
                path: path.map(str::to_owned),
                member: member.to_owned(),
                value: v,
            }));
            return;
        }
        Some(_) => {}
        // A property this range does not have (an inside border of one cell) changes nothing.
        None => return,
    }
    let collection = match unit {
        Unit::Cells => "Cells",
        Unit::Rows => "Rows",
        Unit::Columns => "Columns",
    };
    let Ok(items) = range.obj(collection) else {
        shots.note(format!(
            "{what}: Excel would not list the {collection} of {address}"
        ));
        return;
    };
    let count = items.int("Count").unwrap_or(i64::MAX);
    if count > PROP_ITEMS {
        shots.note(format!(
            "{what}: {address} mixes {member} values over {count} {} — more than the {PROP_ITEMS} kept for undo",
            collection.to_lowercase()
        ));
        return;
    }
    let mut shots_here = Vec::new();
    for i in 1..=count {
        let Some(item) = items
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
            .ok()
            .and_then(|o| o.object("Item").ok())
        else {
            continue;
        };
        let (Some(value), Some(item_address)) = (read(&item), address_of(&item)) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        shots_here.push(Entry::Prop(PropShot {
            sheet: sheet.clone(),
            address: item_address,
            path: path.map(str::to_owned),
            member: member.to_owned(),
            value,
        }));
    }
    shots.entries.extend(shots_here);
}

/// A journal entry for one property value.
pub(crate) fn prop_shot(
    sheet: &str,
    address: &str,
    path: Option<&str>,
    member: &str,
    value: Value,
) -> PropShot {
    PropShot {
        sheet: sheet.to_owned(),
        address: address.to_owned(),
        path: path.map(str::to_owned),
        member: member.to_owned(),
        value,
    }
}

/// The sheet name of a range (`Range.Parent.Name`).
pub(crate) fn sheet_name_of(range: &Dispatch) -> Option<String> {
    range
        .obj("Parent")
        .and_then(|p| p.string("Name"))
        .ok()
        .filter(|n| !n.is_empty())
}

/// `Range.Address` (absolute, `$A$1:$C$3`).
pub(crate) fn address_of(range: &Dispatch) -> Option<String> {
    range.string("Address").ok().filter(|a| !a.is_empty())
}

/// What one operation did.
#[derive(Default)]
pub(crate) struct Outcome {
    pub(crate) chars: u64,
    pub(crate) cancelled: bool,
    /// Human-readable location, for the step card's "locate" button.
    pub(crate) affected: Option<String>,
    /// Objects created or changed, with the references later calls take (D7).
    pub(crate) changes: Vec<Change>,
    pub(crate) warnings: Vec<String>,
}

impl Outcome {
    pub(crate) fn at(where_: impl Into<String>) -> Outcome {
        Outcome {
            affected: Some(where_.into()),
            ..Outcome::default()
        }
    }

    pub(crate) fn with(mut self, action: ChangeAction, reference: Value, detail: Option<String>) -> Outcome {
        self.changes.push(Change {
            action,
            reference,
            detail,
        });
        self
    }

    pub(crate) fn warn(mut self, warnings: Vec<String>) -> Outcome {
        self.warnings.extend(warnings);
        self
    }
}

#[allow(clippy::too_many_lines)] // one arm per operation
fn one(s: &Session, op: &EditOp, ctx: &ApplyCtx<'_>, shots: &mut Snapshot) -> Result<Outcome, OfficeError> {
    match op {
        EditOp::WriteRange {
            sheet,
            top_left,
            values,
        } => write_range(s, sheet.as_deref(), top_left, values, shots, ctx),
        EditOp::SetFormula {
            sheet,
            address,
            formula,
            fill_to,
            array,
            r1c1,
        } => {
            let warnings = set_formula(
                s,
                sheet.as_deref(),
                address,
                formula,
                fill_to.as_deref(),
                *array,
                *r1c1,
                shots,
            )?;
            Ok(Outcome::at(where_of(sheet.as_deref(), address)).warn(warnings))
        }
        EditOp::FormatCells {
            sheet,
            address,
            format,
        } => {
            let warnings = crate::excel_format::format_cells(s, sheet.as_deref(), address, format, shots)?;
            Ok(Outcome::at(where_of(sheet.as_deref(), address)).warn(warnings))
        }
        EditOp::Sort {
            sheet,
            address,
            key_column,
            descending,
            keys,
            has_header,
        } => {
            sort(
                s,
                sheet.as_deref(),
                address,
                *key_column,
                *descending,
                keys,
                *has_header,
                shots,
            )?;
            Ok(Outcome::at(where_of(sheet.as_deref(), address)))
        }
        EditOp::AutoFilter {
            sheet,
            address,
            on,
            field,
            filter,
            values,
            count,
            min,
            max,
            text,
        } => {
            auto_filter(
                s,
                sheet.as_deref(),
                address,
                *on,
                &FilterSpec {
                    field: *field,
                    filter: *filter,
                    values,
                    count: *count,
                    min: *min,
                    max: *max,
                    text: text.as_deref(),
                },
                shots,
            )?;
            Ok(Outcome::at(where_of(sheet.as_deref(), address)))
        }
        EditOp::ConditionalFormat { sheet, address, .. } => {
            crate::excel_data::conditional_format(s, op, shots)?;
            Ok(Outcome::at(where_of(sheet.as_deref(), address)))
        }
        EditOp::CreateTable {
            sheet,
            address,
            name,
            style,
        } => crate::excel_data::create_table(
            s,
            sheet.as_deref(),
            address,
            name.as_deref(),
            style.as_deref(),
            shots,
        ),
        EditOp::CreateChart { .. } => crate::excel_chart::create_chart(s, op, shots),
        EditOp::FormatChart { .. } => crate::excel_chart::format_chart(s, op, shots),
        EditOp::FormatSeries { .. } => crate::excel_chart::format_series(s, op, shots),
        EditOp::CreatePivot { .. } => crate::excel_data::create_pivot(s, op, shots),
        EditOp::Statistics { .. } => crate::excel_data::statistics(s, op, shots),
        EditOp::DataValidation { .. } => crate::excel_data::data_validation(s, op, shots),
        EditOp::DefineName {
            name,
            refers_to,
            sheet,
        } => crate::excel_data::define_name(s, name, refers_to, sheet.as_deref(), shots),
        EditOp::DeleteName { name } => crate::excel_data::delete_name(s, name, shots),
        EditOp::AddSheet { name } => {
            add_sheet(s, name)?;
            shots.created(Created::Sheet { name: name.clone() });
            Ok(Outcome::at(name.clone()).with(ChangeAction::Created, json!({ "sheet": name }), None))
        }
        EditOp::RenameSheet { from, to } => {
            sheet_of(s, Some(from))?.put("Name", Arg::Str(to)).map_err(|_| {
                OfficeError::InvalidArgument(format!(
                    "“{to}” cannot be a sheet name (31 characters at most, no : \\ / ? * [ ], and it must be free)"
                ))
            })?;
            shots.push(Entry::Renamed {
                from: from.clone(),
                to: to.clone(),
            });
            Ok(Outcome::at(to.clone()).with(ChangeAction::Modified, json!({ "sheet": to }), None))
        }
        EditOp::DeleteSheet { name } => {
            delete_sheet(s, name, shots)?;
            Ok(Outcome::at(name.clone()).with(ChangeAction::Deleted, json!({ "sheet": name }), None))
        }
        EditOp::FreezePanes { sheet, cell } => {
            crate::excel_data::freeze_panes(s, sheet.as_deref(), cell)?;
            shots.note("freezing panes is not taken back by an undo");
            Ok(Outcome::at(where_of(sheet.as_deref(), cell)))
        }
        EditOp::WriteText {
            target,
            at,
            text,
            style,
            format,
        } => {
            if crate::excel_format::is_span_target(target) {
                return crate::excel_format::write_spans(s, target, *at, text, format.as_ref(), shots);
            }
            write_text(
                s,
                target,
                *at,
                text,
                style.as_deref(),
                format.as_ref(),
                ctx,
                shots,
            )
        }
        EditOp::Delete { target } => {
            if crate::excel_format::is_span_target(target) {
                return crate::excel_format::delete_spans(s, target, shots);
            }
            let range = range_of(s, target)?;
            capture(shots, &range, "clearing cells");
            // `ClearContents`, not `Delete`: `Range.Delete` shifts the cells around it, which
            // silently rewrites every formula pointing into the sheet. "Delete these cells" from a
            // model almost always means "empty them".
            range.call("ClearContents", &[])?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::FindReplace {
            find,
            replace,
            match_case,
            whole_word,
            all,
        } => {
            find_replace(s, find, replace, *match_case, *whole_word, *all, shots)?;
            Ok(Outcome::at(format!("find “{find}”")))
        }
        EditOp::FormatText { target, format } => {
            if crate::excel_format::is_span_target(target) {
                return crate::excel_format::format_spans(s, target, format, shots);
            }
            let range = range_of(s, target)?;
            crate::excel_format::format_range_font(&range, format, shots, "formatting text")?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::RunMacro { name, args } => {
            // A macro may change anything, and nothing of it is journalled. A macro that never
            // ran (not there or macros disabled: `Unsupported`; a call refused before it reached
            // Excel: `InvalidArgument`) changed nothing.
            let ran = crate::macro_ops::run(s, name, args);
            if !matches!(
                ran,
                Err(OfficeError::Unsupported(_) | OfficeError::InvalidArgument(_))
            ) {
                shots.note(format!(
                    "what the macro “{}” changed is not taken back by an undo",
                    name.trim()
                ));
            }
            Ok(Outcome::at(ran?))
        }
        EditOp::AddMacroModule {
            module,
            code,
            replace,
        } => {
            let done = crate::macro_ops::add_module(&s.document, s.kind, module, code, *replace)?;
            shots.note(format!("the VBA module “{module}” is not removed by an undo"));
            Ok(Outcome::at(done))
        }
        other => Err(OfficeError::Unsupported(format!(
            "Excel cannot do {}: it is not an Excel operation",
            other.tag()
        ))),
    }
}

// ---------------------------------------------------------------------------
// Sheets and ranges
// ---------------------------------------------------------------------------

/// The cells an edit touched, to keep them in view (`crate::view`).
fn excel_op_range(s: &Session, op: &EditOp) -> Option<Dispatch> {
    match op {
        EditOp::WriteRange {
            sheet,
            top_left,
            values,
        } => {
            let start = range_at(s, sheet.as_deref(), top_left).ok()?;
            let rows = i32::try_from(values.len().max(1)).ok()?;
            let cols = i32::try_from(values.iter().map(Vec::len).max().unwrap_or(1).max(1)).ok()?;
            start
                .call("Resize", &[Arg::I32(rows), Arg::I32(cols)])
                .ok()?
                .object("Resize")
                .ok()
        }
        EditOp::SetFormula {
            sheet,
            address,
            fill_to,
            ..
        } => range_at(s, sheet.as_deref(), fill_to.as_deref().unwrap_or(address)).ok(),
        EditOp::FormatCells { sheet, address, .. } | EditOp::Sort { sheet, address, .. } => {
            range_at(s, sheet.as_deref(), address).ok()
        }
        EditOp::WriteText {
            target: target @ (Target::Range { .. } | Target::Selection),
            ..
        } => range_of(s, target).ok(),
        _ => None,
    }
}

/// The worksheet a `sheet: Option<String>` denotes; `None` is the active sheet.
pub(crate) fn sheet_of(s: &Session, sheet: Option<&str>) -> Result<Dispatch, OfficeError> {
    match sheet {
        None => s.document.obj("ActiveSheet"),
        // `Worksheets.Item(Name)` raises for an unknown name; Excel's own message is "Invalid index"
        // (subscript out of range), which tells the user nothing about which sheet was meant.
        Some(name) => s
            .document
            .obj("Worksheets")?
            .call("Item", &[Arg::Str(name)])
            .and_then(|o| o.object("Item"))
            .map_err(|_| unknown_sheet_in(s, name)),
    }
}

/// The error for a sheet name this workbook does not have, listing the names it has.
pub(crate) fn unknown_sheet_in(s: &Session, name: &str) -> OfficeError {
    let names = s
        .document
        .obj("Worksheets")
        .ok()
        .map(|w| crate::excel::sheet_names(&w).unwrap_or_default())
        .unwrap_or_default();
    if names.is_empty() {
        unknown_sheet(name)
    } else {
        OfficeError::InvalidArgument(format!(
            "this workbook has no sheet called “{name}”; its sheets: {}",
            names.join(", ")
        ))
    }
}

/// The error for a sheet name this workbook does not have.
fn unknown_sheet(name: &str) -> OfficeError {
    OfficeError::InvalidArgument(format!("this workbook has no sheet called “{name}”"))
}

/// `Worksheet.Range(address)`.
pub(crate) fn range_at(s: &Session, sheet: Option<&str>, address: &str) -> Result<Dispatch, OfficeError> {
    let worksheet = sheet_of(s, sheet)?;
    range_in(&worksheet, address)
}

/// `Worksheet.Range(address)` of a worksheet already found.
pub(crate) fn range_in(worksheet: &Dispatch, address: &str) -> Result<Dispatch, OfficeError> {
    worksheet
        .get("Range", &[Arg::Str(address)])
        .map_err(|_| bad_address(address))?
        .object("Range")
        .map_err(|_| bad_address(address))
}

/// The error for something Excel will not read as a reference.
pub(crate) fn bad_address(address: &str) -> OfficeError {
    OfficeError::InvalidArgument(format!(
        "“{address}” is not a range Excel recognises (try A1 or A1:C10)"
    ))
}

/// The `Range` a target denotes.
pub(crate) fn range_of(s: &Session, target: &Target) -> Result<Dispatch, OfficeError> {
    match target {
        Target::Range { sheet, address } => range_at(s, sheet.as_deref(), address),
        // `Application.Selection` is a Range while a worksheet is active and something else on a
        // chart sheet; the caller then gets Excel's error rather than a write to the wrong place.
        // The selection of the agent's own window, never `Application.Selection`: that is the
        // selection of whichever window is active, and the user may be working in another
        // document meanwhile.
        Target::Selection => s.window.obj("Selection"),
        Target::Document => s.document.obj("ActiveSheet")?.obj("UsedRange"),
        other => Err(OfficeError::Unsupported(format!(
            "Excel has no {} target here; use range, selection, find or text",
            other.kind()
        ))),
    }
}

/// Short description of a target, for the step card.
pub(crate) fn describe(target: &Target) -> String {
    match target {
        Target::Selection => "the selection".into(),
        Target::Range { sheet, address } => where_of(sheet.as_deref(), address),
        Target::Find { text, .. } => format!("“{text}”"),
        Target::Text { within, .. } => format!("text in {}", describe(within)),
        other => other.kind().to_owned(),
    }
}

/// `Sheet1!A1:C3`, or just the address when the op meant the active sheet.
pub(crate) fn where_of(sheet: Option<&str>, address: &str) -> String {
    match sheet {
        Some(sheet) => format!("{sheet}!{address}"),
        None => address.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// A1 arithmetic
// ---------------------------------------------------------------------------

/// `B3` → column 2, row 3. `$` is accepted and ignored; anything else is `None`.
pub(crate) fn parse_a1(cell: &str) -> Option<(u32, u32)> {
    let cell = cell.trim().replace('$', "");
    let split = cell.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = cell.split_at(split);
    if letters.is_empty() || !letters.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    if !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let row: u32 = digits.parse().ok()?;
    if row == 0 || row > MAX_ROW {
        return None;
    }
    Some((column_number(letters)?, row))
}

/// `AB` → 28. Bijective base 26, which is why there is no zero digit.
fn column_number(letters: &str) -> Option<u32> {
    let mut n = 0u32;
    for c in letters.chars() {
        let d = c.to_ascii_uppercase();
        if !d.is_ascii_uppercase() {
            return None;
        }
        n = n.checked_mul(26)?.checked_add(u32::from(d as u8 - b'A') + 1)?;
    }
    (1..=MAX_COLUMN).contains(&n).then_some(n)
}

/// 28 → `AB`.
pub(crate) fn column_letters(column: u32) -> String {
    oa_office::excelkit::column_letters(column)
}

/// Column and row back to `B3`.
pub(crate) fn a1_of(column: u32, row: u32) -> String {
    format!("{}{row}", column_letters(column))
}

/// The address of the `rows` × `cols` block whose top-left corner is `top_left`.
///
/// Excel would take `Range("B3").Value2 = <3×2 array>` without complaining and write only B3, so
/// the destination is widened to the shape of the data before the write.
pub(crate) fn block_address(top_left: &str, rows: usize, cols: usize) -> Result<String, OfficeError> {
    let (column, row) = parse_a1(top_left)
        .ok_or_else(|| OfficeError::InvalidArgument(format!("“{top_left}” is not a cell like B3")))?;
    let rows = u32::try_from(rows).unwrap_or(u32::MAX).max(1);
    let cols = u32::try_from(cols).unwrap_or(u32::MAX).max(1);
    let last_row = row.checked_add(rows - 1).filter(|r| *r <= MAX_ROW);
    let last_column = column.checked_add(cols - 1).filter(|c| *c <= MAX_COLUMN);
    let (Some(last_row), Some(last_column)) = (last_row, last_column) else {
        return Err(OfficeError::InvalidArgument(format!(
            "a {rows}×{cols} block starting at {top_left} runs off the end of the sheet"
        )));
    };
    Ok(format!("{}:{}", a1_of(column, row), a1_of(last_column, last_row)))
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// Turn the model's JSON rows into the payload `Range.Value2` accepts.
///
/// Numbers become doubles because that is what Excel stores in every numeric cell anyway; `null`
/// becomes an empty cell. A value with no cell equivalent (a nested array, an object) is written as
/// its JSON text rather than failing the batch — one visibly wrong cell the user can fix beats
/// losing the other ten thousand.
pub(crate) fn normalize_values(values: &[Vec<Value>]) -> Result<Value, OfficeError> {
    if values.is_empty() || values.iter().all(Vec::is_empty) {
        return Err(OfficeError::InvalidArgument(
            "there are no values to write".into(),
        ));
    }
    Ok(Value::Array(
        values
            .iter()
            .map(|row| Value::Array(row.iter().map(cell_value).collect()))
            .collect(),
    ))
}

fn cell_value(v: &Value) -> Value {
    match v {
        Value::Null | Value::Bool(_) | Value::String(_) => v.clone(),
        Value::Number(n) => n
            .as_f64()
            .and_then(Number::from_f64)
            .map_or(Value::Null, Value::Number),
        other => Value::String(other.to_string()),
    }
}

/// Characters of text in a normalised payload, for the step card's counter.
fn values_chars(values: &Value) -> u64 {
    let Some(rows) = values.as_array() else { return 0 };
    rows.iter()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| s.chars().count() as u64)
        .sum()
}

/// What a cell's `Value2` looks like as text, for the typed-writing path.
pub(crate) fn cell_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_owned(),
        other => other.to_string(),
    }
}

/// `text` for `Range.Find`'s `What`, matched literally: `*`, `?` and `~` are Excel's wildcards and
/// escape character.
pub(crate) fn find_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '*' | '?' | '~') {
            out.push('~');
        }
        out.push(ch);
    }
    out
}

/// Most cells one displayed-text search visits (`Range.Find` / `FindNext`).
const DISPLAY_FIND_STEPS: usize = 10_000;

/// The cells of `block` that hold no text — numbers, dates, percentages, booleans, errors — and
/// whose displayed text contains `text`, with that text: `(row offset, column offset, text)` in
/// reading order. A search reads such a cell the way the user sees it (2026/10/1, 12.5%), not as
/// the value underneath (46296, 0.125). `rows` is the block's `Value2`; text cells are left to
/// the caller, which matches their value. Excel's own search over displayed values finds them
/// (`LookIn:=xlValues`; it skips hidden rows and columns), so only the hits are read one by one.
/// Also returns whether every match was visited.
pub(crate) fn displayed_hits(
    block: &Dispatch,
    rows: &[Vec<Value>],
    text: &str,
    match_case: bool,
) -> (Vec<(usize, usize, String)>, bool) {
    let shown = |v: &Value| !v.is_null() && !v.is_string();
    if text.is_empty() || !rows.iter().flatten().any(shown) {
        return (Vec::new(), true);
    }
    let (Ok(top), Ok(left)) = (block.int("Row"), block.int("Column")) else {
        return (Vec::new(), false);
    };
    let what = find_literal(text);
    let Ok(first) = block
        .call(
            "Find",
            &[
                Arg::Str(&what),
                Arg::Missing, // After: the first cell, so the search starts with the second
                Arg::I32(XL_VALUES),
                Arg::I32(XL_PART),
                Arg::I32(XL_BY_ROWS),
                Arg::Missing, // SearchDirection
                Arg::Bool(match_case),
            ],
        )
        .and_then(|o| o.object("Find"))
    else {
        return (Vec::new(), true); // Nothing: no match
    };
    let mut out = Vec::new();
    let mut found = first;
    let mut first_address = String::new();
    let mut complete = false;
    for _ in 0..DISPLAY_FIND_STEPS {
        let address = found.string("Address").unwrap_or_default();
        if address.is_empty() || address == first_address {
            complete = !address.is_empty(); // wrapped around: every match visited
            break;
        }
        if first_address.is_empty() {
            first_address.clone_from(&address);
        }
        let (Ok(row), Ok(col)) = (found.int("Row"), found.int("Column")) else {
            break;
        };
        if let (Ok(r), Ok(c)) = (usize::try_from(row - top), usize::try_from(col - left))
            && rows.get(r).and_then(|line| line.get(c)).is_some_and(shown)
        {
            out.push((r, c, found.string("Text").unwrap_or_default()));
        }
        let Ok(next) = block
            .call("FindNext", &[Arg::Obj(&found)])
            .and_then(|o| o.object("FindNext"))
        else {
            complete = true;
            break;
        };
        found = next;
    }
    out.sort_by_key(|(r, c, _)| (*r, *c));
    (out, complete)
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------

fn write_range(
    s: &Session,
    sheet: Option<&str>,
    top_left: &str,
    values: &[Vec<Value>],
    shots: &mut Snapshot,
    ctx: &ApplyCtx<'_>,
) -> Result<Outcome, OfficeError> {
    let payload = normalize_values(values)?;
    let cols = values.iter().map(Vec::len).max().unwrap_or(1);
    let address = block_address(top_left, values.len(), cols)?;
    let range = range_at(s, sheet, &address)?;
    capture(shots, &range, "writing values");
    // One `Value2` assignment of a SAFEARRAY per block, not a loop over cells: a per-cell loop is
    // a COM round trip each time and takes minutes on a few thousand rows. Blocks keep the speed
    // at one printed page per second (`oa_office::pace`); a table that fits goes in at once.
    let rows_per_block = oa_office::pace::excel_rows_per_sec(cols);
    let rows = payload.as_array().map_or(0, Vec::len);
    if rows <= rows_per_block {
        range.put("Value2", Arg::Json(&payload))?;
    } else {
        let all = payload.as_array().cloned().unwrap_or_default();
        let first = range
            .call("Cells", &[Arg::I32(1), Arg::I32(1)])?
            .object("Cells")?;
        for (i, block) in all.chunks(rows_per_block).enumerate() {
            if i > 0 {
                crate::sta::pumped_sleep(1_000);
                if ctx.control.is_cancelled() {
                    return Ok(Outcome {
                        cancelled: true,
                        affected: Some(where_of(sheet, &address)),
                        ..Outcome::default()
                    });
                }
            }
            let offset = i32::try_from(i * rows_per_block).unwrap_or(0);
            let height = i32::try_from(block.len()).unwrap_or(1);
            let width = i32::try_from(cols).unwrap_or(1);
            let part = first
                .call("Offset", &[Arg::I32(offset), Arg::I32(0)])?
                .object("Offset")?
                .call("Resize", &[Arg::I32(height), Arg::I32(width)])?
                .object("Resize")?;
            part.put("Value2", Arg::Json(&Value::Array(block.to_vec())))?;
        }
    }
    Ok(Outcome {
        chars: values_chars(&payload),
        affected: Some(where_of(sheet, &address)),
        ..Outcome::default()
    })
}

/// A formula in `address`, optionally filled to `fill_to`, as Excel 365/2021 writes it
/// (`Range.Formula2`: dynamic arrays spill); `array` writes a legacy array formula
/// (`Range.FormulaArray`) over the block; `r1c1` reads the formula in R1C1 notation.
#[allow(clippy::too_many_arguments)] // one argument per EditOp::SetFormula field, plus the journal
fn set_formula(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    formula: &str,
    fill_to: Option<&str>,
    array: bool,
    r1c1: bool,
    shots: &mut Snapshot,
) -> Result<Vec<String>, OfficeError> {
    let worksheet = sheet_of(s, sheet)?;
    let source = range_in(&worksheet, address)?;
    let block = match fill_to {
        // `Range(Cell1, Cell2)` is the documented two-corner form, and `AutoFill` requires a
        // destination that *contains* its source — this is that rectangle.
        Some(fill_to) => worksheet
            .get("Range", &[Arg::Str(address), Arg::Str(fill_to)])
            .map_err(|_| bad_address(fill_to))?
            .object("Range")
            .map_err(|_| bad_address(fill_to))?,
        None => source.clone(),
    };
    capture(shots, &block, "setting a formula");
    let mut warnings = Vec::new();
    if array {
        // `FormulaArray` is A1 or R1C1 by the formula itself; the whole block holds one formula.
        block.put("FormulaArray", Arg::Str(formula)).map_err(|e| {
            e.with_note("an array formula needs a block of the right size and English function names")
        })?;
        return Ok(warnings);
    }
    let member = match (r1c1, has_formula2(&source)) {
        (false, true) => "Formula2",
        (true, true) => "Formula2R1C1",
        (false, false) => "Formula",
        (true, false) => "FormulaR1C1",
    };
    if member.starts_with("Formula") && !member.starts_with("Formula2") && is_dynamic(formula) {
        warnings.push(
            "this Excel predates dynamic arrays (Excel 2021 / 365): the formula does not spill; write it with array true over the block it should fill"
                .into(),
        );
    }
    source.put(member, Arg::Str(formula))?;
    if fill_to.is_some() {
        let filled = source
            .call("AutoFill", &[Arg::Obj(&block), Arg::I32(XL_FILL_DEFAULT)])
            .is_ok();
        if !filled {
            // AutoFill refuses anything that is not a single row or column. Assigning the formula
            // to the whole block is the documented equivalent: Excel reads the string as relative
            // to the top-left cell and adjusts the references for every other cell.
            block.put(member, Arg::Str(formula))?;
        }
    }
    if member.starts_with("Formula2")
        && source
            .val("Value2")
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .as_deref()
            == Some("#SPILL!")
    {
        warnings.push(format!(
            "{address} shows #SPILL!: the cells the result spills into are not empty; clear them or move the formula"
        ));
    }
    Ok(warnings)
}

/// Whether this Excel has `Range.Formula2` (Excel 2021 / 365).
fn has_formula2(range: &Dispatch) -> bool {
    range.val("Formula2").is_ok()
}

/// Whether a formula calls one of the dynamic-array functions (which spill).
pub(crate) fn is_dynamic(formula: &str) -> bool {
    const SPILLING: &[&str] = &[
        "UNIQUE(",
        "FILTER(",
        "SORT(",
        "SORTBY(",
        "SEQUENCE(",
        "RANDARRAY(",
        "VSTACK(",
        "HSTACK(",
        "TEXTSPLIT(",
        "TOCOL(",
        "TOROW(",
        "WRAPROWS(",
        "WRAPCOLS(",
        "TAKE(",
        "DROP(",
        "EXPAND(",
        "CHOOSECOLS(",
        "CHOOSEROWS(",
    ];
    let mut outside = String::new();
    let mut in_str = false;
    for c in formula.chars() {
        if c == '"' {
            in_str = !in_str;
        } else if !in_str {
            outside.push(c.to_ascii_uppercase());
        }
    }
    SPILLING.iter().any(|f| outside.contains(f))
}

/// A sort: one key column (`Range.Sort`) or several (`Worksheet.Sort.SortFields`).
#[allow(clippy::too_many_arguments)] // one argument per EditOp::Sort field, plus the journal
fn sort(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    key_column: Option<u32>,
    descending: bool,
    keys: &[SortKey],
    has_header: bool,
    shots: &mut Snapshot,
) -> Result<(), OfficeError> {
    let worksheet = sheet_of(s, sheet)?;
    let range = range_in(&worksheet, address)?;
    let columns = range.obj("Columns")?.int("Count")?;
    let all: Vec<SortKey> = match key_column {
        Some(k) => vec![SortKey {
            column: k,
            descending,
        }],
        None => keys.to_vec(),
    };
    for k in &all {
        if k.column == 0 || i64::from(k.column) > columns {
            return Err(OfficeError::InvalidArgument(format!(
                "{address} has {columns} columns; sort column {} is not one of them",
                k.column
            )));
        }
    }
    // A sort scrambles rows irreversibly, so the journal here is the only way back.
    capture(shots, &range, "sorting");
    let key_of = |column: u32| -> Result<Dispatch, OfficeError> {
        range
            .get("Columns", &[Arg::I32(i32::try_from(column).unwrap_or(1))])?
            .object("Columns")
    };
    let header = if has_header { XL_YES } else { XL_NO };
    let order = |d: bool| if d { XL_DESCENDING } else { XL_ASCENDING };
    if let [only] = all.as_slice() {
        // `Range.Sort(Key1, Order1, …, Header)`: the eight arguments before `Header` are positional,
        // so the unused ones are passed as omitted parameters rather than skipped.
        let key = key_of(only.column)?;
        range.call(
            "Sort",
            &[
                Arg::Obj(&key),
                Arg::I32(order(only.descending)),
                Arg::Missing, // Key2
                Arg::Missing, // Type (PivotTable sorts only)
                Arg::Missing, // Order2
                Arg::Missing, // Key3
                Arg::Missing, // Order3
                Arg::I32(header),
            ],
        )?;
        return Ok(());
    }
    // Several keys: `Worksheet.Sort` — clear its fields, add one per key, set the range, apply.
    let sorter = worksheet.obj("Sort")?;
    let fields = sorter.obj("SortFields")?;
    fields.call("Clear", &[])?;
    for k in &all {
        let key = key_of(k.column)?;
        fields.call(
            "Add",
            &[
                Arg::Obj(&key),
                Arg::I32(XL_SORT_ON_VALUES),
                Arg::I32(order(k.descending)),
            ],
        )?;
    }
    sorter.call("SetRange", &[Arg::Obj(&range)])?;
    sorter.put("Header", Arg::I32(header))?;
    sorter.put("MatchCase", Arg::Bool(false))?;
    sorter.call("Apply", &[])?;
    fields.call("Clear", &[])?;
    Ok(())
}

/// The criteria of an AutoFilter call.
struct FilterSpec<'a> {
    field: Option<u32>,
    filter: Option<FilterKind>,
    values: &'a [String],
    count: Option<u32>,
    min: Option<f64>,
    max: Option<f64>,
    text: Option<&'a str>,
}

/// `Range.AutoFilter`: arrows on or off, or one column filtered.
fn auto_filter(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    on: bool,
    spec: &FilterSpec<'_>,
    shots: &mut Snapshot,
) -> Result<(), OfficeError> {
    let worksheet = sheet_of(s, sheet)?;
    let range = range_in(&worksheet, address)?;
    // `Worksheet.AutoFilterMode` is the documented way to ask whether filter arrows are showing;
    // calling AutoFilter blindly would switch them off again when they were already on.
    let showing = worksheet.boolean("AutoFilterMode").unwrap_or(false);
    let same_range = showing
        && worksheet
            .obj("AutoFilter")
            .and_then(|f| f.obj("Range"))
            .and_then(|r| r.string("Address"))
            .ok()
            == address_of(&range);
    if !on {
        if showing {
            worksheet.put("AutoFilterMode", Arg::Bool(false))?;
            shots.note("the filter arrows are not switched back on by an undo");
        }
        return Ok(());
    }
    if showing && !same_range {
        // Arrows on another range: a sheet has one AutoFilter, so it moves here.
        worksheet.put("AutoFilterMode", Arg::Bool(false))?;
    }
    let Some(kind) = spec.filter else {
        if !same_range {
            range.call("AutoFilter", &[])?;
            shots.note("the filter arrows are not switched back off by an undo");
        }
        return Ok(());
    };
    let field = spec.field.unwrap_or(1);
    let columns = range.obj("Columns")?.int("Count")?;
    if i64::from(field) > columns {
        return Err(OfficeError::InvalidArgument(format!(
            "{address} has {columns} columns; field {field} is not one of them"
        )));
    }
    let field_arg = Arg::I32(i32::try_from(field).unwrap_or(1));
    let number = |v: f64| oa_office::excelkit::number_text(v);
    match kind {
        FilterKind::Values => {
            let items: Vec<Value> = spec.values.iter().map(|v| Value::String(v.clone())).collect();
            range.call(
                "AutoFilter",
                &[field_arg, Arg::Array1(&items), Arg::I32(XL_FILTER_VALUES)],
            )?;
        }
        FilterKind::Top | FilterKind::Bottom | FilterKind::TopPercent | FilterKind::BottomPercent => {
            let operator = match kind {
                FilterKind::Top => XL_TOP10_ITEMS,
                FilterKind::Bottom => XL_BOTTOM10_ITEMS,
                FilterKind::TopPercent => XL_TOP10_PERCENT,
                _ => XL_BOTTOM10_PERCENT,
            };
            let n = spec.count.unwrap_or(10).to_string();
            range.call("AutoFilter", &[field_arg, Arg::Str(&n), Arg::I32(operator)])?;
        }
        FilterKind::AboveAverage | FilterKind::BelowAverage => {
            let criterion = if kind == FilterKind::AboveAverage {
                XL_FILTER_ABOVE_AVERAGE
            } else {
                XL_FILTER_BELOW_AVERAGE
            };
            range.call(
                "AutoFilter",
                &[field_arg, Arg::I32(criterion), Arg::I32(XL_FILTER_DYNAMIC)],
            )?;
        }
        FilterKind::Between => {
            let low = format!(">={}", number(spec.min.unwrap_or(0.0)));
            let high = format!("<={}", number(spec.max.unwrap_or(0.0)));
            range.call(
                "AutoFilter",
                &[field_arg, Arg::Str(&low), Arg::I32(XL_AND), Arg::Str(&high)],
            )?;
        }
        FilterKind::Greater => {
            let c = format!(">{}", number(spec.min.unwrap_or(0.0)));
            range.call("AutoFilter", &[field_arg, Arg::Str(&c)])?;
        }
        FilterKind::Less => {
            let c = format!("<{}", number(spec.max.unwrap_or(0.0)));
            range.call("AutoFilter", &[field_arg, Arg::Str(&c)])?;
        }
        FilterKind::Contains => {
            let c = format!("*{}*", spec.text.unwrap_or_default());
            range.call("AutoFilter", &[field_arg, Arg::Str(&c)])?;
        }
        FilterKind::Equals => {
            let c = format!("={}", spec.text.unwrap_or_default());
            range.call("AutoFilter", &[field_arg, Arg::Str(&c)])?;
        }
    }
    shots.note("the filter is not taken off by an undo");
    Ok(())
}

/// `Worksheets.Add(Before, After)`, placed after the last sheet.
///
/// Excel's own default is *before* the active sheet, which puts a new sheet in the middle of the
/// workbook — never what "add a sheet" means in a request.
fn add_sheet(s: &Session, name: &str) -> Result<(), OfficeError> {
    let worksheets = s.document.obj("Worksheets")?;
    if worksheets.call("Item", &[Arg::Str(name)]).is_ok() {
        return Err(OfficeError::InvalidArgument(format!(
            "there is a sheet called “{name}” already; choose another name or use that sheet"
        )));
    }
    let count = worksheets.int("Count")?.max(1);
    let last = worksheets
        .call("Item", &[Arg::I32(i32::try_from(count).unwrap_or(1))])?
        .object("Item")?;
    let sheet = worksheets
        .call("Add", &[Arg::Missing, Arg::Obj(&last)])?
        .object("Add")?;
    if sheet.put("Name", Arg::Str(name)).is_err() {
        let _alerts = AlertsOff::new(&s.application);
        let _ = sheet.call("Delete", &[]);
        return Err(OfficeError::InvalidArgument(format!(
            "“{name}” cannot be a sheet name (31 characters at most, no : \\ / ? * [ ], and it must be free)"
        )));
    }
    Ok(())
}

fn delete_sheet(s: &Session, name: &str, shots: &mut Snapshot) -> Result<(), OfficeError> {
    let worksheets = s.document.obj("Worksheets")?;
    // Excel refuses to delete the last sheet with a modal error; saying so here is clearer than
    // letting the automation hit a dialog.
    if worksheets.int("Count").unwrap_or(0) <= 1 {
        return Err(OfficeError::InvalidArgument(
            "a workbook must keep at least one sheet, so this one cannot be deleted".into(),
        ));
    }
    let sheet = sheet_of(s, Some(name))?;
    let _alerts = AlertsOff::new(&s.application);
    sheet.call("Delete", &[])?;
    shots.note(format!(
        "the deleted sheet “{name}” cannot be brought back by an undo"
    ));
    Ok(())
}

/// `Application.DisplayAlerts` switched off for as long as this value lives.
///
/// Deleting a sheet raises a modal "data may exist in the sheet(s) selected for deletion" dialog.
/// Nobody is there to click it and the STA thread blocks until someone does. Restoring the previous
/// value on drop matters just as much: leaving alerts off would silently swallow the warnings the
/// user gets for their own actions afterwards.
pub(crate) struct AlertsOff<'a> {
    application: &'a Dispatch,
    previous: bool,
}

impl<'a> AlertsOff<'a> {
    pub(crate) fn new(application: &'a Dispatch) -> AlertsOff<'a> {
        let previous = application.boolean("DisplayAlerts").unwrap_or(true);
        let _ = application.put("DisplayAlerts", Arg::Bool(false));
        AlertsOff {
            application,
            previous,
        }
    }
}

impl Drop for AlertsOff<'_> {
    fn drop(&mut self) {
        let _ = self.application.put("DisplayAlerts", Arg::Bool(self.previous));
    }
}

/// Write text into a cell, optionally at a human rhythm.
///
/// Excel has no "insert into a cell" call — a cell holds one value — so typing is done by
/// reassigning `Value2` to the growing string. That is why the surrounding text is read once and
/// re-sent with every chunk rather than appended to.
#[allow(clippy::too_many_arguments)] // one argument per EditOp::WriteText field, plus the batch's context
fn write_text(
    s: &Session,
    target: &Target,
    at: InsertAt,
    text: &str,
    style: Option<&str>,
    format: Option<&TextFormat>,
    ctx: &ApplyCtx<'_>,
    shots: &mut Snapshot,
) -> Result<Outcome, OfficeError> {
    let range = range_of(s, target)?;
    capture(shots, &range, "writing text");
    let existing = match at {
        InsertAt::Replace => String::new(),
        _ => cell_text(&range.val("Value2").unwrap_or(Value::Null)),
    };
    let (head, tail) = match at {
        InsertAt::Before | InsertAt::Start => (String::new(), existing),
        InsertAt::After | InsertAt::End => (existing, String::new()),
        InsertAt::Replace => (String::new(), String::new()),
    };

    let mut typed = String::new();
    let written = crate::typing::run(
        text,
        ctx.mode,
        ctx.control,
        ctx.progress,
        oa_office::pace::WORD_PAGE_CHARS_PER_SEC,
        |chunk| {
            typed.push_str(chunk);
            range.put("Value2", Arg::Str(&format!("{head}{typed}{tail}")))?;
            Ok(())
        },
    )?;

    if let Some(style) = style {
        // `Range.Style` takes a cell-style name ("Title", "Currency", "Heading 1"); an unknown one
        // is the caller's mistake and worth saying so.
        capture_prop(shots, &range, None, "Style", Unit::Cells, "a cell style");
        range.put("Style", Arg::Str(style)).map_err(|_| {
            OfficeError::InvalidArgument(format!("no cell style called “{style}” in this workbook"))
        })?;
    }
    if let Some(format) = format {
        crate::excel_format::format_range_font(&range, format, shots, "formatting text")?;
    }
    Ok(Outcome {
        chars: written.chars,
        cancelled: written.cancelled,
        affected: Some(describe(target)),
        ..Outcome::default()
    })
}

/// Find and replace across the active sheet's used range.
///
/// `EditOp::FindReplace` carries no sheet, matching Word's whole-document semantics; in Excel the
/// nearest honest reading is "the sheet the user is looking at".
#[allow(clippy::too_many_arguments)] // one argument per EditOp::FindReplace field, plus the batch's snapshot
fn find_replace(
    s: &Session,
    find: &str,
    replace: &str,
    match_case: bool,
    whole_word: bool,
    all: bool,
    shots: &mut Snapshot,
) -> Result<(), OfficeError> {
    if find.is_empty() {
        return Err(OfficeError::InvalidArgument("there is nothing to find".into()));
    }
    let used = sheet_of(s, None)?.obj("UsedRange")?;
    capture(shots, &used, "replacing text");
    // Excel's `LookAt` is whole-*cell* versus part-of-cell; there is no word-boundary match in the
    // object model, and xlWhole is the closest documented meaning of "whole word".
    let look_at = if whole_word { XL_WHOLE } else { XL_PART };
    if all {
        // `Replace(What, Replacement, LookAt, SearchOrder, MatchCase)` always replaces every match
        // in the range it is called on — there is no "replace one" form.
        used.call(
            "Replace",
            &[
                Arg::Str(find),
                Arg::Str(replace),
                Arg::I32(look_at),
                Arg::Missing, // SearchOrder
                Arg::Bool(match_case),
            ],
        )?;
        return Ok(());
    }
    // `Find(What, After, LookIn, LookAt, SearchOrder, SearchDirection, MatchCase)` returns Nothing
    // when there is no match, which arrives here as "not an object".
    let cell = used
        .call(
            "Find",
            &[
                Arg::Str(find),
                Arg::Missing, // After
                // Excel remembers LookIn from the last search (a find read searches values):
                // the default, the cells' formulas, is passed explicitly.
                Arg::I32(XL_FORMULAS),
                Arg::I32(look_at),
                Arg::Missing, // SearchOrder
                Arg::Missing, // SearchDirection
                Arg::Bool(match_case),
            ],
        )?
        .object("Find")
        .map_err(|_| OfficeError::InvalidArgument(format!("“{find}” is not on this sheet")))?;
    let before = cell_text(&cell.val("Formula").unwrap_or(Value::Null));
    cell.put(
        "Formula",
        Arg::Str(&replace_first(&before, find, replace, match_case)),
    )?;
    Ok(())
}

/// Replace the first occurrence of `find` in `text`.
fn replace_first(text: &str, find: &str, replace: &str, match_case: bool) -> String {
    if find.is_empty() {
        return text.to_owned();
    }
    let at = if match_case {
        text.find(find)
    } else {
        // The offset comes from a lowercased copy, so it only lines up with the original while
        // lowercasing preserves byte length. That holds for ASCII and for CJK, but not everywhere
        // (Turkish İ), hence the boundary check before slicing.
        text.to_lowercase().find(&find.to_lowercase())
    };
    match at.filter(|i| text.is_char_boundary(*i) && text.is_char_boundary(i + find.len())) {
        Some(i) => format!("{}{replace}{}", &text[..i], &text[i + find.len()..]),
        None => text.to_owned(),
    }
}

/// Reveal a target in the window (the step card's "locate" button).
pub(crate) fn select(s: &Session, target: &Target) -> Result<(), OfficeError> {
    let range = if crate::excel_format::is_span_target(target) {
        crate::excel_format::first_span_cell(s, target)?
    } else {
        range_of(s, target)?
    };
    // `Range.Select` fails with "Select method of Range class failed" unless the range's own sheet
    // is the active one, which is exactly the case a "locate" button is used in.
    if let Ok(worksheet) = range.obj("Parent") {
        let _ = worksheet.call("Activate", &[]);
    }
    range.call("Select", &[])?;
    Ok(())
}

/// One-line description of a batch, shown on the step card and fed back to the model.
fn summarize(ops: &[EditOp], chars: u64, shots: &Snapshot) -> String {
    let mut summary = if ops.len() == 1 {
        match &ops[0] {
            EditOp::WriteRange { values, .. } => format!("wrote {} rows", values.len()),
            EditOp::SetFormula { formula, .. } => format!("set the formula {formula}"),
            EditOp::Sort { address, .. } => format!("sorted {address}"),
            EditOp::CreateChart { chart_type, name, .. } => match name {
                Some(n) => format!("added the {chart_type} chart “{n}”"),
                None => format!("added a {chart_type} chart"),
            },
            EditOp::FormatChart { chart, .. } | EditOp::FormatSeries { chart, .. } => match chart {
                ShapeRef::Index(n) | ShapeRef::Id { id: n } => format!("formatted chart {n}"),
                ShapeRef::Name(name) => format!("formatted chart “{name}”"),
            },
            EditOp::CreateTable { address, .. } => format!("turned {address} into a table"),
            EditOp::AddSheet { name } => format!("added the sheet “{name}”"),
            EditOp::DeleteSheet { name } => format!("deleted the sheet “{name}”"),
            EditOp::RenameSheet { to, .. } => format!("renamed a sheet to “{to}”"),
            EditOp::WriteText { .. } => format!("wrote {chars} characters"),
            EditOp::FindReplace { find, .. } => format!("replaced “{find}”"),
            EditOp::Statistics { source, dest, .. } => format!("wrote statistics of {source} at {dest}"),
            EditOp::DefineName { name, .. } => format!("named “{name}”"),
            other => op_name(other).to_owned(),
        }
    } else {
        format!("{} changes to the workbook", ops.len())
    };
    // The caller shows this on the step card, and a step whose undo is partial must say so there
    // rather than only in a log nobody reads.
    if !shots.unrestorable.is_empty() {
        summary.push(' ');
        summary.push_str(oa_office::NOT_FULLY_UNDONE);
    }
    summary
}

/// Operation name without its payload, for summaries.
fn op_name(op: &EditOp) -> &'static str {
    match op {
        EditOp::WriteRange { .. } => "wrote values",
        EditOp::SetFormula { .. } => "set a formula",
        EditOp::FormatCells { .. } => "formatted cells",
        EditOp::Sort { .. } => "sorted a range",
        EditOp::AutoFilter { .. } => "switched the filter",
        EditOp::ConditionalFormat { .. } => "added a conditional format",
        EditOp::CreateTable { .. } => "created a table",
        EditOp::CreateChart { .. } => "created a chart",
        EditOp::FormatChart { .. } => "formatted a chart",
        EditOp::FormatSeries { .. } => "formatted a chart series",
        EditOp::CreatePivot { .. } => "created a pivot table",
        EditOp::Statistics { .. } => "wrote statistics",
        EditOp::DataValidation { .. } => "set a data validation",
        EditOp::DefineName { .. } => "defined a name",
        EditOp::DeleteName { .. } => "deleted a name",
        EditOp::AddSheet { .. } => "added a sheet",
        EditOp::RenameSheet { .. } => "renamed a sheet",
        EditOp::DeleteSheet { .. } => "deleted a sheet",
        EditOp::FreezePanes { .. } => "froze the panes",
        EditOp::WriteText { .. } => "wrote text",
        EditOp::Delete { .. } => "cleared cells",
        EditOp::FindReplace { .. } => "replaced text",
        EditOp::FormatText { .. } => "formatted text",
        EditOp::RunMacro { .. } => "ran a macro",
        EditOp::AddMacroModule { .. } => "added a VBA module",
        _ => "changed the workbook",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_batch_says_what_its_rollback_did() {
        let clean = Snapshot::new();
        assert!(failure_note(&clean, None).contains("whole edit was undone"));
        let mut partial = Snapshot::new();
        partial.note("the filter is not taken off by an undo");
        assert_eq!(
            failure_note(&partial, None),
            "the edit was undone except: the filter is not taken off by an undo"
        );
        let broken = OfficeError::Com("busy".into());
        assert!(failure_note(&clean, Some(&broken)).contains("rolling the edit back failed"));
    }

    #[test]
    fn word_and_powerpoint_operations_are_refused_by_name() {
        let parse = |v: serde_json::Value| serde_json::from_value::<EditOp>(v).unwrap();
        assert_eq!(
            excel_lacks(&parse(serde_json::json!({ "op": "add_sheet", "name": "x" }))),
            None
        );
        assert_eq!(
            excel_lacks(&parse(
                serde_json::json!({ "op": "statistics", "source": "B1:B9", "dest": "D1" })
            )),
            None
        );
        let toc = excel_lacks(&parse(
            serde_json::json!({ "op": "insert_toc", "target": { "target": "document" } }),
        ));
        assert_eq!(
            toc.as_deref(),
            Some("Excel cannot do insert_toc: it is not an Excel operation")
        );
        let paragraph = excel_lacks(&parse(serde_json::json!({
            "op": "format_paragraph", "target": { "target": "range", "address": "A1" },
            "format": { "alignment": "center" }
        })));
        assert!(paragraph.is_some_and(|m| m.contains("h_align")));
    }

    /// Every balanced `{"op":…}` object in `text` (strings respected), in order.
    fn op_objects(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = text;
        while let Some(at) = rest.find("{\"op\":") {
            let tail = &rest[at..];
            let (mut depth, mut in_str, mut escaped, mut end) = (0i32, false, false, None);
            for (i, c) in tail.char_indices() {
                if in_str {
                    match (escaped, c) {
                        (true, _) => escaped = false,
                        (false, '\\') => escaped = true,
                        (false, '"') => in_str = false,
                        _ => {}
                    }
                    continue;
                }
                match c {
                    '"' => in_str = true,
                    '{' | '[' => depth += 1,
                    '}' | ']' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(i + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(end) = end else { break };
            out.push(tail[..end].to_owned());
            rest = &tail[1..];
        }
        out
    }

    #[test]
    fn every_call_the_excel_analysis_skill_spells_out_is_one_excel_carries_out() {
        // The built-in skill steers the model's calls: each one must parse, pass the checks made
        // before any change, and be an Excel operation (the skill said "icons":"three_arrows"
        // once, which parses only through an alias).
        let skill = include_str!("../../../apps/octoagent/skills/excel-analysis/SKILL.md");
        // `document.capabilities {"op":"<名字>"}` is a call of another tool.
        let calls: Vec<String> = op_objects(skill)
            .into_iter()
            .filter(|c| !c.contains("<名字>"))
            .collect();
        assert!(calls.len() >= 20, "{} calls found", calls.len());
        let mut tags = Vec::new();
        for call in &calls {
            let op: EditOp = serde_json::from_str(call).unwrap_or_else(|e| panic!("{call}: {e}"));
            assert_eq!(op.validate(), Ok(()), "{call}");
            assert_eq!(excel_lacks(&op), None, "{call}");
            if let Some(t) = op.target() {
                assert!(crate::excel_format::check_target(t).is_ok(), "{call}");
            }
            assert!(
                format_caps::preflight(std::slice::from_ref(&op), &EXCEL).is_ok(),
                "{call}"
            );
            tags.push(op.tag());
        }
        for tag in [
            "statistics",
            "create_chart",
            "format_chart",
            "format_series",
            "create_pivot",
            "data_validation",
            "define_name",
            "conditional_format",
            "format_text",
            "format_cells",
            "set_formula",
        ] {
            assert!(tags.contains(&tag), "the skill shows no {tag} call");
        }
    }

    #[test]
    fn a1_references_parse_and_round_trip() {
        assert_eq!(parse_a1("A1"), Some((1, 1)));
        assert_eq!(parse_a1("b3"), Some((2, 3)));
        assert_eq!(
            parse_a1("$C$12"),
            Some((3, 12)),
            "absolute references are accepted"
        );
        assert_eq!(parse_a1("AA1"), Some((27, 1)));
        assert_eq!(
            parse_a1("XFD1048576"),
            Some((16_384, 1_048_576)),
            "the last cell of a sheet"
        );
        assert_eq!(parse_a1("A0"), None, "rows are 1-based");
        assert_eq!(parse_a1("A1048577"), None, "past the end of the sheet");
        assert_eq!(parse_a1("XFE1"), None, "past the last column");
        assert_eq!(parse_a1("A1:B2"), None, "a block is not a cell");
        assert_eq!(parse_a1("1A"), None);
        assert_eq!(parse_a1(""), None);
        for column in [1u32, 26, 27, 52, 53, 702, 703, 16_384] {
            assert_eq!(
                column_number(&column_letters(column)),
                Some(column),
                "column {column}"
            );
        }
        assert_eq!(column_letters(16_384), "XFD");
    }

    #[test]
    fn a_block_is_widened_to_the_shape_of_its_data() {
        assert_eq!(block_address("B3", 4, 3).expect("block"), "B3:D6");
        assert_eq!(block_address("A1", 1, 1).expect("one cell"), "A1:A1");
        assert_eq!(block_address("$Z$9", 2, 2).expect("absolute"), "Z9:AA10");
        assert!(block_address("nonsense", 1, 1).is_err());
        assert!(
            block_address("A1048576", 5, 1).is_err(),
            "a block past the last row must be refused, not clamped"
        );
    }

    #[test]
    fn values_become_a_value2_payload() {
        let rows = vec![
            vec![Value::String("名称".into()), Value::from(1)],
            vec![Value::Bool(true), Value::Null],
        ];
        let payload = normalize_values(&rows).expect("payload");
        let out = payload.as_array().expect("rows");
        assert_eq!(out[0][1].as_f64(), Some(1.0), "numbers are written as doubles");
        assert_eq!(out[1][1], Value::Null, "null clears the cell");
        let odd = normalize_values(&[vec![serde_json::json!({"a": 1})]]).expect("payload");
        assert_eq!(odd[0][0], Value::String("{\"a\":1}".into()));
        assert!(
            normalize_values(&[]).is_err(),
            "an empty write is a caller mistake"
        );
        assert!(normalize_values(&[vec![], vec![]]).is_err());
        assert_eq!(
            values_chars(
                &normalize_values(&[vec![Value::String("四个字符".into()), Value::from(1)]]).expect("p")
            ),
            4
        );
    }

    #[test]
    fn cell_values_render_as_the_text_a_typed_write_extends() {
        assert_eq!(cell_text(&Value::Null), "");
        assert_eq!(cell_text(&Value::String("甲".into())), "甲");
        assert_eq!(cell_text(&Value::Bool(true)), "TRUE", "Excel's own spelling");
        assert_eq!(cell_text(&Value::from(3)), "3");
    }

    #[test]
    fn replace_first_touches_only_the_first_match() {
        assert_eq!(replace_first("a-b-a", "a", "X", true), "X-b-a");
        assert_eq!(replace_first("AB ab", "ab", "X", true), "AB X");
        assert_eq!(replace_first("AB ab", "ab", "X", false), "X ab");
        assert_eq!(replace_first("一二三", "二", "×", false), "一×三");
        assert_eq!(replace_first("abc", "z", "X", true), "abc");
        assert_eq!(replace_first("abc", "", "X", true), "abc");
    }

    #[test]
    fn dynamic_array_functions_are_found_outside_strings() {
        assert!(is_dynamic("=SORT(UNIQUE(A2:A9))"));
        assert!(is_dynamic("=filter(A2:B9,B2:B9>0)"));
        assert!(!is_dynamic("=SUM(A1:A9)"));
        assert!(!is_dynamic("=\"UNIQUE(\"&A1"), "inside a string it is text");
    }

    #[test]
    fn an_unknown_sheet_name_is_an_invalid_argument_that_names_it() {
        let e = unknown_sheet("数据");
        assert!(matches!(e, OfficeError::InvalidArgument(_)), "got {e:?}");
        assert!(
            e.to_string().contains('数'),
            "the message must name the sheet: {e}"
        );
        let e = bad_address("Q!!1");
        assert!(
            e.to_string().contains("Q!!1"),
            "the message must quote the address: {e}"
        );
    }

    #[test]
    fn a_journal_survives_a_round_trip_through_bytes_and_old_snapshots_still_read() {
        let mut shot = Snapshot::new();
        shot.push(Entry::Cells(RangeShot {
            sheet: "数据".into(),
            address: "$A$1:$B$2".into(),
            formula: serde_json::json!([["=SUM(C1:C9)", 2], ["甲", null]]),
            number_format: Some(Value::String("0.00".into())),
            formula2: true,
        }));
        shot.push(Entry::Prop(PropShot {
            sheet: "数据".into(),
            address: "$B$3".into(),
            path: Some("Characters(1,2).Font".into()),
            member: "Bold".into(),
            value: Value::Bool(false),
        }));
        shot.created(Created::Chart {
            sheet: "数据".into(),
            name: "销售".into(),
        });
        shot.push(Entry::Name {
            name: "销售额".into(),
            refers_to: None,
        });
        shot.note("the filter is not taken off by an undo");
        let bytes = serde_json::to_vec(&shot).expect("serialise");
        let back: Snapshot = serde_json::from_slice(&bytes).expect("parse");
        assert_eq!(back, shot, "undo depends on this being byte-exact");
        assert_eq!(back.version, SNAPSHOT_VERSION);
        assert!(back.created_chart("销售") && !back.created_chart("别的"));
        // A version-1 snapshot (ranges only) written before S2 is still read.
        let v1 = br#"{"version":1,"ranges":[{"sheet":"S","address":"$A$1","formula":"x","number_format":null}],"unrestorable":[]}"#;
        let old: Snapshot = serde_json::from_slice(v1).expect("v1");
        assert_eq!(old.ranges.len(), 1);
        assert!(old.has_undo() && !old.ranges[0].formula2);
        assert!(serde_json::from_slice::<Snapshot>(b"not json").is_err());
    }

    #[test]
    fn a_batch_summary_says_what_happened_and_whether_it_can_be_undone() {
        let write = EditOp::WriteRange {
            sheet: None,
            top_left: "A1".into(),
            values: vec![vec![Value::from(1)], vec![Value::from(2)]],
        };
        let clean = Snapshot::new();
        assert_eq!(summarize(std::slice::from_ref(&write), 0, &clean), "wrote 2 rows");
        assert_eq!(
            summarize(&[write.clone(), write], 0, &clean),
            "2 changes to the workbook"
        );
        let drop_sheet = EditOp::DeleteSheet {
            name: "旧表".into()
        };
        let mut dirty = Snapshot::new();
        dirty.note("the deleted sheet cannot be brought back");
        assert_eq!(
            summarize(&[drop_sheet], 0, &dirty),
            "deleted the sheet “旧表” (cannot be fully undone)"
        );
        let pie: EditOp = serde_json::from_value(serde_json::json!({
            "op": "create_chart", "source": "A1:B4", "chart_type": "pie", "name": "占比"
        }))
        .expect("op");
        assert_eq!(
            summarize(&[pie], 0, &Snapshot::new()),
            "added the pie chart “占比”"
        );
    }

    #[test]
    fn a_chart_renamed_in_its_batch_is_undone_by_its_new_name() {
        let mut shot = Snapshot::new();
        shot.created(Created::Chart {
            sheet: "表".into(),
            name: "图表 1".into(),
        });
        shot.created(Created::Chart {
            sheet: "别的表".into(),
            name: "图表 1".into(),
        });
        shot.rename_chart("表", "图表 1", "销售趋势");
        assert!(shot.created_chart("销售趋势"));
        assert_eq!(
            shot.entries,
            vec![
                Entry::Created(Created::Chart {
                    sheet: "表".into(),
                    name: "销售趋势".into()
                }),
                Entry::Created(Created::Chart {
                    sheet: "别的表".into(),
                    name: "图表 1".into()
                }),
            ],
            "only the chart on that sheet is renamed"
        );
    }

    #[test]
    fn a_precaution_taken_back_leaves_what_came_after() {
        let mut shot = Snapshot::new();
        shot.note("earlier");
        let before = shot.mark();
        shot.push(Entry::Name {
            name: "precaution".into(),
            refers_to: None,
        });
        shot.note("too large to keep");
        let captured = shot.mark();
        shot.created(Created::Pivot {
            sheet: "汇总".into(),
            name: "数据透视表1".into(),
        });
        shot.unjournal(before, captured);
        assert_eq!(shot.unrestorable, vec!["earlier".to_owned()]);
        assert_eq!(
            shot.entries,
            vec![Entry::Created(Created::Pivot {
                sheet: "汇总".into(),
                name: "数据透视表1".into()
            })]
        );
    }

    #[test]
    fn excel_find_wildcards_are_escaped() {
        assert_eq!(find_literal("12.5%"), "12.5%");
        assert_eq!(find_literal("a*b?c~d"), "a~*b~?c~~d");
    }

    #[test]
    fn locations_read_the_way_a_user_would_write_them() {
        assert_eq!(where_of(Some("Sheet1"), "A1:C3"), "Sheet1!A1:C3");
        assert_eq!(where_of(None, "A1:C3"), "A1:C3", "the active sheet needs no name");
        assert_eq!(
            describe(&Target::Range {
                sheet: Some("数据".into()),
                address: "B2".into()
            }),
            "数据!B2"
        );
        assert_eq!(describe(&Target::Selection), "the selection");
        let op = EditOp::InsertToc {
            target: Target::Document,
            levels: 3,
            title: None,
            leader: None,
            figures: None,
        };
        assert_eq!(op_name(&op), "changed the workbook");
    }
}
