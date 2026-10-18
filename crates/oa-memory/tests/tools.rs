//! The agent tools and the kernel plugin.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use common::*;
use oa_agent::{Risk, ToolContext, ToolError};
use oa_kernel::{Kernel, PluginState};
use oa_llm::{LlmPlugin, ModelConfig, Provider};
use oa_memory::{Memory, MemoryConfig, MemoryPlugin, MemoryStatus, memory_tools};
use oa_tools::plugin::{ToolHub, ToolHubPlugin};

struct NoHost;
impl oa_agent::HostServices for NoHost {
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
        mode: oa_agent::WorkMode::Foreground,
        output_dir: None,
        session: oa_core::SessionId::new(),
        task: oa_core::TaskId::new(),
        step: oa_core::StepId::new(),
        doc: oa_agent::DocSlot::new(None),
        office: None,
        write_mode: oa_office::WriteMode::Instant,
        control: oa_office::RunControl::new(),
        progress: Arc::new(|_| {}),
        allowed_dirs: Arc::new(Vec::new()),
        services: Arc::new(NoHost),
    }
}

fn tool(memory: &Arc<Memory>, name: &str) -> Arc<dyn oa_agent::Tool> {
    memory_tools(memory)
        .into_iter()
        .find(|t| t.name() == name)
        .unwrap()
}

#[tokio::test]
async fn remember_search_and_forget_round_trip() {
    let h = harness(MemoryConfig::default());
    let ctx = ctx();
    let args = serde_json::json!({ "content": "周报每周五下午交", "kind": "preference" });
    let remember = tool(&h.memory, "memory.remember");
    assert_eq!(remember.risk(&args), Risk::EditDoc);
    let out = remember.run(&ctx, args).await.unwrap();
    let saved: serde_json::Value = serde_json::from_str(&out.content).unwrap();
    let item = &h.memory.list(Some(MemoryStatus::Active), 10, 0).unwrap().0[0];
    assert_eq!(item.source_session, ctx.session.to_string());
    assert_eq!(saved["id"], item.id.as_str());

    let search = tool(&h.memory, "memory.search");
    let out = search
        .run(&ctx, serde_json::json!({ "query": "周报什么时候交" }))
        .await
        .unwrap();
    assert!(out.content.contains("周报每周五下午交"), "{}", out.content);

    let forget = tool(&h.memory, "memory.forget");
    assert_eq!(
        forget.risk(&serde_json::json!({})),
        Risk::Destructive,
        "confirmed every time"
    );
    forget
        .run(&ctx, serde_json::json!({ "id": item.id }))
        .await
        .unwrap();
    assert_eq!(h.memory.list(None, 10, 0).unwrap().1, 0);
    let again = forget.run(&ctx, serde_json::json!({ "id": item.id })).await;
    assert!(matches!(again, Err(ToolError::InvalidArgs(_))));
}

/// Local's real run (2026-09-27): one "记住" message became three notes, two without a topic.
#[tokio::test]
async fn one_request_is_kept_once_with_inferred_kinds_and_topics() {
    let h = harness(MemoryConfig::default());
    let ctx = ctx();
    let remember = tool(&h.memory, "memory.remember");
    let name = remember
        .run(&ctx, serde_json::json!({ "content": "用户叫小周。" }))
        .await
        .unwrap();
    let font = remember
        .run(
            &ctx,
            serde_json::json!({ "content": "小周写报告时偏好：标题用黑体、正文用宋体小四。" }),
        )
        .await
        .unwrap();
    assert!(
        name.content.contains("\"topic\":\"称呼\"") && name.content.contains("profile"),
        "{}",
        name.content
    );
    assert!(
        font.content.contains("\"topic\":\"字体\"") && font.content.contains("preference"),
        "{}",
        font.content
    );
    // The same statement again in this task (e.g. the app's fallback, worded a little
    // differently) is the note already kept.
    let mut again = oa_memory::MemoryDraft::explicit(
        oa_memory::MemoryKind::Fact,
        "小周写报告时偏好标题用黑体、正文用宋体小四",
    );
    again.source_session = ctx.session.to_string();
    again.source_message = format!("task:{}", ctx.task);
    h.memory.remember(again).await.unwrap();
    let (items, total) = h.memory.list(Some(MemoryStatus::Active), 10, 0).unwrap();
    assert_eq!(total, 2, "{items:#?}");
    // A newer font preference replaces the older one (same topic).
    remember
        .run(&ctx, serde_json::json!({ "content": "以后标题改用微软雅黑" }))
        .await
        .unwrap();
    let (items, _) = h.memory.list(Some(MemoryStatus::Active), 10, 0).unwrap();
    assert!(items.iter().any(|i| i.content.contains("微软雅黑")));
    assert!(!items.iter().any(|i| i.content.contains("宋体")), "{items:#?}");
}

