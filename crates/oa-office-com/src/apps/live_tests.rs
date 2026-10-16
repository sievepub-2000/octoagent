//! Real-program checks for the app tools (`cargo test -p oa-office-com apps::live -- --ignored`).
//!
//! Each test starts a private hidden instance, works only on files in a temp folder, and quits
//! the instance it started — never one the user has open. Programs that are not installed are
//! skipped by the ignore reason; OneNote, Outlook and Project have no such test yet (see
//! docs/调研-Office扩展应用-2026-09-30.md for what still needs a real install).

use serde_json::{Value, json};

use super::{AppHost, Done, ExtApp, RunFn};

fn run(host: &AppHost, app: ExtApp, f: RunFn, args: Value) -> Result<Done, oa_office::OfficeError> {
    host.call(app, f, args)
        .blocking_recv()
        .unwrap_or(Err(oa_office::OfficeError::Disconnected))
}

#[test]
#[ignore = "needs Microsoft Access installed"]
fn access_creates_changes_and_queries_a_database() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("temp dir: {e}"));
    let path = dir.path().join("live.accdb").display().to_string();
    let host = AppHost::new(30_000);
    let p = json!(path);

    let created = run(
        &host,
        ExtApp::Access,
        super::access::create_database,
        json!({"path": p}),
    );
    assert!(created.is_ok(), "create: {:?}", created.err());
    assert!(std::path::Path::new(&path).is_file());

    for sql in [
        "CREATE TABLE Orders (ID COUNTER PRIMARY KEY, Customer TEXT(50), Amount CURRENCY, Placed DATETIME)",
        "INSERT INTO Orders (Customer, Amount, Placed) VALUES ('张三', 12.5, #2026-10-01 09:30#)",
        "INSERT INTO Orders (Customer, Amount, Placed) VALUES ('O''Brien', 99, #2026-10-02#)",
    ] {
        let r = run(
            &host,
            ExtApp::Access,
            super::access::execute,
            json!({"path": p, "sql": sql}),
        );
        assert!(r.is_ok(), "{sql}: {:?}", r.err());
    }

    let tables = run(
        &host,
        ExtApp::Access,
        super::access::list_tables,
        json!({"path": p}),
    )
    .unwrap_or_else(|e| panic!("list: {e}"));
    assert_eq!(
        tables.content["tables"][0]["name"], "Orders",
        "{}",
        tables.content
    );
    assert_eq!(tables.content["tables"][0]["rows"], 2);

    let cols = run(
        &host,
        ExtApp::Access,
        super::access::describe_table,
        json!({"path": p, "table": "Orders"}),
    )
    .unwrap_or_else(|e| panic!("describe: {e}"));
    let types: Vec<&str> = cols.content["columns"]
        .as_array()
        .map(|c| c.iter().filter_map(|x| x["type"].as_str()).collect())
        .unwrap_or_default();
    assert_eq!(types, ["Long Integer", "Short Text", "Currency", "Date/Time"]);

    let rows = run(
        &host,
        ExtApp::Access,
        super::access::query,
        json!({"path": p, "sql": "SELECT Customer, Amount, Placed FROM Orders ORDER BY ID"}),
    )
    .unwrap_or_else(|e| panic!("query: {e}"));
    assert_eq!(rows.content["rows"][0][0], "张三", "{}", rows.content);
    assert_eq!(rows.content["rows"][0][2], "2026-10-01 09:30");
    assert_eq!(rows.content["rows"][1][0], "O'Brien");

    let refused = run(
        &host,
        ExtApp::Access,
        super::access::query,
        json!({"path": p, "sql": "DELETE FROM Orders"}),
    );
    assert!(refused.is_err(), "access.query must refuse changes");
    // Dropping the host releases the hidden Access, which then exits by itself.
}

