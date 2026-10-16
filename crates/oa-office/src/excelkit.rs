//! Pure logic of the Excel vocabulary (S2): what the Excel operations can be refused for without
//! a workbook, and the formulas the `statistics` operation writes.
//!
//! The checks run in [`crate::EditOp::validate`], so a malformed call is refused before the
//! approval card and before anything changes; the driver (`oa-office-com/src/excel_*.rs`) only
//! meets calls that make sense. Everything here is OS-independent and tested on every platform.

use serde_json::Value;

use crate::edit::{CellFormat, EditOp, LabelSpec, PivotValue, SeriesSpec, TrendlineSpec};
use crate::vocab::{
    ChartType, CompareOp, ConditionKind, FilterKind, StatMeasure, TrendlineKind, ValidationKind,
};

/// Measures `statistics` writes when none are named.
pub const DEFAULT_MEASURES: &[StatMeasure] = &[
    StatMeasure::Count,
    StatMeasure::Sum,
    StatMeasure::Mean,
    StatMeasure::Median,
    StatMeasure::Stdev,
    StatMeasure::Min,
    StatMeasure::Max,
    StatMeasure::Q1,
    StatMeasure::Q3,
];

/// Most characters of a list validation's items joined by commas (Excel's own limit).
pub const LIST_CHARS_MAX: usize = 255;

/// Check an Excel operation as far as it can be checked without the workbook.
pub fn validate(op: &EditOp) -> Result<(), String> {
    match op {
        EditOp::SetFormula { formula, array, .. } => {
            if formula.trim().is_empty() {
                return Err("set_formula formula is empty".into());
            }
            if *array && !formula.trim_start().starts_with('=') {
                return Err("set_formula array: an array formula starts with “=”".into());
            }
            Ok(())
        }
        EditOp::FormatCells { format, .. } => check_cell_format(format),
        EditOp::Sort { key_column, keys, .. } => check_sort(*key_column, keys),
        EditOp::AutoFilter {
            on,
            field,
            filter,
            values,
            count,
            min,
            max,
            text,
            ..
        } => check_filter(*on, *field, *filter, values, *count, *min, *max, text.as_deref()),
        EditOp::ConditionalFormat {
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
            ..
        } => {
            let looks = fill.is_some() || font_color.is_some() || bold.is_some();
            check_condition(&Condition {
                rule: rule.as_deref(),
                kind: *kind,
                looks,
                colors: colors.len(),
                icons: icons.is_some(),
                count: *count,
                percent: *percent,
                text: text.as_deref(),
                min: *min,
                max: *max,
            })
        }
        EditOp::CreateChart {
            source,
            chart_type,
            anchor,
            name,
            series,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            new_sheet,
            ..
        } => {
            check_create_chart(source.as_deref(), *chart_type, series)?;
            if anchor.is_some() && (left_pt.is_some() || top_pt.is_some()) {
                return Err("create_chart: give anchor or left_pt/top_pt, not both".into());
            }
            if new_sheet.is_some() && (anchor.is_some() || left_pt.is_some() || top_pt.is_some()) {
                return Err(
                    "create_chart: a chart on a new chart sheet fills that sheet; leave anchor, left_pt and top_pt out"
                        .into(),
                );
            }
            check_geometry(*left_pt, *top_pt, *width_pt, *height_pt)?;
            check_name("create_chart name", name.as_deref())?;
            check_name("create_chart new_sheet", new_sheet.as_deref())?;
            if let Some(sheet) = new_sheet {
                check_sheet_name(sheet)?;
            }
            Ok(())
        }
        EditOp::FormatChart {
            chart_type,
            labels,
            y_min,
            y_max,
            y_major_unit,
            gap_width,
            overlap,
            hole_size,
            name,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            ..
        } => {
            if *chart_type == Some(ChartType::Combo) {
                return Err(
                    "format_chart chart_type combo: give each series its type with format_series".into(),
                );
            }
            if let Some(l) = labels {
                check_labels(l)?;
                if l.percent == Some(true) && chart_type.is_some_and(|t| !t.is_pie()) {
                    return Err("labels percent: only pie and doughnut charts show percentages".into());
                }
            }
            if let (Some(lo), Some(hi)) = (y_min, y_max)
                && lo >= hi
            {
                return Err(format!("y_min {lo} must be less than y_max {hi}"));
            }
            for (field, v) in [("y_min", y_min), ("y_max", y_max)] {
                if v.is_some_and(|v| !v.is_finite()) {
                    return Err(format!("{field} must be a number"));
                }
            }
            if let Some(u) = y_major_unit
                && (!u.is_finite() || *u <= 0.0)
            {
                return Err(format!("y_major_unit {u}: must be more than 0"));
            }
            in_range("gap_width", *gap_width, 0, 500)?;
            in_range("overlap", *overlap, -100, 100)?;
            in_range("hole_size", *hole_size, 10, 90)?;
            check_name("format_chart name", name.as_deref())?;
            check_geometry(*left_pt, *top_pt, *width_pt, *height_pt)
        }
        EditOp::FormatSeries {
            chart_type,
            line_width_pt,
            marker_size,
            labels,
            trendline,
            point_colors,
            ..
        } => {
            if *chart_type == Some(ChartType::Combo) {
                return Err("format_series chart_type: one series has one type, not combo".into());
            }
            if let Some(w) = line_width_pt
                && (!w.is_finite() || !(0.25..=1584.0).contains(w))
            {
                return Err(format!("line_width_pt {w} is out of range: 0.25-1584"));
            }
            if let Some(m) = marker_size
                && !(2..=72).contains(m)
            {
                return Err(format!("marker_size {m} is out of range: 2-72"));
            }
            if let Some(l) = labels {
                check_labels(l)?;
            }
            if let Some(t) = trendline {
                check_trendline(t)?;
            }
            if point_colors.len() > 255 {
                return Err("point_colors: at most 255 points".into());
            }
            Ok(())
        }
        EditOp::CreatePivot {
            values,
            rows,
            columns,
            filters,
            dest_cell,
            name,
            group,
            calculated,
            chart,
            ..
        } => {
            if values.is_empty() {
                return Err("create_pivot needs at least one value field".into());
            }
            for f in values
                .iter()
                .map(PivotValue::field)
                .chain(rows.iter().map(String::as_str))
                .chain(columns.iter().map(String::as_str))
                .chain(filters.iter().map(String::as_str))
            {
                if f.trim().is_empty() {
                    return Err("create_pivot: a field name is empty".into());
                }
            }
            if dest_cell.as_deref().is_some_and(|c| c.trim().is_empty()) {
                return Err("create_pivot dest_cell is empty; leave it out for A3".into());
            }
            check_name("create_pivot name", name.as_deref())?;
            for g in group {
                match (g.by.is_empty(), g.step) {
                    (true, None) => {
                        return Err(format!(
                            "create_pivot group {}: give by (days, months, quarters, years) or step",
                            g.field
                        ));
                    }
                    (false, Some(_)) => {
                        return Err(format!(
                            "create_pivot group {}: give by or step, not both",
                            g.field
                        ));
                    }
                    (true, Some(s)) if !s.is_finite() || s <= 0.0 => {
                        return Err(format!(
                            "create_pivot group {}: step must be more than 0",
                            g.field
                        ));
                    }
                    _ => {}
                }
                if !rows.contains(&g.field) && !columns.contains(&g.field) {
                    return Err(format!(
                        "create_pivot group {}: only a row or column field can be grouped",
                        g.field
                    ));
                }
            }
            for c in calculated {
                if c.name.trim().is_empty() || !c.formula.trim_start().starts_with('=') {
                    return Err(
                        "create_pivot calculated: each needs a name and a formula starting with “=”".into(),
                    );
                }
            }
            if *chart == Some(ChartType::Combo) {
                return Err("create_pivot chart: combo is not a pivot chart type".into());
            }
            Ok(())
        }
        EditOp::Statistics {
            source,
            dest,
            percentiles,
            bins,
            ..
        } => {
            if source.trim().is_empty() || dest.trim().is_empty() {
                return Err("statistics needs source and dest".into());
            }
            for p in percentiles {
                if !p.is_finite() || !(0.0..=1.0).contains(p) {
                    return Err(format!(
                        "statistics percentile {p}: give a fraction 0-1 (0.9 = the 90th percentile)"
                    ));
                }
            }
            if bins.iter().any(|b| !b.is_finite()) || bins.windows(2).any(|w| w[0] >= w[1]) {
                return Err("statistics bins: numbers in ascending order, e.g. [60, 70, 80, 90, 100]".into());
            }
            if bins.len() > 200 {
                return Err("statistics bins: at most 200".into());
            }
            Ok(())
        }
        EditOp::DataValidation {
            kind,
            operator,
            values,
            formula1,
            formula2,
            ..
        } => check_validation(*kind, *operator, values, formula1.as_deref(), formula2.as_deref()),
        EditOp::DefineName { name, refers_to, .. } => {
            check_defined_name(name)?;
            if refers_to.trim().is_empty() {
                return Err("define_name refers_to is empty; give an address such as 数据!B2:B101".into());
            }
            Ok(())
        }
        EditOp::DeleteName { name } => check_defined_name(name),
        EditOp::AddSheet { name } => check_sheet_name(name),
        EditOp::RenameSheet { to, .. } => check_sheet_name(to),
        EditOp::FreezePanes { cell, .. } if cell.trim().is_empty() => {
            Err("freeze_panes cell is empty; give the first cell that scrolls, e.g. B2".into())
        }
        _ => crate::pptkit::validate(op),
    }
}

