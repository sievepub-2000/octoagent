//! OctoAgent model access layer (§11): OpenAI-compatible and Anthropic
//! streaming chat with normalized tool calls.
//!
//! Public surface: [`ChatModel`] + [`collect`] + [`client`] + [`probe`].
//! Providers translate between the neutral [`ChatRequest`] / [`ChatDelta`]
//! types and their wire formats; the transport (retries, timeouts, proxy,
//! cancellation, SSE parsing) lives in `http.rs`.

pub mod anthropic;
pub mod catalog;
pub mod compat;
pub mod discover;
pub mod embeddings;
pub mod gemini;
pub mod openai;
pub mod responses;
pub mod sse;
pub mod vendors;

#[path = "types.rs"]
pub(crate) mod chat_types;
mod error;
pub(crate) mod http;
mod plugin;
pub(crate) mod think;

pub use compat::{Compat, MaxTokensField, ThinkingLevel, ThinkingWire};
pub use error::{LlmError, says_unavailable};
pub use plugin::{LlmPlugin, ModelProfile};

/// Neutral chat types; re-exported at the crate root (definitions in `types.rs`).
pub use chat_types::{
    AUTO_MODEL, ChatDelta, ChatMessage, ChatModel, ChatRequest, ChatResponse, ContentPart, DeltaStream,
    Endpoint, ModelConfig, Provider, StopReason, ToolCall, ToolSpec, Usage,
};
pub(crate) use chat_types::{base64_encode, map_anthropic_stop, map_openai_finish};

use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

/// Drain a stream into a response, calling `on_delta` for each item
/// (used for live UI updates).
pub async fn collect(
    stream: DeltaStream,
    mut on_delta: impl FnMut(&ChatDelta) + Send,
) -> Result<ChatResponse, LlmError> {
    let start = std::time::Instant::now();
    futures_util::pin_mut!(stream);
    let mut resp = ChatResponse::default();
    // Partial tool calls keyed by stream index: (id, name, args).
    let mut partial: Vec<(String, String, String)> = Vec::new();
    let mut first_seen = false;

    while let Some(item) = stream.next().await {
        let delta = item?;
        if !first_seen {
            first_seen = true;
            resp.ttft_ms = Some(start.elapsed().as_millis() as u64);
        }
        on_delta(&delta);
        match delta {
            ChatDelta::Text(t) => resp.text.push_str(&t),
            ChatDelta::Reasoning(t) => resp.reasoning.push_str(&t),
            ChatDelta::ToolCallStart { index, id, name } => {
                if let Some(slot) = tool_slot(&mut partial, index) {
                    if !id.is_empty() {
                        slot.0 = id;
                    }
                    if !name.is_empty() {
                        slot.1 = name;
                    }
                }
            }
            ChatDelta::ToolCallArgs { index, fragment } => {
                if let Some(slot) = tool_slot(&mut partial, index) {
                    slot.2.push_str(&fragment);
                }
            }
            ChatDelta::Usage(u) => resp.usage = u,
            ChatDelta::Done(s) => resp.stop = Some(s),
        }
    }

    resp.tool_calls = finish_tool_calls(partial);
    Ok(resp)
}

/// Most tool calls one model turn may carry. The slot index comes from the provider's JSON:
/// a garbled `"index": 4000000000` must not make the collector allocate that many slots.
pub const MAX_TOOL_CALLS_PER_TURN: usize = 64;

/// `(id, name, arguments)` being assembled from streamed fragments.
pub type PartialToolCall = (String, String, String);

/// The slot for streamed tool call `index`, grown on demand; `None` (the fragment is dropped)
/// past [`MAX_TOOL_CALLS_PER_TURN`].
pub fn tool_slot(partial: &mut Vec<PartialToolCall>, index: u32) -> Option<&mut PartialToolCall> {
    let slot = usize::try_from(index)
        .ok()
        .filter(|s| *s < MAX_TOOL_CALLS_PER_TURN);
    let Some(slot) = slot else {
        tracing::warn!(index, "tool call index out of range; fragment dropped");
        return None;
    };
    if partial.len() <= slot {
        partial.resize(slot + 1, (String::new(), String::new(), String::new()));
    }
    partial.get_mut(slot)
}

/// The assembled calls; slots that never received a name (indices the provider skipped) are
/// left out rather than run as nameless tools.
pub fn finish_tool_calls(partial: Vec<PartialToolCall>) -> Vec<ToolCall> {
    partial
        .into_iter()
        .filter(|(_, name, _)| !name.is_empty())
        .map(|(id, name, arguments)| ToolCall { id, name, arguments })
        .collect()
}

