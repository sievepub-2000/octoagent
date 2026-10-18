//! OpenAI-compatible `/chat/completions` provider (vLLM, Ollama, DeepSeek,
//! Qwen, OpenRouter, Azure-OpenAI compat mode, ...).
//!
//! Wire format: SSE with `data: {json}` chunks and a final `data: [DONE]`;
//! streaming tool-call fragments are keyed by `index` and normalized into
//! [`ChatDelta::ToolCallStart`] / [`ChatDelta::ToolCallArgs`].

use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::LlmError;
use crate::chat_types::{
    ChatDelta, ChatMessage, ChatModel, ChatRequest, ContentPart, DeltaStream, ModelConfig, Usage,
};
use crate::compat::{MaxTokensField, apply_thinking};
use crate::http;
use crate::sse::SseEvent;
use crate::think::ThinkSplitter;
use crate::{base64_encode, map_openai_finish};

/// Client for any OpenAI-compatible chat-completions endpoint.
pub struct OpenAiModel {
    cfg: ModelConfig,
    url: String,
}

impl OpenAiModel {
    /// Build from a config; validates the base url.
    pub fn new(cfg: ModelConfig) -> Result<Self, LlmError> {
        let url = format!("{}/chat/completions", base(&cfg)?);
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
        let headers = auth_headers(&self.cfg);
        let cfg = self.cfg.clone();
        let url = self.url.clone();
        let think_tags = cfg.compat.think_tags;
        let fut = async move {
            let inner = http::stream_deltas(cfg, url, headers, body, cancel, handle_event).await?;
            if !think_tags {
                return Ok(inner);
            }
            // Some local servers render chain-of-thought as think-tag blocks
            // inside the ordinary `content` text; split them into Reasoning
            // deltas and flush the splitter before the terminal `Done`.
            // Fused: after a stream that ended without `Done`, the splitter's flush is followed by
            // one more poll of it, which an ended `unfold` answers with a panic.
            let stream: DeltaStream = Box::pin(inner.fuse());
            // State: the stream, the splitter, and whether it was flushed. It is flushed before
            // `Done`, or at the end of a stream that stopped without one (dropped connection),
            // so text held back while looking for a tag is never lost.
            let splitter = futures_util::stream::unfold(
                (stream, ThinkSplitter::new(), false),
                |(mut stream, mut sp, mut flushed): (DeltaStream, ThinkSplitter, bool)| async move {
                    loop {
                        let Some(d) = stream.next().await else {
                            if flushed {
                                return None;
                            }
                            flushed = true;
                            let rest: Vec<Result<ChatDelta, LlmError>> =
                                sp.finish().into_iter().map(Ok).collect();
                            return Some((futures_util::stream::iter(rest), (stream, sp, flushed)));
                        };
                        let out: Vec<Result<ChatDelta, LlmError>> = match d {
                            Ok(ChatDelta::Text(t)) => {
                                let v = sp.push(&t);
                                if v.is_empty() {
                                    continue;
                                }
                                v.into_iter().map(Ok).collect()
                            }
                            Ok(ChatDelta::Done(s)) => {
                                flushed = true;
                                let mut v: Vec<Result<ChatDelta, LlmError>> =
                                    sp.finish().into_iter().map(Ok).collect();
                                v.push(Ok(ChatDelta::Done(s)));
                                v
                            }
                            Ok(other) => vec![Ok(other)],
                            Err(e) => vec![Err(e)],
                        };
                        return Some((futures_util::stream::iter(out), (stream, sp, flushed)));
                    }
                },
            );
            Ok(Box::pin(splitter.flatten()) as DeltaStream)
        };
        Box::pin(fut)
    }
}