#[test]
#[ignore = "needs Microsoft Publisher installed"]
fn publisher_writes_text_and_exports_a_pdf() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("temp dir: {e}"));
    let pdf = dir.path().join("live.pdf").display().to_string();
    let publication = dir.path().join("live.pub").display().to_string();
    let host = AppHost::new(30_000);
    let result = host
        .submit(move |_st| {
            // A private instance, hidden: nothing appears on the user's screen.
            let app = crate::attach::new_instance("Publisher.Application")?;
            let outcome = (|| {
                app.call("NewDocument", &[])?;
                let add = super::publisher::add_text(
                    &app,
                    &json!({"text": "OctoAgent 实测", "left": 72, "top": 72, "width": 300, "height": 60, "font_size": 28}),
                )?;
                let read = super::publisher::read_doc(&app, &json!({}))?;
                let page2 = super::publisher::add_page(&app, &json!({}))?;
                super::publisher::export(&app, &json!({"path": pdf}))?;
                super::publisher::save_doc(&app, &json!({"path": publication}))?;
                Ok::<_, oa_office::OfficeError>((add.content, read.content, page2.content))
            })();
            if let Ok(doc) = app.obj("ActiveDocument") {
                let _ = doc.call("Close", &[]);
            }
            let _ = app.call("Quit", &[]);
            outcome
        })
        .blocking_recv()
        .unwrap_or(Err(oa_office::OfficeError::Disconnected));
    let (add, read, page2) = result.unwrap_or_else(|e| panic!("publisher: {e}"));
    assert_eq!(add["ok"], true);
    assert_eq!(
        read["pages"][0]["text_boxes"][0]["text"].as_str().map(str::trim),
        Some("OctoAgent 实测"),
        "{read}"
    );
    assert_eq!(page2["pages"], 2);
    let pdf_path = dir.path().join("live.pdf");
    assert!(pdf_path.is_file(), "PDF written");
    assert!(dir.path().join("live.pub").is_file(), ".pub written");
}