/// Build the right client for a config.
pub fn client(cfg: ModelConfig) -> Result<AnyModel, LlmError> {
    Ok(match cfg.provider {
        Provider::OpenAiCompatible => AnyModel::OpenAi(std::sync::Arc::new(openai::OpenAiModel::new(cfg)?)),
        Provider::Anthropic => AnyModel::Anthropic(std::sync::Arc::new(anthropic::AnthropicModel::new(cfg)?)),
        Provider::Gemini => AnyModel::Gemini(std::sync::Arc::new(gemini::GeminiModel::new(cfg)?)),
        Provider::OpenAiResponses => {
            AnyModel::Responses(std::sync::Arc::new(responses::ResponsesModel::new(cfg)?))
        }
    })
}

/// The concrete client behind [`client`].
pub enum AnyModel {
    /// OpenAI-compatible endpoint.
    OpenAi(std::sync::Arc<openai::OpenAiModel>),
    /// Anthropic Messages endpoint.
    Anthropic(std::sync::Arc<anthropic::AnthropicModel>),
    /// Google Gemini generateContent endpoint.
    Gemini(std::sync::Arc<gemini::GeminiModel>),
    /// OpenAI Responses endpoint.
    Responses(std::sync::Arc<responses::ResponsesModel>),
}

impl ChatModel for AnyModel {
    fn config(&self) -> &ModelConfig {
        match self {
            Self::OpenAi(m) => m.config(),
            Self::Anthropic(m) => m.config(),
            Self::Gemini(m) => m.config(),
            Self::Responses(m) => m.config(),
        }
    }

