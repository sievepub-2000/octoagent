//! Real-Excel tests of stage S2 (charts v2, statistics, pivots, validation, names, conditional
//! formats, text inside a cell, dynamic arrays, opening and saving .xlsx / .ods / .csv, the VBA
//! trust refusal). Ignored by default; run with
//! `cargo test -p oa-office-com --lib -- --ignored --test-threads=1 excel`.
//!
//! Every step goes through the driver's requests in background mode, so only hidden private Excel
//! instances of the test's own are used (never the user's Excel, never a visible window). Each
//! driver is shut down (its instance quit) before the next starts, and the test asserts that no
//! EXCEL.EXE it started is left 30 s later. Raw object-model values are read back with
//! `office.invoke` gets and compared with the type library's constants.
#![allow(clippy::expect_used, clippy::panic, clippy::print_stdout)] // results are printed for the reader

use std::collections::HashSet;
use std::path::Path;

use oa_office::{DocSession, OfficeRequest as Rq, OfficeResponse as Rs, SaveTarget};
use serde_json::{Value, json};

use crate::smoke_tests::{BgDriver, bg_apply, bg_ask, bg_get, bg_om, bg_read, num, wait_exit};

/// The `EXCEL.EXE` processes running now.
fn excel_pids() -> HashSet<u32> {
    let out = std::process::Command::new("tasklist")
        .args(["/fo", "csv", "/nh", "/fi", "IMAGENAME eq EXCEL.EXE"])
        .output()
        .expect("tasklist");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split("\",\"").nth(1)?.parse().ok())
        .collect()
}

/// The Excel processes a test started; waits for each to exit and kills what does not.
///
/// Only the instances the test's own drivers launched count (their process ids, as the driver
/// recorded them): an Excel the user opens meanwhile, or another test's, is reported, never
/// waited for or ended.
pub(crate) struct Started {
    before: HashSet<u32>,
    pub(crate) pids: HashSet<u32>,
}

impl Started {
    pub(crate) fn new() -> Started {
        Started {
            before: excel_pids(),
            pids: HashSet::new(),
        }
    }

    /// Remember the hidden instances `d` runs now (call it after a create or open).
    pub(crate) fn note(&mut self, d: &crate::ComDriver) {
        let ours = d.instance_pids();
        assert!(!ours.is_empty(), "the driver recorded no Excel process");
        self.pids.extend(ours);
    }

    /// New EXCEL.EXE processes that are not the test's: reported only.
    fn others(&self) -> Vec<u32> {
        excel_pids()
            .into_iter()
            .filter(|p| !self.before.contains(p) && !self.pids.contains(p))
            .collect()
    }

    /// Wait (30 s each) until every Excel started so far has exited; the ones still running.
    pub(crate) fn wait_gone(&self) -> Vec<u32> {
        let mut left = Vec::new();
        for pid in &self.pids {
            if wait_exit(*pid, 30).is_none() {
                left.push(*pid);
            }
        }
        left
    }

    /// Kill what is left of the test's own instances so the next test starts clean; the pids
    /// that had to be killed.
    pub(crate) fn finish(&self) -> Vec<u32> {
        let left = self.wait_gone();
        let others = self.others();
        if !others.is_empty() {
            println!("other EXCEL.EXE started meanwhile (not the test's, left alone): {others:?}");
        }
        for pid in &left {
            let _ = std::process::Command::new("taskkill")
                .args(["/f", "/pid", &pid.to_string()])
                .output();
        }
        left
    }
}

fn create(d: &crate::ComDriver) -> DocSession {
    match bg_ask(
        d,
        Rq::Create {
            kind: oa_core::DocKind::Excel,
            template: None,
            visible: false,
        },
    ) {
        Ok(Rs::Created { session, .. }) => session,
        other => panic!("create: {other:?}"),
    }
}

fn open(d: &crate::ComDriver, path: &Path) -> (DocSession, Vec<String>) {
    match bg_ask(
        d,
        Rq::Open {
            kind: oa_core::DocKind::Excel,
            path: path.display().to_string(),
            read_only: false,
            visible: false,
        },
    ) {
        Ok(Rs::Opened {
            session, warnings, ..
        }) => (session, warnings),
        other => panic!("open {}: {other:?}", path.display()),
    }
}

fn save(d: &crate::ComDriver, session: DocSession, target: SaveTarget) -> Result<Vec<String>, String> {
    match bg_ask(d, Rq::Save { session, target }) {
        Ok(Rs::Saved) => Ok(Vec::new()),
        Ok(Rs::SavedWith(report)) => Ok(report.warnings),
        other => Err(format!("{other:?}")),
    }
}

fn close(d: &crate::ComDriver, session: DocSession) {
    match bg_ask(d, Rq::Close { session, save: false }) {
        Ok(Rs::Closed) => {}
        other => panic!("close: {other:?}"),
    }
}

fn call(d: &crate::ComDriver, s: DocSession, path: &str, member: &str, args: Vec<Value>) -> Value {
    bg_om(d, s, oa_office::OmCallKind::Call, path, member, args)
}

/// `rows` of a range read.
fn rows(v: &Value) -> Vec<Vec<Value>> {
    v["rows"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|r| r.as_array().cloned().unwrap_or_default())
        .collect()
}

/// A range read; `sheet` "" is the active sheet.
fn range(d: &crate::ComDriver, s: DocSession, sheet: &str, address: &str) -> Vec<Vec<Value>> {
    let mut q = json!({ "query": "range", "address": address });
    if !sheet.is_empty() {
        q["sheet"] = json!(sheet);
    }
    rows(&bg_read(d, s, q))
}

fn sheet_entry(sheets: &Value, name: &str) -> Value {
    sheets["sheets"]
        .as_array()
        .and_then(|all| all.iter().find(|s| s["name"] == name))
        .cloned()
        .unwrap_or(Value::Null)
}

fn chart_entry(sheet: &Value, name: &str) -> Value {
    sheet["charts"]
        .as_array()
        .and_then(|all| all.iter().find(|c| c["name"] == name))
        .cloned()
        .unwrap_or(Value::Null)
}

fn close_to(v: &Value, want: f64) -> bool {
    (num(v) - want).abs() < 1e-6
}

/// The sample data: 12 months, three regions, sales 100..210, cost 60..115, growth 5%..16%.
fn data_rows() -> Value {
    let regions = ["华东", "华南", "华北"];
    let mut out = vec![json!(["月份", "地区", "销售额", "成本", "增长率"])];
    for i in 0..12 {
        out.push(json!([
            format!("{}月", i + 1),
            regions[i % 3],
            100 + 10 * i,
            60 + 5 * i,
            0.05 + 0.01 * f64::from(u8::try_from(i).unwrap_or(0))
        ]));
    }
    Value::Array(out)
}

