//! End-to-end: specs → SVG → PNG files, validation with repair hints, and the agent tool.
//! Set `OA_DIAGRAM_SAMPLES=<dir>` to also write every sample PNG there for a visual check.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use oa_agent::{DocSlot, HostServices, Tool, ToolContext, ToolError, WorkMode};
use oa_diagram::{
    Diagram, DiagramConfig, DiagramError, DiagramRender, Diagrams, Format, render_png, render_svg, validate,
};
use serde_json::json;

fn spec(v: serde_json::Value) -> Diagram {
    serde_json::from_value(v).unwrap()
}

fn architecture() -> Diagram {
    spec(json!({
        "kind": "graph",
        "title": "OctoAgent 架构示意",
        "nodes": [
            { "id": "user", "label": "用户", "shape": "ellipse" },
            { "id": "ui", "label": "侧边面板（Slint）", "group": "app" },
            { "id": "agent", "label": "Agent 引擎", "group": "app" },
            { "id": "kernel", "label": "插件内核 oa-kernel", "group": "app" },
            { "id": "llm", "label": "模型服务", "shape": "round" },
            { "id": "office", "label": "Word / Excel / PowerPoint", "group": "office" },
            { "id": "kb", "label": "知识库", "shape": "cylinder" },
            { "id": "ok", "label": "校验通过？", "shape": "diamond" }
        ],
        "groups": [ { "id": "app", "label": "OctoAgent 进程" }, { "id": "office", "label": "Office（COM）" } ],
        "edges": [
            { "from": "user", "to": "ui", "label": "提问" },
            { "from": "ui", "to": "agent" },
            { "from": "agent", "to": "llm", "label": "HTTPS", "both_ways": true },
            { "from": "agent", "to": "kernel", "style": "dashed" },
            { "from": "agent", "to": "office", "label": "写入" },
            { "from": "office", "to": "ok" },
            { "from": "ok", "to": "agent", "label": "否，重试" },
            { "from": "user", "to": "kb", "label": "导入资料" },
            { "from": "kb", "to": "agent" }
        ]
    }))
}

fn samples() -> Vec<(&'static str, Diagram)> {
    let mut right = architecture();
    if let Diagram::Graph(g) = &mut right {
        g.direction = oa_diagram::Direction::Right;
        g.title = Some("Left to right".into());
    }
    let loops = spec(json!({
        "kind": "graph", "title": "分组 + 回边 + 往返边",
        "nodes": [
            { "id": "ui", "label": "面板", "group": "app" },
            { "id": "agent", "label": "Agent", "group": "app" },
            { "id": "llm", "label": "模型", "shape": "round" },
            { "id": "word", "label": "Word", "group": "office" },
            { "id": "ok", "label": "通过？", "shape": "diamond" }
        ],
        "groups": [ { "id": "app", "label": "进程" }, { "id": "office", "label": "Office（COM）" } ],
        "edges": [
            { "from": "ui", "to": "agent", "label": "任务" },
            { "from": "agent", "to": "llm", "label": "请求" },
            { "from": "llm", "to": "agent", "label": "回复" },
            { "from": "agent", "to": "word", "label": "写入" },
            { "from": "word", "to": "agent", "label": "结果" },
            { "from": "word", "to": "ok" },
            { "from": "ok", "to": "ui", "label": "否，重试" }
        ]
    }));
    vec![
        ("graph-down", architecture()),
        ("graph-right", right),
        ("graph-loops", loops),
        (
            "sequence",
            spec(json!({
                "kind": "sequence", "title": "保存文档",
                "participants": [
                    { "id": "u", "label": "用户" }, { "id": "a", "label": "Agent" }, { "id": "w", "label": "Word" }
                ],
                "messages": [
                    { "from": "u", "to": "a", "label": "把报告另存为 PDF" },
                    { "from": "a", "to": "w", "label": "ExportAsFixedFormat" },
                    { "from": "w", "to": "a", "label": "完成", "style": "reply" },
                    { "from": "a", "to": "a", "label": "校验输出文件" },
                    { "from": "a", "to": "u", "label": "已保存到桌面", "style": "async" }
                ]
            })),
        ),
        (
            "bar",
            spec(json!({
                "kind": "chart", "chart": "bar", "title": "季度营收", "unit": "万元",
                "categories": ["一季度", "二季度", "三季度", "四季度"],
                "series": [ { "name": "2025", "values": [120, 135, 150, 170] },
                            { "name": "2026", "values": [140, 160, -20, 210] } ]
            })),
        ),
        (
            "line",
            spec(json!({
                "kind": "chart", "chart": "line", "title": "Monthly active users",
                "categories": ["Jan", "Feb", "Mar", "Apr", "May", "Jun"],
                "series": [ { "name": "Desktop", "values": [1.2, 1.5, 1.4, 1.9, 2.3, 2.8] } ]
            })),
        ),
        (
            "pie",
            spec(json!({
                "kind": "chart", "chart": "pie", "title": "费用构成",
                "categories": ["人力", "办公场地", "云服务", "差旅", "其他"],
                "series": [ { "name": "费用", "values": [52, 18, 15, 9, 6] } ]
            })),
        ),
    ]
}

#[test]
fn every_sample_renders_to_a_png() {
    let out = std::env::var_os("OA_DIAGRAM_SAMPLES").map(std::path::PathBuf::from);
    for (name, diagram) in samples() {
        assert!(validate(&diagram).is_empty(), "{name}: {:?}", validate(&diagram));
        let (png, w, h) = render_png(&diagram, 2.0).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "{name}");
        assert!(w >= 400 && h >= 200, "{name}: {w}x{h}");
        if let Some(dir) = &out {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(format!("{name}.png")), png).unwrap();
        }
    }
}

