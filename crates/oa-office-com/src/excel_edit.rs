//! Excel editing (§8.2): turn [`EditOp`]s into Excel object-model calls.
//!
//! Excel differs from Word in the one place that matters most here: **it has no programmatic
//! undo.** `Application.Undo` replays the last *user interface* action and does nothing at all for
//! a change made through the object model, and `Worksheet` has no undo record of its own. So the
//! undo of a batch cannot be "ask Excel to undo it"; it has to be "put back what was there".
//!
//! That is why [`apply`] reads `Range.Formula` and `Range.NumberFormat` of every range it is about
//! to change into a [`Snapshot`] *before* changing it, serialises the snapshot into
//! [`EditReport::snapshot`] for the caller to persist, and [`undo`] writes it back. `Formula` is
//! read rather than `Value2` because it restores both: a cell holding `=SUM(A1:A9)` comes back as
//! the formula, not as the number it happened to show.
//!
//! The same snapshot is what makes a *failing* batch safe. Word can abandon a half-applied batch
//! because its undo record covers it; here a half-applied batch would be permanent damage, so an
//! op that fails rolls the whole batch back before the error is returned.
//!
//! Some effects no value snapshot can reverse — a deleted sheet, a new chart, a pivot table. Those
//! are recorded in [`Snapshot::unrestorable`] so the step card can say so instead of promising an
//! undo that silently does half the job.
//!
//! Only documented members are used (Microsoft's Excel VBA reference): `Range.Value2`,
//! `Range.Formula`, `Range.AutoFill`, `Range.Sort`, `Range.AutoFilter`, `ListObjects.Add`,
//! `Shapes.AddChart2`, `PivotCaches.Create`, `Window.FreezePanes` and so on.

use std::sync::atomic::{AtomicU64, Ordering};

use oa_office::format_caps::{self, EXCEL};
use oa_office::{
    Aggregate, Alignment, BorderWeight, CellFormat, ChartType, Color, EditOp, EditReport, InsertAt,
    LegendPosition, OfficeError, ShapeRef, Target, TextFormat, UnderlineStyle, UndoToken, textspan,
};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use crate::dispatch::{Arg, Dispatch};
use crate::session::{ApplyCtx, Session};

/// `XlSortOrder`.
const XL_ASCENDING: i32 = 1;
const XL_DESCENDING: i32 = 2;
/// `XlYesNoGuess`.
const XL_YES: i32 = 1;
const XL_NO: i32 = 2;
/// `XlListObjectSourceType.xlSrcRange`.
const XL_SRC_RANGE: i32 = 1;
/// `XlHAlign`.
const XL_LEFT: i32 = -4131;
const XL_CENTER: i32 = -4108;
const XL_RIGHT: i32 = -4152;
const XL_JUSTIFY: i32 = -4130;
const XL_DISTRIBUTED: i32 = -4117;
/// `XlLineStyle`.
const XL_CONTINUOUS: i32 = 1;
const XL_LINE_STYLE_NONE: i32 = -4142;
/// `XlBorderWeight`.
const XL_THIN: i32 = 2;
const XL_MEDIUM: i32 = -4138;
const XL_THICK: i32 = 4;
/// The fill and text colour Excel's own "highlight cells" rules use (light red, dark red).
const RULE_FILL: Color = Color::from_rgb(0xFF, 0xC7, 0xCE);
const RULE_TEXT: Color = Color::from_rgb(0x9C, 0x00, 0x06);
/// `XlPattern.xlSolid`.
const XL_SOLID: i32 = 1;
/// `XlUnderlineStyle`.
const XL_UNDERLINE_SINGLE: i32 = 2;
const XL_UNDERLINE_NONE: i32 = -4142;
/// `XlLookAt`.
const XL_WHOLE: i32 = 1;
const XL_PART: i32 = 2;
/// `XlAutoFillType.xlFillDefault`.
const XL_FILL_DEFAULT: i32 = 0;
/// `XlFormatConditionType`.
const XL_CELL_VALUE: i32 = 1;
const XL_EXPRESSION: i32 = 2;
/// `XlPivotTableSourceType.xlDatabase`.
const XL_DATABASE: i32 = 1;
/// `XlPivotFieldOrientation`.
const XL_ROW_FIELD: i32 = 1;
const XL_COLUMN_FIELD: i32 = 2;
/// `Shapes.AddChart2(Style)`: -1 asks for the chart type's own default style.
const CHART_STYLE_DEFAULT: i32 = -1;
/// Excel's own default chart size, in points.
const CHART_WIDTH_PT: f64 = 360.0;
const CHART_HEIGHT_PT: f64 = 216.0;
/// Where a chart goes when no anchor cell was given and `ChartObjects.Add` demands a position.
const CHART_FALLBACK_LEFT_PT: f64 = 300.0;
const CHART_FALLBACK_TOP_PT: f64 = 20.0;
/// `XlAxisType`: the category (x) and value (y) axes of a chart.
const XL_CATEGORY_AXIS: i32 = 1;
const XL_VALUE_AXIS: i32 = 2;
/// `XlLegendPosition`.
const XL_LEGEND_RIGHT: i32 = -4152;
const XL_LEGEND_BOTTOM: i32 = -4107;
const XL_LEGEND_TOP: i32 = -4160;
const XL_LEGEND_LEFT: i32 = -4131;
/// `MsoChartElementType` for data labels, and the `MsoChartLabel` fallback that older builds
/// (and WPS) implement instead of `SetElement`.
const MSO_ELEMENT_DATA_LABEL_SHOW: i32 = 202;
const MSO_ELEMENT_DATA_LABEL_NONE: i32 = 200;
/// Sheet limits since Excel 2007 (`.xlsx`): 1 048 576 rows × 16 384 columns.
const MAX_ROW: u32 = 1_048_576;
const MAX_COLUMN: u32 = 16_384;
/// How many cells one range may contribute to an undo snapshot when the caller names no limit
/// (`office.excel_snapshot_limit` sets it per driver).
///
/// A snapshot crosses the process boundary and is persisted by the caller, and `Range.Formula` of
/// a whole-column reference is a million entries. Past this size the contents are *not* captured
/// and the step honestly reports that it cannot be undone, which is better than a step that takes
/// thirty seconds and a megabyte to describe itself.
const SNAPSHOT_CELLS: i64 = 50_000;

/// Ids handed out for the snapshots of this process; the caller persists the bytes under this id
/// and hands both back to [`undo`].
static NEXT_SNAPSHOT: AtomicU64 = AtomicU64::new(1);

/// What every op recorded before it changed anything.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    /// Bumped when the shape below changes, so an old persisted snapshot is rejected rather than
    /// misread into the wrong cells.
    version: u32,
    ranges: Vec<RangeShot>,
    /// Human-readable reasons parts of this batch cannot be put back.
    unrestorable: Vec<String>,
    /// Most cells one range may contribute; not part of the persisted shape.
    #[serde(skip, default = "default_limit")]
    limit: i64,
}

/// One range as it was before the batch touched it.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct RangeShot {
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
}

/// Current snapshot layout.
const SNAPSHOT_VERSION: u32 = 1;

fn default_limit() -> i64 {
    SNAPSHOT_CELLS
}

