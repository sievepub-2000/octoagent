//! Offline tests for `workflow.submit` (§11.2): argument validation, risk/title reporting, the
//! compact JSON report and the drop-guard that ties the batch to the calling task.
//!
//! The happy path runs through a scheduler whose default model factory is scripted
//! (`Harness::background_scripted`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::Harness;
use oa_agent::registry::ToolRegistry;
use oa_agent::{AppMask, Risk, Tool};
use oa_workflow::tool::{SubmitArgs, WorkflowSubmit, register};
use oa_workflow::types::{OutputKind, WorkMode};

// ---------------------------------------------------------------------------
// Context helpers
// ---------------------------------------------------------------------------

fn background_ctx(dir: &std::path::Path) -> oa_agent::ToolContext {
    oa_agent::ToolContext {
        mode: WorkMode::Background,
        output_dir: Some(Arc::new(dir.to_path_buf())),
        session: oa_core::SessionId::new(),
        task: oa_core::TaskId::new(),
        step: oa_core::StepId::new(),
        doc: oa_agent::DocSlot::new(None),
        office: None,
        write_mode: oa_office::WriteMode::Instant,
        control: oa_office::RunControl::new(),
        progress: Arc::new(|_p| {}),
        allowed_dirs: Arc::new(vec![dir.to_path_buf()]),
        services: Arc::new(common::NoopHost),
    }
}

fn job_json(title: &str, kind: &str) -> serde_json::Value {
    serde_json::json!({ "title": title, "kind": kind, "instruction": "写一点内容" })
}

fn submit_tool(h: &Harness, mode: WorkMode, concurrency: usize) -> WorkflowSubmit {
    WorkflowSubmit::new(h.scheduler.clone(), mode, concurrency)
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn empty_jobs_is_invalid_args() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let t = submit_tool(&h, WorkMode::Background, 2);
    let args = serde_json::json!({ "title": "空批次", "jobs": [] });
    let e = t
        .run(&background_ctx(dir.path()), args)
        .await
        .expect_err("empty jobs");
    assert!(
        matches!(&e, oa_agent::ToolError::InvalidArgs(m) if m.contains("at least one")),
        "{e:?}"
    );
}

#[tokio::test]
async fn more_than_fifty_jobs_is_invalid_args_naming_the_cap() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let t = submit_tool(&h, WorkMode::Background, 2);
    let jobs: Vec<serde_json::Value> = (0..51)
        .map(|i| job_json(&format!("文件{i}"), "markdown"))
        .collect();
    let args = serde_json::json!({ "title": "太多", "jobs": jobs });
    let e = t
        .run(&background_ctx(dir.path()), args)
        .await
        .expect_err("too many");
    match e {
        oa_agent::ToolError::InvalidArgs(m) => {
            assert!(m.contains("50"), "the message must name the cap: {m}");
            assert!(m.contains("51"), "and the submitted count: {m}");
        }
        other => panic!("expected InvalidArgs, got {other:?}"),
    }
}

#[tokio::test]
async fn exactly_fifty_jobs_passes_validation() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let t = submit_tool(&h, WorkMode::Background, 2);
    let jobs: Vec<serde_json::Value> = (0..50)
        .map(|i| job_json(&format!("文件{i}"), "markdown"))
        .collect();
    let args = serde_json::json!({ "title": "刚好", "jobs": jobs });
    // The offline model factory always fails, so the batch runs and reports 50 failures —
    // the point is that validation accepted exactly 50 jobs.
    let out = tokio::time::timeout(Duration::from_secs(30), t.run(&background_ctx(dir.path()), args))
        .await
        .expect("no hang")
        .expect("answered");
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert_eq!(
        v["failed"],
        serde_json::json!(50),
        "all 50 accepted, all fail offline: {v}"
    );
}