    fn stream(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> impl std::future::Future<Output = Result<DeltaStream, LlmError>> + Send {
        // Both branches return the same boxed future type, so the match is
        // monomorphic and the returned future stays `Send`.
        match self {
            Self::OpenAi(m) => m.stream_boxed(req, cancel),
            Self::Anthropic(m) => m.stream_boxed(req, cancel),
            Self::Gemini(m) => m.stream_boxed(req, cancel),
            Self::Responses(m) => m.stream_boxed(req, cancel),
        }
    }
}

/// Minimal connectivity probe for the settings page "测试连接": returns
/// latency and whether tools work.
pub async fn probe(model: &AnyModel) -> Result<ProbeResult, LlmError> {
    let start = std::time::Instant::now();
    let models = list_models(model.config()).await.unwrap_or_default();

    // One tiny tool-calling round trip.
    let req = ChatRequest {
        messages: vec![
            ChatMessage::System("You are a connectivity test. Always call the tool.".to_string()),
            ChatMessage::User(vec![ContentPart::Text("Say hello using the tool.".to_string())]),
        ],
        tools: vec![ToolSpec {
            name: "noop".to_string(),
            description: "Do nothing; connectivity test.".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }],
        temperature: Some(0.0),
        max_tokens: Some(64),
    };
    let cancel = CancellationToken::new();
    let tools_ok = match model.stream(req, cancel).await {
        Ok(stream) => match collect(stream, |_| {}).await {
            Ok(resp) => !resp.tool_calls.is_empty() || resp.stop == Some(StopReason::ToolCalls),
            Err(_) => false,
        },
        Err(_) => false,
    };
    Ok(ProbeResult {
        latency_ms: start.elapsed().as_millis() as u64,
        models,
        tools_ok,
    })
}

/// Result of [`probe`].
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeResult {
    /// Total probe latency in milliseconds.
    pub latency_ms: u64,
    /// Model ids reported by the endpoint (empty if unsupported).
    pub models: Vec<String>,
    /// Whether a tool-calling request round-tripped.
    pub tools_ok: bool,
}

/// Whether `model` asks for whatever the server serves ([`AUTO_MODEL`] or nothing).
pub fn is_auto_model(model: &str) -> bool {
    let m = model.trim();
    m.is_empty() || m.eq_ignore_ascii_case(AUTO_MODEL)
}

/// The model an [`AUTO_MODEL`] config talks to: the first one the server lists, remembered per
/// base URL for the rest of the run.
pub(crate) async fn served_model(cfg: &ModelConfig) -> Result<String, LlmError> {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        std::sync::OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    if let Some(m) = seen.lock().unwrap_or_else(|e| e.into_inner()).get(&cfg.base_url) {
        return Ok(m.clone());
    }
    let first = list_models(cfg).await?.into_iter().next().ok_or_else(|| {
        LlmError::Protocol("model \"auto\": the server lists no models; enter the model name".into())
    })?;
    tracing::info!(base = %cfg.base_url, model = %first, "model \"auto\" resolved");
    seen.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(cfg.base_url.clone(), first.clone());
    Ok(first)
}

/// A `GET` to the vendor with its auth, extra headers and query parameters.
fn vendor_get(
    client: &reqwest::Client,
    cfg: &ModelConfig,
    url: &str,
    protocol: &[(&'static str, String)],
) -> reqwest::RequestBuilder {
    let mut rb = client
        .get(cfg.endpoint.url_with_query(url).as_str())
        .timeout(cfg.timeout);
    for (k, v) in cfg.endpoint.apply(protocol, cfg.api_key.as_deref()) {
        rb = rb.header(k, v);
    }
    rb
}

/// `GET {base_url}/models` (OpenAI-compatible) or `GET {base}/models` with
/// `x-goog-api-key` (Gemini); Anthropic has no such endpoint so an empty
/// list is returned. Settings use it to offer the vendor's models.
pub async fn list_models(cfg: &ModelConfig) -> Result<Vec<String>, LlmError> {
    let key = cfg.api_key.as_deref().filter(|k| !k.is_empty());
    if cfg.provider == Provider::Gemini {
        let client = http::build_client(cfg)?;
        let url = format!("{}/models", cfg.base_url.trim_end_matches('/'));
        let protocol: Vec<(&'static str, String)> = key
            .map(|k| ("x-goog-api-key", k.to_owned()))
            .into_iter()
            .collect();
        let rb = vendor_get(&client, cfg, &url, &protocol);
        let resp = rb.send().await.map_err(|e| http::map_reqwest_error(&e))?;
        let status = resp.status().as_u16();
        if status >= 400 {
            let body = resp.text().await.unwrap_or_default();
            return Err(LlmError::from_status(status, &body, cfg.api_key.as_deref()));
        }
        let v: serde_json::Value = resp.json().await.map_err(|e| LlmError::Protocol(e.to_string()))?;
        if let Some(arr) = v.get("models").and_then(|d| d.as_array()) {
            return Ok(arr
                .iter()
                .filter_map(|m| {
                    m.get("name")
                        .and_then(|i| i.as_str())
                        .map(|n| n.strip_prefix("models/").unwrap_or(n).to_string())
                })
                .collect());
        }
        return Ok(Vec::new());
    }
    if cfg.provider != Provider::Anthropic {
        let client = http::build_client(cfg)?;
        let url = format!("{}/models", cfg.base_url.trim_end_matches('/'));
        let protocol: Vec<(&'static str, String)> = key
            .map(|k| ("authorization", format!("Bearer {k}")))
            .into_iter()
            .collect();
        let rb = vendor_get(&client, cfg, &url, &protocol);
        let resp = rb.send().await.map_err(|e| http::map_reqwest_error(&e))?;
        let status = resp.status().as_u16();
        if status >= 400 {
            let body = resp.text().await.unwrap_or_default();
            return Err(LlmError::from_status(status, &body, cfg.api_key.as_deref()));
        }
        let v: serde_json::Value = resp.json().await.map_err(|e| LlmError::Protocol(e.to_string()))?;
        if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
            return Ok(arr
                .iter()
                .filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(str::to_string))
                .collect());
        }
    }
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oa_core::error::HasErrorCode;

    #[test]
    fn base64_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
    }

    #[test]
    fn finish_reason_maps() {
        assert_eq!(map_openai_finish("stop"), StopReason::EndTurn);
        assert_eq!(map_openai_finish("tool_calls"), StopReason::ToolCalls);
        assert_eq!(map_openai_finish("length"), StopReason::MaxTokens);
        assert_eq!(
            map_openai_finish("content_filter"),
            StopReason::Other("content_filter".into())
        );
        assert_eq!(map_anthropic_stop("end_turn"), StopReason::EndTurn);
        assert_eq!(map_anthropic_stop("tool_use"), StopReason::ToolCalls);
        assert_eq!(map_anthropic_stop("max_tokens"), StopReason::MaxTokens);
        assert_eq!(
            map_anthropic_stop("pause_turn"),
            StopReason::Other("pause_turn".into())
        );
    }

    #[tokio::test]
    async fn collect_aggregates_text_usage_ttft() {
        let deltas = vec![
            Ok(ChatDelta::Text("Hel".into())),
            Ok(ChatDelta::Text("lo".into())),
            Ok(ChatDelta::Reasoning("think".into())),
            Ok(ChatDelta::Usage(Usage {
                prompt_tokens: 3,
                completion_tokens: 2,
            })),
            Ok(ChatDelta::Done(StopReason::EndTurn)),
        ];
        let stream: DeltaStream = Box::pin(futures_util::stream::iter(deltas));
        let seen = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let s2 = seen.clone();
        let resp = collect(stream, move |_| {
            *s2.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        })
        .await
        .expect("collect ok");
        assert_eq!(resp.text, "Hello");
        assert_eq!(resp.reasoning, "think");
        assert_eq!(
            resp.usage,
            Usage {
                prompt_tokens: 3,
                completion_tokens: 2
            }
        );
        assert_eq!(resp.stop, Some(StopReason::EndTurn));
        assert!(resp.ttft_ms.is_some());
        assert_eq!(*seen.lock().unwrap_or_else(|e| e.into_inner()), 5);
    }

    /// A garbled index must not allocate billions of slots, and a skipped index must not become
    /// a nameless call.
    #[tokio::test]
    async fn absurd_or_skipped_tool_call_indices_are_harmless() {
        let deltas = vec![
            Ok(ChatDelta::ToolCallStart {
                index: 4_000_000_000,
                id: "x".into(),
                name: "evil".into(),
            }),
            Ok(ChatDelta::ToolCallArgs {
                index: 4_000_000_000,
                fragment: "{}".into(),
            }),
            Ok(ChatDelta::ToolCallStart {
                index: 2,
                id: "c".into(),
                name: "word.read".into(),
            }),
            Ok(ChatDelta::Done(StopReason::ToolCalls)),
        ];
        let stream: DeltaStream = Box::pin(futures_util::stream::iter(deltas));
        let resp = collect(stream, |_| {}).await.expect("collect ok");
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].name, "word.read");
    }