#[test]
#[ignore = "needs Microsoft Publisher installed"]
fn publisher_lists_formats_arranges_and_deletes_shapes() {
    use crate::dispatch::Arg;
    let host = AppHost::new(30_000);
    let result = host
        .submit(move |_st| {
            let app = crate::attach::new_instance("Publisher.Application")?;
            let outcome = (|| {
                use super::publisher as p;
                app.call("NewDocument", &[])?;
                let added = p::add_text(
                    &app,
                    &json!({"text": "初稿", "left": 72, "top": 72, "width": 300, "height": 60}),
                )?;
                let name = added.content["shape"].as_str().unwrap_or_default().to_owned();
                p::add_text(&app, &json!({"text": "删掉我", "left": 72, "top": 300}))?;
                p::set_text(&app, &json!({"shape": name, "text": "秋季促销"}))?;
                p::format_text(
                    &app,
                    &json!({"shape": name, "font": "Microsoft YaHei", "size": 40, "bold": true,
                            "italic": false, "color": "#C00000", "align": "center"}),
                )?;
                p::arrange_shape(
                    &app,
                    &json!({"shape": name, "left": 100, "top": 120, "width": 360}),
                )?;
                let bad_color = p::format_text(&app, &json!({"shape": name, "color": "#12345"}));
                let listed = p::list_shapes(&app, &json!({"page": 1}))?;
                let second = listed.content["shapes"][1]["shape"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                p::delete_shape(&app, &json!({"shape": second}))?;
                let after = p::list_shapes(&app, &json!({}))?;
                // Read back through the object model, independently of the tools.
                let shape = app
                    .obj("ActiveDocument")?
                    .obj("Pages")?
                    .call("Item", &[Arg::I32(1)])?
                    .object("Page")?
                    .obj("Shapes")?
                    .call("Item", &[Arg::Str(&name)])?
                    .object("Shape")?;
                let range = shape.obj("TextFrame")?.obj("TextRange")?;
                let font = range.obj("Font")?;
                let read = json!({
                    "text": range.string("Text")?.trim().to_owned(),
                    "size": font.val("Size")?,
                    "bold": font.int("Bold")?,
                    "font": font.string("Name")?,
                    "rgb": font.obj("Color")?.int("RGB")?,
                    "align": range.obj("ParagraphFormat")?.int("Alignment")?,
                    "left": shape.val("Left")?,
                    "width": shape.val("Width")?,
                });
                Ok::<_, oa_office::OfficeError>((listed.content, after.content, read, bad_color.is_err()))
            })();
            if let Ok(doc) = app.obj("ActiveDocument") {
                let _ = doc.call("Close", &[]);
            }
            let _ = app.call("Quit", &[]);
            outcome
        })
        .blocking_recv()
        .unwrap_or(Err(oa_office::OfficeError::Disconnected));
    let (listed, after, read, refused) = result.unwrap_or_else(|e| panic!("publisher: {e}"));
    assert_eq!(listed["shapes"].as_array().map(Vec::len), Some(2), "{listed}");
    assert_eq!(listed["shapes"][0]["kind"], "text box", "{listed}");
    assert_eq!(after["shapes"].as_array().map(Vec::len), Some(1), "{after}");
    assert_eq!(read["text"], "秋季促销", "{read}");
    assert_eq!(read["size"].as_f64(), Some(40.0), "{read}");
    assert_eq!(read["bold"], -1, "{read}");
    // Publisher reports the font by its local name on a Chinese Windows.
    assert!(
        matches!(read["font"].as_str(), Some("Microsoft YaHei" | "微软雅黑")),
        "{read}"
    );
    assert_eq!(read["rgb"], 0x0000_00C0, "red C0 in the low byte: {read}");
    assert_eq!(read["align"], 1, "centred (pbParagraphAlignmentCenter): {read}");
    assert_eq!(read["left"].as_f64(), Some(100.0), "{read}");
    assert_eq!(read["width"].as_f64(), Some(360.0), "{read}");
    assert!(refused, "a bad colour is refused");
}

#[test]
#[ignore = "needs Microsoft Visio installed"]
fn visio_draws_a_diagram_formats_and_exports_it() {
    use crate::dispatch::Arg;
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("temp dir: {e}"));
    let png = dir.path().join("flow.png").display().to_string();
    let vsdx = dir.path().join("flow.vsdx").display().to_string();
    let host = AppHost::new(60_000);
    let result = host
        .submit(move |_st| {
            // Visio's own hidden instance: nothing appears on the user's screen.
            let app = crate::attach::new_instance("Visio.InvisibleApp")?;
            let outcome = (|| {
                use super::visio as v;
                app.obj("Documents")?.call("Add", &[Arg::Str("")])?;
                let drawn = v::draw_diagram(
                    &app,
                    &json!({
                        "nodes": [
                            {"key": "start", "text": "提交申请", "kind": "ellipse", "fill": "#E2F0D9"},
                            {"key": "check", "text": "部门审核"},
                            {"key": "fin", "text": "财务复核", "kind": "rounded"},
                            {"key": "end", "text": "完成", "kind": "ellipse"}
                        ],
                        "edges": [
                            {"from": "start", "to": "check"},
                            {"from": "check", "to": "fin", "label": "通过"},
                            {"from": "fin", "to": "end"},
                            {"from": "check", "to": "start", "label": "退回"}
                        ]
                    }),
                )?;
                let check = drawn.content["shapes"]["check"].as_i64().unwrap_or(0);
                v::format_shape(
                    &app,
                    &json!({"id": check, "fill": "#DCE9F7", "line": "#2F5597", "font_size": 14, "bold": true}),
                )?;
                let bad = v::draw_diagram(&app, &json!({"nodes": [{"key": "a"}], "edges": [{"from": "a", "to": "zz"}]}));
                let shapes = v::list_shapes(&app, &json!({}))?;
                let added = v::add_page(&app, &json!({"name": "第二页"}))?;
                let pages = v::list_pages(&app, &json!({}))?;
                let extra = v::add_shape(&app, &json!({"text": "临时", "x": 2, "y": 2, "page": 2}))?;
                let extra_id = extra.content["id"].as_i64().unwrap_or(0);
                v::delete_shape(&app, &json!({"id": extra_id, "page": 2}))?;
                let page2 = v::list_shapes(&app, &json!({"page": 2}))?;
                v::export(&app, &json!({"path": png, "page": 1}))?;
                v::save_doc(&app, &json!({"path": vsdx}))?;
                Ok::<_, oa_office::OfficeError>((
                    drawn.content,
                    shapes.content,
                    added.content,
                    pages.content,
                    page2.content,
                    bad.is_err(),
                ))
            })();
            if let Ok(doc) = app.obj("ActiveDocument") {
                let _ = doc.put("Saved", Arg::Bool(true));
                let _ = doc.call("Close", &[]);
            }
            let _ = app.call("Quit", &[]);
            outcome
        })
        .blocking_recv()
        .unwrap_or(Err(oa_office::OfficeError::Disconnected));
    let (drawn, shapes, added, pages, page2, refused) = result.unwrap_or_else(|e| panic!("visio: {e}"));
    assert_eq!(drawn["connectors"], 4, "{drawn}");
    assert_eq!(drawn["layers"], 4, "{drawn}");
    let rows = shapes["shapes"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        rows.iter().filter(|r| r["connector"] == false).count(),
        4,
        "{shapes}"
    );
    let connectors: Vec<&Value> = rows.iter().filter(|r| r["connector"] == true).collect();
    assert_eq!(connectors.len(), 4, "{shapes}");
    // Every shape on the page, also with the loop back to the start (2026-10-04).
    for r in rows.iter().filter(|r| r["connector"] == false) {
        let (x, y, w, h) = (
            r["x"].as_f64().unwrap_or(-1.0),
            r["y"].as_f64().unwrap_or(-1.0),
            r["width"].as_f64().unwrap_or(0.0),
            r["height"].as_f64().unwrap_or(0.0),
        );
        assert!(x - w / 2.0 >= -1e-6 && y - h / 2.0 >= -1e-6, "off the page: {r}");
    }
    assert!(
        connectors
            .iter()
            .all(|c| c["connects"].as_array().map(Vec::len) == Some(2)),
        "glued at both ends: {shapes}"
    );
    assert!(rows.iter().any(|r| r["text"] == "通过"), "edge label: {shapes}");
    // Layers run down the page: start above check above fin above end.
    let y = |key: &str| {
        let id = drawn["shapes"][key].as_i64().unwrap_or(0);
        rows.iter()
            .find(|r| r["id"] == id)
            .and_then(|r| r["y"].as_f64())
            .unwrap_or(0.0)
    };
    assert!(
        y("start") > y("check") && y("check") > y("fin") && y("fin") > y("end"),
        "{shapes}"
    );
    assert_eq!(added["page"], 2, "{added}");
    assert_eq!(pages["pages"][1]["name"], "第二页", "{pages}");
    assert_eq!(
        page2["shapes"].as_array().map(Vec::len),
        Some(0),
        "deleted: {page2}"
    );
    assert!(refused, "an edge to an unknown node is refused");
    assert!(dir.path().join("flow.png").is_file(), "PNG exported");
    assert!(dir.path().join("flow.vsdx").is_file(), "drawing saved");
}

