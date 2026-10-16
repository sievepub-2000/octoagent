//! Excel charts (S2): every chart type of `oa_office::ChartType`, series one by one with their own
//! type and value axis (combination charts), data labels with percentages, axes, colours,
//! markers, trendlines, size, position, name, and charts on chart sheets.
//!
//! Members used: `Shapes.AddChart2` (Excel 2013+; `ChartObjects.Add` before), `Chart.SetSourceData`
//! (with `PlotBy`), `SeriesCollection.NewSeries`, `Series.Values` / `XValues` / `Name` /
//! `ChartType` / `AxisGroup`, `Chart.Location`, `Series.DataLabels`, `Chart.Axes`,
//! `ChartGroups(i).GapWidth` / `Overlap` / `DoughnutHoleSize`, `Series.Format.Fill` / `Line`,
//! `Series.Trendlines.Add`. The constants were read from Excel 2021's own type library
//! (`XlChartType`, `XlDataLabelPosition`, `XlMarkerStyle`, `XlTrendlineType`,
//! `MsoChartElementType`).

use oa_office::{
    AxisGroup, ChangeAction, ChartType, EditOp, LabelPosition, LabelSpec, LegendPosition, MarkerStyle,
    OfficeError, PlotBy, SeriesSpec, ShapeRef, TrendlineKind, TrendlineSpec, excelkit,
};
use serde_json::{Value, json};

use crate::dispatch::{Arg, Dispatch};
use crate::excel_edit::{AlertsOff, Created, Outcome, Snapshot, range_in, sheet_of, where_of};
use crate::session::Session;

/// `Shapes.AddChart2(Style)`: -1 asks for the chart type's own default style.
const CHART_STYLE_DEFAULT: i32 = -1;
/// Excel's own default chart size, in points.
const CHART_WIDTH_PT: f64 = 360.0;
const CHART_HEIGHT_PT: f64 = 216.0;
/// Where a chart goes when nothing says where and there is no data to sit beside.
const CHART_FALLBACK_LEFT_PT: f64 = 300.0;
const CHART_FALLBACK_TOP_PT: f64 = 20.0;
/// Gap between the data and a chart placed next to it, points.
const CHART_GAP_PT: f64 = 18.0;
/// `XlAxisType`.
const XL_CATEGORY: i32 = 1;
const XL_VALUE: i32 = 2;
/// `XlAxisGroup`.
const XL_PRIMARY: i32 = 1;
const XL_SECONDARY: i32 = 2;
/// `XlRowCol`.
const XL_ROWS: i32 = 1;
const XL_COLUMNS: i32 = 2;
/// `XlChartLocation.xlLocationAsNewSheet`.
const XL_LOCATION_AS_NEW_SHEET: i32 = 1;
/// `XlScaleType`.
const XL_SCALE_LINEAR: i32 = -4132;
const XL_SCALE_LOGARITHMIC: i32 = -4133;
/// `XlLegendPosition`.
const XL_LEGEND_RIGHT: i32 = -4152;
const XL_LEGEND_BOTTOM: i32 = -4107;
const XL_LEGEND_TOP: i32 = -4160;
const XL_LEGEND_LEFT: i32 = -4131;
/// `MsoChartElementType`: data labels shown / none (Office 2021's type library: Show is 201,
/// 202 is "centre"). Older builds (and WPS) answer `ApplyDataLabels` instead.
const MSO_ELEMENT_DATA_LABEL_SHOW: i32 = 201;
const MSO_ELEMENT_DATA_LABEL_NONE: i32 = 200;
/// `MsoTriState.msoTrue`.
const MSO_TRUE: i32 = -1;

/// `XlChartType` of a chart type (`None` for combo, which is several types at once).
pub(crate) fn chart_type_code(chart_type: ChartType) -> Option<i32> {
    Some(match chart_type {
        ChartType::Column => 51,
        ChartType::StackedColumn => 52,
        ChartType::StackedColumn100 => 53,
        ChartType::Column3d => 54,
        ChartType::Bar => 57,
        ChartType::StackedBar => 58,
        ChartType::StackedBar100 => 59,
        ChartType::Line => 4,
        ChartType::LineMarkers => 65,
        ChartType::StackedLine => 63,
        ChartType::StackedLine100 => 64,
        ChartType::Pie => 5,
        ChartType::PieExploded => 69,
        ChartType::PieOfPie => 68,
        ChartType::BarOfPie => 71,
        ChartType::Pie3d => -4102,
        ChartType::Doughnut => -4120,
        ChartType::DoughnutExploded => 80,
        ChartType::Scatter => -4169,
        ChartType::ScatterLines => 74,
        ChartType::ScatterLinesNoMarkers => 75,
        ChartType::ScatterSmooth => 72,
        ChartType::ScatterSmoothNoMarkers => 73,
        ChartType::Area => 1,
        ChartType::StackedArea => 76,
        ChartType::StackedArea100 => 77,
        ChartType::Radar => -4151,
        ChartType::RadarMarkers => 81,
        ChartType::RadarFilled => 82,
        ChartType::Bubble => 15,
        ChartType::Combo => return None,
    })
}

/// The chart type an `XlChartType` code stands for, as document.edit names it.
pub(crate) fn chart_type_of(code: i64) -> Option<ChartType> {
    ChartType::ALL
        .iter()
        .copied()
        .find(|t| chart_type_code(*t).map(i64::from) == Some(code))
}

/// A pie-like code: pie, exploded pie, pie of pie, bar of pie, 3-D pie, doughnuts.
fn is_pie_code(code: i64) -> bool {
    chart_type_of(code).is_some_and(ChartType::is_pie) || code == 70
}

