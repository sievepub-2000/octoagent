//! Excel data work (S2): tables, pivot tables (several value fields, each with its own summary
//! and "show as", report filters, grouping by dates or steps, calculated fields, a pivot chart),
//! descriptive statistics as live formulas, data validation, names, conditional formats (rules,
//! colour scales, data bars, icon sets, top-N, duplicates …) and frozen panes — plus what
//! `ReadQuery::Sheets` lists of them.
//!
//! Conditional-format formulas are written for the range's first cell. Microsoft's reference says
//! `FormatConditions.Add` reads them relative to the *active cell*; Excel 2021 reads them relative
//! to the range's first cell (measured). Which one this Excel does is asked with a throw-away rule
//! first (`frame_is_first_cell`); when it is the active cell, the formula is rewritten with
//! `Application.ConvertFormula` (A1 → R1C1 relative to the first cell → A1 relative to the active
//! cell) — either way without moving the user's selection. Freezing panes uses `Window.SplitRow` /
//! `SplitColumn` for the same reason (no `Range.Select`).

use oa_office::{
    Aggregate, AlertStyle, ChangeAction, CompareOp, ConditionKind, EditOp, GroupBy, IconSet, OfficeError,
    PivotValue, ShowAs, ValidationKind, excelkit,
};
use serde_json::{Value, json};

use crate::dispatch::{Arg, Dispatch};
use crate::excel_edit::{
    AlertsOff, Created, Entry, Outcome, Snapshot, address_of, block_address, capture, cell_text, parse_a1,
    range_in, sheet_of, where_of,
};
use crate::session::Session;

/// `XlListObjectSourceType.xlSrcRange`.
const XL_SRC_RANGE: i32 = 1;
/// `XlYesNoGuess.xlYes`.
const XL_YES: i32 = 1;
/// The fill and text colour Excel's own "highlight cells" rules use (light red, dark red).
const RULE_FILL: oa_office::Color = oa_office::Color::from_rgb(0xFF, 0xC7, 0xCE);
const RULE_TEXT: oa_office::Color = oa_office::Color::from_rgb(0x9C, 0x00, 0x06);
/// `XlPattern.xlSolid`.
const XL_SOLID: i32 = 1;
/// `XlFormatConditionType`.
const XL_CELL_VALUE: i32 = 1;
const XL_EXPRESSION: i32 = 2;
const XL_TEXT_STRING: i32 = 9;
const XL_BLANKS_CONDITION: i32 = 10;
/// `XlContainsOperator.xlContains`.
const XL_CONTAINS: i32 = 0;
/// `XlReferenceStyle`.
const XL_A1: i32 = 1;
const XL_R1C1: i32 = -4150;
/// `XlPivotTableSourceType.xlDatabase`.
const XL_DATABASE: i32 = 1;
/// `XlPivotTableVersionList.xlPivotTableVersion15` (Excel 2013): every feature used here.
const XL_PIVOT_VERSION: i32 = 5;
/// `XlPivotFieldOrientation`.
const XL_ROW_FIELD: i32 = 1;
const XL_COLUMN_FIELD: i32 = 2;
const XL_PAGE_FIELD: i32 = 3;
/// `XlApplicationInternational.xlListSeparator`.
const XL_LIST_SEPARATOR: i32 = 5;
/// `XlCellType.xlCellTypeAllValidation`.
const XL_CELL_TYPE_ALL_VALIDATION: i32 = -4174;
/// `XlCellType.xlCellTypeConstants` / `xlCellTypeFormulas`.
const XL_CELL_TYPE_CONSTANTS: i32 = 2;
const XL_CELL_TYPE_FORMULAS: i32 = -4123;
/// Where a pivot table starts on its sheet by default: row 3 leaves the report-filter area above
/// it, which is where Excel puts filters and where it would otherwise refuse to build the table.
const PIVOT_ANCHOR: &str = "A3";
/// Most validations / conditional formats a sheets read lists per sheet.
const READ_ITEMS: i64 = 50;
/// Most cells of one column a sheets read looks at one by one to tell validations apart.
const READ_SPLIT_CELLS: i64 = 500;

/// `create_table`: `ListObjects.Add(xlSrcRange, Range, , xlYes)` — a real Excel table.
pub(crate) fn create_table(
    s: &Session,
    sheet: Option<&str>,
    address: &str,
    name: Option<&str>,
    style: Option<&str>,
    shots: &mut Snapshot,
) -> Result<Outcome, OfficeError> {
    let worksheet = sheet_of(s, sheet)?;
    let range = range_in(&worksheet, address)?;
    // A table's headers are unique, non-empty text: Excel rewrites a blank header to “列1”, a
    // repeated one to “金额2” and a number to its text. Journalled before the table entry, the
    // header row comes back after the undo has turned the table into a plain range again.
    if let Ok(header) = range
        .obj("Rows")
        .and_then(|r| r.call("Item", &[Arg::I32(1)]))
        .and_then(|o| o.object("Item"))
    {
        capture(shots, &header, "creating a table");
    } else {
        shots.note("creating a table: Excel would not name the header row, so headers it rewrites stay");
    }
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
    let sheet_name = worksheet.string("Name")?;
    let mut table_name = table.string("Name")?;
    shots.created(Created::Table {
        sheet: sheet_name.clone(),
        name: table_name.clone(),
    });
    if let Some(name) = name {
        table.put("Name", Arg::Str(name)).map_err(|_| {
            OfficeError::InvalidArgument(format!(
                "“{name}” cannot be a table name (no spaces, must not look like a cell reference, and must be free)"
            ))
        })?;
        shots.forget_table(&table_name);
        table_name = name.to_owned();
        shots.created(Created::Table {
            sheet: sheet_name.clone(),
            name: table_name.clone(),
        });
    }
    let mut warnings = Vec::new();
    if let Some(style) = style
        && table.put("TableStyle", Arg::Str(style)).is_err()
    {
        // The table is there and usable with the workbook default: worth a word, not a failure.
        warnings.push(format!(
            "there is no table style “{style}”; the default style was kept"
        ));
    }
    Ok(Outcome::at(where_of(sheet, address))
        .with(
            ChangeAction::Created,
            json!({ "sheet": sheet_name, "table": table_name }),
            None,
        )
        .warn(warnings))
}

// ---------------------------------------------------------------------------
// Pivot tables
// ---------------------------------------------------------------------------

/// `XlConsolidationFunction` of an aggregate.
pub(crate) fn aggregate_function(aggregate: Aggregate) -> i32 {
    match aggregate {
        Aggregate::Sum => -4157,
        Aggregate::Count => -4112,
        Aggregate::Average => -4106,
        Aggregate::Max => -4136,
        Aggregate::Min => -4139,
        Aggregate::CountNums => -4113,
        Aggregate::Stdev => -4155,
        Aggregate::StdevP => -4156,
        Aggregate::Var => -4164,
        Aggregate::VarP => -4165,
        Aggregate::Product => -4149,
    }
}

/// `XlPivotFieldCalculation` of a "show as".
pub(crate) fn show_as_code(show: ShowAs) -> i32 {
    match show {
        ShowAs::Normal => -4143,
        ShowAs::PercentOfTotal => 8,
        ShowAs::PercentOfRow => 6,
        ShowAs::PercentOfColumn => 7,
        ShowAs::RunningTotal => 5,
        ShowAs::RankAsc => 14,
        ShowAs::RankDesc => 15,
        ShowAs::Index => 9,
    }
}