impl ChatModel for std::sync::Arc<OpenAiModel> {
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

fn auth_headers(cfg: &ModelConfig) -> Vec<(&'static str, String)> {
    match &cfg.api_key {
        Some(k) if !k.is_empty() => vec![("authorization", format!("Bearer {k}"))],
        _ => Vec::new(),
    }
}

/// Serialize the neutral request into the OpenAI chat-completions body.
pub(crate) fn build_request(cfg: &ModelConfig, req: &ChatRequest) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    // Tool results must follow the assistant tool_calls message; we keep the
    // transcript order as given (the agent builds it correctly).
    for m in &req.messages {
        match m {
            ChatMessage::System(s) => messages.push(json!({"role": "system", "content": s})),
            ChatMessage::User(parts) => {
                let content: Vec<Value> = parts
                    .iter()
                    .map(|p| match p {
                        ContentPart::Text(t) => json!({"type": "text", "text": t}),
                        ContentPart::ImagePng(b) => json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:image/png;base64,{}", base64_encode(b)) }
                        }),
                    })
                    .collect();
                messages.push(json!({"role": "user", "content": content}));
            }
            ChatMessage::Assistant { text, tool_calls } => {
                let mut msg = json!({"role": "assistant", "content": text});
                if !tool_calls.is_empty() {
                    let tc: Vec<Value> = tool_calls
                        .iter()
                        .map(|c| {
                            json!({
                                "id": c.id,
                                "type": "function",
                                "function": { "name": c.name, "arguments": c.arguments }
                            })
                        })
                        .collect();
                    msg["tool_calls"] = Value::Array(tc);
                }
                messages.push(msg);
            }
            ChatMessage::Tool { call_id, content } => messages.push(json!({
                "role": "tool", "tool_call_id": call_id, "content": content
            })),
        }
    }

    let mut body = json!({
        "model": cfg.model,
        "messages": messages,
        "stream": true,
    });
    // Some endpoints reject unknown fields, so `stream_options` is only sent
    // when the dialect says it is supported.
    if cfg.compat.stream_usage {
        body["stream_options"] = json!({ "include_usage": true });
    }
    // Field name is a dialect choice (`max_completion_tokens` on the newer
    // OpenAI API, `max_tokens` almost everywhere else).
    let max_field = match cfg.compat.max_tokens_field {
        MaxTokensField::MaxTokens => "max_tokens",
        MaxTokensField::MaxCompletionTokens => "max_completion_tokens",
    };
    body[max_field] = json!(req.max_tokens.unwrap_or(cfg.max_output_tokens));
    let temp = req.temperature.unwrap_or(cfg.temperature);
    body["temperature"] = json!(temp);
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        body["tools"] = json!(tools);
    }
    apply_thinking(&mut body, cfg.compat.thinking_wire, cfg.thinking, None);
    body
}