/// `XlLegendPosition` of a legend placement; `none` is `None` (the legend is hidden).
pub(crate) fn legend_position(legend: LegendPosition) -> Option<i32> {
    match legend {
        LegendPosition::Right => Some(XL_LEGEND_RIGHT),
        LegendPosition::Bottom => Some(XL_LEGEND_BOTTOM),
        LegendPosition::Top => Some(XL_LEGEND_TOP),
        LegendPosition::Left => Some(XL_LEGEND_LEFT),
        LegendPosition::None => None,
    }
}

/// `XlDataLabelPosition`.
pub(crate) fn label_position_code(p: LabelPosition) -> i32 {
    match p {
        LabelPosition::Above => 0,
        LabelPosition::Below => 1,
        LabelPosition::OutsideEnd => 2,
        LabelPosition::InsideEnd => 3,
        LabelPosition::InsideBase => 4,
        LabelPosition::BestFit => 5,
        LabelPosition::Right => -4152,
        LabelPosition::Left => -4131,
        LabelPosition::Center => -4108,
    }
}

/// `XlMarkerStyle`.
pub(crate) fn marker_code(m: MarkerStyle) -> i32 {
    match m {
        MarkerStyle::Square => 1,
        MarkerStyle::Diamond => 2,
        MarkerStyle::Triangle => 3,
        MarkerStyle::Star => 5,
        MarkerStyle::Circle => 8,
        MarkerStyle::Plus => 9,
        MarkerStyle::X => -4168,
        MarkerStyle::None => -4142,
        MarkerStyle::Dot => -4118,
        MarkerStyle::Dash => -4115,
        MarkerStyle::Auto => -4105,
    }
}

/// `XlTrendlineType`.
pub(crate) fn trendline_code(k: TrendlineKind) -> i32 {
    match k {
        TrendlineKind::Linear => -4132,
        TrendlineKind::Exponential => 5,
        TrendlineKind::Logarithmic => -4133,
        TrendlineKind::Polynomial => 3,
        TrendlineKind::Power => 4,
        TrendlineKind::MovingAverage => 6,
    }
}

fn axis_group_code(a: Option<AxisGroup>) -> i32 {
    match a {
        Some(AxisGroup::Secondary) => XL_SECONDARY,
        _ => XL_PRIMARY,
    }
}

/// A reference of a series or source: `数据!C2:C13` on that sheet, `C2:C13` on `default`.
fn reference_range(s: &Session, default: &Dispatch, reference: &str) -> Result<Dispatch, OfficeError> {
    let (sheet, address) = excelkit::split_sheet(reference);
    match sheet {
        Some(name) => range_in(&sheet_of(s, Some(&name))?, address),
        None => range_in(default, address),
    }
}

