---
root: .
allow:
  - crates/oa-llm/src/**
  - crates/oa-llm/tests/**
check:
  - cargo clippy -p oa-llm --all-targets --message-format short -- -D warnings
  - cargo test -p oa-llm --message-format short
context:
  - crates/oa-llm/Cargo.toml
  - crates/oa-core/src/error.rs
  - docs/design/07-Agent与模型.md
read_only:
  - reqwest-0.13.5
  - eventsource-stream-0.2.3
  - tokio-util-0.7.19
max_iters: 90
---
# 任务卡 v1-A6：模型接入层（oa-llm）

## 背景
设计文档第十一章（预读的 `07-Agent与模型.md` 后半部分）。1.0 实现 **OpenAI 兼容**（完整，含流式工具调用）与 **Anthropic Messages**（流式文本 + 工具调用）；Gemini 留到后续。默认本地模型：`http://192.168.10.2:8080/v1`、`qwen3.8-flash-next`（vLLM）。

## 公共 API（逐字一致）
```rust
pub mod openai; pub mod anthropic; pub mod sse; mod error; pub use error::LlmError;

#[derive(Clone, Debug, PartialEq)] pub enum Provider { OpenAiCompatible, Anthropic }
#[derive(Clone, Debug)] pub struct ModelConfig { pub provider: Provider, pub base_url: String, pub model: String, pub api_key: Option<String>,
    pub context_tokens: u32, pub max_output_tokens: u32, pub temperature: f32, pub timeout: std::time::Duration, pub retries: u32, pub proxy: Option<String> }

#[derive(Clone, Debug, PartialEq)] pub enum ContentPart { Text(String), ImagePng(Vec<u8>) }
#[derive(Clone, Debug, PartialEq)] pub struct ToolCall { pub id: String, pub name: String, pub arguments: String /* 原始 JSON 文本 */ }
#[derive(Clone, Debug, PartialEq)] pub enum ChatMessage {
    System(String), User(Vec<ContentPart>), Assistant { text: String, tool_calls: Vec<ToolCall> }, Tool { call_id: String, content: String } }
#[derive(Clone, Debug, PartialEq)] pub struct ToolSpec { pub name: String, pub description: String, pub parameters: serde_json::Value /* JSON Schema */ }
#[derive(Clone, Debug)] pub struct ChatRequest { pub messages: Vec<ChatMessage>, pub tools: Vec<ToolSpec>, pub temperature: Option<f32>, pub max_tokens: Option<u32> }

#[derive(Clone, Debug, PartialEq)] pub enum StopReason { EndTurn, ToolCalls, MaxTokens, Other(String) }
#[derive(Clone, Debug, PartialEq, Default)] pub struct Usage { pub prompt_tokens: u32, pub completion_tokens: u32 }
#[derive(Clone, Debug, PartialEq)] pub enum ChatDelta {
    Text(String), Reasoning(String), ToolCallStart { index: u32, id: String, name: String }, ToolCallArgs { index: u32, fragment: String },
    Usage(Usage), Done(StopReason) }
/// Final aggregate of a stream (built by `collect`).
#[derive(Clone, Debug, PartialEq, Default)] pub struct ChatResponse { pub text: String, pub reasoning: String, pub tool_calls: Vec<ToolCall>, pub usage: Usage, pub stop: Option<StopReason>, pub ttft_ms: Option<u64> }

pub type DeltaStream = std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<ChatDelta, LlmError>> + Send>>;

pub trait ChatModel: Send + Sync {
    fn config(&self) -> &ModelConfig;
    /// Streams deltas; honours `cancel` (drops the HTTP request promptly).
    fn stream(&self, req: ChatRequest, cancel: tokio_util::sync::CancellationToken) -> impl std::future::Future<Output = Result<DeltaStream, LlmError>> + Send;
}
/// Drain a stream into a response, calling `on_delta` for each item (used for live UI updates).
pub async fn collect(stream: DeltaStream, on_delta: impl FnMut(&ChatDelta) + Send) -> Result<ChatResponse, LlmError>;
/// Build the right client for a config.
pub fn client(cfg: ModelConfig) -> Result<AnyModel, LlmError>;
pub enum AnyModel { OpenAi(openai::OpenAiModel), Anthropic(anthropic::AnthropicModel) }   // 实现 ChatModel（转发）
/// Minimal connectivity probe for the settings page "测试连接": returns latency and whether tools work.
pub async fn probe(model: &AnyModel) -> Result<ProbeResult, LlmError>;
#[derive(Clone, Debug, PartialEq)] pub struct ProbeResult { pub latency_ms: u64, pub models: Vec<String>, pub tools_ok: bool }
```
## 行为
- **sse.rs**：一个不依赖网络的 SSE 行解析器（`data:` 多行合并、`event:`、注释行、`[DONE]`），供两个 provider 与单元测试使用；也可在内部用 `eventsource-stream`，但解析逻辑必须有纯函数可测。
- **openai.rs**：POST `{base_url}/chat/completions`，`stream: true`，`stream_options.include_usage: true`；消息与工具转换为 OpenAI 格式（图片用 `data:image/png;base64,` 的 `image_url` 部件）；流式 `tool_calls` 按 `index` 累积 `id`/`name`/`arguments` 分片并发出 `ToolCallStart`/`ToolCallArgs`；`delta.reasoning_content` 发 `Reasoning`；`finish_reason` 映射 StopReason。`api_key` 有值时加 `Authorization: Bearer`。
- **anthropic.rs**：POST `{base_url}/messages`，头 `x-api-key`、`anthropic-version: 2023-06-01`；system 单独字段；`content_block_start`（tool_use）/ `content_block_delta`（text_delta、input_json_delta、thinking_delta）/ `message_delta`（stop_reason、usage）映射到 ChatDelta。
- **重试**：连接失败、429、5xx 在**尚未收到任何数据前**按 0.5s、2s、5s 退避重试 `retries` 次；已开始输出后出错直接返回错误。整体超时 `timeout`；首字节超时 30s。
- **代理**：`proxy` 为 `Some` 时使用；为 `None` 时对 `localhost`、`127.*`、`192.168.*`、`10.*` 地址**不走系统代理**（`reqwest::Client::builder().no_proxy()` 仅对这些地址，或整体 `no_proxy()` —— 按 reqwest 0.13 实际 API 实现，先 search 确认）。
- 错误 `LlmError`（Http { status: u16, body: String }、Network(String)、Timeout、Cancelled、Protocol(String)、Unauthorized）实现 `HasErrorCode`（OA-LLM-0001 起；网络/超时 → 0001，协议 → 0002，401/403 → 0003）。**错误信息不得包含 api_key**。

## 测试（至少 14 个，全部离线）
SSE 解析（多行 data、注释、DONE）；OpenAI：文本流、分片工具调用聚合为完整 JSON、reasoning、usage、finish_reason 映射、请求体序列化（含 tools 与图片）；Anthropic：文本、tool_use + input_json_delta 聚合、stop_reason；`collect` 汇总与 ttft；错误不含 key。另写一个 `#[ignore]` 集成测试：对 `http://192.168.10.2:8080/v1` 真实请求一次带工具的对话（环境变量 `OA_LLM_IT=1` 时才跑）。