/// Processes of `image` running now.
fn process_count(image: &str) -> usize {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("IMAGENAME eq {image}"), "/NH"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).matches(image).count())
        .unwrap_or(0)
}

#[test]
#[ignore = "needs Microsoft Project installed"]
fn project_plans_indents_deletes_exports_saves_and_reopens() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("temp dir: {e}"));
    let mpp = dir.path().join("plan.mpp").display().to_string();
    let pdf = dir.path().join("plan.pdf").display().to_string();
    let before = process_count("WINPROJ.EXE");
    let host = AppHost::new(60_000);
    let result = host
        .submit(move |_st| {
            use super::project as p;
            let app = crate::attach::new_instance("MSProject.Application")?;
            let _ = app.put("DisplayAlerts", crate::dispatch::Arg::Bool(false));
            let outcome = (|| {
                app.obj("Projects")?.call("Add", &[crate::dispatch::Arg::Bool(false)])?;
                p::add_task(&app, &json!({"name": "设计", "duration": "3d", "start": "2026-11-02"}))?;
                p::add_task(&app, &json!({"name": "开发", "duration": "5d", "predecessors": "1"}))?;
                p::add_task(&app, &json!({"name": "接口", "duration": "2d", "outline_level": 2}))?;
                p::add_task(&app, &json!({"name": "临时", "duration": "1d", "outline_level": 1}))?;
                p::add_task(&app, &json!({"name": "上线", "duration": "0d", "predecessors": "2", "outline_level": 1}))?;
                let bad_level = p::update_task(&app, &json!({"id": 4, "outline_level": 4})).is_err();
                p::update_task(&app, &json!({"id": 3, "percent_complete": 50, "deadline": "2026-11-20", "notes": "先做登录接口"}))?;
                p::delete_task(&app, &json!({"id": 4}))?;
                p::export(&app, &json!({"path": pdf}))?;
                p::save_plan(&app, &json!({"path": mpp}))?;
                let first = p::list_tasks(&app, &json!({}))?.content;
                app.call("FileCloseEx", &[crate::dispatch::Arg::I32(0)])?;
                p::open(&app, &json!({"path": mpp}))?;
                let reopened = p::list_tasks(&app, &json!({}))?.content;
                let _ = app.call("FileCloseEx", &[crate::dispatch::Arg::I32(0)]);
                Ok::<_, oa_office::OfficeError>((first, reopened, bad_level))
            })();
            let _ = app.call("Quit", &[crate::dispatch::Arg::I32(0)]);
            outcome
        })
        .blocking_recv()
        .unwrap_or(Err(oa_office::OfficeError::Disconnected));
    drop(host);
    let (first, reopened, bad_level) = result.unwrap_or_else(|e| panic!("project: {e}"));
    assert!(bad_level, "a jump of two outline levels is refused");
    assert_eq!(first, reopened, "the saved plan reads back the same");
    let tasks = reopened["tasks"].as_array().cloned().unwrap_or_default();
    let names: Vec<&str> = tasks.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(names, ["设计", "开发", "接口", "上线"], "{reopened}");
    assert_eq!(tasks[1]["summary"], true, "开发 holds 接口: {reopened}");
    assert_eq!(tasks[2]["level"], 2, "{reopened}");
    assert_eq!(tasks[2]["percent_complete"], 50, "{reopened}");
    assert_eq!(tasks[2]["notes"], "先做登录接口", "{reopened}");
    assert!(
        tasks[2]["deadline"]
            .as_str()
            .is_some_and(|d| d.starts_with("2026-11-20")),
        "{reopened}"
    );
    assert_eq!(tasks[3]["milestone"], true, "{reopened}");
    assert_eq!(
        tasks[3]["predecessors"], "2",
        "the link follows the deleted row: {reopened}"
    );
    assert!(
        std::fs::metadata(dir.path().join("plan.pdf")).is_ok_and(|m| m.len() > 1000),
        "PDF"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while process_count("WINPROJ.EXE") > before && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(process_count("WINPROJ.EXE") <= before, "Project exited");
}