/// The seven `Periods` flags of `Range.Group` (seconds, minutes, hours, days, months, quarters,
/// years) for date parts.
fn periods(by: &[GroupBy]) -> Vec<Value> {
    let mut flags = vec![false; 7];
    for b in by {
        let i = match b {
            GroupBy::Days => 3,
            GroupBy::Months => 4,
            GroupBy::Quarters => 5,
            GroupBy::Years => 6,
        };
        flags[i] = true;
    }
    flags.into_iter().map(Value::Bool).collect()
}

/// The header names of a block's first row.
fn headers(block: &Dispatch) -> Result<Vec<String>, OfficeError> {
    let first = block.obj("Rows")?.call("Item", &[Arg::I32(1)])?.object("Item")?;
    Ok(match first.val("Value2")? {
        Value::Array(rows) => rows
            .first()
            .and_then(Value::as_array)
            .map(|r| r.iter().map(cell_text).collect())
            .unwrap_or_default(),
        scalar => vec![cell_text(&scalar)],
    })
}

/// A range named with or without its sheet (`数据!A1:D200`), else on `default`.
fn reference(s: &Session, default: Option<&str>, reference: &str) -> Result<Dispatch, OfficeError> {
    let (sheet, address) = excelkit::split_sheet(reference);
    let worksheet = sheet_of(s, sheet.as_deref().or(default))?;
    range_in(&worksheet, address)
}

/// `Application.Intersect(a, b)`; `None` when they do not overlap (Excel answers `Nothing`).
pub(crate) fn intersect(s: &Session, a: &Dispatch, b: &Dispatch) -> Option<Dispatch> {
    s.application
        .call("Intersect", &[Arg::Obj(a), Arg::Obj(b)])
        .and_then(|o| o.object("Intersect"))
        .ok()
}

/// The filled cells (constants and formulas) a table growing from `corner` could cover — right
/// of it and below it, plus the rows above it its report filters take — with the block holding
/// them; `None` when that part of the sheet is empty.
fn occupied_from(
    s: &Session,
    sheet: &Dispatch,
    corner: &Dispatch,
    filters: usize,
) -> Option<(Dispatch, Dispatch)> {
    let used = sheet.obj("UsedRange").ok()?;
    let last_row = used.int("Row").ok()? + used.obj("Rows").ok()?.int("Count").ok()? - 1;
    let last_col = used.int("Column").ok()? + used.obj("Columns").ok()?.int("Count").ok()? - 1;
    let col = corner.int("Column").ok()?;
    // Report filters sit above the table, one row each plus a blank one.
    let reach_up = if filters == 0 {
        0
    } else {
        i64::try_from(filters).unwrap_or(0) + 1
    };
    let row = (corner.int("Row").ok()? - reach_up).max(1);
    if last_row < row || last_col < col {
        return None;
    }
    let cell = |r: i64, c: i64| -> Option<Dispatch> {
        sheet
            .get(
                "Cells",
                &[Arg::I32(i32::try_from(r).ok()?), Arg::I32(i32::try_from(c).ok()?)],
            )
            .ok()?
            .object("Cells")
            .ok()
    };
    let (top_left, bottom_right) = (cell(row, col)?, cell(last_row, last_col)?);
    let region = sheet
        .get("Range", &[Arg::Obj(&top_left), Arg::Obj(&bottom_right)])
        .ok()?
        .object("Range")
        .ok()?;
    if region.int("Count").ok()? == 1 {
        // `SpecialCells` of one cell searches the whole sheet: look at the cell itself.
        let empty = region.val("Formula").map_or(true, |v| cell_text(&v).is_empty());
        return (!empty).then(|| (region.clone(), region));
    }
    let special = |kind: i32| -> Option<Dispatch> {
        region
            .call("SpecialCells", &[Arg::I32(kind)])
            .and_then(|o| o.object("SpecialCells"))
            .ok() // raises when there is no such cell
    };
    let filled = match (special(XL_CELL_TYPE_CONSTANTS), special(XL_CELL_TYPE_FORMULAS)) {
        (Some(a), Some(b)) => s
            .application
            .call("Union", &[Arg::Obj(&a), Arg::Obj(&b)])
            .and_then(|o| o.object("Union"))
            .unwrap_or(a),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => return None,
    };
    Some((region, filled))
}

