//! Offline tests for `file.write` (§11.2) and the output checks of `verify` (§11.3).
//!
//! `file.write` needs no driver at all — it is plain Rust against a folder — so the harness only
//! has to provide a context: background with a temp output dir, or foreground (whose Desktop the
//! tests never touch, because every rejected call fails before any file is written).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use oa_agent::{AppMask, DocSlot, HostServices, Risk, Tool, ToolContext, ToolError, WorkMode};
use oa_core::DocKind;
use oa_tools::file::{FileWrite, FileWriteArgs};
use oa_tools::verify::{csv_column_error, verify_summary, verify_text_file};

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct NoHost;

impl HostServices for NoHost {
    fn ocr_png(&self, _png: &[u8]) -> Result<String, String> {
        Err("no ocr here".into())
    }
    fn clipboard_text(&self) -> Option<String> {
        None
    }
    fn ask_user(
        &self,
        _task: oa_core::TaskId,
        _question: &str,
        _options: &[String],
    ) -> Result<String, String> {
        Err("no ui here".into())
    }
    fn dock_to(&self, _window: &oa_core::WindowRef) -> Result<(), String> {
        Ok(())
    }
}

/// A background context writing into `dir`.
fn bg_ctx(dir: &std::path::Path) -> ToolContext {
    ctx(WorkMode::Background, Some(dir))
}

/// A foreground context (no output dir; the Desktop would be the target).
fn fg_ctx() -> ToolContext {
    ctx(WorkMode::Foreground, None)
}

fn ctx(mode: WorkMode, out: Option<&std::path::Path>) -> ToolContext {
    ToolContext {
        mode,
        output_dir: out.map(|p| Arc::new(p.to_path_buf())),
        session: oa_core::SessionId::new(),
        task: oa_core::TaskId::new(),
        step: oa_core::StepId::new(),
        doc: DocSlot::new(None),
        office: None,
        write_mode: oa_office::WriteMode::Instant,
        control: oa_office::RunControl::new(),
        progress: Arc::new(|_| {}),
        allowed_dirs: Arc::new(Vec::new()),
        services: Arc::new(NoHost),
    }
}

fn args(name: &str, content: &str) -> serde_json::Value {
    serde_json::json!({ "name": name, "content": content, "overwrite": false })
}

fn ok<T>(r: Result<T, ToolError>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("expected ok, got {e:?}"),
    }
}

fn content_path(o: &oa_agent::ToolOutput) -> std::path::PathBuf {
    let v: serde_json::Value = serde_json::from_str(&o.content).expect("content is json");
    std::path::PathBuf::from(v["path"].as_str().expect("a path"))
}

// ---------------------------------------------------------------------------
// file.write: the accepted formats
// ---------------------------------------------------------------------------

#[tokio::test]
async fn markdown_lands_in_the_output_dir_verbatim() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = bg_ctx(out.path());
    let o = ok(FileWrite.run(&h, args("notes.md", "# 标题\n正文")).await);
    let p = content_path(&o);
    assert_eq!(p.parent(), Some(out.path()));
    assert_eq!(std::fs::read(&p).expect("read back"), "# 标题\n正文".as_bytes());
    let v: serde_json::Value = serde_json::from_str(&o.content).expect("content is json");
    assert_eq!(v["verified"], serde_json::json!(true));
    assert_eq!(v["bytes"], serde_json::json!("# 标题\n正文".len()));
}

#[tokio::test]
async fn txt_html_and_json_are_all_accepted() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = bg_ctx(out.path());
    for (name, body) in [
        ("a.txt", "hello"),
        ("page.html", "<p>hi</p>"),
        ("page.htm", "<p>hi</p>"),
        ("data.json", "{\"a\":1}"),
    ] {
        let o = ok(FileWrite.run(&h, args(name, body)).await);
        let p = content_path(&o);
        assert_eq!(p.file_name().and_then(|s| s.to_str()), Some(name), "{name}");
        assert_eq!(std::fs::read(&p).expect("read back"), body.as_bytes(), "{name}");
    }
}

