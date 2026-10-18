//! Anthropic Messages provider (`POST {base_url}/messages`).
//!
//! Streaming events: `message_start`, `content_block_start` (text or
//! tool_use), `content_block_delta` (`text_delta`, `input_json_delta`,
//! `thinking_delta`), `message_delta` (stop_reason + usage), `message_stop`.

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::LlmError;
use crate::chat_types::{
    ChatDelta, ChatMessage, ChatModel, ChatRequest, ContentPart, DeltaStream, ModelConfig, Usage,
};
use crate::http;
use crate::sse::SseEvent;
use crate::{base64_encode, map_anthropic_stop};

const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Client for the Anthropic Messages API.
pub struct AnthropicModel {
    cfg: ModelConfig,
    url: String,
}

impl AnthropicModel {
    /// Build from a config; validates the base url.
    pub fn new(cfg: ModelConfig) -> Result<Self, LlmError> {
        let url = format!("{}/messages", base(&cfg)?);
        Ok(Self { cfg, url })
    }

    /// Boxed stream entry used by `AnyModel` to unify future types.
    pub(crate) fn stream_boxed(
        self: &std::sync::Arc<Self>,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<DeltaStream, LlmError>> + Send + 'static>>
    {
        let body = build_request(&self.cfg, &req);
        let mut headers = vec![
            ("x-api-key", self.cfg.api_key.clone().unwrap_or_default()),
            ("anthropic-version", ANTHROPIC_VERSION.to_string()),
        ];
        if self.cfg.api_key.as_deref().unwrap_or("").is_empty() {
            headers.retain(|(k, _)| *k != "x-api-key");
        }
        let cfg = self.cfg.clone();
        let url = self.url.clone();
        Box::pin(http::stream_deltas(cfg, url, headers, body, cancel, handle_event))
    }
}

impl ChatModel for std::sync::Arc<AnthropicModel> {
    fn config(&self) -> &ModelConfig {
        &self.cfg
    }

    fn stream(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> impl std::future::Future<Output = Result<DeltaStream, LlmError>> + Send {
        self.stream_boxed(req, cancel)
    }
}

fn base(cfg: &ModelConfig) -> Result<String, LlmError> {
    let b = cfg.base_url.trim_end_matches('/');
    if b.is_empty() {
        return Err(LlmError::Protocol("empty base_url".to_string()));
    }
    Ok(b.to_string())
}

/// Serialize the neutral request into the Anthropic messages body.
pub(crate) fn build_request(cfg: &ModelConfig, req: &ChatRequest) -> Value {
    let mut system: Vec<String> = Vec::new();
    let mut messages: Vec<Value> = Vec::new();

    for m in &req.messages {
        match m {
            ChatMessage::System(s) => system.push(s.clone()),
            ChatMessage::User(parts) => {
                let content: Vec<Value> = parts
                    .iter()
                    .map(|p| match p {
                        ContentPart::Text(t) => json!({"type": "text", "text": t}),
                        ContentPart::ImagePng(b) => json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": "image/png",
                                "data": base64_encode(b),
                            }
                        }),
                    })
                    .collect();
                messages.push(json!({"role": "user", "content": content}));
            }
            ChatMessage::Assistant { text, tool_calls } => {
                let mut content: Vec<Value> = Vec::new();
                if !text.is_empty() {
                    content.push(json!({"type": "text", "text": text}));
                }
                for c in tool_calls {
                    // Anthropic wants parsed input; fall back to empty object
                    // when the model produced broken JSON.
                    let input: Value = serde_json::from_str(&c.arguments).unwrap_or_else(|_| json!({}));
                    content.push(json!({
                        "type": "tool_use", "id": c.id, "name": c.name, "input": input
                    }));
                }
                messages.push(json!({"role": "assistant", "content": content}));
            }
            ChatMessage::Tool { call_id, content } => messages.push(json!({
                "role": "user",
                "content": [{ "type": "tool_result", "tool_use_id": call_id, "content": content }]
            })),
        }
    }

    let mut body = json!({
        "model": cfg.model,
        "messages": messages,
        "stream": true,
        "max_tokens": req.max_tokens.unwrap_or(cfg.max_output_tokens),
    });
    if !system.is_empty() {
        body["system"] = json!(system.join("\n\n"));
    }
    let temp = req.temperature.unwrap_or(cfg.temperature);
    body["temperature"] = json!(temp);
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();
        body["tools"] = json!(tools);
    }
    body
}