fn in_range(field: &str, v: Option<i32>, lo: i32, hi: i32) -> Result<(), String> {
    match v {
        Some(v) if !(lo..=hi).contains(&v) => Err(format!("{field} {v} is out of range: {lo} to {hi}")),
        _ => Ok(()),
    }
}

fn check_name(field: &str, name: Option<&str>) -> Result<(), String> {
    match name {
        Some(n) if n.trim().is_empty() => Err(format!("{field} is empty; leave it out")),
        Some(n) if n.chars().count() > 255 => Err(format!("{field}: at most 255 characters")),
        _ => Ok(()),
    }
}

/// Positions are 0 or more, sizes more than 0, all at most Excel's 169 056 pt canvas.
fn check_geometry(
    left: Option<f32>,
    top: Option<f32>,
    width: Option<f32>,
    height: Option<f32>,
) -> Result<(), String> {
    const MAX: f32 = 169_056.0;
    for (field, v) in [("left_pt", left), ("top_pt", top)] {
        if let Some(v) = v
            && (!v.is_finite() || !(0.0..=MAX).contains(&v))
        {
            return Err(format!("{field} {v}: 0 or more points"));
        }
    }
    for (field, v) in [("width_pt", width), ("height_pt", height)] {
        if let Some(v) = v
            && (!v.is_finite() || v < 1.0 || v > MAX)
        {
            return Err(format!("{field} {v}: at least 1 point"));
        }
    }
    Ok(())
}

/// A sheet name Excel accepts: 1-31 characters, none of `: \ / ? * [ ]`, not starting or ending
/// with an apostrophe.
pub fn check_sheet_name(name: &str) -> Result<(), String> {
    let n = name.chars().count();
    if name.trim().is_empty()
        || n > 31
        || name.contains([':', '\\', '/', '?', '*', '[', ']'])
        || name.starts_with('\'')
        || name.ends_with('\'')
    {
        return Err(format!(
            "“{name}” cannot be a sheet name (1-31 characters, none of : \\ / ? * [ ], no apostrophe at either end)"
        ));
    }
    if name.eq_ignore_ascii_case("history") {
        return Err("“History” is reserved by Excel; choose another sheet name".into());
    }
    Ok(())
}

/// A defined name Excel accepts: starts with a letter (any script), `_` or `\`; then letters,
/// digits, `_` and `.`; not a cell reference (A1, R1C1); at most 255 characters.
pub fn check_defined_name(name: &str) -> Result<(), String> {
    let bad = || {
        format!(
            "“{name}” cannot be a name: start with a letter or _, then letters, digits, _ or . (no spaces), and it must not look like a cell such as A1 or R1C1"
        )
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(bad());
    };
    if !(first.is_alphabetic() || first == '_' || first == '\\') {
        return Err(bad());
    }
    if !chars.all(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '\\') {
        return Err(bad());
    }
    if name.chars().count() > 255 || looks_like_cell(name) {
        return Err(bad());
    }
    let lower = name.to_ascii_lowercase();
    if lower == "r" || lower == "c" {
        return Err(bad());
    }
    Ok(())
}

/// `A1`, `XFD1048576`, `R1C1`, `R2`, `C3`: what Excel reads as a reference rather than a name.
fn looks_like_cell(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let letters: String = upper.chars().take_while(char::is_ascii_alphabetic).collect();
    let rest = &upper[letters.len()..];
    let a1 = (1..=3).contains(&letters.len()) && !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    let r1c1 = {
        let mut s = upper.as_str();
        let mut ok = false;
        if let Some(r) = s.strip_prefix('R') {
            let digits = r.chars().take_while(char::is_ascii_digit).count();
            s = &r[digits..];
            ok = true;
        }
        if let Some(c) = s.strip_prefix('C') {
            let digits = c.chars().take_while(char::is_ascii_digit).count();
            s = &c[digits..];
            ok = true;
        }
        ok && s.is_empty()
    };
    a1 || r1c1
}

fn check_cell_format(format: &CellFormat) -> Result<(), String> {
    format.validate()
}

fn check_sort(key_column: Option<u32>, keys: &[crate::edit::SortKey]) -> Result<(), String> {
    match (key_column, keys.is_empty()) {
        (Some(_), false) => Err("sort: give key_column or keys, not both".into()),
        (None, true) => Err("sort: give key_column (1 = the range's first column) or keys".into()),
        (Some(0), _) => Err("sort key_column 0: columns count from 1 (1 = the range's first column)".into()),
        _ => {
            if keys.iter().any(|k| k.column == 0) {
                return Err("sort keys: columns count from 1 (1 = the range's first column)".into());
            }
            if keys.len() > 64 {
                return Err("sort keys: at most 64".into());
            }
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)] // one argument per AutoFilter field
fn check_filter(
    on: bool,
    field: Option<u32>,
    filter: Option<FilterKind>,
    values: &[String],
    count: Option<u32>,
    min: Option<f64>,
    max: Option<f64>,
    text: Option<&str>,
) -> Result<(), String> {
    let criteria = !values.is_empty() || count.is_some() || min.is_some() || max.is_some() || text.is_some();
    let Some(kind) = filter else {
        if field.is_some() || criteria {
            return Err(
                "auto_filter: give filter (values, top, bottom, between, contains …) with field".into(),
            );
        }
        return Ok(());
    };
    if !on {
        return Err("auto_filter on false removes the filter; leave filter out".into());
    }
    match field {
        None => return Err("auto_filter: give field, the column inside the range (1 = first)".into()),
        Some(0) => return Err("auto_filter field 0: columns count from 1".into()),
        _ => {}
    }
    let need = |ok: bool, what: &str| {
        if ok {
            Ok(())
        } else {
            Err(format!("auto_filter filter {kind}: give {what}"))
        }
    };
    match kind {
        FilterKind::Values => need(!values.is_empty(), "values"),
        FilterKind::Top | FilterKind::Bottom => need(count.is_some_and(|c| c >= 1), "count"),
        FilterKind::TopPercent | FilterKind::BottomPercent => need(
            count.is_some_and(|c| (1..=100).contains(&c)),
            "count (1-100 percent)",
        ),
        FilterKind::AboveAverage | FilterKind::BelowAverage => Ok(()),
        FilterKind::Between => match (min, max) {
            (Some(lo), Some(hi)) if lo <= hi => Ok(()),
            (Some(_), Some(_)) => Err("auto_filter between: min must not exceed max".into()),
            _ => Err("auto_filter filter between: give min and max".into()),
        },
        FilterKind::Greater => need(min.is_some(), "min"),
        FilterKind::Less => need(max.is_some(), "max"),
        FilterKind::Contains | FilterKind::Equals => need(text.is_some_and(|t| !t.is_empty()), "text"),
    }
}

/// The fields of a conditional format that matter for its check.
struct Condition<'a> {
    rule: Option<&'a str>,
    kind: Option<ConditionKind>,
    looks: bool,
    colors: usize,
    icons: bool,
    count: Option<u32>,
    percent: bool,
    text: Option<&'a str>,
    min: Option<f64>,
    max: Option<f64>,
}

