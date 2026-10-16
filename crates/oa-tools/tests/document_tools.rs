//! Offline tests for the five document tools (§10.3).
//!
//! Nothing here needs Office: the tools speak the message-based driver contract, so a fake
//! driver that answers from a scripted queue exercises every branch — success, cancellation,
//! and each row of the error mapping table.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use oa_agent::registry::ToolRegistry;
use oa_agent::{
    AppMask, AttachedDoc, DocSlot, HostServices, Risk, Tool, ToolContext, ToolError, ToolOutput, WorkMode,
};
use oa_core::{AppKind, DocKind, WindowId, WindowRef};
use oa_office::{
    DocInfo, DocSession, EditReport, OfficeDriver, OfficeError, OfficeRequest, OfficeResponse, ReadQuery,
    ReadResult, Reply, RunControl, Target, UndoToken, WriteMode,
};
use oa_tools::document::{
    CreateArgs, DocumentCreate, DocumentEdit, DocumentLocate, DocumentRead, DocumentSave, EditArgs,
    LocateArgs, ReadArgs, SaveArgs, SaveWhere, register_all,
};

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

/// Records the kinds of request it receives and answers from a scripted queue.
struct FakeDriver {
    seen: Arc<Mutex<Vec<String>>>,
    visible: Arc<Mutex<Vec<bool>>>,
    replies: Mutex<VecDeque<Result<OfficeResponse, OfficeError>>>,
}

impl FakeDriver {
    fn with(replies: Vec<Result<OfficeResponse, OfficeError>>) -> Arc<Self> {
        Arc::new(Self {
            seen: Arc::new(Mutex::new(Vec::new())),
            visible: Arc::new(Mutex::new(Vec::new())),
            replies: Mutex::new(replies.into()),
        })
    }

    /// Kinds recorded so far, e.g. `["create", "save"]`.
    #[allow(dead_code)]
    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("lock").clone()
    }
}

impl OfficeDriver for FakeDriver {
    fn submit(&self, req: OfficeRequest) -> Reply {
        let kind = match &req {
            OfficeRequest::Attach { .. } => "attach",
            OfficeRequest::Create { .. } => "create",
            OfficeRequest::Detach { .. } => "detach",
            OfficeRequest::Info { .. } => "info",
            OfficeRequest::Read { .. } => "read",
            OfficeRequest::Apply { .. } => "apply",
            OfficeRequest::Invoke { .. } => "invoke",
            OfficeRequest::Describe { .. } => "describe",
            OfficeRequest::Undo { .. } => "undo",
            OfficeRequest::Select { .. } => "select",
            OfficeRequest::Save { .. } => "save",
            OfficeRequest::Close { .. } => "close",
            OfficeRequest::Open { .. } => "open",
        };
        if let OfficeRequest::Create { visible, .. } = &req {
            self.visible.lock().expect("lock").push(*visible);
        }
        self.seen.lock().expect("lock").push(kind.to_string());
        let reply = self.replies.lock().expect("lock").pop_front().unwrap_or_else(|| {
            Err(OfficeError::Unsupported(
                "the fake driver has no reply left".into(),
            ))
        });
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _ = tx.send(reply);
        rx
    }

    fn supported_apps(&self) -> Vec<AppKind> {
        vec![AppKind::Word, AppKind::Excel, AppKind::PowerPoint]
    }
}

/// Host that records docking attempts; everything else is unavailable.
struct FakeHost {
    docks: Arc<Mutex<Vec<String>>>,
    fail_dock: bool,
}

impl FakeHost {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            docks: Arc::new(Mutex::new(Vec::new())),
            fail_dock: false,
        })
    }

    fn failing() -> Arc<Self> {
        Arc::new(Self {
            docks: Arc::new(Mutex::new(Vec::new())),
            fail_dock: true,
        })
    }

    #[allow(dead_code)]
    fn docks(&self) -> Vec<String> {
        self.docks.lock().expect("lock").clone()
    }
}

impl HostServices for FakeHost {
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
    fn dock_to(&self, window: &WindowRef) -> Result<(), String> {
        self.docks.lock().expect("lock").push(window.title.clone());
        if self.fail_dock {
            Err("the panel is busy".into())
        } else {
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn doc_info(app: AppKind, name: &str, path: Option<&str>) -> DocInfo {
    DocInfo {
        app,
        kind: app.family().unwrap_or(DocKind::Word),
        app_version: "16.0".into(),
        name: name.into(),
        path: path.map(str::to_owned),
        saved: path.is_some(),
        read_only: false,
        protected_view: false,
        units: 3,
        size_hint: 120,
    }
}

fn window_ref(app: AppKind, title: &str) -> WindowRef {
    WindowRef {
        id: WindowId(1),
        pid: 4242,
        app,
        title: title.into(),
        process: "WINWORD.EXE".into(),
        class: "OpusApp".into(),
    }
}

fn attached_doc(app: AppKind, name: &str) -> AttachedDoc {
    AttachedDoc {
        session: DocSession(7),
        app,
        kind: app.family().unwrap_or(DocKind::Word),
        label: format!("{} · {name}", app_name(app)),
        window: Some(window_ref(app, name)),
    }
}

fn app_name(app: AppKind) -> &'static str {
    match app {
        AppKind::Word | AppKind::WpsWriter => "Word",
        AppKind::Excel | AppKind::WpsSheets => "Excel",
        AppKind::PowerPoint | AppKind::WpsPresentation => "PowerPoint",
        _ => "文档",
    }
}

struct Harness {
    ctx: ToolContext,
    seen: Arc<Mutex<Vec<String>>>,
    host_docks: Arc<Mutex<Vec<String>>>,
    seen_visible: Arc<Mutex<Vec<bool>>>,
}

impl Harness {
    /// A context with a Word document attached and a driver that answers `replies` in order.
    fn with_doc(replies: Vec<Result<OfficeResponse, OfficeError>>) -> Self {
        Self::build(
            Some(attached_doc(AppKind::Word, "报告.docx")),
            replies,
            FakeHost::new(),
        )
    }

    /// A context with no document attached.
    fn empty(replies: Vec<Result<OfficeResponse, OfficeError>>) -> Self {
        Self::build(None, replies, FakeHost::new())
    }

    /// A context whose host refuses to dock.
    #[allow(dead_code)]
    fn with_failing_host(replies: Vec<Result<OfficeResponse, OfficeError>>) -> Self {
        Self::build(
            Some(attached_doc(AppKind::Word, "报告.docx")),
            replies,
            FakeHost::failing(),
        )
    }

    /// A context with no driver at all (`office == None`).
    fn no_driver() -> Self {
        let mut h = Self::build(
            Some(attached_doc(AppKind::Word, "报告.docx")),
            Vec::new(),
            FakeHost::new(),
        );
        h.ctx.office = None;
        h
    }

    /// A background context (§11) whose output folder is `dir`; no document attached.
    fn background(dir: &std::path::Path, replies: Vec<Result<OfficeResponse, OfficeError>>) -> Self {
        let mut h = Self::build(None, replies, FakeHost::new());
        h.ctx.mode = WorkMode::Background;
        h.ctx.output_dir = Some(Arc::new(dir.to_path_buf()));
        h
    }

    fn build(
        doc: Option<AttachedDoc>,
        replies: Vec<Result<OfficeResponse, OfficeError>>,
        host: Arc<FakeHost>,
    ) -> Self {
        let driver = FakeDriver::with(replies);
        let seen = driver.seen.clone();
        let host_docks = host.docks.clone();
        let seen_visible = driver.visible.clone();
        let ctx = ToolContext {
            mode: oa_agent::WorkMode::Foreground,
            output_dir: None,
            session: oa_core::SessionId::new(),
            task: oa_core::TaskId::new(),
            step: oa_core::StepId::new(),
            doc: DocSlot::new(doc),
            office: Some(driver),
            write_mode: WriteMode::Instant,
            control: RunControl::new(),
            progress: Arc::new(|_| {}),
            allowed_dirs: Arc::new(Vec::new()),
            services: host,
        };
        Self {
            ctx,
            seen,
            host_docks,
            seen_visible,
        }
    }

    /// The `visible` flags of every Create request, in order.
    fn visible(&self) -> Vec<bool> {
        self.seen_visible.lock().expect("lock").clone()
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("lock").clone()
    }

    fn docks(&self) -> Vec<String> {
        self.host_docks.lock().expect("lock").clone()
    }
}

fn ok<T>(r: Result<T, ToolError>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("expected ok, got {e:?}"),
    }
}

fn read_reply(data: serde_json::Value, truncated: bool) -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Read(ReadResult { data, truncated }))
}

