---
root: .
allow:
  - crates/oa-llm/src/**
  - crates/oa-llm/tests/**
  - crates/oa-agent/tests/**
check:
  - cargo clippy -p oa-llm --all-targets --message-format short -- -D warnings
  - cargo test -p oa-llm --message-format short
  - cargo test -p oa-agent --no-run --message-format short
context:
  - crates/oa-llm/src/lib.rs
  - crates/oa-llm/src/types.rs
  - crates/oa-llm/src/openai.rs
  - crates/oa-llm/src/http.rs
  - crates/oa-llm/Cargo.toml
max_iters: 140
---
# 任务卡 r1-P1：模型目录、厂商方言、本地发现、代理修复（oa-llm）

## 背景
`oa-llm` 已有 OpenAI 兼容与 Anthropic 两个协议适配器（预读 lib.rs / types.rs / openai.rs / http.rs）。本任务让它支持"国内外大部分厂商 + 本地模型"：
- 厂商与模型信息来自开源目录 models.dev，已由主导者生成精简快照 `crates/oa-llm/catalog/snapshot.json`（**只读，不要修改**；格式见下）。
- 各厂商在同一协议上的差异（"方言"）集中在一个 `Compat` 结构里，**禁止在适配器里写 `if provider == "xxx"`**。

**严禁用 read_file 读取 `catalog/snapshot.json`**：它是单行 258 KB，读一次就会塞满上下文、让每一轮都极慢。需要确认字段时用 `search`（如 pattern `"minimax-cn":\{"id"`）或直接相信下面给出的格式；测试里用 `Catalog::bundled()` 验证它，用你自己写的小 JSON 字符串测宽松解析。
`oa-agent/tests/engine.rs` 里也构造了 `ModelConfig`（`proxy: None,` 附近）——给 `ModelConfig` 加字段后必须同步更新它（只改构造处，不动其他测试逻辑），第三条检查会编译它。

不得修改 `Cargo.toml`，不得新增依赖（serde/serde_json/reqwest/futures-util/tokio 足够）。不得修改 `ChatMessage` 枚举的形状。

## 1. `src/catalog.rs`（新文件，`pub mod catalog;`）
快照格式（models.dev 子集）：顶层是 `{ "<provider_id>": Provider }`：
```json
{"deepseek":{"id":"deepseek","name":"DeepSeek","npm":"@ai-sdk/openai-compatible","api":"https://api.deepseek.com","env":["DEEPSEEK_API_KEY"],"doc":"https://...",
  "models":{"deepseek-v4-flash":{"id":"deepseek-v4-flash","name":"DeepSeek V4 Flash","family":"deepseek-flash","attachment":true,"reasoning":true,
     "reasoning_options":[{"type":"toggle"},{"type":"effort","values":["low","high","max"]},{"type":"budget_tokens","min":1024,"max":32768}],
     "tool_call":true,"structured_output":true,"temperature":true,"interleaved":{"field":"reasoning_content"},
     "modalities":{"input":["text","image"],"output":["text"]},"limit":{"context":1000000,"output":65536},
     "cost":{"input":0.14,"output":0.28,"cache_read":0.014},"release_date":"2026-09-10","open_weights":true}}}}
```
所有字段都可能缺失；`interleaved` 也可能是 `true`（布尔）；`effort.values` 里可能有 `null`。解析必须宽松（`#[serde(default)]`，未知字段忽略，单个模型解析失败时跳过该模型并 `tracing::warn!`，不影响整体）。

```rust
pub enum Protocol { OpenAiChat, Anthropic, Gemini, Unsupported }
pub struct ReasoningOption { /* enum: Toggle | Effort{values: Vec<String>} | Budget{min: Option<i64>, max: Option<i64>} */ }
pub struct ModelInfo { pub id, pub name, pub family: Option<String>, pub attachment: bool, pub reasoning: bool,
    pub reasoning_options: Vec<ReasoningOption>, pub tool_call: bool, pub structured_output: bool,
    pub interleaved_field: Option<String> /* interleaved=true 时为 "reasoning_content" */,
    pub input_images: bool /* modalities.input 含 "image" */, pub context: Option<u32>, pub max_output: Option<u32>,
    pub cost_input: Option<f64>, pub cost_output: Option<f64>, pub release_date: Option<String> }
