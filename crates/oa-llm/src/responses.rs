//! OpenAI Responses API provider (`POST {base_url}/responses`).
//!
//! Wire format: SSE where every payload carries a `type` field mirroring the
//! `event:` name (we trust `data.type`). Text arrives as
//! `response.output_text.delta`, chain-of-thought as
//! `response.reasoning_summary_text.delta` / `response.reasoning_text.delta`,
//! and tool calls as an `output_item.added` announcement followed by
//! `response.function_call_arguments.delta` fragments keyed by `item_id`.
//! The neutral [`ChatDelta`] indices are therefore assigned by a monotonic
//! counter kept in the stateful SSE handler closure (hence `FnMut`), and the
//! `item_id` -> index mapping lets the argument fragments find their call.

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::LlmError;
use crate::chat_types::{
    ChatDelta, ChatMessage, ChatModel, ChatRequest, ContentPart, DeltaStream, ModelConfig, StopReason, Usage,
    base64_encode,
};
use crate::compat::{ThinkingLevel, ThinkingWire, apply_thinking};
use crate::http;
use crate::sse::SseEvent;

/// Client for the OpenAI Responses API.
pub struct ResponsesModel {
    cfg: ModelConfig,
    url: String,
}

impl ResponsesModel {
    /// Build from a config; validates the base url.
    pub fn new(cfg: ModelConfig) -> Result<Self, LlmError> {
        let url = format!("{}/responses", base(&cfg)?);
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
        let headers: Vec<(&'static str, String)> = auth_headers(&self.cfg);
        let cfg = self.cfg.clone();
        let url = self.url.clone();
        Box::pin(http::stream_deltas(
            cfg,
            url,
            headers,
            body,
            cancel,
            make_handler(),
        ))
    }
}

impl ChatModel for std::sync::Arc<ResponsesModel> {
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
    if b.is_empty() || b.bytes().all(|c| c.is_ascii_whitespace()) {
        return Err(LlmError::Protocol("empty base_url".to_string()));
    }
    Ok(b.to_string())
}

/// Bearer auth header (omitted when no key is set).
pub(crate) fn auth_headers(cfg: &ModelConfig) -> Vec<(&'static str, String)> {
    match cfg.api_key.as_deref().filter(|k| !k.is_empty()) {
        Some(k) => vec![("authorization", format!("Bearer {k}"))],
        None => Vec::new(),
    }
}

/// Serialize the neutral request into a Responses API body.
pub(crate) fn build_request(cfg: &ModelConfig, req: &ChatRequest) -> Value {
    let mut instructions: Vec<String> = Vec::new();
    let mut input: Vec<Value> = Vec::new();

    for m in &req.messages {
        match m {
            // System prompts live at the top level, never inside `input`.
            ChatMessage::System(s) => instructions.push(s.clone()),
            ChatMessage::User(parts) => {
                let content: Vec<Value> = parts
                    .iter()
                    .map(|p| match p {
                        ContentPart::Text(t) => json!({"type": "input_text", "text": t}),
                        ContentPart::ImagePng(b) => json!({
                            "type": "input_image",
                            "image_url": format!("data:image/png;base64,{}", base64_encode(b))
                        }),
                    })
                    .collect();
                input.push(json!({"role": "user", "content": content}));
            }
            ChatMessage::Assistant { text, tool_calls } => {
                if !text.is_empty() {
                    input.push(json!({
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": text}]
                    }));
                }
                for c in tool_calls {
                    // `arguments` goes on the wire verbatim (raw JSON text).
                    input.push(json!({
                        "type": "function_call",
                        "call_id": c.id,
                        "name": c.name,
                        "arguments": c.arguments
                    }));
                }
            }
            ChatMessage::Tool { call_id, content } => input.push(json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": content
            })),
        }
    }

    let mut body = json!({
        "model": cfg.model,
        "stream": true,
        "store": false,
        "input": input,
        "max_output_tokens": req.max_tokens.unwrap_or(cfg.max_output_tokens),
    });
    if !instructions.is_empty() {
        body["instructions"] = json!(instructions.join("\n\n"));
    }
    // Reasoning models reject `temperature`; only dialects that explicitly
    // send nothing elsewhere may carry it, and only when the request asked.
    if cfg.compat.thinking_wire == ThinkingWire::None {
        if let Some(t) = req.temperature {
            body["temperature"] = json!(t);
        }
    }
    if !req.tools.is_empty() {
        // Responses function definitions are flat (no nested `function`).
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                    "strict": false,
                })
            })
            .collect();
        body["tools"] = json!(tools);
    }
    // Reasoning effort: `Default` sends nothing; the wire helper gets the
    // canonical level->effort mapping (no model metadata available here).
    if !matches!(cfg.thinking, ThinkingLevel::Default) {
        apply_thinking(&mut body, ThinkingWire::ResponsesReasoning, cfg.thinking, None);
    }
    body
}

