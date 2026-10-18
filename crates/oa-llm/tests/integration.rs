//! Real-endpoint integration test, skipped by default.
//! Run with: `OA_LLM_IT=1 cargo test -p oa-llm --test integration -- --ignored`

use std::time::Duration;

use oa_llm::{
    ChatMessage, ChatModel, ChatRequest, ContentPart, ModelConfig, Provider, ToolSpec, client, collect,
};

#[tokio::test]
#[ignore = "requires the real inference server; set OA_LLM_IT=1"]
async fn real_tool_calling_conversation() {
    if std::env::var("OA_LLM_IT").as_deref() != Ok("1") {
        tracing::info!("OA_LLM_IT != 1; skipping integration test");
        return;
    }
    let cfg = ModelConfig {
        provider: Provider::OpenAiCompatible,
        base_url: std::env::var("OA_LLM_BASE_URL")
            .unwrap_or_else(|_| "http://192.168.10.2:8080/v1".to_string()),
        model: std::env::var("OA_LLM_MODEL").unwrap_or_else(|_| "qwen3.8-flash-next".to_string()),
        api_key: std::env::var("OA_LLM_KEY").ok(),
        context_tokens: 131072,
        max_output_tokens: 512,
        temperature: 0.1,
        timeout: Duration::from_secs(120),
        retries: 1,
        proxy: None,
        compat: oa_llm::Compat::default(),
        thinking: oa_llm::ThinkingLevel::Default,
        endpoint: Default::default(),
    };
    let model = client(cfg).expect("client");
    let req = ChatRequest {
        messages: vec![
            ChatMessage::System(
                "You are a test assistant. Always answer by calling the echo tool.".to_string(),
            ),
            ChatMessage::User(vec![ContentPart::Text("Call the echo tool with hi.".to_string())]),
        ],
        tools: vec![ToolSpec {
            name: "echo".to_string(),
            description: "Echo the given message back.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": { "message": { "type": "string" } },
                "required": ["message"],
            }),
        }],
        temperature: Some(0.0),
        max_tokens: Some(128),
    };
    let stream = model
        .stream(req, tokio_util::sync::CancellationToken::new())
        .await
        .expect("stream");
    let resp = collect(stream, |d| tracing::debug!("delta: {d:?}"))
        .await
        .expect("collect");
    assert!(
        !resp.text.is_empty() || !resp.tool_calls.is_empty(),
        "empty response"
    );
    assert!(resp.usage.prompt_tokens > 0, "no usage reported");
}
