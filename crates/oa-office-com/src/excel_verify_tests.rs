//! Independent real-Excel check of stage S2, written apart from the implementer's tests: a sales
//! table → pie / bar / line / combo charts read back raw → a statistics block compared with values
//! computed here → a pivot with sum, average and % of total → part of one cell's text through a
//! find target → size_steps over mixed sizes → refusals that name the problem → dynamic-array
//! spills → VBA access off → save .xlsx, close, quit, reopen in a new hidden instance, save as
//! .ods, reopen it, quit; no EXCEL.EXE left. Ignored by default; run with
//! `cargo test -p oa-office-com --lib -- --ignored --test-threads=1 excel_verify`.
//!
//! Only hidden private instances of the test's own (the driver in background mode), one at a time.
#![allow(clippy::expect_used, clippy::panic, clippy::print_stdout)] // results are printed for the reader

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;

use oa_office::{DocSession, OfficeRequest as Rq, OfficeResponse as Rs, SaveTarget};
use serde_json::{Value, json};

use crate::smoke_tests::{BgDriver, bg_apply, bg_ask, bg_get, bg_om, bg_read, num, wait_exit};

const SALES: [f64; 10] = [123.0, 87.0, 245.0, 310.0, 156.0, 98.0, 201.0, 177.0, 64.0, 289.0];
const COST: [f64; 10] = [80.0, 60.0, 150.0, 190.0, 99.0, 70.0, 120.0, 110.0, 50.0, 160.0];
const GROWTH: [f64; 10] = [0.05, 0.12, 0.08, 0.15, 0.03, 0.09, 0.11, 0.07, 0.02, 0.14];
const REGIONS: [&str; 3] = ["华东", "华南", "华北"];
const A14: &str = "本月合计：合计数据待核对";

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

struct Log {
    fails: RefCell<Vec<String>>,
}

impl Log {
    fn check(&self, ok: bool, m: impl Into<String>) {
        let m = m.into();
        if ok {
            println!("ok   {m}");
        } else {
            println!("FAIL {m}");
            self.fails.borrow_mut().push(m);
        }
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

fn open(d: &crate::ComDriver, path: &Path) -> Result<(DocSession, Vec<String>), String> {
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
        }) => Ok((session, warnings)),
        other => Err(format!("open {}: {other:?}", path.display())),
    }
}

fn save_as(d: &crate::ComDriver, session: DocSession, path: &Path) -> Result<Vec<String>, String> {
    match bg_ask(
        d,
        Rq::Save {
            session,
            target: SaveTarget::SaveAs {
                path: path.display().to_string(),
            },
        },
    ) {
        Ok(Rs::Saved) => Ok(Vec::new()),
        Ok(Rs::SavedWith(report)) => Ok(report.warnings),
        other => Err(format!("{other:?}")),
    }
}

fn close(d: &crate::ComDriver, session: DocSession, log: &Log) {
    match bg_ask(d, Rq::Close { session, save: false }) {
        Ok(Rs::Closed) => println!("ok   closed"),
        other => log.check(false, format!("close: {other:?}")),
    }
}

fn rows(v: &Value) -> Vec<Vec<Value>> {
    v["rows"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|r| r.as_array().cloned().unwrap_or_default())
        .collect()
}

fn range(d: &crate::ComDriver, s: DocSession, sheet: &str, address: &str) -> Vec<Vec<Value>> {
    rows(&bg_read(
        d,
        s,
        json!({ "query": "range", "sheet": sheet, "address": address }),
    ))
}

fn cell(rows: &[Vec<Value>], r: usize, c: usize) -> Value {
    rows.get(r).and_then(|x| x.get(c)).cloned().unwrap_or(Value::Null)
}

fn near(v: &Value, want: f64) -> bool {
    (num(v) - want).abs() < 1e-6 * want.abs().max(1.0)
}

// ---- statistics computed here, the way Excel defines them ----

fn mean(x: &[f64]) -> f64 {
    x.iter().sum::<f64>() / x.len() as f64
}

fn var_s(x: &[f64]) -> f64 {
    let m = mean(x);
    x.iter().map(|v| (v - m).powi(2)).sum::<f64>() / (x.len() as f64 - 1.0)
}

fn sorted(x: &[f64]) -> Vec<f64> {
    let mut s = x.to_vec();
    s.sort_by(f64::total_cmp);
    s
}

/// PERCENTILE.INC / QUARTILE.INC: linear between the order statistics at (n - 1) p.
fn pct_inc(x: &[f64], p: f64) -> f64 {
    let s = sorted(x);
    let pos = (s.len() as f64 - 1.0) * p;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    s[lo] + (pos - lo as f64) * (s[hi] - s[lo])
}