/// `create_pivot`.
#[allow(clippy::too_many_lines)] // one block per CreatePivot field
pub(crate) fn create_pivot(s: &Session, op: &EditOp, shots: &mut Snapshot) -> Result<Outcome, OfficeError> {
    let EditOp::CreatePivot {
        source_sheet,
        source,
        dest_sheet,
        rows,
        columns,
        values,
        aggregate,
        filters,
        dest_cell,
        name,
        group,
        calculated,
        chart,
    } = op
    else {
        return Err(OfficeError::InvalidArgument("not create_pivot".into()));
    };
    let source_range = reference(s, source_sheet.as_deref(), source)?;
    let header = headers(&source_range)?;
    let calc_names: Vec<&str> = calculated.iter().map(|c| c.name.as_str()).collect();
    let mut missing: Vec<&str> = Vec::new();
    for f in rows
        .iter()
        .chain(columns)
        .chain(filters)
        .map(String::as_str)
        .chain(values.iter().map(PivotValue::field))
    {
        if !header.iter().any(|h| h == f) && !calc_names.contains(&f) && !missing.contains(&f) {
            missing.push(f);
        }
    }
    if !missing.is_empty() {
        return Err(OfficeError::InvalidArgument(format!(
            "the source's first row has no column {}; its columns: {}",
            missing
                .iter()
                .map(|m| format!("“{m}”"))
                .collect::<Vec<_>>()
                .join(", "),
            header.join(", ")
        )));
    }
    // The destination sheet must already exist; creating it here would hide a typo in the name
    // behind a stray empty sheet.
    let dest_ws = sheet_of(s, Some(dest_sheet)).map_err(|e| e.with_note("add it with add_sheet first"))?;
    let dest_name = dest_ws.string("Name")?;
    if let Some(n) = name
        && dest_ws.call("PivotTables", &[Arg::Str(n)]).is_ok()
    {
        return Err(OfficeError::InvalidArgument(format!(
            "there is a pivot table called “{n}” on {dest_name} already"
        )));
    }
    let destination = range_in(&dest_ws, dest_cell.as_deref().unwrap_or(PIVOT_ANCHOR))?;
    // A table that grows over filled cells makes Excel ask "There's already data in … replace
    // it?" — a question nobody can answer in a hidden instance. With alerts off it replaces
    // silently instead; the cells it could cover are journalled first, and a table that did
    // cover any is refused below (the rollback clears it and puts the cells back).
    let occupied = occupied_from(s, &dest_ws, &destination, filters.len());
    let before = shots.mark();
    if let Some((region, _)) = &occupied {
        capture(shots, region, "creating a pivot table");
    }
    let captured = shots.mark();
    let _alerts = AlertsOff::new(&s.application);
    // `PivotCaches.Create(SourceType, SourceData, Version)`; WPS knows only the older `Add`.
    let caches = s.document.obj("PivotCaches")?;
    let cache = caches
        .call(
            "Create",
            &[
                Arg::I32(XL_DATABASE),
                Arg::Obj(&source_range),
                Arg::I32(XL_PIVOT_VERSION),
            ],
        )
        .or_else(|_| caches.call("Create", &[Arg::I32(XL_DATABASE), Arg::Obj(&source_range)]))
        .or_else(|_| caches.call("Add", &[Arg::I32(XL_DATABASE), Arg::Obj(&source_range)]))?
        .object("Create")?;
    let pivot = cache
        .call(
            "CreatePivotTable",
            &[
                Arg::Obj(&destination),
                name.as_deref().map_or(Arg::Missing, Arg::Str),
                Arg::Missing,
                Arg::I32(XL_PIVOT_VERSION),
            ],
        )
        .or_else(|_| {
            cache.call(
                "CreatePivotTable",
                &[
                    Arg::Obj(&destination),
                    name.as_deref().map_or(Arg::Missing, Arg::Str),
                ],
            )
        })
        .map_err(|e| {
            e.with_note("the destination must leave room for the table and not overlap another one")
        })?
        .object("CreatePivotTable")?;
    let pivot_name = pivot.string("Name")?;
    shots.created(Created::Pivot {
        sheet: dest_name.clone(),
        name: pivot_name.clone(),
    });
    for c in calculated {
        pivot
            .call("CalculatedFields", &[])?
            .object("CalculatedFields")?
            .call("Add", &[Arg::Str(&c.name), Arg::Str(&c.formula)])
            .map_err(|e| e.with_note(&format!("calculated field “{}” = {}", c.name, c.formula)))?;
    }
    for (position, field) in rows.iter().enumerate() {
        place_field(&pivot, field, XL_ROW_FIELD, position + 1)?;
    }
    for (position, field) in columns.iter().enumerate() {
        place_field(&pivot, field, XL_COLUMN_FIELD, position + 1)?;
    }
    for (position, field) in filters.iter().enumerate() {
        place_field(&pivot, field, XL_PAGE_FIELD, position + 1)?;
    }
    for g in group {
        let cell = pivot_field(&pivot, &g.field)?
            .obj("DataRange")?
            .call("Cells", &[Arg::I32(1)])?
            .object("Cells")?;
        let grouped = if g.by.is_empty() {
            cell.call(
                "Group",
                &[Arg::Bool(true), Arg::Bool(true), Arg::F64(g.step.unwrap_or(1.0))],
            )
        } else {
            let flags = periods(&g.by);
            cell.call(
                "Group",
                &[
                    Arg::Bool(true),
                    Arg::Bool(true),
                    Arg::Missing,
                    Arg::Array1(&flags),
                ],
            )
        };
        grouped.map_err(|e| {
            e.with_note(&format!(
                "“{}” could not be grouped: dates group by days/months/quarters/years, numbers by step; the column must hold only dates or only numbers",
                g.field
            ))
        })?;
    }
    let base = rows.first().or(columns.first());
    for v in values {
        let (field, agg, caption, number_format, show_as) = match v {
            PivotValue::Field(f) => (f.as_str(), *aggregate, None, None, None),
            PivotValue::Spec(spec) => (
                spec.field.as_str(),
                spec.aggregate.unwrap_or(*aggregate),
                spec.caption.as_deref(),
                spec.number_format.as_deref(),
                spec.show_as,
            ),
        };
        let source_field = pivot_field(&pivot, field)?;
        // `AddDataField(Field, Caption, Function)`: without a caption Excel names it "求和项:金额"
        // in the user's own language.
        let data = pivot
            .call(
                "AddDataField",
                &[
                    Arg::Obj(&source_field),
                    caption.map_or(Arg::Missing, Arg::Str),
                    Arg::I32(aggregate_function(agg)),
                ],
            )
            .map_err(|e| {
                e.with_note("a caption must differ from every column name and from the other value fields")
            })?
            .object("AddDataField")?;
        if let Some(f) = number_format {
            data.put("NumberFormat", Arg::Str(f))?;
        }
        if let Some(show) = show_as {
            if matches!(show, ShowAs::RunningTotal | ShowAs::RankAsc | ShowAs::RankDesc) {
                let Some(base) = base else {
                    return Err(OfficeError::InvalidArgument(format!(
                        "show_as {show} counts along a row or column field; give rows"
                    )));
                };
                data.put("Calculation", Arg::I32(show_as_code(show)))?;
                data.put("BaseField", Arg::Str(base))?;
            } else {
                data.put("Calculation", Arg::I32(show_as_code(show)))?;
            }
        }
    }
    if let Some((_, filled)) = &occupied
        && let Ok(area) = pivot.obj("TableRange2")
        && let Some(overlap) = intersect(s, &area, filled)
    {
        let size = format!(
            "{} rows × {} columns",
            area.obj("Rows").and_then(|r| r.int("Count")).unwrap_or(0),
            area.obj("Columns").and_then(|c| c.int("Count")).unwrap_or(0)
        );
        return Err(OfficeError::InvalidArgument(format!(
            "the pivot table ({size} from {}) would cover cells on {dest_name} that hold data ({}); give dest_cell a free spot or another sheet",
            address_of(&destination).unwrap_or_default().replace('$', ""),
            address_of(&overlap).unwrap_or_default().replace('$', "")
        )));
    }
    // Nothing filled was covered: the cells journalled in case it was are not the undo's to
    // write back (another pivot table among them would make that write fail).
    shots.unjournal(before, captured);
    let mut outcome = Outcome::at(format!("pivot table “{pivot_name}” on {dest_name}")).with(
        ChangeAction::Created,
        json!({ "sheet": dest_name, "pivot": pivot_name }),
        Some(format!("{} value fields", values.len())),
    );
    if let Some(t) = chart {
        let code = crate::excel_chart::chart_type_code(*t)
            .ok_or_else(|| OfficeError::InvalidArgument("a pivot chart has one chart type".into()))?;
        let area = pivot.obj("TableRange2")?;
        let left =
            area.val("Left")?.as_f64().unwrap_or(0.0) + area.val("Width")?.as_f64().unwrap_or(0.0) + 18.0;
        let top = area.val("Top")?.as_f64().unwrap_or(0.0);
        let shape = dest_ws
            .obj("Shapes")?
            .call(
                "AddChart2",
                &[
                    Arg::I32(-1),
                    Arg::I32(code),
                    Arg::F64(left),
                    Arg::F64(top),
                    Arg::F64(360.0),
                    Arg::F64(216.0),
                ],
            )?
            .object("AddChart2")?;
        // Journalled as soon as it exists, so a failing step below still takes it away.
        let chart_name = shape.string("Name")?;
        shots.created(Created::Chart {
            sheet: dest_name.clone(),
            name: chart_name.clone(),
        });
        let chart_obj = shape.obj("Chart")?;
        chart_obj.call("SetSourceData", &[Arg::Obj(&pivot.obj("TableRange1")?)])?;
        outcome = outcome.with(
            ChangeAction::Created,
            json!({ "sheet": dest_name, "chart": chart_name }),
            Some(format!("pivot chart ({t})")),
        );
    }
    Ok(outcome)
}