fn check_condition(c: &Condition<'_>) -> Result<(), String> {
    let kind = match (c.rule, c.kind) {
        (Some(_), Some(_)) => return Err("conditional_format: give rule or kind, not both".into()),
        (None, None) => {
            return Err(
                "conditional_format: give rule (\">100\", \"=$B2>0\") or kind (color_scale, data_bar, icon_set, duplicates, top …)"
                    .into(),
            );
        }
        (Some(r), None) => {
            if r.trim().is_empty() {
                return Err("conditional_format rule is empty".into());
            }
            if c.colors > 0
                || c.icons
                || c.count.is_some()
                || c.text.is_some()
                || c.min.is_some()
                || c.max.is_some()
            {
                return Err(
                    "conditional_format: a rule takes fill, font_color and bold only (colors, icons, count, text, min and max belong to a kind)"
                        .into(),
                );
            }
            return Ok(());
        }
        (None, Some(k)) => k,
    };
    let visual = matches!(
        kind,
        ConditionKind::ColorScale | ConditionKind::DataBar | ConditionKind::IconSet
    );
    if visual && c.looks {
        return Err(format!(
            "conditional_format {kind}: fill, font_color and bold do not apply (use colors / icons)"
        ));
    }
    match kind {
        ConditionKind::ColorScale if ![0, 2, 3].contains(&c.colors) => {
            return Err("color_scale colors: 2 (low, high) or 3 (low, mid, high)".into());
        }
        ConditionKind::DataBar if c.colors > 1 => return Err("data_bar colors: one bar colour".into()),
        _ if !matches!(kind, ConditionKind::ColorScale | ConditionKind::DataBar) && c.colors > 0 => {
            return Err(format!(
                "conditional_format {kind}: colors belong to color_scale and data_bar"
            ));
        }
        _ => {}
    }
    if c.icons && kind != ConditionKind::IconSet {
        return Err("conditional_format: icons belong to icon_set".into());
    }
    let top = matches!(kind, ConditionKind::Top | ConditionKind::Bottom);
    if (c.count.is_some() || c.percent) && !top {
        return Err("conditional_format: count and percent belong to top and bottom".into());
    }
    if let Some(n) = c.count
        && (n == 0 || (c.percent && n > 100) || n > 1000)
    {
        return Err(format!(
            "conditional_format count {n}: 1-1000 items or 1-100 percent"
        ));
    }
    match kind {
        ConditionKind::TextContains if c.text.is_none_or(str::is_empty) => {
            Err("conditional_format text_contains: give text".into())
        }
        ConditionKind::Between => match (c.min, c.max) {
            (Some(lo), Some(hi)) if lo <= hi => Ok(()),
            (Some(_), Some(_)) => Err("conditional_format between: min must not exceed max".into()),
            _ => Err("conditional_format between: give min and max".into()),
        },
        _ if c.text.is_some() && kind != ConditionKind::TextContains => {
            Err("conditional_format: text belongs to text_contains".into())
        }
        _ if (c.min.is_some() || c.max.is_some()) && kind != ConditionKind::Between => {
            Err("conditional_format: min and max belong to between".into())
        }
        _ => Ok(()),
    }
}

fn check_create_chart(
    source: Option<&str>,
    chart_type: ChartType,
    series: &[SeriesSpec],
) -> Result<(), String> {
    if source.is_none_or(|s| s.trim().is_empty()) && series.is_empty() {
        return Err("create_chart: give source (e.g. A1:B7) or series".into());
    }
    if series.len() > 255 {
        return Err("create_chart: at most 255 series".into());
    }
    for (i, s) in series.iter().enumerate() {
        crate::edit::check_series_address(&format!("series {} values", i + 1), &s.values)?;
        if let Some(x) = &s.x_values {
            crate::edit::check_series_address(&format!("series {} x_values", i + 1), x)?;
        }
        if s.chart_type == Some(ChartType::Combo) {
            return Err(format!(
                "series {}: chart_type combo is for the whole chart",
                i + 1
            ));
        }
        let own = s.chart_type.unwrap_or(chart_type);
        if own.is_pie() && s.axis == Some(crate::vocab::AxisGroup::Secondary) {
            return Err(format!(
                "series {}: a pie or doughnut has no secondary axis",
                i + 1
            ));
        }
    }
    if chart_type == ChartType::Combo {
        if series.len() < 2 || series.iter().any(|s| s.chart_type.is_none()) {
            return Err(
                "create_chart combo: give two or more series, each with its own chart_type (e.g. column and line)"
                    .into(),
            );
        }
        if series.iter().any(|s| s.chart_type.is_some_and(ChartType::is_pie)) {
            return Err("create_chart combo: pie and doughnut series cannot be combined".into());
        }
    }
    Ok(())
}

fn check_labels(l: &LabelSpec) -> Result<(), String> {
    if l.is_empty() {
        return Err(
            "labels is empty; give value, percent, category, series_name, number_format or position".into(),
        );
    }
    if l.number_format.as_deref().is_some_and(|f| f.trim().is_empty()) {
        return Err("labels number_format is empty".into());
    }
    Ok(())
}

fn check_trendline(t: &TrendlineSpec) -> Result<(), String> {
    match (t.kind, t.order, t.period) {
        (TrendlineKind::Polynomial, None, _) => Err("trendline polynomial: give order 2-6".into()),
        (TrendlineKind::Polynomial, Some(o), _) if !(2..=6).contains(&o) => {
            Err(format!("trendline order {o} is out of range: 2-6"))
        }
        (TrendlineKind::MovingAverage, _, None) => {
            Err("trendline moving_average: give period (2 or more)".into())
        }
        (TrendlineKind::MovingAverage, _, Some(p)) if p < 2 => {
            Err(format!("trendline period {p}: at least 2"))
        }
        (k, Some(_), _) if k != TrendlineKind::Polynomial => {
            Err("trendline order belongs to polynomial".into())
        }
        (k, _, Some(_)) if k != TrendlineKind::MovingAverage => {
            Err("trendline period belongs to moving_average".into())
        }
        _ => {
            for (field, v) in [("forward", t.forward), ("backward", t.backward)] {
                if v.is_some_and(|v| !v.is_finite() || v < 0.0) {
                    return Err(format!("trendline {field}: 0 or more periods"));
                }
            }
            if t.kind == TrendlineKind::MovingAverage && (t.show_equation || t.show_r2) {
                return Err("a moving average has no equation or R²".into());
            }
            Ok(())
        }
    }
}