fn median(x: &[f64]) -> f64 {
    pct_inc(x, 0.5)
}

/// Excel's SKEW: n / ((n-1)(n-2)) Σ ((x - mean) / s)^3.
fn skew(x: &[f64]) -> f64 {
    let n = x.len() as f64;
    let m = mean(x);
    let s = var_s(x).sqrt();
    n / ((n - 1.0) * (n - 2.0)) * x.iter().map(|v| ((v - m) / s).powi(3)).sum::<f64>()
}

/// count, sum, mean, median, stdev, var, min, max, q1, q3, skew, p10, p90.
fn expected_stats(x: &[f64]) -> Vec<(&'static str, f64)> {
    let s = sorted(x);
    vec![
        ("count", x.len() as f64),
        ("sum", x.iter().sum()),
        ("mean", mean(x)),
        ("median", median(x)),
        ("stdev", var_s(x).sqrt()),
        ("var", var_s(x)),
        ("min", s[0]),
        ("max", s[s.len() - 1]),
        ("q1", pct_inc(x, 0.25)),
        ("q3", pct_inc(x, 0.75)),
        ("skew", skew(x)),
        ("p10", pct_inc(x, 0.1)),
        ("p90", pct_inc(x, 0.9)),
    ]
}

/// Counts in (-inf,100], (100,200], (200,300], (300,inf).
fn expected_bins(x: &[f64]) -> [f64; 4] {
    let mut out = [0.0; 4];
    for v in x {
        let i = if *v <= 100.0 {
            0
        } else if *v <= 200.0 {
            1
        } else if *v <= 300.0 {
            2
        } else {
            3
        };
        out[i] += 1.0;
    }
    out
}

fn table() -> Value {
    let mut out = vec![json!(["月份", "地区", "销售额", "成本", "增长率"])];
    for i in 0..10 {
        out.push(json!([
            format!("{}月", i + 1),
            REGIONS[i % 3],
            SALES[i],
            COST[i],
            GROWTH[i]
        ]));
    }
    Value::Array(out)
}

fn chart<'a>(sheet: &'a Value, name: &str) -> &'a Value {
    sheet["charts"]
        .as_array()
        .and_then(|all| all.iter().find(|c| c["name"] == name))
        .unwrap_or(&Value::Null)
}

fn sheet_of<'a>(sheets: &'a Value, name: &str) -> &'a Value {
    sheets["sheets"]
        .as_array()
        .and_then(|all| all.iter().find(|s| s["name"] == name))
        .unwrap_or(&Value::Null)
}

