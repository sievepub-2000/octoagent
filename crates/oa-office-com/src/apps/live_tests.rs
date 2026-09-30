//! Real-program checks for the app tools (`cargo test -p oa-office-com apps::live -- --ignored`).
//!
//! Each test starts a private hidden instance, works only on files in a temp folder, and quits
//! the instance it started — never one the user has open. Programs that are not installed are
//! skipped by the ignore reason; OneNote, Outlook, Project and Visio have no such test yet (see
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