fn check_validation(
    kind: ValidationKind,
    operator: Option<CompareOp>,
    values: &[String],
    formula1: Option<&str>,
    formula2: Option<&str>,
) -> Result<(), String> {
    let two = matches!(operator, Some(CompareOp::Between | CompareOp::NotBetween));
    match kind {
        ValidationKind::Any => {
            if operator.is_some() || !values.is_empty() || formula1.is_some() || formula2.is_some() {
                return Err("data_validation any removes the validation; leave the other fields out".into());
            }
            Ok(())
        }
        ValidationKind::List => {
            if operator.is_some() || formula2.is_some() {
                return Err("data_validation list takes values or formula1 only".into());
            }
            match (values.is_empty(), formula1) {
                (true, None) => Err(
                    "data_validation list: give values ([\"是\",\"否\"]) or formula1 (\"=$H$2:$H$9\")".into(),
                ),
                (false, Some(_)) => Err("data_validation list: give values or formula1, not both".into()),
                (false, None) => {
                    if values.iter().any(|v| v.contains(',') || v.trim().is_empty()) {
                        return Err(
                            "data_validation list values: no empty items and no commas inside an item (use a range in formula1 instead)"
                                .into(),
                        );
                    }
                    let joined: usize = values.iter().map(|v| v.chars().count() + 1).sum();
                    if joined > LIST_CHARS_MAX {
                        return Err(format!(
                            "data_validation list values: {joined} characters; Excel keeps at most {LIST_CHARS_MAX} — put the items in cells and give formula1 \"=$H$2:$H$40\""
                        ));
                    }
                    Ok(())
                }
                (true, Some(f)) if f.trim().is_empty() => Err("data_validation formula1 is empty".into()),
                _ => Ok(()),
            }
        }
        ValidationKind::Custom => {
            if operator.is_some() || formula2.is_some() || !values.is_empty() {
                return Err("data_validation custom takes formula1 only".into());
            }
            match formula1 {
                Some(f) if f.trim_start().starts_with('=') => Ok(()),
                _ => Err("data_validation custom: give formula1, a formula starting with “=” that is TRUE for a valid entry".into()),
            }
        }
        _ => {
            if !values.is_empty() {
                return Err(format!("data_validation {kind}: values belong to list"));
            }
            let Some(op) = operator else {
                return Err(format!(
                    "data_validation {kind}: give operator (between, greater_equal …) and formula1"
                ));
            };
            if formula1.is_none_or(|f| f.trim().is_empty()) {
                return Err(format!("data_validation {kind}: give formula1"));
            }
            match (two, formula2) {
                (true, None) => Err(format!("data_validation {op}: give formula2 too")),
                (false, Some(_)) => Err(format!(
                    "data_validation {op}: formula2 belongs to between and not_between"
                )),
                _ => Ok(()),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Dates in values
// ---------------------------------------------------------------------------

/// What a number format shows a number as, when it is a date or a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateKind {
    /// A date (`yyyy-mm-dd`).
    Date,
    /// A date and a time (`yyyy-mm-dd hh:mm:ss`).
    DateTime,
    /// A time of day (`hh:mm:ss`).
    Time,
}

/// Whether an Excel number format code (`NumberFormat`, English codes) shows dates or times:
/// quoted text, `[…]` parts (colours, locales) and escaped characters do not count.
pub fn date_kind(format: &str) -> Option<DateKind> {
    let mut plain = String::new();
    let mut chars = format.chars();
    let mut in_quote = false;
    let mut in_bracket = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => in_quote = !in_quote,
            _ if in_quote => {}
            '[' => in_bracket = true,
            ']' => in_bracket = false,
            _ if in_bracket => {}
            '\\' | '_' | '*' => {
                chars.next();
            }
            _ => plain.push(c.to_ascii_lowercase()),
        }
    }
    if plain == "general" || plain.contains("general") {
        return None;
    }
    let date = plain.contains('y') || plain.contains('d');
    let time = plain.contains('h') || plain.contains('s') || plain.contains("am/pm");
    match (date, time) {
        (true, true) => Some(DateKind::DateTime),
        (true, false) => Some(DateKind::Date),
        (false, true) => Some(DateKind::Time),
        // "mmm" alone is a month name: a date too.
        (false, false) if plain.contains("mmm") => Some(DateKind::Date),
        _ => None,
    }
}

/// An Excel date serial (1900 system: 1 = 1900-01-01, Excel's phantom 1900-02-29 is 60) as text.
pub fn serial_to_text(serial: f64, kind: DateKind) -> Option<String> {
    if !serial.is_finite() || serial < 0.0 || serial >= 2_958_466.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)] // checked to be within Excel's date range
    let days = serial.floor() as i64;
    let seconds = ((serial - serial.floor()) * 86_400.0).round() as i64;
    let (days, seconds) = if seconds >= 86_400 {
        (days + 1, 0)
    } else {
        (days, seconds)
    };
    let date = match days {
        60 => "1900-02-29".to_owned(),
        0 => "1900-01-00".to_owned(),
        d => {
            // Days since 1970-01-01: serial 25569 is 1970-01-01; below 60 Excel is one day ahead.
            let from_epoch = if d < 60 { d - 25_568 } else { d - 25_569 };
            let (y, m, dd) = civil_from_days(from_epoch);
            format!("{y:04}-{m:02}-{dd:02}")
        }
    };
    let time = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        (seconds / 60) % 60,
        seconds % 60
    );
    Some(match kind {
        DateKind::Date => date,
        DateKind::DateTime => format!("{date} {time}"),
        DateKind::Time => time,
    })
}

/// Year, month, day of a count of days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ---------------------------------------------------------------------------
// Text inside cells
// ---------------------------------------------------------------------------

/// The lines of a cell's text as `(start, len)` in characters, without the line breaks (Excel
/// breaks a line in a cell with "\n"; a "\r" before it is not part of the line).
pub fn cell_lines(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut len = 0usize;
    let mut cr = false;
    for c in text.chars() {
        if c == '\n' {
            out.push((start, if cr { len - 1 } else { len }));
            start += len + 1;
            len = 0;
            cr = false;
        } else {
            len += 1;
            cr = c == '\r';
        }
    }
    out.push((start, if cr { len - 1 } else { len }));
    out
}