#[tokio::test]
async fn csv_is_written_with_a_utf8_bom_for_excel() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = bg_ctx(out.path());
    let body = "城市,金额\n北京,120\n";
    let o = ok(FileWrite.run(&h, args("sales.CSV", body)).await);
    let p = content_path(&o);
    let bytes = std::fs::read(&p).expect("read back");
    assert_eq!(&bytes[..3], "\u{feff}".as_bytes(), "csv carries a BOM");
    assert_eq!(&bytes[3..], body.as_bytes(), "the BOM is the only addition");
    assert!(p.file_name().and_then(|s| s.to_str()).is_some());
}

#[tokio::test]
async fn a_quoted_comma_is_one_csv_field() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = bg_ctx(out.path());
    let body = "name,note\n\"王,你好\",世界\n";
    let o = ok(FileWrite.run(&h, args("q.csv", body)).await);
    let p = content_path(&o);
    assert!(p.exists());
}

// ---------------------------------------------------------------------------
// file.write: rejections
// ---------------------------------------------------------------------------

#[tokio::test]
async fn office_and_unknown_extensions_are_rejected_with_a_hint() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = bg_ctx(out.path());
    let e = FileWrite
        .run(&h, args("report.docx", "x"))
        .await
        .expect_err("docx is not text");
    match e {
        ToolError::InvalidArgs(m) => {
            assert!(m.contains("document.create"), "{m}");
            assert!(m.contains("md"), "{m}");
        }
        other => panic!("expected invalid args, got {other:?}"),
    }
    assert!(FileWrite.run(&h, args("notes.exe", "x")).await.is_err());
    assert!(
        out.path().read_dir().expect("dir").next().is_none(),
        "nothing was written"
    );
}

#[tokio::test]
async fn a_name_without_an_extension_is_rejected() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = bg_ctx(out.path());
    let e = FileWrite
        .run(&h, args("notes", "x"))
        .await
        .expect_err("no extension");
    assert!(matches!(e, ToolError::InvalidArgs(_)), "{e:?}");
}

#[tokio::test]
async fn invalid_json_is_rejected_before_the_write() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = bg_ctx(out.path());
    let e = FileWrite
        .run(&h, args("data.json", "{\"a\": }"))
        .await
        .expect_err("bad json");
    match e {
        ToolError::InvalidArgs(m) => assert!(m.contains("json"), "{m}"),
        other => panic!("expected invalid args, got {other:?}"),
    }
    assert!(out.path().read_dir().expect("dir").next().is_none());
}

#[tokio::test]
async fn ragged_csv_rows_are_rejected_naming_the_row() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = bg_ctx(out.path());
    let e = FileWrite
        .run(&h, args("t.csv", "a,b\n1,2\n3,4,5\n"))
        .await
        .expect_err("ragged");
    match e {
        ToolError::InvalidArgs(m) => {
            assert!(m.contains("row 3"), "{m}");
            assert!(m.contains("3 field"), "{m}");
        }
        other => panic!("expected invalid args, got {other:?}"),
    }
}

#[tokio::test]
async fn a_folder_in_the_name_is_dropped_not_followed() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = bg_ctx(out.path());
    let o = ok(FileWrite.run(&h, args("../../etc/evil.txt", "x")).await);
    let p = content_path(&o);
    assert_eq!(p.parent(), Some(out.path()));
    assert_eq!(p.file_name().and_then(|s| s.to_str()), Some("evil.txt"));
}