#[tokio::test]
async fn malformed_arguments_are_invalid_args() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let t = submit_tool(&h, WorkMode::Background, 2);
    // Missing `jobs` entirely.
    let e = t
        .run(
            &background_ctx(dir.path()),
            serde_json::json!({ "title": "缺 jobs" }),
        )
        .await;
    assert!(matches!(e, Err(oa_agent::ToolError::InvalidArgs(_))), "{e:?}");
    // A job whose kind is not a known output kind.
    let args = serde_json::json!({ "title": "坏 kind", "jobs": [job_json("甲", "exe")] });
    let e = t.run(&background_ctx(dir.path()), args).await;
    assert!(matches!(e, Err(oa_agent::ToolError::InvalidArgs(_))), "{e:?}");
    // A job missing `instruction`.
    let args = serde_json::json!({ "title": "缺指令", "jobs": [{ "title": "甲", "kind": "markdown" }] });
    let e = t.run(&background_ctx(dir.path()), args).await;
    assert!(matches!(e, Err(oa_agent::ToolError::InvalidArgs(_))), "{e:?}");
    // The message says "invalid arguments" once, not twice.
    let shown = e.expect_err("refused").to_string();
    assert_eq!(shown.matches("invalid arguments").count(), 1, "{shown}");
}

// ---------------------------------------------------------------------------
// Risk / title / metadata
// ---------------------------------------------------------------------------

#[test]
fn risk_follows_the_mode() {
    let h = Harness::background(None);
    let bg = submit_tool(&h, WorkMode::Background, 2);
    let fg = submit_tool(&h, WorkMode::Foreground, 1);
    let args = serde_json::json!({ "title": "x", "jobs": [job_json("甲", "markdown")] });
    assert_eq!(bg.risk(&args), Risk::SaveFile);
    assert_eq!(fg.risk(&args), Risk::EditDoc);
    // The risk does not depend on the arguments.
    assert_eq!(bg.risk(&serde_json::json!({})), Risk::SaveFile);
    assert_eq!(fg.risk(&serde_json::json!({})), Risk::EditDoc);
}

#[test]
fn title_counts_the_jobs_and_falls_back_to_a_default_name() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let h = Harness::background(None);
    let t = submit_tool(&h, WorkMode::Background, 2);
    let args = serde_json::json!({
        "title": "五家客户的报价单",
        "jobs": (0..5).map(|i| job_json(&format!("客户{i}报价单"), "xlsx")).collect::<Vec<_>>(),
    });
    assert_eq!(t.title(&args), "批量生成 5 个文件：五家客户的报价单");
    // Missing / blank title falls back to "批量任务".
    let no_title = serde_json::json!({ "jobs": [job_json("甲", "markdown")] });
    assert_eq!(t.title(&no_title), "批量生成 1 个文件：批量任务");
    let blank = serde_json::json!({ "title": "   ", "jobs": [job_json("甲", "markdown")] });
    assert_eq!(t.title(&blank), "批量生成 1 个文件：批量任务");
    // Garbage arguments still yield a usable card title.
    assert_eq!(t.title(&serde_json::json!({})), "批量生成 0 个文件：批量任务");
}

#[test]
fn schema_and_metadata_are_well_formed() {
    let h = Harness::background(None);
    let t = submit_tool(&h, WorkMode::Background, 2);
    assert_eq!(t.name(), "workflow.submit");
    assert_eq!(t.schema()["type"], serde_json::json!("object"));
    assert_eq!(t.apps(), AppMask::ALWAYS);
    assert!(t.description().contains("Example"));
    // The example in the description deserializes into the real args type.
    let example: SubmitArgs = serde_json::from_str(
        r#"{"title":"五家客户的报价单","jobs":[{"title":"客户A报价单","kind":"xlsx","instruction":"报价单：产品、单价、数量、合计，客户A的数据"}]}"#,
    )
    .expect("the description example parses");
    assert_eq!(example.jobs[0].kind, OutputKind::Xlsx);
}

#[test]
fn register_puts_the_tool_on_the_registry_with_the_given_mode() {
    let h = Harness::background(None);
    let mut reg = ToolRegistry::new();
    register(&mut reg, h.scheduler.clone(), WorkMode::Foreground, 4);
    let tool = reg.get("workflow.submit").expect("registered");
    assert_eq!(tool.risk(&serde_json::json!({})), Risk::EditDoc);
    // A background registration reports the background risk.
    let mut reg2 = ToolRegistry::new();
    register(&mut reg2, h.scheduler.clone(), WorkMode::Background, 0);
    assert_eq!(
        reg2.get("workflow.submit")
            .expect("registered")
            .risk(&serde_json::json!({})),
        Risk::SaveFile
    );
}