/// The data, the statistics block and the spills: what any format keeps (also .ods).
fn verify_values(d: &crate::ComDriver, s: DocSession, stage: &str, log: &Log) {
    let data = range(d, s, "数据", "A1:E11");
    let want = table();
    let mut same = data.len() == 11;
    for (r, row) in want.as_array().into_iter().flatten().enumerate() {
        for (c, v) in row.as_array().into_iter().flatten().enumerate() {
            let got = cell(&data, r, c);
            let ok = if v.is_number() {
                near(&got, v.as_f64().unwrap_or(f64::NAN))
            } else {
                &got == v
            };
            same &= ok;
        }
    }
    log.check(
        same,
        format!("[{stage}] the sales table reads back as written: {data:?}"),
    );
    // Statistics: H1:J20.
    let block = range(d, s, "数据", "H1:J20");
    println!("[{stage}] statistics block: {block:?}");
    for (col, values, name) in [(1, &SALES[..], "销售额"), (2, &COST[..], "成本")] {
        log.check(
            cell(&block, 0, col) == name,
            format!(
                "[{stage}] statistics header {col} is {name}: {}",
                cell(&block, 0, col)
            ),
        );
        for (i, (what, v)) in expected_stats(values).iter().enumerate() {
            let got = cell(&block, i + 1, col);
            log.check(
                near(&got, *v),
                format!(
                    "[{stage}] {name} {what} = {v} (computed here): Excel {got} (label {})",
                    cell(&block, i + 1, 0)
                ),
            );
        }
        let bins = expected_bins(values);
        for (i, want) in bins.iter().enumerate() {
            let got = cell(&block, 16 + i, col);
            log.check(
                near(&got, *want),
                format!(
                    "[{stage}] {name} bin {} count {want}: Excel {got} (label {})",
                    i + 1,
                    cell(&block, 16 + i, 0)
                ),
            );
        }
    }
    let f = rows(&bg_read(
        d,
        s,
        json!({ "query": "range", "sheet": "数据", "address": "I2:I13", "values": "formula" }),
    ));
    log.check(
        cell(&f, 0, 0).as_str().is_some_and(|x| x.starts_with("=COUNT("))
            && cell(&f, 10, 0).as_str().is_some_and(|x| x.starts_with("=SKEW(")),
        format!("[{stage}] the statistics are live formulas: {f:?}"),
    );
    // Spills: =SEQUENCE(5) in N2, =C2:C6*2 in O2.
    let spill = range(d, s, "数据", "N2:O7");
    let mut ok = true;
    for (i, sale) in SALES.iter().take(5).enumerate() {
        ok &= near(&cell(&spill, i, 0), (i + 1) as f64) && near(&cell(&spill, i, 1), sale * 2.0);
    }
    ok &= cell(&spill, 5, 0).is_null() && cell(&spill, 5, 1).is_null();
    log.check(
        ok,
        format!("[{stage}] =SEQUENCE(5) and =C2:C6*2 fill 5 cells each, the 6th empty: {spill:?}"),
    );
    let formulas = rows(&bg_read(
        d,
        s,
        json!({ "query": "range", "sheet": "数据", "address": "N2:O2", "values": "formula" }),
    ));
    log.check(
        cell(&formulas, 0, 0) == "=SEQUENCE(5)" && cell(&formulas, 0, 1) == "=C2:C6*2",
        format!("[{stage}] the formulas read back without @: {formulas:?}"),
    );
    for (addr, f) in [("N2", "=SEQUENCE(5)"), ("O2", "=C2:C6*2")] {
        let f2 = bg_get(
            d,
            s,
            &format!("Worksheets(\"数据\").Range(\"{addr}\")"),
            "Formula2",
        );
        if stage.contains("ods") {
            // OpenDocument has no dynamic arrays: Excel writes the spill as a fixed array formula
            // over the five cells it filled (values and formula kept, HasSpill false).
            let array = bg_get(
                d,
                s,
                &format!("Worksheets(\"数据\").Range(\"{addr}\")"),
                "HasArray",
            );
            let count = bg_get(
                d,
                s,
                &format!("Worksheets(\"数据\").Range(\"{addr}\").CurrentArray"),
                "Count",
            );
            let spills = bg_get(
                d,
                s,
                &format!("Worksheets(\"数据\").Range(\"{addr}\")"),
                "HasSpill",
            );
            println!("info [{stage}] {addr} after .ods: HasSpill {spills} (no dynamic arrays in ODS)");
            log.check(
                f2 == f && array == json!(true) && near(&count, 5.0),
                format!("[{stage}] raw {addr}: Formula2 {f2}, kept as an array formula over {count} cells (HasArray {array})"),
            );
            continue;
        }
        let spills = bg_get(
            d,
            s,
            &format!("Worksheets(\"数据\").Range(\"{addr}\")"),
            "HasSpill",
        );
        let count = bg_get(
            d,
            s,
            &format!("Worksheets(\"数据\").Range(\"{addr}\").SpillingToRange"),
            "Count",
        );
        log.check(
            f2 == f && spills == json!(true) && near(&count, 5.0),
            format!("[{stage}] raw {addr}: Formula2 {f2}, HasSpill {spills}, SpillingToRange.Count {count}"),
        );
    }
}