/// `create_chart`: a chart from a block or from series, placed and named, on the sheet or on a
/// chart sheet of its own; the result names it for format_chart and format_series.
#[allow(clippy::too_many_lines)] // one block per CreateChart field
pub(crate) fn create_chart(s: &Session, op: &EditOp, shots: &mut Snapshot) -> Result<Outcome, OfficeError> {
    let EditOp::CreateChart {
        sheet,
        source,
        chart_type,
        title,
        anchor,
        name,
        plot_by,
        series,
        left_pt,
        top_pt,
        width_pt,
        height_pt,
        new_sheet,
    } = op
    else {
        return Err(OfficeError::InvalidArgument("not create_chart".into()));
    };
    let worksheet = sheet_of(s, sheet.as_deref())?;
    let sheet_name = worksheet.string("Name")?;
    let objects = worksheet.obj("ChartObjects")?;
    if let Some(n) = name
        && objects.call("Item", &[Arg::Str(n)]).is_ok()
    {
        return Err(OfficeError::InvalidArgument(format!(
            "there is a chart called “{n}” on {sheet_name} already; choose another name"
        )));
    }
    if let Some(n) = new_sheet
        && s.document.obj("Sheets")?.call("Item", &[Arg::Str(n)]).is_ok()
    {
        return Err(OfficeError::InvalidArgument(format!(
            "there is a sheet called “{n}” already; choose another name for the chart sheet"
        )));
    }
    let data = source
        .as_deref()
        .map(|src| reference_range(s, &worksheet, src))
        .transpose()?;
    // Resolve every series reference before anything is drawn: a typo must not leave a half chart.
    let mut resolved: Vec<(Dispatch, Option<Dispatch>)> = Vec::new();
    for spec in series {
        let values = reference_range(s, &worksheet, &spec.values)?;
        let x = spec
            .x_values
            .as_deref()
            .map(|x| reference_range(s, &worksheet, x))
            .transpose()?;
        resolved.push((values, x));
    }
    let code = match chart_type_code(*chart_type) {
        Some(c) => c,
        None => series
            .first()
            .and_then(|s| s.chart_type)
            .and_then(chart_type_code)
            .ok_or_else(|| {
                OfficeError::InvalidArgument("combo: the first series needs a chart_type".into())
            })?,
    };
    // Where: the anchor cell, the given points, or beside the data.
    let beside = data.as_ref().or(resolved.first().map(|(v, _)| v));
    let (left, top) = match (anchor, left_pt, top_pt) {
        (Some(cell), _, _) => {
            let at = range_in(&worksheet, cell)?;
            (
                at.val("Left")?.as_f64().unwrap_or(0.0),
                at.val("Top")?.as_f64().unwrap_or(0.0),
            )
        }
        (None, None, None) => match beside {
            Some(r) => {
                // A block on another sheet says nothing about where to stand on this one.
                let same = crate::excel_edit::sheet_name_of(r).as_deref() == Some(sheet_name.as_str());
                if same {
                    (
                        r.val("Left")?.as_f64().unwrap_or(0.0)
                            + r.val("Width")?.as_f64().unwrap_or(0.0)
                            + CHART_GAP_PT,
                        r.val("Top")?.as_f64().unwrap_or(0.0),
                    )
                } else {
                    (CHART_FALLBACK_LEFT_PT, CHART_FALLBACK_TOP_PT)
                }
            }
            None => (CHART_FALLBACK_LEFT_PT, CHART_FALLBACK_TOP_PT),
        },
        (None, l, t) => (
            l.map_or(CHART_FALLBACK_LEFT_PT, f64::from),
            t.map_or(CHART_FALLBACK_TOP_PT, f64::from),
        ),
    };
    let width = width_pt.map_or(CHART_WIDTH_PT, f64::from);
    let height = height_pt.map_or(CHART_HEIGHT_PT, f64::from);
    let shapes = worksheet.obj("Shapes")?;
    // The chart is journalled under the name Excel gave it the moment it exists, so a failure in
    // any later step (the name, the data, a series) still takes it away again.
    let journal = |shots: &mut Snapshot, shape: &Dispatch| -> Result<String, OfficeError> {
        let given = shape.string("Name")?;
        shots.created(Created::Chart {
            sheet: sheet_name.clone(),
            name: given.clone(),
        });
        Ok(given)
    };
    let (object, chart, given) = match shapes
        .call(
            "AddChart2",
            &[
                Arg::I32(CHART_STYLE_DEFAULT),
                Arg::I32(code),
                Arg::F64(left),
                Arg::F64(top),
                Arg::F64(width),
                Arg::F64(height),
            ],
        )
        .and_then(|o| o.object("AddChart2"))
    {
        Ok(shape) => {
            // The shape and its ChartObject share the name.
            let given = journal(shots, &shape)?;
            let chart = shape.obj("Chart")?;
            (chart.obj("Parent")?, chart, given)
        }
        Err(_) => {
            // Excel 2010 and earlier (and WPS) have no AddChart2.
            let object = objects
                .call(
                    "Add",
                    &[Arg::F64(left), Arg::F64(top), Arg::F64(width), Arg::F64(height)],
                )?
                .object("Add")?;
            let given = journal(shots, &object)?;
            let chart = object.obj("Chart")?;
            chart.put("ChartType", Arg::I32(code))?;
            (object, chart, given)
        }
    };
    if let Some(n) = name {
        object
            .put("Name", Arg::Str(n))
            .map_err(|e| e.with_note("the chart name"))?;
    }
    let mut chart_name = object.string("Name")?;
    shots.rename_chart(&sheet_name, &given, &chart_name);
    if let Some(data) = &data {
        let by = match plot_by {
            Some(PlotBy::Rows) => Arg::I32(XL_ROWS),
            Some(PlotBy::Columns) => Arg::I32(XL_COLUMNS),
            None => Arg::Missing,
        };
        chart.call("SetSourceData", &[Arg::Obj(data), by])?;
    }
    if !series.is_empty() {
        // AddChart2 plots whatever block holds the active cell; the series given replace it.
        let collection = chart.call("SeriesCollection", &[])?.object("SeriesCollection")?;
        for i in (1..=collection.int("Count").unwrap_or(0)).rev() {
            collection
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
                .object("Item")?
                .call("Delete", &[])?;
        }
        for (spec, (values, x)) in series.iter().zip(&resolved) {
            add_series(s, &chart, &worksheet, spec, values, x.as_ref())?;
        }
    }
    let count = chart
        .call("SeriesCollection", &[])
        .and_then(|o| o.object("SeriesCollection"))
        .and_then(|c| c.int("Count"))
        .unwrap_or(0);
    match title {
        Some(title) => {
            // `ChartTitle` does not exist until `HasTitle` is true.
            chart.put("HasTitle", Arg::Bool(true))?;
            chart.obj("ChartTitle")?.put("Text", Arg::Str(title))?;
        }
        // AddChart2 titles a chart of one series with its name and one of several with the
        // placeholder "Chart Title" (图表标题), which nobody wants to see: no title then.
        None if count > 1 => {
            let _ = chart.put("HasTitle", Arg::Bool(false));
        }
        None => {}
    }
    let mut reference = json!({ "sheet": sheet_name, "chart": chart_name });
    if let Some(target) = new_sheet {
        let _alerts = AlertsOff::new(&s.application);
        let active = s.document.obj("ActiveSheet").ok();
        chart.call(
            "Location",
            &[Arg::I32(XL_LOCATION_AS_NEW_SHEET), Arg::Str(target)],
        )?;
        // `Location` activates the new chart sheet; the sheet that was active comes back, so the
        // operations after this one that name no sheet still mean the sheet they meant before.
        if let Some(sheet) = active {
            let _ = sheet.call("Activate", &[]);
        }
        // The embedded chart became the chart sheet: the journal removes the sheet instead.
        shots.forget_chart(&chart_name);
        shots.created(Created::ChartSheet { name: target.clone() });
        chart_name = target.clone();
        reference = json!({ "sheet": target, "chart": target });
    }
    Ok(
        Outcome::at(where_of(Some(&sheet_name), &format!("chart “{chart_name}”"))).with(
            ChangeAction::Created,
            reference,
            Some(format!("{chart_type} chart, {count} series")),
        ),
    )
}