pub struct ProviderInfo { pub id, pub name, pub npm: Option<String>, pub api: Option<String>, pub env: Vec<String>,
    pub doc: Option<String>, pub models: Vec<ModelInfo> /* 按 release_date 降序 */ }
pub struct Catalog { /* Vec<ProviderInfo>，保持快照里的顺序 */ }
impl Catalog {
    pub fn from_json(s: &str) -> Result<Catalog, crate::LlmError>;   // 整体不是 JSON 对象时报 Protocol 错误
    pub fn bundled() -> Catalog;             // include_str!("../catalog/snapshot.json")，解析失败返回空目录并 error! 日志
    pub fn providers(&self) -> &[ProviderInfo];
    pub fn provider(&self, id: &str) -> Option<&ProviderInfo>;
    pub fn model(&self, provider: &str, model: &str) -> Option<&ModelInfo>;
    /// Online data wins per provider; providers only in `self` are kept (and keep their position).
    pub fn merge(&mut self, newer: Catalog);
    pub fn load_cache(path: &std::path::Path) -> Option<Catalog>;   // 读失败/解析失败 → None
    pub fn save_cache(json: &str, path: &std::path::Path) -> std::io::Result<()>;   // 先写 .tmp 再 rename
}
/// Fetch https://models.dev/api.json (or `url`) — returns the raw JSON text so the caller can cache it.
pub async fn fetch_online(url: &str, proxy: Option<&str>, timeout: std::time::Duration) -> Result<String, crate::LlmError>;
pub fn protocol_for(p: &ProviderInfo) -> Protocol;
pub fn base_url_for(p: &ProviderInfo) -> Option<String>;
pub const MODELS_DEV_URL: &str = "https://models.dev/api.json";
```
`protocol_for` 按 `npm`：`@ai-sdk/anthropic` → Anthropic；`@ai-sdk/google` → Gemini；`@ai-sdk/azure`、`@ai-sdk/amazon-bedrock`、`@ai-sdk/google-vertex*` → Unsupported；**其余一律 OpenAiChat**（`@ai-sdk/openai-compatible`、`@ai-sdk/openai`、`@openrouter/ai-sdk-provider`、groq/cerebras/deepinfra/perplexity/xai/mistral/cohere/togetherai/fireworks 等都有 OpenAI 兼容端点）。
`base_url_for`：有 `api` 用 `api`（去掉末尾 `/`）；否则查内置表：openai→`https://api.openai.com/v1`，anthropic→`https://api.anthropic.com/v1`，google→`https://generativelanguage.googleapis.com/v1beta`，xai→`https://api.x.ai/v1`，mistral→`https://api.mistral.ai/v1`，groq→`https://api.groq.com/openai/v1`，cohere→`https://api.cohere.ai/compatibility/v1`，perplexity→`https://api.perplexity.ai`，deepinfra→`https://api.deepinfra.com/v1/openai`，togetherai→`https://api.together.xyz/v1`，fireworks-ai→`https://api.fireworks.ai/inference/v1`，cerebras→`https://api.cerebras.ai/v1`；都没有 → None。

另外提供**本地预设**（不在 models.dev 里）：
```rust
pub struct LocalPreset { pub id: &'static str, pub name: &'static str, pub base_url: &'static str, pub thinking_wire: crate::compat::ThinkingWire }
pub const LOCAL_PRESETS: &[LocalPreset];  // ollama http://127.0.0.1:11434/v1 (ReasoningEffort 不对：用 None)、lmstudio http://127.0.0.1:1234/v1 (None)、
                                          // vllm http://127.0.0.1:8000/v1 (ChatTemplateKwargs)、sglang http://127.0.0.1:30000/v1 (ChatTemplateKwargs)、
                                          // llamacpp http://127.0.0.1:8080/v1 (None)
```