fn pivot_field(pivot: &Dispatch, name: &str) -> Result<Dispatch, OfficeError> {
    let missing = || OfficeError::InvalidArgument(format!("the pivot table has no field called “{name}”"));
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

// ---------------------------------------------------------------------------
// Statistics
// ---------------------------------------------------------------------------

/// `statistics`: a block of live formulas (COUNT, AVERAGE, MEDIAN, STDEV.S, QUARTILE.INC,
/// PERCENTILE.INC, COUNTIFS bins …) over each column of the source.
pub(crate) fn statistics(s: &Session, op: &EditOp, shots: &mut Snapshot) -> Result<Outcome, OfficeError> {
    let EditOp::Statistics {
        sheet,
        source,
        dest,
        dest_sheet,
        has_header,
        measures,
        percentiles,
        bins,
        english,
    } = op
    else {
        return Err(OfficeError::InvalidArgument("not statistics".into()));
    };
    let block = reference(s, sheet.as_deref(), source)?;
    let source_sheet = crate::excel_edit::sheet_name_of(&block).unwrap_or_default();
    let rows = block.obj("Rows")?.int("Count")?;
    let cols = block.obj("Columns")?.int("Count")?;
    if *has_header && rows < 2 {
        return Err(OfficeError::InvalidArgument(format!(
            "{source} has a header row and no data under it"
        )));
    }
    let top = u32::try_from(block.int("Row")?).unwrap_or(1);
    let left = u32::try_from(block.int("Column")?).unwrap_or(1);
    let names = if *has_header { headers(&block)? } else { Vec::new() };
    let first_data = top + u32::from(*has_header);
    let last = top + u32::try_from(rows).unwrap_or(1) - 1;
    let columns: Vec<excelkit::StatColumn> = (0..u32::try_from(cols).unwrap_or(1))
        .map(|i| {
            let letters = excelkit::column_letters(left + i);
            let address = format!("${letters}${first_data}:${letters}${last}");
            let label = names
                .get(usize::try_from(i).unwrap_or(0))
                .filter(|n| !n.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("{letters}{first_data}:{letters}{last}"));
            excelkit::StatColumn {
                label,
                reference: excelkit::sheet_ref(&source_sheet, &address),
            }
        })
        .collect();
    let dest_ws = sheet_of(s, dest_sheet.as_deref().or(sheet.as_deref()))?;
    let (dcol, drow) = parse_a1(dest)
        .ok_or_else(|| OfficeError::InvalidArgument(format!("dest “{dest}” is not a cell like F1")))?;
    let values = excelkit::stats_block(&columns, measures, percentiles, bins, *english, dcol, drow);
    let width = values.iter().map(Vec::len).max().unwrap_or(1);
    let address = block_address(dest, values.len(), width)?;
    let target = range_in(&dest_ws, &address)?;
    capture(shots, &target, "writing statistics");
    let payload = Value::Array(values.into_iter().map(Value::Array).collect());
    target.put("Formula", Arg::Json(&payload))?;
    let dest_name = dest_ws.string("Name")?;
    Ok(Outcome::at(where_of(Some(&dest_name), &address)).with(
        ChangeAction::Modified,
        json!({ "sheet": dest_name, "range": address }),
        Some(format!("{} columns", columns.len())),
    ))
}

// ---------------------------------------------------------------------------
// Validation and names
// ---------------------------------------------------------------------------

pub(crate) fn validation_type(kind: ValidationKind) -> i32 {
    match kind {
        ValidationKind::Any => 0,
        ValidationKind::Whole => 1,
        ValidationKind::Decimal => 2,
        ValidationKind::List => 3,
        ValidationKind::Date => 4,
        ValidationKind::Time => 5,
        ValidationKind::TextLength => 6,
        ValidationKind::Custom => 7,
    }
}

fn validation_kind_name(code: i64) -> &'static str {
    match code {
        1 => "whole",
        2 => "decimal",
        3 => "list",
        4 => "date",
        5 => "time",
        6 => "text_length",
        7 => "custom",
        _ => "any",
    }
}

/// `XlFormatConditionOperator` (also the operator of a validation).
fn compare_code(op: CompareOp) -> i32 {
    match op {
        CompareOp::Between => 1,
        CompareOp::NotBetween => 2,
        CompareOp::Equal => 3,
        CompareOp::NotEqual => 4,
        CompareOp::Greater => 5,
        CompareOp::Less => 6,
        CompareOp::GreaterEqual => 7,
        CompareOp::LessEqual => 8,
    }
}

fn alert_code(a: AlertStyle) -> i32 {
    match a {
        AlertStyle::Stop => 1,
        AlertStyle::Warning => 2,
        AlertStyle::Information => 3,
    }
}

/// `data_validation`: `Range.Validation.Delete` then `.Add(Type, AlertStyle, Operator, Formula1,
/// Formula2)` and the messages.
pub(crate) fn data_validation(
    s: &Session,
    op: &EditOp,
    shots: &mut Snapshot,
) -> Result<Outcome, OfficeError> {
    let EditOp::DataValidation {
        sheet,
        address,
        kind,
        operator,
        values,
        formula1,
        formula2,
        input_title,
        input_message,
        error_title,
        error_message,
        alert,
        allow_blank,
    } = op
    else {
        return Err(OfficeError::InvalidArgument("not data_validation".into()));
    };
    let worksheet = sheet_of(s, sheet.as_deref())?;
    let range = range_in(&worksheet, address)?;
    let validation = range.obj("Validation")?;
    // Whether any of the cells has a validation already. `Validation.Type` cannot tell: it raises
    // both on cells without one and on a range only partly validated (or mixing validations), so
    // the sheet's validated cells are intersected with the range instead.
    let had = worksheet
        .obj("Cells")
        .and_then(|c| c.call("SpecialCells", &[Arg::I32(XL_CELL_TYPE_ALL_VALIDATION)]))
        .and_then(|o| o.object("SpecialCells"))
        .ok() // raises when the sheet has no validation at all
        .and_then(|validated| intersect(s, &validated, &range))
        .is_some();
    let sheet_name = worksheet.string("Name")?;
    if had {
        shots.note(format!(
            "the validation {address} had before (on some or all of its cells) is not put back by an undo"
        ));
    } else if *kind != ValidationKind::Any {
        shots.created(Created::Validation {
            sheet: sheet_name.clone(),
            address: address_of(&range).unwrap_or_else(|| address.clone()),
        });
    }
    validation.call("Delete", &[])?;
    if *kind == ValidationKind::Any {
        return Ok(Outcome::at(where_of(sheet.as_deref(), address)));
    }
    let first = match (kind, values.is_empty()) {
        (ValidationKind::List, false) => {
            // The list separator is the system's (a comma here, a semicolon in much of Europe).
            let sep = s
                .application
                .get("International", &[Arg::I32(XL_LIST_SEPARATOR)])
                .ok()
                .and_then(|o| o.value().as_str().map(str::to_owned))
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| ",".into());
            values.join(&sep)
        }
        _ => formula1.clone().unwrap_or_default(),
    };
    let operator_arg = match kind {
        ValidationKind::List | ValidationKind::Custom => Arg::Missing,
        _ => Arg::I32(compare_code(operator.unwrap_or(CompareOp::Between))),
    };
    validation
        .call(
            "Add",
            &[
                Arg::I32(validation_type(*kind)),
                Arg::I32(alert_code(alert.unwrap_or(AlertStyle::Stop))),
                operator_arg,
                Arg::Str(&first),
                formula2.as_deref().map_or(Arg::Missing, Arg::Str),
            ],
        )
        .map_err(|e| {
            e.with_note(
                "formula1 / formula2: numbers, a range (=$H$2:$H$9), dates as =DATE(2026,1,1), or a formula",
            )
        })?;
    let _ = validation.put("IgnoreBlank", Arg::Bool(allow_blank.unwrap_or(true)));
    if *kind == ValidationKind::List {
        let _ = validation.put("InCellDropdown", Arg::Bool(true));
    }
    for (value, member) in [
        (input_title, "InputTitle"),
        (input_message, "InputMessage"),
        (error_title, "ErrorTitle"),
        (error_message, "ErrorMessage"),
    ] {
        if let Some(v) = value {
            validation.put(member, Arg::Str(v))?;
        }
    }
    if input_message.is_some() || input_title.is_some() {
        validation.put("ShowInput", Arg::Bool(true))?;
    }
    validation.put("ShowError", Arg::Bool(true))?;
    Ok(Outcome::at(where_of(sheet.as_deref(), address)).with(
        ChangeAction::Modified,
        json!({ "sheet": sheet_name, "range": address }),
        Some(format!("validation {kind}")),
    ))
}