/// `SeriesCollection.NewSeries` with its values, categories, name, type and axis.
fn add_series(
    s: &Session,
    chart: &Dispatch,
    worksheet: &Dispatch,
    spec: &SeriesSpec,
    values: &Dispatch,
    x: Option<&Dispatch>,
) -> Result<(), OfficeError> {
    let series = chart
        .call("SeriesCollection", &[])?
        .object("SeriesCollection")?
        .call("NewSeries", &[])?
        .object("NewSeries")?;
    series.put("Values", Arg::Obj(values))?;
    if let Some(x) = x {
        series.put("XValues", Arg::Obj(x))?;
    }
    if let Some(name) = &spec.name {
        match name.strip_prefix('=') {
            Some(reference) => {
                // A cell holding the name: linked (`=Sheet!$C$1`), or its text when Excel will
                // not take the link.
                let sheet_name = worksheet.string("Name").unwrap_or_default();
                let formula = excelkit::series_formula(reference, &sheet_name);
                if series.put("Name", Arg::Str(&formula)).is_err() {
                    let cell = reference_range(s, worksheet, reference)?;
                    series.put("Name", Arg::Str(&cell.string("Text").unwrap_or_default()))?;
                }
            }
            None => series.put("Name", Arg::Str(name))?,
        }
    }
    if let Some(t) = spec.chart_type.and_then(chart_type_code) {
        series.put("ChartType", Arg::I32(t))?;
    }
    if spec.axis == Some(AxisGroup::Secondary) {
        series.put("AxisGroup", Arg::I32(XL_SECONDARY))?;
    }
    Ok(())
}

/// A chart found by reference.
pub(crate) struct Found {
    pub(crate) chart: Dispatch,
    /// The `ChartObject` of an embedded chart; `None` on a chart sheet.
    object: Option<Dispatch>,
    /// The sheet the chart is on (a chart sheet: its own name).
    pub(crate) sheet: String,
    pub(crate) name: String,
}

/// The chart a reference names: on a chart sheet (`sheet` its name), by 1-based index or name on
/// a worksheet, or — a name with no sheet — on any sheet of the workbook.
pub(crate) fn chart_of(s: &Session, sheet: Option<&str>, chart: &ShapeRef) -> Result<Found, OfficeError> {
    let charts = s.document.obj("Charts")?;
    if let Some(n) = sheet
        && let Ok(sheet_chart) = charts.call("Item", &[Arg::Str(n)]).and_then(|o| o.object("Item"))
    {
        return Ok(Found {
            chart: sheet_chart,
            object: None,
            sheet: n.to_owned(),
            name: n.to_owned(),
        });
    }
    let worksheet = sheet_of(s, sheet)?;
    let sheet_name = worksheet.string("Name")?;
    let objects = worksheet.obj("ChartObjects")?;
    let count = objects.int("Count").unwrap_or(0);
    let pick = |objects: &Dispatch, arg: Arg<'_>| -> Option<Dispatch> {
        objects.call("Item", &[arg]).ok()?.object("Item").ok()
    };
    let found = match chart {
        ShapeRef::Id { id } => {
            return Err(OfficeError::InvalidArgument(format!(
                "{{\"id\": {id}}} names a PowerPoint shape; give an Excel chart by number or name{}",
                chart_list(&objects)
            )));
        }
        ShapeRef::Index(n) => {
            if *n < 1 || i64::from(*n) > count {
                return Err(OfficeError::InvalidArgument(format!(
                    "there is no chart {n} on {sheet_name}; it has {count} charts{}",
                    chart_list(&objects)
                )));
            }
            pick(&objects, Arg::I32(i32::try_from(*n).unwrap_or(1))).map(|o| (o, sheet_name.clone()))
        }
        ShapeRef::Name(name) => pick(&objects, Arg::Str(name))
            .map(|o| (o, sheet_name.clone()))
            .or_else(|| {
                if sheet.is_some() {
                    return None;
                }
                // A name with no sheet: the chart may be on another sheet, or be a chart sheet.
                let sheets = s.document.obj("Worksheets").ok()?;
                for i in 1..=sheets.int("Count").unwrap_or(0) {
                    let w = sheets
                        .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                        .ok()?
                        .object("Item")
                        .ok()?;
                    if let Some(o) = w.obj("ChartObjects").ok().and_then(|c| pick(&c, Arg::Str(name))) {
                        return Some((o, w.string("Name").unwrap_or_default()));
                    }
                }
                None
            }),
    };
    if let Some((object, on)) = found {
        let name = object.string("Name")?;
        return Ok(Found {
            chart: object.obj("Chart")?,
            object: Some(object),
            sheet: on,
            name,
        });
    }
    if let ShapeRef::Name(name) = chart
        && let Ok(sheet_chart) = charts
            .call("Item", &[Arg::Str(name)])
            .and_then(|o| o.object("Item"))
    {
        return Ok(Found {
            chart: sheet_chart,
            object: None,
            sheet: name.clone(),
            name: name.clone(),
        });
    }
    Err(OfficeError::InvalidArgument(format!(
        "no chart called “{}” on {sheet_name}{}",
        match chart {
            ShapeRef::Name(n) => n.clone(),
            ShapeRef::Index(n) | ShapeRef::Id { id: n } => n.to_string(),
        },
        chart_list(&objects)
    )))
}

/// "; its charts: A, B" for an error message.
fn chart_list(objects: &Dispatch) -> String {
    let names: Vec<String> = (1..=objects.int("Count").unwrap_or(0))
        .filter_map(|i| {
            objects
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                .ok()?
                .object("Item")
                .ok()?
                .string("Name")
                .ok()
        })
        .collect();
    if names.is_empty() {
        String::new()
    } else {
        format!("; its charts: {}", names.join(", "))
    }
}

/// The series of a chart.
fn series_collection(chart: &Dispatch) -> Result<Dispatch, OfficeError> {
    chart
        .call("FullSeriesCollection", &[])
        .and_then(|o| o.object("FullSeriesCollection"))
        .or_else(|_| chart.call("SeriesCollection", &[])?.object("SeriesCollection"))
}