impl Snapshot {
    fn new() -> Snapshot {
        Snapshot {
            version: SNAPSHOT_VERSION,
            ranges: Vec::new(),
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
}

/// Apply a batch, capturing what it overwrites so that it can be undone.
pub(crate) fn apply(s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError> {
    // What can be refused without Excel is refused before the first change (Word and PowerPoint
    // operations, unsupported format fields, text targets, a key column of 0 …).
    for (i, op) in ops.iter().enumerate() {
        if let Some(why) = excel_lacks(op) {
            return Err(
                OfficeError::Unsupported(why).with_note(&format!("operation {}; nothing was changed", i + 1))
            );
        }
    }
    format_caps::preflight(ops, &EXCEL)?;
    // Screen updating is deliberately left on: the user is watching their workbook fill in, which
    // is the point of driving a live Excel instead of writing a file.
    let mut shots = Snapshot::with_limit(ctx.snapshot_cells);
    let mut chars = 0u64;
    let mut affected = Vec::new();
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
        if outcome.affected.is_some() {
            if let Some(range) = excel_op_range(s, op) {
                crate::view::center_excel(s, &range);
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

    // No snapshot means no honest undo, so no token either — the UI must not offer a button that
    // would do nothing.
    let payload = serde_json::to_vec(&shots).ok();
    let undo = match (&payload, shots.ranges.is_empty()) {
        (Some(_), false) => UndoToken::Snapshot {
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
        changes: Vec::new(),
        warnings: Vec::new(),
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
        | EditOp::CreatePivot { .. }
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
            "Excel has no paragraph formatting; use format_cells (h_align, wrap) instead of format_paragraph"
                .into(),
        ),
        other => Some(format!(
            "Excel cannot do {}: it is not an Excel operation",
            other.tag()
        )),
    }
}

/// What the error of a failed batch adds about the rollback: the whole edit undone, undone but
/// for what no snapshot can put back, or a rollback that itself failed.
fn failure_note(shots: &Snapshot, rollback: Option<&OfficeError>) -> String {
    match rollback {
        Some(e) => format!("rolling the edit back failed: {e}; check the workbook"),
        None if shots.unrestorable.is_empty() => {
            "the whole edit was undone; the workbook is unchanged".to_owned()
        }
        None => format!("the edit was undone except: {}", shots.unrestorable.join("; ")),
    }
}

/// Undo a batch by restoring its snapshot; see the module comment for why this is not `Undo`.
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
    if shot.version != SNAPSHOT_VERSION {
        return Err(OfficeError::InvalidArgument(format!(
            "this undo snapshot was written by another version of OctoAgent (format {})",
            shot.version
        )));
    }
    restore(s, &shot)
}

/// Put every captured range back, newest first.
///
/// The order matters: two ops in one batch may overlap, and the older capture holds the values the
/// user actually started from — applying it last is what makes overlapping edits come out right.
fn restore(s: &Session, shot: &Snapshot) -> Result<(), OfficeError> {
    for range_shot in shot.ranges.iter().rev() {
        let range = range_at(s, Some(&range_shot.sheet), &range_shot.address)?;
        range.put("Formula", Arg::Json(&range_shot.formula))?;
        if let Some(format) = &range_shot.number_format {
            // A number format that Excel no longer accepts must not block the values coming back.
            let _ = range.put("NumberFormat", Arg::Json(format));
        }
    }
    Ok(())
}

/// Record what a range holds right now, or say why it could not be recorded.
///
/// Infallible on purpose: a range Excel will not describe should cost the batch its undo, not its
/// execution.
fn capture(shots: &mut Snapshot, range: &Dispatch, what: &str) {
    let cells = range.int("Count").unwrap_or(i64::MAX);
    let limit = if shots.limit > 0 {
        shots.limit
    } else {
        SNAPSHOT_CELLS
    };
    if cells > limit {
        shots.unrestorable.push(format!(
            "{what}: {cells} cells is more than the {limit} kept for undo (Settings → Office → Excel snapshot limit)"
        ));
        return;
    }
    let sheet = range
        .obj("Parent")
        .and_then(|p| p.string("Name"))
        .unwrap_or_default();
    let address = range.string("Address").unwrap_or_default();
    if sheet.is_empty() || address.is_empty() {
        shots
            .unrestorable
            .push(format!("{what}: Excel would not name this range"));
        return;
    }
    let Ok(formula) = range.val("Formula") else {
        shots
            .unrestorable
            .push(format!("{what}: Excel would not read these cells"));
        return;
    };
    shots.ranges.push(RangeShot {
        sheet,
        address,
        formula,
        number_format: range.val("NumberFormat").ok().filter(|v| !v.is_null()),
    });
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
        } => {
            set_formula(s, sheet.as_deref(), address, formula, fill_to.as_deref(), shots)?;
            Ok(Outcome::at(where_of(sheet.as_deref(), address)))
        }
        EditOp::FormatCells {
            sheet,
            address,
            format,
        } => {
            format_cells(s, sheet.as_deref(), address, format, shots)?;
            Ok(Outcome::at(where_of(sheet.as_deref(), address)))
        }
        EditOp::Sort {
            sheet,
            address,
            key_column,
            descending,
            has_header,
        } => {
            sort(
                s,
                sheet.as_deref(),
                address,
                *key_column,
                *descending,
                *has_header,
                shots,
            )?;
            Ok(Outcome::at(where_of(sheet.as_deref(), address)))
        }
        EditOp::AutoFilter { sheet, address, on } => {
            auto_filter(s, sheet.as_deref(), address, *on, shots)?;
            Ok(Outcome::at(where_of(sheet.as_deref(), address)))
        }
        EditOp::ConditionalFormat { sheet, address, rule } => {
            conditional_format(s, sheet.as_deref(), address, rule, shots)?;
            Ok(Outcome::at(where_of(sheet.as_deref(), address)))
        }
        EditOp::CreateTable {
            sheet,
            address,
            name,
            style,
        } => {
            create_table(
                s,
                sheet.as_deref(),
                address,
                name.as_deref(),
                style.as_deref(),
                shots,
            )?;
            Ok(Outcome::at(where_of(sheet.as_deref(), address)))
        }
        EditOp::CreateChart {
            sheet,
            source,
            chart_type,
            title,
            anchor,
        } => {
            create_chart(
                s,
                sheet.as_deref(),
                source,
                *chart_type,
                title.as_deref(),
                anchor.as_deref(),
            )?;
            shots
                .unrestorable
                .push("a new chart cannot be removed by an undo".into());
            Ok(Outcome::at(where_of(sheet.as_deref(), source)))
        }
        EditOp::FormatChart {
            sheet,
            chart,
            chart_type,
            title,
            x_title,
            y_title,
            legend,
            data_labels,
            style,
        } => {
            format_chart(
                s,
                sheet.as_deref(),
                chart,
                *chart_type,
                title.as_deref(),
                x_title.as_deref(),
                y_title.as_deref(),
                *legend,
                *data_labels,
                *style,
            )?;
            // Chart formatting lives on the chart object, not in any cell range, so no snapshot
            // can put it back.
            shots
                .unrestorable
                .push("chart formatting is not restored by an undo".into());
            Ok(Outcome::at(match chart {
                ShapeRef::Index(n) => where_of(sheet.as_deref(), &format!("chart {n}")),
                ShapeRef::Name(name) => where_of(sheet.as_deref(), &format!("chart “{name}”")),
            }))
        }
        EditOp::CreatePivot {
            source_sheet,
            source,
            dest_sheet,
            rows,
            columns,
            values,
            aggregate,
        } => {
            create_pivot(
                s,
                &PivotSpec {
                    source_sheet: source_sheet.as_deref(),
                    source,
                    dest_sheet,
                    rows,
                    columns,
                    values,
                    aggregate: *aggregate,
                },
            )?;
            shots
                .unrestorable
                .push("a new pivot table cannot be removed by an undo".into());
            Ok(Outcome::at(format!("pivot table on {dest_sheet}")))
        }
        EditOp::AddSheet { name } => {
            add_sheet(s, name)?;
            shots
                .unrestorable
                .push(format!("the new sheet “{name}” cannot be removed by an undo"));
            Ok(Outcome::at(name.clone()))
        }
        EditOp::RenameSheet { from, to } => {
            sheet_of(s, Some(from))?.put("Name", Arg::Str(to)).map_err(|_| {
                OfficeError::InvalidArgument(format!(
                    "“{to}” cannot be a sheet name (31 characters at most, no : \\ / ? * [ ], and it must be free)"
                ))
            })?;
            shots.unrestorable.push(format!(
                "the sheet renamed to “{to}” is not renamed back by an undo"
            ));
            Ok(Outcome::at(to.clone()))
        }
        EditOp::DeleteSheet { name } => {
            delete_sheet(s, name, shots)?;
            Ok(Outcome::at(name.clone()))
        }
        EditOp::FreezePanes { sheet, cell } => {
            freeze_panes(s, sheet.as_deref(), cell)?;
            Ok(Outcome::at(where_of(sheet.as_deref(), cell)))
        }
        EditOp::WriteText {
            target,
            at,
            text,
            style,
            format,
        } => write_text(
            s,
            target,
            *at,
            text,
            style.as_deref(),
            format.as_ref(),
            ctx,
            shots,
        ),
        EditOp::Delete { target } => {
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
            let range = range_of(s, target)?;
            capture(shots, &range, "formatting text");
            format_font(&range, format)?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::RunMacro { name, args } => Ok(Outcome::at(crate::macro_ops::run(s, name, args)?)),
        EditOp::AddMacroModule { module, code } => Ok(Outcome::at(crate::macro_ops::add_module(
            &s.document,
            module,
            code,
        )?)),
        other => Err(OfficeError::Unsupported(format!(
            "Excel cannot do {}: it is not an Excel operation",
            other.tag()
        ))),
    }
}

// ---------------------------------------------------------------------------
// Sheets and ranges
// ---------------------------------------------------------------------------

/// The worksheet a `sheet: Option<String>` denotes; `None` is the active sheet.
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
        EditOp::WriteText { target, .. } => range_of(s, target).ok(),
        _ => None,
    }
}

fn sheet_of(s: &Session, sheet: Option<&str>) -> Result<Dispatch, OfficeError> {
    match sheet {
        None => s.document.obj("ActiveSheet"),
        // `Worksheets.Item(Name)` raises for an unknown name; Excel's own message is "Invalid index"
        // (subscript out of range), which tells the user nothing about which sheet was meant.
        Some(name) => s
            .document
            .obj("Worksheets")?
            .call("Item", &[Arg::Str(name)])
            .map_err(|_| unknown_sheet(name))?
            .object("Item")
            .map_err(|_| unknown_sheet(name)),
    }
}

/// The error for a sheet name this workbook does not have.
fn unknown_sheet(name: &str) -> OfficeError {
    OfficeError::InvalidArgument(format!("this workbook has no sheet called “{name}”"))
}

/// `Worksheet.Range(address)`.
fn range_at(s: &Session, sheet: Option<&str>, address: &str) -> Result<Dispatch, OfficeError> {
    let worksheet = sheet_of(s, sheet)?;
    worksheet
        .get("Range", &[Arg::Str(address)])
        .map_err(|_| bad_address(address))?
        .object("Range")
        .map_err(|_| bad_address(address))
}

/// The error for something Excel will not read as a reference.
fn bad_address(address: &str) -> OfficeError {
    OfficeError::InvalidArgument(format!(
        "“{address}” is not a range Excel recognises (try A1 or A1:C10)"
    ))
}

/// The `Range` a target denotes.
fn range_of(s: &Session, target: &Target) -> Result<Dispatch, OfficeError> {
    match target {
        Target::Range { sheet, address } => range_at(s, sheet.as_deref(), address),
        // `Application.Selection` is a Range while a worksheet is active and something else on a
        // chart sheet; the caller then gets Excel's error rather than a write to the wrong place.
        // The selection of the agent's own window, never `Application.Selection`: that is the selection of whichever window is active, and the user may be working in another document meanwhile.
        Target::Selection => s.window.obj("Selection"),
        Target::Text { .. } => Err(textspan::not_yet("Excel")),
        other => Err(OfficeError::Unsupported(format!(
            "Excel has no {} target; use range or selection",
            other.kind()
        ))),
    }
}

/// Short description of a target, for the step card.
fn describe(target: &Target) -> String {
    match target {
        Target::Selection => "the selection".into(),
        Target::Range { sheet, address } => where_of(sheet.as_deref(), address),
        other => other.kind().to_owned(),
    }
}

/// `Sheet1!A1:C3`, or just the address when the op meant the active sheet.
fn where_of(sheet: Option<&str>, address: &str) -> String {
    match sheet {
        Some(sheet) => format!("{sheet}!{address}"),
        None => address.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// A1 arithmetic
// ---------------------------------------------------------------------------

/// `B3` → column 2, row 3. `$` is accepted and ignored; anything else is `None`.
fn parse_a1(cell: &str) -> Option<(u32, u32)> {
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
fn column_letters(mut column: u32) -> String {
    let mut out = Vec::new();
    while column > 0 {
        let rem = (column - 1) % 26;
        out.push(b'A' + u8::try_from(rem).unwrap_or(0));
        column = (column - 1) / 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// Column and row back to `B3`.
fn a1_of(column: u32, row: u32) -> String {
    format!("{}{row}", column_letters(column))
}

/// The address of the `rows` × `cols` block whose top-left corner is `top_left`.
///
/// Excel would take `Range("B3").Value2 = <3×2 array>` without complaining and write only B3, so
/// the destination is widened to the shape of the data before the write.
fn block_address(top_left: &str, rows: usize, cols: usize) -> Result<String, OfficeError> {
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
fn normalize_values(values: &[Vec<Value>]) -> Result<Value, OfficeError> {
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
fn cell_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_owned(),
        other => other.to_string(),
    }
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
                        chars: 0,
                        cancelled: true,
                        affected: Some(where_of(sheet, &address)),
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
        cancelled: false,
        affected: Some(where_of(sheet, &address)),
    })
}

/// `Range.Formula`, optionally filled down or across to `fill_to`.
fn set_formula(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    formula: &str,
    fill_to: Option<&str>,
    shots: &mut Snapshot,
) -> Result<(), OfficeError> {
    let worksheet = sheet_of(s, sheet)?;
    let source = worksheet
        .get("Range", &[Arg::Str(address)])
        .map_err(|_| bad_address(address))?
        .object("Range")
        .map_err(|_| bad_address(address))?;
    let Some(fill_to) = fill_to else {
        capture(shots, &source, "setting a formula");
        source.put("Formula", Arg::Str(formula))?;
        return Ok(());
    };
    // `Range(Cell1, Cell2)` is the documented two-corner form, and `AutoFill` requires a
    // destination that *contains* its source — this is that rectangle.
    let destination = worksheet
        .get("Range", &[Arg::Str(address), Arg::Str(fill_to)])
        .map_err(|_| bad_address(fill_to))?
        .object("Range")
        .map_err(|_| bad_address(fill_to))?;
    capture(shots, &destination, "filling a formula");
    source.put("Formula", Arg::Str(formula))?;
    if source
        .call("AutoFill", &[Arg::Obj(&destination), Arg::I32(XL_FILL_DEFAULT)])
        .is_err()
    {
        // AutoFill refuses anything that is not a single row or column. Assigning the formula to
        // the whole block is the documented equivalent: Excel reads the string as relative to the
        // top-left cell and adjusts the references for every other cell.
        destination.put("Formula", Arg::Str(formula))?;
    }
    Ok(())
}

fn format_cells(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    format: &CellFormat,
    shots: &mut Snapshot,
) -> Result<(), OfficeError> {
    let range = range_at(s, sheet, address)?;
    // Only contents and the number format are captured; see `RangeShot`. Fonts, fills and borders
    // are reported as unrestorable rather than half-restored into something the user never had.
    capture(shots, &range, "formatting cells");
    if format.text.is_some() || format.fill.is_some() || format.border.is_some() {
        shots.unrestorable.push(format!(
            "fonts, fills and borders on {address} are not put back by an undo"
        ));
    }
    if let Some(number_format) = &format.number_format {
        range.put("NumberFormat", Arg::Str(number_format))?;
    }
    if let Some(text) = &format.text {
        format_font(&range, text)?;
    }
    if let Some(fill) = format.fill {
        let interior = range.obj("Interior")?;
        // A cell with no fill has `xlPatternNone`; setting the colour alone would leave it
        // invisible, so the pattern is made solid first.
        interior.put("Pattern", Arg::I32(XL_SOLID))?;
        interior.put("Color", Arg::I32(fill.bgr()))?;
    }
    if let Some(border) = format.border {
        let borders = range.obj("Borders")?;
        match border_weight(border) {
            // Assigning to the `Borders` collection sets every edge of the range at once.
            Some(weight) => {
                borders.put("LineStyle", Arg::I32(XL_CONTINUOUS))?;
                borders.put("Weight", Arg::I32(weight))?;
            }
            None => borders.put("LineStyle", Arg::I32(XL_LINE_STYLE_NONE))?,
        }
    }
    if let Some(align) = format.h_align {
        range.put("HorizontalAlignment", Arg::I32(h_align_code(align)))?;
    }
    if let Some(wrap) = format.wrap {
        range.put("WrapText", Arg::Bool(wrap))?;
    }
    if let Some(width) = format.column_width {
        // `Range.ColumnWidth` is in characters of the standard font, not points — Excel's own unit
        // for column width, and the one the number in a request means.
        range.put("ColumnWidth", Arg::F64(f64::from(width)))?;
    }
    if format.autofit == Some(true) {
        // AutoFit after the width so an explicit width plus autofit behaves like the ribbon does.
        range.obj("EntireColumn")?.call("AutoFit", &[])?;
    }
    Ok(())
}

/// `Range.Font` — Excel's font object, not Word's: `Bold` is a Boolean and `Underline` is an
/// `XlUnderlineStyle`.
fn format_font(range: &Dispatch, format: &TextFormat) -> Result<(), OfficeError> {
    // Highlight, emphasis and the other fields Excel's driver does not set were refused by the
    // batch's preflight with a hint (a highlight is a cell fill here); this is the same check.
    format_caps::check_text(format, &EXCEL)?;
    let font = range.obj("Font")?;
    if let Some(name) = &format.font {
        font.put("Name", Arg::Str(name))?;
    }
    if let Some(size) = format.size {
        font.put("Size", Arg::F64(f64::from(size)))?;
    }
    if let Some(bold) = format.bold {
        font.put("Bold", Arg::Bool(bold))?;
    }
    if let Some(italic) = format.italic {
        font.put("Italic", Arg::Bool(italic))?;
    }
    if let Some(underline) = format.underline {
        let style = match underline.style() {
            UnderlineStyle::Single => XL_UNDERLINE_SINGLE,
            UnderlineStyle::None => XL_UNDERLINE_NONE,
            other => {
                return Err(OfficeError::Unsupported(format!(
                    "Excel cannot set underline \"{other}\" yet; use true or false"
                )));
            }
        };
        font.put("Underline", Arg::I32(style))?;
    }
    if let Some(color) = format.color {
        // `Font.Color` is a COLORREF (`&HBBGGRR`), like every Excel colour property.
        font.put("Color", Arg::I32(color.bgr()))?;
    }
    Ok(())
}

/// `XlBorderWeight` of a border; `None` means "no border" (the lines are removed).
fn border_weight(border: BorderWeight) -> Option<i32> {
    match border {
        BorderWeight::Thin => Some(XL_THIN),
        BorderWeight::Medium => Some(XL_MEDIUM),
        BorderWeight::Thick => Some(XL_THICK),
        BorderWeight::None => None,
    }
}

/// `XlHAlign` of an alignment.
fn h_align_code(align: Alignment) -> i32 {
    match align {
        Alignment::Left => XL_LEFT,
        Alignment::Center => XL_CENTER,
        Alignment::Right => XL_RIGHT,
        Alignment::Justify => XL_JUSTIFY,
        Alignment::Distribute => XL_DISTRIBUTED,
    }
}

/// `Range.Sort(Key1, Order1, …, Header)`.
///
/// The eight arguments before `Header` are positional in the object model, so the unused ones are
/// passed as omitted parameters rather than skipped.
fn sort(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    key_column: u32,
    descending: bool,
    has_header: bool,
    shots: &mut Snapshot,
) -> Result<(), OfficeError> {
    let range = range_at(s, sheet, address)?;
    if key_column == 0 {
        return Err(OfficeError::InvalidArgument(
            "sort key_column 0: columns count from 1 (1 = the range's first column)".into(),
        ));
    }
    // A sort scrambles rows irreversibly, so the snapshot here is the only way back.
    capture(shots, &range, "sorting");
    let index = i32::try_from(key_column)
        .map_err(|_| OfficeError::InvalidArgument(format!("{address} has no column {key_column}")))?;
    let key = range
        .get("Columns", &[Arg::I32(index)])
        .map_err(|_| OfficeError::InvalidArgument(format!("{address} has no column {key_column}")))?
        .object("Columns")
        .map_err(|_| OfficeError::InvalidArgument(format!("{address} has no column {key_column}")))?;
    range.call(
        "Sort",
        &[
            Arg::Obj(&key),
            Arg::I32(if descending { XL_DESCENDING } else { XL_ASCENDING }),
            Arg::Missing, // Key2
            Arg::Missing, // Type (PivotTable sorts only)
            Arg::Missing, // Order2
            Arg::Missing, // Key3
            Arg::Missing, // Order3
            Arg::I32(if has_header { XL_YES } else { XL_NO }),
        ],
    )?;
    Ok(())
}

/// `Range.AutoFilter` — a toggle with no arguments, so the current state is read first.
fn auto_filter(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    on: bool,
    shots: &mut Snapshot,
) -> Result<(), OfficeError> {
    let worksheet = sheet_of(s, sheet)?;
    // `Worksheet.AutoFilterMode` is the documented way to ask whether filter arrows are showing;
    // calling AutoFilter blindly would switch them off again when they were already on.
    if worksheet.boolean("AutoFilterMode").unwrap_or(false) == on {
        return Ok(());
    }
    let range = range_at(s, sheet, address)?;
    range.call("AutoFilter", &[])?;
    shots
        .unrestorable
        .push("the filter arrows are not switched back by an undo".into());
    Ok(())
}

/// `FormatConditions.Add` for the two rule shapes a request can state unambiguously.
fn conditional_format(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    rule: &str,
    shots: &mut Snapshot,
) -> Result<(), OfficeError> {
    let Some(condition) = parse_condition(rule) else {
        return Err(OfficeError::InvalidArgument(format!(
            "this conditional format rule is not understood: “{rule}”. Write a comparison such as \
             “>100”, “<=0” or “=失败”, or a formula starting with “=” such as “=AND($B2>0,$C2<1)”"
        )));
    };
    let range = range_at(s, sheet, address)?;
    let conditions = range.obj("FormatConditions")?;
    let added = match condition.operator {
        // `Add(Type, Operator, Formula1)`.
        Some(operator) => conditions.call(
            "Add",
            &[
                Arg::I32(XL_CELL_VALUE),
                Arg::I32(operator),
                Arg::Str(&condition.formula),
            ],
        )?,
        // An expression rule has no operator; the omitted parameter keeps Formula1 in position 3.
        None => conditions.call(
            "Add",
            &[
                Arg::I32(XL_EXPRESSION),
                Arg::Missing,
                Arg::Str(&condition.formula),
            ],
        )?,
    }
    .object("Add")?;
    // A rule with no format is invisible. Excel's own "highlight cells" default is a light red
    // fill with dark red text, which is what a user asking to flag cells expects to see.
    let interior = added.obj("Interior")?;
    interior.put("Pattern", Arg::I32(XL_SOLID))?;
    interior.put("Color", Arg::I32(RULE_FILL.bgr()))?;
    let _ = added
        .obj("Font")
        .and_then(|f| f.put("Color", Arg::I32(RULE_TEXT.bgr())));
    shots.unrestorable.push(format!(
        "the conditional format on {address} is not removed by an undo"
    ));
    Ok(())
}

/// A parsed conditional-format rule: a cell-value comparison, or a formula.
#[derive(Debug, PartialEq)]
struct Condition {
    /// `XlFormatConditionOperator`, or `None` for an `xlExpression` rule.
    operator: Option<i32>,
    formula: String,
}

/// Read a rule as either `<operator><value>` or a leading-`=` formula.
///
/// `=` is ambiguous — `=100` is "equals 100" and `=A1>0` is a formula — so it is a comparison only
/// when what follows is a bare value with no operators in it.
fn parse_condition(rule: &str) -> Option<Condition> {
    let rule = rule.trim();
    if rule.is_empty() {
        return None;
    }
    /// `XlFormatConditionOperator`; longest prefixes first so `>=` never reads as `>`.
    const OPERATORS: &[(&str, i32)] = &[(">=", 7), ("<=", 8), ("<>", 4), (">", 5), ("<", 6), ("=", 3)];
    for (prefix, operator) in OPERATORS {
        if let Some(rest) = rule.strip_prefix(prefix) {
            let rest = rest.trim();
            if rest.is_empty() {
                return None;
            }
            if *prefix == "=" && rest.contains(['=', '<', '>', '(']) {
                // A real formula, e.g. `=AND($B2>0,$C2<1)`.
                return Some(Condition {
                    operator: None,
                    formula: rule.to_owned(),
                });
            }
            return Some(Condition {
                operator: Some(*operator),
                formula: rest.to_owned(),
            });
        }
    }
    None
}

/// `ListObjects.Add(xlSrcRange, Range, , xlYes)` — a real Excel table, with filters and banding.
fn create_table(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    name: Option<&str>,
    style: Option<&str>,
    shots: &mut Snapshot,
) -> Result<(), OfficeError> {
    let worksheet = sheet_of(s, sheet)?;
    let range = range_at(s, sheet, address)?;
    let table = worksheet
        .obj("ListObjects")?
        .call(
            "Add",
            &[
                Arg::I32(XL_SRC_RANGE),
                Arg::Obj(&range),
                Arg::Missing, // LinkSource (external data only)
                Arg::I32(XL_YES),
            ],
        )?
        .object("Add")?;
    if let Some(name) = name {
        table.put("Name", Arg::Str(name)).map_err(|_| {
            OfficeError::InvalidArgument(format!(
                "“{name}” cannot be a table name (no spaces, must not look like a cell reference, and must be free)"
            ))
        })?;
    }
    if let Some(style) = style {
        // An unknown style name is not worth failing the step over — the table is already there and
        // usable with the workbook default.
        let _ = table.put("TableStyle", Arg::Str(style));
    }
    shots.unrestorable.push(format!(
        "the table created on {address} is not removed by an undo"
    ));
    Ok(())
}

/// `Shapes.AddChart2` (Excel 2013+), falling back to `ChartObjects.Add` on older versions.
fn create_chart(
    s: &Session,
    sheet: Option<&str>,
    source: &str,
    chart_type: ChartType,
    title: Option<&str>,
    anchor: Option<&str>,
) -> Result<(), OfficeError> {
    let code = chart_type_code(chart_type);
    let worksheet = sheet_of(s, sheet)?;
    let data = range_at(s, sheet, source)?;
    // `Range.Left` / `Range.Top` are in points, measured from the top-left of the sheet — the same
    // coordinates the shape methods take.
    let position = match anchor {
        Some(cell) => {
            let at = range_at(s, sheet, cell)?;
            Some((
                at.val("Left")?.as_f64().unwrap_or(0.0),
                at.val("Top")?.as_f64().unwrap_or(0.0),
            ))
        }
        None => None,
    };

    let mut args = vec![Arg::I32(CHART_STYLE_DEFAULT), Arg::I32(code)];
    if let Some((left, top)) = position {
        args.push(Arg::F64(left));
        args.push(Arg::F64(top));
        args.push(Arg::F64(CHART_WIDTH_PT));
        args.push(Arg::F64(CHART_HEIGHT_PT));
    }
    let shapes = worksheet.obj("Shapes")?;
    let chart = match shapes
        .call("AddChart2", &args)
        .and_then(|o| o.object("AddChart2"))
    {
        Ok(shape) => shape.obj("Chart")?,
        Err(_) => {
            // Excel 2010 and earlier have no AddChart2. `ChartObjects.Add` is as old as the object
            // model, but all four coordinates are required, so a corner is chosen when none was given.
            let (left, top) = position.unwrap_or((CHART_FALLBACK_LEFT_PT, CHART_FALLBACK_TOP_PT));
            let object = worksheet
                .obj("ChartObjects")?
                .call(
                    "Add",
                    &[
                        Arg::F64(left),
                        Arg::F64(top),
                        Arg::F64(CHART_WIDTH_PT),
                        Arg::F64(CHART_HEIGHT_PT),
                    ],
                )?
                .object("Add")?;
            let chart = object.obj("Chart")?;
            chart.put("ChartType", Arg::I32(code))?;
            chart
        }
    };
    chart.call("SetSourceData", &[Arg::Obj(&data)])?;
    if let Some(title) = title {
        // `ChartTitle` does not exist until `HasTitle` is true.
        chart.put("HasTitle", Arg::Bool(true))?;
        chart.obj("ChartTitle")?.put("Text", Arg::Str(title))?;
    }
    Ok(())
}

/// `XlChartType` of a chart type. The names (and their old spellings, "柱形图", "line markers")
/// are parsed by `oa_office::ChartType`, so an unknown name never reaches the driver.
fn chart_type_code(chart_type: ChartType) -> i32 {
    match chart_type {
        ChartType::Column => 51,        // xlColumnClustered
        ChartType::StackedColumn => 52, // xlColumnStacked
        ChartType::Bar => 57,           // xlBarClustered
        ChartType::StackedBar => 58,    // xlBarStacked
        ChartType::Line => 4,           // xlLine
        ChartType::LineMarkers => 65,   // xlLineMarkers
        ChartType::Pie => 5,            // xlPie
        ChartType::Doughnut => -4120,   // xlDoughnut
        ChartType::Scatter => -4169,    // xlXYScatter
        ChartType::Area => 1,           // xlArea
        ChartType::Radar => -4151,      // xlRadar
        ChartType::Bubble => 15,        // xlBubble
    }
}

/// `XlLegendPosition` of a legend placement; `none` is `None` (the legend is hidden).
fn legend_position(legend: LegendPosition) -> Option<i32> {
    match legend {
        LegendPosition::Right => Some(XL_LEGEND_RIGHT),
        LegendPosition::Bottom => Some(XL_LEGEND_BOTTOM),
        LegendPosition::Top => Some(XL_LEGEND_TOP),
        LegendPosition::Left => Some(XL_LEGEND_LEFT),
        LegendPosition::None => None,
    }
}

/// The chart a `ShapeRef` denotes: `ChartObjects(i|name).Chart` on the given sheet.
fn chart_of(s: &Session, sheet: Option<&str>, chart: &ShapeRef) -> Result<Dispatch, OfficeError> {
    let objects = sheet_of(s, sheet)?.obj("ChartObjects")?;
    let count = objects.int("Count").unwrap_or(0);
    match chart {
        ShapeRef::Index(n) => {
            if *n < 1 || i64::from(*n) > count {
                return Err(OfficeError::InvalidArgument(format!(
                    "there is no chart {n} on this sheet; it has {count} charts"
                )));
            }
            objects
                .call("Item", &[Arg::I32(i32::try_from(*n).unwrap_or(i32::MAX))])?
                .object("Item")?
                .obj("Chart")
        }
        ShapeRef::Name(name) => objects
            .call("Item", &[Arg::Str(name)])
            .and_then(|o| o.object("Item"))
            .map_err(|_| {
                OfficeError::InvalidArgument(format!(
                    "no chart called “{name}” on this sheet; it has {count} charts"
                ))
            })?
            .obj("Chart"),
    }
}

/// Format an existing chart: type, titles, axis titles, legend, data labels, style.
///
/// Chart types and legend placements are typed (`oa_office::vocab`), so a typo was refused when
/// the call was read and cannot leave the chart half-formatted.
#[allow(clippy::too_many_arguments)] // one argument per EditOp::FormatChart field
fn format_chart(
    s: &Session,
    sheet: Option<&str>,
    chart: &ShapeRef,
    chart_type: Option<ChartType>,
    title: Option<&str>,
    x_title: Option<&str>,
    y_title: Option<&str>,
    legend: Option<LegendPosition>,
    data_labels: Option<bool>,
    style: Option<i32>,
) -> Result<(), OfficeError> {
    let chart = chart_of(s, sheet, chart)?;
    if let Some(chart_type) = chart_type {
        // A chart type that Excel rejects still has to be reported, not skipped.
        chart.put("ChartType", Arg::I32(chart_type_code(chart_type)))?;
    }
    if let Some(title) = title {
        // `ChartTitle` does not exist until `HasTitle` is true.
        chart.put("HasTitle", Arg::Bool(true))?;
        chart.obj("ChartTitle")?.put("Text", Arg::Str(title))?;
    }
    for (axis, text) in [(XL_CATEGORY_AXIS, x_title), (XL_VALUE_AXIS, y_title)] {
        let Some(text) = text else { continue };
        // Pie and doughnut charts have no axes; Excel raises here, which is the honest answer.
        let axis = chart.call("Axes", &[Arg::I32(axis)])?.object("Axes")?;
        axis.put("HasTitle", Arg::Bool(true))?;
        axis.obj("AxisTitle")?.put("Text", Arg::Str(text))?;
    }
    if let Some(legend) = legend {
        // `"none"` maps to no position at all: the legend simply goes away.
        match legend_position(legend) {
            Some(position) => {
                chart.put("HasLegend", Arg::Bool(true))?;
                chart.obj("Legend")?.put("Position", Arg::I32(position))?;
            }
            None => chart.put("HasLegend", Arg::Bool(false))?,
        }
    }
    if let Some(on) = data_labels {
        // `SetElement` is the modern door; older builds (and WPS) only answer to `ApplyDataLabels`.
        let element = if on {
            MSO_ELEMENT_DATA_LABEL_SHOW
        } else {
            MSO_ELEMENT_DATA_LABEL_NONE
        };
        if chart.call("SetElement", &[Arg::I32(element)]).is_err() {
            chart.call("ApplyDataLabels", &[Arg::Bool(on)])?;
        }
    }
    if let Some(style) = style {
        chart.put("ChartStyle", Arg::I32(style))?;
    }
    Ok(())
}

/// Everything `CreatePivot` needs, in one place: the op has more fields than a function should take.
struct PivotSpec<'a> {
    source_sheet: Option<&'a str>,
    source: &'a str,
    dest_sheet: &'a str,
    rows: &'a [String],
    columns: &'a [String],
    values: &'a [String],
    aggregate: Aggregate,
}

/// `PivotCaches.Create(...).CreatePivotTable(...)`, then one field at a time.
fn create_pivot(s: &Session, spec: &PivotSpec<'_>) -> Result<(), OfficeError> {
    let function = aggregate_function(spec.aggregate);
    if spec.values.is_empty() {
        return Err(OfficeError::InvalidArgument(
            "a pivot table needs at least one value field".into(),
        ));
    }
    let source = range_at(s, spec.source_sheet, spec.source)?;
    // The destination sheet must already exist; creating it here would hide a typo in the name
    // behind a stray empty sheet.
    let destination = sheet_of(s, Some(spec.dest_sheet))?
        .get("Range", &[Arg::Str(PIVOT_ANCHOR)])?
        .object("Range")?;

    // `PivotCaches.Create(SourceType, SourceData)` — Excel 2000 and later; the older
    // `PivotCaches.Add` is deprecated but still the one WPS implements, hence the fallback.
    let cache = s
        .document
        .obj("PivotCaches")?
        .call("Create", &[Arg::I32(XL_DATABASE), Arg::Obj(&source)])
        .or_else(|_| {
            s.document
                .obj("PivotCaches")?
                .call("Add", &[Arg::I32(XL_DATABASE), Arg::Obj(&source)])
        })?
        .object("Create")?;
    let pivot = cache
        .call("CreatePivotTable", &[Arg::Obj(&destination)])?
        .object("CreatePivotTable")?;

    for (position, name) in spec.rows.iter().enumerate() {
        place_field(&pivot, name, XL_ROW_FIELD, position + 1)?;
    }
    for (position, name) in spec.columns.iter().enumerate() {
        place_field(&pivot, name, XL_COLUMN_FIELD, position + 1)?;
    }
    for name in spec.values {
        let field = pivot_field(&pivot, name)?;
        // `AddDataField(Field, Caption, Function)`: the caption is left to Excel, which names it
        // "Sum of 金额" in the user's own language.
        pivot.call(
            "AddDataField",
            &[Arg::Obj(&field), Arg::Missing, Arg::I32(function)],
        )?;
    }
    Ok(())
}

/// Where a pivot table starts on its sheet: row 3 leaves the report-filter area above it, which is
/// where Excel puts filters and where it would otherwise refuse to build the table.
const PIVOT_ANCHOR: &str = "A3";

fn pivot_field(pivot: &Dispatch, name: &str) -> Result<Dispatch, OfficeError> {
    let missing = || OfficeError::InvalidArgument(format!("the source data has no column called “{name}”"));
    pivot
        .get("PivotFields", &[Arg::Str(name)])
        .map_err(|_| missing())?
        .object("PivotFields")
        .map_err(|_| missing())
}

fn place_field(pivot: &Dispatch, name: &str, orientation: i32, position: usize) -> Result<(), OfficeError> {
    let field = pivot_field(pivot, name)?;
    field.put("Orientation", Arg::I32(orientation))?;
    // Position is only meaningful once the field is oriented, and only matters when more than one
    // field shares an axis.
    let _ = field.put("Position", Arg::I32(i32::try_from(position).unwrap_or(1)));
    Ok(())
}

/// `XlConsolidationFunction` of an aggregate.
fn aggregate_function(aggregate: Aggregate) -> i32 {
    match aggregate {
        Aggregate::Sum => -4157,     // xlSum
        Aggregate::Count => -4112,   // xlCount
        Aggregate::Average => -4106, // xlAverage
        Aggregate::Max => -4136,     // xlMax
        Aggregate::Min => -4139,     // xlMin
    }
}

/// `Worksheets.Add(Before, After)`, placed after the last sheet.
///
/// Excel's own default is *before* the active sheet, which puts a new sheet in the middle of the
/// workbook — never what "add a sheet" means in a request.
fn add_sheet(s: &Session, name: &str) -> Result<(), OfficeError> {
    let worksheets = s.document.obj("Worksheets")?;
    let count = worksheets.int("Count")?.max(1);
    let last = worksheets
        .call("Item", &[Arg::I32(i32::try_from(count).unwrap_or(1))])?
        .object("Item")?;
    let sheet = worksheets
        .call("Add", &[Arg::Missing, Arg::Obj(&last)])?
        .object("Add")?;
    sheet.put("Name", Arg::Str(name)).map_err(|_| {
        OfficeError::InvalidArgument(format!(
            "“{name}” cannot be a sheet name (31 characters at most, no : \\ / ? * [ ], and it must be free)"
        ))
    })?;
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
    shots.unrestorable.push(format!(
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
struct AlertsOff<'a> {
    application: &'a Dispatch,
    previous: bool,
}

impl<'a> AlertsOff<'a> {
    fn new(application: &'a Dispatch) -> AlertsOff<'a> {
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

/// `Window.FreezePanes` — the split is taken from wherever the selection is, so the cell is
/// selected first.
fn freeze_panes(s: &Session, sheet: Option<&str>, cell: &str) -> Result<(), OfficeError> {
    let worksheet = sheet_of(s, sheet)?;
    worksheet.call("Activate", &[])?;
    let range = range_at(s, sheet, cell)?;
    // An existing freeze has to go first: with panes already frozen, Excel ignores the new
    // selection and keeps the old split.
    let _ = s.window.put("FreezePanes", Arg::Bool(false));
    range.call("Select", &[])?;
    s.window.put("FreezePanes", Arg::Bool(true))?;
    Ok(())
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
        range.put("Style", Arg::Str(style)).map_err(|_| {
            OfficeError::InvalidArgument(format!("no cell style called “{style}” in this workbook"))
        })?;
    }
    if let Some(format) = format {
        format_font(&range, format)?;
    }
    Ok(Outcome {
        chars: written.chars,
        cancelled: written.cancelled,
        affected: Some(describe(target)),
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
                Arg::Missing, // LookIn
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
    let range = range_of(s, target)?;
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
            EditOp::CreateChart { chart_type, .. } => format!("added a {chart_type} chart"),
            EditOp::FormatChart { chart, .. } => match chart {
                ShapeRef::Index(n) => format!("formatted chart {n}"),
                ShapeRef::Name(name) => format!("formatted chart “{name}”"),
            },
            EditOp::CreateTable { address, .. } => format!("turned {address} into a table"),
            EditOp::AddSheet { name } => format!("added the sheet “{name}”"),
            EditOp::DeleteSheet { name } => format!("deleted the sheet “{name}”"),
            EditOp::RenameSheet { to, .. } => format!("renamed a sheet to “{to}”"),
            EditOp::WriteText { .. } => format!("wrote {chars} characters"),
            EditOp::FindReplace { find, .. } => format!("replaced “{find}”"),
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
        EditOp::CreatePivot { .. } => "created a pivot table",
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
    fn chart_types_map_to_excel_constants() {
        let code = |name: &str| ChartType::parse(name).map(chart_type_code);
        assert_eq!(code("column"), Ok(51), "xlColumnClustered");
        assert_eq!(code("  Bar "), Ok(57), "xlBarClustered, trimmed and case-folded");
        assert_eq!(code("line"), Ok(4));
        assert_eq!(code("pie"), Ok(5));
        assert_eq!(code("scatter"), Ok(-4169), "xlXYScatter is negative");
        assert_eq!(code("area"), Ok(1));
        assert_eq!(code("饼图"), Ok(5), "the Chinese name reaches the same chart");
        assert_eq!(code("stacked_column"), Ok(52));
        assert_eq!(code("stacked_bar"), Ok(58), "xlBarStacked");
        assert_eq!(code("doughnut"), Ok(-4120));
        assert_eq!(code("radar"), Ok(-4151));
        assert_eq!(code("line markers"), Ok(65));
        assert_eq!(code("bubble"), Ok(15));
        assert!(
            code("sunburst").is_err(),
            "an unknown name must not silently become a column chart"
        );
        assert!(code("combo").is_err(), "a combo chart is two chart types at once");
    }

    #[test]
    fn legend_placements_map_to_constants_and_none_hides_the_legend() {
        let position = |name: &str| LegendPosition::parse(name).map(legend_position);
        assert_eq!(position("right"), Ok(Some(-4152)));
        assert_eq!(position("Bottom"), Ok(Some(-4107)));
        assert_eq!(position(" top "), Ok(Some(-4160)));
        assert_eq!(position("left"), Ok(Some(-4131)));
        assert_eq!(
            position("none"),
            Ok(None),
            "“none” means HasLegend=False, not a position"
        );
        assert!(position("middle").is_err());
    }

    #[test]
    fn an_unknown_legend_or_chart_type_is_refused_when_the_call_is_read() {
        let e = serde_json::from_value::<EditOp>(serde_json::json!({
            "op": "format_chart", "chart": 1, "legend": "middle"
        }))
        .unwrap_err()
        .to_string();
        assert!(e.contains("middle"), "the message must quote the name: {e}");
        for placement in ["right", "bottom", "top", "left", "none"] {
            assert!(e.contains(placement), "the message must list {placement}: {e}");
        }
        let e = serde_json::from_value::<EditOp>(serde_json::json!({
            "op": "format_chart", "sheet": "数据", "chart": "Chart 1", "chart_type": "sunburst"
        }))
        .unwrap_err()
        .to_string();
        assert!(e.contains("sunburst") && e.contains("stacked_column"), "{e}");
    }

    #[test]
    fn format_chart_round_trips_through_serde() {
        let op = EditOp::FormatChart {
            sheet: Some("Sheet1".into()),
            chart: ShapeRef::Name("Chart 2".into()),
            chart_type: Some(ChartType::Line),
            title: Some("Trend".into()),
            x_title: None,
            y_title: Some("Y".into()),
            legend: Some(LegendPosition::None),
            data_labels: Some(false),
            style: Some(-1),
        };
        let json = serde_json::to_string(&op).expect("serialise");
        assert!(json.contains("\"op\":\"format_chart\""), "{json}");
        assert!(
            json.contains("\"chart\":\"Chart 2\""),
            "ShapeRef is untagged: {json}"
        );
        assert!(json.contains("\"legend\":\"none\""), "{json}");
        assert_eq!(serde_json::from_str::<EditOp>(&json).expect("parse"), op);

        let by_index: EditOp = serde_json::from_str("{\"op\":\"format_chart\",\"chart\":3}").expect("parse");
        assert!(matches!(
            by_index,
            EditOp::FormatChart {
                chart: ShapeRef::Index(3),
                chart_type: None,
                ..
            }
        ));
    }

    #[test]
    fn format_chart_needs_its_chart_reference() {
        assert!(serde_json::from_str::<EditOp>("{\"op\":\"format_chart\"}").is_err());
        // `ShapeRef` is untagged, so `0` deserialises as `Index(0)`; the runtime check in
        // `chart_of` is what refuses it, and this op is not destructive, so `is_destructive`
        // must stay false for every chart format request.
        let op: EditOp = serde_json::from_str("{\"op\":\"format_chart\",\"chart\":0}").expect("parses");
        assert!(!op.is_destructive(), "formatting a chart never needs approval");
        assert!(serde_json::from_str::<EditOp>("{\"op\":\"format_chart\",\"chart\":{}}").is_err());
    }

    #[test]
    fn a_format_chart_summary_names_the_chart() {
        let op = EditOp::FormatChart {
            sheet: None,
            chart: ShapeRef::Name("Chart 1".into()),
            chart_type: None,
            title: None,
            x_title: None,
            y_title: None,
            legend: None,
            data_labels: None,
            style: None,
        };
        assert_eq!(
            summarize(std::slice::from_ref(&op), 0, &Snapshot::new()),
            "formatted chart “Chart 1”"
        );
        assert_eq!(op_name(&op), "formatted a chart");
        let pie = EditOp::CreateChart {
            sheet: None,
            source: "A1:B4".into(),
            chart_type: ChartType::Pie,
            title: None,
            anchor: None,
        };
        assert_eq!(summarize(&[pie], 0, &Snapshot::new()), "added a pie chart");
    }

    #[test]
    fn aggregates_map_to_excel_constants() {
        let function = |name: &str| Aggregate::parse(name).map(aggregate_function);
        assert_eq!(function("sum"), Ok(-4157));
        assert_eq!(function("AVG"), Ok(-4106));
        assert_eq!(function("count"), Ok(-4112));
        assert!(function("median").is_err(), "Excel pivot tables have no median");
    }

    #[test]
    fn rule_colours_are_excel_byte_order() {
        // Excel's Color is &HBBGGRR, so red ends up in the low byte.
        assert_eq!(
            RULE_FILL.bgr(),
            0x00CE_C7FF,
            "the highlight fill used by conditional formats"
        );
        assert_eq!(RULE_TEXT.bgr(), 0x0006_009C);
    }

    #[test]
    fn border_and_alignment_names_map_to_constants_or_are_refused() {
        let weight = |name: &str| BorderWeight::parse(name).map(border_weight);
        assert_eq!(weight("thin"), Ok(Some(2)));
        assert_eq!(weight(" Medium "), Ok(Some(-4138)));
        assert_eq!(
            weight("thick"),
            Ok(Some(4)),
            "xlThick, no longer “remove the borders”"
        );
        assert_eq!(weight("none"), Ok(None), "“none” means no border, not a weight");
        assert!(weight("thick-dashed").is_err(), "an unknown border is refused");
        let align = |name: &str| Alignment::parse(name).map(h_align_code);
        assert_eq!(align("center"), Ok(-4108));
        assert_eq!(align("centre"), Ok(-4108));
        assert_eq!(align("right"), Ok(-4152));
        assert_eq!(align("justify"), Ok(-4130));
        assert_eq!(align("distribute"), Ok(-4117));
        assert!(align("anything else").is_err(), "no silent fallback to left");
    }

    #[test]
    fn word_and_powerpoint_operations_are_refused_by_name() {
        let parse = |v: serde_json::Value| serde_json::from_value::<EditOp>(v).unwrap();
        assert_eq!(
            excel_lacks(&parse(serde_json::json!({ "op": "add_sheet", "name": "x" }))),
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

    #[test]
    fn a_failed_batch_says_what_its_rollback_did() {
        let clean = Snapshot::new();
        assert!(failure_note(&clean, None).contains("whole edit was undone"));
        let mut partial = Snapshot::new();
        partial
            .unrestorable
            .push("a new chart cannot be removed by an undo".into());
        assert_eq!(
            failure_note(&partial, None),
            "the edit was undone except: a new chart cannot be removed by an undo"
        );
        let broken = OfficeError::Com("busy".into());
        assert!(failure_note(&clean, Some(&broken)).contains("rolling the edit back failed"));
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
        assert_eq!(column_letters(1), "A");
        assert_eq!(column_letters(26), "Z");
        assert_eq!(column_letters(27), "AA");
        assert_eq!(column_letters(16_384), "XFD");
    }

    #[test]
    fn a_block_is_widened_to_the_shape_of_its_data() {
        assert_eq!(block_address("B3", 4, 3).expect("block"), "B3:D6");
        assert_eq!(block_address("A1", 1, 1).expect("one cell"), "A1:A1");
        assert_eq!(
            block_address("$Z$9", 2, 2).expect("absolute"),
            "Z9:AA10",
            "the $ signs are dropped"
        );
        assert!(block_address("nonsense", 1, 1).is_err());
        let off_the_end = block_address("A1048576", 5, 1);
        assert!(
            off_the_end.is_err(),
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
        assert_eq!(out.len(), 2);
        assert_eq!(out[0][0], Value::String("名称".into()));
        assert_eq!(out[0][1].as_f64(), Some(1.0), "numbers are written as doubles");
        assert_eq!(out[1][0], Value::Bool(true));
        assert_eq!(out[1][1], Value::Null, "null clears the cell");
        // A value with no cell equivalent lands as text instead of failing the whole write.
        let odd = normalize_values(&[vec![serde_json::json!({"a": 1})]]).expect("payload");
        assert_eq!(odd[0][0], Value::String("{\"a\":1}".into()));
        assert!(
            normalize_values(&[]).is_err(),
            "an empty write is a caller mistake"
        );
        assert!(
            normalize_values(&[vec![], vec![]]).is_err(),
            "rows with no cells write nothing"
        );
    }

    #[test]
    fn only_text_counts_towards_the_character_counter() {
        let payload = normalize_values(&[vec![Value::String("四个字符".into()), Value::from(12_345)]])
            .expect("payload");
        assert_eq!(values_chars(&payload), 4, "the number contributes nothing");
        assert_eq!(values_chars(&Value::Null), 0);
    }

    #[test]
    fn cell_values_render_as_the_text_a_typed_write_extends() {
        assert_eq!(cell_text(&Value::Null), "");
        assert_eq!(cell_text(&Value::String("甲".into())), "甲");
        assert_eq!(cell_text(&Value::Bool(true)), "TRUE", "Excel's own spelling");
        assert_eq!(cell_text(&Value::from(3)), "3");
    }

    #[test]
    fn conditional_rules_split_into_comparisons_and_formulas() {
        assert_eq!(
            parse_condition(">100"),
            Some(Condition {
                operator: Some(5),
                formula: "100".into()
            })
        );
        assert_eq!(
            parse_condition(">= 0.5"),
            Some(Condition {
                operator: Some(7),
                formula: "0.5".into()
            })
        );
        assert_eq!(
            parse_condition("<=0"),
            Some(Condition {
                operator: Some(8),
                formula: "0".into()
            })
        );
        assert_eq!(
            parse_condition("<>0"),
            Some(Condition {
                operator: Some(4),
                formula: "0".into()
            })
        );
        assert_eq!(
            parse_condition("=失败"),
            Some(Condition {
                operator: Some(3),
                formula: "失败".into()
            })
        );
        // A leading `=` followed by operators is a formula rule, not an equality test.
        assert_eq!(
            parse_condition("=AND($B2>0,$C2<1)"),
            Some(Condition {
                operator: None,
                formula: "=AND($B2>0,$C2<1)".into()
            })
        );
        assert_eq!(
            parse_condition("top 10"),
            None,
            "an unstated rule must reach the user as an error"
        );
        assert_eq!(
            parse_condition(">"),
            None,
            "an operator with nothing to compare against"
        );
        assert_eq!(parse_condition("   "), None);
    }

    #[test]
    fn replace_first_touches_only_the_first_match() {
        assert_eq!(replace_first("a-b-a", "a", "X", true), "X-b-a");
        assert_eq!(
            replace_first("AB ab", "ab", "X", true),
            "AB X",
            "case-sensitive skips the first"
        );
        assert_eq!(
            replace_first("AB ab", "ab", "X", false),
            "X ab",
            "case-insensitive takes the first"
        );
        assert_eq!(
            replace_first("一二三", "二", "×", false),
            "一×三",
            "multi-byte offsets stay aligned"
        );
        assert_eq!(
            replace_first("abc", "z", "X", true),
            "abc",
            "no match leaves the text alone"
        );
        assert_eq!(
            replace_first("abc", "", "X", true),
            "abc",
            "an empty needle matches nothing"
        );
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
        assert!(matches!(e, OfficeError::InvalidArgument(_)), "got {e:?}");
        assert!(
            e.to_string().contains("Q!!1"),
            "the message must quote the address: {e}"
        );
    }

    #[test]
    fn a_snapshot_survives_a_round_trip_through_bytes() {
        let mut shot = Snapshot::new();
        shot.ranges.push(RangeShot {
            sheet: "数据".into(),
            address: "$A$1:$B$2".into(),
            formula: serde_json::json!([["=SUM(C1:C9)", 2], ["甲", null]]),
            number_format: Some(Value::String("0.00".into())),
        });
        shot.unrestorable
            .push("a new chart cannot be removed by an undo".into());

        let bytes = serde_json::to_vec(&shot).expect("serialise");
        let back: Snapshot = serde_json::from_slice(&bytes).expect("parse");
        assert_eq!(back, shot, "undo depends on this being byte-exact");
        assert_eq!(back.version, SNAPSHOT_VERSION);
        assert_eq!(
            back.ranges[0].formula[0][0],
            Value::String("=SUM(C1:C9)".into()),
            "formulas, not values"
        );

        // Garbage must be reported, never silently treated as "nothing to restore".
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
        dirty
            .unrestorable
            .push("the deleted sheet cannot be brought back".into());
        assert_eq!(
            summarize(&[drop_sheet], 0, &dirty),
            "deleted the sheet “旧表” (cannot be fully undone)"
        );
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
    }

    #[test]
    fn word_only_operations_are_refused_by_name() {
        let op = EditOp::InsertToc {
            target: Target::Document,
            levels: 3,
            title: None,
            leader: None,
            figures: None,
        };
        assert_eq!(
            op_name(&op),
            "changed the workbook",
            "no Excel verb fits a table of contents"
        );
    }
}