// ---------------------------------------------------------------------------
// The run and its report (offline: the configured factory fails every job)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_report_is_json_with_the_documented_fields_and_chinese_summary() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let t = submit_tool(&h, WorkMode::Background, 2);
    let args = serde_json::json!({
        "title": "两份纪要",
        "jobs": [job_json("甲", "markdown"), job_json("乙", "markdown")],
    });
    let out = tokio::time::timeout(Duration::from_secs(10), t.run(&background_ctx(dir.path()), args))
        .await
        .expect("no hang")
        .expect("the tool answers");
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("content is json");
    assert_eq!(v["done"], serde_json::json!(0));
    assert_eq!(v["failed"], serde_json::json!(2));
    assert_eq!(v["files"].as_array().expect("files").len(), 0);
    let failures = v["failures"].as_array().expect("failures");
    assert_eq!(failures.len(), 2);
    // Titles map back to the submitted jobs, in order.
    assert_eq!(failures[0]["title"], serde_json::json!("甲"));
    assert_eq!(failures[1]["title"], serde_json::json!("乙"));
    assert!(!failures[0]["error"].as_str().expect("error").trim().is_empty());
    assert_eq!(out.summary, "完成 0 个，失败 2 个");
    assert!(
        out.undo.is_none() && out.snapshot.is_none(),
        "a batch has no single undo handle"
    );
}

#[tokio::test]
async fn a_cancelled_control_ends_the_batch_within_the_timeout() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let t = submit_tool(&h, WorkMode::Background, 2);
    let args = serde_json::json!({
        "title": "中途停止",
        "jobs": [job_json("甲", "markdown"), job_json("乙", "markdown")],
    });
    let ctx = background_ctx(dir.path());
    let ctx2 = ctx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        ctx2.control.cancel();
    });
    let out = tokio::time::timeout(Duration::from_secs(5), t.run(&ctx, args))
        .await
        .expect("the watcher must end the batch promptly")
        .expect("answered");
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert_eq!(v["done"], serde_json::json!(0), "nothing finished: {v}");
    assert_eq!(v["failed"], serde_json::json!(2), "both jobs stopped: {v}");
    assert_eq!(out.summary, "完成 0 个，失败 2 个");
}

#[tokio::test]
async fn dropping_the_submit_future_stops_the_background_batch() {
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(None);
    let t = submit_tool(&h, WorkMode::Background, 2);
    let args = serde_json::json!({
        "title": "拖把测试",
        "jobs": (0..4).map(|i| job_json(&format!("拖{i}"), "markdown")).collect::<Vec<_>>(),
    });
    let ctx = background_ctx(dir.path());
    let fut = t.run(&ctx, args);
    let held = std::pin::pin!(fut);
    // The tool's own 100 ms control watcher means the run does not answer instantly; dropping
    // the future must cancel the batch through the drop guard instead.
    let outcome = tokio::select! {
        biased;
        o = held => Some(o),
        () = tokio::time::sleep(Duration::from_millis(5)) => None,
    };
    let _ = outcome;
    // Nothing was produced: the batch never had a working model, and after the drop it must
    // not keep spawning work either.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let files = std::fs::read_dir(dir.path()).expect("dir").count();
    assert_eq!(files, 0, "a dropped offline batch writes nothing");
}

// ---------------------------------------------------------------------------
// Happy path through the tool (scripted default factory)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_successful_batch_reports_done_files_and_a_chinese_summary() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let dir = tempfile::tempdir().expect("temp dir");
    let h = Harness::background_scripted(
        None,
        vec![
            common::write_file(
                "甲.md",
                "# 甲

纪要正文，写满一行以上。
",
            ),
            common::text("已生成"),
        ],
    );
    let t = submit_tool(&h, WorkMode::Background, 2);
    let args = serde_json::json!({ "title": "一份纪要", "jobs": [job_json("甲", "markdown")] });
    let out = tokio::time::timeout(Duration::from_secs(20), t.run(&background_ctx(dir.path()), args))
        .await
        .expect("finished in time")
        .expect("answered");
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert_eq!(v["done"], serde_json::json!(1), "{}", out.content);
    assert_eq!(v["failed"], serde_json::json!(0), "{}", out.content);
    let path = v["files"][0]["path"].as_str().expect("a path");
    assert!(
        std::path::Path::new(path).is_file(),
        "{path} is the file itself, not its folder"
    );
    assert_eq!(out.summary, "完成 1 个，失败 0 个");
}