/// Every series of a chart, in order.
fn all_series(chart: &Dispatch) -> Result<Vec<Dispatch>, OfficeError> {
    let collection = series_collection(chart)?;
    (1..=collection.int("Count")?)
        .map(|i| {
            collection
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
                .object("Item")
        })
        .collect()
}

/// One series by 1-based number or name; the error lists the series there are.
fn series_of(chart: &Dispatch, which: &ShapeRef) -> Result<Dispatch, OfficeError> {
    let all = all_series(chart)?;
    let names: Vec<String> = all.iter().map(|s| s.string("Name").unwrap_or_default()).collect();
    let found = match which {
        ShapeRef::Index(n) => usize::try_from(*n)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| all.get(i)),
        ShapeRef::Name(name) => names.iter().position(|n| n == name).and_then(|i| all.get(i)),
        ShapeRef::Id { .. } => None,
    };
    found.cloned().ok_or_else(|| {
        OfficeError::InvalidArgument(format!(
            "this chart has no series {}; its series: {}",
            match which {
                ShapeRef::Index(n) | ShapeRef::Id { id: n } => n.to_string(),
                ShapeRef::Name(n) => format!("“{n}”"),
            },
            if names.is_empty() {
                "(none)".to_owned()
            } else {
                names.join(", ")
            }
        ))
    })
}

/// Data labels of one series.
fn apply_labels(series: &Dispatch, spec: &LabelSpec) -> Result<(), OfficeError> {
    let code = series.val("ChartType").ok().and_then(|v| v.as_i64()).unwrap_or(0);
    if spec.percent == Some(true) && !is_pie_code(code) {
        return Err(OfficeError::InvalidArgument(
            "labels percent: only pie and doughnut charts show percentages (write the shares into cells and label those instead)"
                .into(),
        ));
    }
    let shows = [spec.value, spec.percent, spec.category, spec.series_name];
    let any_on = shows.contains(&Some(true));
    let all_off = shows.iter().all(|v| *v != Some(true)) && shows.iter().any(Option::is_some);
    if all_off && spec.number_format.is_none() && spec.position.is_none() {
        series.put("HasDataLabels", Arg::Bool(false))?;
        return Ok(());
    }
    series.put("HasDataLabels", Arg::Bool(true))?;
    let labels = series.call("DataLabels", &[])?.object("DataLabels")?;
    // Asking for percentages, categories or series names without the value means those alone.
    let value = spec.value.or((any_on && spec.value.is_none()).then_some(false));
    for (flag, member) in [
        (value, "ShowValue"),
        (spec.percent, "ShowPercentage"),
        (spec.category, "ShowCategoryName"),
        (spec.series_name, "ShowSeriesName"),
    ] {
        if let Some(on) = flag {
            labels.put(member, Arg::Bool(on))?;
        }
    }
    if let Some(f) = &spec.number_format {
        labels.put("NumberFormat", Arg::Str(f))?;
    }
    if let Some(p) = spec.position {
        labels
            .put("Position", Arg::I32(label_position_code(p)))
            .map_err(|e| e.with_note(&format!("label position {p} does not suit this chart type")))?;
    }
    Ok(())
}