/// Map one SSE event into zero or more deltas.
pub(crate) fn handle_event(ev: &SseEvent) -> Result<Vec<ChatDelta>, LlmError> {
    let v: Value =
        serde_json::from_str(&ev.data).map_err(|e| LlmError::Protocol(format!("bad sse json: {e}")))?;
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
    let mut out = Vec::new();

    match kind {
        "content_block_start" => {
            let index = v.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
            let block = v.get("content_block").cloned().unwrap_or(Value::Null);
            if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                let id = block.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                out.push(ChatDelta::ToolCallStart { index, id, name });
            }
        }
        "content_block_delta" => {
            let index = v.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
            let delta = v.get("delta").cloned().unwrap_or(Value::Null);
            match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                "text_delta" => {
                    if let Some(t) = delta.get("text").and_then(Value::as_str) {
                        if !t.is_empty() {
                            out.push(ChatDelta::Text(t.to_string()));
                        }
                    }
                }
                "input_json_delta" => {
                    if let Some(t) = delta.get("partial_json").and_then(Value::as_str) {
                        if !t.is_empty() {
                            out.push(ChatDelta::ToolCallArgs {
                                index,
                                fragment: t.to_string(),
                            });
                        }
                    }
                }
                "thinking_delta" => {
                    if let Some(t) = delta.get("thinking").and_then(Value::as_str) {
                        if !t.is_empty() {
                            out.push(ChatDelta::Reasoning(t.to_string()));
                        }
                    }
                }
                // signature_delta and unknown delta kinds are ignored.
                _ => {}
            }
        }
        "message_delta" => {
            let delta = v.get("delta").cloned().unwrap_or(Value::Null);
            if let Some(sr) = delta.get("stop_reason").and_then(Value::as_str) {
                // usage may ride along on the same event.
                if let Some(usage) = v.get("usage").filter(|u| !u.is_null()) {
                    let i = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
                    let o = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
                    out.push(ChatDelta::Usage(Usage {
                        prompt_tokens: i,
                        completion_tokens: o,
                    }));
                }
                out.push(ChatDelta::Done(map_anthropic_stop(sr)));
            }
        }
        "message_start" => {
            if let Some(usage) = v
                .get("message")
                .and_then(|m| m.get("usage"))
                .filter(|u| !u.is_null())
            {
                let i = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
                let o = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
                if i > 0 || o > 0 {
                    out.push(ChatDelta::Usage(Usage {
                        prompt_tokens: i,
                        completion_tokens: o,
                    }));
                }
            }
        }
        "error" => {
            let msg = v
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown provider error");
            return Err(LlmError::Protocol(format!("anthropic stream error: {msg}")));
        }
        // ping / message_stop / content_block_stop: nothing to emit.
        _ => {}
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_types::{Provider, StopReason, ToolCall, ToolSpec, Usage};

    fn cfg() -> ModelConfig {
        ModelConfig {
            provider: Provider::Anthropic,
            base_url: "https://api.anthropic.com/v1".to_string(),
            model: "claude-test".to_string(),
            api_key: Some("sk-ant-test".into()),
            context_tokens: 200000,
            max_output_tokens: 512,
            temperature: 0.5,
            timeout: std::time::Duration::from_secs(60),
            retries: 1,
            proxy: None,
            compat: crate::compat::Compat::default(),
            thinking: crate::compat::ThinkingLevel::Default,
            endpoint: Default::default(),
        }
    }

    fn ev(event: &str, data: &str) -> SseEvent {
        SseEvent {
            event: event.to_string(),
            data: data.to_string(),
        }
    }

    #[test]
    fn request_body_system_tools_and_image() {
        let req = ChatRequest {
            messages: vec![
                ChatMessage::System("rules".into()),
                ChatMessage::User(vec![
                    ContentPart::Text("hi".into()),
                    ContentPart::ImagePng(vec![1, 2, 3]),
                ]),
                ChatMessage::Assistant {
                    text: "sure".into(),
                    tool_calls: vec![ToolCall {
                        id: "tu_1".into(),
                        name: "word.read".into(),
                        arguments: "{\"n\":1}".into(),
                    }],
                },
                ChatMessage::Tool {
                    call_id: "tu_1".into(),
                    content: "result".into(),
                },
            ],
            tools: vec![ToolSpec {
                name: "word.read".into(),
                description: "read".into(),
                parameters: json!({"type": "object"}),
            }],
            temperature: None,
            max_tokens: None,
        };
        let body = build_request(&cfg(), &req);
        assert_eq!(body["model"], "claude-test");
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_tokens"], 512);
        assert_eq!(body["system"], "rules");
        let msgs = body["messages"].as_array().expect("array");
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"][0]["type"], "text");
        assert_eq!(msgs[0]["content"][1]["source"]["media_type"], "image/png");
        assert_eq!(msgs[0]["content"][1]["source"]["data"], "AQID");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["content"][1]["type"], "tool_use");
        assert_eq!(msgs[1]["content"][1]["input"]["n"], 1);
        assert_eq!(msgs[2]["content"][0]["type"], "tool_result");
        assert_eq!(msgs[2]["content"][0]["tool_use_id"], "tu_1");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
    }

    #[test]
    fn text_delta() {
        let d = handle_event(&ev(
            "content_block_delta",
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}"#,
        ))
        .expect("ok");
        assert_eq!(d, vec![ChatDelta::Text("Hel".into())]);
    }

    #[test]
    fn thinking_delta_maps_to_reasoning() {
        let d = handle_event(&ev(
            "content_block_delta",
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}"#,
        ))
        .expect("ok");
        assert_eq!(d, vec![ChatDelta::Reasoning("hm".into())]);
    }

    #[test]
    fn tool_use_start_and_input_json_aggregation() {
        let d1 = handle_event(&ev(
            "content_block_start",
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu_9","name":"excel.write_range","input":{}}}"#,
        ))
        .expect("ok");
        assert_eq!(
            d1,
            vec![ChatDelta::ToolCallStart {
                index: 1,
                id: "tu_9".into(),
                name: "excel.write_range".into()
            }]
        );
        let d2 = handle_event(&ev(
            "content_block_delta",
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"range\":\"A1\"}"}}"#,
        ))
        .expect("ok");
        assert_eq!(
            d2,
            vec![ChatDelta::ToolCallArgs {
                index: 1,
                fragment: "{\"range\":\"A1\"}".into()
            }]
        );
    }

    #[test]
    fn message_delta_stop_and_usage() {
        let d = handle_event(&ev(
            "message_delta",
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":21}}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![
                ChatDelta::Usage(Usage {
                    prompt_tokens: 0,
                    completion_tokens: 21
                }),
                ChatDelta::Done(StopReason::ToolCalls)
            ]
        );
    }

    #[test]
    fn message_start_usage() {
        let d = handle_event(&ev(
            "message_start",
            r#"{"type":"message_start","message":{"usage":{"input_tokens":7,"output_tokens":0}}}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![ChatDelta::Usage(Usage {
                prompt_tokens: 7,
                completion_tokens: 0
            })]
        );
    }

    #[test]
    fn stop_reason_end_turn() {
        let d = handle_event(&ev(
            "message_delta",
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
        ))
        .expect("ok");
        assert_eq!(d, vec![ChatDelta::Done(StopReason::EndTurn)]);
    }

    #[test]
    fn ping_ignored_and_error_event_fails() {
        assert!(
            handle_event(&ev("ping", r#"{"type":"ping"}"#))
                .expect("ok")
                .is_empty()
        );
        let e = handle_event(&ev(
            "error",
            r#"{"type":"error","error":{"type":"overloaded","message":"busy"}}"#,
        ))
        .expect_err("should fail");
        assert!(matches!(e, LlmError::Protocol(_)));
        assert!(!e.to_string().contains("sk-ant"));
    }

    #[tokio::test]
    async fn full_tool_stream_aggregates() {
        let raw = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_1\",\"name\":\"f\",\"input\":{}}}\n\n\
                   event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"x\\\"\"}}\n\n\
                   event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\":7}\"}}\n\n\
                   event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":9}}\n\n\
                   event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let mut parser = crate::sse::SseParser::new();
        parser.push_str(raw);
        let mut deltas: Vec<Result<ChatDelta, LlmError>> = Vec::new();
        while let Some(e) = parser.next_event() {
            for d in handle_event(&e).expect("handle") {
                deltas.push(Ok(d));
            }
        }
        let stream: DeltaStream = Box::pin(futures_util::stream::iter(deltas));
        let resp = crate::collect(stream, |_| {}).await.expect("collect");
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].arguments, "{\"x\":7}");
        assert_eq!(resp.stop, Some(StopReason::ToolCalls));
        assert_eq!(resp.usage.completion_tokens, 9);
    }
}