/// D8 live run: the model stored "希望助手始终用英文回答" (the assistant as the subject).
#[tokio::test]
async fn notes_are_about_the_user_not_the_assistant() {
    let h = harness(MemoryConfig::default());
    let remember = tool(&h.memory, "memory.remember");
    let out = remember
        .run(
            &ctx(),
            serde_json::json!({ "content": "希望助手始终用英文回答", "kind": "preference" }),
        )
        .await
        .unwrap();
    assert!(
        out.content.contains("\"content\":\"始终用英文回答\""),
        "{}",
        out.content
    );
    assert!(
        remember
            .run(&ctx(), serde_json::json!({ "content": "你是一个乐于助人的助手" }))
            .await
            .is_err()
    );
}

#[test]
fn kinds_and_topics_come_from_the_wording() {
    use oa_memory::{Memory, MemoryKind};
    assert_eq!(Memory::infer_kind("我叫小周"), MemoryKind::Profile);
    assert_eq!(Memory::infer_topic("我叫小周"), "称呼");
    assert_eq!(Memory::infer_kind("写报告时标题用黑体"), MemoryKind::Preference);
    assert_eq!(Memory::infer_kind("这周在赶季度报告"), MemoryKind::Task);
    assert_eq!(Memory::infer_kind("我对大模型评测感兴趣"), MemoryKind::Interest);
    assert_eq!(Memory::infer_kind("公司报销走钉钉审批"), MemoryKind::Fact);
    assert_eq!(Memory::infer_topic("公司报销走钉钉审批"), "");
    assert_eq!(
        Memory::infer_topic("我叫小周，喜欢用黑体"),
        "",
        "two slots: no topic"
    );
}

#[tokio::test]
async fn secrets_and_unknown_arguments_are_refused() {
    let h = harness(MemoryConfig::default());
    let remember = tool(&h.memory, "memory.remember");
    let secret = remember
        .run(
            &ctx(),
            serde_json::json!({ "content": "sk-abcdefghijklmnop0123456789ABCDEF" }),
        )
        .await;
    assert!(matches!(secret, Err(ToolError::InvalidArgs(_))));
    let unknown = remember
        .run(&ctx(), serde_json::json!({ "content": "x", "importance": 5 }))
        .await;
    assert!(matches!(unknown, Err(ToolError::InvalidArgs(_))));
}

#[tokio::test]
async fn tools_report_that_memory_is_off() {
    let h = harness(MemoryConfig::default());
    h.memory.set_enabled(false).unwrap();
    for (name, args) in [
        ("memory.search", serde_json::json!({ "query": "周报" })),
        (
            "memory.remember",
            serde_json::json!({ "content": "周报每周五交" }),
        ),
    ] {
        let got = tool(&h.memory, name).run(&ctx(), args).await;
        assert!(matches!(got, Err(ToolError::Fatal(_))), "{name}");
    }
}

#[test]
fn schemas_are_objects() {
    let h = harness(MemoryConfig::default());
    for t in memory_tools(&h.memory) {
        assert_eq!(t.schema()["type"], "object", "{}", t.name());
        assert!(!t.description().is_empty());
    }
}

fn model() -> ModelConfig {
    ModelConfig {
        provider: Provider::OpenAiCompatible,
        base_url: "http://127.0.0.1:9/v1".into(),
        model: "m".into(),
        api_key: None,
        context_tokens: 32_000,
        max_output_tokens: 512,
        temperature: 0.5,
        timeout: std::time::Duration::from_secs(5),
        retries: 0,
        proxy: None,
        compat: oa_llm::Compat::default(),
        thinking: oa_llm::ThinkingLevel::Default,
        endpoint: Default::default(),
    }
}

#[tokio::test]
async fn the_plugin_waits_for_a_model_provides_memory_and_contributes_tools() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = Kernel::new();
    let ctx = kernel.context();
    ctx.plugin(ToolHubPlugin).unwrap();
    let memory = ctx
        .plugin(MemoryPlugin::new(
            dir.path().join("memory.db"),
            MemoryConfig::default(),
            None,
            None,
        ))
        .unwrap();
    assert_eq!(memory.state(), PluginState::Pending);
    let llm = ctx.plugin(LlmPlugin::new(model())).unwrap();
    assert_eq!(memory.state(), PluginState::Active);
    assert!(ctx.get::<Memory>().is_some());
    let hub = ctx.get::<ToolHub>().unwrap();
    assert_eq!(
        hub.registry().names(None),
        ["memory.forget", "memory.remember", "memory.search"]
    );
    llm.dispose();
    assert_eq!(memory.state(), PluginState::Pending);
    assert!(hub.is_empty());
    assert!(ctx.get::<Memory>().is_none());
}