/// `format_chart`.
#[allow(clippy::too_many_lines)] // one block per FormatChart field
pub(crate) fn format_chart(s: &Session, op: &EditOp, shots: &mut Snapshot) -> Result<Outcome, OfficeError> {
    let EditOp::FormatChart {
        sheet,
        chart,
        chart_type,
        title,
        x_title,
        y_title,
        legend,
        data_labels,
        style,
        labels,
        axis,
        y_min,
        y_max,
        y_major_unit,
        y_log,
        y_number_format,
        gridlines,
        gap_width,
        overlap,
        hole_size,
        title_font,
        name,
        left_pt,
        top_pt,
        width_pt,
        height_pt,
    } = op
    else {
        return Err(OfficeError::InvalidArgument("not format_chart".into()));
    };
    let found = chart_of(s, sheet.as_deref(), chart)?;
    if !shots.created_chart(&found.name) {
        // Chart formatting lives on the chart object, not in any cell range, so no journal can
        // put it back — unless the chart itself is new in this batch and goes with the undo.
        // Noted before the first change: a step that fails half way has changed it already.
        shots.note("chart formatting is not restored by an undo");
    }
    let c = &found.chart;
    if let Some(t) = chart_type.and_then(chart_type_code) {
        // A chart type that Excel rejects still has to be reported, not skipped.
        c.put("ChartType", Arg::I32(t))?;
    }
    if let Some(title) = title {
        // `ChartTitle` does not exist until `HasTitle` is true.
        c.put("HasTitle", Arg::Bool(true))?;
        c.obj("ChartTitle")?.put("Text", Arg::Str(title))?;
    }
    if let Some(font) = title_font {
        if !c.boolean("HasTitle").unwrap_or(false) {
            return Err(OfficeError::InvalidArgument(
                "title_font: the chart has no title; give title too".into(),
            ));
        }
        crate::excel_format::format_font_object(&c.obj("ChartTitle")?.obj("Font")?, font)?;
    }
    let group = axis_group_code(*axis);
    let axis_of = |kind: i32, group: i32| -> Result<Dispatch, OfficeError> {
        c.call("Axes", &[Arg::I32(kind), Arg::I32(group)])
            .and_then(|o| o.object("Axes"))
            .map_err(|_| {
                OfficeError::InvalidArgument(format!(
                    "this chart has no {} {} axis (pie and doughnut charts have none; a secondary axis needs a series on it)",
                    if group == XL_SECONDARY { "secondary" } else { "primary" },
                    if kind == XL_VALUE { "value" } else { "category" }
                ))
            })
    };
    if let Some(text) = x_title {
        let a = axis_of(XL_CATEGORY, XL_PRIMARY)?;
        a.put("HasTitle", Arg::Bool(true))?;
        a.obj("AxisTitle")?.put("Text", Arg::Str(text))?;
    }
    if let Some(text) = y_title {
        let a = axis_of(XL_VALUE, group)?;
        a.put("HasTitle", Arg::Bool(true))?;
        a.obj("AxisTitle")?.put("Text", Arg::Str(text))?;
    }
    if y_min.is_some()
        || y_max.is_some()
        || y_major_unit.is_some()
        || y_log.is_some()
        || y_number_format.is_some()
        || gridlines.is_some()
    {
        let a = axis_of(XL_VALUE, group)?;
        if let Some(v) = y_log {
            a.put(
                "ScaleType",
                Arg::I32(if *v { XL_SCALE_LOGARITHMIC } else { XL_SCALE_LINEAR }),
            )?;
        }
        if let Some(v) = y_min {
            a.put("MinimumScale", Arg::F64(*v))?;
        }
        if let Some(v) = y_max {
            a.put("MaximumScale", Arg::F64(*v))?;
        }
        if let Some(v) = y_major_unit {
            a.put("MajorUnit", Arg::F64(*v))?;
        }
        if let Some(f) = y_number_format {
            a.obj("TickLabels")?.put("NumberFormat", Arg::Str(f))?;
        }
        if let Some(on) = gridlines {
            a.put("HasMajorGridlines", Arg::Bool(*on))?;
        }
    }
    if let Some(legend) = legend {
        // `"none"` maps to no position at all: the legend simply goes away.
        match legend_position(*legend) {
            Some(position) => {
                c.put("HasLegend", Arg::Bool(true))?;
                c.obj("Legend")?.put("Position", Arg::I32(position))?;
            }
            None => c.put("HasLegend", Arg::Bool(false))?,
        }
    }
    if let Some(on) = data_labels {
        let element = if *on {
            MSO_ELEMENT_DATA_LABEL_SHOW
        } else {
            MSO_ELEMENT_DATA_LABEL_NONE
        };
        if c.call("SetElement", &[Arg::I32(element)]).is_err() {
            c.call("ApplyDataLabels", &[Arg::Bool(*on)])?;
        }
    }
    if let Some(spec) = labels {
        for series in all_series(c)? {
            apply_labels(&series, spec)?;
        }
    }
    for (value, member, what) in [
        (
            *gap_width,
            "GapWidth",
            "gap_width applies to column and bar charts",
        ),
        (*overlap, "Overlap", "overlap applies to column and bar charts"),
        (
            *hole_size,
            "DoughnutHoleSize",
            "hole_size applies to doughnut charts",
        ),
    ] {
        let Some(v) = value else { continue };
        let groups = c.call("ChartGroups", &[])?.object("ChartGroups")?;
        let mut done = false;
        for i in 1..=groups.int("Count").unwrap_or(0) {
            if let Ok(g) = groups
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                .and_then(|o| o.object("Item"))
            {
                done |= g.put(member, Arg::I32(v)).is_ok();
            }
        }
        if !done {
            return Err(OfficeError::InvalidArgument(what.into()));
        }
    }
    if let Some(style) = style {
        c.put("ChartStyle", Arg::I32(*style))?;
    }
    let geometry = [
        ("Left", *left_pt),
        ("Top", *top_pt),
        ("Width", *width_pt),
        ("Height", *height_pt),
    ];
    if name.is_some() || geometry.iter().any(|(_, v)| v.is_some()) {
        let Some(object) = &found.object else {
            return Err(OfficeError::InvalidArgument(
                "a chart on a chart sheet fills its sheet: it has no name, position or size of its own"
                    .into(),
            ));
        };
        if let Some(n) = name {
            object.put("Name", Arg::Str(n))?;
            // A chart new in this batch is removed by its current name.
            let now = object.string("Name").unwrap_or_else(|_| n.clone());
            shots.rename_chart(&found.sheet, &found.name, &now);
        }
        for (member, v) in geometry {
            if let Some(v) = v {
                object.put(member, Arg::F64(f64::from(v)))?;
            }
        }
    }
    let now = found
        .object
        .as_ref()
        .and_then(|o| o.string("Name").ok())
        .unwrap_or_else(|| found.name.clone());
    Ok(
        Outcome::at(where_of(Some(&found.sheet), &format!("chart “{now}”"))).with(
            ChangeAction::Modified,
            json!({ "sheet": found.sheet, "chart": now }),
            None,
        ),
    )
}

