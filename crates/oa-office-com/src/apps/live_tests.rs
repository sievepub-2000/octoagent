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