fn applied(cancelled: bool) -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Applied(EditReport {
        undo: UndoToken::UndoGroup {
            session: DocSession(7),
            label: "写入开头".into(),
            count: 1,
        },
        summary: "wrote 12 chars".into(),
        chars_written: 12,
        cancelled,
        affected: vec!["Paragraphs(3)".into()],
        snapshot: None,
        changes: Vec::new(),
        warnings: Vec::new(),
    }))
}

fn created(app: AppKind, name: &str, with_window: bool) -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Created {
        session: DocSession(9),
        info: doc_info(app, name, None),
        window: if with_window {
            Some(window_ref(app, name))
        } else {
            None
        },
    })
}

fn info_reply(path: Option<&str>) -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Info(doc_info(AppKind::Word, "报告.docx", path)))
}

fn saved() -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Saved)
}

fn selected() -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Selected)
}

fn err(e: OfficeError) -> Result<OfficeResponse, OfficeError> {
    Err(e)
}

fn write_text_op(text: &str) -> serde_json::Value {
    serde_json::json!({
        "ops": [{ "op": "write_text", "target": { "target": "document" }, "at": "end", "text": text, "style": null, "format": null }],
        "label": "写入开头",
    })
}

// ---------------------------------------------------------------------------
// No document attached
// ---------------------------------------------------------------------------

#[tokio::test]
async fn read_without_a_document_tells_the_model_how_to_get_one() {
    let h = Harness::empty(vec![]);
    let e = DocumentRead
        .run(&h.ctx, serde_json::json!({ "query": { "query": "summary" } }))
        .await
        .expect_err("no doc");
    match e {
        ToolError::Retryable(m) => {
            assert!(m.contains("document.create"), "{m}");
        }
        other => panic!("expected retryable, got {other:?}"),
    }
    assert!(
        h.seen().is_empty(),
        "nothing reaches the driver without a session"
    );
}

#[tokio::test]
async fn edit_without_a_document_is_retryable() {
    let h = Harness::empty(vec![]);
    let e = DocumentEdit
        .run(&h.ctx, write_text_op("hi"))
        .await
        .expect_err("no doc");
    assert!(
        matches!(&e, ToolError::Retryable(m) if m.contains("document.create")),
        "{e:?}"
    );
}

#[tokio::test]
async fn save_without_a_document_is_retryable() {
    let h = Harness::empty(vec![]);
    let e = DocumentSave
        .run(&h.ctx, serde_json::json!({ "where": "in_place" }))
        .await
        .expect_err("no doc");
    assert!(
        matches!(&e, ToolError::Retryable(m) if m.contains("document.create")),
        "{e:?}"
    );
}

#[tokio::test]
async fn locate_without_a_document_is_retryable() {
    let h = Harness::empty(vec![]);
    let e = DocumentLocate
        .run(&h.ctx, serde_json::json!({ "target": { "target": "selection" } }))
        .await
        .expect_err("no doc");
    assert!(
        matches!(&e, ToolError::Retryable(m) if m.contains("document.create")),
        "{e:?}"
    );
}

// ---------------------------------------------------------------------------
// document.read
// ---------------------------------------------------------------------------

#[tokio::test]
async fn read_returns_valid_json_carrying_the_truncation_flag() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let h = Harness::with_doc(vec![read_reply(serde_json::json!({ "text": "正文" }), false)]);
    let out = ok(DocumentRead
        .run(&h.ctx, serde_json::json!({ "query": { "query": "summary" } }))
        .await);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("content is json");
    assert_eq!(v["truncated"], serde_json::json!(false));
    assert_eq!(v["data"]["text"], serde_json::json!("正文"));
    assert_eq!(out.summary, "已读取");
    assert!(out.undo.is_none(), "reading has nothing to undo");
    assert_eq!(h.seen(), vec!["read"]);
}

#[tokio::test]
async fn a_truncated_read_tells_the_model_to_narrow_the_query() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let h = Harness::with_doc(vec![read_reply(serde_json::json!([]), true)]);
    let out = ok(DocumentRead
        .run(&h.ctx, serde_json::json!({ "query": { "query": "summary" } }))
        .await);
    assert!(out.summary.contains("截断"), "{}", out.summary);
}

#[tokio::test]
async fn read_titles_name_the_query_in_chinese() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let t = |args: serde_json::Value| DocumentRead.title(&args);
    assert_eq!(
        t(serde_json::json!({ "query": { "query": "summary" } })),
        "读取文档：结构与正文"
    );
    assert_eq!(
        t(serde_json::json!({ "query": { "query": "paragraphs", "from": 2, "to": 5, "max_chars": 4000 } })),
        "读取文档：第 2–5 段"
    );
    assert_eq!(
        t(serde_json::json!({ "query": { "query": "slide", "index": 4 } })),
        "读取文档：第 4 张幻灯片"
    );
    assert_eq!(
        t(
            serde_json::json!({ "query": { "query": "find", "text": "预算", "match_case": false, "max_hits": 5 } })
        ),
        "读取文档：查找「预算」"
    );
    assert_eq!(
        t(
            serde_json::json!({ "query": { "query": "range", "sheet": null, "address": "A1:B2", "formulas": false, "max_cells": 100 } })
        ),
        "读取文档：区域 A1:B2"
    );
    assert_eq!(
        t(serde_json::json!({ "query": { "query": "review" } })),
        "读取文档：内容"
    );
    // Arguments that do not parse still produce a usable card title.
    assert_eq!(t(serde_json::json!({})), "读取文档");
}

// ---------------------------------------------------------------------------
// document.edit
// ---------------------------------------------------------------------------

#[test]
fn deleting_a_sheet_or_slide_is_destructive() {
    let sheet = serde_json::json!({ "ops": [{ "op": "delete_sheet", "name": "Sheet2" }], "label": "删表" });
    let slide = serde_json::json!({ "ops": [{ "op": "delete_slide", "index": 2 }], "label": "删页" });
    let body = serde_json::json!({ "ops": [{ "op": "delete", "target": { "target": "document" } }], "label": "清空" });
    assert_eq!(DocumentEdit.risk(&sheet), Risk::Destructive);
    assert_eq!(DocumentEdit.risk(&slide), Risk::Destructive);
    assert_eq!(DocumentEdit.risk(&body), Risk::Destructive);
}

#[test]
fn an_ordinary_edit_is_edit_doc() {
    assert_eq!(DocumentEdit.risk(&write_text_op("hi")), Risk::EditDoc);
    // Unparseable arguments are still an edit, never a silent read.
    assert_eq!(
        DocumentEdit.risk(&serde_json::json!({ "ops": "nope" })),
        Risk::EditDoc
    );
}

#[test]
fn the_edit_title_prefers_the_label() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    assert_eq!(DocumentEdit.title(&write_text_op("hi")), "写入开头");
    let no_label = serde_json::json!({ "ops": [{ "op": "delete", "target": { "target": "selection" } }, { "op": "delete", "target": { "target": "selection" } }], "label": "  " });
    assert_eq!(DocumentEdit.title(&no_label), "编辑文档（2 项操作）");
}

#[tokio::test]
async fn an_empty_batch_is_rejected_before_the_driver_sees_it() {
    let h = Harness::with_doc(vec![]);
    let e = DocumentEdit
        .run(&h.ctx, serde_json::json!({ "ops": [], "label": "空" }))
        .await
        .expect_err("empty");
    assert!(
        matches!(&e, ToolError::InvalidArgs(m) if m.contains("at least one operation")),
        "{e:?}"
    );
    assert!(h.seen().is_empty());
}

#[tokio::test]
async fn bad_edit_arguments_are_invalid_args() {
    let h = Harness::with_doc(vec![]);
    let e = DocumentEdit
        .run(
            &h.ctx,
            serde_json::json!({ "ops": [{ "op": "no_such_op" }], "label": "x" }),
        )
        .await
        .expect_err("bad");
    assert!(matches!(e, ToolError::InvalidArgs(_)), "{e:?}");
    assert!(h.seen().is_empty());
}

#[tokio::test]
async fn a_cancelled_apply_reports_cancelled() {
    let h = Harness::with_doc(vec![applied(true)]);
    let e = DocumentEdit
        .run(&h.ctx, write_text_op("hi"))
        .await
        .expect_err("cancelled");
    assert!(matches!(e, ToolError::Cancelled), "{e:?}");
    assert_eq!(h.seen(), vec!["apply"]);
}