## 2. `src/compat.rs`（新文件，`pub mod compat;`，并在 lib.rs 里 `pub use compat::{Compat, ThinkingLevel, ThinkingWire, MaxTokensField};`）
```rust
/// What the user picked in the UI; `Default` sends nothing (provider default).
pub enum ThinkingLevel { Default, Off, Low, Medium, High, Max }      // serde snake_case, Default = Default
/// How a provider wants thinking controlled on the OpenAI-compatible wire.
pub enum ThinkingWire {
    None,                 // 不支持/不发送
    ReasoningEffort,      // "reasoning_effort": "low"|"medium"|"high"（Off → "none"，Max → "high"，除非模型 effort values 里有 "max"/"xhigh"）
    EnableThinking,       // 顶层 "enable_thinking": bool（通义 DashScope、硅基流动）
    ThinkingType,         // "thinking": {"type": "enabled"|"disabled"}（智谱 GLM、火山方舟豆包、DeepSeek）
    ChatTemplateKwargs,   // "chat_template_kwargs": {"enable_thinking": bool}（vLLM / SGLang / omlx 本地 Qwen）
}
pub enum MaxTokensField { MaxTokens, MaxCompletionTokens }
pub struct Compat {
    pub thinking_wire: ThinkingWire,
    pub max_tokens_field: MaxTokensField,
    pub stream_usage: bool,          // 是否发送 "stream_options": {"include_usage": true}
    pub think_tags: bool,            // 把 content 里的 <think>…</think> 拆成 Reasoning（本地模型常见）
}
impl Default for Compat { /* ThinkingWire::None, MaxTokens, stream_usage: true, think_tags: true */ }
impl Compat {
    /// Dialect of a models.dev provider id; unknown ids get `Default`.
    pub fn for_provider(provider_id: &str) -> Compat;
}
/// Adds the thinking fields for `level` to an OpenAI chat-completions body. `model` (optional) narrows effort values.
pub fn apply_thinking(body: &mut serde_json::Value, wire: ThinkingWire, level: ThinkingLevel, model: Option<&crate::catalog::ModelInfo>);
```
`for_provider` 表：`openai` → ReasoningEffort + MaxCompletionTokens；`xai`、`groq`、`perplexity`、`mistral`、`fireworks-ai`、`togetherai`、`deepinfra`、`cerebras`、`openrouter` → ReasoningEffort；`alibaba-cn`、`siliconflow-cn`、`modelscope` → EnableThinking；`zhipuai`、`volcengine`、`deepseek` → ThinkingType；其余 → Default（None）。
`apply_thinking` 规则：`Default` 永远不改 body。`Off`：ReasoningEffort→`"none"`，EnableThinking→`false`，ThinkingType→`{"type":"disabled"}`，ChatTemplateKwargs→`{"enable_thinking":false}`（若 body 已有 `chat_template_kwargs` 对象则合并字段而不是覆盖）。`Low/Medium/High/Max`：开关类一律"开"；ReasoningEffort 取 `low/medium/high`，`Max` 取模型 effort values 中的 `"max"`，没有则 `"xhigh"`，再没有则 `"high"`；若给了 model 且其 effort values 非空而目标值不在其中，取 values 中与目标最接近的（按顺序 none<minimal<low<medium<high<xhigh<max）。

## 3. `ModelConfig` 扩展（types.rs）
增加两个字段并更新 oa-llm 内**所有**构造处（lib.rs 测试、openai.rs 测试、anthropic.rs 测试、http.rs 测试、tests/integration.rs）：
```rust
pub compat: crate::compat::Compat,
pub thinking: crate::compat::ThinkingLevel,
```

## 4. openai.rs 应用方言
- `build_request`：`max_tokens` 字段名按 `cfg.compat.max_tokens_field`；`stream_options` 只在 `stream_usage` 为 true 时发送；最后调用 `apply_thinking(&mut body, cfg.compat.thinking_wire, cfg.thinking, None)`。
- `handle_event`：除 `reasoning_content` 外，也识别 `delta.reasoning`（字符串，OpenRouter/部分网关用这个名字）。
- `<think>` 拆分：新文件 `src/think.rs`：
```rust
pub(crate) struct ThinkSplitter { /* in_think: bool, pending: String */ }
impl ThinkSplitter {
    pub(crate) fn new() -> Self;
    /// Feed visible text; returns Text / Reasoning deltas. Tags may be split across calls ("<thi" + "nk>").
    pub(crate) fn push(&mut self, text: &str) -> Vec<crate::ChatDelta>;
    pub(crate) fn finish(&mut self) -> Vec<crate::ChatDelta>;   // 冲刷残留（残留的半截标签按原样作为当前模式的文本输出）
}
```
  只在**文本开头**（忽略前导空白）出现 `<think>` 时进入思考模式；遇到 `</think>` 退出，之后的文本都是 Text（后面再出现 `<think>` 不再拆）。`stream_boxed` 里当 `compat.think_tags` 为 true 时，用 `futures_util::StreamExt` 把 DeltaStream 包一层：Text 经过 splitter，其他 delta 原样；遇到 `Done` 之前先输出 `finish()` 的结果。