/// What a workbook made by [`excel_s2_end_to_end`] must hold, checked after the edits and again
/// after it was saved, closed and reopened in a new instance.
#[allow(clippy::too_many_lines)]
fn check_workbook(d: &crate::ComDriver, s: DocSession, stage: &str, fails: &mut Vec<String>) {
    let mut check = |ok: bool, m: String| {
        if ok {
            println!("ok   [{stage}] {m}");
        } else {
            println!("FAIL [{stage}] {m}");
            fails.push(format!("[{stage}] {m}"));
        }
    };
    let sheets = bg_read(d, s, json!({ "query": "sheets" }));
    println!("[{stage}] sheets: {sheets}");
    let data = sheet_entry(&sheets, "数据");
    // Charts: types, series, axes, labels, trendline.
    let pie = chart_entry(&data, "占比");
    check(pie["type"] == "pie", format!("pie chart: {pie}"));
    check(
        pie["series"][0]["labels"]["percent"] == true,
        format!("pie shows percentages: {}", pie["series"][0]),
    );
    let bar = chart_entry(&data, "成本条形");
    check(bar["type"] == "bar", format!("clustered bar: {bar}"));
    let line = chart_entry(&data, "趋势");
    check(
        line["type"] == "line_markers" && line["series"][0]["trendlines"] == 1,
        format!("line with markers and a trendline: {line}"),
    );
    let combo = chart_entry(&data, "销售与增长");
    let ser = &combo["series"];
    check(
        ser[0]["chart_type"] == "column"
            && ser[0]["axis"] == "primary"
            && ser[1]["chart_type"] == "line_markers"
            && ser[1]["axis"] == "secondary"
            && ser[1]["name"] == "增长率"
            && combo["type"] == "combo"
            && combo.get("title").is_none(),
        format!("combo: column + line on the secondary axis, no placeholder title: {combo}"),
    );
    // Raw values: XlAxisGroup.xlSecondary = 2, DataLabels.ShowPercentage.
    let axis = bg_get(
        d,
        s,
        "Worksheets(\"数据\").ChartObjects(\"销售与增长\").Chart.FullSeriesCollection(2)",
        "AxisGroup",
    );
    check(
        close_to(&axis, 2.0),
        format!("raw AxisGroup of series 2 = 2: {axis}"),
    );
    let pct = bg_get(
        d,
        s,
        "Worksheets(\"数据\").ChartObjects(\"占比\").Chart.FullSeriesCollection(1).DataLabels",
        "ShowPercentage",
    );
    check(pct == json!(true), format!("raw ShowPercentage: {pct}"));
    check(
        !data["charts"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c["name"] == "临时")),
        "the undone chart is gone".to_owned(),
    );
    // Statistics: live formulas with the right values.
    let stats = range(d, s, "数据", "H1:J14");
    println!("[{stage}] stats: {stats:?}");
    let cell = |r: usize, c: usize| {
        stats
            .get(r)
            .and_then(|x| x.get(c))
            .cloned()
            .unwrap_or(Value::Null)
    };
    check(
        cell(0, 1) == "销售额" && cell(0, 2) == "成本",
        format!("stats header: {:?}", stats.first()),
    );
    check(close_to(&cell(1, 1), 12.0), format!("count 12: {}", cell(1, 1)));
    check(close_to(&cell(2, 1), 1860.0), format!("sum 1860: {}", cell(2, 1)));
    check(close_to(&cell(3, 1), 155.0), format!("mean 155: {}", cell(3, 1)));
    check(
        close_to(&cell(4, 1), 155.0),
        format!("median 155: {}", cell(4, 1)),
    );
    // STDEV.S of 100, 110 … 210 = 10 × √13.
    check(
        (num(&cell(5, 1)) - 10.0 * 13f64.sqrt()).abs() < 1e-6,
        format!("stdev 36.0555: {}", cell(5, 1)),
    );
    check(
        close_to(&cell(6, 1), 100.0) && close_to(&cell(7, 1), 210.0),
        format!("min / max: {} / {}", cell(6, 1), cell(7, 1)),
    );
    check(
        close_to(&cell(10, 1), 3.0)
            && close_to(&cell(11, 1), 4.0)
            && close_to(&cell(12, 1), 4.0)
            && close_to(&cell(13, 1), 1.0)
            && close_to(&cell(10, 2), 12.0),
        format!("frequencies 3/4/4/1 and cost 12: {:?}", stats.get(10..14)),
    );
    let formulas = rows(&bg_read(
        d,
        s,
        json!({ "query": "range", "sheet": "数据", "address": "I2:I3", "values": "formula" }),
    ));
    check(
        formulas
            .first()
            .and_then(|r| r.first())
            .and_then(Value::as_str)
            .is_some_and(|f| f.starts_with("=COUNT(")),
        format!("statistics are formulas: {formulas:?}"),
    );
    // Name, validation, conditional formats.
    let g2 = range(d, s, "数据", "G2");
    check(
        close_to(&g2[0][0], 1860.0),
        format!("=SUM(销售额) over the name: {g2:?}"),
    );
    check(
        sheets["names"].as_array().is_some_and(|n| {
            n.iter().any(|n| n["name"] == "销售额")
                && !n
                    .iter()
                    .any(|n| n["name"].as_str().is_some_and(|x| x.starts_with("_xlfn")))
        }),
        format!("the name is listed: {}", sheets["names"]),
    );
    check(
        data["validations"].as_array().is_some_and(|v| {
            v.iter().any(|x| {
                x["kind"] == "list" && x["range"] == "$B$2:$B$13" && x["formula1"] == "华东,华南,华北"
            }) && v
                .iter()
                .any(|x| x["kind"] == "decimal" && x["range"] == "$C$2:$C$13")
        }),
        format!("validations: {}", data["validations"]),
    );
    check(
        data["conditional_formats"]
            .as_array()
            .is_some_and(|v| v.iter().any(|c| c["kind"] == "data_bar") && v.len() >= 2),
        format!("conditional formats: {}", data["conditional_formats"]),
    );
    // The formula rule tests each row against its own C (anchored at the range, not the active
    // cell): row 12 (C = 200) is highlighted, row 2 (C = 100) is not. #FFF2CC = &HCCF2FF.
    let hit = bg_get(
        d,
        s,
        "Worksheets(\"数据\").Range(\"A12\").DisplayFormat.Interior",
        "Color",
    );
    let miss = bg_get(
        d,
        s,
        "Worksheets(\"数据\").Range(\"A2\").DisplayFormat.Interior",
        "Color",
    );
    check(
        close_to(&hit, f64::from(0x00CC_F2FF)) && !close_to(&miss, f64::from(0x00CC_F2FF)),
        format!("formula rule anchored: A12 {hit}, A2 {miss}"),
    );
    // Pivot table with two value fields.
    let pivot_sheet = sheet_entry(&sheets, "透视");
    let pivot = &pivot_sheet["pivots"][0];
    check(
        pivot["name"] == "地区汇总"
            && pivot["values"].as_array().is_some_and(|v| v.len() == 2)
            && pivot["rows"][0] == "地区"
            && pivot["source"]
                .as_str()
                .is_some_and(|s| s.ends_with("!$A$1:$E$13"))
            && pivot["columns"].as_array().is_some_and(Vec::is_empty),
        format!("pivot: {pivot}"),
    );
    let pivot_cells = range(d, s, "透视", "A3:C8");
    let east = pivot_cells
        .iter()
        .find(|r| r.first().is_some_and(|c| c == "华东"))
        .cloned()
        .unwrap_or_default();
    check(
        east.get(1).is_some_and(|v| close_to(v, 580.0)) && east.get(2).is_some_and(|v| close_to(v, 82.5)),
        format!("华东: sum 580, average cost 82.5: {pivot_cells:?}"),
    );
    // Part of one cell's text: 合计 (chars 1-2) bold red, the second 合计 (chars 8-9) double
    // underline and one size up; the rest untouched.
    let b12 = bg_get(
        d,
        s,
        "Worksheets(\"数据\").Range(\"A15\").Characters(1,2).Font",
        "Bold",
    );
    let c12 = bg_get(
        d,
        s,
        "Worksheets(\"数据\").Range(\"A15\").Characters(1,2).Font",
        "Color",
    );
    let b3 = bg_get(
        d,
        s,
        "Worksheets(\"数据\").Range(\"A15\").Characters(3,1).Font",
        "Bold",
    );
    let u8_ = bg_get(
        d,
        s,
        "Worksheets(\"数据\").Range(\"A15\").Characters(8,2).Font",
        "Underline",
    );
    let z8 = bg_get(
        d,
        s,
        "Worksheets(\"数据\").Range(\"A15\").Characters(8,2).Font",
        "Size",
    );
    let z3 = bg_get(
        d,
        s,
        "Worksheets(\"数据\").Range(\"A15\").Characters(3,1).Font",
        "Size",
    );
    check(
        b12 == json!(true) && close_to(&c12, 255.0) && b3 == json!(false),
        format!("“合计” bold red, “说” plain: bold {b12} color {c12} / bold {b3}"),
    );
    check(
        close_to(&u8_, -4119.0) && num(&z8) > num(&z3),
        format!(
            "second “合计” double underline (xlUnderlineStyleDouble -4119), one size up: {u8_}, {z8} > {z3}"
        ),
    );
    let f = bg_read(
        d,
        s,
        json!({ "query": "format", "target": { "target": "range", "sheet": "数据", "address": "A15" } }),
    );
    let runs = f["cells"][0]["runs"].as_array().cloned().unwrap_or_default();
    check(
        runs.iter()
            .any(|r| r["text"] == "合计" && r["bold"] == true && r["color"] == "#FF0000"),
        format!("format read lists the runs of A15: {f}"),
    );
    // Dynamic array: spills three regions, no "@".
    let spill = range(d, s, "数据", "L2:L5");
    let regions: HashSet<String> = spill
        .iter()
        .take(3)
        .filter_map(|r| r.first().and_then(Value::as_str).map(str::to_owned))
        .collect();
    check(
        regions
            == ["华东", "华南", "华北"]
                .iter()
                .map(|x| (*x).to_owned())
                .collect::<HashSet<_>>()
            && spill.get(3).and_then(|r| r.first()).is_some_and(Value::is_null),
        format!("=SORT(UNIQUE(…)) spills L2:L4: {spill:?}"),
    );
    let has_spill = bg_get(d, s, "Worksheets(\"数据\").Range(\"L2\")", "HasSpill");
    check(has_spill == json!(true), format!("HasSpill: {has_spill}"));
    // Cell formats.
    let fill = bg_get(d, s, "Worksheets(\"数据\").Range(\"C1\").Interior", "Color");
    let bottom = bg_get(d, s, "Worksheets(\"数据\").Range(\"C1\").Borders(9)", "LineStyle");
    let pct_fmt = bg_get(d, s, "Worksheets(\"数据\").Range(\"E5\")", "NumberFormat");
    check(
        close_to(&fill, f64::from(0x00F7_EBDD)) && close_to(&bottom, -4119.0) && pct_fmt == "0.0%",
        format!("header fill #DDEBF7, double bottom border (xlDouble), 0.0%: {fill} {bottom} {pct_fmt}"),
    );
}