/// What `refers_to` becomes: a formula as given, or an absolute address on its sheet.
fn refers_formula(s: &Session, refers_to: &str, sheet: Option<&str>) -> Result<String, OfficeError> {
    let r = refers_to.trim();
    if r.starts_with('=') {
        return Ok(r.to_owned());
    }
    let (named, address) = excelkit::split_sheet(r);
    let worksheet = sheet_of(s, named.as_deref().or(sheet))?;
    let abs = excelkit::absolute(address).ok_or_else(|| {
        OfficeError::InvalidArgument(format!(
            "refers_to “{refers_to}”: give an address such as B2:B101 (or 数据!B2:B101) or a formula starting with “=”"
        ))
    })?;
    Ok(format!(
        "={}",
        excelkit::sheet_ref(&worksheet.string("Name")?, &abs)
    ))
}

/// The workbook's names (`Workbook.Names(i).Name`).
fn name_list(s: &Session) -> Vec<String> {
    let Ok(names) = s.document.obj("Names") else {
        return Vec::new();
    };
    (1..=names.int("Count").unwrap_or(0))
        .filter_map(|i| {
            names
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                .ok()?
                .object("Item")
                .ok()?
                .string("Name")
                .ok()
        })
        .collect()
}

fn find_name(s: &Session, name: &str) -> Option<Dispatch> {
    s.document
        .obj("Names")
        .ok()?
        .call("Item", &[Arg::Str(name)])
        .ok()?
        .object("Item")
        .ok()
}

/// `define_name`: `Workbook.Names.Add(Name, RefersTo)`; a name that exists is redefined.
pub(crate) fn define_name(
    s: &Session,
    name: &str,
    refers_to: &str,
    sheet: Option<&str>,
    shots: &mut Snapshot,
) -> Result<Outcome, OfficeError> {
    let formula = refers_formula(s, refers_to, sheet)?;
    let before = find_name(s, name).and_then(|n| n.string("RefersTo").ok());
    s.document
        .obj("Names")?
        .call("Add", &[Arg::Str(name), Arg::Str(&formula)])
        .map_err(|e| e.with_note(&format!("“{name}” as a name for {formula}")))?;
    let action = if before.is_some() {
        ChangeAction::Modified
    } else {
        ChangeAction::Created
    };
    shots.push(Entry::Name {
        name: name.to_owned(),
        refers_to: before,
    });
    Ok(Outcome::at(format!("name “{name}”")).with(action, json!({ "name": name }), Some(formula)))
}

/// `delete_name`.
pub(crate) fn delete_name(s: &Session, name: &str, shots: &mut Snapshot) -> Result<Outcome, OfficeError> {
    let Some(found) = find_name(s, name) else {
        let names = name_list(s);
        return Err(OfficeError::InvalidArgument(format!(
            "there is no name “{name}”; the names: {}",
            if names.is_empty() {
                "(none)".to_owned()
            } else {
                names.join(", ")
            }
        )));
    };
    let before = found.string("RefersTo").ok();
    found.call("Delete", &[])?;
    shots.push(Entry::Name {
        name: name.to_owned(),
        refers_to: before,
    });
    Ok(Outcome::at(format!("name “{name}”")).with(ChangeAction::Deleted, json!({ "name": name }), None))
}

/// Undo of a name change: define it as it was, or delete it when the batch created it.
pub(crate) fn restore_name(s: &Session, name: &str, refers_to: Option<&str>) -> Result<(), OfficeError> {
    match refers_to {
        Some(r) => s
            .document
            .obj("Names")?
            .call("Add", &[Arg::Str(name), Arg::Str(r)])
            .map(drop),
        None => match find_name(s, name) {
            Some(n) => n.call("Delete", &[]).map(drop),
            None => Ok(()),
        },
    }
}

// ---------------------------------------------------------------------------
// Conditional formats
// ---------------------------------------------------------------------------

/// A parsed conditional-format rule: a cell-value comparison, or a formula.
#[derive(Debug, PartialEq)]
pub(crate) struct Condition {
    /// `XlFormatConditionOperator`, or `None` for an `xlExpression` rule.
    pub(crate) operator: Option<i32>,
    pub(crate) formula: String,
}

/// Read a rule as either `<operator><value>` or a leading-`=` formula.
///
/// `=` is ambiguous — `=100` is "equals 100" and `=A1>0` is a formula — so it is a comparison only
/// when what follows is a bare value with no operators in it. A value that is not a number is
/// text and is written as Excel's own dialog writes it (`="失败"`).
pub(crate) fn parse_condition(rule: &str) -> Option<Condition> {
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
                formula: value_formula(rest),
            });
        }
    }
    None
}

/// A comparison value as `Formula1` takes it: a number as it is, a cell reference or formula as
/// it is, text quoted (`="失败"`).
fn value_formula(value: &str) -> String {
    let v = value.trim();
    if v.parse::<f64>().is_ok()
        || v.starts_with('=')
        || v.starts_with('$')
        || crate::excel_edit::parse_a1(v).is_some()
    {
        return v.to_owned();
    }
    let inner = v
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .unwrap_or(v)
        .replace('"', "\"\"");
    format!("=\"{inner}\"")
}

/// `XlIconSet` of an icon set.
pub(crate) fn icon_set_code(i: IconSet) -> i32 {
    match i {
        IconSet::ThreeArrows => 1,
        IconSet::ThreeArrowsGray => 2,
        IconSet::ThreeFlags => 3,
        IconSet::ThreeTrafficLights => 4,
        IconSet::ThreeSigns => 6,
        IconSet::ThreeSymbols => 7,
        IconSet::FourArrows => 9,
        IconSet::FourRatings => 12,
        IconSet::FiveArrows => 14,
        IconSet::FiveRatings => 16,
        IconSet::FiveQuarters => 17,
        IconSet::ThreeStars => 18,
        IconSet::ThreeTriangles => 19,
        IconSet::FiveBoxes => 20,
    }
}

fn condition_kind_name(code: i64) -> &'static str {
    match code {
        1 => "cell_value",
        2 => "formula",
        3 => "color_scale",
        4 => "data_bar",
        5 => "top",
        6 => "icon_set",
        8 => "duplicates_or_unique",
        9 => "text_contains",
        10 => "blanks",
        12 => "above_average",
        _ => "other",
    }
}

/// Colour of the probe rule in [`frame_is_first_cell`]: one no workbook is likely to use.
const PROBE_COLOR: i32 = 0x000A_0B0C;

/// Whether `FormatConditions.Add` reads relative references against the range's own first cell
/// (Excel 2021 does, measured 2026-10-10 in a hidden instance, whatever the active cell) rather
/// than against the active cell (what Microsoft's reference describes and older builds do): a
/// throw-away rule "this cell is the frame" is added to the first cell, made first in priority,
/// read back through `DisplayFormat` and deleted again. `None` when Excel cannot say (no
/// `DisplayFormat` before Excel 2010, WPS).
fn frame_is_first_cell(first: &Dispatch) -> Option<bool> {
    let address = first
        .get("Address", &[Arg::Bool(false), Arg::Bool(false)])
        .ok()?
        .value()
        .as_str()
        .map(str::to_owned)?;
    let conditions = first.obj("FormatConditions").ok()?;
    let probe = conditions
        .call(
            "Add",
            &[
                Arg::I32(XL_EXPRESSION),
                Arg::Missing,
                Arg::Str(&format!("=AND(ROW({address})=ROW(),COLUMN({address})=COLUMN())")),
            ],
        )
        .ok()?
        .object("Add")
        .ok()?;
    let shown = (|| {
        let _ = probe.call("SetFirstPriority", &[]);
        probe
            .obj("Interior")
            .ok()?
            .put("Color", Arg::I32(PROBE_COLOR))
            .ok()?;
        first
            .obj("DisplayFormat")
            .ok()?
            .obj("Interior")
            .ok()?
            .val("Color")
            .ok()?
            .as_f64()
    })();
    let _ = probe.call("Delete", &[]);
    shown.map(|c| (c - f64::from(PROBE_COLOR)).abs() < 0.5)
}