#[test]
fn labels_are_escaped_in_the_svg() {
    let d = spec(json!({ "kind": "graph", "nodes": [ { "id": "a", "label": "<script>&" } ] }));
    let svg = render_svg(&d).unwrap();
    assert!(svg.contains("&lt;script&gt;&amp;") && !svg.contains("<script>"));
}

#[test]
fn every_problem_is_reported_with_a_fix() {
    let d = spec(json!({
        "kind": "graph",
        "nodes": [ { "id": "a", "label": "A" }, { "id": "a", "label": "" }, { "id": "b", "label": "B", "group": "nope" } ],
        "edges": [ { "from": "a", "to": "c" }, { "from": "b", "to": "b" } ]
    }));
    let issues = validate(&d);
    let paths: Vec<&str> = issues.iter().map(|i| i.path.as_str()).collect();
    for expected in [
        "nodes[1].id",
        "nodes[1].label",
        "nodes[2].group",
        "edges[0].to",
        "edges[1]",
    ] {
        assert!(paths.contains(&expected), "{expected} missing from {paths:?}");
    }
    assert!(issues.iter().all(|i| !i.hint.is_empty()));
    assert!(
        issues.iter().any(|i| i.hint.contains("a, b")),
        "unknown ids list the valid ones: {issues:?}"
    );
    assert!(matches!(render_svg(&d), Err(DiagramError::Invalid(v)) if v.len() == issues.len()));
}

#[test]
fn chart_rules() {
    let d = spec(json!({
        "kind": "chart", "chart": "pie", "categories": ["x", "y"],
        "series": [ { "name": "s", "values": [1, -1] }, { "name": "t", "values": [1] } ]
    }));
    let paths: Vec<String> = validate(&d).into_iter().map(|i| i.path).collect();
    assert!(paths.contains(&"series".to_owned()));
    assert!(paths.contains(&"series[0].values[1]".to_owned()));
    assert!(paths.contains(&"series[1].values".to_owned()));
}

#[test]
fn unknown_fields_are_rejected() {
    let r: Result<Diagram, _> =
        serde_json::from_value(json!({ "kind": "graph", "nodes": [], "colour": "red" }));
    assert!(r.is_err());
}

#[test]
fn saving_never_overwrites_and_names_follow_the_title() {
    let dir = tempfile::tempdir().unwrap();
    let diagrams = Diagrams::new(DiagramConfig {
        output_dir: dir.path().join("out"),
        scale: 1.0,
    });
    let a = diagrams.save(&architecture(), Format::Png, None).unwrap();
    let b = diagrams
        .save(&architecture(), Format::Svg, Some("../escape"))
        .unwrap();
    assert_ne!(a.path, b.path);
    assert!(a.path.starts_with(dir.path().join("out")) && b.path.starts_with(dir.path().join("out")));
    let name = a.path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("OctoAgent-架构示意-") && name.ends_with(".png"),
        "{name}"
    );
    assert!(
        b.path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("escape-")
    );
    assert!(std::fs::read_to_string(&b.path).unwrap().starts_with("<svg"));
}

struct NoHost;

impl HostServices for NoHost {
    fn ocr_png(&self, _: &[u8]) -> Result<String, String> {
        Err("no ocr".into())
    }
    fn clipboard_text(&self) -> Option<String> {
        None
    }
    fn ask_user(&self, _: oa_core::TaskId, _: &str, _: &[String]) -> Result<String, String> {
        Err("no ui".into())
    }
    fn dock_to(&self, _: &oa_core::WindowRef) -> Result<(), String> {
        Ok(())
    }
}

fn ctx() -> ToolContext {
    ToolContext {
        mode: WorkMode::Background,
        output_dir: None,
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

#[tokio::test]
async fn the_tool_saves_a_file_or_returns_repair_hints() {
    // Titles and summaries are translated; these assertions read them in Chinese.
    oa_i18n::use_builtin_globally("zh-CN");
    let dir = tempfile::tempdir().unwrap();
    let tool = DiagramRender(Arc::new(Diagrams::new(DiagramConfig {
        output_dir: dir.path().to_path_buf(),
        scale: 1.0,
    })));
    assert_eq!(tool.name(), "diagram.render");
    let schema = tool.schema().to_string();
    assert!(schema.contains("sequence") && schema.contains("cylinder"));

    let args = json!({ "spec": { "kind": "chart", "chart": "bar", "title": "销量",
        "categories": ["A", "B"], "series": [ { "name": "s", "values": [3, 5] } ] } });
    assert_eq!(tool.title(&args), "绘制图表：销量");
    let out = tool.run(&ctx(), args).await.unwrap();
    let v: serde_json::Value = serde_json::from_str(&out.content).unwrap();
    let path = std::path::PathBuf::from(v["path"].as_str().unwrap());
    assert!(path.exists() && v["format"] == "png" && v["width"].as_u64().unwrap() > 0);

    let bad = json!({ "spec": { "kind": "graph", "nodes": [ { "id": "a", "label": "A" } ],
        "edges": [ { "from": "a", "to": "zzz" } ] } });
    match tool.run(&ctx(), bad).await {
        Err(ToolError::InvalidArgs(text)) => {
            assert!(
                text.contains("edges[0].to")
                    && text.contains("fix:")
                    && text.contains("call diagram.render again")
            );
        }
        other => panic!("expected repair hints, got {other:?}"),
    }
    let malformed = json!({ "spec": { "kind": "mindmap" } });
    assert!(matches!(
        tool.run(&ctx(), malformed).await,
        Err(ToolError::InvalidArgs(_))
    ));
}