#[test]
#[ignore = "needs Microsoft Visio installed"]
fn visio_formats_part_of_a_text_writes_data_and_reads_the_shape_back() {
    use crate::dispatch::Arg;
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("temp dir: {e}"));
    let vsdx = dir.path().join("fine.vsdx").display().to_string();
    let before = process_count("VISIO.EXE");
    let host = AppHost::new(60_000);
    let result = host
        .submit(move |_st| {
            let app = crate::attach::new_instance("Visio.InvisibleApp")?;
            let outcome = (|| {
                use super::visio as v;
                use super::visio_more as m;
                app.obj("Documents")?.call("Add", &[Arg::Str("")])?;
                let a = v::add_shape(&app, &json!({"text": "提交审批申请", "x": 3, "y": 6, "width": 2.5, "height": 1}))?;
                let b = v::add_shape(&app, &json!({"text": "Done", "x": 3, "y": 3}))?;
                let (ida, idb) = (a.content["id"].as_i64().unwrap_or(0), b.content["id"].as_i64().unwrap_or(0));
                m::format_text(&app, &json!({"id": ida, "find": "审批", "bold": true, "color": "#C00000", "size": 16}))?;
                m::format_text(&app, &json!({"id": ida, "start": 1, "length": 2, "italic": true, "font_east_asian": "黑体"}))?;
                m::set_data(&app, &json!({"id": ida, "data": {"负责人": "张三", "Due date": "2026-11-30"}}))?;
                m::set_data(&app, &json!({"id": ida, "data": {"负责人": "李四"}}))?;
                let connector = v::connect(&app, &json!({"from_id": ida, "to_id": idb}))?.content["connector_id"].as_i64().unwrap_or(0);
                m::style_shape(&app, &json!({"id": connector, "line_dash": "dash", "arrow_end": "triangle"}))?;
                m::style_shape(&app, &json!({"id": idb, "angle_deg": 15, "shadow": true, "fill_transparency_pct": 30, "underline": true}))?;
                let bad = m::format_text(&app, &json!({"id": ida, "find": "不存在", "bold": true})).is_err();
                v::save_doc(&app, &json!({"path": vsdx}))?;
                if let Ok(doc) = app.obj("ActiveDocument") {
                    let _ = doc.call("Close", &[]);
                }
                app.obj("Documents")?.call("Open", &[Arg::Str(&vsdx)])?;
                let ra = m::read_shape(&app, &json!({"id": ida}))?.content;
                let rb = m::read_shape(&app, &json!({"id": idb}))?.content;
                let rc = m::read_shape(&app, &json!({"id": connector}))?.content;
                Ok::<_, oa_office::OfficeError>((ra, rb, rc, bad))
            })();
            if let Ok(doc) = app.obj("ActiveDocument") {
                let _ = doc.put("Saved", Arg::Bool(true));
                let _ = doc.call("Close", &[]);
            }
            let _ = app.call("Quit", &[]);
            outcome
        })
        .blocking_recv()
        .unwrap_or(Err(oa_office::OfficeError::Disconnected));
    drop(host);
    let (ra, rb, rc, bad) = result.unwrap_or_else(|e| panic!("visio: {e}"));
    assert!(bad, "text that is not there is refused");
    let runs = ra["text_runs"].as_array().cloned().unwrap_or_default();
    let run = |t: &str| {
        runs.iter()
            .find(|r| r["text"] == t)
            .cloned()
            .unwrap_or_else(|| panic!("no run {t}: {ra}"))
    };
    assert_eq!(run("审批")["bold"], true, "{ra}");
    assert_eq!(run("审批")["color"], "RGB(192,0,0)", "{ra}");
    assert_eq!(run("提交")["italic"], true, "{ra}");
    assert_eq!(run("提交")["bold"], false, "the rest keeps its look: {ra}");
    assert_eq!(run("申请")["bold"], false, "{ra}");
    assert_eq!(ra["data"]["负责人"], "李四", "changed in place: {ra}");
    assert_eq!(ra["data"]["Due date"], "2026-11-30", "{ra}");
    assert!(rb["angle"].as_str().is_some_and(|a| a.contains("15")), "{rb}");
    assert_eq!(rb["text_runs"][0]["underline"], true, "{rb}");
    assert_eq!(rc["line_pattern"], "2", "{rc}");
    assert_eq!(rc["connects"].as_array().map(Vec::len), Some(2), "{rc}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while process_count("VISIO.EXE") > before && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(process_count("VISIO.EXE") <= before, "Visio exited");
}