/// `format_series`.
#[allow(clippy::too_many_lines)] // one block per FormatSeries field
pub(crate) fn format_series(s: &Session, op: &EditOp, shots: &mut Snapshot) -> Result<Outcome, OfficeError> {
    let EditOp::FormatSeries {
        sheet,
        chart,
        series,
        chart_type,
        axis,
        color,
        line_color,
        line_width_pt,
        marker,
        marker_size,
        smooth,
        point_colors,
        labels,
        trendline,
    } = op
    else {
        return Err(OfficeError::InvalidArgument("not format_series".into()));
    };
    let found = chart_of(s, sheet.as_deref(), chart)?;
    if !shots.created_chart(&found.name) {
        shots.note("series formatting is not restored by an undo");
    }
    let ser = series_of(&found.chart, series)?;
    if let Some(t) = chart_type.and_then(chart_type_code) {
        ser.put("ChartType", Arg::I32(t))?;
    }
    if let Some(a) = axis {
        ser.put("AxisGroup", Arg::I32(axis_group_code(Some(*a))))
            .map_err(|e| e.with_note("this chart type has no secondary axis"))?;
    }
    if let Some(c) = color {
        let fill = ser.obj("Format")?.obj("Fill")?;
        fill.put("Visible", Arg::I32(MSO_TRUE))?;
        let _ = fill.call("Solid", &[]);
        fill.obj("ForeColor")?.put("RGB", Arg::I32(c.bgr()))?;
    }
    if line_color.is_some() || line_width_pt.is_some() {
        let line = ser.obj("Format")?.obj("Line")?;
        line.put("Visible", Arg::I32(MSO_TRUE))?;
        if let Some(c) = line_color {
            line.obj("ForeColor")?.put("RGB", Arg::I32(c.bgr()))?;
        }
        if let Some(w) = line_width_pt {
            line.put("Weight", Arg::F64(f64::from(*w)))?;
        }
    }
    if let Some(m) = marker {
        ser.put("MarkerStyle", Arg::I32(marker_code(*m)))
            .map_err(|e| e.with_note("markers belong to line, scatter and radar series"))?;
    }
    if let Some(size) = marker_size {
        ser.put("MarkerSize", Arg::I32(i32::try_from(*size).unwrap_or(5)))?;
    }
    if let Some(on) = smooth {
        ser.put("Smooth", Arg::Bool(*on))
            .map_err(|e| e.with_note("smooth lines belong to line and scatter series"))?;
    }
    if !point_colors.is_empty() {
        let points = ser.call("Points", &[])?.object("Points")?;
        let count = points.int("Count")?;
        if i64::try_from(point_colors.len()).unwrap_or(i64::MAX) > count {
            return Err(OfficeError::InvalidArgument(format!(
                "point_colors: {} colours for {count} points",
                point_colors.len()
            )));
        }
        for (i, c) in point_colors.iter().enumerate() {
            let fill = points
                .call("Item", &[Arg::I32(i32::try_from(i + 1).unwrap_or(1))])?
                .object("Item")?
                .obj("Format")?
                .obj("Fill")?;
            fill.put("Visible", Arg::I32(MSO_TRUE))?;
            let _ = fill.call("Solid", &[]);
            fill.obj("ForeColor")?.put("RGB", Arg::I32(c.bgr()))?;
        }
    }
    if let Some(spec) = labels {
        apply_labels(&ser, spec)?;
    }
    if let Some(t) = trendline {
        add_trendline(&ser, t)?;
    }
    let series_name = ser.string("Name").unwrap_or_default();
    Ok(
        Outcome::at(where_of(Some(&found.sheet), &format!("chart “{}”", found.name))).with(
            ChangeAction::Modified,
            json!({ "sheet": found.sheet, "chart": found.name, "series": series_name }),
            None,
        ),
    )
}

/// `Series.Trendlines.Add(Type, Order, Period, Forward, Backward, Intercept, DisplayEquation,
/// DisplayRSquared)`.
fn add_trendline(series: &Dispatch, t: &TrendlineSpec) -> Result<(), OfficeError> {
    let code = series.val("ChartType").ok().and_then(|v| v.as_i64()).unwrap_or(0);
    if is_pie_code(code) {
        return Err(OfficeError::InvalidArgument(
            "a pie or doughnut series has no trendline".into(),
        ));
    }
    let opt_i = |v: Option<i32>| v.map_or(Arg::Missing, Arg::I32);
    let opt_f = |v: Option<f64>| v.map_or(Arg::Missing, Arg::F64);
    series
        .call("Trendlines", &[])?
        .object("Trendlines")?
        .call(
            "Add",
            &[
                Arg::I32(trendline_code(t.kind)),
                opt_i(t.order.map(i32::from)),
                opt_i(t.period.and_then(|p| i32::try_from(p).ok())),
                opt_f(t.forward),
                opt_f(t.backward),
                Arg::Missing,
                Arg::Bool(t.show_equation),
                Arg::Bool(t.show_r2),
            ],
        )
        .map_err(|e| e.with_note("Excel refused this trendline for the series (a moving average needs more points than its period)"))?;
    Ok(())
}

/// The charts of a sheet (or one chart sheet) for `ReadQuery::Sheets`.
pub(crate) fn charts_json(worksheet: &Dispatch) -> Vec<Value> {
    let Ok(objects) = worksheet.obj("ChartObjects") else {
        return Vec::new();
    };
    (1..=objects.int("Count").unwrap_or(0))
        .filter_map(|i| {
            let object = objects
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                .ok()?
                .object("Item")
                .ok()?;
            let chart = object.obj("Chart").ok()?;
            let mut entry = chart_json(&chart);
            entry["name"] = json!(object.string("Name").unwrap_or_default());
            entry["index"] = json!(i);
            for (member, key) in [
                ("Left", "left_pt"),
                ("Top", "top_pt"),
                ("Width", "width_pt"),
                ("Height", "height_pt"),
            ] {
                if let Some(v) = object.val(member).ok().and_then(|v| v.as_f64()) {
                    entry[key] = json!((v * 10.0).round() / 10.0);
                }
            }
            Some(entry)
        })
        .collect()
}