## 5. 代理修复（http.rs）—— 真 bug
现状：`build_client` 在 `cfg.proxy == None` 时用自定义 matcher，**只**把 localhost/127/10/192.168 视为直连，且没有读 `NO_PROXY`，于是 `172.16.0.0/12`、`169.254/16` 以及用户在 `NO_PROXY` 里列出的主机（例如有线直连的 `2.2.2.2`）都会被送进系统代理而失败。修改：
- `is_local_host` 增加 `172.16.0.0/12`、`169.254.0.0/16`、IPv6 `fe80::/10`、`fc00::/7`、以 `.local` 结尾的主机名。
- 新函数 `pub(crate) fn no_proxy_match(host: &str, list: &str) -> bool`：`list` 为逗号分隔，项可为精确主机、`.example.com`/`example.com`（匹配自身及子域）、`*`（全部）、CIDR（如 `2.2.2.0/24`，IPv4 即可）；忽略空白与空项。
- matcher：`is_local_host(host) || no_proxy_match(host, NO_PROXY/no_proxy 环境变量)` → 直连；否则走 `system_proxy_url()`。

## 6. `src/discover.rs`（新文件，`pub mod discover;`）
```rust
pub struct LocalEndpoint { pub base_url: String, pub models: Vec<String> }
/// Probe `http://{host}:{port}/v1/models` for every host×port concurrently (never through a proxy); returns the ones that answered with a model list.
pub async fn discover_local(hosts: &[String], ports: &[u16], timeout: std::time::Duration) -> Vec<LocalEndpoint>;
pub const DEFAULT_PORTS: &[u16] = &[11434, 1234, 8000, 8080, 30000];
```
用 `reqwest::Client::builder().no_proxy()`；返回按 (host, port) 输入顺序排序。

## 7. 测试（全部离线，至少 30 个新测试）
- catalog：`Catalog::bundled()` 至少 20 家；`deepseek`、`alibaba-cn`、`moonshotai-cn`、`zhipuai`、`volcengine`、`minimax-cn`、`openai`、`anthropic`、`google`、`xai` 都存在；`minimax-cn` 与 `anthropic` → Anthropic，`google` → Gemini，`deepseek`/`openai` → OpenAiChat；`google` 的 `base_url_for` 走内置表；宽松解析（缺字段、`interleaved: true`、values 含 null、一个坏模型被跳过）；`merge` 规则；`save_cache` + `load_cache` 往返（用 `std::env::temp_dir()` 下的唯一文件名，测试结束删除）。
- compat：每个 `ThinkingWire` × {Default, Off, High, Max} 的 body 断言；`chat_template_kwargs` 合并；effort 就近取值；`for_provider` 表的每一行至少一个断言。
- openai：`MaxCompletionTokens` 时 body 不含 `max_tokens`；`stream_usage=false` 时无 `stream_options`；`delta.reasoning` 被识别。
- think：整段 `<think>a</think>b`；标签被切成 `"<th"`,`"ink>a</"`,`"think>b"`；无标签原样；中途出现 `<think>` 不拆；前导空白；`finish` 冲刷。
- http：`is_local_host`（172.20.1.1 是、172.32.0.1 否、169.254.1.1 是、foo.local 是）；`no_proxy_match`（精确、后缀、`*`、CIDR 命中与不命中、空项）。
- discover：在测试里用 `std::net::TcpListener` 绑定 `127.0.0.1:0` 起一个线程，读请求后回 `HTTP/1.1 200 OK` + `{"data":[{"id":"m1"}]}`；断言发现该端口且 models == ["m1"]；另一个未监听端口不出现在结果里。

done 的 summary 里列出：新文件、每个公共函数的职责、测试数量。