/// Charts, pivot, part-of-cell text, sizes: the .xlsx keeps all of it.
#[allow(clippy::too_many_lines)]
fn verify_objects(d: &crate::ComDriver, s: DocSession, stage: &str, log: &Log) {
    let sheets = bg_read(d, s, json!({ "query": "sheets" }));
    println!("[{stage}] sheets: {sheets}");
    let data = sheet_of(&sheets, "数据");
    // (a) charts through the read …
    let pie = chart(data, "饼");
    log.check(
        pie["type"] == "pie" && pie["series"][0]["labels"]["percent"] == true,
        format!("[{stage}] read: pie with percent labels: {pie}"),
    );
    let bar = chart(data, "条形");
    log.check(
        bar["type"] == "bar"
            && bar["series"].as_array().is_some_and(|x| x.len() == 1)
            && bar["series"][0]["name"] == "成本",
        format!("[{stage}] read: bar with one series 成本: {bar}"),
    );
    let line = chart(data, "折线");
    log.check(
        line["type"] == "line_markers" && line["series"][0]["name"] == "销售额",
        format!("[{stage}] read: line with markers: {line}"),
    );
    let combo = chart(data, "组合");
    let ser = &combo["series"];
    log.check(
        combo["type"] == "combo"
            && ser[0]["chart_type"] == "column"
            && ser[0]["axis"] == "primary"
            && ser[1]["chart_type"] == "line_markers"
            && ser[1]["axis"] == "secondary",
        format!("[{stage}] read: combo column + line on the secondary axis: {combo}"),
    );
    // … and raw from the object model: XlChartType xlPie 5, xlBarClustered 57, xlLineMarkers 65,
    // xlColumnClustered 51; XlAxisGroup xlPrimary 1, xlSecondary 2.
    let raw = |chart: &str, path: &str, member: &str| {
        bg_get(
            d,
            s,
            &format!("Worksheets(\"数据\").ChartObjects(\"{chart}\").Chart{path}"),
            member,
        )
    };
    for (name, want, series) in [("饼", 5.0, 1.0), ("条形", 57.0, 1.0), ("折线", 65.0, 1.0)] {
        let t = raw(name, "", "ChartType");
        let n = raw(name, ".FullSeriesCollection", "Count");
        let t1 = raw(name, ".FullSeriesCollection(1)", "ChartType");
        let ax = raw(name, ".FullSeriesCollection(1)", "AxisGroup");
        log.check(
            near(&t, want) && near(&n, series) && near(&t1, want) && near(&ax, 1.0),
            format!("[{stage}] raw {name}: ChartType {t} (want {want}), series {n}, series 1 type {t1}, AxisGroup {ax}"),
        );
    }
    let pct = raw("饼", ".FullSeriesCollection(1).DataLabels", "ShowPercentage");
    log.check(
        pct == json!(true),
        format!("[{stage}] raw pie ShowPercentage: {pct}"),
    );
    let pie_f = raw("饼", ".FullSeriesCollection(1)", "Formula");
    log.check(
        pie_f
            .as_str()
            .is_some_and(|f| f.contains("$C$2:$C$6") && f.contains("$A$2:$A$6")),
        format!("[{stage}] raw pie series formula refers to C2:C6 / A2:A6: {pie_f}"),
    );
    let c1 = raw("组合", ".FullSeriesCollection(1)", "ChartType");
    let a1 = raw("组合", ".FullSeriesCollection(1)", "AxisGroup");
    let c2 = raw("组合", ".FullSeriesCollection(2)", "ChartType");
    let a2 = raw("组合", ".FullSeriesCollection(2)", "AxisGroup");
    let n2 = raw("组合", ".FullSeriesCollection(2)", "Name");
    log.check(
        near(&c1, 51.0) && near(&a1, 1.0) && near(&c2, 65.0) && near(&a2, 2.0) && n2 == "增长率",
        format!("[{stage}] raw combo: series 1 type {c1} axis {a1}; series 2 type {c2} axis {a2} name {n2}"),
    );
    // (c) pivot: sum, average and % of total per region, against values computed here.
    let pivot = &sheet_of(&sheets, "透视")["pivots"][0];
    log.check(
        pivot["name"] == "区域" && pivot["values"].as_array().is_some_and(|v| v.len() == 3),
        format!("[{stage}] read: pivot with three value fields: {pivot}"),
    );
    let field = |caption: &str, member: &str| {
        bg_get(
            d,
            s,
            &format!("Worksheets(\"透视\").PivotTables(\"区域\").DataFields(\"{caption}\")"),
            member,
        )
    };
    let (f_sum, f_avg, f_pct, c_pct) = (
        field("销售合计", "Function"),
        field("销售均值", "Function"),
        field("销售占比", "Function"),
        field("销售占比", "Calculation"),
    );
    log.check(
        near(&f_sum, -4157.0) && near(&f_avg, -4106.0) && near(&f_pct, -4157.0) && near(&c_pct, 8.0),
        format!("[{stage}] raw data fields: sum {f_sum} (xlSum -4157), average {f_avg} (xlAverage -4106), share {f_pct} with Calculation {c_pct} (xlPercentOfTotal 8)"),
    );
    let cells = range(d, s, "透视", "A1:D10");
    println!("[{stage}] pivot cells: {cells:?}");
    let header = cells
        .iter()
        .position(|r| r.iter().any(|c| c == "销售合计"))
        .unwrap_or(usize::MAX);
    let col = |caption: &str| {
        cells
            .get(header)
            .and_then(|r| r.iter().position(|c| c == caption))
            .unwrap_or(usize::MAX)
    };
    let total: f64 = SALES.iter().sum();
    for (k, region) in REGIONS.iter().enumerate() {
        let mine: Vec<f64> = (0..10).filter(|i| i % 3 == k).map(|i| SALES[i]).collect();
        let sum: f64 = mine.iter().sum();
        let avg = mean(&mine);
        let share = sum / total;
        let row = cells.iter().find(|r| r.first().is_some_and(|c| c == region));
        let get = |c: usize| row.and_then(|r| r.get(c)).cloned().unwrap_or(Value::Null);
        let (gs, ga, gp) = (get(col("销售合计")), get(col("销售均值")), get(col("销售占比")));
        log.check(
            near(&gs, sum) && near(&ga, avg) && near(&gp, share),
            format!("[{stage}] pivot {region}: sum {sum}, average {avg:.4}, share {share:.4} (computed): Excel {gs} {ga} {gp}"),
        );
    }
    let grand = cells
        .iter()
        .find(|r| r.first().is_some_and(|c| c == "总计" || c == "Grand Total"));
    let gget = |c: usize| grand.and_then(|r| r.get(c)).cloned().unwrap_or(Value::Null);
    log.check(
        near(&gget(col("销售合计")), total) && near(&gget(col("销售占比")), 1.0),
        format!("[{stage}] pivot grand total {total} and 100%: {grand:?}"),
    );
    // (d) part of A14: “待核对” (chars 10-12) bold red, the rest untouched.
    let font = |start: u32, len: u32, member: &str| {
        bg_get(
            d,
            s,
            &format!("Worksheets(\"数据\").Range(\"A14\").Characters({start},{len}).Font"),
            member,
        )
    };
    let (b, c, b0, c0) = (
        font(10, 3, "Bold"),
        font(10, 3, "Color"),
        font(1, 9, "Bold"),
        font(1, 9, "Color"),
    );
    let text = range(d, s, "数据", "A14");
    log.check(
        b == json!(true)
            && near(&c, 255.0)
            && b0 == json!(false)
            && near(&c0, 0.0)
            && cell(&text, 0, 0) == A14,
        format!("[{stage}] A14 “待核对” bold {b} color {c}; chars 1-9 bold {b0} color {c0}; text {text:?}"),
    );
    let f = bg_read(
        d,
        s,
        json!({ "query": "format", "target": { "target": "range", "sheet": "数据", "address": "A14" } }),
    );
    let runs = f["cells"][0]["runs"].as_array().cloned().unwrap_or_default();
    log.check(
        runs.iter()
            .any(|r| r["text"] == "待核对" && r["bold"] == true && r["color"] == "#FF0000")
            && runs
                .iter()
                .any(|r| r["text"] == "本月合计：合计数据" && r["bold"] != true),
        format!("[{stage}] format read: runs of A14: {runs:?}"),
    );
    // (e) size_steps +1 from 9 / 11 / 14 and inside P5 from 16 (chars 1-2) and 11 (chars 3-4).
    let size = |addr: &str, chars: Option<(u32, u32)>| {
        let path = match chars {
            Some((a, n)) => format!("Worksheets(\"数据\").Range(\"{addr}\").Characters({a},{n}).Font"),
            None => format!("Worksheets(\"数据\").Range(\"{addr}\").Font"),
        };
        bg_get(d, s, &path, "Size")
    };
    let got = [
        size("P2", None),
        size("P3", None),
        size("P4", None),
        size("P5", Some((1, 2))),
        size("P5", Some((3, 2))),
    ];
    let want = [10.5, 12.0, 15.0, 18.0, 12.0];
    log.check(
        got.iter().zip(want).all(|(g, w)| near(g, w)),
        format!("[{stage}] size_steps +1: 9→10.5, 11→12, 14→15, in P5 16→18 and 11→12: {got:?}"),
    );
}