/// Where a text target lands in a block of cells: `(cell, start, len)` in characters, `cell`
/// indexing `cells` (`(label, text)` in reading order, row by row; empty cells left out).
///
/// Refinements apply inside each cell: `paragraph` is a line of the cell, `find` searches the
/// cells in reading order — occurrence n counts every match, several in one cell each — and
/// `chars` counts inside what the steps before selected (a match, a line, or the cell). Sentences
/// and words are not Excel's: they are refused.
pub fn plan_cell_spans(
    cells: &[(String, String)],
    span: &crate::textspan::TextSpan,
) -> Result<Vec<(usize, usize, usize)>, String> {
    if span.sentence.is_some() || span.word.is_some() {
        return Err(
            "Excel: sentence and word do not apply inside a cell; use find, paragraph (a line of the cell) or chars"
                .into(),
        );
    }
    // The base of every cell: the whole text or one line of it.
    let mut bases: Vec<(usize, usize, usize)> = Vec::new();
    for (i, (label, text)) in cells.iter().enumerate() {
        let whole = (0, text.chars().count());
        let base = match span.paragraph {
            None => Some(whole),
            Some(p) => {
                let lines = cell_lines(text);
                let line = usize::try_from(p)
                    .ok()
                    .and_then(|p| lines.get(p.wrapping_sub(1)))
                    .copied();
                if line.is_none() && span.find.is_none() {
                    return Err(format!(
                        "{label} has {} line{}; paragraph {p} asked",
                        lines.len(),
                        if lines.len() == 1 { "" } else { "s" }
                    ));
                }
                line
            }
        };
        if let Some((start, len)) = base {
            bases.push((i, start, len));
        }
    }
    let narrowed: Vec<(usize, usize, usize)> = match &span.find {
        None => bases,
        Some(find) => {
            let mut hits = Vec::new();
            for (i, start, len) in bases {
                let text: String = cells[i].1.chars().skip(start).take(len).collect();
                for (s, l) in crate::textspan::find_all(&text, &find.text, find.match_case, find.whole_word) {
                    hits.push((i, start + s, l));
                }
            }
            let picked = crate::textspan::select_hits(hits.len(), find)?;
            picked.into_iter().filter_map(|k| hits.get(k).copied()).collect()
        }
    };
    let Some(chars) = span.chars else {
        return Ok(narrowed);
    };
    narrowed
        .into_iter()
        .map(|(i, start, len)| {
            let begin = usize::try_from(chars.start).unwrap_or(usize::MAX);
            let count = usize::try_from(chars.len).unwrap_or(usize::MAX);
            match begin.checked_add(count) {
                Some(end) if end <= len => Ok((i, start + begin, count)),
                _ => Err(format!(
                    "chars {}..{}: {} selects {len} characters there",
                    chars.start,
                    u64::from(chars.start) + u64::from(chars.len),
                    cells[i].0
                )),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// References
// ---------------------------------------------------------------------------

/// `C2:C101` → `$C$2:$C$101` (each cell part made absolute; whole columns `C:C` and rows `2:5`
/// too). `None` for anything that is not a plain A1 reference.
pub fn absolute(address: &str) -> Option<String> {
    let parts: Vec<&str> = address.trim().split(':').collect();
    if parts.is_empty() || parts.len() > 2 {
        return None;
    }
    let mut out = Vec::new();
    for p in parts {
        let p = p.trim().replace('$', "");
        let letters: String = p.chars().take_while(char::is_ascii_alphabetic).collect();
        let digits = &p[letters.len()..];
        if !digits.chars().all(|c| c.is_ascii_digit()) || (letters.is_empty() && digits.is_empty()) {
            return None;
        }
        if letters.len() > 3 {
            return None;
        }
        let mut part = String::new();
        if !letters.is_empty() {
            part.push('$');
            part.push_str(&letters.to_ascii_uppercase());
        }
        if !digits.is_empty() {
            part.push('$');
            part.push_str(digits);
        }
        out.push(part);
    }
    Some(out.join(":"))
}

/// A reference as a formula refers to it from anywhere: `数据!C2:C13` or `C2:C13` on
/// `default_sheet` → `='数据'!$C$2:$C$13`. A reference that is not a plain address (a name) is
/// kept as it is behind "=".
pub fn series_formula(reference: &str, default_sheet: &str) -> String {
    let (sheet, address) = split_sheet(reference);
    let sheet = sheet.unwrap_or_else(|| default_sheet.to_owned());
    match absolute(address) {
        Some(abs) => format!("={}", sheet_ref(&sheet, &abs)),
        None => format!("={}", reference.trim()),
    }
}

/// `28` → `AB`.
pub fn column_letters(mut column: u32) -> String {
    let mut out = Vec::new();
    while column > 0 {
        let rem = (column - 1) % 26;
        out.push(b'A' + u8::try_from(rem).unwrap_or(0));
        column = (column - 1) / 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `'数据'!$B$2:$B$101`: a sheet-qualified reference that works in any formula (the sheet name is
/// always quoted, apostrophes doubled).
pub fn sheet_ref(sheet: &str, absolute_address: &str) -> String {
    format!("'{}'!{absolute_address}", sheet.replace('\'', "''"))
}

/// Split `数据!B2:B9` / `'My data'!B2` into the sheet and the address; `None` for the sheet when
/// the reference names none.
pub fn split_sheet(reference: &str) -> (Option<String>, &str) {
    let r = reference.trim();
    match r.rfind('!') {
        Some(at) => {
            let sheet = r[..at].trim();
            let sheet = sheet
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .map_or_else(|| sheet.to_owned(), |s| s.replace("''", "'"));
            (Some(sheet), r[at + 1..].trim())
        }
        None => (None, r),
    }
}

// ---------------------------------------------------------------------------
// statistics
// ---------------------------------------------------------------------------

/// One column of `statistics` input: its label and its data as a sheet-qualified reference.
#[derive(Clone, Debug, PartialEq)]
pub struct StatColumn {
    /// Header text (or the address when there is no header).
    pub label: String,
    /// `'数据'!$B$2:$B$101`.
    pub reference: String,
}

/// The label of a measure.
pub fn measure_label(m: StatMeasure, english: bool) -> &'static str {
    let (zh, en) = match m {
        StatMeasure::Count => ("计数", "Count"),
        StatMeasure::Sum => ("求和", "Sum"),
        StatMeasure::Mean => ("平均值", "Mean"),
        StatMeasure::Median => ("中位数", "Median"),
        StatMeasure::Mode => ("众数", "Mode"),
        StatMeasure::Stdev => ("标准差", "Std. dev."),
        StatMeasure::StdevP => ("总体标准差", "Std. dev. (population)"),
        StatMeasure::Var => ("方差", "Variance"),
        StatMeasure::VarP => ("总体方差", "Variance (population)"),
        StatMeasure::Min => ("最小值", "Min"),
        StatMeasure::Max => ("最大值", "Max"),
        StatMeasure::Range => ("极差", "Range"),
        StatMeasure::Q1 => ("第一四分位数", "Q1"),
        StatMeasure::Q3 => ("第三四分位数", "Q3"),
        StatMeasure::Iqr => ("四分位距", "IQR"),
        StatMeasure::Skew => ("偏度", "Skewness"),
        StatMeasure::Kurt => ("峰度", "Kurtosis"),
        StatMeasure::Cv => ("变异系数", "CV"),
    };
    if english { en } else { zh }
}

/// The live formula of a measure over `r` (a reference).
pub fn measure_formula(m: StatMeasure, r: &str) -> String {
    match m {
        StatMeasure::Count => format!("=COUNT({r})"),
        StatMeasure::Sum => format!("=SUM({r})"),
        StatMeasure::Mean => format!("=AVERAGE({r})"),
        StatMeasure::Median => format!("=MEDIAN({r})"),
        StatMeasure::Mode => format!("=MODE.SNGL({r})"),
        StatMeasure::Stdev => format!("=STDEV.S({r})"),
        StatMeasure::StdevP => format!("=STDEV.P({r})"),
        StatMeasure::Var => format!("=VAR.S({r})"),
        StatMeasure::VarP => format!("=VAR.P({r})"),
        StatMeasure::Min => format!("=MIN({r})"),
        StatMeasure::Max => format!("=MAX({r})"),
        StatMeasure::Range => format!("=MAX({r})-MIN({r})"),
        StatMeasure::Q1 => format!("=QUARTILE.INC({r},1)"),
        StatMeasure::Q3 => format!("=QUARTILE.INC({r},3)"),
        StatMeasure::Iqr => format!("=QUARTILE.INC({r},3)-QUARTILE.INC({r},1)"),
        StatMeasure::Skew => format!("=SKEW({r})"),
        StatMeasure::Kurt => format!("=KURT({r})"),
        StatMeasure::Cv => format!("=STDEV.S({r})/AVERAGE({r})"),
    }
}

/// A number as Excel and a person write it: `10`, `0.25`, `-3.5`.
pub fn number_text(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        #[allow(clippy::cast_possible_truncation)] // integral and in range
        return format!("{}", v as i64);
    }
    format!("{v}")
}

/// The block `statistics` writes, row by row, with its top-left cell at (`column`, `row`)
/// (1-based): a header row, one row per measure and percentile, and with `bins` a blank row, a
/// header and one COUNTIFS row per bin plus one for the values above the last bin. Formulas start
/// with "="; bin bounds are numbers the count formulas refer to, so a changed bound recounts.
pub fn stats_block(
    columns: &[StatColumn],
    measures: &[StatMeasure],
    percentiles: &[f64],
    bins: &[f64],
    english: bool,
    column: u32,
    row: u32,
) -> Vec<Vec<Value>> {
    let measures = if measures.is_empty() {
        DEFAULT_MEASURES
    } else {
        measures
    };
    let mut out: Vec<Vec<Value>> = Vec::new();
    let mut header = vec![Value::from(if english { "Statistic" } else { "统计量" })];
    header.extend(columns.iter().map(|c| Value::from(c.label.clone())));
    out.push(header);
    for m in measures {
        let mut line = vec![Value::from(measure_label(*m, english))];
        line.extend(
            columns
                .iter()
                .map(|c| Value::from(measure_formula(*m, &c.reference))),
        );
        out.push(line);
    }
    for p in percentiles {
        let pct = number_text(p * 100.0);
        let label = if english {
            format!("P{pct}")
        } else {
            format!("第{pct}百分位数")
        };
        let mut line = vec![Value::from(label)];
        line.extend(
            columns
                .iter()
                .map(|c| Value::from(format!("=PERCENTILE.INC({},{})", c.reference, number_text(*p)))),
        );
        out.push(line);
    }
    if bins.is_empty() {
        return out;
    }
    let width = columns.len() + 1;
    out.push(vec![Value::Null; width]);
    let mut head = vec![Value::from(if english {
        "Bin (≤)"
    } else {
        "分组上限(≤)"
    })];
    head.extend(columns.iter().map(|c| {
        Value::from(if english {
            format!("{} count", c.label)
        } else {
            format!("{} 频数", c.label)
        })
    }));
    out.push(head);
    let letters = column_letters(column);
    for (i, bin) in bins.iter().enumerate() {
        // The row this bin lands on, 1-based in the sheet.
        let this_row = row + u32::try_from(out.len()).unwrap_or(0);
        let here = format!("${letters}${this_row}");
        let mut line = vec![Value::from(*bin)];
        for c in columns {
            let r = &c.reference;
            let formula = if i == 0 {
                format!("=COUNTIFS({r},\"<=\"&{here})")
            } else {
                let prev = format!("${letters}${}", this_row - 1);
                format!("=COUNTIFS({r},\">\"&{prev},{r},\"<=\"&{here})")
            };
            line.push(Value::from(formula));
        }
        out.push(line);
    }
    let last_row = row + u32::try_from(out.len()).unwrap_or(0) - 1;
    let last = format!("${letters}${last_row}");
    let more = number_text(*bins.last().unwrap_or(&0.0));
    let mut tail = vec![Value::from(format!(">{more}"))];
    tail.extend(
        columns
            .iter()
            .map(|c| Value::from(format!("=COUNTIFS({},\">\"&{last})", c.reference))),
    );
    out.push(tail);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn op(v: serde_json::Value) -> EditOp {
        serde_json::from_value(v).unwrap_or_else(|e| panic!("{e}"))
    }

    fn refused(v: serde_json::Value, why: &str) {
        let e = op(v.clone()).validate().unwrap_err();
        assert!(e.contains(why), "{v}: {e}");
    }

    #[test]
    fn chart_calls_are_checked_before_the_workbook() {
        let ok = [
            json!({ "op": "create_chart", "source": "A1:B7", "chart_type": "饼图" }),
            json!({ "op": "create_chart", "chart_type": "combo", "series": [
                { "name": "销售额", "values": "B2:B13", "x_values": "A2:A13", "chart_type": "column" },
                { "name": "=数据!$C$1", "values": "数据!C2:C13", "chart_type": "line_markers", "axis": "secondary" }
            ], "name": "销售与增长", "width_pt": 480, "height_pt": 288, "left_pt": 300, "top_pt": 10 }),
            json!({ "op": "create_chart", "source": "A1:C13", "chart_type": "stacked_column_100", "plot_by": "rows", "new_sheet": "图表1" }),
            json!({ "op": "format_chart", "chart": "销售与增长", "labels": { "percent": true, "number_format": "0.0%", "position": "best_fit" } }),
            json!({ "op": "format_chart", "chart": 1, "axis": "secondary", "y_min": 0, "y_max": 1, "y_number_format": "0%", "gap_width": 50, "overlap": 0, "gridlines": false }),
            json!({ "op": "format_series", "chart": 1, "series": 2, "marker": "circle", "smooth": true, "trendline": { "kind": "linear", "show_r2": true } }),
            json!({ "op": "format_series", "chart": 1, "series": "销售额", "point_colors": ["red", "#00B050"], "labels": { "value": true } }),
        ];
        for raw in ok {
            assert_eq!(op(raw.clone()).validate(), Ok(()), "{raw}");
        }
        refused(
            json!({ "op": "create_chart", "chart_type": "pie" }),
            "give source",
        );
        refused(
            json!({ "op": "create_chart", "chart_type": "combo", "series": [{ "values": "B2:B9" }, { "values": "C2:C9", "chart_type": "line" }] }),
            "each with its own chart_type",
        );
        refused(
            json!({ "op": "create_chart", "chart_type": "pie", "series": [{ "values": "B2:B9", "axis": "secondary" }] }),
            "no secondary axis",
        );
        refused(
            json!({ "op": "create_chart", "source": "A1:B2", "chart_type": "line", "series": [{ "values": "=B2:B9" }] }),
            "without “=”",
        );
        refused(
            json!({ "op": "create_chart", "source": "A1:B2", "chart_type": "line", "anchor": "E2", "left_pt": 10 }),
            "not both",
        );
        refused(
            json!({ "op": "create_chart", "source": "A1:B2", "chart_type": "line", "width_pt": 0 }),
            "at least 1",
        );
        refused(
            json!({ "op": "format_chart", "chart": 1, "chart_type": "line", "labels": { "percent": true } }),
            "only pie",
        );
        refused(
            json!({ "op": "format_chart", "chart": 1, "labels": {} }),
            "labels is empty",
        );
        refused(
            json!({ "op": "format_chart", "chart": 1, "y_min": 5, "y_max": 1 }),
            "less than",
        );
        refused(
            json!({ "op": "format_chart", "chart": 1, "gap_width": 900 }),
            "0 to 500",
        );
        refused(
            json!({ "op": "format_series", "chart": 1, "series": 1, "trendline": { "kind": "polynomial" } }),
            "order 2-6",
        );
        refused(
            json!({ "op": "format_series", "chart": 1, "series": 1, "trendline": { "kind": "linear", "period": 3 } }),
            "belongs to moving_average",
        );
        refused(
            json!({ "op": "format_series", "chart": 1, "series": 1, "marker_size": 100 }),
            "2-72",
        );
    }

    #[test]
    fn data_operations_are_checked_too() {
        let ok = [
            json!({ "op": "sort", "address": "A1:D20", "keys": [{ "column": 1 }, { "column": 3, "descending": true }] }),
            json!({ "op": "auto_filter", "address": "A1:D200", "field": 2, "filter": "values", "values": ["华东", "华南"] }),
            json!({ "op": "auto_filter", "address": "A1:D200", "field": 4, "filter": "top", "count": 5 }),
            json!({ "op": "auto_filter", "address": "A1:D200", "field": 4, "filter": "between", "min": 10, "max": 20 }),
            json!({ "op": "auto_filter", "address": "A1:D200", "on": false }),
            json!({ "op": "conditional_format", "address": "C2:C20", "rule": "=失败", "fill": "黄色" }),
            json!({ "op": "conditional_format", "address": "C2:C20", "kind": "color_scale", "colors": ["red", "yellow", "green"] }),
            json!({ "op": "conditional_format", "address": "C2:C20", "kind": "icon_set", "icons": "3_arrows" }),
            json!({ "op": "conditional_format", "address": "C2:C20", "kind": "top", "count": 10, "percent": true }),
            json!({ "op": "conditional_format", "address": "A2:A99", "kind": "duplicates", "fill": "#FFC7CE" }),
            json!({ "op": "data_validation", "address": "C2:C9", "kind": "list", "values": ["是", "否"] }),
            json!({ "op": "data_validation", "address": "D2:D9", "kind": "whole", "operator": "between", "formula1": "1", "formula2": "100", "error_message": "1-100" }),
            json!({ "op": "data_validation", "address": "D2:D9", "kind": "any" }),
            json!({ "op": "define_name", "name": "销售额", "refers_to": "数据!C2:C101" }),
            json!({ "op": "delete_name", "name": "_old.v1" }),
            json!({ "op": "statistics", "source": "B1:C101", "dest": "F1", "percentiles": [0.1, 0.9], "bins": [60, 70, 80] }),
            json!({ "op": "create_pivot", "source": "A1:D200", "dest_sheet": "汇总", "rows": ["日期"], "values": ["金额", { "field": "金额", "show_as": "percent_of_total" }], "group": [{ "field": "日期", "by": ["months", "quarters"] }], "calculated": [{ "name": "单价", "formula": "=金额/数量" }], "chart": "column" }),
            json!({ "op": "set_formula", "address": "F2:F7", "formula": "=FREQUENCY(B2:B101,E2:E6)", "array": true }),
        ];
        for raw in ok {
            assert_eq!(op(raw.clone()).validate(), Ok(()), "{raw}");
        }
        refused(json!({ "op": "sort", "address": "A1:B2" }), "key_column");
        refused(
            json!({ "op": "sort", "address": "A1:B2", "key_column": 1, "keys": [{ "column": 2 }] }),
            "not both",
        );
        refused(
            json!({ "op": "auto_filter", "address": "A1:B2", "field": 1 }),
            "give filter",
        );
        refused(
            json!({ "op": "auto_filter", "address": "A1:B2", "field": 1, "filter": "values" }),
            "give values",
        );
        refused(
            json!({ "op": "auto_filter", "address": "A1:B2", "filter": "top", "count": 3 }),
            "give field",
        );
        refused(
            json!({ "op": "conditional_format", "address": "A1" }),
            "give rule",
        );
        refused(
            json!({ "op": "conditional_format", "address": "A1", "rule": ">1", "kind": "top" }),
            "not both",
        );
        refused(
            json!({ "op": "conditional_format", "address": "A1", "kind": "color_scale", "colors": ["red"] }),
            "2 (low, high)",
        );
        refused(
            json!({ "op": "conditional_format", "address": "A1", "kind": "data_bar", "fill": "red" }),
            "do not apply",
        );
        refused(
            json!({ "op": "conditional_format", "address": "A1", "kind": "between", "min": 3 }),
            "give min and max",
        );
        refused(
            json!({ "op": "data_validation", "address": "A1", "kind": "list", "values": ["a,b"] }),
            "no commas",
        );
        refused(
            json!({ "op": "data_validation", "address": "A1", "kind": "whole", "formula1": "1" }),
            "give operator",
        );
        refused(
            json!({ "op": "data_validation", "address": "A1", "kind": "whole", "operator": "between", "formula1": "1" }),
            "formula2",
        );
        refused(
            json!({ "op": "data_validation", "address": "A1", "kind": "custom", "formula1": "A1>0" }),
            "starting with",
        );
        refused(
            json!({ "op": "define_name", "name": "A1", "refers_to": "B2" }),
            "cannot be a name",
        );
        refused(
            json!({ "op": "define_name", "name": "两 个", "refers_to": "B2" }),
            "cannot be a name",
        );
        refused(
            json!({ "op": "define_name", "name": "R1C1", "refers_to": "B2" }),
            "cannot be a name",
        );
        refused(
            json!({ "op": "add_sheet", "name": "a/b" }),
            "cannot be a sheet name",
        );
        refused(
            json!({ "op": "add_sheet", "name": "x".repeat(32) }),
            "cannot be a sheet name",
        );
        refused(
            json!({ "op": "statistics", "source": "B1:B9", "dest": "F1", "percentiles": [90] }),
            "fraction 0-1",
        );
        refused(
            json!({ "op": "statistics", "source": "B1:B9", "dest": "F1", "bins": [3, 2] }),
            "ascending",
        );
        refused(
            json!({ "op": "create_pivot", "source": "A1:B9", "dest_sheet": "x", "values": [] }),
            "at least one value",
        );
        refused(
            json!({ "op": "create_pivot", "source": "A1:B9", "dest_sheet": "x", "values": ["金额"], "group": [{ "field": "日期", "by": ["months"] }] }),
            "row or column field",
        );
        refused(
            json!({ "op": "set_formula", "address": "F2:F7", "formula": "FREQUENCY(B2:B9,E2:E6)", "array": true }),
            "starts with",
        );
        refused(
            json!({ "op": "format_cells", "address": "A1", "format": { "column_width": 3, "column_width_chars": 3 } }),
            "not both",
        );
        refused(
            json!({ "op": "format_cells", "address": "A1", "format": { "row_height_pt": 500 } }),
            "0-409",
        );
        refused(
            json!({ "op": "format_cells", "address": "A1", "format": { "borders": [{ "edge": "top" }] } }),
            "no style, weight or color",
        );
    }

    #[test]
    fn statistics_write_live_formulas_with_sheet_qualified_references() {
        let cols = [
            StatColumn {
                label: "语文".into(),
                reference: sheet_ref("成绩", "$B$2:$B$101"),
            },
            StatColumn {
                label: "数学".into(),
                reference: sheet_ref("O'Neil", "$C$2:$C$101"),
            },
        ];
        assert_eq!(cols[1].reference, "'O''Neil'!$C$2:$C$101", "apostrophes doubled");
        let block = stats_block(
            &cols,
            &[StatMeasure::Mean, StatMeasure::Iqr],
            &[0.9],
            &[60.0, 80.0],
            false,
            6,
            1,
        );
        assert_eq!(block[0], vec![json!("统计量"), json!("语文"), json!("数学")]);
        assert_eq!(block[1][1], json!("=AVERAGE('成绩'!$B$2:$B$101)"));
        assert_eq!(
            block[2][2],
            json!("=QUARTILE.INC('O''Neil'!$C$2:$C$101,3)-QUARTILE.INC('O''Neil'!$C$2:$C$101,1)")
        );
        assert_eq!(block[3][0], json!("第90百分位数"));
        assert_eq!(block[3][1], json!("=PERCENTILE.INC('成绩'!$B$2:$B$101,0.9)"));
        assert!(
            block[4].iter().all(Value::is_null),
            "a blank row before the frequency table"
        );
        // Header at sheet row 6, bins at rows 7 and 8 of column F, the overflow at row 9.
        assert_eq!(block[6][0], json!(60.0));
        assert_eq!(block[6][1], json!("=COUNTIFS('成绩'!$B$2:$B$101,\"<=\"&$F$7)"));
        assert_eq!(
            block[7][1],
            json!("=COUNTIFS('成绩'!$B$2:$B$101,\">\"&$F$7,'成绩'!$B$2:$B$101,\"<=\"&$F$8)")
        );
        assert_eq!(block[8][0], json!(">80"));
        assert_eq!(block[8][2], json!("=COUNTIFS('O''Neil'!$C$2:$C$101,\">\"&$F$8)"));
        let defaults = stats_block(&cols[..1], &[], &[], &[], true, 1, 1);
        assert_eq!(defaults.len(), 1 + DEFAULT_MEASURES.len());
        assert_eq!(defaults[1][0], json!("Count"));
    }

    #[test]
    fn references_split_and_quote() {
        assert_eq!(split_sheet("数据!B2:B9"), (Some("数据".into()), "B2:B9"));
        assert_eq!(split_sheet("'My data'!B2"), (Some("My data".into()), "B2"));
        assert_eq!(split_sheet("'O''Neil'!B2"), (Some("O'Neil".into()), "B2"));
        assert_eq!(split_sheet("B2:B9"), (None, "B2:B9"));
        assert_eq!(column_letters(28), "AB");
        assert_eq!(number_text(10.0), "10");
        assert_eq!(number_text(0.25), "0.25");
        assert!(looks_like_cell("XFD1048576") && looks_like_cell("r2c3") && !looks_like_cell("销售额"));
        assert!(check_defined_name("Sales_2025").is_ok() && check_defined_name("_x").is_ok());
    }

    #[test]
    fn text_inside_cells_is_found_line_by_line_and_counted_across_cells() {
        use crate::textspan::{CharSpan, FindSpan, TextSpan};
        let cells = vec![
            ("B2".to_owned(), "合计金额".to_owned()),
            ("B3".to_owned(), "第一行\r\n第二行合计".to_owned()),
            ("B4".to_owned(), "合计".to_owned()),
        ];
        assert_eq!(cell_lines("a\r\nbc\nd"), vec![(0, 1), (3, 2), (6, 1)]);
        let find = |text: &str, occurrence: u32| FindSpan {
            text: text.into(),
            occurrence,
            all: false,
            match_case: false,
            whole_word: false,
        };
        let span = TextSpan {
            find: Some(find("合计", 2)),
            ..TextSpan::default()
        };
        assert_eq!(
            plan_cell_spans(&cells, &span),
            Ok(vec![(1, 8, 2)]),
            "the 2nd match is in B3"
        );
        let mut all = find("合计", 1);
        all.all = true;
        let span = TextSpan {
            find: Some(all),
            ..TextSpan::default()
        };
        assert_eq!(plan_cell_spans(&cells, &span).map(|v| v.len()), Ok(3));
        let span = TextSpan {
            paragraph: Some(2),
            chars: Some(CharSpan { start: 0, len: 2 }),
            ..TextSpan::default()
        };
        let e = plan_cell_spans(&cells, &span).unwrap_err();
        assert!(e.contains("B2 has 1 line"), "{e}");
        let one = vec![cells[1].clone()];
        assert_eq!(
            plan_cell_spans(&one, &span),
            Ok(vec![(0, 5, 2)]),
            "第二 on the second line"
        );
        let whole = plan_cell_spans(&cells[..1], &TextSpan::default()).unwrap();
        assert_eq!(whole, vec![(0, 0, 4)]);
        let span = TextSpan {
            word: Some(1),
            ..TextSpan::default()
        };
        assert!(
            plan_cell_spans(&cells, &span)
                .unwrap_err()
                .contains("sentence and word")
        );
        let span = TextSpan {
            find: Some(find("金额", 1)),
            chars: Some(CharSpan { start: 1, len: 3 }),
            ..TextSpan::default()
        };
        assert!(
            plan_cell_spans(&cells, &span)
                .unwrap_err()
                .contains("B2 selects 2")
        );
        let span = TextSpan {
            find: Some(find("没有", 1)),
            ..TextSpan::default()
        };
        assert!(
            plan_cell_spans(&cells, &span)
                .unwrap_err()
                .contains("not in the text")
        );
    }

    #[test]
    fn date_formats_are_recognised_and_serials_become_dates() {
        assert_eq!(date_kind("yyyy-mm-dd"), Some(DateKind::Date));
        assert_eq!(date_kind("yyyy\"年\"m\"月\"d\"日\""), Some(DateKind::Date));
        assert_eq!(date_kind("m/d/yyyy h:mm"), Some(DateKind::DateTime));
        assert_eq!(date_kind("h:mm:ss AM/PM"), Some(DateKind::Time));
        assert_eq!(date_kind("General"), None);
        assert_eq!(date_kind("0.00%"), None);
        assert_eq!(date_kind("[$¥-804]#,##0.00"), None);
        assert_eq!(date_kind("#,##0\" 天\""), None, "quoted text is not a code");
        assert_eq!(date_kind("[Red]0.0"), None);
        assert_eq!(
            serial_to_text(46_023.0, DateKind::Date).as_deref(),
            Some("2026-01-01")
        );
        assert_eq!(serial_to_text(1.0, DateKind::Date).as_deref(), Some("1900-01-01"));
        assert_eq!(
            serial_to_text(61.0, DateKind::Date).as_deref(),
            Some("1900-03-01")
        );
        assert_eq!(
            serial_to_text(46_023.75, DateKind::DateTime).as_deref(),
            Some("2026-01-01 18:00:00")
        );
        assert_eq!(serial_to_text(0.5, DateKind::Time).as_deref(), Some("12:00:00"));
        assert_eq!(serial_to_text(-1.0, DateKind::Date), None);
    }

    #[test]
    fn references_become_absolute_and_sheet_qualified() {
        assert_eq!(absolute("C2:C101").as_deref(), Some("$C$2:$C$101"));
        assert_eq!(absolute("$b$3").as_deref(), Some("$B$3"));
        assert_eq!(absolute("C:C").as_deref(), Some("$C:$C"));
        assert_eq!(absolute("2:5").as_deref(), Some("$2:$5"));
        assert_eq!(absolute("销售额"), None);
        assert_eq!(series_formula("C2:C13", "数据"), "='数据'!$C$2:$C$13");
        assert_eq!(series_formula("'My data'!B2:B9", "x"), "='My data'!$B$2:$B$9");
        assert_eq!(series_formula("销售额", "x"), "=销售额");
    }

    #[test]
    fn old_and_new_pivot_values_both_parse_and_round_trip() {
        let old = op(
            json!({ "op": "create_pivot", "source": "A1:D9", "dest_sheet": "汇总", "values": ["金额"], "aggregate": "sum" }),
        );
        let again: EditOp = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
        assert_eq!(again, old);
        let EditOp::CreatePivot { values, .. } = &old else {
            panic!("pivot");
        };
        assert_eq!(values[0], PivotValue::Field("金额".into()));
        let new = op(
            json!({ "op": "create_pivot", "source": "A1:D9", "dest_sheet": "汇总", "values": [{ "field": "金额", "aggregate": "stdev", "caption": "标准差" }] }),
        );
        let EditOp::CreatePivot { values, .. } = &new else {
            panic!("pivot");
        };
        assert_eq!(values[0].field(), "金额");
        assert!(matches!(&values[0], PivotValue::Spec(s) if s.aggregate == Some(crate::Aggregate::Stdev)));
        let typo = serde_json::from_value::<EditOp>(
            json!({ "op": "create_pivot", "source": "A1:D9", "dest_sheet": "x", "values": [{ "feild": "金额" }] }),
        );
        assert!(typo.is_err(), "an unknown field of a value spec is refused");
    }
}