    #[tokio::test]
    async fn collect_aggregates_fragmented_tool_calls() {
        let deltas = vec![
            Ok(ChatDelta::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "word.read".into(),
            }),
            Ok(ChatDelta::ToolCallArgs {
                index: 0,
                fragment: "{\"a\"".into(),
            }),
            Ok(ChatDelta::ToolCallArgs {
                index: 0,
                fragment: ":1}".into(),
            }),
            Ok(ChatDelta::ToolCallStart {
                index: 1,
                id: "call_2".into(),
                name: "b".into(),
            }),
            Ok(ChatDelta::ToolCallArgs {
                index: 1,
                fragment: "{}".into(),
            }),
            Ok(ChatDelta::Done(StopReason::ToolCalls)),
        ];
        let stream: DeltaStream = Box::pin(futures_util::stream::iter(deltas));
        let resp = collect(stream, |_| {}).await.expect("collect ok");
        assert_eq!(
            resp.tool_calls,
            vec![
                ToolCall {
                    id: "call_1".into(),
                    name: "word.read".into(),
                    arguments: "{\"a\":1}".into()
                },
                ToolCall {
                    id: "call_2".into(),
                    name: "b".into(),
                    arguments: "{}".into()
                },
            ]
        );
        assert_eq!(resp.stop, Some(StopReason::ToolCalls));
    }

    #[tokio::test]
    async fn collect_propagates_error() {
        let deltas = vec![
            Ok(ChatDelta::Text("x".into())),
            Err(LlmError::Protocol("bad".into())),
        ];
        let stream: DeltaStream = Box::pin(futures_util::stream::iter(deltas));
        let e = collect(stream, |_| {}).await.expect_err("should fail");
        assert_eq!(e.code().number, 2);
    }

    #[test]
    fn client_dispatches_by_provider() {
        let cfg = ModelConfig {
            provider: Provider::OpenAiCompatible,
            base_url: "http://192.168.10.2:8080/v1".to_string(),
            model: "qwen3.8-flash-next".to_string(),
            api_key: None,
            context_tokens: 131072,
            max_output_tokens: 4096,
            temperature: 0.3,
            timeout: std::time::Duration::from_secs(120),
            retries: 2,
            proxy: None,
            compat: Compat::default(),
            thinking: ThinkingLevel::Default,
            endpoint: Default::default(),
        };
        let m = client(cfg.clone()).expect("openai client");
        assert!(matches!(m, AnyModel::OpenAi(_)));
        assert_eq!(m.config().model, "qwen3.8-flash-next");
        let cfg2 = ModelConfig {
            provider: Provider::Anthropic,
            ..cfg.clone()
        };
        assert!(matches!(
            client(cfg2).expect("anthropic client"),
            AnyModel::Anthropic(_)
        ));
        let bad = ModelConfig {
            base_url: String::new(),
            ..cfg.clone()
        };
        assert!(client(bad).is_err());
        let cfg3 = ModelConfig {
            provider: Provider::Gemini,
            base_url: "https://generativelanguage.googleapis.com/v1beta".into(),
            ..cfg.clone()
        };
        assert!(matches!(
            client(cfg3).expect("gemini client"),
            AnyModel::Gemini(_)
        ));
    }
}