/// Map one SSE JSON chunk into zero or more deltas.
pub(crate) fn handle_event(ev: &SseEvent) -> Result<Vec<ChatDelta>, LlmError> {
    let v: Value =
        serde_json::from_str(&ev.data).map_err(|e| LlmError::Protocol(format!("bad sse json: {e}")))?;
    let mut out = Vec::new();

    if let Some(usage) = v.get("usage").filter(|u| !u.is_null()) {
        let p = usage.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
        let c = usage
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        out.push(ChatDelta::Usage(Usage {
            prompt_tokens: p,
            completion_tokens: c,
        }));
    }

    let Some(choice) = v.get("choices").and_then(Value::as_array).and_then(|a| a.first()) else {
        return Ok(out);
    };

    if let Some(delta) = choice.get("delta").filter(|d| !d.is_null()) {
        if let Some(t) = delta.get("content").and_then(Value::as_str) {
            if !t.is_empty() {
                out.push(ChatDelta::Text(t.to_string()));
            }
        }
        // Reasoning text arrives as `reasoning_content` (DeepSeek & friends)
        // or as `reasoning` (OpenRouter and some gateways).
        for key in ["reasoning_content", "reasoning"] {
            if let Some(r) = delta.get(key).and_then(Value::as_str) {
                if !r.is_empty() {
                    out.push(ChatDelta::Reasoning(r.to_string()));
                }
            }
        }
        if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
            for tc in tcs {
                let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                let id = tc.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                let name = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !id.is_empty() || !name.is_empty() {
                    out.push(ChatDelta::ToolCallStart { index, id, name });
                }
                if let Some(args) = tc
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                {
                    if !args.is_empty() {
                        out.push(ChatDelta::ToolCallArgs {
                            index,
                            fragment: args.to_string(),
                        });
                    }
                }
            }
        }
    }

    if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
        out.push(ChatDelta::Done(map_openai_finish(fr)));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_types::{Provider, StopReason, ToolCall, ToolSpec, Usage};

    fn cfg() -> ModelConfig {
        ModelConfig {
            provider: Provider::OpenAiCompatible,
            base_url: "http://192.168.10.2:8080/v1".to_string(),
            model: "qwen3.8-flash-next".to_string(),
            api_key: None,
            context_tokens: 131072,
            max_output_tokens: 1024,
            temperature: 0.3,
            timeout: std::time::Duration::from_secs(120),
            retries: 2,
            proxy: None,
            compat: crate::compat::Compat::default(),
            thinking: crate::compat::ThinkingLevel::Default,
            endpoint: Default::default(),
        }
    }

    fn ev(data: &str) -> SseEvent {
        SseEvent {
            event: String::new(),
            data: data.to_string(),
        }
    }

    #[test]
    fn request_body_serialization_with_tools_and_image() {
        let req = ChatRequest {
            messages: vec![
                ChatMessage::System("be nice".into()),
                ChatMessage::User(vec![
                    ContentPart::Text("look".into()),
                    ContentPart::ImagePng(vec![0x89, b'P', b'N', b'G']),
                ]),
                ChatMessage::Assistant {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "c1".into(),
                        name: "word.read".into(),
                        arguments: "{\"n\":1}".into(),
                    }],
                },
                ChatMessage::Tool {
                    call_id: "c1".into(),
                    content: "ok".into(),
                },
            ],
            tools: vec![ToolSpec {
                name: "word.read".into(),
                description: "read".into(),
                parameters: json!({"type": "object"}),
            }],
            temperature: None,
            max_tokens: Some(99),
        };
        let body = build_request(&cfg(), &req);
        assert_eq!(body["model"], "qwen3.8-flash-next");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["max_tokens"], 99);
        let msgs = body["messages"].as_array().expect("array");
        assert_eq!(msgs[0]["role"], "system");
        // user parts
        assert_eq!(msgs[1]["content"][0]["type"], "text");
        assert_eq!(
            msgs[1]["content"][1]["image_url"]["url"],
            "data:image/png;base64,iVBORw=="
        );
        // assistant tool_calls
        assert_eq!(msgs[2]["tool_calls"][0]["id"], "c1");
        assert_eq!(msgs[2]["tool_calls"][0]["function"]["name"], "word.read");
        assert_eq!(msgs[2]["tool_calls"][0]["function"]["arguments"], "{\"n\":1}");
        // tool result
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], "c1");
        // tools
        assert_eq!(body["tools"][0]["function"]["name"], "word.read");
        assert_eq!(body["tools"][0]["function"]["parameters"]["type"], "object");
    }

    #[test]
    fn text_stream_events() {
        let d = handle_event(&ev(
            r#"{"choices":[{"delta":{"content":"Hi"},"finish_reason":null}]}"#,
        ))
        .expect("ok");
        assert_eq!(d, vec![ChatDelta::Text("Hi".into())]);
    }

    #[test]
    fn reasoning_delta() {
        let d = handle_event(&ev(
            r#"{"choices":[{"delta":{"reasoning_content":"hmm"},"finish_reason":null}]}"#,
        ))
        .expect("ok");
        assert_eq!(d, vec![ChatDelta::Reasoning("hmm".into())]);
    }

    #[test]
    fn fragmented_tool_calls_in_order() {
        let d1 = handle_event(&ev(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_9","function":{"name":"excel.read_range","arguments":""}}]},"finish_reason":null}]}"#,
        ))
        .expect("ok");
        assert_eq!(
            d1,
            vec![ChatDelta::ToolCallStart {
                index: 0,
                id: "call_9".into(),
                name: "excel.read_range".into()
            }]
        );
        let d2 = handle_event(&ev(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"sheet\":\"S1\""}}]},"finish_reason":null}]}"#,
        ))
        .expect("ok");
        assert_eq!(
            d2,
            vec![ChatDelta::ToolCallArgs {
                index: 0,
                fragment: "{\"sheet\":\"S1\"".into()
            }]
        );
        let d3 = handle_event(&ev(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"}"}}]},"finish_reason":"tool_calls"}]}"#,
        ))
        .expect("ok");
        assert_eq!(
            d3,
            vec![
                ChatDelta::ToolCallArgs {
                    index: 0,
                    fragment: "}".into()
                },
                ChatDelta::Done(StopReason::ToolCalls)
            ]
        );
    }

    #[test]
    fn usage_and_finish_reason() {
        let d = handle_event(&ev(
            r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![
                ChatDelta::Usage(Usage {
                    prompt_tokens: 10,
                    completion_tokens: 5
                }),
                ChatDelta::Done(StopReason::MaxTokens)
            ]
        );
    }

    #[test]
    fn usage_only_chunk_without_choices() {
        let d = handle_event(&ev(
            r#"{"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":2}}"#,
        ))
        .expect("ok");
        assert_eq!(
            d,
            vec![ChatDelta::Usage(Usage {
                prompt_tokens: 1,
                completion_tokens: 2
            })]
        );
    }

    #[test]
    fn bad_json_is_protocol_error() {
        let e = handle_event(&ev("{oops")).expect_err("should fail");
        assert!(matches!(e, LlmError::Protocol(_)));
    }

    #[tokio::test]
    async fn model_builds_and_reports_config() {
        let m = std::sync::Arc::new(OpenAiModel::new(cfg()).expect("model"));
        assert_eq!(m.config().model, "qwen3.8-flash-next");
    }

    #[test]
    fn max_completion_tokens_dialect() {
        let mut c = cfg();
        c.compat.max_tokens_field = crate::compat::MaxTokensField::MaxCompletionTokens;
        let req = ChatRequest {
            messages: vec![ChatMessage::User(vec![ContentPart::Text("hi".into())])],
            tools: vec![],
            temperature: None,
            max_tokens: Some(77),
        };
        let body = build_request(&c, &req);
        assert_eq!(body["max_completion_tokens"], 77);
        assert!(body.get("max_tokens").is_none(), "max_tokens must not appear");
    }

    #[test]
    fn stream_usage_false_omits_stream_options() {
        let mut c = cfg();
        c.compat.stream_usage = false;
        let req = ChatRequest {
            messages: vec![ChatMessage::User(vec![ContentPart::Text("hi".into())])],
            tools: vec![],
            temperature: None,
            max_tokens: None,
        };
        let body = build_request(&c, &req);
        assert!(body.get("stream_options").is_none());
        // Default dialect still sends it.
        let body = build_request(&cfg(), &req);
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[test]
    fn thinking_dialect_reaches_body() {
        let mut c = cfg();
        c.compat = crate::compat::Compat::for_provider("deepseek");
        c.thinking = crate::compat::ThinkingLevel::High;
        let req = ChatRequest {
            messages: vec![ChatMessage::User(vec![ContentPart::Text("hi".into())])],
            tools: vec![],
            temperature: None,
            max_tokens: None,
        };
        let body = build_request(&c, &req);
        assert_eq!(body["thinking"]["type"], "enabled");
    }

    #[test]
    fn delta_reasoning_alias_recognized() {
        let d = handle_event(&ev(
            r#"{"choices":[{"delta":{"reasoning":"hm"},"finish_reason":null}]}"#,
        ))
        .expect("ok");
        assert_eq!(d, vec![ChatDelta::Reasoning("hm".into())]);
    }

    #[test]
    fn auth_header_present_only_with_key() {
        assert!(auth_headers(&cfg()).is_empty());
        let mut c = cfg();
        c.api_key = Some("sk-test".into());
        let h = auth_headers(&c);
        assert_eq!(h[0].0, "authorization");
        assert_eq!(h[0].1, "Bearer sk-test");
    }

    /// A whole answer in one network packet through the real pump (what the last packet of a
    /// stream often is: the final arguments, `finish_reason`, `usage` and `[DONE]` together).
    async fn one_packet_answer(think_tags: bool) -> Vec<ChatDelta> {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                // The whole request first: closing with unread bytes resets the connection, and
                // Windows then drops what the client had not read yet.
                let mut got = Vec::new();
                let mut buf = [0u8; 16 * 1024];
                loop {
                    let n = s.read(&mut buf).unwrap_or(0);
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).into_owned();
                    let complete = text.split_once("\r\n\r\n").is_some_and(|(head, rest)| {
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(str::trim)
                                    .and_then(|v| v.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        rest.len() >= len
                    });
                    if n == 0 || complete {
                        break;
                    }
                }
                let body = concat!(
                    r#"data: {"choices":[{"delta":{"role":"assistant","content":""}}]}"#,
                    "\n\n",
                    r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"document.edit","arguments":""}}]}}]}"#,
                    "\n\n",
                    r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"a\":1}"}}]}}]}"#,
                    "\n\n",
                    r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":5,"completion_tokens":7}}"#,
                    "\n\n",
                    "data: [DONE]\n\n",
                );
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(reply.as_bytes());
                // The client closes first.
                let _ = s.read(&mut buf);
            }
        });
        let mut c = cfg();
        c.base_url = format!("http://127.0.0.1:{port}/v1");
        c.compat.think_tags = think_tags;
        c.retries = 0;
        let model = std::sync::Arc::new(OpenAiModel::new(c).expect("model"));
        let req = ChatRequest {
            messages: vec![ChatMessage::User(vec![ContentPart::Text("hi".into())])],
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
        };
        let stream = model
            .stream_boxed(req, CancellationToken::new())
            .await
            .expect("stream opens");
        stream.map(|d| d.expect("delta")).collect().await
    }

    /// A server like a local multi-model runtime: `/models` lists what it serves, and every
    /// request it saw is kept (request line plus headers plus body) for the test to check.
    fn recording_server(models: &'static str) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let mut got = Vec::new();
                let mut buf = [0u8; 16 * 1024];
                loop {
                    let n = s.read(&mut buf).unwrap_or(0);
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).into_owned();
                    let complete = text.split_once("\r\n\r\n").is_some_and(|(head, rest)| {
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(str::trim)
                                    .and_then(|v| v.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        rest.len() >= len
                    });
                    if n == 0 || complete {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&got).into_owned();
                log.lock().unwrap_or_else(|e| e.into_inner()).push(text.clone());
                let (kind, body) = if text.starts_with("GET ") {
                    ("application/json", models.to_owned())
                } else {
                    (
                        "text/event-stream",
                        concat!(
                            r#"data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#,
                            "\n\n",
                            "data: [DONE]\n\n"
                        )
                        .to_owned(),
                    )
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(reply.as_bytes());
                let _ = s.read(&mut buf);
            }
        });
        (port, seen)
    }

    #[tokio::test]
    async fn auto_model_and_vendor_endpoint_reach_the_server() {
        let (port, seen) = recording_server(r#"{"data":[{"id":"glm53"},{"id":"qwen38-flash-next"}]}"#);
        let mut c = cfg();
        c.base_url = format!("http://127.0.0.1:{port}/v1");
        c.model = crate::AUTO_MODEL.into();
        c.api_key = Some("sk-local".into());
        c.retries = 0;
        c.endpoint = crate::Endpoint {
            auth_header: "api-key".into(),
            headers: vec![("X-Team".into(), "office".into())],
            query: vec![("api-version".into(), "1".into())],
        };
        let model = std::sync::Arc::new(OpenAiModel::new(c).expect("model"));
        let req = ChatRequest {
            messages: vec![ChatMessage::User(vec![ContentPart::Text("hi".into())])],
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
        };
        let stream = model
            .stream_boxed(req, CancellationToken::new())
            .await
            .expect("stream opens");
        let text: String = stream
            .filter_map(|d| async move {
                match d {
                    Ok(ChatDelta::Text(t)) => Some(t),
                    _ => None,
                }
            })
            .collect()
            .await;
        assert_eq!(text, "ok");
        let seen = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(seen.len(), 2, "{seen:?}");
        let (list, chat) = (seen[0].to_ascii_lowercase(), &seen[1]);
        assert!(list.starts_with("get /v1/models?api-version=1 "), "{list}");
        assert!(list.contains("api-key: sk-local"), "{list}");
        assert!(
            chat.starts_with("POST /v1/chat/completions?api-version=1 "),
            "{chat}"
        );
        let lower = chat.to_ascii_lowercase();
        assert!(lower.contains("api-key: sk-local"), "{chat}");
        assert!(!lower.contains("authorization:"), "{chat}");
        assert!(lower.contains("x-team: office"), "{chat}");
        assert!(
            chat.contains(r#""model":"glm53""#),
            "the first served model: {chat}"
        );
    }

    #[tokio::test]
    async fn every_delta_of_a_one_packet_answer_arrives() {
        for think_tags in [false, true] {
            let deltas = one_packet_answer(think_tags).await;
            assert!(
                deltas.iter().any(
                    |d| matches!(d, ChatDelta::ToolCallArgs { fragment, .. } if fragment == "{\"a\":1}")
                ),
                "think_tags={think_tags}: {deltas:?}"
            );
            assert!(
                deltas
                    .iter()
                    .any(|d| matches!(d, ChatDelta::Usage(u) if u.completion_tokens == 7)),
                "think_tags={think_tags}: {deltas:?}"
            );
            assert_eq!(
                deltas.last(),
                Some(&ChatDelta::Done(StopReason::ToolCalls)),
                "think_tags={think_tags}: {deltas:?}"
            );
        }
    }

    #[tokio::test]
    async fn full_stream_aggregates_to_valid_json() {
        // Simulate the pump end-to-end via sse parser + handle_event + collect.
        let raw = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"f\",\"arguments\":\"\"}}]}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"a\\\"\"}}]}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\":2}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n\
                   data: [DONE]\n\n";
        let mut parser = crate::sse::SseParser::new();
        parser.push_str(raw);
        let mut deltas: Vec<Result<ChatDelta, LlmError>> = Vec::new();
        while let Some(e) = parser.next_event() {
            if e.is_done() {
                break;
            }
            for d in handle_event(&e).expect("handle") {
                deltas.push(Ok(d));
            }
        }
        let stream: DeltaStream = Box::pin(futures_util::stream::iter(deltas));
        let resp = crate::collect(stream, |_| {}).await.expect("collect");
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].id, "c1");
        assert_eq!(resp.tool_calls[0].arguments, "{\"a\":2}");
        let parsed: Value = serde_json::from_str(&resp.tool_calls[0].arguments).expect("valid json");
        assert_eq!(parsed["a"], 2);
        assert_eq!(resp.stop, Some(StopReason::ToolCalls));
    }
}