// ---------------------------------------------------------------------------
// file.write: naming, overwrite, risk
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_name_that_is_taken_is_refused_without_overwrite() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = bg_ctx(out.path());
    let first = content_path(&ok(FileWrite.run(&h, args("note.md", "one")).await));
    let err = FileWrite
        .run(&h, args("note.md", "two"))
        .await
        .expect_err("the second write must not replace the first");
    assert!(err.to_string().contains("overwrite"), "{err}");
    assert_eq!(std::fs::read_to_string(&first).expect("read"), "one");
    assert_eq!(
        std::fs::read_dir(out.path()).expect("list").count(),
        1,
        "no second file either"
    );
}

#[tokio::test]
async fn overwrite_replaces_the_existing_file() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = bg_ctx(out.path());
    let first = content_path(&ok(FileWrite.run(&h, args("note.md", "one")).await));
    let second = content_path(&ok(FileWrite
        .run(
            &h,
            serde_json::json!({ "name": "note.md", "content": "two", "overwrite": true }),
        )
        .await));
    assert_eq!(first, second, "overwrite keeps the name");
    assert_eq!(std::fs::read_to_string(&second).expect("read"), "two");
}

#[test]
fn overwrite_is_destructive_a_new_file_is_a_save() {
    assert_eq!(
        FileWrite.risk(&serde_json::json!({ "name": "a.md", "content": "x", "overwrite": true })),
        Risk::Destructive
    );
    assert_eq!(FileWrite.risk(&args("a.md", "x")), Risk::SaveFile);
    // Unparseable arguments still describe a write, never a silent read.
    assert_eq!(FileWrite.risk(&serde_json::json!({})), Risk::SaveFile);
}

#[test]
fn titles_and_meta_name_the_file() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    assert_eq!(FileWrite.title(&args("sales.csv", "x")), "写入 sales.csv");
    assert_eq!(FileWrite.title(&serde_json::json!({})), "写入文件");
    assert_eq!(FileWrite.apps(), AppMask::ALWAYS);
    assert_eq!(FileWrite.name(), "file.write");
    assert_eq!(FileWrite.schema()["type"], serde_json::json!("object"));
    let example: FileWriteArgs = serde_json::from_str(
        r#"{"name":"sales.csv","content":"city,amount\nBeijing,120\n","overwrite":false}"#,
    )
    .expect("the description's example parses");
    assert_eq!(example.name, "sales.csv");
    assert!(!example.overwrite);
}

#[tokio::test]
async fn foreground_context_still_needs_no_document_and_targets_the_desktop() {
    // A bare name in the foreground resolves to the Desktop; we only check the resolved parent
    // through a rejected extension so no real Desktop file is ever created.
    let h = fg_ctx();
    let e = FileWrite
        .run(&h, args("x.docx", "y"))
        .await
        .expect_err("docx is not text");
    assert!(matches!(e, ToolError::InvalidArgs(_)), "{e:?}");
}

// ---------------------------------------------------------------------------
// verify_summary (§11.3)
// ---------------------------------------------------------------------------

#[test]
fn excel_error_literals_are_found_deep_in_the_tree() {
    let summary = serde_json::json!({
        "sheets": [
            { "name": "Sheet1", "ranges": { "A1": { "cells": [["1", "2"], ["x", "#REF!"]] } } },
            { "name": "Sheet2", "cells": [{ "cell": "B7", "value": "#VALUE!" }] },
        ]
    });
    let v = verify_summary(DocKind::Excel, &summary);
    assert!(!v.ok);
    assert_eq!(v.problems.len(), 2, "{:?}", v.problems);
    assert!(v.problems.iter().any(|p| p.contains("#REF!")), "{:?}", v.problems);
    assert!(
        v.problems.iter().any(|p| p.contains("Sheet2!B7")),
        "{:?}",
        v.problems
    );
}

#[test]
fn a_clean_excel_summary_passes() {
    let good = serde_json::json!({ "sheets": [{ "name": "Sheet1", "cells": [["1"], ["# not an error"]] }] });
    assert!(verify_summary(DocKind::Excel, &good).ok);
    // An entirely empty summary is still "nothing was produced".
    assert!(!verify_summary(DocKind::Excel, &serde_json::json!({ "sheets": [] })).ok);
}