#[tokio::test]
async fn a_successful_edit_hands_back_an_undo_handle() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let h = Harness::with_doc(vec![applied(false)]);
    let out = ok(DocumentEdit.run(&h.ctx, write_text_op("hi")).await);
    assert!(out.undo.is_some(), "every write needs an undo handle (§10.8)");
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("content is json");
    assert_eq!(v["chars_written"], serde_json::json!(12));
    assert_eq!(v["affected"], serde_json::json!(["Paragraphs(3)"]));
    assert_eq!(
        v["summary"],
        serde_json::json!("wrote 12 chars"),
        "the model reads English"
    );
    assert_eq!(
        v["changes"],
        serde_json::json!([]),
        "the change list is always there"
    );
    assert!(v.get("warnings").is_none(), "no warnings, no key");
    assert_eq!(
        out.summary, "已写入 12 个字符",
        "the step card speaks the user's language"
    );
}

#[tokio::test]
async fn an_edit_the_vocabulary_refuses_never_reaches_the_driver() {
    let h = Harness::with_doc(vec![]);
    for bad in [
        serde_json::json!({ "label": "x", "ops": [{ "op": "format_text", "target": { "target": "document" }, "format": { "colour": "red" } }] }),
        serde_json::json!({ "label": "x", "ops": [{ "op": "delete", "target": { "target": "document", "from": 1 } }] }),
        serde_json::json!({ "label": "x", "ops": [{ "op": "insert_toc", "target": { "target": "document" }, "levels": 12 }] }),
        serde_json::json!({ "label": "x", "ops": [{ "op": "format_text", "target": { "target": "document" }, "format": { "size": 12, "size_steps": 1 } }] }),
        serde_json::json!({ "label": "x", "ops": [], "extra": true }),
    ] {
        let e = DocumentEdit.run(&h.ctx, bad.clone()).await.expect_err("refused");
        assert!(matches!(e, ToolError::InvalidArgs(_)), "{bad}: {e:?}");
    }
    assert!(h.seen().is_empty(), "nothing reached the driver");
}