/// Build the stateful SSE handler. Responses items are keyed by `item_id`
/// (or `output_index`) on the wire, so the handler keeps a monotonic index
/// counter plus the item -> index mapping and remembers whether any function
/// call appeared (to pick `Done(ToolCalls)` vs `Done(EndTurn)`).
fn make_handler() -> impl FnMut(&SseEvent) -> Result<Vec<ChatDelta>, LlmError> + Send + 'static {
    let mut next_index: u32 = 0;
    let mut saw_call = false;
    // Known function calls in arrival order, with all their wire keys.
    let mut calls: Vec<CallSlot> = Vec::new();
    move |ev: &SseEvent| -> Result<Vec<ChatDelta>, LlmError> {
        let v: Value =
            serde_json::from_str(&ev.data).map_err(|e| LlmError::Protocol(format!("bad sse json: {e}")))?;
        // `data.type` is authoritative; the `event:` name mirrors it.
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
        let mut out = Vec::new();
        match kind {
            "response.output_text.delta" => {
                if let Some(t) = v.get("delta").and_then(Value::as_str) {
                    if !t.is_empty() {
                        out.push(ChatDelta::Text(t.to_string()));
                    }
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(r) = v.get("delta").and_then(Value::as_str) {
                    if !r.is_empty() {
                        out.push(ChatDelta::Reasoning(r.to_string()));
                    }
                }
            }
            "response.output_item.added" => {
                if let Some(item) = v.get("item").filter(|i| !i.is_null()) {
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        let index = next_index;
                        next_index += 1;
                        saw_call = true;
                        calls.push(CallSlot {
                            index,
                            item_id: item
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string),
                            output_index: v.get("output_index").and_then(Value::as_u64),
                            saw_delta: false,
                        });
                        out.push(ChatDelta::ToolCallStart {
                            index,
                            id: item
                                .get("call_id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            name: item.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                        });
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let id = v.get("item_id").and_then(Value::as_str).unwrap_or("");
                if let Some(pos) = find_call(&calls, id, v.get("output_index")) {
                    let index = calls[pos].index;
                    let frag = v.get("delta").and_then(Value::as_str).unwrap_or("").to_string();
                    if !frag.is_empty() {
                        calls[pos].saw_delta = true;
                        out.push(ChatDelta::ToolCallArgs {
                            index,
                            fragment: frag,
                        });
                    }
                }
            }
            "response.function_call_arguments.done" => {
                // Deltas already accumulated; only back-fill when none arrived.
                let id = v.get("item_id").and_then(Value::as_str).unwrap_or("");
                if let Some(pos) = find_call(&calls, id, v.get("output_index")) {
                    if !calls[pos].saw_delta {
                        if let Some(args) = v.get("arguments").and_then(Value::as_str) {
                            if !args.is_empty() {
                                let index = calls[pos].index;
                                calls[pos].saw_delta = true;
                                out.push(ChatDelta::ToolCallArgs {
                                    index,
                                    fragment: args.to_string(),
                                });
                            }
                        }
                    }
                }
            }
            "response.completed" => {
                if let Some(u) = v.get("response").and_then(|r| r.get("usage")) {
                    let p = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
                    let c = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
                    out.push(ChatDelta::Usage(Usage {
                        prompt_tokens: p,
                        completion_tokens: c,
                    }));
                }
                out.push(ChatDelta::Done(if saw_call {
                    StopReason::ToolCalls
                } else {
                    StopReason::EndTurn
                }));
            }
            "response.incomplete" => {
                let reason = v
                    .get("response")
                    .and_then(|r| r.get("incomplete_details"))
                    .and_then(|d| d.get("reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                out.push(ChatDelta::Done(if reason == "max_output_tokens" {
                    StopReason::MaxTokens
                } else {
                    StopReason::Other(reason)
                }));
            }
            "response.failed" | "error" => {
                let msg = v
                    .get("response")
                    .and_then(|r| r.get("error"))
                    .or_else(|| v.get("error"))
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("response failed")
                    .to_string();
                return Err(LlmError::Protocol(msg));
            }
            // response.created / response.in_progress / content_part.* …
            _ => {}
        }
        Ok(out)
    }
}

/// Remembered state for one streaming function-call item: the stream index
/// and every wire key that may refer to it (`item_id` and/or
/// `output_index`, since either may be absent on a delta event).
struct CallSlot {
    index: u32,
    item_id: Option<String>,
    output_index: Option<u64>,
    saw_delta: bool,
}

impl CallSlot {
    /// Whether `id` / `output_index` (from one delta event) name this call.
    fn matches(&self, id: &str, output_index: Option<&Value>) -> bool {
        if !id.is_empty() {
            return self.item_id.as_deref() == Some(id);
        }
        match (self.output_index, output_index.and_then(Value::as_u64)) {
            (Some(stored), Some(given)) => stored == given,
            _ => false,
        }
    }
}

/// Resolve a (item_id, output_index) pair to the stream index of a known
/// function call; prefers the `item_id` mapping and falls back to the
/// `output_index` mapping (either field may be missing on the wire).
fn find_call(calls: &[CallSlot], id: &str, output_index: Option<&Value>) -> Option<usize> {
    calls.iter().position(|c| c.matches(id, output_index))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_types::{Provider, ToolCall, ToolSpec};
    use crate::compat::{Compat, MaxTokensField};

    fn cfg() -> ModelConfig {
        ModelConfig {
            provider: Provider::OpenAiResponses,
            base_url: "https://api.openai.com/v1/".to_string(),
            model: "gpt-6".to_string(),
            api_key: Some("sk-test".into()),
            context_tokens: 200000,
            max_output_tokens: 1024,
            temperature: 0.7,
            timeout: std::time::Duration::from_secs(120),
            retries: 2,
            proxy: None,
            compat: Compat::for_provider("openai"),
            thinking: ThinkingLevel::Default,
            endpoint: Default::default(),
        }
    }

    fn user_req(text: &str) -> ChatRequest {
        ChatRequest {
            messages: vec![ChatMessage::User(vec![ContentPart::Text(text.into())])],
            tools: vec![],
            temperature: None,
            max_tokens: None,
        }
    }

    fn ev(data: &str) -> SseEvent {
        SseEvent {
            event: String::new(),
            data: data.to_string(),
        }
    }

    // ---- request building -------------------------------------------------

    #[test]
    fn url_and_new_reject_empty_base() {
        let m = ResponsesModel::new(cfg()).expect("model");
        assert_eq!(m.url, "https://api.openai.com/v1/responses");
        let mut c = cfg();
        c.base_url = "   ".to_string();
        assert!(matches!(ResponsesModel::new(c), Err(LlmError::Protocol(_))));
    }

    #[test]
    fn auth_header_bearer_only_with_key() {
        let h = auth_headers(&cfg());
        assert_eq!(h, vec![("authorization", "Bearer sk-test".to_string())]);
        let mut c = cfg();
        c.api_key = None;
        assert!(auth_headers(&c).is_empty());
        c.api_key = Some(String::new());
        assert!(auth_headers(&c).is_empty());
    }

    #[test]
    fn base_envelope_fields() {
        let body = build_request(&cfg(), &user_req("hi"));
        assert_eq!(body["model"], "gpt-6");
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["max_output_tokens"], 1024);
    }

    #[test]
    fn system_messages_merge_into_instructions_not_input() {
        let req = ChatRequest {
            messages: vec![
                ChatMessage::System("be nice".into()),
                ChatMessage::System("be terse".into()),
                ChatMessage::User(vec![ContentPart::Text("hi".into())]),
            ],
            tools: vec![],
            temperature: None,
            max_tokens: None,
        };
        let body = build_request(&cfg(), &req);
        assert_eq!(body["instructions"], "be nice\n\nbe terse");
        let input = body["input"].as_array().expect("array");
        assert_eq!(input.len(), 1);
        assert_eq!(input[0]["role"], "user");
        // No system role anywhere in input.
        assert!(
            input
                .iter()
                .all(|i| i.get("role").and_then(Value::as_str) != Some("system"))
        );
    }

    #[test]
    fn user_text_and_image_parts() {
        let req = ChatRequest {
            messages: vec![ChatMessage::User(vec![
                ContentPart::Text("look".into()),
                ContentPart::ImagePng(vec![0x89, b'P', b'N', b'G']),
            ])],
            tools: vec![],
            temperature: None,
            max_tokens: None,
        };
        let body = build_request(&cfg(), &req);
        assert_eq!(body["input"][0]["role"], "user");
        assert_eq!(body["input"][0]["content"][0]["type"], "input_text");
        assert_eq!(body["input"][0]["content"][0]["text"], "look");
        assert_eq!(body["input"][0]["content"][1]["type"], "input_image");
        assert_eq!(
            body["input"][0]["content"][1]["image_url"],
            "data:image/png;base64,iVBORw=="
        );
    }

    #[test]
    fn assistant_text_and_function_call_items_verbatim_arguments() {
        let req = ChatRequest {
            messages: vec![
                ChatMessage::Assistant {
                    text: "let me check".into(),
                    tool_calls: vec![
                        ToolCall {
                            id: "call_1".into(),
                            name: "word.read".into(),
                            arguments: "{\"n\":1}".into(),
                        },
                        // Broken JSON stays verbatim on the wire.
                        ToolCall {
                            id: "call_2".into(),
                            name: "f".into(),
                            arguments: "not json".into(),
                        },
                    ],
                },
                ChatMessage::User(vec![ContentPart::Text("next".into())]),
            ],
            tools: vec![],
            temperature: None,
            max_tokens: None,
        };
        let body = build_request(&cfg(), &req);
        let input = body["input"].as_array().expect("array");
        assert_eq!(input.len(), 4);
        assert_eq!(input[0]["role"], "assistant");
        assert_eq!(input[0]["content"][0]["type"], "output_text");
        assert_eq!(input[0]["content"][0]["text"], "let me check");
        assert_eq!(input[1]["type"], "function_call");
        assert_eq!(input[1]["call_id"], "call_1");
        assert_eq!(input[1]["name"], "word.read");
        assert_eq!(input[1]["arguments"], "{\"n\":1}");
        assert_eq!(input[2]["call_id"], "call_2");
        assert_eq!(input[2]["arguments"], "not json");
        assert_eq!(input[3]["role"], "user");
    }

    #[test]
    fn assistant_without_text_emits_no_output_text_item() {
        let req = ChatRequest {
            messages: vec![ChatMessage::Assistant {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "c".into(),
                    name: "f".into(),
                    arguments: "{}".into(),
                }],
            }],
            tools: vec![],
            temperature: None,
            max_tokens: None,
        };
        let body = build_request(&cfg(), &req);
        let input = body["input"].as_array().expect("array");
        assert_eq!(input.len(), 1);
        assert_eq!(input[0]["type"], "function_call");
    }

    #[test]
    fn tool_result_becomes_function_call_output() {
        let req = ChatRequest {
            messages: vec![ChatMessage::Tool {
                call_id: "call_9".into(),
                content: "ok".into(),
            }],
            tools: vec![],
            temperature: None,
            max_tokens: None,
        };
        let body = build_request(&cfg(), &req);
        assert_eq!(body["input"][0]["type"], "function_call_output");
        assert_eq!(body["input"][0]["call_id"], "call_9");
        assert_eq!(body["input"][0]["output"], "ok");
    }

    #[test]
    fn tools_are_flat_with_strict_false() {
        let req = ChatRequest {
            messages: vec![ChatMessage::User(vec![ContentPart::Text("hi".into())])],
            tools: vec![ToolSpec {
                name: "word.read".into(),
                description: "read".into(),
                parameters: json!({"type": "object", "properties": {"n": {"type": "integer"}}}),
            }],
            temperature: None,
            max_tokens: None,
        };
        let body = build_request(&cfg(), &req);
        let tool = &body["tools"][0];
        assert_eq!(tool["type"], "function");
        assert_eq!(tool["name"], "word.read");
        assert_eq!(tool["description"], "read");
        assert_eq!(tool["parameters"]["type"], "object");
        assert_eq!(tool["strict"], false);
        // Flat: no nested `function` object like the chat-completions wire.
        assert!(tool.get("function").is_none());
        assert_eq!(body["tools"].as_array().expect("arr").len(), 1);
    }

    #[test]
    fn no_tools_key_when_empty() {
        let body = build_request(&cfg(), &user_req("hi"));
        assert!(body.get("tools").is_none());
    }

    #[test]
    fn temperature_absent_by_default() {
        // Even though cfg.temperature is 0.7, reasoning models reject it.
        let body = build_request(&cfg(), &user_req("hi"));
        assert!(body.get("temperature").is_none(), "{body}");
        // An explicit request temperature is likewise dropped on the
        // openai dialect (thinking_wire != None).
        let req = ChatRequest {
            messages: vec![ChatMessage::User(vec![ContentPart::Text("hi".into())])],
            tools: vec![],
            temperature: Some(0.9),
            max_tokens: None,
        };
        let body = build_request(&cfg(), &req);
        assert!(body.get("temperature").is_none(), "{body}");
    }

    #[test]
    fn temperature_only_when_wire_sends_nothing_and_req_sets_it() {
        let mut c = cfg();
        c.compat = Compat {
            thinking_wire: ThinkingWire::None,
            max_tokens_field: MaxTokensField::MaxCompletionTokens,
            stream_usage: true,
            think_tags: true,
            direct: false,
        };
        // No request temperature → still absent.
        let body = build_request(&c, &user_req("hi"));
        assert!(body.get("temperature").is_none());
        // Explicit request temperature → sent.
        let req = ChatRequest {
            messages: vec![ChatMessage::User(vec![ContentPart::Text("hi".into())])],
            tools: vec![],
            temperature: Some(0.25),
            max_tokens: None,
        };
        let body = build_request(&c, &req);
        assert_eq!(body["temperature"], json!(0.25f32));
    }

    #[test]
    fn thinking_levels_write_reasoning_effort() {
        let cases = [
            (ThinkingLevel::Off, "none"),
            (ThinkingLevel::Low, "low"),
            (ThinkingLevel::Medium, "medium"),
            (ThinkingLevel::High, "high"),
            (ThinkingLevel::Max, "xhigh"),
        ];
        for (level, effort) in cases {
            let mut c = cfg();
            c.thinking = level;
            let body = build_request(&c, &user_req("hi"));
            assert_eq!(body["reasoning"]["effort"], effort, "level {level:?}");
        }
        // Default never touches the body.
        let body = build_request(&cfg(), &user_req("hi"));
        assert!(body.get("reasoning").is_none());
    }

    #[test]
    fn max_output_tokens_override() {
        let req = ChatRequest {
            messages: vec![ChatMessage::User(vec![ContentPart::Text("hi".into())])],
            tools: vec![],
            temperature: None,
            max_tokens: Some(64),
        };
        let body = build_request(&cfg(), &req);
        assert_eq!(body["max_output_tokens"], 64);
    }

    // ---- stream handling --------------------------------------------------

    #[test]
    fn stream_text_delta() {
        let mut h = make_handler();
        let d = h(&ev(
            r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":0,"delta":"Hel"}"#,
        ))
        .expect("ok");
        assert_eq!(d, vec![ChatDelta::Text("Hel".into())]);
    }

    #[test]
    fn stream_reasoning_summary_and_text_deltas() {
        let mut h = make_handler();
        let d = h(&ev(
            r#"{"type":"response.reasoning_summary_text.delta","item_id":"rs_1","delta":"think "}"#,
        ))
        .expect("ok");
        assert_eq!(d, vec![ChatDelta::Reasoning("think ".into())]);
        let d = h(&ev(
            r#"{"type":"response.reasoning_text.delta","item_id":"rs_1","delta":"hard"}"#,
        ))
        .expect("ok");
        assert_eq!(d, vec![ChatDelta::Reasoning("hard".into())]);
    }

    #[test]
    fn stream_two_interleaved_function_calls_get_ordered_indices() {
        let mut h = make_handler();
        let d = h(&ev(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"fc_a","type":"function_call","call_id":"call_a","name":"a","arguments":""}}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![ChatDelta::ToolCallStart {
                index: 0,
                id: "call_a".into(),
                name: "a".into()
            }]
        );
        let d = h(&ev(
            r#"{"type":"response.output_item.added","output_index":1,"item":{"id":"fc_b","type":"function_call","call_id":"call_b","name":"b","arguments":""}}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![ChatDelta::ToolCallStart {
                index: 1,
                id: "call_b".into(),
                name: "b".into()
            }]
        );
        // Interleaved argument fragments land on the right index.
        let d = h(&ev(
            r#"{"type":"response.function_call_arguments.delta","item_id":"fc_b","output_index":1,"delta":"{\"y\""}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![ChatDelta::ToolCallArgs {
                index: 1,
                fragment: "{\"y\"".into()
            }]
        );
        let d = h(&ev(
            r#"{"type":"response.function_call_arguments.delta","item_id":"fc_a","output_index":0,"delta":"{\"x\":1}"}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![ChatDelta::ToolCallArgs {
                index: 0,
                fragment: "{\"x\":1}".into()
            }]
        );
        let d = h(&ev(
            r#"{"type":"response.function_call_arguments.delta","item_id":"fc_b","output_index":1,"delta":":2}"}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![ChatDelta::ToolCallArgs {
                index: 1,
                fragment: ":2}".into()
            }]
        );
        let d = h(&ev(r#"{"type":"response.completed","response":{}}"#)).expect("ok");
        assert_eq!(d, vec![ChatDelta::Done(StopReason::ToolCalls)]);
    }

    #[test]
    fn arguments_delta_falls_back_to_output_index() {
        let mut h = make_handler();
        h(&ev(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"fc_a","type":"function_call","call_id":"call_a","name":"a"}}"#,
        ))
        .expect("ok");
        // No item_id on the delta: the output_index mapping must resolve it.
        let d = h(&ev(
            r#"{"type":"response.function_call_arguments.delta","output_index":0,"delta":"{}"}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![ChatDelta::ToolCallArgs {
                index: 0,
                fragment: "{}".into()
            }]
        );
    }

    #[test]
    fn arguments_done_without_delta_backfills_full_arguments() {
        let mut h = make_handler();
        h(&ev(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"fc_a","type":"function_call","call_id":"call_a","name":"a","arguments":""}}"#,
        ))
        .expect("ok");
        let d = h(&ev(
            r#"{"type":"response.function_call_arguments.done","item_id":"fc_a","output_index":0,"arguments":"{\"a\":1}"}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![ChatDelta::ToolCallArgs {
                index: 0,
                fragment: "{\"a\":1}".into()
            }]
        );
    }

    #[test]
    fn arguments_done_ignored_when_deltas_arrived() {
        let mut h = make_handler();
        h(&ev(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"fc_a","type":"function_call","call_id":"call_a","name":"a"}}"#,
        ))
        .expect("ok");
        h(&ev(
            r#"{"type":"response.function_call_arguments.delta","item_id":"fc_a","delta":"{\"a\""}"#,
        ))
        .expect("ok");
        let d = h(&ev(
            r#"{"type":"response.function_call_arguments.done","item_id":"fc_a","arguments":"{\"a\":1}"}"#,
        ))
        .expect("ok");
        assert!(d.is_empty(), "duplicate full arguments must be dropped: {d:?}");
    }

    #[test]
    fn completed_with_usage_and_calls_maps_tool_calls() {
        let mut h = make_handler();
        h(&ev(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"fc_a","type":"function_call","call_id":"call_a","name":"a"}}"#,
        ))
        .expect("ok");
        let d = h(&ev(
            r#"{"type":"response.completed","response":{"usage":{"input_tokens":11,"output_tokens":5}}}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![
                ChatDelta::Usage(Usage {
                    prompt_tokens: 11,
                    completion_tokens: 5
                }),
                ChatDelta::Done(StopReason::ToolCalls),
            ]
        );
    }

    #[test]
    fn completed_without_calls_maps_end_turn() {
        let mut h = make_handler();
        let d = h(&ev(
            r#"{"type":"response.completed","response":{"usage":{"input_tokens":2,"output_tokens":3}}}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![
                ChatDelta::Usage(Usage {
                    prompt_tokens: 2,
                    completion_tokens: 3
                }),
                ChatDelta::Done(StopReason::EndTurn),
            ]
        );
    }

    #[test]
    fn incomplete_maps_max_tokens_and_other_reasons() {
        let mut h = make_handler();
        let d = h(&ev(
            r#"{"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}"#,
        ))
        .expect("ok");
        assert_eq!(d, vec![ChatDelta::Done(StopReason::MaxTokens)]);
        let d = h(&ev(
            r#"{"type":"response.incomplete","response":{"incomplete_details":{"reason":"content_filter"}}}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![ChatDelta::Done(StopReason::Other("content_filter".into()))]
        );
    }

    #[test]
    fn failed_and_error_events_are_protocol_errors() {
        let mut h = make_handler();
        let e = h(&ev(
            r#"{"type":"response.failed","response":{"error":{"message":"server boom"}}}"#,
        ))
        .expect_err("should fail");
        assert!(
            matches!(e, LlmError::Protocol(ref m) if m == "server boom"),
            "{e}"
        );
        let e =
            h(&ev(r#"{"type":"error","error":{"message":"stream cancelled"}}"#)).expect_err("should fail");
        assert!(
            matches!(e, LlmError::Protocol(ref m) if m == "stream cancelled"),
            "{e}"
        );
    }

    #[test]
    fn unknown_and_lifecycle_events_ignored() {
        let mut h = make_handler();
        for data in [
            r#"{"type":"response.created","response":{}}"#,
            r#"{"type":"response.in_progress","response":{}}"#,
            r#"{"type":"response.output_item.done","item":{"id":"msg_1","type":"message"}}"#,
            r#"{"type":"response.content_part.added","part":{"type":"output_text","text":"x"}}"#,
            r#"{"type":"response.output_text.done","text":"hello"}"#,
            r#"{"type":"some.future.event"}"#,
        ] {
            let d = h(&ev(data)).expect("ignored ok");
            assert!(d.is_empty(), "{data} produced {d:?}");
        }
    }

    #[test]
    fn bad_json_is_protocol_error() {
        let mut h = make_handler();
        let e = h(&ev("{oops")).expect_err("should fail");
        assert!(matches!(e, LlmError::Protocol(_)));
    }

    #[tokio::test]
    async fn full_stream_aggregates_through_collect() {
        let raw = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_1\",\"delta\":\"The answer\"}\n\n\
                   event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"fc_a\",\"type\":\"function_call\",\"call_id\":\"call_a\",\"name\":\"calc\"}}\n\n\
                   event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_a\",\"delta\":\"{\\\"a\\\"\"}\n\n\
                   event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_a\",\"delta\":\":2}\"}\n\n\
                   event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":7,\"output_tokens\":9}}}\n\n";
        let mut parser = crate::sse::SseParser::new();
        parser.push_str(raw);
        parser.finish();
        let mut h = make_handler();
        let mut deltas: Vec<Result<ChatDelta, LlmError>> = Vec::new();
        while let Some(e) = parser.next_event() {
            match h(&e) {
                Ok(v) => deltas.extend(v.into_iter().map(Ok)),
                Err(err) => deltas.push(Err(err)),
            }
        }
        let stream: DeltaStream = Box::pin(futures_util::stream::iter(deltas));
        let resp = crate::collect(stream, |_| {}).await.expect("collect");
        assert_eq!(resp.text, "The answer");
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].id, "call_a");
        assert_eq!(resp.tool_calls[0].name, "calc");
        assert_eq!(resp.tool_calls[0].arguments, "{\"a\":2}");
        assert_eq!(
            resp.usage,
            Usage {
                prompt_tokens: 7,
                completion_tokens: 9
            }
        );
        assert_eq!(resp.stop, Some(StopReason::ToolCalls));
    }

    #[tokio::test]
    async fn client_dispatches_responses_and_rejects_empty_base() {
        let m = crate::client(cfg()).expect("client");
        assert!(matches!(m, crate::AnyModel::Responses(_)));
        assert_eq!(m.config().model, "gpt-6");
        let bad = ModelConfig {
            base_url: String::new(),
            ..cfg()
        };
        assert!(matches!(crate::client(bad), Err(LlmError::Protocol(_))));
    }
}