/// Stage S2 on a real Excel: data → statistics → pie / bar / line / combo charts → pivot table →
/// validation, name, conditional formats → part of one cell's text → dynamic array → undo of a
/// created chart and sheet → save .xlsx → close, quit → reopen in a new instance and check again →
/// save as .ods and .csv → close, quit; no EXCEL.EXE left.
#[test]
#[ignore = "needs Microsoft Excel"]
#[allow(clippy::too_many_lines)]
fn excel_s2_end_to_end() {
    let dir = tempfile::tempdir().expect("temp dir");
    let xlsx = dir.path().join("S2 统计.xlsx");
    let ods = dir.path().join("S2 统计.ods");
    let csv = dir.path().join("S2 统计.csv");
    let mut started = Started::new();
    let mut fails: Vec<String> = Vec::new();
    {
        let d = BgDriver(crate::ComDriver::background(30_000));
        let a = create(&d.0);
        started.note(&d.0);
        println!("started EXCEL.EXE: {:?}", started.pids);
        let sheets = bg_read(&d.0, a, json!({ "query": "sheets" }));
        let first = sheets["sheets"][0]["name"].as_str().expect("a sheet").to_owned();
        let step = |name: &str, ops: Value, fails: &mut Vec<String>| -> Option<oa_office::EditReport> {
            match bg_apply(&d.0, a, ops) {
                Ok(r) => {
                    println!("ok   {name}: {} {:?} {:?}", r.summary, r.changes, r.warnings);
                    Some(r)
                }
                Err(e) => {
                    println!("FAIL {name}: {e}");
                    fails.push(format!("{name}: {e}"));
                    None
                }
            }
        };
        step(
            "data",
            json!([
                { "op": "rename_sheet", "from": first, "to": "数据" },
                { "op": "write_range", "sheet": "数据", "top_left": "A1", "values": data_rows() },
            ]),
            &mut fails,
        );
        step(
            "statistics",
            json!([{ "op": "statistics", "sheet": "数据", "source": "C1:D13", "dest": "H1",
                     "measures": ["count", "sum", "mean", "median", "stdev", "min", "max"], "bins": [120, 160, 200] }]),
            &mut fails,
        );
        // Live: change one value, the sum follows; then put it back.
        step(
            "live change",
            json!([{ "op": "write_range", "sheet": "数据", "top_left": "C2", "values": [[1000]] }]),
            &mut fails,
        );
        let live = range(&d.0, a, "数据", "I3");
        if !close_to(&live[0][0], 2760.0) {
            fails.push(format!("statistics follow the data (sum 2760): {live:?}"));
        }
        step(
            "restore",
            json!([{ "op": "write_range", "sheet": "数据", "top_left": "C2", "values": [[100]] }]),
            &mut fails,
        );
        let charts = step(
            "charts",
            json!([
                { "op": "create_chart", "sheet": "数据", "chart_type": "pie", "name": "占比", "title": "上半年占比",
                  "series": [{ "name": "销售额", "values": "C2:C7", "x_values": "A2:A7" }], "left_pt": 640, "top_pt": 10 },
                { "op": "format_chart", "sheet": "数据", "chart": "占比",
                  "labels": { "percent": true, "category": true, "number_format": "0.0%", "position": "best_fit" } },
                { "op": "create_chart", "sheet": "数据", "chart_type": "bar", "name": "成本条形",
                  "series": [{ "name": "成本", "values": "D2:D13", "x_values": "A2:A13" }], "left_pt": 640, "top_pt": 240 },
                { "op": "create_chart", "sheet": "数据", "chart_type": "line_markers", "name": "趋势",
                  "series": [{ "name": "销售额", "values": "C2:C13", "x_values": "A2:A13" }], "left_pt": 1020, "top_pt": 10 },
                { "op": "format_series", "sheet": "数据", "chart": "趋势", "series": 1, "marker": "circle",
                  "trendline": { "kind": "linear", "show_r2": true } },
                { "op": "create_chart", "sheet": "数据", "chart_type": "combo", "name": "销售与增长", "left_pt": 1020, "top_pt": 240,
                  "series": [
                    { "name": "销售额", "values": "C2:C13", "x_values": "A2:A13", "chart_type": "column" },
                    { "name": "增长率", "values": "E2:E13", "x_values": "A2:A13", "chart_type": "line_markers", "axis": "secondary" }] },
                { "op": "format_chart", "sheet": "数据", "chart": "销售与增长", "axis": "secondary", "y_number_format": "0%", "y_title": "增长率" },
            ]),
            &mut fails,
        );
        if let Some(r) = charts {
            let named: Vec<String> = r
                .changes
                .iter()
                .filter_map(|c| c.reference["chart"].as_str().map(str::to_owned))
                .collect();
            if !["占比", "成本条形", "趋势", "销售与增长"]
                .iter()
                .all(|n| named.iter().any(|x| x == n))
            {
                fails.push(format!("changes name every chart: {named:?}"));
            }
        }
        step(
            "pivot",
            json!([
                { "op": "add_sheet", "name": "透视" },
                { "op": "create_pivot", "source_sheet": "数据", "source": "A1:E13", "dest_sheet": "透视", "rows": ["地区"],
                  "values": [{ "field": "销售额", "aggregate": "sum", "caption": "销售额合计" },
                             { "field": "成本", "aggregate": "average", "caption": "平均成本" }],
                  "name": "地区汇总" },
            ]),
            &mut fails,
        );
        step(
            "validation, name, conditional formats",
            json!([
                { "op": "data_validation", "sheet": "数据", "address": "B2:B13", "kind": "list", "values": ["华东", "华南", "华北"],
                  "error_message": "请从列表中选择" },
                { "op": "data_validation", "sheet": "数据", "address": "C2:C13", "kind": "decimal", "operator": "between",
                  "formula1": "0", "formula2": "100000", "input_message": "输入销售额" },
                { "op": "define_name", "name": "销售额", "refers_to": "数据!C2:C13" },
                { "op": "set_formula", "sheet": "数据", "address": "G2", "formula": "=SUM(销售额)" },
                { "op": "conditional_format", "sheet": "数据", "address": "C2:C13", "kind": "data_bar", "colors": ["#5B9BD5"] },
                { "op": "conditional_format", "sheet": "数据", "address": "A2:E13", "rule": "=$C2>180", "fill": "#FFF2CC" },
            ]),
            &mut fails,
        );
        step(
            "fine formatting",
            json!([
                { "op": "write_range", "sheet": "数据", "top_left": "A15", "values": [["合计说明：本表合计为全年数据"]] },
                { "op": "format_text", "target": { "target": "text", "in": { "target": "range", "sheet": "数据", "address": "A15" },
                  "find": { "text": "合计" } }, "format": { "bold": true, "color": "red" } },
                { "op": "format_text", "target": { "target": "text", "in": { "target": "range", "sheet": "数据", "address": "A15" },
                  "find": { "text": "合计", "occurrence": 2 } }, "format": { "underline": "double", "size_steps": 1 } },
                { "op": "format_cells", "sheet": "数据", "address": "A1:E1", "format": {
                  "text": { "bold": true }, "fill": "#DDEBF7", "h_align": "center", "v_align": "center", "row_height_pt": 24,
                  "borders": [{ "edge": "outline", "weight": "medium" }, { "edge": "bottom", "style": "double" }] } },
                { "op": "format_cells", "sheet": "数据", "address": "E2:E13", "format": { "number_format": "0.0%" } },
            ]),
            &mut fails,
        );
        step(
            "dynamic array",
            json!([{ "op": "set_formula", "sheet": "数据", "address": "L2", "formula": "=SORT(UNIQUE(B2:B13))" }]),
            &mut fails,
        );
        // Freezing panes leaves the selection where it was.
        call(&d.0, a, "Worksheets(\"数据\")", "Activate", vec![]);
        let selected = bg_read(&d.0, a, json!({ "query": "selection" }));
        step(
            "freeze panes",
            json!([{ "op": "freeze_panes", "sheet": "数据", "cell": "B2" }]),
            &mut fails,
        );
        let after = bg_read(&d.0, a, json!({ "query": "selection" }));
        let frozen = sheet_entry(&bg_read(&d.0, a, json!({ "query": "sheets" })), "数据")["frozen"].clone();
        if frozen != "B2" || selected["address"] != after["address"] {
            fails.push(format!(
                "freeze B2 without moving the selection: frozen {frozen}, selection {} → {}",
                selected["address"], after["address"]
            ));
        }
        // Undo of created objects: a chart and a sheet go again.
        for (what, ops) in [
            (
                "chart",
                json!([{ "op": "create_chart", "sheet": "数据", "chart_type": "column", "name": "临时", "source": "A1:C13" }]),
            ),
            ("sheet", json!([{ "op": "add_sheet", "name": "临时表" }])),
        ] {
            let Some(r) = step(&format!("create a {what} to undo"), ops, &mut fails) else {
                continue;
            };
            match bg_ask(
                &d.0,
                Rq::Undo {
                    token: r.undo,
                    snapshot: r.snapshot,
                },
            ) {
                Ok(Rs::Undone) => println!("ok   undo {what}"),
                other => fails.push(format!("undo {what}: {other:?}")),
            }
        }
        let names: Vec<String> = bg_read(&d.0, a, json!({ "query": "sheets" }))["sheets"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|s| s["name"].as_str().map(str::to_owned))
            .collect();
        if names.contains(&"临时表".to_owned()) {
            fails.push(format!("the undone sheet is gone: {names:?}"));
        }
        check_workbook(&d.0, a, "edited", &mut fails);
        match save(
            &d.0,
            a,
            SaveTarget::SaveAs {
                path: xlsx.display().to_string(),
            },
        ) {
            Ok(w) => println!("ok   saved .xlsx {w:?}"),
            Err(e) => fails.push(format!("save .xlsx: {e}")),
        }
        close(&d.0, a);
    }
    let left = started.wait_gone();
    if !left.is_empty() {
        fails.push(format!(
            "EXCEL.EXE still running 30 s after the first instance was quit: {left:?}"
        ));
    }
    {
        // A new hidden instance: what was saved is what comes back.
        let d = BgDriver(crate::ComDriver::background(30_000));
        let (b, warnings) = open(&d.0, &xlsx);
        started.note(&d.0);
        println!("reopened {} {warnings:?}", xlsx.display());
        check_workbook(&d.0, b, "reopened", &mut fails);
        match save(
            &d.0,
            b,
            SaveTarget::SaveAs {
                path: ods.display().to_string(),
            },
        ) {
            Ok(w) => {
                println!("ok   saved .ods {w:?}");
                // Charts, pivots and a spilling formula: OpenDocument loses some of each.
                if !w.iter().any(|w| {
                    w.contains("OpenDocument")
                        && w.contains("chart series names")
                        && w.contains("pivot")
                        && w.contains("dynamic-array")
                }) {
                    fails.push(format!("a .ods save says what OpenDocument loses: {w:?}"));
                }
                if w.iter().any(|w| w.contains("CSV")) {
                    fails.push(format!("a .ods save carries no CSV warning: {w:?}"));
                }
            }
            Err(e) => fails.push(format!("save .ods: {e}")),
        }
        call(&d.0, b, "Worksheets(\"数据\")", "Activate", vec![]);
        match save(
            &d.0,
            b,
            SaveTarget::SaveAs {
                path: csv.display().to_string(),
            },
        ) {
            Ok(w) => {
                println!("ok   saved .csv {w:?}");
                if !w.iter().any(|w| w.contains("CSV") && w.contains("数据")) {
                    fails.push(format!("a CSV save says what CSV keeps: {w:?}"));
                }
            }
            Err(e) => fails.push(format!("save .csv: {e}")),
        }
        close(&d.0, b);
    }
    let ods_bytes = std::fs::read(&ods).unwrap_or_default();
    if !(ods_bytes.starts_with(b"PK")
        && ods_bytes
            .windows(46)
            .any(|w| w == b"application/vnd.oasis.opendocument.spreadsheet"))
    {
        fails.push("the .ods is an OpenDocument spreadsheet (PK + mimetype)".into());
    }
    let _ = started.wait_gone();
    {
        // The .ods read back in a new instance: the data and the live statistics are there.
        let d = BgDriver(crate::ComDriver::background(30_000));
        let (c, warnings) = open(&d.0, &ods);
        started.note(&d.0);
        println!("reopened {} {warnings:?}", ods.display());
        let summary = bg_read(&d.0, c, json!({ "query": "sheets" }));
        if summary["file_format"] != json!(60) {
            fails.push(format!(
                "the reopened .ods is OpenDocument (60): {}",
                summary["file_format"]
            ));
        }
        let cells = range(&d.0, c, "数据", "A2:C2");
        let sum = range(&d.0, c, "数据", "I3");
        let formula = bg_get(&d.0, c, "Worksheets(\"数据\").Range(\"I3\")", "Formula");
        println!("reopened .ods: A2:C2 {cells:?}, I3 {sum:?} {formula}");
        if !(cells.first().and_then(|r| r.first()) == Some(&json!("1月"))
            && cells
                .first()
                .and_then(|r| r.get(2))
                .is_some_and(|v| close_to(v, 100.0))
            && sum
                .first()
                .and_then(|r| r.first())
                .is_some_and(|v| close_to(v, 1860.0))
            && formula.as_str().is_some_and(|f| f.starts_with("=SUM(")))
        {
            fails.push(format!(
                "the .ods keeps the data and the live sum (1860): {cells:?} {sum:?} {formula}"
            ));
        }
        close(&d.0, c);
    }
    let csv_text = String::from_utf8_lossy(&std::fs::read(&csv).unwrap_or_default()).into_owned();
    if !(csv_text.contains("月份") && csv_text.contains("华东")) {
        fails.push(format!(
            "the .csv holds the data sheet in UTF-8: {:?}",
            csv_text.chars().take(80).collect::<String>()
        ));
    }
    let left = started.finish();
    if !left.is_empty() {
        fails.push(format!(
            "EXCEL.EXE still running 30 s after the test quit it: {left:?}"
        ));
    }
    assert!(
        fails.is_empty(),
        "{} failures:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// "地区,金额", "华东", "华南" in GBK (code page 936).
const GBK_HEADER: &[u8] = &[0xB5, 0xD8, 0xC7, 0xF8, b',', 0xBD, 0xF0, 0xB6, 0xEE];
const GBK_EAST: &[u8] = &[0xBB, 0xAA, 0xB6, 0xAB];
const GBK_SOUTH: &[u8] = &[0xBB, 0xAA, 0xC4, 0xCF];

/// `document.open` on .ods and .csv (one written by Excel, one plain UTF-8 file without a byte
/// order mark, one in the ANSI code page GBK): edit, save in place, close, reopen in a new
/// instance: the edit is there, the file kept its format and its Chinese text.
#[test]
#[ignore = "needs Microsoft Excel"]
fn excel_opens_ods_and_csv_and_saves_them_in_their_format() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ods = dir.path().join("预算.ods");
    let csv = dir.path().join("名单.csv");
    let plain = dir.path().join("无标记.csv");
    let gbk = dir.path().join("国标.csv");
    let mut started = Started::new();
    let mut fails: Vec<String> = Vec::new();
    {
        // The fixtures, made by Excel itself (and one by hand).
        let d = BgDriver(crate::ComDriver::background(30_000));
        let a = create(&d.0);
        started.note(&d.0);
        bg_apply(
            &d.0,
            a,
            json!([{ "op": "write_range", "top_left": "A1", "values": [["地区", "金额"], ["华东", 100], ["华南", 200]] }]),
        )
        .expect("fixture data");
        for path in [&ods, &csv] {
            save(
                &d.0,
                a,
                SaveTarget::SaveAs {
                    path: path.display().to_string(),
                },
            )
            .unwrap_or_else(|e| panic!("fixture {}: {e}", path.display()));
        }
        close(&d.0, a);
    }
    std::fs::write(&plain, "地区,金额\r\n华东,100\r\n华南,200\r\n").expect("plain csv");
    // A CSV in the system's ANSI code page (GBK here, as a domestic system exports it).
    let mut gbk_bytes = Vec::new();
    gbk_bytes.extend_from_slice(GBK_HEADER);
    gbk_bytes.extend_from_slice(b"\r\n");
    gbk_bytes.extend_from_slice(GBK_EAST);
    gbk_bytes.extend_from_slice(b",100\r\n");
    gbk_bytes.extend_from_slice(GBK_SOUTH);
    gbk_bytes.extend_from_slice(b",200\r\n");
    std::fs::write(&gbk, &gbk_bytes).expect("gbk csv");
    let _ = started.wait_gone();
    for path in [&ods, &csv, &plain, &gbk] {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        {
            let d = BgDriver(crate::ComDriver::background(30_000));
            let (s, warnings) = open(&d.0, path);
            started.note(&d.0);
            println!("{name}: opened {warnings:?}");
            let before = range(&d.0, s, "", "A1:B3");
            println!("{name}: {before:?}");
            if before.get(1).and_then(|r| r.first()) != Some(&json!("华东")) {
                fails.push(format!(
                    "{name}: the Chinese text reads as it was written: {before:?}"
                ));
            }
            if let Err(e) = bg_apply(
                &d.0,
                s,
                json!([{ "op": "write_range", "top_left": "B2", "values": [[999]] }]),
            ) {
                fails.push(format!("{name}: edit: {e}"));
            }
            match save(&d.0, s, SaveTarget::Save) {
                Ok(w) => {
                    println!("{name}: saved in place {w:?}");
                    let csv_file = name.ends_with(".csv");
                    if csv_file != w.iter().any(|w| w.contains("CSV")) {
                        fails.push(format!("{name}: only a CSV save warns about CSV: {w:?}"));
                    }
                    // Plain data loses nothing in OpenDocument: no ODS warning either.
                    if w.iter().any(|w| w.contains("OpenDocument")) {
                        fails.push(format!("{name}: plain data needs no OpenDocument warning: {w:?}"));
                    }
                }
                Err(e) => fails.push(format!("{name}: save in place: {e}")),
            }
            close(&d.0, s);
        }
        let _ = started.wait_gone();
        {
            let d = BgDriver(crate::ComDriver::background(30_000));
            let (s, _) = open(&d.0, path);
            started.note(&d.0);
            let after = range(&d.0, s, "", "A1:B3");
            println!("{name}: reopened {after:?}");
            if !(after.get(1).and_then(|r| r.first()) == Some(&json!("华东"))
                && after
                    .get(1)
                    .and_then(|r| r.get(1))
                    .is_some_and(|v| close_to(v, 999.0)))
            {
                fails.push(format!("{name}: the edit survived the save: {after:?}"));
            }
            close(&d.0, s);
        }
        let _ = started.wait_gone();
        let bytes = std::fs::read(path).unwrap_or_default();
        if name.ends_with(".ods") {
            if !(bytes.starts_with(b"PK")
                && bytes
                    .windows(46)
                    .any(|w| w == b"application/vnd.oasis.opendocument.spreadsheet"))
            {
                fails.push(format!("{name}: still OpenDocument (PK + mimetype)"));
            }
        } else if path == &gbk {
            // Written back in the ANSI code page (xlCSV): no byte order mark, GBK text, the edit.
            let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
            if bytes.starts_with(&[0xEF, 0xBB, 0xBF])
                || std::str::from_utf8(&bytes).is_ok()
                || !bytes.starts_with(GBK_HEADER)
                || !has(GBK_EAST)
                || !has(b"999")
            {
                fails.push(format!("{name}: still a GBK CSV with the edit: {bytes:02X?}"));
            }
        } else {
            let text = String::from_utf8(bytes.clone()).unwrap_or_default();
            if bytes.starts_with(b"PK") || !text.contains("华东") || !text.contains("999") {
                fails.push(format!("{name}: still a UTF-8 CSV with the edit: {text:?}"));
            }
        }
    }
    let left = started.finish();
    if !left.is_empty() {
        fails.push(format!(
            "EXCEL.EXE still running 30 s after the test quit it: {left:?}"
        ));
    }
    assert!(
        fails.is_empty(),
        "{} failures:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// The rest of S2's data and chart vocabulary on a real Excel: multi-key sort, AutoFilter
/// criteria, every kind of conditional format, a pivot table with a report filter, "show as",
/// month grouping, a calculated field and a pivot chart, doughnut / scatter / chart-sheet charts
/// with axis and point formatting, find targets numbered like the find read, part of a cell
/// rewritten, statistics in English with percentiles, and an undo that puts fonts and fills back.
#[test]
#[ignore = "needs Microsoft Excel"]
#[allow(clippy::too_many_lines)]
fn excel_s2_data_tools_and_undo() {
    let mut started = Started::new();
    let fails: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
    {
        let d = BgDriver(crate::ComDriver::background(30_000));
        let a = create(&d.0);
        started.note(&d.0);
        let first = bg_read(&d.0, a, json!({ "query": "sheets" }))["sheets"][0]["name"]
            .as_str()
            .expect("a sheet")
            .to_owned();
        let step = |name: &str, ops: Value| -> Option<oa_office::EditReport> {
            match bg_apply(&d.0, a, ops) {
                Ok(r) => {
                    println!("ok   {name}: {} {:?}", r.summary, r.warnings);
                    Some(r)
                }
                Err(e) => {
                    println!("FAIL {name}: {e}");
                    fails.borrow_mut().push(format!("{name}: {e}"));
                    None
                }
            }
        };
        let regions = ["华东", "华南", "华北"];
        let mut rows = vec![json!(["日期", "地区", "产品", "数量", "单价"])];
        for i in 0..12u32 {
            rows.push(json!([
                46_023 + 31 * i,
                regions[(i % 3) as usize],
                if i % 2 == 0 { "甲" } else { "乙" },
                10 + i,
                5 + i % 4
            ]));
        }
        step(
            "data",
            json!([
                { "op": "rename_sheet", "from": first, "to": "明细" },
                { "op": "write_range", "sheet": "明细", "top_left": "A1", "values": rows },
                { "op": "format_cells", "sheet": "明细", "address": "A2:A13", "format": { "number_format": "yyyy-mm-dd" } },
            ]),
        );
        step(
            "sort by region, then quantity descending",
            json!([{ "op": "sort", "sheet": "明细", "address": "A1:E13", "keys": [{ "column": 2 }, { "column": 4, "descending": true }] }]),
        );
        let sorted = range(&d.0, a, "明细", "A2:E13");
        let mut ok = true;
        for w in sorted.windows(2) {
            let (r0, r1) = (w[0][1].as_str().unwrap_or(""), w[1][1].as_str().unwrap_or(""));
            if r0 == r1 && num(&w[0][3]) < num(&w[1][3]) {
                ok = false;
            }
        }
        let groups: Vec<&str> = sorted.iter().filter_map(|r| r[1].as_str()).collect();
        let mut seen: Vec<&str> = Vec::new();
        for g in &groups {
            if seen.last() != Some(g) {
                if seen.contains(g) {
                    ok = false;
                }
                seen.push(g);
            }
        }
        if !ok {
            fails.borrow_mut().push(format!("two-key sort: {sorted:?}"));
        }
        // AutoFilter: two regions kept, then the top 3 quantities.
        step(
            "filter values",
            json!([{ "op": "auto_filter", "sheet": "明细", "address": "A1:E13", "field": 2, "filter": "values", "values": ["华东", "华南"] }]),
        );
        let hidden = |d: &crate::ComDriver| -> Vec<u32> {
            (2..=13)
                .filter(|r| {
                    bg_get(
                        d,
                        a,
                        &format!("Worksheets(\"明细\").Range(\"A{r}\").EntireRow"),
                        "Hidden",
                    ) == json!(true)
                })
                .collect()
        };
        let h = hidden(&d.0);
        let north: Vec<u32> = sorted
            .iter()
            .enumerate()
            .filter(|(_, r)| r[1] == "华北")
            .map(|(i, _)| u32::try_from(i).unwrap_or(0) + 2)
            .collect();
        if h != north {
            fails.borrow_mut().push(format!(
                "values filter hides the 华北 rows {north:?}: hidden {h:?}"
            ));
        }
        // Filters on two columns combine; on false takes them off.
        step(
            "filter top 3",
            json!([
                { "op": "auto_filter", "sheet": "明细", "address": "A1:E13", "on": false },
                { "op": "auto_filter", "sheet": "明细", "address": "A1:E13", "field": 4, "filter": "top", "count": 3 },
            ]),
        );
        let h = hidden(&d.0);
        if h.len() != 9 {
            fails
                .borrow_mut()
                .push(format!("top 3 leaves 3 rows: hidden {h:?}"));
        }
        step(
            "filter off",
            json!([{ "op": "auto_filter", "sheet": "明细", "address": "A1:E13", "on": false }]),
        );
        if bg_get(&d.0, a, "Worksheets(\"明细\")", "AutoFilterMode") != json!(false) {
            fails.borrow_mut().push("on false takes the filter off".into());
        }
        step(
            "conditional formats",
            json!([
                { "op": "conditional_format", "sheet": "明细", "address": "D2:D13", "kind": "color_scale", "colors": ["#F8696B", "#FFEB84", "#63BE7B"] },
                { "op": "conditional_format", "sheet": "明细", "address": "E2:E13", "kind": "icon_set", "icons": "3_traffic_lights" },
                { "op": "conditional_format", "sheet": "明细", "address": "B2:B13", "kind": "duplicates" },
                { "op": "conditional_format", "sheet": "明细", "address": "D2:D13", "kind": "top", "count": 3, "bold": true },
                { "op": "conditional_format", "sheet": "明细", "address": "B2:B13", "kind": "text_contains", "text": "东" },
                { "op": "conditional_format", "sheet": "明细", "address": "D2:D13", "kind": "between", "min": 12, "max": 15 },
            ]),
        );
        let kinds: Vec<String> =
            sheet_entry(&bg_read(&d.0, a, json!({ "query": "sheets" })), "明细")["conditional_formats"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter_map(|c| c["kind"].as_str().map(str::to_owned))
                .collect();
        for k in [
            "color_scale",
            "icon_set",
            "duplicates_or_unique",
            "top",
            "text_contains",
            "cell_value",
        ] {
            if !kinds.iter().any(|x| x == k) {
                fails
                    .borrow_mut()
                    .push(format!("conditional format {k} listed: {kinds:?}"));
            }
        }
        step(
            "pivot v2",
            json!([
                { "op": "add_sheet", "name": "月报" },
                { "op": "create_pivot", "source_sheet": "明细", "source": "A1:E13", "dest_sheet": "月报", "rows": ["日期"],
                  "filters": ["产品"], "group": [{ "field": "日期", "by": ["months"] }],
                  "calculated": [{ "name": "金额", "formula": "=数量*单价" }],
                  "values": [{ "field": "数量", "aggregate": "sum", "caption": "数量合计" },
                             { "field": "数量", "show_as": "percent_of_total", "caption": "数量占比", "number_format": "0.0%" },
                             { "field": "金额", "aggregate": "sum", "caption": "金额合计" }],
                  "name": "月度", "chart": "column" },
            ]),
        );
        let sheets = bg_read(&d.0, a, json!({ "query": "sheets" }));
        let month = sheet_entry(&sheets, "月报");
        let p = &month["pivots"][0];
        if !(p["filters"][0] == "产品"
            && p["values"].as_array().is_some_and(|v| v.len() == 3)
            && month["charts"].as_array().is_some_and(|c| c.len() == 1))
        {
            fails.borrow_mut().push(format!(
                "pivot with a filter, three values and a pivot chart: {month}"
            ));
        }
        let share = bg_get(
            &d.0,
            a,
            "Worksheets(\"月报\").PivotTables(\"月度\").DataFields(\"数量占比\")",
            "Calculation",
        );
        if !close_to(&share, 8.0) {
            fails.borrow_mut().push(format!(
                "数量占比 shows % of the total (xlPercentOfTotal 8): {share}"
            ));
        }
        // Charts: doughnut with a hole and slice colours, scatter, a chart sheet, axis scale.
        step(
            "more charts",
            json!([
                { "op": "create_chart", "sheet": "明细", "chart_type": "圆环图", "name": "环形", "series": [{ "values": "D2:D5", "x_values": "B2:B5" }], "left_pt": 400, "top_pt": 10 },
                { "op": "format_chart", "sheet": "明细", "chart": "环形", "hole_size": 60, "legend": "bottom" },
                { "op": "format_series", "sheet": "明细", "chart": "环形", "series": 1, "point_colors": ["red", "#00B050", "blue", "orange"] },
                { "op": "create_chart", "sheet": "明细", "chart_type": "scatter", "name": "散点", "series": [{ "name": "单价-数量", "values": "D2:D13", "x_values": "E2:E13" }], "left_pt": 400, "top_pt": 240 },
                { "op": "create_chart", "sheet": "明细", "chart_type": "column", "source": "B1:B13,D1:D13", "title": "数量", "new_sheet": "数量图" },
                { "op": "create_chart", "sheet": "明细", "chart_type": "column", "name": "柱", "source": "D1:D13", "left_pt": 780, "top_pt": 10 },
                { "op": "format_chart", "sheet": "明细", "chart": "柱", "y_min": 0, "y_max": 30, "y_major_unit": 5, "gap_width": 50, "gridlines": false, "title": "数量", "title_font": { "bold": true, "size": 16, "color": "dark_blue" } },
            ]),
        );
        let hole = bg_get(
            &d.0,
            a,
            "Worksheets(\"明细\").ChartObjects(\"环形\").Chart.ChartGroups(1)",
            "DoughnutHoleSize",
        );
        let scatter = bg_get(
            &d.0,
            a,
            "Worksheets(\"明细\").ChartObjects(\"散点\").Chart",
            "ChartType",
        );
        let max = bg_get(
            &d.0,
            a,
            "Worksheets(\"明细\").ChartObjects(\"柱\").Chart.Axes(2)",
            "MaximumScale",
        );
        let unit = bg_get(
            &d.0,
            a,
            "Worksheets(\"明细\").ChartObjects(\"柱\").Chart.Axes(2)",
            "MajorUnit",
        );
        let point = bg_get(
            &d.0,
            a,
            "Worksheets(\"明细\").ChartObjects(\"环形\").Chart.FullSeriesCollection(1).Points(1).Format.Fill.ForeColor",
            "RGB",
        );
        let chart_sheet = bg_read(&d.0, a, json!({ "query": "sheets" }))["chart_sheets"].clone();
        if !(close_to(&hole, 60.0)
            && close_to(&scatter, -4169.0)
            && close_to(&max, 30.0)
            && close_to(&unit, 5.0)
            && close_to(&point, 255.0)
            && chart_sheet[0]["name"] == "数量图")
        {
            fails.borrow_mut().push(format!(
                "chart details: hole {hole}, scatter type {scatter}, y max {max}, unit {unit}, slice 1 {point}, chart sheets {chart_sheet}"
            ));
        }
        // Find targets count like the find read; part of a cell rewritten.
        let hits = bg_read(&d.0, a, json!({ "query": "find", "text": "华东" }));
        let second = hits["hits"][1]["address"].as_str().unwrap_or_default().to_owned();
        // A find target looks at the active sheet (月报 since add_sheet); the refusal says how to
        // reach another sheet.
        match bg_apply(
            &d.0,
            a,
            json!([{ "op": "format_text", "target": { "target": "find", "text": "华东", "occurrence": 2 }, "format": { "bold": true } }]),
        ) {
            Err(e) if e.contains("active sheet “月报”") && e.contains("\"sheet\"") => {}
            other => fails.borrow_mut().push(format!(
                "find on another sheet is refused with the way there: {other:?}"
            )),
        }
        step(
            "third 华东 italic through a text target on 明细",
            json!([{ "op": "format_text", "target": { "target": "text", "in": { "target": "range", "sheet": "明细", "address": "A1:H200" },
                     "find": { "text": "华东", "occurrence": 3 } }, "format": { "italic": true } }]),
        );
        let third = hits["hits"][2]["address"].as_str().unwrap_or_default().to_owned();
        let italic = bg_get(
            &d.0,
            a,
            &format!("Worksheets(\"明细\").Range(\"{third}\").Font"),
            "Italic",
        );
        if italic != json!(true) {
            fails.borrow_mut().push(format!(
                "occurrence 3 of the text target is the read's third hit {third}: {italic}"
            ));
        }
        bg_om(
            &d.0,
            a,
            oa_office::OmCallKind::Call,
            "Worksheets(\"明细\")",
            "Activate",
            vec![],
        );
        step(
            "second 华东 bold",
            json!([{ "op": "format_text", "target": { "target": "find", "text": "华东", "occurrence": 2 }, "format": { "bold": true } }]),
        );
        let bold = bg_get(
            &d.0,
            a,
            &format!("Worksheets(\"明细\").Range(\"{second}\").Font"),
            "Bold",
        );
        let first_hit = hits["hits"][0]["address"].as_str().unwrap_or_default().to_owned();
        let not_bold = bg_get(
            &d.0,
            a,
            &format!("Worksheets(\"明细\").Range(\"{first_hit}\").Font"),
            "Bold",
        );
        if !(bold == json!(true) && not_bold == json!(false)) {
            fails.borrow_mut().push(format!("find occurrence 2 is the read's second hit {second}: {bold} / {first_hit} {not_bold} ({hits})"));
        }
        step(
            "statistics in English",
            json!([
                { "op": "add_sheet", "name": "统计" },
                { "op": "statistics", "sheet": "明细", "source": "D1:E13", "dest": "B2", "dest_sheet": "统计",
                  "measures": ["q1", "q3", "iqr", "cv"], "percentiles": [0.1, 0.9], "english": true },
            ]),
        );
        let st = range(&d.0, a, "统计", "B2:D8");
        let labels: Vec<&str> = st
            .iter()
            .filter_map(|r| r.first().and_then(Value::as_str))
            .collect();
        if labels != ["Statistic", "Q1", "Q3", "IQR", "CV", "P10", "P90"] {
            fails
                .borrow_mut()
                .push(format!("English statistics with percentiles: {st:?}"));
        }
        // Undo puts back fonts inside a cell, fills and borders.
        step(
            "note",
            json!([{ "op": "write_range", "sheet": "明细", "top_left": "A20", "values": [["重点说明文字"]] }]),
        );
        let undo = step(
            "format to undo",
            json!([
                { "op": "format_text", "target": { "target": "text", "in": { "target": "range", "sheet": "明细", "address": "A20" }, "chars": { "start": 0, "len": 2 } }, "format": { "bold": true, "color": "red", "size_steps": 2 } },
                { "op": "format_cells", "sheet": "明细", "address": "A20:C21", "format": { "fill": "yellow", "border": "thick", "merge": true } },
            ]),
        );
        if let Some(r) = undo {
            match bg_ask(
                &d.0,
                Rq::Undo {
                    token: r.undo,
                    snapshot: r.snapshot,
                },
            ) {
                Ok(Rs::Undone) => {}
                other => fails.borrow_mut().push(format!("undo of formatting: {other:?}")),
            }
        }
        let b = bg_get(
            &d.0,
            a,
            "Worksheets(\"明细\").Range(\"A20\").Characters(1,2).Font",
            "Bold",
        );
        let z = bg_get(
            &d.0,
            a,
            "Worksheets(\"明细\").Range(\"A20\").Characters(1,2).Font",
            "Size",
        );
        let pattern = bg_get(&d.0, a, "Worksheets(\"明细\").Range(\"B21\").Interior", "Pattern");
        let merged = bg_get(&d.0, a, "Worksheets(\"明细\").Range(\"A20\")", "MergeCells");
        let border = bg_get(
            &d.0,
            a,
            "Worksheets(\"明细\").Range(\"B21\").Borders(9)",
            "LineStyle",
        );
        if !(b == json!(false)
            && close_to(&z, 11.0)
            && close_to(&pattern, -4142.0)
            && merged == json!(false)
            && close_to(&border, -4142.0))
        {
            fails.borrow_mut().push(format!(
                "undo puts back bold {b}, size {z}, fill pattern {pattern}, merge {merged}, border {border}"
            ));
        }
        step(
            "rewrite part of a cell",
            json!([{ "op": "write_text", "target": { "target": "text", "in": { "target": "range", "sheet": "明细", "address": "A20" }, "find": { "text": "说明" } }, "at": "replace", "text": "解释" }]),
        );
        let text = range(&d.0, a, "明细", "A20");
        if text[0][0] != "重点解释文字" {
            fails
                .borrow_mut()
                .push(format!("part of A20 rewritten: {text:?}"));
        }
        close(&d.0, a);
    }
    let left = started.finish();
    if !left.is_empty() {
        fails.borrow_mut().push(format!(
            "EXCEL.EXE still running 30 s after the test quit it: {left:?}"
        ));
    }
    let fails = fails.into_inner();
    assert!(
        fails.is_empty(),
        "{} failures:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// Every Excel constant the S2 driver uses, against Excel's own type library (read through
/// `office.describe`), so a wrong number in a table cannot hide behind a test that uses the same
/// table.
#[test]
#[ignore = "needs Microsoft Excel"]
#[allow(clippy::too_many_lines)]
fn excel_s2_constants_match_the_type_library() {
    use crate::excel_chart::{chart_type_code, label_position_code, marker_code, trendline_code};
    use crate::excel_data::{aggregate_function, icon_set_code, show_as_code, validation_type};
    use crate::smoke_tests::{bg_enum, enum_of};
    use oa_office::{
        Aggregate, ChartType as C, IconSet as I, LabelPosition as L, MarkerStyle as M, ShowAs as S,
        TrendlineKind as T, ValidationKind as V,
    };
    let mut started = Started::new();
    let mut fails: Vec<String> = Vec::new();
    {
        let d = BgDriver(crate::ComDriver::background(30_000));
        let a = create(&d.0);
        started.note(&d.0);
        let mut checks: Vec<(&str, &str, i64)> = Vec::new();
        for (t, name) in [
            (C::Column, "xlColumnClustered"),
            (C::StackedColumn, "xlColumnStacked"),
            (C::StackedColumn100, "xlColumnStacked100"),
            (C::Column3d, "xl3DColumnClustered"),
            (C::Bar, "xlBarClustered"),
            (C::StackedBar, "xlBarStacked"),
            (C::StackedBar100, "xlBarStacked100"),
            (C::Line, "xlLine"),
            (C::LineMarkers, "xlLineMarkers"),
            (C::StackedLine, "xlLineStacked"),
            (C::StackedLine100, "xlLineStacked100"),
            (C::Pie, "xlPie"),
            (C::PieExploded, "xlPieExploded"),
            (C::PieOfPie, "xlPieOfPie"),
            (C::BarOfPie, "xlBarOfPie"),
            (C::Pie3d, "xl3DPie"),
            (C::Doughnut, "xlDoughnut"),
            (C::DoughnutExploded, "xlDoughnutExploded"),
            (C::Scatter, "xlXYScatter"),
            (C::ScatterLines, "xlXYScatterLines"),
            (C::ScatterLinesNoMarkers, "xlXYScatterLinesNoMarkers"),
            (C::ScatterSmooth, "xlXYScatterSmooth"),
            (C::ScatterSmoothNoMarkers, "xlXYScatterSmoothNoMarkers"),
            (C::Area, "xlArea"),
            (C::StackedArea, "xlAreaStacked"),
            (C::StackedArea100, "xlAreaStacked100"),
            (C::Radar, "xlRadar"),
            (C::RadarMarkers, "xlRadarMarkers"),
            (C::RadarFilled, "xlRadarFilled"),
            (C::Bubble, "xlBubble"),
        ] {
            checks.push((
                "XlChartType",
                name,
                i64::from(chart_type_code(t).unwrap_or(i32::MIN)),
            ));
        }
        for (p, name) in [
            (L::Above, "xlLabelPositionAbove"),
            (L::Below, "xlLabelPositionBelow"),
            (L::OutsideEnd, "xlLabelPositionOutsideEnd"),
            (L::InsideEnd, "xlLabelPositionInsideEnd"),
            (L::InsideBase, "xlLabelPositionInsideBase"),
            (L::BestFit, "xlLabelPositionBestFit"),
            (L::Right, "xlLabelPositionRight"),
            (L::Left, "xlLabelPositionLeft"),
            (L::Center, "xlLabelPositionCenter"),
        ] {
            checks.push(("XlDataLabelPosition", name, i64::from(label_position_code(p))));
        }
        for (m, name) in [
            (M::Square, "xlMarkerStyleSquare"),
            (M::Diamond, "xlMarkerStyleDiamond"),
            (M::Triangle, "xlMarkerStyleTriangle"),
            (M::Star, "xlMarkerStyleStar"),
            (M::Circle, "xlMarkerStyleCircle"),
            (M::Plus, "xlMarkerStylePlus"),
            (M::X, "xlMarkerStyleX"),
            (M::None, "xlMarkerStyleNone"),
            (M::Dot, "xlMarkerStyleDot"),
            (M::Dash, "xlMarkerStyleDash"),
            (M::Auto, "xlMarkerStyleAutomatic"),
        ] {
            checks.push(("XlMarkerStyle", name, i64::from(marker_code(m))));
        }
        for (k, name) in [
            (T::Linear, "xlLinear"),
            (T::Exponential, "xlExponential"),
            (T::Logarithmic, "xlLogarithmic"),
            (T::Polynomial, "xlPolynomial"),
            (T::Power, "xlPower"),
            (T::MovingAverage, "xlMovingAvg"),
        ] {
            checks.push(("XlTrendlineType", name, i64::from(trendline_code(k))));
        }
        for (s, name) in [
            (S::Normal, "xlNoAdditionalCalculation"),
            (S::PercentOfTotal, "xlPercentOfTotal"),
            (S::PercentOfRow, "xlPercentOfRow"),
            (S::PercentOfColumn, "xlPercentOfColumn"),
            (S::RunningTotal, "xlRunningTotal"),
            (S::RankAsc, "xlRankAscending"),
            (S::RankDesc, "xlRankDecending"),
            (S::Index, "xlIndex"),
        ] {
            checks.push(("XlPivotFieldCalculation", name, i64::from(show_as_code(s))));
        }
        for (g, name) in [
            (Aggregate::Sum, "xlSum"),
            (Aggregate::Count, "xlCount"),
            (Aggregate::Average, "xlAverage"),
            (Aggregate::Max, "xlMax"),
            (Aggregate::Min, "xlMin"),
            (Aggregate::CountNums, "xlCountNums"),
            (Aggregate::Stdev, "xlStDev"),
            (Aggregate::StdevP, "xlStDevP"),
            (Aggregate::Var, "xlVar"),
            (Aggregate::VarP, "xlVarP"),
            (Aggregate::Product, "xlProduct"),
        ] {
            checks.push(("XlConsolidationFunction", name, i64::from(aggregate_function(g))));
        }
        for (v, name) in [
            (V::Any, "xlValidateInputOnly"),
            (V::Whole, "xlValidateWholeNumber"),
            (V::Decimal, "xlValidateDecimal"),
            (V::List, "xlValidateList"),
            (V::Date, "xlValidateDate"),
            (V::Time, "xlValidateTime"),
            (V::TextLength, "xlValidateTextLength"),
            (V::Custom, "xlValidateCustom"),
        ] {
            checks.push(("XlDVType", name, i64::from(validation_type(v))));
        }
        for (i, name) in [
            (I::ThreeArrows, "xl3Arrows"),
            (I::ThreeArrowsGray, "xl3ArrowsGray"),
            (I::ThreeFlags, "xl3Flags"),
            (I::ThreeTrafficLights, "xl3TrafficLights1"),
            (I::ThreeSigns, "xl3Signs"),
            (I::ThreeSymbols, "xl3Symbols"),
            (I::FourArrows, "xl4Arrows"),
            (I::FourRatings, "xl4CRV"),
            (I::FiveArrows, "xl5Arrows"),
            (I::FiveRatings, "xl5CRV"),
            (I::FiveQuarters, "xl5Quarters"),
            (I::ThreeStars, "xl3Stars"),
            (I::ThreeTriangles, "xl3Triangles"),
            (I::FiveBoxes, "xl5Boxes"),
        ] {
            checks.push(("XlIconSet", name, i64::from(icon_set_code(i))));
        }
        for (ext, name) in [
            ("ods", "xlOpenDocumentSpreadsheet"),
            ("csv", "xlCSVUTF8"),
            ("xlsm", "xlOpenXMLWorkbookMacroEnabled"),
            ("xlsx", "xlOpenXMLWorkbook"),
            ("xls", "xlExcel8"),
            ("xlsb", "xlExcel12"),
        ] {
            checks.push((
                "XlFileFormat",
                name,
                i64::from(crate::save::excel_format_for(&format!("x.{ext}"))),
            ));
        }
        // The ANSI CSV an in-place save writes back to a CSV that was not UTF-8.
        checks.push(("XlFileFormat", "xlCSV", i64::from(crate::save::XL_CSV)));
        let mut cache: std::collections::HashMap<&str, Vec<(String, i64)>> = std::collections::HashMap::new();
        for (enum_name, member, ours) in checks {
            let members = cache
                .entry(enum_name)
                .or_insert_with(|| bg_enum(&d.0, a, enum_name));
            match enum_of(members, member) {
                Some(v) if v == ours => {}
                Some(v) => fails.push(format!("{enum_name}.{member} = {v}, the driver uses {ours}")),
                None => fails.push(format!(
                    "{enum_name} has no {member}; it has {:?}",
                    members.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>()
                )),
            }
        }
        close(&d.0, a);
    }
    let left = started.finish();
    if !left.is_empty() {
        fails.push(format!(
            "EXCEL.EXE still running 30 s after the test quit it: {left:?}"
        ));
    }
    assert!(
        fails.is_empty(),
        "{} mismatches:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// With "Trust access to the VBA project object model" off (this machine), add_macro_module is
/// refused with the Trust Center message and the route without VBA, and the batch it was in is
/// rolled back: nothing is left half-done.
#[test]
#[ignore = "needs Microsoft Excel"]
fn excel_vba_module_is_refused_cleanly_while_vba_access_is_off() {
    let mut started = Started::new();
    let mut fails: Vec<String> = Vec::new();
    {
        let d = BgDriver(crate::ComDriver::background(30_000));
        let a = create(&d.0);
        started.note(&d.0);
        let sheets = bg_read(&d.0, a, json!({ "query": "sheets" }));
        println!("sheets: {sheets}");
        if sheets["vba_access"] == true {
            println!("NOTE: VBA project access is on here; the refusal cannot be checked");
        } else {
            let r = bg_apply(
                &d.0,
                a,
                json!([
                    { "op": "write_range", "top_left": "A1", "values": [["保留"]] },
                    { "op": "add_macro_module", "module": "Report",
                      "code": "Public Function Hi() As String\nHi = \"hi\"\nEnd Function" },
                ]),
            );
            println!("refusal: {r:?}");
            match r {
                Ok(_) => fails.push("add_macro_module was not refused".into()),
                Err(e) => {
                    if !(e.contains(crate::macro_ops::TRUST_CENTER_MESSAGE)
                        && e.contains("script.run")
                        && e.contains("write_range")
                        && e.contains("workbook is unchanged"))
                    {
                        fails.push(format!(
                            "the refusal names the setting, the route without VBA and the rollback: {e}"
                        ));
                    }
                }
            }
            let a1 = range(&d.0, a, "", "A1");
            if !a1.first().and_then(|r| r.first()).is_some_and(Value::is_null) {
                fails.push(format!("the batch was rolled back (A1 empty): {a1:?}"));
            }
            let after = bg_read(&d.0, a, json!({ "query": "sheets" }));
            if after["has_vba"] != false {
                fails.push(format!("no VBA project was left behind: {after}"));
            }
            // run_macro of a macro that does not exist is a clear error too, not a dialog.
            // A macro that never ran changed nothing: the rollback of its batch is complete.
            let run = bg_apply(
                &d.0,
                a,
                json!([
                    { "op": "write_range", "top_left": "Z1", "values": [["先写"]] },
                    { "op": "run_macro", "name": "Nothing.Here" },
                ]),
            );
            println!("run_macro: {run:?}");
            match run {
                Ok(_) => fails.push("running a macro that is not there fails".into()),
                Err(e) if !e.contains("the whole edit was undone") => {
                    fails.push(format!("a macro that never ran leaves a complete rollback: {e}"));
                }
                Err(_) => {}
            }
            let z1 = range(&d.0, a, "", "Z1");
            if !z1.first().and_then(|r| r.first()).is_some_and(Value::is_null) {
                fails.push(format!("the macro's batch was rolled back (Z1 empty): {z1:?}"));
            }
        }
        close(&d.0, a);
    }
    let left = started.finish();
    if !left.is_empty() {
        fails.push(format!(
            "EXCEL.EXE still running 30 s after the test quit it: {left:?}"
        ));
    }
    assert!(
        fails.is_empty(),
        "{} failures:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// Undo a report's batch.
fn undo(d: &crate::ComDriver, r: oa_office::EditReport) -> Result<(), String> {
    match bg_ask(
        d,
        Rq::Undo {
            token: r.undo,
            snapshot: r.snapshot,
        },
    ) {
        Ok(Rs::Undone) => Ok(()),
        other => Err(format!("{other:?}")),
    }
}

/// The first value of a range read.
fn cell(d: &crate::ComDriver, s: DocSession, sheet: &str, address: &str) -> Value {
    range(d, s, sheet, address)
        .first()
        .and_then(|r| r.first())
        .cloned()
        .unwrap_or(Value::Null)
}

/// The S2 review's findings on a real Excel: a chart renamed in its own batch is still undone,
/// table headers Excel rewrites come back, a validation that covered part of the range is not
/// silently deleted by the undo, a pivot table never covers filled cells (and never asks about
/// it), rich text written over comes back with its formatting, a macro that never ran leaves a
/// complete rollback, a bare document target is refused, and find reads numbers and dates the way
/// the cells show them — on small and on very large sheets.
#[test]
#[ignore = "needs Microsoft Excel"]
#[allow(clippy::too_many_lines)]
fn excel_s2_review_fixes() {
    let mut started = Started::new();
    let fails: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
    let check = |ok: bool, m: String| {
        if ok {
            println!("ok   {m}");
        } else {
            println!("FAIL {m}");
            fails.borrow_mut().push(m);
        }
    };
    {
        let d = BgDriver(crate::ComDriver::background(30_000));
        let a = create(&d.0);
        started.note(&d.0);
        let first = bg_read(&d.0, a, json!({ "query": "sheets" }))["sheets"][0]["name"]
            .as_str()
            .expect("a sheet")
            .to_owned();
        let mut source = vec![json!(["地区", "季度", "销售额"])];
        for (i, region) in ["华东", "华南", "华北"].iter().enumerate() {
            for q in 1..=4usize {
                source.push(json!([region, format!("Q{q}"), 100 * (i + 1) + 10 * q]));
            }
        }
        bg_apply(
            &d.0,
            a,
            json!([
                { "op": "rename_sheet", "from": first, "to": "表" },
                { "op": "write_range", "sheet": "表", "top_left": "A1", "values": [
                    ["月份", "销售额", "成本"], ["1月", 100, 60], ["2月", 120, 70], ["3月", 90, 50],
                    ["4月", 150, 80], ["5月", 130, 75]] },
                { "op": "add_sheet", "name": "源" },
                { "op": "write_range", "sheet": "源", "top_left": "A1", "values": source },
                { "op": "add_sheet", "name": "汇总" },
                { "op": "write_range", "sheet": "汇总", "top_left": "D5", "values": [
                    ["备注1", "备注2"], ["备注3", "备注4"], ["备注5", "备注6"], ["备注7", "备注8"]] },
                { "op": "add_sheet", "name": "汇总2" },
                { "op": "write_range", "sheet": "汇总2", "top_left": "Z30", "values": [["远处的备注"]] },
            ]),
        )
        .expect("fixture");
        let activate = |sheet: &str| {
            call(&d.0, a, &format!("Worksheets(\"{sheet}\")"), "Activate", vec![]);
        };
        let charts = || bg_get(&d.0, a, "Worksheets(\"表\").ChartObjects", "Count");

        // 1. A chart renamed in the batch that created it: undo and rollback both remove it.
        match bg_apply(
            &d.0,
            a,
            json!([
                { "op": "create_chart", "sheet": "表", "source": "A1:C6", "chart_type": "column" },
                { "op": "format_chart", "sheet": "表", "chart": 1, "name": "销售趋势" },
                { "op": "format_series", "sheet": "表", "chart": "销售趋势", "series": 1, "color": "#5B9BD5" },
            ]),
        ) {
            Ok(r) => {
                check(
                    !r.summary.contains(oa_office::NOT_FULLY_UNDONE),
                    format!(
                        "a chart new in its batch is formatted without an undo note: {}",
                        r.summary
                    ),
                );
                let undone = undo(&d.0, r);
                check(
                    undone.is_ok() && num(&charts()) == 0.0,
                    format!("undo removes the renamed chart: {undone:?}, {} charts", charts()),
                );
            }
            Err(e) => check(false, format!("create + rename a chart: {e}")),
        }
        let rolled = bg_apply(
            &d.0,
            a,
            json!([
                { "op": "create_chart", "sheet": "表", "source": "A1:C6", "chart_type": "line" },
                { "op": "format_chart", "sheet": "表", "chart": 1, "name": "改名图" },
                { "op": "write_range", "sheet": "没有这个表", "top_left": "A1", "values": [[1]] },
            ]),
        );
        check(
            rolled
                .as_ref()
                .is_err_and(|e| e.contains("the whole edit was undone"))
                && num(&charts()) == 0.0,
            format!(
                "a failed batch takes the renamed chart away: {rolled:?}, {} charts",
                charts()
            ),
        );

        // 2. Table headers Excel rewrites (blank, repeated, a number) come back with the undo.
        bg_apply(
            &d.0,
            a,
            json!([{ "op": "write_range", "sheet": "表", "top_left": "E1", "values": [
                ["地区", null, "金额", null, "金额", "金额", null, 2024],
                ["华东", 1, 2, null, 3, 4, null, 5],
                ["华南", 6, 7, null, 8, 9, null, 10]] }]),
        )
        .expect("table data");
        match bg_apply(
            &d.0,
            a,
            json!([
                { "op": "create_table", "sheet": "表", "address": "E1:G3" },
                { "op": "create_table", "sheet": "表", "address": "I1:J3" },
                { "op": "create_table", "sheet": "表", "address": "L1:L3" },
            ]),
        ) {
            Ok(r) => {
                let rewritten = range(&d.0, a, "表", "E1:L1");
                println!("headers as tables: {rewritten:?}");
                let undone = undo(&d.0, r);
                let headers = range(&d.0, a, "表", "E1:L1");
                let row = headers.first().cloned().unwrap_or_default();
                check(
                    undone.is_ok()
                        && row.first() == Some(&json!("地区"))
                        && row.get(1).is_some_and(Value::is_null)
                        && row.get(4) == Some(&json!("金额"))
                        && row.get(5) == Some(&json!("金额"))
                        && row.get(7).is_some_and(|v| close_to(v, 2024.0)),
                    format!("the headers are as they were after the undo: {undone:?} {headers:?}"),
                );
                let tables = bg_get(&d.0, a, "Worksheets(\"表\").ListObjects", "Count");
                check(num(&tables) == 0.0, format!("no table left: {tables}"));
            }
            Err(e) => check(false, format!("create tables: {e}")),
        }

        // 3. A validation over part of the range: the undo does not delete it silently.
        bg_apply(
            &d.0,
            a,
            json!([{ "op": "data_validation", "sheet": "表", "address": "B2:B5", "kind": "list", "values": ["是", "否"] }]),
        )
        .expect("the user's list validation");
        match bg_apply(
            &d.0,
            a,
            json!([{ "op": "data_validation", "sheet": "表", "address": "B2:B10", "kind": "whole",
                     "operator": "between", "formula1": "0", "formula2": "100" }]),
        ) {
            Ok(r) => {
                check(
                    r.summary.contains(oa_office::NOT_FULLY_UNDONE),
                    format!(
                        "replacing part of a validation says the undo is partial: {}",
                        r.summary
                    ),
                );
                let undone = undo(&d.0, r);
                let kind = bg_get(&d.0, a, "Worksheets(\"表\").Range(\"B3\").Validation", "Type");
                println!("after undo: {undone:?}, B3 validation type {kind}");
            }
            Err(e) => check(false, format!("validation over part of a validated range: {e}")),
        }

        // 4. A pivot table that would grow over filled cells is refused, without a question, and
        //    the cells keep what they held; one that misses them needs no undo note.
        let pivot = |dest: &str| {
            json!([{ "op": "create_pivot", "source_sheet": "源", "source": "A1:C13", "dest_sheet": dest,
                     "rows": ["地区"], "columns": ["季度"], "values": ["销售额"] }])
        };
        let t0 = std::time::Instant::now();
        let refused = bg_apply(&d.0, a, pivot("汇总"));
        let notes = range(&d.0, a, "汇总", "D5:E8");
        let pivots = bg_get(&d.0, a, "Worksheets(\"汇总\").PivotTables", "Count");
        check(
            refused
                .as_ref()
                .is_err_and(|e| e.contains("would cover cells") && e.contains("D5:E8"))
                && notes.first().and_then(|r| r.first()) == Some(&json!("备注1"))
                && notes.get(3).and_then(|r| r.get(1)) == Some(&json!("备注8"))
                && num(&pivots) == 0.0
                && t0.elapsed().as_secs() < 20,
            format!(
                "a pivot over filled cells is refused in {:?}: {refused:?}; D5:E8 {notes:?}; {pivots} pivots",
                t0.elapsed()
            ),
        );
        match bg_apply(&d.0, a, pivot("汇总2")) {
            Ok(r) => {
                check(
                    !r.summary.contains(oa_office::NOT_FULLY_UNDONE),
                    format!("a pivot beside filled cells needs no undo note: {}", r.summary),
                );
                let undone = undo(&d.0, r);
                let left = bg_get(&d.0, a, "Worksheets(\"汇总2\").PivotTables", "Count");
                let a3 = cell(&d.0, a, "汇总2", "A3");
                let far = cell(&d.0, a, "汇总2", "Z30");
                check(
                    undone.is_ok() && num(&left) == 0.0 && a3.is_null() && far == json!("远处的备注"),
                    format!(
                        "its undo removes it and keeps the far note: {undone:?} {left} A3 {a3} Z30 {far}"
                    ),
                );
            }
            Err(e) => check(false, format!("pivot beside filled cells: {e}")),
        }

        // 5. Rich text written over: the undo puts the runs back.
        bg_apply(
            &d.0,
            a,
            json!([
                { "op": "write_range", "sheet": "表", "top_left": "A20", "values": [["请核对：本行数据待核对"]] },
                { "op": "format_text", "target": { "target": "text", "in": { "target": "range", "sheet": "表", "address": "A20" },
                  "find": { "text": "待核对" } }, "format": { "bold": true, "color": "red" } },
            ]),
        )
        .expect("rich text");
        let run = |at: &str, member: &str| {
            bg_get(
                &d.0,
                a,
                &format!("Worksheets(\"表\").Range(\"A20\").Characters({at}).Font"),
                member,
            )
        };
        println!(
            "before: 9,3 bold {} color {}",
            run("9,3", "Bold"),
            run("9,3", "Color")
        );
        match bg_apply(
            &d.0,
            a,
            json!([{ "op": "write_text", "target": { "target": "text", "in": { "target": "range", "sheet": "表", "address": "A20" },
                     "find": { "text": "本行" } }, "at": "replace", "text": "该行" }]),
        ) {
            Ok(r) => {
                check(
                    !r.summary.contains(oa_office::NOT_FULLY_UNDONE),
                    format!(
                        "rewriting rich text keeps a full undo: {} {:?}",
                        r.summary, r.warnings
                    ),
                );
                let reset = run("9,3", "Bold");
                let undone = undo(&d.0, r);
                let text = cell(&d.0, a, "表", "A20");
                let (bold, color, plain) = (run("9,3", "Bold"), run("9,3", "Color"), run("1,8", "Bold"));
                check(
                    undone.is_ok()
                        && text == json!("请核对：本行数据待核对")
                        && bold == json!(true)
                        && close_to(&color, 255.0)
                        && plain == json!(false),
                    format!(
                        "the undo brings the text and its runs back (bold after the write: {reset}): {undone:?} {text} bold {bold} color {color} rest bold {plain}"
                    ),
                );
            }
            Err(e) => check(false, format!("write over rich text: {e}")),
        }

        // 6. A macro that never ran: the rollback is complete.
        let ran = bg_apply(
            &d.0,
            a,
            json!([
                { "op": "write_range", "sheet": "表", "top_left": "P1", "values": [["先写"]] },
                { "op": "run_macro", "name": "Nothing.Here" },
            ]),
        );
        check(
            ran.as_ref()
                .is_err_and(|e| e.contains("the whole edit was undone"))
                && cell(&d.0, a, "表", "P1").is_null(),
            format!("a macro that is not there leaves the workbook unchanged: {ran:?}"),
        );

        // 7. A bare document target is refused before anything changes.
        activate("表");
        let doc = bg_apply(
            &d.0,
            a,
            json!([{ "op": "delete", "target": { "target": "document" } }]),
        );
        check(
            doc.as_ref().is_err_and(|e| e.contains("no document target"))
                && cell(&d.0, a, "表", "A1") == json!("月份"),
            format!("delete of the document target is refused: {doc:?}"),
        );

        // 8. Find reads dates and percentages as the cells show them; a find target counts alike.
        bg_apply(
            &d.0,
            a,
            json!([
                { "op": "set_formula", "sheet": "表", "address": "M1", "formula": "=DATE(2026,10,1)" },
                { "op": "format_cells", "sheet": "表", "address": "M1", "format": { "number_format": "yyyy/m/d" } },
                { "op": "write_range", "sheet": "表", "top_left": "N1", "values": [[0.125]] },
                { "op": "format_cells", "sheet": "表", "address": "N1", "format": { "number_format": "0.0%" } },
            ]),
        )
        .expect("date and percent");
        let hits = |text: &str| bg_read(&d.0, a, json!({ "query": "find", "text": text }));
        let date = hits("2026/10/1");
        let pct = hits("12.5%");
        let raw = hits("46296");
        println!("find: {date} {pct} {raw}");
        let at = |v: &Value, address: &str| {
            v["hits"]
                .as_array()
                .is_some_and(|h| h.iter().any(|h| h["sheet"] == "表" && h["address"] == address))
        };
        check(
            at(&date, "M1") && date["hits"][0]["text"] == "2026/10/1",
            format!("a date is found as shown: {date}"),
        );
        check(at(&pct, "N1"), format!("a percentage is found as shown: {pct}"));
        check(
            !at(&raw, "M1"),
            format!("not by the serial number underneath: {raw}"),
        );
        activate("表");
        match bg_apply(
            &d.0,
            a,
            json!([{ "op": "format_text", "target": { "target": "find", "text": "12.5%" }, "format": { "italic": true } }]),
        ) {
            Ok(_) => {
                let italic = bg_get(&d.0, a, "Worksheets(\"表\").Range(\"N1\").Font", "Italic");
                check(
                    italic == json!(true),
                    format!("the find target reaches the shown 12.5%: {italic}"),
                );
            }
            Err(e) => check(false, format!("find target on a percentage: {e}")),
        }
        // A sheet too large to read at once is searched by Excel, also by what it shows.
        bg_apply(
            &d.0,
            a,
            json!([
                { "op": "add_sheet", "name": "大" },
                { "op": "write_range", "sheet": "大", "top_left": "A1", "values": [[0.125]] },
                { "op": "format_cells", "sheet": "大", "address": "A1", "format": { "number_format": "0.0%" } },
                { "op": "write_range", "sheet": "大", "top_left": "B200001", "values": [[1]] },
            ]),
        )
        .expect("a large sheet");
        let big = hits("12.5%");
        check(
            big["hits"]
                .as_array()
                .is_some_and(|h| h.iter().any(|h| h["sheet"] == "大" && h["address"] == "A1")),
            format!("a large sheet is searched by what it shows: {big}"),
        );
        close(&d.0, a);
    }
    let left = started.finish();
    check(
        left.is_empty(),
        format!("no EXCEL.EXE of the test left 30 s after it quit: {left:?}"),
    );
    let fails = fails.into_inner();
    assert!(
        fails.is_empty(),
        "{} failures:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// Saves go to the workbook's own file: after a save as, an in-place save writes the new file
/// and leaves the original alone; a .xlsm saved, reopened, edited and saved in place stays a
/// macro-enabled workbook (xlOpenXMLWorkbookMacroEnabled = 52).
#[test]
#[ignore = "needs Microsoft Excel"]
#[allow(clippy::too_many_lines)]
fn excel_in_place_saves_go_to_the_workbook_s_own_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let original = dir.path().join("原.xlsx");
    let renamed = dir.path().join("新.xlsx");
    let xlsm = dir.path().join("宏.xlsm");
    let mut started = Started::new();
    let mut fails: Vec<String> = Vec::new();
    {
        let d = BgDriver(crate::ComDriver::background(30_000));
        for (path, text) in [(&original, "原"), (&xlsm, "宏")] {
            let a = create(&d.0);
            started.note(&d.0);
            bg_apply(
                &d.0,
                a,
                json!([{ "op": "write_range", "top_left": "A1", "values": [[text, null], ["数", 1]] }]),
            )
            .expect("data");
            if let Err(e) = save(
                &d.0,
                a,
                SaveTarget::SaveAs {
                    path: path.display().to_string(),
                },
            ) {
                fails.push(format!("save as {}: {e}", path.display()));
            }
            close(&d.0, a);
        }
    }
    let _ = started.wait_gone();
    {
        let d = BgDriver(crate::ComDriver::background(30_000));
        let (s, _) = open(&d.0, &original);
        started.note(&d.0);
        for (step, value) in [("edit 1", 1), ("save as", 0), ("edit 2", 2)] {
            let done = if value == 0 {
                save(
                    &d.0,
                    s,
                    SaveTarget::SaveAs {
                        path: renamed.display().to_string(),
                    },
                )
                .map(drop)
            } else {
                bg_apply(
                    &d.0,
                    s,
                    json!([{ "op": "write_range", "top_left": "B1", "values": [[value]] }]),
                )
                .map(drop)
            };
            if let Err(e) = done {
                fails.push(format!("{step}: {e}"));
            }
        }
        match save(&d.0, s, SaveTarget::Save) {
            Ok(w) => println!("saved in place after a save as {w:?}"),
            Err(e) => fails.push(format!("save in place after a save as: {e}")),
        }
        close(&d.0, s);
        let (m, _) = open(&d.0, &xlsm);
        let format = bg_read(&d.0, m, json!({ "query": "sheets" }))["file_format"].clone();
        if format != json!(52) {
            fails.push(format!("the reopened .xlsm is macro-enabled (52): {format}"));
        }
        if cell(&d.0, m, "", "A1") != json!("宏") {
            fails.push("the .xlsm keeps its data".into());
        }
        if let Err(e) = bg_apply(
            &d.0,
            m,
            json!([{ "op": "write_range", "top_left": "B1", "values": [["改"]] }]),
        ) {
            fails.push(format!("edit .xlsm: {e}"));
        }
        match save(&d.0, m, SaveTarget::Save) {
            Ok(w) if w.is_empty() => println!("saved .xlsm in place"),
            Ok(w) => fails.push(format!(
                "a .xlsm without code saves in place without a word: {w:?}"
            )),
            Err(e) => fails.push(format!("save .xlsm in place: {e}")),
        }
        close(&d.0, m);
    }
    let _ = started.wait_gone();
    {
        let d = BgDriver(crate::ComDriver::background(30_000));
        let (o, _) = open(&d.0, &original);
        started.note(&d.0);
        let b1 = cell(&d.0, o, "", "B1");
        if !b1.is_null() {
            fails.push(format!("the original is left as it was (B1 empty): {b1}"));
        }
        close(&d.0, o);
        let (n, _) = open(&d.0, &renamed);
        let b1 = cell(&d.0, n, "", "B1");
        if !close_to(&b1, 2.0) {
            fails.push(format!("the in-place save went to 新.xlsx (B1 = 2): {b1}"));
        }
        close(&d.0, n);
        let (m, _) = open(&d.0, &xlsm);
        let format = bg_read(&d.0, m, json!({ "query": "sheets" }))["file_format"].clone();
        let b1 = cell(&d.0, m, "", "B1");
        if !(format == json!(52) && b1 == json!("改")) {
            fails.push(format!(
                "the .xlsm saved in place is still a .xlsm with the edit: {format} {b1}"
            ));
        }
        close(&d.0, m);
    }
    let left = started.finish();
    if !left.is_empty() {
        fails.push(format!(
            "EXCEL.EXE still running 30 s after the test quit it: {left:?}"
        ));
    }
    assert!(
        fails.is_empty(),
        "{} failures:\n{}",
        fails.len(),
        fails.join("\n")
    );
}
