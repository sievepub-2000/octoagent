//! Neutral, provider-independent chat types shared by all providers and the
//! crate root (re-exported there via `pub use chat_types::*`).

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::LlmError;

/// Which wire protocol a [`ModelConfig`] points at.
#[derive(Clone, Debug, PartialEq)]
pub enum Provider {
    /// `/chat/completions` SSE endpoint (vLLM, Ollama, DeepSeek, ...).
    OpenAiCompatible,
    /// Anthropic Messages API.
    Anthropic,
    /// Google Gemini `generateContent` API.
    Gemini,
    /// OpenAI Responses API (`POST {base}/responses`).
    OpenAiResponses,
}

/// Everything needed to reach one model deployment.
#[derive(Clone, Debug)]
pub struct ModelConfig {
    /// Wire protocol.
    pub provider: Provider,
    /// e.g. `http://192.168.10.2:8080/v1` (OpenAI) or `https://api.anthropic.com/v1`.
    pub base_url: String,
    /// Model id sent in the request body.
    pub model: String,
    /// Secret; never echoed in errors.
    pub api_key: Option<String>,
    /// Context window in tokens (used by the agent for budgeting).
    pub context_tokens: u32,
    /// Cap on generated tokens.
    pub max_output_tokens: u32,
    /// Sampling temperature.
    pub temperature: f32,
    /// Overall request deadline.
    pub timeout: Duration,
    /// Retries for connect/429/5xx failures *before* any data arrives.
    pub retries: u32,
    /// Explicit HTTP proxy; `None` keeps system proxy except for LAN hosts.
    pub proxy: Option<String>,
    /// Provider dialect (thinking wire, max-tokens field, ...).
    pub compat: crate::compat::Compat,
    /// User-selected thinking level applied via `compat`.
    pub thinking: crate::compat::ThinkingLevel,
    /// Vendor-specific auth header, extra headers and query parameters.
    pub endpoint: Endpoint,
}

/// The model id that means "whatever the server serves": the first id its `/models` lists.
pub const AUTO_MODEL: &str = "auto";

/// How a request reaches one vendor beyond its base URL and protocol, so one configuration shape
/// covers nearly every vendor (Azure OpenAI's `api-key` header and `api-version` query, gateways
/// that want their own headers, ...).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Endpoint {
    /// Header carrying the key; empty = the protocol's own (`Authorization: Bearer`, Anthropic
    /// `x-api-key`, Gemini `x-goog-api-key`). `authorization` sends `Bearer <key>`; any other
    /// name sends the bare key.
    pub auth_header: String,
    /// Extra headers sent with every request.
    pub headers: Vec<(String, String)>,
    /// Extra URL query parameters sent with every request.
    pub query: Vec<(String, String)>,
}

/// Header names that carry a key in one of the built-in protocols.
const AUTH_HEADERS: [&str; 3] = ["authorization", "x-api-key", "x-goog-api-key"];

impl Endpoint {
    /// The headers to send: the protocol's own, with its key header swapped for `auth_header`
    /// when one is set, then the extra headers (which win over same-named protocol headers).
    pub fn apply(&self, protocol: &[(&'static str, String)], key: Option<&str>) -> Vec<(String, String)> {
        let custom = self.auth_header.trim().to_ascii_lowercase();
        let mut out: Vec<(String, String)> = protocol
            .iter()
            .filter(|(k, _)| custom.is_empty() || !AUTH_HEADERS.contains(&k.to_ascii_lowercase().as_str()))
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        if let Some(key) = key.filter(|k| !k.is_empty())
            && !custom.is_empty()
        {
            let value = if custom == "authorization" {
                format!("Bearer {key}")
            } else {
                key.to_owned()
            };
            out.push((custom, value));
        }
        for (k, v) in &self.headers {
            let name = k.trim();
            if name.is_empty() {
                continue;
            }
            out.retain(|(o, _)| !o.eq_ignore_ascii_case(name));
            out.push((name.to_owned(), v.clone()));
        }
        out
    }

    /// `url` with the extra query parameters appended (unchanged when there are none or the URL
    /// does not parse; the request then reports the bad URL itself).
    pub fn url_with_query(&self, url: &str) -> String {
        if self.query.is_empty() {
            return url.to_owned();
        }
        match reqwest::Url::parse(url) {
            Ok(mut u) => {
                {
                    let mut pairs = u.query_pairs_mut();
                    for (k, v) in &self.query {
                        if !k.trim().is_empty() {
                            pairs.append_pair(k.trim(), v);
                        }
                    }
                }
                u.into()
            }
            Err(_) => url.to_owned(),
        }
    }
}

/// A piece of a user message.
#[derive(Clone, Debug, PartialEq)]
pub enum ContentPart {
    /// Plain text.
    Text(String),
    /// PNG image bytes (base64-encoded on the wire).
    ImagePng(Vec<u8>),
}

/// A tool invocation requested by the model; `arguments` is raw JSON text.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    /// Provider-assigned id.
    pub id: String,
    /// Tool name (must match a [`ToolSpec::name`]).
    pub name: String,
    /// Raw JSON arguments text (the agent parses it leniently).
    pub arguments: String,
}

/// One message in a chat transcript.
#[derive(Clone, Debug, PartialEq)]
pub enum ChatMessage {
    /// System prompt.
    System(String),
    /// User turn (text and/or images).
    User(Vec<ContentPart>),
    /// Assistant turn; may carry tool calls.
    Assistant {
        /// Text produced (may be empty when only tools were called).
        text: String,
        /// Tool calls requested.
        tool_calls: Vec<ToolCall>,
    },
    /// Result of a tool call, fed back to the model.
    Tool {
        /// The [`ToolCall::id`] this answers.
        call_id: String,
        /// Result content (serialized tool output / error text).
        content: String,
    },
}

/// A tool definition handed to the model.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    /// Unique name, e.g. `word.insert_text`.
    pub name: String,
    /// Model-facing description.
    pub description: String,
    /// JSON Schema of the parameters object.
    pub parameters: serde_json::Value,
}