#[test]
fn every_document_call_written_before_still_parses() {
    // The tool descriptions' examples, the harness's mock model and what models send.
    let edits = [
        r#"{"ops":[{"op":"write_text","target":{"target":"document"},"at":"end","text":"Chapter 1","style":null,"format":null}],"label":"add an opening"}"#,
        r##"{"label":"写入季度总结","ops":[{"op":"write_text","target":{"target":"document"},"at":"end","text":"# 第三季度工作总结\n本季度完成了三项工作。"}]}"##,
        r#"{"label":"写入销售表","ops":[{"op":"write_range","sheet":null,"top_left":"A1","values":[["月份","销售额"],["7月",120]]},{"op":"set_formula","sheet":null,"address":"B5","formula":"=SUM(B2:B4)","fill_to":null}]}"#,
        r#"{"label":"添加幻灯片","ops":[{"op":"add_slide","after":null,"layout":"text","title":"第三季度回顾","body":["安装布局","新引擎"],"notes":null}]}"#,
        r#"{"label":"插入目录","ops":[{"op":"insert_toc","target":{"target":"document"},"levels":3}]}"#,
    ];
    for raw in edits {
        let v: serde_json::Value = serde_json::from_str(raw).expect("json");
        let args: EditArgs = serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{raw}: {e}"));
        for op in &args.ops {
            assert_eq!(op.validate(), Ok(()), "{raw}");
        }
        assert_eq!(oa_office::strict::unit_variant_fields(&v), Ok(()), "{raw}");
    }
    let reads = [
        r#"{"query":{"query":"summary"}}"#,
        r#"{"query":{"query":"paragraphs","from":1,"to":200,"max_chars":20000}}"#,
        r#"{"query":{"query":"find","text":"预算","match_case":false,"max_hits":5}}"#,
    ];
    for raw in reads {
        let _: ReadArgs = serde_json::from_str(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
    }
    let saves = [
        r#"{"where":"in_place","keep_original":false}"#,
        r#"{"where":"in_place"}"#,
        r#"{"where":"as","path":"OA-mock-Word.docx"}"#,
        r#"{"where":"pdf","path":"报告.pdf","keep_original":false}"#,
        r#"{"where":"in_place","path":"ignored.docx"}"#,
    ];
    for raw in saves {
        let _: SaveArgs = serde_json::from_str(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
    }
    let _: CreateArgs =
        serde_json::from_str(r#"{"kind":"word","title":"a history note","save_now":true}"#).expect("create");
    let _: LocateArgs =
        serde_json::from_str(r#"{"target":{"target":"paragraphs","from":3,"to":3}}"#).expect("locate");
}

#[test]
fn document_arguments_refuse_unknown_fields_by_name() {
    let e = serde_json::from_str::<SaveArgs>(r#"{"where":"as","path":"a.docx","overwrite":true}"#)
        .expect_err("unknown field");
    assert!(e.to_string().contains("unknown field `overwrite`"), "{e}");
    let e = serde_json::from_str::<SaveArgs>(r#"{"where":"as"}"#).expect_err("no path");
    assert!(e.to_string().contains("path"), "{e}");
    let e = serde_json::from_str::<CreateArgs>(r#"{"kind":"word","name":"x"}"#).expect_err("unknown field");
    assert!(e.to_string().contains("unknown field `name`"), "{e}");
    let e = serde_json::from_str::<ReadArgs>(r#"{"query":{"query":"slide","index":1},"verbose":true}"#)
        .expect_err("unknown field");
    assert!(e.to_string().contains("unknown field `verbose`"), "{e}");
}

// ---------------------------------------------------------------------------
// Checks before the approval (Tool::check) and per-program schemas (Tool::schema_for)
// ---------------------------------------------------------------------------

#[test]
fn a_refused_operation_is_named_by_its_number_and_tag_before_any_approval() {
    let bad = serde_json::json!({ "label": "x", "ops": [
        { "op": "write_text", "target": { "target": "document" }, "at": "end", "text": "a" },
        { "op": "format_text", "target": { "target": "document" }, "format": { "colour": "red" } }
    ] });
    let e = DocumentEdit.check(&bad).expect_err("refused").to_string();
    assert!(e.contains("operation 2 (format_text)"), "{e}");
    assert!(e.contains("unknown field `colour`") && e.contains("color"), "{e}");
    let e = DocumentEdit
        .check(&serde_json::json!({ "label": "x", "ops": [{ "op": "insert_toc", "target": { "target": "document" }, "levels": 12 }] }))
        .expect_err("levels")
        .to_string();
    assert!(e.contains("operation 1 (insert_toc)") && e.contains("1-9"), "{e}");
    assert!(DocumentEdit.check(&write_text_op("fine")).is_ok());
    assert!(
        DocumentRead
            .check(&serde_json::json!({ "query": { "query": "summary", "max_chars": 5 } }))
            .is_err(),
        "a unit query with a field"
    );
    assert!(DocumentSave.check(&serde_json::json!({ "where": "as" })).is_err());
    assert!(
        DocumentLocate
            .check(&serde_json::json!({ "target": { "target": "slide" } }))
            .is_err()
    );
    assert!(
        DocumentCreate
            .check(&serde_json::json!({ "kind": "powerpoint", "title": "x" }))
            .is_ok(),
        "powerpoint, as the description spells it"
    );
}

/// The `op` (or `target`, `query`) constants of a tagged enum in a tool schema.
fn tags(schema: &serde_json::Value, def: &str, tag: &str) -> Vec<String> {
    schema["$defs"][def]["oneOf"]
        .as_array()
        .map(|v| {
            v.iter()
                .flat_map(|x| {
                    // One variant lists the operations shown without fields (catalog::BRIEF_OPS).
                    let listed: Vec<String> = x["properties"][tag]["enum"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|n| n.as_str().map(str::to_owned))
                        .collect();
                    x["properties"][tag]["const"]
                        .as_str()
                        .map(str::to_owned)
                        .into_iter()
                        .chain(listed)
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn each_program_is_shown_only_its_own_operations() {
    let word = DocumentEdit.schema_for(Some(AppKind::Word));
    let ops = tags(&word, "EditOp", "op");
    assert!(ops.contains(&"insert_toc".to_owned()), "{ops:?}");
    assert!(!ops.contains(&"create_pivot".to_owned()) && !ops.contains(&"add_slide".to_owned()));
    let excel = tags(&DocumentEdit.schema_for(Some(AppKind::Excel)), "EditOp", "op");
    assert!(excel.contains(&"create_chart".to_owned()) && !excel.contains(&"insert_toc".to_owned()));
    let ppt = tags(
        &DocumentEdit.schema_for(Some(AppKind::PowerPoint)),
        "EditOp",
        "op",
    );
    assert!(ppt.contains(&"add_animation".to_owned()) && !ppt.contains(&"write_range".to_owned()));
    // WPS uses the same drivers; anything else (Visio, no document) sees every program's.
    assert_eq!(DocumentEdit.schema_for(Some(AppKind::WpsWriter)), word);
    let all = DocumentEdit.schema_for(Some(AppKind::Visio));
    assert_eq!(all, DocumentEdit.schema_for(None));
    assert_eq!(tags(&all, "EditOp", "op").len(), oa_office::catalog::OPS.len());
    // Targets and read queries follow the same matrix.
    let word_targets = tags(&word, "Target", "target");
    assert!(word_targets.contains(&"paragraphs".to_owned()) && !word_targets.contains(&"shape".to_owned()));
    let excel_reads = tags(
        &DocumentRead.schema_for(Some(AppKind::Excel)),
        "ReadQuery",
        "query",
    );
    assert!(excel_reads.contains(&"range".to_owned()) && !excel_reads.contains(&"paragraphs".to_owned()));
    // document.locate (and document.read) refer to document.edit's targets instead of repeating them.
    assert!(
        DocumentLocate.schema_for(Some(AppKind::PowerPoint))["$defs"]["Target"]["description"]
            .as_str()
            .unwrap()
            .contains("document.edit")
    );
    let ppt_locate = tags(
        &DocumentEdit.schema_for(Some(AppKind::PowerPoint)),
        "Target",
        "target",
    );
    assert!(ppt_locate.contains(&"slide".to_owned()) && !ppt_locate.contains(&"range".to_owned()));
    // Formatting fields: only what the program sets today (Excel has no highlight).
    let excel_schema = DocumentEdit.schema_for(Some(AppKind::Excel));
    assert!(
        excel_schema["$defs"]["TextFormat"]["properties"]
            .get("highlight")
            .is_none()
    );
    assert!(
        word["$defs"]["TextFormat"]["properties"]
            .get("highlight")
            .is_some()
    );
    // With every program at once, each operation says which programs have it.
    let pivot = all["$defs"]["EditOp"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["properties"]["op"]["const"] == "write_range")
        .unwrap()
        .clone();
    assert!(
        pivot["description"].as_str().unwrap().starts_with("Excel: "),
        "{pivot}"
    );
    // The terse schema still says where to find the rest.
    assert!(DocumentEdit.description().contains("document.capabilities"));
}

#[test]
fn every_catalog_example_passes_the_check_and_is_in_its_programs_schema() {
    use oa_office::catalog;
    for (name, text) in catalog::OP_EXAMPLES {
        let op: serde_json::Value = serde_json::from_str(text).unwrap();
        let args = serde_json::json!({ "ops": [op], "label": "x" });
        DocumentEdit
            .check(&args)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let entry = catalog::OPS.iter().find(|e| e.name == *name).unwrap();
        for kind in entry.programs {
            let app = match kind {
                DocKind::Word => AppKind::Word,
                DocKind::Excel => AppKind::Excel,
                DocKind::PowerPoint => AppKind::PowerPoint,
            };
            assert!(
                tags(&DocumentEdit.schema_for(Some(app)), "EditOp", "op").contains(&(*name).to_owned()),
                "{name} missing for {app:?}"
            );
        }
    }
    for (name, text) in catalog::QUERY_EXAMPLES {
        let query: serde_json::Value = serde_json::from_str(text).unwrap();
        DocumentRead
            .check(&serde_json::json!({ "query": query }))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    for (name, text) in catalog::TARGET_EXAMPLES {
        let target: serde_json::Value = serde_json::from_str(text).unwrap();
        DocumentLocate
            .check(&serde_json::json!({ "target": target }))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

// ---------------------------------------------------------------------------
// document.create
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_scratch_document_is_not_saved() {
    let h = Harness::empty(vec![created(AppKind::Word, "文档1", false)]);
    let out = ok(DocumentCreate
        .run(&h.ctx, serde_json::json!({ "kind": "word", "save_now": false }))
        .await);
    assert_eq!(
        h.seen(),
        vec!["create"],
        "no title, so nothing to name a file after"
    );
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("content is json");
    assert_eq!(v["path"], serde_json::Value::Null);
    assert_eq!(v["docked"], serde_json::json!(false));
    assert_eq!(v["name"], serde_json::json!("文档1"));
}

#[tokio::test]
async fn a_titled_document_is_created_then_saved_to_the_desktop() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let h = Harness::empty(vec![created(AppKind::Word, "文档1", true), saved()]);
    let out = ok(DocumentCreate
        .run(
            &h.ctx,
            serde_json::json!({ "kind": "word", "title": "历史漫谈", "save_now": true }),
        )
        .await);
    assert_eq!(h.seen(), vec!["create", "save"]);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("content is json");
    let path = v["path"].as_str().expect("a saved path");
    assert!(path.ends_with(".docx"), "{path}");
    assert!(path.contains("历史漫谈"), "{path}");
    assert_eq!(v["docked"], serde_json::json!(true));
    assert_eq!(h.docks(), vec!["文档1"], "the panel docks to the new window once");
    // "历史漫谈 (2).docx" when the Desktop already has one: de-duplication is part of the contract.
    assert!(
        out.summary.starts_with("已新建 历史漫谈") && out.summary.ends_with(".docx"),
        "{}",
        out.summary
    );
}

#[tokio::test]
async fn create_switches_the_task_to_the_new_document() {
    let h = Harness::empty(vec![created(AppKind::Excel, "工作簿1", false)]);
    ok(DocumentCreate
        .run(&h.ctx, serde_json::json!({ "kind": "excel", "save_now": false }))
        .await);
    let doc = h.ctx.doc.get().expect("the slot now holds the new document");
    assert_eq!(doc.session, DocSession(9));
    assert_eq!(doc.kind, DocKind::Excel);
    assert_eq!(doc.label, "Excel · 工作簿1");
}

#[tokio::test]
async fn a_panel_that_refuses_to_dock_does_not_fail_the_creation() {
    let h = Harness::build(
        None,
        vec![created(AppKind::Word, "文档1", true)],
        FakeHost::failing(),
    );
    let out = ok(DocumentCreate
        .run(&h.ctx, serde_json::json!({ "kind": "word", "save_now": false }))
        .await);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("content is json");
    assert_eq!(v["docked"], serde_json::json!(false));
    assert_eq!(h.docks().len(), 1, "the attempt was made once");
}

#[test]
fn create_risk_depends_on_writing_a_named_file() {
    assert_eq!(
        DocumentCreate.risk(&serde_json::json!({ "kind": "word", "title": "x", "save_now": true })),
        Risk::SaveFile
    );
    assert_eq!(
        DocumentCreate.risk(&serde_json::json!({ "kind": "word", "save_now": true })),
        Risk::EditDoc
    );
    assert_eq!(
        DocumentCreate.risk(&serde_json::json!({ "kind": "word", "title": "x", "save_now": false })),
        Risk::EditDoc
    );
}

#[test]
fn create_titles_name_the_kind_and_the_title() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    assert_eq!(
        DocumentCreate.title(&serde_json::json!({ "kind": "word", "title": "历史漫谈" })),
        "新建 Word 文档「历史漫谈」"
    );
    assert_eq!(
        DocumentCreate.title(&serde_json::json!({ "kind": "powerpoint", "title": "季度汇报" })),
        "新建 PowerPoint 文档「季度汇报」"
    );
    // A scratch document has no title; the card still names the kind it was given.
    assert_eq!(
        DocumentCreate.title(&serde_json::json!({ "kind": "excel" })),
        "新建 Excel 文档"
    );
    // Garbage arguments still get a card title rather than a blank one.
    assert_eq!(DocumentCreate.title(&serde_json::json!({})), "新建文档");
}

// ---------------------------------------------------------------------------
// document.save
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_in_place_save_of_a_saved_file_saves_in_place() {
    let h = Harness::with_doc(vec![info_reply(Some(r"C:\docs\报告.docx")), saved()]);
    let out = ok(DocumentSave
        .run(&h.ctx, serde_json::json!({ "where": "in_place" }))
        .await);
    assert_eq!(
        h.seen(),
        vec!["info", "save"],
        "one info request: it already has a file"
    );
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("content is json");
    assert_eq!(v["target"], serde_json::json!("in_place"));
    assert_eq!(v["backup"], serde_json::Value::Null);
    assert!(out.undo.is_none());
}

#[tokio::test]
async fn keeping_the_original_of_an_unsaved_document_is_not_an_error() {
    let h = Harness::with_doc(vec![
        info_reply(None),
        read_reply(
            serde_json::json!({ "paragraphs": [{ "index": 1, "text": "季度报告" }] }),
            false,
        ),
        saved(),
    ]);
    let out = ok(DocumentSave
        .run(
            &h.ctx,
            serde_json::json!({ "where": "in_place", "keep_original": true }),
        )
        .await);
    assert_eq!(
        h.seen(),
        vec!["info", "read", "save"],
        "one info request serves backup and naming"
    );
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("content is json");
    assert_eq!(
        v["backup"],
        serde_json::Value::Null,
        "a document with no path has nothing to back up"
    );
}

#[tokio::test]
async fn saving_a_never_saved_document_in_place_names_it_after_its_first_line() {
    // 2026-09-26: "save" on a new document failed and the model needed a second turn.
    let h = Harness::with_doc(vec![
        info_reply(None),
        read_reply(
            serde_json::json!({ "paragraphs": [{ "index": 1, "text": "" }, { "index": 2, "text": "年度总结" }] }),
            false,
        ),
        saved(),
    ]);
    let out = ok(DocumentSave
        .run(&h.ctx, serde_json::json!({ "where": "in_place" }))
        .await);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("content is json");
    let target = v["target"].as_str().expect("a target label");
    assert!(target.contains("年度总结"), "saved under its title: {target}");
}

#[tokio::test]
async fn keeping_the_original_of_a_saved_file_copies_it_first() {
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("报告.docx");
    std::fs::write(&file, b"original bytes").expect("write");
    let h = Harness::with_doc(vec![info_reply(Some(&file.display().to_string())), saved()]);
    let out = ok(DocumentSave
        .run(
            &h.ctx,
            serde_json::json!({ "where": "in_place", "keep_original": true }),
        )
        .await);
    assert_eq!(
        h.seen(),
        vec!["info", "save"],
        "one info request for backup and the saved-file check"
    );
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("content is json");
    let backup = v["backup"]
        .as_str()
        .expect("a backup path on Windows-capable hosts");
    assert!(backup.contains("备份"), "{backup}");
    assert_eq!(std::fs::read(backup).expect("read backup"), b"original bytes");
}

#[test]
fn save_titles_follow_the_target() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    assert_eq!(
        DocumentSave.title(&serde_json::json!({ "where": "in_place" })),
        "保存文档"
    );
    assert_eq!(
        DocumentSave.title(&serde_json::json!({ "where": "as", "path": "副本.docx" })),
        "另存为 副本.docx"
    );
    assert_eq!(
        DocumentSave.title(&serde_json::json!({ "where": "pdf", "path": "演示稿.pdf" })),
        "导出 PDF 演示稿.pdf"
    );
}

#[test]
fn every_save_writes_a_file() {
    assert_eq!(
        DocumentSave.risk(&serde_json::json!({ "where": "in_place" })),
        Risk::SaveFile
    );
    assert_eq!(
        DocumentSave.risk(&serde_json::json!({ "where": "as", "path": "x.docx" })),
        Risk::SaveFile
    );
    assert_eq!(
        DocumentSave.risk(&serde_json::json!({ "where": "pdf", "path": "x.pdf" })),
        Risk::SaveFile
    );
}

// ---------------------------------------------------------------------------
// document.locate
// ---------------------------------------------------------------------------

#[tokio::test]
async fn locate_selects_the_target() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let h = Harness::with_doc(vec![selected()]);
    let out = ok(DocumentLocate
        .run(
            &h.ctx,
            serde_json::json!({ "target": { "target": "paragraphs", "from": 3, "to": 3 } }),
        )
        .await);
    assert_eq!(h.seen(), vec!["select"]);
    assert_eq!(out.content, "{\"selected\":true}");
    assert_eq!(
        DocumentLocate.title(&serde_json::json!({ "target": { "target": "selection" } })),
        "定位到修改位置"
    );
}

#[test]
fn locate_is_a_read_because_it_moves_the_cursor() {
    assert_eq!(
        DocumentLocate.risk(&serde_json::json!({ "target": { "target": "selection" } })),
        Risk::Read
    );
    assert!(
        DocumentLocate.description().contains("cursor"),
        "the description must warn that this moves the user's cursor"
    );
}

// ---------------------------------------------------------------------------
// Error mapping (§10.5)
// ---------------------------------------------------------------------------

async fn read_error(e: OfficeError) -> ToolError {
    let h = Harness::with_doc(vec![err(e)]);
    DocumentRead
        .run(&h.ctx, serde_json::json!({ "query": { "query": "summary" } }))
        .await
        .expect_err("the driver failed")
}

#[tokio::test]
async fn busy_is_retryable_and_says_so() {
    match read_error(OfficeError::Busy(2500)).await {
        ToolError::Retryable(m) => {
            assert!(m.contains("busy"), "{m}");
            assert!(m.contains("retry"), "{m}");
        }
        other => panic!("expected retryable, got {other:?}"),
    }
}

#[tokio::test]
async fn an_argument_the_driver_refuses_is_an_argument_error() {
    // The same mapping as the program tools (oa_agent::args::office_error): the model fixes it.
    match read_error(OfficeError::InvalidArgument("bad range".into())).await {
        ToolError::InvalidArgs(m) => assert!(m.contains("bad range"), "{m}"),
        other => panic!("expected invalid arguments, got {other:?}"),
    }
}

#[tokio::test]
async fn driver_complaints_the_model_can_answer_are_retryable() {
    for (e, needle) in [
        (OfficeError::UnknownMember("Charts.Add2".into()), "Charts.Add2"),
        (
            OfficeError::Unsupported("this editor has no object model".into()),
            "object model",
        ),
        (
            OfficeError::Com("Word cannot open the file".into()),
            "cannot open",
        ),
    ] {
        match read_error(e).await {
            ToolError::Retryable(m) => assert!(m.contains(needle), "{m}"),
            other => panic!("expected retryable, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_read_only_document_is_fatal_until_the_user_acts() {
    for e in [
        OfficeError::ReadOnly("locked by another user".into()),
        OfficeError::ProtectedView,
    ] {
        match read_error(e).await {
            ToolError::Fatal(m) => {
                assert!(m.contains("read-only"), "{m}");
                assert!(m.contains("document.save"), "{m}");
            }
            other => panic!("expected fatal, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_blocked_action_is_fatal_with_the_policy_text() {
    match read_error(OfficeError::Blocked("blocked by security policy: macros".into())).await {
        ToolError::Fatal(m) => assert!(m.contains("macros"), "{m}"),
        other => panic!("expected fatal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_lost_window_is_fatal_once() {
    for e in [
        OfficeError::Disconnected,
        OfficeError::UnknownSession,
        OfficeError::NotAttachable,
    ] {
        match read_error(e).await {
            ToolError::Fatal(m) => assert!(m.contains("closed or is no longer reachable"), "{m}"),
            other => panic!("expected fatal, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn no_driver_on_this_machine_is_fatal() {
    let h = Harness::no_driver();
    let e = DocumentRead
        .run(&h.ctx, serde_json::json!({ "query": { "query": "summary" } }))
        .await
        .expect_err("no driver");
    assert!(
        matches!(&e, ToolError::Fatal(m) if m.contains("not available")),
        "{e:?}"
    );
}

#[tokio::test]
async fn a_dropped_reply_is_fatal() {
    // The sender is dropped without answering: the driver's worker thread is gone.
    let (tx, rx) = tokio::sync::oneshot::channel::<Result<OfficeResponse, OfficeError>>();
    drop(tx);
    struct SilentDriver(Mutex<Option<Reply>>);
    impl OfficeDriver for SilentDriver {
        fn submit(&self, _req: OfficeRequest) -> Reply {
            self.0.lock().expect("lock").take().expect("one request")
        }
        fn supported_apps(&self) -> Vec<AppKind> {
            Vec::new()
        }
    }
    let mut h = Harness::with_doc(Vec::new());
    h.ctx.office = Some(Arc::new(SilentDriver(Mutex::new(Some(rx)))));
    let e = DocumentRead
        .run(&h.ctx, serde_json::json!({ "query": { "query": "summary" } }))
        .await
        .expect_err("dropped");
    assert!(
        matches!(&e, ToolError::Fatal(m) if m.contains("stopped responding")),
        "{e:?}"
    );
}

#[tokio::test]
async fn an_unexpected_reply_variant_is_fatal_not_a_panic() {
    let h = Harness::with_doc(vec![saved()]); // save, where a read was asked for
    let e = DocumentRead
        .run(&h.ctx, serde_json::json!({ "query": { "query": "summary" } }))
        .await
        .expect_err("wrong reply");
    assert!(matches!(e, ToolError::Fatal(_)), "{e:?}");
}

// ---------------------------------------------------------------------------
// Descriptions, schemas, registration
// ---------------------------------------------------------------------------

fn tools() -> Vec<Arc<dyn Tool>> {
    let mut reg = ToolRegistry::new();
    register_all(&mut reg);
    reg.available(None)
}

#[test]
fn register_all_offers_the_document_tools_plus_file_write() {
    let mut reg = ToolRegistry::new();
    register_all(&mut reg);
    let mut names: Vec<&'static str> = reg.names(None);
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "document.capabilities",
            "document.create",
            "document.edit",
            "document.locate",
            "document.open",
            "document.read",
            "document.rename",
            "document.save",
            "file.copy",
            "file.delete",
            "file.info",
            "file.list",
            "file.move",
            "file.read",
            "file.show",
            "file.write",
            "image.edit",
            "pdf.edit",
            "text.edit"
        ]
    );
}

#[test]
fn every_tool_is_offered_regardless_of_the_attached_app() {
    for t in tools() {
        assert_eq!(t.apps(), AppMask::ALWAYS, "{}", t.name());
    }
}

#[test]
fn every_schema_is_an_object() {
    for t in tools() {
        let s = t.schema();
        assert_eq!(s["type"], serde_json::json!("object"), "{}: {s}", t.name());
    }
}

#[test]
fn descriptions_are_short_enough_and_carry_an_example() {
    for t in tools() {
        let d = t.description();
        assert!(
            d.chars().count() <= 400,
            "{}: {} chars",
            t.name(),
            d.chars().count()
        );
        assert!(
            d.contains("Example"),
            "{}: an example keeps a small model on track",
            t.name()
        );
        assert!(
            d.is_ascii(),
            "{}: descriptions for the model are English",
            t.name()
        );
    }
}

#[test]
fn each_description_example_deserializes_into_its_args_type() {
    let read: ReadArgs = serde_json::from_str(r#"{"query":{"query":"summary"}}"#).expect("read example");
    assert_eq!(read.query, ReadQuery::Summary);
    let edit: EditArgs = serde_json::from_str(
        r#"{"ops":[{"op":"write_text","target":{"target":"document"},"at":"end","text":"第一章","style":null,"format":null}],"label":"写入开头"}"#,
    )
    .expect("edit example");
    assert_eq!(edit.ops.len(), 1);
    let save: SaveArgs =
        serde_json::from_str(r#"{"where":"in_place","keep_original":false}"#).expect("save example");
    assert_eq!(save.target, SaveWhere::InPlace);
    let create: CreateArgs = serde_json::from_str(r#"{"kind":"word","title":"历史漫谈","save_now":true}"#)
        .expect("create example");
    assert_eq!(create.kind, DocKind::Word);
    let locate: LocateArgs = serde_json::from_str(r#"{"target":{"target":"paragraphs","from":3,"to":3}}"#)
        .expect("locate example");
    assert_eq!(locate.target, Target::Paragraphs { from: 3, to: 3 });
}

#[tokio::test]
async fn a_read_reply_of_the_wrong_shape_does_not_stop_the_loop() {
    // The engine feeds this text back to the model; it must be a string, not a panic.
    let h = Harness::with_doc(vec![Ok(OfficeResponse::Selected)]);
    let e = DocumentRead
        .run(&h.ctx, serde_json::json!({ "query": { "query": "summary" } }))
        .await
        .expect_err("wrong reply");
    assert!(!e.to_string().is_empty());
    let _: &str = &e.to_string();
}

#[tokio::test]
async fn a_tool_output_survives_a_round_trip_through_json() {
    let h = Harness::with_doc(vec![applied(false)]);
    let out: ToolOutput = ok(DocumentEdit.run(&h.ctx, write_text_op("hi")).await);
    let back: ToolOutput =
        serde_json::from_str(&serde_json::to_string(&out).expect("serialize")).expect("deserialize");
    assert_eq!(back, out);
}

// ---------------------------------------------------------------------------
// Background mode (§11): same tools, hidden back end, files in the output folder
// ---------------------------------------------------------------------------

#[tokio::test]
async fn background_create_is_invisible_and_never_docks() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(out.path(), vec![created(AppKind::Word, "文档1", true), saved()]);
    let res = DocumentCreate
        .run(&h.ctx, serde_json::json!({ "kind": "word", "title": "历史漫谈" }))
        .await;
    let o = ok(res);
    assert_eq!(
        h.visible(),
        vec![false],
        "background documents are created hidden"
    );
    assert!(h.docks().is_empty(), "background never docks the panel");
    let v: serde_json::Value = serde_json::from_str(&o.content).expect("content is json");
    assert_eq!(v["docked"], serde_json::json!(false));
    assert_eq!(v["mode"], serde_json::json!("background"));
    let path = v["path"].as_str().expect("a saved path");
    assert!(
        std::path::Path::new(path).starts_with(out.path()),
        "{path} must stay in the output folder"
    );
    assert!(path.ends_with("历史漫谈.docx"), "{path}");
}

#[tokio::test]
async fn background_create_without_a_title_still_saves_as_unnamed() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let out = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(out.path(), vec![created(AppKind::Word, "文档1", false), saved()]);
    let o = ok(DocumentCreate
        .run(&h.ctx, serde_json::json!({ "kind": "word", "save_now": false }))
        .await);
    assert_eq!(
        h.seen(),
        vec!["create", "save"],
        "a background artefact is always a file"
    );
    let v: serde_json::Value = serde_json::from_str(&o.content).expect("content is json");
    let path = v["path"].as_str().expect("a saved path");
    assert!(std::path::Path::new(path).starts_with(out.path()), "{path}");
    assert!(path.ends_with("未命名.docx"), "{path}");
    assert_eq!(v["mode"], serde_json::json!("background"));
    assert!(h.docks().is_empty());
}

#[tokio::test]
async fn background_save_as_is_forced_back_into_the_output_dir() {
    let out = tempfile::tempdir().expect("temp dir");
    let elsewhere = tempfile::tempdir().expect("other temp dir");
    let asked = elsewhere.path().join("escape.docx");
    let h = Harness::background(out.path(), vec![saved()]);
    let mut doc = attached_doc(AppKind::Word, "报告.docx");
    doc.kind = DocKind::Word;
    h.ctx.doc.set(Some(doc));
    let o = ok(DocumentSave
        .run(
            &h.ctx,
            serde_json::json!({ "where": "as", "path": asked.display().to_string() }),
        )
        .await);
    let v: serde_json::Value = serde_json::from_str(&o.content).expect("content is json");
    let target = v["target"].as_str().expect("a target path");
    assert!(
        std::path::Path::new(target).starts_with(out.path()),
        "{target} must be pulled back into the output folder"
    );
    assert!(target.ends_with("escape.docx"), "{target}");
}

#[tokio::test]
async fn background_locate_is_retryable_and_reaches_no_driver() {
    let out = tempfile::tempdir().expect("temp dir");
    let h = Harness::background(out.path(), vec![]);
    h.ctx.doc.set(Some(attached_doc(AppKind::Word, "报告.docx")));
    let e = DocumentLocate
        .run(&h.ctx, serde_json::json!({ "target": { "target": "selection" } }))
        .await
        .expect_err("no windows in background");
    match e {
        ToolError::Retryable(m) => assert!(m.contains("foreground mode"), "{m}"),
        other => panic!("expected retryable, got {other:?}"),
    }
    assert!(h.seen().is_empty(), "nothing reaches the driver");
}

#[tokio::test]
async fn foreground_create_still_docks_and_shows_the_window() {
    // The old behaviour must not drift: visible create, one dock, Desktop path.
    let h = Harness::empty(vec![created(AppKind::Word, "文档1", true), saved()]);
    let o = ok(DocumentCreate
        .run(
            &h.ctx,
            serde_json::json!({ "kind": "word", "title": "历史漫谈 4c8f" }),
        )
        .await);
    assert_eq!(h.visible(), vec![true]);
    assert_eq!(h.docks(), vec!["文档1"]);
    let v: serde_json::Value = serde_json::from_str(&o.content).expect("content is json");
    assert_eq!(v["docked"], serde_json::json!(true));
    assert_eq!(v["mode"], serde_json::json!("foreground"));
}

// ---------------------------------------------------------------------------
// What the model is shown keeps every field it may write
// ---------------------------------------------------------------------------

/// The sorted property names of a schema object.
fn property_names(schema: &serde_json::Value) -> Vec<String> {
    let mut names: Vec<String> = schema["properties"]
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn every_field_of_an_operation_the_model_is_shown_is_in_its_schema() {
    // 2026-10-09: the compact schema took fields called `format` and `title` for schema keywords
    // and dropped them, so `format_text` was shown without `format` (while it is required).
    let tools: [&dyn Tool; 3] = [&DocumentEdit, &DocumentRead, &DocumentLocate];
    for tool in tools {
        let full = tool.schema();
        for app in [
            None,
            Some(AppKind::Word),
            Some(AppKind::Excel),
            Some(AppKind::PowerPoint),
        ] {
            let shown = tool.schema_for(app);
            assert_eq!(
                property_names(&shown),
                property_names(&full),
                "{} {app:?}: the root's fields",
                tool.name()
            );
            for (def, tag) in [("EditOp", "op"), ("Target", "target"), ("ReadQuery", "query")] {
                let Some(variants) = shown["$defs"][def]["oneOf"].as_array() else {
                    continue;
                };
                for variant in variants {
                    if let Some(listed) = variant["properties"][tag]["enum"].as_array() {
                        // The operations shown by name only: each is one the catalog says so of.
                        for n in listed {
                            let n = n.as_str().unwrap();
                            assert!(
                                oa_office::catalog::brief_ops_for(app.and_then(AppKind::family)).contains(&n),
                                "{n} is listed without fields"
                            );
                        }
                        continue;
                    }
                    let name = variant["properties"][tag]["const"]
                        .as_str()
                        .unwrap_or_else(|| panic!("{}: a {def} without its tag: {variant}", tool.name()));
                    let original = full["$defs"][def]["oneOf"]
                        .as_array()
                        .and_then(|all| all.iter().find(|o| o["properties"][tag]["const"] == name))
                        .unwrap_or_else(|| panic!("{name} is not in the full schema"));
                    // Where a table or picture goes on a slide, and slide sizes in points, are
                    // PowerPoint's own: other programs' schemas leave those fields out (S3).
                    let mut expected = property_names(original);
                    if app != Some(AppKind::PowerPoint)
                        && ["insert_table", "insert_image", "page_setup"].contains(&name)
                    {
                        let ppt_only = [
                            "left_pt",
                            "top_pt",
                            "height_pt",
                            "col_widths_pt",
                            "merges",
                            "cell_fills",
                            "name",
                            "crop_pt",
                            "width_pt",
                        ];
                        expected.retain(|f| {
                            !(ppt_only.contains(&f.as_str()) && !(name == "insert_image" && f == "width_pt"))
                        });
                    }
                    assert_eq!(
                        property_names(variant),
                        expected,
                        "{} {app:?}: the fields of {def} {name}",
                        tool.name()
                    );
                    for required in variant["required"].as_array().into_iter().flatten() {
                        let field = required.as_str().unwrap();
                        assert!(
                            variant["properties"].get(field).is_some(),
                            "{} {app:?}: {name} requires `{field}` but does not show it",
                            tool.name()
                        );
                    }
                }
            }
        }
    }
    // The case that was found: Word's format_text shows its `format`.
    let word = DocumentEdit.schema_for(Some(AppKind::Word));
    let format_text = word["$defs"]["EditOp"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["properties"]["op"]["const"] == "format_text")
        .unwrap();
    assert!(format_text["properties"]["format"].is_object(), "{format_text}");
}

#[tokio::test]
async fn a_size_step_far_outside_the_ladder_is_refused_not_a_panic() {
    let h = Harness::with_doc(vec![]);
    let args = serde_json::json!({ "label": "x", "ops": [{
        "op": "format_text", "target": { "target": "document" }, "format": { "size_steps": i32::MIN }
    }] });
    let e = DocumentEdit.check(&args).expect_err("refused");
    assert!(e.to_string().contains("-15 to 15"), "{e}");
    let e = DocumentEdit.run(&h.ctx, args).await.expect_err("refused");
    assert!(matches!(e, ToolError::InvalidArgs(_)), "{e:?}");
    assert!(h.seen().is_empty());
}

// ---------------------------------------------------------------------------
// Result envelopes: the step card and the model's JSON
// ---------------------------------------------------------------------------

fn applied_report(summary: &str, warnings: Vec<String>) -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Applied(EditReport {
        undo: UndoToken::UndoGroup {
            session: DocSession(7),
            label: "整理工作表".into(),
            count: 1,
        },
        summary: summary.into(),
        chars_written: 0,
        cancelled: false,
        affected: vec![],
        snapshot: None,
        changes: Vec::new(),
        warnings,
    }))
}

#[tokio::test]
async fn a_batch_that_cannot_be_fully_undone_says_so_on_the_step_card() {
    oa_i18n::use_builtin_globally("zh-CN");
    let summary = format!("2 changes to the workbook {}", oa_office::NOT_FULLY_UNDONE);
    let workbook = || Some(attached_doc(AppKind::Excel, "销售.xlsx"));
    let h = Harness::build(
        workbook(),
        vec![applied_report(&summary, vec![])],
        FakeHost::new(),
    );
    let args = serde_json::json!({ "label": "整理工作表", "ops": [
        { "op": "delete_sheet", "name": "旧表" },
        { "op": "add_sheet", "name": "汇总" }
    ] });
    let out = ok(DocumentEdit.run(&h.ctx, args).await);
    assert_eq!(out.summary, "2 处修改 （无法完全撤销）");
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert_eq!(
        v["summary"],
        serde_json::json!(summary),
        "the model reads English"
    );
    // Without the words, no warning on the card.
    let h = Harness::build(
        workbook(),
        vec![applied_report("2 changes to the workbook", vec![])],
        FakeHost::new(),
    );
    let args = serde_json::json!({ "label": "x", "ops": [
        { "op": "add_sheet", "name": "一" },
        { "op": "add_sheet", "name": "二" }
    ] });
    assert_eq!(ok(DocumentEdit.run(&h.ctx, args).await).summary, "2 处修改");
}

#[tokio::test]
async fn an_edit_s_warnings_reach_the_model() {
    let warning = "\"size\": 10.3 was taken as 10.5 (Word sizes go in half points)".to_owned();
    let h = Harness::with_doc(vec![applied_report("formatted text", vec![warning.clone()])]);
    let args = serde_json::json!({ "label": "x", "ops": [
        { "op": "format_text", "target": { "target": "document" }, "format": { "bold": true } }
    ] });
    let out = ok(DocumentEdit.run(&h.ctx, args).await);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert_eq!(v["warnings"], serde_json::json!([warning]));
    assert_eq!(v["changes"], serde_json::json!([]));
}

#[tokio::test]
async fn a_path_next_to_in_place_is_ignored_and_the_model_is_told() {
    let h = Harness::with_doc(vec![info_reply(Some(r"C:\docs\报告.docx")), saved()]);
    let out = ok(DocumentSave
        .run(
            &h.ctx,
            serde_json::json!({ "where": "in_place", "path": "另一个名字.docx" }),
        )
        .await);
    assert_eq!(h.seen(), vec!["info", "save"], "saved in place, not as");
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert_eq!(v["target"], serde_json::json!("in_place"));
    let warnings = v["warnings"].as_array().expect("a warning");
    let w = warnings[0].as_str().unwrap();
    assert!(
        w.contains("另一个名字.docx") && w.contains("ignored") && w.contains("\"where\":\"as\""),
        "{w}"
    );
    // A plain in-place save of a file that checks out has none, and says what it checked.
    let dir = std::env::temp_dir().join(format!("oa-save-check-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let docx = dir.join("报告.docx");
    {
        let mut z = zip::ZipWriter::new(std::fs::File::create(&docx).expect("create"));
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default())
            .expect("part");
        std::io::Write::write_all(&mut z, b"<w:document/>").expect("write");
        z.finish().expect("zip");
    }
    let h = Harness::with_doc(vec![info_reply(Some(&docx.to_string_lossy())), saved()]);
    let out = ok(DocumentSave
        .run(&h.ctx, serde_json::json!({ "where": "in_place" }))
        .await);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert!(v.get("warnings").is_none(), "{v}");
    assert_eq!(v["verified"]["format"], "docx", "{v}");
    // A save that left no file behind is reported, not passed over.
    let h = Harness::with_doc(vec![info_reply(Some(r"C:\no-such-folder\报告.docx")), saved()]);
    let out = ok(DocumentSave
        .run(&h.ctx, serde_json::json!({ "where": "in_place" }))
        .await);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    let w = v["warnings"][0].as_str().unwrap_or_default();
    assert!(w.contains("was not written"), "{v}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// office.invoke and document.capabilities through the driver contract
// ---------------------------------------------------------------------------

#[tokio::test]
async fn office_invoke_hands_the_call_to_the_driver_and_says_what_changed() {
    use oa_tools::invoke::OfficeInvoke;
    let h = Harness::with_doc(vec![
        Ok(OfficeResponse::Invoked(serde_json::json!("第一段"))),
        Ok(OfficeResponse::Invoked(serde_json::Value::Null)),
    ]);
    let get = ok(OfficeInvoke
        .run(
            &h.ctx,
            serde_json::json!({ "path": "Paragraphs(1).Range", "member": "Text", "kind": "get" }),
        )
        .await);
    let v: serde_json::Value = serde_json::from_str(&get.content).expect("json");
    assert_eq!(
        v,
        serde_json::json!({ "ok": true, "value": "第一段", "changed": false })
    );
    let put = ok(OfficeInvoke
        .run(
            &h.ctx,
            serde_json::json!({
                "path": "Paragraphs(1).Range.ParagraphFormat", "member": "KeepWithNext",
                "kind": "put", "args": [true]
            }),
        )
        .await);
    let v: serde_json::Value = serde_json::from_str(&put.content).expect("json");
    assert_eq!(v["changed"], serde_json::json!(true));
    assert!(put.undo.is_none(), "an object-model call has no undo handle");
    assert_eq!(h.seen(), vec!["invoke", "invoke"]);
}

#[tokio::test]
async fn office_invoke_refuses_a_reply_of_another_kind_and_needs_a_document() {
    use oa_tools::invoke::OfficeInvoke;
    let h = Harness::with_doc(vec![saved()]);
    let args = serde_json::json!({ "path": "", "member": "Name", "kind": "get" });
    let e = OfficeInvoke
        .run(&h.ctx, args.clone())
        .await
        .expect_err("wrong reply");
    assert!(
        matches!(&e, ToolError::Fatal(m) if m.contains("unexpected reply")),
        "{e:?}"
    );
    let h = Harness::empty(vec![]);
    let e = OfficeInvoke.run(&h.ctx, args).await.expect_err("no document");
    assert!(matches!(e, ToolError::Retryable(_)), "{e:?}");
    assert!(h.seen().is_empty());
}

#[tokio::test]
async fn capabilities_without_a_program_answer_for_the_docked_document() {
    use oa_tools::capabilities::DocumentCapabilities;
    let h = Harness::build(
        Some(attached_doc(AppKind::Excel, "销售.xlsx")),
        vec![],
        FakeHost::new(),
    );
    let out = ok(DocumentCapabilities.run(&h.ctx, serde_json::json!({})).await);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert_eq!(v["data"]["program"], serde_json::json!("excel"), "{v}");
    let ops: Vec<&str> = v["data"]["ops"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["op"].as_str())
        .collect();
    assert!(
        ops.contains(&"create_pivot") && !ops.contains(&"insert_toc"),
        "{ops:?}"
    );
    // A program named in the call wins over the docked one.
    let out = ok(DocumentCapabilities
        .run(&h.ctx, serde_json::json!({ "app": "word" }))
        .await);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert_eq!(v["data"]["program"], serde_json::json!("word"));
    assert!(h.seen().is_empty(), "the reference needs no driver");
}

// ---------------------------------------------------------------------------
// document.open
// ---------------------------------------------------------------------------

fn opened(app: AppKind, name: &str, warnings: Vec<String>) -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Opened {
        session: DocSession(11),
        info: doc_info(app, name, Some("x")),
        window: Some(window_ref(app, name)),
        warnings,
    })
}

#[tokio::test]
async fn open_switches_the_task_to_the_file_and_docks_to_it() {
    use oa_tools::document::DocumentOpen;
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("初稿.pdf");
    std::fs::write(&file, b"%PDF-1.7").expect("write");
    let mut h = Harness::empty(vec![opened(
        AppKind::Word,
        "初稿.pdf",
        vec![oa_office::FROM_PDF_WARNING.to_owned()],
    )]);
    h.ctx.allowed_dirs = Arc::new(vec![dir.path().to_path_buf()]);
    let out = ok(DocumentOpen
        .run(&h.ctx, serde_json::json!({ "path": file.display().to_string() }))
        .await);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert_eq!(v["opened"], true);
    assert_eq!(v["kind"], "word");
    assert_eq!(v["warnings"][0], oa_office::FROM_PDF_WARNING);
    assert_eq!(h.seen(), vec!["open"]);
    assert_eq!(h.docks(), vec!["初稿.pdf"]);
    let doc = h.ctx.doc.get().expect("attached");
    assert_eq!(doc.session, DocSession(11));
    assert_eq!(
        DocumentOpen.risk(&serde_json::json!({ "path": "a.docx" })),
        Risk::Read
    );
}

#[tokio::test]
async fn an_opendocument_spreadsheet_or_a_csv_opens_in_excel() {
    use oa_tools::document::DocumentOpen;
    let dir = tempfile::tempdir().expect("temp dir");
    for (name, body) in [
        ("预算.ods", &b"PK"[..]),
        ("名单.csv", "姓名,分数\n张三,90\n".as_bytes()),
    ] {
        let file = dir.path().join(name);
        std::fs::write(&file, body).expect("write");
        let mut h = Harness::empty(vec![opened(AppKind::Excel, name, vec![])]);
        h.ctx.allowed_dirs = Arc::new(vec![dir.path().to_path_buf()]);
        let out = ok(DocumentOpen
            .run(&h.ctx, serde_json::json!({ "path": file.display().to_string() }))
            .await);
        let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
        assert_eq!(v["kind"], "excel", "{name}: {v}");
        assert_eq!(h.seen(), vec!["open"]);
        assert_eq!(h.ctx.doc.get().expect("attached").kind, oa_core::DocKind::Excel);
    }
}

#[tokio::test]
async fn open_reports_whether_the_document_is_read_only_not_whether_that_was_asked() {
    use oa_tools::document::DocumentOpen;
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("报告.docx");
    std::fs::write(&file, b"PK").expect("write");
    // The driver found the document open and editable already, and said so.
    let mut h = Harness::empty(vec![opened(
        AppKind::Word,
        "报告.docx",
        vec!["read_only was not applied: 报告.docx was already open".to_owned()],
    )]);
    h.ctx.allowed_dirs = Arc::new(vec![dir.path().to_path_buf()]);
    let out = ok(DocumentOpen
        .run(
            &h.ctx,
            serde_json::json!({ "path": file.display().to_string(), "read_only": true }),
        )
        .await);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert_eq!(v["read_only"], false, "{v}");
    assert!(
        v["warnings"][0]
            .as_str()
            .is_some_and(|w| w.contains("read_only was not applied")),
        "{v}"
    );
}

#[tokio::test]
async fn open_refuses_files_outside_the_allowed_folders_and_later_programs() {
    use oa_tools::document::DocumentOpen;
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("a.rtf");
    std::fs::write(&file, b"{\\rtf1}").expect("write");
    let h = Harness::empty(vec![]);
    let e = DocumentOpen
        .run(&h.ctx, serde_json::json!({ "path": file.display().to_string() }))
        .await
        .expect_err("outside");
    assert!(
        matches!(&e, ToolError::InvalidArgs(m) if m.contains("outside")),
        "{e:?}"
    );
    assert!(
        DocumentOpen
            .check(&serde_json::json!({ "path": "D:/a/表.xlsx" }))
            .is_ok(),
        "Excel opens workbooks (S2)"
    );
    let e = DocumentOpen
        .check(&serde_json::json!({ "path": "D:/a/演示.pptx" }))
        .expect_err("later");
    assert!(
        matches!(&e, ToolError::InvalidArgs(m) if m.contains("later version")),
        "{e:?}"
    );
    let e = DocumentOpen
        .check(&serde_json::json!({ "path": "D:/a/b.exe" }))
        .expect_err("not a document");
    assert!(
        matches!(&e, ToolError::InvalidArgs(m) if m.contains("rtf")),
        "{e:?}"
    );
    assert!(
        DocumentOpen
            .check(&serde_json::json!({ "path": "a.odt", "mode": 1 }))
            .is_err()
    );
    assert!(h.seen().is_empty(), "nothing reaches the driver");
}

#[tokio::test]
async fn a_save_hands_on_what_the_driver_reports() {
    let h = Harness::with_doc(vec![
        info_reply(Some("C:/x/初稿.pdf")),
        Ok(OfficeResponse::SavedWith(oa_office::SaveReport {
            warnings: vec![oa_office::FROM_PDF_WARNING.to_owned()],
            backup: Some("C:/x/初稿 (备份).pdf".into()),
        })),
    ]);
    let out = ok(DocumentSave
        .run(&h.ctx, serde_json::json!({ "where": "in_place" }))
        .await);
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("json");
    assert_eq!(v["backup"], "C:/x/初稿 (备份).pdf");
    assert_eq!(v["warnings"][0], oa_office::FROM_PDF_WARNING);
}