/// The independent S2 check: (a)-(i) of the verification brief.
#[test]
#[ignore = "needs Microsoft Excel"]
#[allow(clippy::too_many_lines)]
fn excel_verify_s2_independently() {
    let dir = tempfile::tempdir().expect("temp dir");
    let xlsx = dir.path().join("核对 销售.xlsx");
    let ods = dir.path().join("核对 销售.ods");
    let before = excel_pids();
    let mut ours: HashSet<u32> = HashSet::new();
    let log = Log {
        fails: RefCell::new(Vec::new()),
    };
    {
        let d = BgDriver(crate::ComDriver::background(30_000));
        let a = create(&d.0);
        ours.extend(d.0.instance_pids());
        println!("started EXCEL.EXE {ours:?}");
        let step = |name: &str, ops: Value| -> Option<oa_office::EditReport> {
            match bg_apply(&d.0, a, ops) {
                Ok(r) => {
                    println!("ok   {name}: {} {:?}", r.summary, r.warnings);
                    Some(r)
                }
                Err(e) => {
                    log.check(false, format!("{name}: {e}"));
                    None
                }
            }
        };
        let first = bg_read(&d.0, a, json!({ "query": "sheets" }))["sheets"][0]["name"]
            .as_str()
            .expect("a sheet")
            .to_owned();
        step(
            "sales table",
            json!([
                { "op": "rename_sheet", "from": first, "to": "数据" },
                { "op": "write_range", "sheet": "数据", "top_left": "A1", "values": table() },
                { "op": "write_range", "sheet": "数据", "top_left": "A14", "values": [[A14]] },
            ]),
        );
        // (a) charts.
        step(
            "charts",
            json!([
                { "op": "create_chart", "sheet": "数据", "chart_type": "pie", "name": "饼", "title": "前五月销售占比",
                  "series": [{ "name": "销售额", "values": "C2:C6", "x_values": "A2:A6" }], "left_pt": 700, "top_pt": 10 },
                { "op": "format_chart", "sheet": "数据", "chart": "饼", "labels": { "percent": true, "value": false } },
                { "op": "create_chart", "sheet": "数据", "chart_type": "bar", "name": "条形",
                  "series": [{ "name": "成本", "values": "D2:D11", "x_values": "A2:A11" }], "left_pt": 700, "top_pt": 240 },
                { "op": "create_chart", "sheet": "数据", "chart_type": "line_markers", "name": "折线",
                  "series": [{ "name": "销售额", "values": "C2:C11", "x_values": "A2:A11" }], "left_pt": 1080, "top_pt": 10 },
                { "op": "create_chart", "sheet": "数据", "chart_type": "combo", "name": "组合", "left_pt": 1080, "top_pt": 240,
                  "series": [
                    { "name": "销售额", "values": "C2:C11", "x_values": "A2:A11", "chart_type": "column" },
                    { "name": "增长率", "values": "E2:E11", "x_values": "A2:A11", "chart_type": "line_markers", "axis": "secondary" }] },
            ]),
        );
        // (b) statistics.
        step(
            "statistics",
            json!([{ "op": "statistics", "sheet": "数据", "source": "C1:D11", "dest": "H1",
                     "measures": ["count", "sum", "mean", "median", "stdev", "var", "min", "max", "q1", "q3", "skew"],
                     "percentiles": [0.1, 0.9], "bins": [100, 200, 300] }]),
        );
        // (g) dynamic arrays.
        step(
            "spills",
            json!([
                { "op": "set_formula", "sheet": "数据", "address": "N2", "formula": "=SEQUENCE(5)" },
                { "op": "set_formula", "sheet": "数据", "address": "O2", "formula": "=C2:C6*2" },
            ]),
        );
        // (e) mixed sizes, then one step up.
        step(
            "mixed sizes",
            json!([
                { "op": "write_range", "sheet": "数据", "top_left": "P2", "values": [["九"], ["十一"], ["十四"], ["大小混合"]] },
                { "op": "format_cells", "sheet": "数据", "address": "P2", "format": { "text": { "size": 9 } } },
                { "op": "format_cells", "sheet": "数据", "address": "P4", "format": { "text": { "size": 14 } } },
                { "op": "format_text", "target": { "target": "text", "in": { "target": "range", "sheet": "数据", "address": "P5" },
                  "chars": { "start": 0, "len": 2 } }, "format": { "size": 16 } },
            ]),
        );
        let sizes: Vec<Value> = ["P2", "P3", "P4"]
            .iter()
            .map(|c| {
                bg_get(
                    &d.0,
                    a,
                    &format!("Worksheets(\"数据\").Range(\"{c}\").Font"),
                    "Size",
                )
            })
            .collect();
        let mixed = bg_get(&d.0, a, "Worksheets(\"数据\").Range(\"P2:P5\").Font", "Size");
        println!("sizes before: {sizes:?}, P2:P5 Font.Size {mixed}");
        log.check(
            near(&sizes[0], 9.0) && near(&sizes[1], 11.0) && near(&sizes[2], 14.0) && mixed.is_null(),
            format!("the range mixes sizes before the step: {sizes:?} / {mixed}"),
        );
        step(
            "size_steps +1",
            json!([{ "op": "format_cells", "sheet": "数据", "address": "P2:P5", "format": { "text": { "size_steps": 1 } } }]),
        );
        // (d) part of one cell's text through a find target on the active sheet.
        bg_om(
            &d.0,
            a,
            oa_office::OmCallKind::Call,
            "Worksheets(\"数据\")",
            "Activate",
            vec![],
        );
        step(
            "find target red + bold",
            json!([{ "op": "format_text", "target": { "target": "find", "text": "待核对" }, "format": { "bold": true, "color": "red" } }]),
        );
        // (f) refusals, each naming the problem, nothing changed.
        let charts_before = bg_get(&d.0, a, "Worksheets(\"数据\").ChartObjects", "Count");
        let refuse = |name: &str, ops: Value, needles: &[&str]| {
            let r = bg_apply(&d.0, a, ops);
            println!("{name}: {r:?}");
            match r {
                Ok(rep) => log.check(false, format!("refusal {name}: accepted: {}", rep.summary)),
                Err(e) => log.check(
                    needles.iter().all(|n| e.contains(n)),
                    format!("refusal {name} names {needles:?}: {e}"),
                ),
            }
        };
        refuse(
            "chart_type foo",
            json!([{ "op": "create_chart", "sheet": "数据", "chart_type": "foo", "source": "A1:C11" }]),
            &["foo"],
        );
        refuse(
            "series on a missing sheet",
            json!([{ "op": "create_chart", "sheet": "数据", "chart_type": "column", "name": "坏",
                     "series": [{ "name": "x", "values": "不存在表!C2:C6" }] }]),
            &["不存在表"],
        );
        refuse(
            "occurrence 3 of 1 (text target)",
            json!([
                { "op": "write_range", "sheet": "数据", "top_left": "A16", "values": [["不该留下"]] },
                { "op": "format_text", "target": { "target": "text", "in": { "target": "range", "sheet": "数据", "address": "A14" },
                  "find": { "text": "待核对", "occurrence": 3 } }, "format": { "italic": true } },
            ]),
            &["3"],
        );
        refuse(
            "occurrence 3 of 1 (find target)",
            json!([{ "op": "format_text", "target": { "target": "find", "text": "待核对", "occurrence": 3 }, "format": { "italic": true } }]),
            &["3"],
        );
        refuse(
            "number_format [Bluee]0.00",
            json!([{ "op": "format_cells", "sheet": "数据", "address": "C2:C11", "format": { "number_format": "[Bluee]0.00" } }]),
            &["[Bluee]0.00"],
        );
        refuse(
            "number_format with five sections",
            json!([{ "op": "format_cells", "sheet": "数据", "address": "C2:C11", "format": { "number_format": "0;0;0;0;0" } }]),
            &["0;0;0;0;0"],
        );
        let charts_after = bg_get(&d.0, a, "Worksheets(\"数据\").ChartObjects", "Count");
        let a16 = range(&d.0, a, "数据", "A16");
        let italic = bg_get(
            &d.0,
            a,
            "Worksheets(\"数据\").Range(\"A14\").Characters(10,3).Font",
            "Italic",
        );
        let nf = bg_get(&d.0, a, "Worksheets(\"数据\").Range(\"C2\")", "NumberFormat");
        log.check(
            near(&charts_after, num(&charts_before))
                && near(&charts_after, 4.0)
                && cell(&a16, 0, 0).is_null()
                && italic == json!(false)
                && nf != "[Bluee]0.00",
            format!("the refusals changed nothing: charts {charts_before} → {charts_after}, A16 {a16:?}, italic {italic}, C2 format {nf}"),
        );
        // (i) VBA access off: the clear message, the workbook unchanged.
        let sheets = bg_read(&d.0, a, json!({ "query": "sheets" }));
        let snapshot = range(&d.0, a, "数据", "A1:P20");
        if sheets["vba_access"] == true {
            log.check(
                false,
                "vba_access is true on this machine; (i) could not be checked".to_owned(),
            );
        } else {
            let r = bg_apply(
                &d.0,
                a,
                json!([
                    { "op": "write_range", "sheet": "数据", "top_left": "A1", "values": [["改了"]] },
                    { "op": "add_macro_module", "module": "Calc", "code": "Public Function Two() As Long\nTwo = 2\nEnd Function" },
                ]),
            );
            println!("add_macro_module: {r:?}");
            match r {
                Ok(_) => log.check(false, "add_macro_module accepted with VBA access off"),
                Err(e) => log.check(
                    e.contains(crate::macro_ops::TRUST_CENTER_MESSAGE) && e.contains("unchanged"),
                    format!("VBA refusal names the Trust Center setting and that nothing changed: {e}"),
                ),
            }
            let after = bg_read(&d.0, a, json!({ "query": "sheets" }));
            log.check(
                range(&d.0, a, "数据", "A1:P20") == snapshot && after["has_vba"] == false,
                format!(
                    "workbook unchanged after the VBA refusal (A1:P20 same, has_vba {})",
                    after["has_vba"]
                ),
            );
            let run = bg_apply(&d.0, a, json!([{ "op": "run_macro", "name": "Calc.Two" }]));
            println!("run_macro: {run:?}");
            log.check(
                run.is_err(),
                format!("run_macro of a missing macro fails clearly: {run:?}"),
            );
        }
        // (c) pivot.
        step(
            "pivot",
            json!([
                { "op": "add_sheet", "name": "透视" },
                { "op": "create_pivot", "source_sheet": "数据", "source": "A1:E11", "dest_sheet": "透视", "rows": ["地区"], "name": "区域",
                  "values": [
                    { "field": "销售额", "aggregate": "sum", "caption": "销售合计" },
                    { "field": "销售额", "aggregate": "average", "caption": "销售均值" },
                    { "field": "销售额", "aggregate": "sum", "show_as": "percent_of_total", "caption": "销售占比", "number_format": "0.0%" }] },
            ]),
        );
        verify_values(&d.0, a, "edited", &log);
        verify_objects(&d.0, a, "edited", &log);
        // (h) save .xlsx, close, quit.
        match save_as(&d.0, a, &xlsx) {
            Ok(w) => println!("ok   saved .xlsx {w:?}"),
            Err(e) => log.check(false, format!("save .xlsx: {e}")),
        }
        close(&d.0, a, &log);
    }
    let gone = |ours: &HashSet<u32>| -> Vec<u32> {
        ours.iter()
            .copied()
            .filter(|p| wait_exit(*p, 30).is_none())
            .collect()
    };
    let left = gone(&ours);
    log.check(
        left.is_empty(),
        format!("first instance gone 30 s after quit: left {left:?}"),
    );
    {
        let d = BgDriver(crate::ComDriver::background(30_000));
        match open(&d.0, &xlsx) {
            Ok((b, w)) => {
                ours.extend(d.0.instance_pids());
                println!("reopened .xlsx in a new instance {w:?}; EXCEL.EXE {ours:?}");
                verify_values(&d.0, b, "reopened xlsx", &log);
                verify_objects(&d.0, b, "reopened xlsx", &log);
                match save_as(&d.0, b, &ods) {
                    Ok(w) => println!("ok   saved .ods {w:?}"),
                    Err(e) => log.check(false, format!("save .ods: {e}")),
                }
                close(&d.0, b, &log);
            }
            Err(e) => log.check(false, e),
        }
        let bytes = std::fs::read(&ods).unwrap_or_default();
        log.check(
            bytes.starts_with(b"PK")
                && bytes
                    .windows(46)
                    .any(|w| w == b"application/vnd.oasis.opendocument.spreadsheet"),
            format!("the .ods is OpenDocument ({} bytes)", bytes.len()),
        );
        match open(&d.0, &ods) {
            Ok((c, w)) => {
                println!("reopened .ods {w:?}");
                verify_values(&d.0, c, "reopened ods", &log);
                let sheets = bg_read(&d.0, c, json!({ "query": "sheets" }));
                println!("info [reopened ods] sheets: {sheets}");
                // What the .ods round trip keeps of the objects (reported, not required).
                let data = sheet_of(&sheets, "数据");
                let names: Vec<Value> = ["饼", "条形", "折线", "组合"]
                    .iter()
                    .map(|c| chart(data, c)["series"][0]["name"].clone())
                    .collect();
                let combo_axis = chart(data, "组合")["series"][1]["axis"].clone();
                let pct = chart(data, "饼")["series"][0]["labels"]["percent"].clone();
                let pivot_values = sheet_of(&sheets, "透视")["pivots"][0]["values"].clone();
                println!(
                    "info [reopened ods] chart types kept, series names now {names:?}, combo series 2 axis {combo_axis}, pie percent {pct}; pivot value captions now {pivot_values}"
                );
                close(&d.0, c, &log);
            }
            Err(e) => log.check(false, e),
        }
    }
    // Only the processes this test's own drivers launched (their recorded ids) are ever force-ended; any
    // other new EXCEL.EXE (it could be the user's) is reported, never killed.
    let others: Vec<u32> = excel_pids()
        .difference(&before)
        .copied()
        .filter(|p| !ours.contains(p))
        .collect();
    if !others.is_empty() {
        println!("info other new EXCEL.EXE during the test (not the test's, left alone): {others:?}");
    }
    let left = gone(&ours);
    for pid in &left {
        let _ = std::process::Command::new("taskkill")
            .args(["/f", "/pid", &pid.to_string()])
            .output();
    }
    log.check(
        left.is_empty(),
        format!("no EXCEL.EXE started by the test 30 s after quit (started {ours:?}, left {left:?})"),
    );
    let fails = log.fails.into_inner();
    assert!(
        fails.is_empty(),
        "{} failures:\n{}",
        fails.len(),
        fails.join("\n")
    );
}