/// A normalized chat request.
#[derive(Clone, Debug)]
pub struct ChatRequest {
    /// Full transcript up to the current turn.
    pub messages: Vec<ChatMessage>,
    /// Available tools.
    pub tools: Vec<ToolSpec>,
    /// Override the config temperature.
    pub temperature: Option<f32>,
    /// Override the config max tokens.
    pub max_tokens: Option<u32>,
}

/// Why generation stopped.
#[derive(Clone, Debug, PartialEq)]
pub enum StopReason {
    /// Model finished its turn normally.
    EndTurn,
    /// Model requested tool calls (agent should execute them).
    ToolCalls,
    /// Hit the output-token cap.
    MaxTokens,
    /// Provider-specific reason.
    Other(String),
}

/// Token accounting for one request.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Usage {
    /// Prompt tokens.
    pub prompt_tokens: u32,
    /// Generated tokens.
    pub completion_tokens: u32,
}

/// One streamed increment.
#[derive(Clone, Debug, PartialEq)]
pub enum ChatDelta {
    /// Visible answer text.
    Text(String),
    /// Chain-of-thought text (shown collapsed; never fed back).
    Reasoning(String),
    /// A new tool call began.
    ToolCallStart {
        /// Stream-order index (OpenAI fragments key on this).
        index: u32,
        /// Call id.
        id: String,
        /// Tool name.
        name: String,
    },
    /// A fragment of the tool-call JSON arguments.
    ToolCallArgs {
        /// Same index as the corresponding `ToolCallStart`.
        index: u32,
        /// Raw JSON fragment.
        fragment: String,
    },
    /// Token usage (usually arrives once, near the end).
    Usage(Usage),
    /// Terminal reason.
    Done(StopReason),
}

/// Final aggregate of a stream (built by `collect`).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ChatResponse {
    /// Concatenated answer text.
    pub text: String,
    /// Concatenated reasoning text.
    pub reasoning: String,
    /// Fully aggregated tool calls (complete JSON in `arguments`).
    pub tool_calls: Vec<ToolCall>,
    /// Token usage if the provider reported it.
    pub usage: Usage,
    /// Terminal stop reason.
    pub stop: Option<StopReason>,
    /// Time to first streamed delta, milliseconds.
    pub ttft_ms: Option<u64>,
}

/// Boxed stream of deltas as produced by [`ChatModel::stream`].
pub type DeltaStream =
    std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<ChatDelta, LlmError>> + Send>>;

/// A streaming chat client for one model deployment.
pub trait ChatModel: Send + Sync {
    /// The config this client was built from.
    fn config(&self) -> &ModelConfig;
    /// Streams deltas; honours `cancel` (drops the HTTP request promptly).
    fn stream(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> impl std::future::Future<Output = Result<DeltaStream, LlmError>> + Send;
}

/// Base64 (standard alphabet, padded) — used for PNG data URLs; kept here so
/// both providers share it and no extra crate is needed.
pub(crate) fn base64_encode(data: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TBL[(n >> 18) as usize & 63] as char);
        out.push(TBL[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TBL[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TBL[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Map an OpenAI-style `finish_reason` to [`StopReason`].
pub(crate) fn map_openai_finish(reason: &str) -> StopReason {
    match reason {
        "stop" => StopReason::EndTurn,
        "tool_calls" | "function_call" => StopReason::ToolCalls,
        "length" => StopReason::MaxTokens,
        other => StopReason::Other(other.to_string()),
    }
}

/// Map an Anthropic-style `stop_reason` to [`StopReason`].
pub(crate) fn map_anthropic_stop(reason: &str) -> StopReason {
    match reason {
        "end_turn" | "stop_sequence" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolCalls,
        "max_tokens" => StopReason::MaxTokens,
        other => StopReason::Other(other.to_string()),
    }
}
