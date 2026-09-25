---
root: .
allow:
  - crates/oa-llm/src/**
  - crates/oa-llm/tests/**
check:
  - cargo clippy -p oa-llm --all-targets --message-format short -- -D warnings
  - cargo test -p oa-llm --message-format short
context:
  - crates/oa-llm/src/lib.rs
  - crates/oa-llm/src/types.rs
  - crates/oa-llm/src/http.rs
  - crates/oa-llm/src/anthropic.rs
  - crates/oa-llm/src/compat.rs
max_iters: 140
---
# 任务卡 r1-P2：Google Gemini 原生适配器（oa-llm）

## 背景
`oa-llm` 已有 OpenAI 兼容（openai.rs）与 Anthropic（anthropic.rs）两个协议适配器，按同样结构新增 Gemini 原生协议 `generateContent`。**严禁 read_file 读取 `catalog/snapshot.json`**（单行 258 KB）。不得改 Cargo.toml、不得加依赖、不得改 `ChatMessage` / `ToolCall` / `ChatDelta` 的形状。

## 1. 先改 http.rs：处理函数允许有状态
`stream_deltas` 的 `handle: fn(&SseEvent) -> Result<Vec<ChatDelta>, LlmError>` 改为泛型
`handle: H` where `H: FnMut(&SseEvent) -> Result<Vec<ChatDelta>, LlmError> + Send + 'static`；`Pump` 相应变成 `Pump<H>`，调用处 `(self.handle)(&ev)` 保持。openai.rs / anthropic.rs 传函数名的调用不需要改（函数项实现 FnMut）。http.rs 里现有测试的 `|_| Ok(Vec::new())` 仍可编译。

## 2. 新文件 `src/gemini.rs`（`pub mod gemini;`）
```rust
pub struct GeminiModel { cfg: ModelConfig, url: String }
impl GeminiModel { pub fn new(cfg: ModelConfig) -> Result<Self, LlmError>; pub(crate) fn stream_boxed(self: &Arc<Self>, req, cancel) -> Pin<Box<dyn Future<Output=Result<DeltaStream,LlmError>>+Send+'static>>; }
impl ChatModel for std::sync::Arc<GeminiModel> { ... }   // 同 anthropic.rs
pub(crate) fn build_request(cfg: &ModelConfig, req: &ChatRequest) -> serde_json::Value;
```
- URL：`{base_url 去尾斜杠}/models/{model}:streamGenerateContent?alt=sse`（base 例：`https://generativelanguage.googleapis.com/v1beta`）。空 base_url → `LlmError::Protocol`。
- 鉴权头：`x-goog-api-key: <key>`（无 key 时不发）。
- 请求体：
  - `ChatMessage::System(s)` → 顶层 `"systemInstruction": {"parts":[{"text": s}]}`（多条 System 用 `\n\n` 合并）。
  - `User(parts)` → `{"role":"user","parts":[{"text":..} | {"inlineData":{"mimeType":"image/png","data":<base64>}}]}`。
  - `Assistant{text, tool_calls}` → `{"role":"model","parts":[...]}`：text 非空时一个 `{"text":..}`；每个 tool call 一个 `{"functionCall":{"name":..,"args":<arguments 解析成 JSON 对象，解析失败用 {}>}}`，若该调用的 id 里带签名（见下）则在同一个 part 上加 `"thoughtSignature": <签名>`。
  - `Tool{call_id, content}` → `{"role":"user","parts":[{"functionResponse":{"name":<从 call_id 解析出的函数名>,"response":{"content": content}}}]}`。**连续多条 Tool 消息合并进同一个 user content 的 parts**（Gemini 要求一轮的函数结果放在一起）。
  - 相邻同角色的 content 合并 parts（Gemini 不接受连续两个同 role）。
  - `tools`：非空时 `"tools":[{"functionDeclarations":[{"name","description","parametersJsonSchema": <parameters，去掉顶层 "$schema" 键>}]}]`。
  - `"generationConfig"`：`temperature`（req 覆盖或 cfg）、`maxOutputTokens`（req 覆盖或 cfg.max_output_tokens）；思考见第 3 节。
- **调用 id 编码**（Gemini 3 要求多轮函数调用时把 `thoughtSignature` 原样送回，否则 400）：适配器生成的 id 格式为 `gm~{name}~{n}` 或（有签名时）`gm~{name}~{n}~{signature}`。`fn encode_call_id(name,&n,sig:Option<&str>)->String` 与 `fn decode_call_id(id)->(name:String, sig:Option<String>)`；对非 `gm~` 前缀的 id（其他适配器产生的历史），name 取空串→ 此时 functionResponse 的 name 用 `"tool"`，不带签名。name 中不会出现 `~`（工具名只含字母数字 `._-`）。
- 流式事件（每个 SSE `data:` 是一个 GenerateContentResponse JSON）：
  - `candidates[0].content.parts[]`：`{"text":..}` 且 `"thought": true` → `ChatDelta::Reasoning`；普通 `text` → `ChatDelta::Text`；`{"functionCall":{"name","args"}, "thoughtSignature"?}` → 一个 `ToolCallStart{index, id: encode_call_id(..), name}` 加一个 `ToolCallArgs{index, fragment: args 序列化成 JSON 字符串}`；`index` 在整个流里**递增**（第一个调用 0，第二个 1……，跨 chunk 连续）——所以处理函数是有状态闭包，计数器放在闭包里。
  - `candidates[0].finishReason`：`STOP`→ 若本流出现过 functionCall 则 `Done(ToolCalls)` 否则 `Done(EndTurn)`；`MAX_TOKENS`→`Done(MaxTokens)`；其他（`SAFETY`、`RECITATION`…）→ `Done(Other(原值))`。
  - `usageMetadata.promptTokenCount` / `candidatesTokenCount` → `ChatDelta::Usage`（有就发，可能出现多次，最后一次为准）。
  - `promptFeedback.blockReason` 存在且无 candidates → `Err(LlmError::Protocol("blocked: <reason>"))`。
  - JSON 解析失败 → `LlmError::Protocol`。

## 3. 思考控制（compat.rs 增量）
在 `ThinkingWire` 增加变体 `GeminiThinking`；`apply_thinking` 对它：`Default` 不改；否则在 `body["generationConfig"]["thinkingConfig"]` 写入：`Off`→`{"thinkingBudget":0}`；`Low`→`{"thinkingLevel":"low","includeThoughts":true}`；`Medium`/`High`/`Max`→`{"thinkingLevel":"high","includeThoughts":true}`（Gemini 3 只有 low/high）。已有 `generationConfig` 对象要合并而不是覆盖。`Compat::for_provider("google")` → `thinking_wire: GeminiThinking, think_tags: false`。gemini.rs 的 build_request 最后调用 `apply_thinking(&mut body, cfg.compat.thinking_wire, cfg.thinking, None)`。

## 4. 接入
- `types.rs`：`Provider` 加 `Gemini` 变体（文档注释：Google Gemini `generateContent` API）。
- `lib.rs`：`client()` 分派 `Provider::Gemini` → `AnyModel::Gemini(Arc<GeminiModel>)`；`AnyModel` 的 `config`/`stream` 加分支；`list_models`：Gemini 用 `GET {base}/models`，头 `x-goog-api-key`，结果 `models[].name` 去掉 `models/` 前缀。
- `catalog.rs`：`base_url_for` 对 google 仍用内置表（已有），不改。

## 5. 测试（至少 22 个，全部离线）
- build_request：system 合并为 systemInstruction；user 文本+图片；assistant 文本+两个调用（args 为对象、非法 args → {}）；带签名的 id → part 上有 thoughtSignature；连续三条 Tool 合并成一个 user content 且 name 正确；非 gm~ id 的 Tool → name "tool"；相邻同 role 合并；tools → parametersJsonSchema 且去掉 $schema；无 tools 时没有 tools 键；temperature/maxOutputTokens；思考四档 + generationConfig 合并。
- id 编解码往返（有/无签名；签名里含 `=`、`/`、`+`）。
- 流：文本、thought 文本→Reasoning、两个 chunk 各一个 functionCall → index 0 与 1 且 id 唯一、finishReason STOP 有/无调用、MAX_TOKENS、SAFETY、usage、blockReason→错误、坏 JSON→错误。
- `client()` 对 Gemini 返回 `AnyModel::Gemini`；空 base 报错。

done 的 summary：列出新文件、http.rs 的改动、测试数量。