#[test]
#[ignore = "needs OneNote (desktop) installed; opens a throw-away notebook in a temp folder"]
fn onenote_creates_edits_reads_and_exports_a_page_in_a_temp_notebook() {
    use crate::dispatch::Arg;
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("temp dir: {e}"));
    let folder = dir.path().join("OctoAgent测试本").display().to_string();
    let pdf = dir.path().join("page.pdf").display().to_string();
    let host = AppHost::new(60_000);
    let result = host
        .submit(move |_st| {
            use super::onenote as o;
            // OneNote has one instance per user: this works in it, inside a notebook of its own.
            let app = o::typed(&crate::attach::application("OneNote.Application")?);
            // OpenHierarchy(path, relativeTo, out id, cftNotebook 1 / cftSection 3)
            let notebook = o::out_str(&app, "OpenHierarchy", vec![Arg::Str(&folder), Arg::Str(""), Arg::I32(1)], 2)?;
            let outcome = (|| {
                let section = o::out_str(&app, "OpenHierarchy", vec![Arg::Str("测试分区.one"), Arg::Str(&notebook), Arg::I32(3)], 2)?;
                let made = o::create_page(&app, &json!({"section_id": section, "title": "周会 草稿", "text": "议题一：预算待定\n议题二：人员待定\n临时：删掉这一段", "show": false}))?;
                let page = made.content["page_id"].as_str().unwrap_or_default().to_owned();
                o::append(&app, &json!({"page_id": page, "text": "结论：下周再议"}))?;
                let edited = o::edit_page(&app, &json!({"page_id": page, "title": "周会 10-17",
                    "replace": [{"find": "待定", "with": "已确认"}], "delete_paragraphs_with": "删掉"}))?;
                let missing = o::edit_page(&app, &json!({"page_id": page, "replace": [{"find": "不存在的字", "with": "x"}]})).is_err();
                let read = o::read_page(&app, &json!({"page_id": page}))?;
                o::export(&app, &json!({"id": page, "path": pdf}))?;
                Ok::<_, oa_office::OfficeError>((edited.content, read.content, missing))
            })();
            let _ = app.call("CloseNotebook", &[Arg::Str(&notebook)]);
            outcome
        })
        .blocking_recv()
        .unwrap_or(Err(oa_office::OfficeError::Disconnected));
    drop(host);
    let (edited, read, missing) = result.unwrap_or_else(|e| panic!("onenote: {e}"));
    assert_eq!(edited["replaced"], 2, "{edited}");
    assert_eq!(edited["deleted_paragraphs"], 1, "{edited}");
    assert!(missing, "text that is not there is refused");
    assert_eq!(read["title"], "周会 10-17", "{read}");
    assert_eq!(
        read["text"], "议题一：预算已确认\n议题二：人员已确认\n结论：下周再议",
        "{read}"
    );
    assert!(dir.path().join("page.pdf").is_file(), "PDF exported");
}