/// A formula written for the range's first cell, as `FormatConditions.Add` must be given it: as it
/// is where Excel reads it against that cell, else rewritten relative to the active cell — without
/// selecting anything either way.
fn anchor_formula(s: &Session, range: &Dispatch, formula: &str) -> String {
    let app = &s.application;
    let Ok(first) = range
        .call("Cells", &[Arg::I32(1), Arg::I32(1)])
        .and_then(|o| o.object("Cells"))
    else {
        return formula.to_owned();
    };
    if frame_is_first_cell(&first) != Some(false) {
        return formula.to_owned();
    }
    let Ok(active) = app.obj("ActiveCell") else {
        return formula.to_owned();
    };
    let convert = |f: &str, from: i32, to: i32, relative: &Dispatch| -> Option<String> {
        app.call(
            "ConvertFormula",
            &[
                Arg::Str(f),
                Arg::I32(from),
                Arg::I32(to),
                Arg::Missing,
                Arg::Obj(relative),
            ],
        )
        .ok()?
        .value()
        .as_str()
        .map(str::to_owned)
    };
    convert(formula, XL_A1, XL_R1C1, &first)
        .and_then(|r1c1| convert(&r1c1, XL_R1C1, XL_A1, &active))
        .unwrap_or_else(|| formula.to_owned())
}