/// One chart: type, title, legend, series.
pub(crate) fn chart_json(chart: &Dispatch) -> Value {
    let code = chart.val("ChartType").ok().and_then(|v| v.as_i64()).unwrap_or(0);
    let mut out = json!({ "type": type_name(code) });
    if chart.boolean("HasTitle").unwrap_or(false) {
        out["title"] = json!(
            chart
                .obj("ChartTitle")
                .and_then(|t| t.string("Text"))
                .unwrap_or_default()
        );
    }
    out["legend"] = json!(chart.boolean("HasLegend").unwrap_or(false));
    let series: Vec<Value> = all_series(chart)
        .unwrap_or_default()
        .iter()
        .map(|ser| {
            let t = ser.val("ChartType").ok().and_then(|v| v.as_i64()).unwrap_or(0);
            let group = ser.val("AxisGroup").ok().and_then(|v| v.as_i64()).unwrap_or(1);
            let mut entry = json!({
                "name": ser.string("Name").unwrap_or_default(),
                "chart_type": type_name(t),
                "axis": if group == 2 { "secondary" } else { "primary" },
                "values": ser.string("Formula").unwrap_or_default(),
            });
            if ser.boolean("HasDataLabels").unwrap_or(false) {
                let labels = ser
                    .call("DataLabels", &[])
                    .ok()
                    .and_then(|o| o.object("DataLabels").ok());
                let mut l = json!({});
                if let Some(labels) = labels {
                    for (member, key) in [
                        ("ShowValue", "value"),
                        ("ShowPercentage", "percent"),
                        ("ShowCategoryName", "category"),
                    ] {
                        if labels.boolean(member).unwrap_or(false) {
                            l[key] = json!(true);
                        }
                    }
                    if let Ok(f) = labels.string("NumberFormat") {
                        l["number_format"] = json!(f);
                    }
                }
                entry["labels"] = l;
            }
            if let Ok(n) = ser
                .call("Trendlines", &[])
                .and_then(|o| o.object("Trendlines"))
                .and_then(|t| t.int("Count"))
                && n > 0
            {
                entry["trendlines"] = json!(n);
            }
            entry
        })
        .collect();
    out["series"] = json!(series);
    out
}

/// `XlChartType.xlCombination`: what a chart whose series have several types reports.
const XL_COMBINATION: i64 = -4111;

fn type_name(code: i64) -> Value {
    if code == XL_COMBINATION {
        return json!(ChartType::Combo.as_str());
    }
    chart_type_of(code).map_or_else(|| json!(format!("xl{code}")), |t| json!(t.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_chart_type_maps_to_excel_s_own_constant() {
        let code = |name: &str| ChartType::parse(name).map(chart_type_code);
        assert_eq!(code("column"), Ok(Some(51)), "xlColumnClustered");
        assert_eq!(code("  Bar "), Ok(Some(57)));
        assert_eq!(code("饼图"), Ok(Some(5)));
        assert_eq!(code("百分比堆积柱形图"), Ok(Some(53)));
        assert_eq!(code("带数据标记的折线图"), Ok(Some(65)));
        assert_eq!(code("复合饼图"), Ok(Some(68)));
        assert_eq!(code("复合条饼图"), Ok(Some(71)));
        assert_eq!(code("三维饼图"), Ok(Some(-4102)));
        assert_eq!(code("圆环图"), Ok(Some(-4120)));
        assert_eq!(code("散点图"), Ok(Some(-4169)));
        assert_eq!(code("scatter_smooth"), Ok(Some(72)));
        assert_eq!(code("堆积面积图"), Ok(Some(76)));
        assert_eq!(code("填充雷达图"), Ok(Some(82)));
        assert_eq!(code("气泡图"), Ok(Some(15)));
        assert_eq!(code("组合图"), Ok(None), "a combo is several types");
        assert!(
            code("sunburst").is_err(),
            "an unknown name is refused, not drawn as columns"
        );
        for t in ChartType::ALL {
            if let Some(c) = chart_type_code(*t) {
                assert_eq!(chart_type_of(i64::from(c)), Some(*t), "{t}");
            }
        }
        assert!(is_pie_code(5) && is_pie_code(-4120) && is_pie_code(70) && !is_pie_code(51));
    }

    #[test]
    fn label_marker_trendline_and_legend_names_map_to_constants() {
        assert_eq!(label_position_code(LabelPosition::BestFit), 5);
        assert_eq!(label_position_code(LabelPosition::OutsideEnd), 2);
        assert_eq!(label_position_code(LabelPosition::Center), -4108);
        assert_eq!(marker_code(MarkerStyle::Circle), 8);
        assert_eq!(marker_code(MarkerStyle::None), -4142);
        assert_eq!(trendline_code(TrendlineKind::Linear), -4132);
        assert_eq!(trendline_code(TrendlineKind::MovingAverage), 6);
        assert_eq!(trendline_code(TrendlineKind::Polynomial), 3);
        let position = |name: &str| LegendPosition::parse(name).map(legend_position);
        assert_eq!(position("right"), Ok(Some(-4152)));
        assert_eq!(position("Bottom"), Ok(Some(-4107)));
        assert_eq!(position("none"), Ok(None), "“none” means HasLegend=False");
        assert!(position("middle").is_err());
        assert_eq!(
            MSO_ELEMENT_DATA_LABEL_SHOW, 201,
            "msoElementDataLabelShow, not 202 (centre)"
        );
        assert_eq!(axis_group_code(Some(AxisGroup::Secondary)), 2);
        assert_eq!(axis_group_code(None), 1);
    }

    #[test]
    fn format_chart_round_trips_through_serde_and_old_calls_still_parse() {
        let op: EditOp = serde_json::from_value(serde_json::json!({
            "op": "format_chart", "sheet": "Sheet1", "chart": "Chart 2", "chart_type": "line",
            "title": "Trend", "y_title": "Y", "legend": "none", "data_labels": false, "style": -1
        }))
        .expect("parse");
        let json = serde_json::to_string(&op).expect("serialise");
        assert!(
            json.contains("\"chart\":\"Chart 2\""),
            "ShapeRef is untagged: {json}"
        );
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
        assert!(
            !by_index.is_destructive(),
            "formatting a chart never needs approval"
        );
        let e = serde_json::from_value::<EditOp>(serde_json::json!({
            "op": "format_chart", "chart": 1, "legend": "middle"
        }))
        .unwrap_err()
        .to_string();
        assert!(e.contains("middle") && e.contains("bottom"), "{e}");
    }
}