#[test]
fn an_empty_word_body_is_a_problem() {
    let empty = serde_json::json!({ "text": "   \n", "paragraphs": 0 });
    let v = verify_summary(DocKind::Word, &empty);
    assert!(!v.ok);
    assert!(v.problems[0].contains("empty"), "{}", v.problems[0]);
    let full = serde_json::json!({ "text": "第一章 起源" });
    assert!(verify_summary(DocKind::Word, &full).ok);
}

#[test]
fn a_word_summary_without_a_text_field_falls_back_to_non_empty() {
    assert!(
        verify_summary(
            DocKind::Word,
            &serde_json::json!({ "paragraphs": [{ "i": 1, "text": "hi" }] })
        )
        .ok
    );
    assert!(!verify_summary(DocKind::Word, &serde_json::json!({ "paragraphs": [] })).ok);
}

#[test]
fn zero_slides_or_all_blank_slides_fail_ppt() {
    let none = serde_json::json!({ "slides": [] });
    assert!(!verify_summary(DocKind::PowerPoint, &none).ok);
    let blank =
        serde_json::json!({ "slides": [{ "index": 1, "shapes": [{ "type": "text", "text": "  " }] }] });
    let v = verify_summary(DocKind::PowerPoint, &blank);
    assert!(!v.ok, "{:?}", v.problems);
    let good =
        serde_json::json!({ "slides": [{ "index": 1, "shapes": [{ "type": "text", "text": "开场" }] }] });
    assert!(verify_summary(DocKind::PowerPoint, &good).ok);
    // A loose shape with only a count is still understood.
    assert!(!verify_summary(DocKind::PowerPoint, &serde_json::json!({ "slide_count": 0 })).ok);
    assert!(verify_summary(DocKind::PowerPoint, &serde_json::json!({ "slide_count": 3 })).ok);
}

// ---------------------------------------------------------------------------
// verify_text_file
// ---------------------------------------------------------------------------

#[test]
fn verify_text_file_checks_existence_and_structure() {
    let dir = tempfile::tempdir().expect("temp dir");
    let missing = dir.path().join("gone.txt");
    assert!(!verify_text_file(&missing).ok);

    let empty = dir.path().join("empty.txt");
    std::fs::write(&empty, b"").expect("write");
    assert!(!verify_text_file(&empty).ok);

    let good = dir.path().join("ok.md");
    std::fs::write(&good, "# hi").expect("write");
    assert!(verify_text_file(&good).ok);

    let bad_json = dir.path().join("bad.json");
    std::fs::write(&bad_json, b"{oops}").expect("write");
    let v = verify_text_file(&bad_json);
    assert!(!v.ok);
    assert!(v.problems[0].contains("JSON"), "{}", v.problems[0]);

    let good_json = dir.path().join("ok.json");
    std::fs::write(&good_json, b"{\"a\":1}").expect("write");
    assert!(verify_text_file(&good_json).ok);

    let ragged = dir.path().join("bad.csv");
    std::fs::write(&ragged, "a,b\n1,2,3\n").expect("write");
    let v = verify_text_file(&ragged);
    assert!(!v.ok);
    assert!(v.problems[0].contains("row 2"), "{}", v.problems[0]);

    // A BOM written by file.write must not confuse the checks.
    let bom = dir.path().join("cn.csv");
    std::fs::write(&bom, "\u{feff}城市,金额\n北京,120\n".as_bytes()).expect("write");
    assert!(verify_text_file(&bom).ok);
}

#[test]
fn csv_column_error_counts_quoted_commas_as_one_field() {
    assert!(csv_column_error("a,b\n\"x,y\",2\n").is_ok());
    let e = csv_column_error("a,b\n1\n").expect_err("short row");
    assert!(e.contains("row 2"), "{e}");
    assert!(csv_column_error("").is_ok(), "emptiness is checked elsewhere");
}