/// `conditional_format`: a rule (comparison or formula) or one of the kinds, then its look.
#[allow(clippy::too_many_lines)] // one arm per kind
pub(crate) fn conditional_format(s: &Session, op: &EditOp, shots: &mut Snapshot) -> Result<(), OfficeError> {
    let EditOp::ConditionalFormat {
        sheet,
        address,
        rule,
        kind,
        fill,
        font_color,
        bold,
        colors,
        icons,
        count,
        percent,
        text,
        min,
        max,
    } = op
    else {
        return Err(OfficeError::InvalidArgument("not conditional_format".into()));
    };
    let worksheet = sheet_of(s, sheet.as_deref())?;
    let range = range_in(&worksheet, address)?;
    let conditions = range.obj("FormatConditions")?;
    let added = |out: crate::dispatch::Out, what: &str| out.object(what);
    let mut looks = true;
    let condition = match (rule, kind) {
        (Some(rule), _) => {
            let Some(c) = parse_condition(rule) else {
                return Err(OfficeError::InvalidArgument(format!(
                    "this conditional format rule is not understood: “{rule}”. Write a comparison such as \
                     “>100”, “<=0” or “=失败”, or a formula starting with “=” such as “=AND($B2>0,$C2<1)”"
                )));
            };
            match c.operator {
                // `Add(Type, Operator, Formula1)`.
                Some(operator) => added(
                    conditions.call(
                        "Add",
                        &[Arg::I32(XL_CELL_VALUE), Arg::I32(operator), Arg::Str(&c.formula)],
                    )?,
                    "Add",
                )?,
                // An expression rule has no operator; the omitted parameter keeps Formula1 in
                // position 3.
                None => {
                    let formula = anchor_formula(s, &range, &c.formula);
                    added(
                        conditions.call(
                            "Add",
                            &[Arg::I32(XL_EXPRESSION), Arg::Missing, Arg::Str(&formula)],
                        )?,
                        "Add",
                    )?
                }
            }
        }
        (None, Some(kind)) => match kind {
            ConditionKind::ColorScale => {
                looks = false;
                let n = if colors.len() == 2 { 2 } else { 3 };
                let scale = added(conditions.call("AddColorScale", &[Arg::I32(n)])?, "AddColorScale")?;
                if !colors.is_empty() {
                    let criteria = scale.obj("ColorScaleCriteria")?;
                    for (i, c) in colors.iter().enumerate() {
                        criteria
                            .call("Item", &[Arg::I32(i32::try_from(i + 1).unwrap_or(1))])?
                            .object("Item")?
                            .obj("FormatColor")?
                            .put("Color", Arg::I32(c.bgr()))?;
                    }
                }
                scale
            }
            ConditionKind::DataBar => {
                looks = false;
                let bar = added(conditions.call("AddDatabar", &[])?, "AddDatabar")?;
                if let Some(c) = colors.first() {
                    bar.obj("BarColor")?.put("Color", Arg::I32(c.bgr()))?;
                }
                bar
            }
            ConditionKind::IconSet => {
                looks = false;
                let set = added(
                    conditions.call("AddIconSetCondition", &[])?,
                    "AddIconSetCondition",
                )?;
                if let Some(i) = icons {
                    let icon_sets = s
                        .document
                        .obj("IconSets")?
                        .call("Item", &[Arg::I32(icon_set_code(*i))])?
                        .object("Item")?;
                    set.put("IconSet", Arg::Obj(&icon_sets))?;
                }
                set
            }
            ConditionKind::Duplicates | ConditionKind::Unique => {
                let u = added(conditions.call("AddUniqueValues", &[])?, "AddUniqueValues")?;
                u.put(
                    "DupeUnique",
                    Arg::I32(i32::from(*kind == ConditionKind::Duplicates)),
                )?;
                u
            }
            ConditionKind::Top | ConditionKind::Bottom => {
                let t = added(conditions.call("AddTop10", &[])?, "AddTop10")?;
                t.put("TopBottom", Arg::I32(i32::from(*kind == ConditionKind::Top)))?;
                t.put("Rank", Arg::I32(i32::try_from(count.unwrap_or(10)).unwrap_or(10)))?;
                t.put("Percent", Arg::Bool(*percent))?;
                t
            }
            ConditionKind::AboveAverage | ConditionKind::BelowAverage => {
                let a = added(conditions.call("AddAboveAverage", &[])?, "AddAboveAverage")?;
                a.put(
                    "AboveBelow",
                    Arg::I32(i32::from(*kind == ConditionKind::BelowAverage)),
                )?;
                a
            }
            ConditionKind::TextContains => added(
                conditions.call(
                    "Add",
                    &[
                        Arg::I32(XL_TEXT_STRING),
                        Arg::Missing,
                        Arg::Missing,
                        Arg::Missing,
                        Arg::Str(text.as_deref().unwrap_or_default()),
                        Arg::I32(XL_CONTAINS),
                    ],
                )?,
                "Add",
            )?,
            ConditionKind::Between => {
                let low = excelkit::number_text(min.unwrap_or(0.0));
                let high = excelkit::number_text(max.unwrap_or(0.0));
                added(
                    conditions.call(
                        "Add",
                        &[
                            Arg::I32(XL_CELL_VALUE),
                            Arg::I32(1),
                            Arg::Str(&low),
                            Arg::Str(&high),
                        ],
                    )?,
                    "Add",
                )?
            }
            ConditionKind::Blanks => added(conditions.call("Add", &[Arg::I32(XL_BLANKS_CONDITION)])?, "Add")?,
        },
        (None, None) => {
            return Err(OfficeError::InvalidArgument(
                "conditional_format: give rule or kind".into(),
            ));
        }
    };
    let index = conditions.int("Count").unwrap_or(1);
    shots.created(Created::Condition {
        sheet: worksheet.string("Name")?,
        address: address_of(&range).unwrap_or_else(|| address.clone()),
        index,
    });
    if looks {
        // A rule with no format is invisible. Excel's own "highlight cells" default is a light red
        // fill with dark red text, which is what a user asking to flag cells expects to see.
        let plain = fill.is_none() && font_color.is_none() && bold.is_none();
        let fill = fill.or(plain.then_some(RULE_FILL));
        let text_color = font_color.or(plain.then_some(RULE_TEXT));
        if let Some(f) = fill {
            let interior = condition.obj("Interior")?;
            interior.put("Pattern", Arg::I32(XL_SOLID))?;
            interior.put("Color", Arg::I32(f.bgr()))?;
        }
        if let Some(c) = text_color {
            condition.obj("Font")?.put("Color", Arg::I32(c.bgr()))?;
        }
        if let Some(b) = bold {
            condition.obj("Font")?.put("Bold", Arg::Bool(*b))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Panes
// ---------------------------------------------------------------------------

/// `freeze_panes`: `Window.SplitRow` / `SplitColumn` then `FreezePanes` — the selection is not
/// touched; another sheet is shown only for the call and the user's sheet comes back after.
pub(crate) fn freeze_panes(s: &Session, sheet: Option<&str>, cell: &str) -> Result<(), OfficeError> {
    let (column, row) = parse_a1(cell)
        .ok_or_else(|| OfficeError::InvalidArgument(format!("“{cell}” is not a cell like B2")))?;
    let worksheet = sheet_of(s, sheet)?;
    let active = s.document.obj("ActiveSheet")?;
    let switch = active.string("Name").ok() != worksheet.string("Name").ok();
    if switch {
        worksheet.call("Activate", &[])?;
    }
    let window = &s.window;
    let result = (|| {
        let scroll = (
            window.int("ScrollRow").unwrap_or(1),
            window.int("ScrollColumn").unwrap_or(1),
        );
        let _ = window.put("FreezePanes", Arg::Bool(false));
        window.put("ScrollRow", Arg::I32(1))?;
        window.put("ScrollColumn", Arg::I32(1))?;
        window.put("SplitColumn", Arg::I32(i32::try_from(column - 1).unwrap_or(0)))?;
        window.put("SplitRow", Arg::I32(i32::try_from(row - 1).unwrap_or(0)))?;
        if column > 1 || row > 1 {
            window.put("FreezePanes", Arg::Bool(true))?;
        }
        if scroll.0 > i64::from(row) {
            let _ = window.put("ScrollRow", Arg::I32(i32::try_from(scroll.0).unwrap_or(1)));
        }
        if scroll.1 > i64::from(column) {
            let _ = window.put("ScrollColumn", Arg::I32(i32::try_from(scroll.1).unwrap_or(1)));
        }
        Ok(())
    })();
    if switch {
        let _ = active.call("Activate", &[]);
    }
    result
}

/// The frozen cell of a sheet's view (`B2`), when the window shows that sheet.
pub(crate) fn frozen_cell(s: &Session, worksheet: &Dispatch) -> Option<String> {
    let active = s.document.obj("ActiveSheet").ok()?.string("Name").ok()?;
    if worksheet.string("Name").ok()? != active || !s.window.boolean("FreezePanes").unwrap_or(false) {
        return None;
    }
    let row = u32::try_from(s.window.int("SplitRow").ok()?).ok()? + 1;
    let column = u32::try_from(s.window.int("SplitColumn").ok()?).ok()? + 1;
    Some(crate::excel_edit::a1_of(column, row))
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

fn items(collection: &Dispatch) -> Vec<Dispatch> {
    (1..=collection.int("Count").unwrap_or(0))
        .filter_map(|i| {
            collection
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                .ok()?
                .object("Item")
                .ok()
        })
        .collect()
}

/// The tables (`ListObjects`) of a sheet.
pub(crate) fn tables_json(worksheet: &Dispatch) -> Vec<Value> {
    let Ok(tables) = worksheet.obj("ListObjects") else {
        return Vec::new();
    };
    items(&tables)
        .iter()
        .map(|t| {
            json!({
                "name": t.string("Name").unwrap_or_default(),
                "range": t.obj("Range").ok().and_then(|r| address_of(&r)),
                "style": t.obj("TableStyle").and_then(|st| st.string("Name")).unwrap_or_default(),
            })
        })
        .collect()
}

/// The fields of one area of a pivot table; the "Σ Values" pseudo field (`DataPivotField`, shown
/// as a column field once there are two value fields) left out.
fn field_names(pivot: &Dispatch, collection: &str) -> Vec<String> {
    let values = pivot
        .obj("DataPivotField")
        .and_then(|f| f.string("Name"))
        .unwrap_or_default();
    pivot
        .call(collection, &[])
        .and_then(|o| o.object(collection))
        .map(|c| {
            items(&c)
                .iter()
                .map(|f| f.string("Name").unwrap_or_default())
                .filter(|n| collection == "DataFields" || values.is_empty() || *n != values)
                .collect()
        })
        .unwrap_or_default()
}

/// The pivot tables of a sheet.
pub(crate) fn pivots_json(worksheet: &Dispatch) -> Vec<Value> {
    let Ok(pivots) = worksheet
        .call("PivotTables", &[])
        .and_then(|o| o.object("PivotTables"))
    else {
        return Vec::new();
    };
    items(&pivots)
        .iter()
        .map(|p| {
            json!({
                "name": p.string("Name").unwrap_or_default(),
                "range": p.obj("TableRange2").ok().and_then(|r| address_of(&r)),
                "source": p
                    .val("SourceData")
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .map(|src| a1_source(worksheet, &src).unwrap_or(src)),
                "rows": field_names(p, "RowFields"),
                "columns": field_names(p, "ColumnFields"),
                "filters": field_names(p, "PageFields"),
                "values": field_names(p, "DataFields"),
            })
        })
        .collect()
}

/// A pivot cache's source (`数据!R1C1:R13C5`, always R1C1) in A1 notation as the operations
/// take it (`数据!$A$1:$E$13`).
fn a1_source(worksheet: &Dispatch, r1c1: &str) -> Option<String> {
    /// `XlReferenceType.xlAbsolute`.
    const XL_ABSOLUTE: i32 = 1;
    let app = worksheet.obj("Application").ok()?;
    let out = app
        .call(
            "ConvertFormula",
            &[
                Arg::Str(&format!("={r1c1}")),
                Arg::I32(XL_R1C1),
                Arg::I32(XL_A1),
                Arg::I32(XL_ABSOLUTE),
            ],
        )
        .ok()?
        .value();
    out.as_str().map(|s| s.trim_start_matches('=').to_owned())
}

/// The validations of a sheet: one entry per area of cells with one.
pub(crate) fn validations_json(worksheet: &Dispatch) -> Vec<Value> {
    let Ok(cells) = worksheet
        .obj("Cells")
        .and_then(|c| c.call("SpecialCells", &[Arg::I32(XL_CELL_TYPE_ALL_VALIDATION)]))
        .and_then(|o| o.object("SpecialCells"))
    else {
        return Vec::new(); // SpecialCells raises when there is none
    };
    let Ok(areas) = cells.obj("Areas") else {
        return Vec::new();
    };
    let limit = usize::try_from(READ_ITEMS).unwrap_or(50);
    let mut out: Vec<Value> = Vec::new();
    for area in items(&areas) {
        // Neighbouring cells with different validations are one area: such an area is listed
        // column by column, and a column that still mixes them cell by cell.
        let mut parts = vec![area];
        for unit in ["Columns", "Cells"] {
            parts = parts
                .into_iter()
                .flat_map(|p| {
                    let large = unit == "Cells" && p.int("Count").unwrap_or(0) > READ_SPLIT_CELLS;
                    if large || validation_of(&p).is_some() {
                        vec![p]
                    } else {
                        p.obj(unit).map(|c| items(&c)).unwrap_or_default()
                    }
                })
                .collect();
        }
        for p in parts {
            if out.len() >= limit {
                return out;
            }
            let mut entry = validation_of(&p).unwrap_or_else(|| json!({ "kind": "mixed" }));
            // Cells of the same validation next to each other in a column read as one range.
            let address = address_of(&p);
            if let Some(last) = out.last_mut()
                && last["kind"] == entry["kind"]
                && last["formula1"] == entry["formula1"]
                && let (Some(prev), Some(addr)) = (last["range"].as_str(), address.as_deref())
                && let Some(joined) = join_down(prev, addr)
            {
                last["range"] = json!(joined);
                continue;
            }
            entry["range"] = json!(address);
            out.push(entry);
        }
    }
    out
}

/// One validation of a block that has a single one: kind, operator and formula1 (a list's items).
fn validation_of(block: &Dispatch) -> Option<Value> {
    let v = block.obj("Validation").ok()?;
    let kind = v.int("Type").ok()?;
    let mut entry = json!({ "kind": validation_kind_name(kind) });
    if let Ok(f) = v.string("Formula1")
        && !f.is_empty()
    {
        entry["formula1"] = json!(f);
    }
    Some(entry)
}

/// `$B$2:$B$5` and `$B$6` → `$B$2:$B$6` (the second directly below the first, same columns).
fn join_down(first: &str, second: &str) -> Option<String> {
    let corners = |a: &str| -> Option<((u32, u32), (u32, u32))> {
        let mut it = a.split(':');
        let tl = parse_a1(it.next()?)?;
        let br = it.next().map_or(Some(tl), parse_a1)?;
        Some((tl, br))
    };
    let ((c1, r1), (c2, r2)) = corners(first)?;
    let ((d1, s1), (d2, s2)) = corners(second)?;
    (c1 == d1 && c2 == d2 && s1 == r2 + 1).then(|| {
        format!(
            "${}${r1}:${}${s2}",
            excelkit::column_letters(c1),
            excelkit::column_letters(c2)
        )
    })
}

/// The conditional formats of a sheet.
pub(crate) fn conditions_json(worksheet: &Dispatch) -> Vec<Value> {
    let Ok(conditions) = worksheet.obj("Cells").and_then(|c| c.obj("FormatConditions")) else {
        return Vec::new();
    };
    items(&conditions)
        .iter()
        .take(usize::try_from(READ_ITEMS).unwrap_or(50))
        .map(|c| {
            json!({
                "range": c.obj("AppliesTo").ok().and_then(|r| address_of(&r)),
                "kind": condition_kind_name(c.int("Type").unwrap_or(0)),
            })
        })
        .collect()
}

/// The workbook's names.
pub(crate) fn names_json(book: &Dispatch) -> Vec<Value> {
    let Ok(names) = book.obj("Names") else {
        return Vec::new();
    };
    items(&names)
        .iter()
        // Hidden names are Excel's own (`_xlfn.UNIQUE` marks a newer function for older Excel).
        .filter(|n| n.boolean("Visible").unwrap_or(true))
        .map(|n| {
            json!({
                "name": n.string("Name").unwrap_or_default(),
                "refers_to": n.string("RefersTo").unwrap_or_default(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_colours_are_excel_byte_order() {
        // Excel's Color is &HBBGGRR, so red ends up in the low byte.
        assert_eq!(RULE_FILL.bgr(), 0x00CE_C7FF);
        assert_eq!(RULE_TEXT.bgr(), 0x0006_009C);
    }

    #[test]
    fn conditional_rules_split_into_comparisons_and_formulas_and_text_is_quoted() {
        let c = |op: Option<i32>, f: &str| Condition {
            operator: op,
            formula: f.into(),
        };
        assert_eq!(parse_condition(">100"), Some(c(Some(5), "100")));
        assert_eq!(parse_condition(">= 0.5"), Some(c(Some(7), "0.5")));
        assert_eq!(parse_condition("<=0"), Some(c(Some(8), "0")));
        assert_eq!(parse_condition("<>0"), Some(c(Some(4), "0")));
        assert_eq!(
            parse_condition("=失败"),
            Some(c(Some(3), "=\"失败\"")),
            "text is compared as text, not read as a name"
        );
        assert_eq!(parse_condition("=\"完成\""), Some(c(Some(3), "=\"完成\"")));
        assert_eq!(parse_condition(">$B$1"), Some(c(Some(5), "$B$1")));
        assert_eq!(
            parse_condition("=AND($B2>0,$C2<1)"),
            Some(c(None, "=AND($B2>0,$C2<1)"))
        );
        assert_eq!(parse_condition("top 10"), None);
        assert_eq!(parse_condition(">"), None);
        assert_eq!(parse_condition("   "), None);
    }

    #[test]
    fn pivot_and_validation_names_map_to_excel_constants() {
        let function = |name: &str| Aggregate::parse(name).map(aggregate_function);
        assert_eq!(function("sum"), Ok(-4157));
        assert_eq!(function("AVG"), Ok(-4106));
        assert_eq!(function("标准差"), Ok(-4155));
        assert_eq!(function("count_nums"), Ok(-4113));
        assert_eq!(function("var_p"), Ok(-4165));
        assert_eq!(function("product"), Ok(-4149));
        assert!(function("median").is_err(), "Excel pivot tables have no median");
        assert_eq!(show_as_code(ShowAs::PercentOfTotal), 8);
        assert_eq!(show_as_code(ShowAs::RankDesc), 15);
        assert_eq!(validation_type(ValidationKind::List), 3);
        assert_eq!(validation_type(ValidationKind::Custom), 7);
        assert_eq!(compare_code(CompareOp::GreaterEqual), 7);
        assert_eq!(alert_code(AlertStyle::Information), 3);
        assert_eq!(icon_set_code(IconSet::ThreeTrafficLights), 4);
        assert_eq!(icon_set_code(IconSet::FiveBoxes), 20);
        assert_eq!(
            periods(&[GroupBy::Months, GroupBy::Quarters]),
            vec![
                Value::Bool(false),
                Value::Bool(false),
                Value::Bool(false),
                Value::Bool(false),
                Value::Bool(true),
                Value::Bool(true),
                Value::Bool(false)
            ]
        );
        assert_eq!(validation_kind_name(3), "list");
        assert_eq!(condition_kind_name(3), "color_scale");
    }

    #[test]
    fn cells_of_one_validation_below_each_other_read_as_one_range() {
        assert_eq!(join_down("$B$2:$B$5", "$B$6").as_deref(), Some("$B$2:$B$6"));
        assert_eq!(join_down("$B$2", "$B$3").as_deref(), Some("$B$2:$B$3"));
        assert_eq!(join_down("$B$2:$C$5", "$B$6:$C$9").as_deref(), Some("$B$2:$C$9"));
        assert_eq!(
            join_down("$B$2:$B$5", "$C$2:$C$5"),
            None,
            "side by side is not below"
        );
        assert_eq!(join_down("$B$2:$B$5", "$B$7"), None, "a gap");
    }
}
