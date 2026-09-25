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
  - crates/oa-llm/src/openai.rs
  - crates/oa-llm/src/gemini.rs
  - crates/oa-llm/src/compat.rs
max_iters: 140
---
# 任务卡 r1-P3：OpenAI Responses API 适配器（oa-llm）

## 背景
OpenAI 新模型（gpt-5.x / gpt-6 系列）与 Azure 新部署主推 Responses API（`POST {base}/responses`）。按 openai.rs / gemini.rs 的结构新增适配器。**严禁 read_file 读取 `catalog/snapshot.json`**。不得改 Cargo.toml、不得加依赖、不得改 `ChatMessage` / `ToolCall` / `ChatDelta` 的形状。`http::stream_deltas` 的处理函数已是 `FnMut` 闭包（P2 已改），可以有状态。

## 1. 新文件 `src/responses.rs`（`pub mod responses;`）
```rust
pub struct ResponsesModel { cfg: ModelConfig, url: String }   // url = {base 去尾斜杠}/responses
impl ResponsesModel { pub fn new(cfg) -> Result<Self, LlmError>; pub(crate) fn stream_boxed(...); }
impl ChatModel for std::sync::Arc<ResponsesModel> { ... }
pub(crate) fn build_request(cfg: &ModelConfig, req: &ChatRequest) -> serde_json::Value;
```
- 鉴权：`authorization: Bearer <key>`（无 key 不发）。
- 请求体：`{"model", "stream": true, "store": false, "input": [...], "max_output_tokens": req 覆盖或 cfg}`：
  - System 消息 → 顶层 `"instructions"`（多条用 `\n\n` 合并），**不**放进 input。
  - `User(parts)` → `{"role":"user","content":[{"type":"input_text","text":..} | {"type":"input_image","image_url":"data:image/png;base64,..."}]}`。
  - `Assistant{text, tool_calls}` → text 非空时 `{"role":"assistant","content":[{"type":"output_text","text":..}]}`；每个调用 `{"type":"function_call","call_id":id,"name":..,"arguments":<原始字符串>}`。
  - `Tool{call_id, content}` → `{"type":"function_call_output","call_id":..,"output":content}`。
  - tools 非空 → `"tools":[{"type":"function","name","description","parameters","strict":false}]`（Responses 的函数定义是扁平的，不嵌套 `function` 对象）。
  - **不发 temperature**（推理模型拒绝该参数）；仅当 `compat.thinking_wire` 为 `None` 且 temperature 显式在 req 里给出时才发。
  - 思考：`ThinkingLevel::Default` 不发；否则 `"reasoning": {"effort": <none|low|medium|high|xhigh>}`（`Off`→`none`，`Max`→`xhigh`），用 compat.rs 的 `nearest_effort` 无模型信息时直接用该值。另加 `ThinkingWire::ResponsesReasoning` 变体给 `apply_thinking` 用，responses.rs 调用它。
- 流式事件（SSE，`event:` 名与 `data.type` 一致；以 `data.type` 为准）：
  - `response.output_text.delta` → `Text(delta)`。
  - `response.reasoning_summary_text.delta` / `response.reasoning_text.delta` → `Reasoning(delta)`。
  - `response.output_item.added` 且 `item.type == "function_call"` → `ToolCallStart{index, id: item.call_id, name: item.name}`；**index 由闭包内计数器按出现顺序分配**，同时记下 `item.id`（以及 `output_index`）→ index 的映射。
  - `response.function_call_arguments.delta` → 用 `item_id`（没有则 `output_index`）查映射 → `ToolCallArgs{index, fragment: delta}`。
  - `response.function_call_arguments.done`：忽略（delta 已累积）；但若该调用此前**没有任何 delta**，用 `arguments` 全量补发一个 ToolCallArgs。
  - `response.completed` → `Usage{input_tokens, output_tokens}`（`response.usage`）+ `Done(有过 function_call ? ToolCalls : EndTurn)`。
  - `response.incomplete` → `Done(MaxTokens)`（`response.incomplete_details.reason == "max_output_tokens"`），否则 `Done(Other(reason))`。
  - `response.failed` / `error` → `Err(LlmError::Protocol(<error.message>))`。
  - 其他类型（`response.created`、`response.in_progress`、`content_part.*`…）忽略。

## 2. 接入
- `types.rs`：`Provider` 加 `OpenAiResponses` 变体。
- `lib.rs`：`client()` / `AnyModel` / `list_models`（与 OpenAI 兼容相同：`GET {base}/models` + Bearer）加分支。

## 3. 测试（至少 20 个，离线）
build_request：instructions 合并且不进 input；用户文本+图片；assistant 文本 + function_call 项（arguments 原样）；function_call_output；tools 扁平结构 strict:false；默认无 temperature；思考 Default 不发 / Off→none / High→high / Max→xhigh；max_output_tokens 覆盖。
流：文本 delta；reasoning summary delta；两个 function_call（added + 多个 arguments.delta，交错出现）→ index 0/1 且片段归属正确；只有 arguments.done 没有 delta 时补发全量；completed 带 usage 且有调用→ToolCalls、无调用→EndTurn；incomplete max_output_tokens→MaxTokens；failed→错误；未知类型忽略；坏 JSON→错误。`client()` 分派正确。

done 的 summary：新文件、测试数量、已知限制。
