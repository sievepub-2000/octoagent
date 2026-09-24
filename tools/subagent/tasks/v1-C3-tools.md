---
root: .
allow:
  - crates/oa-tools/src/**
  - crates/oa-tools/tests/**
check:
  - cargo clippy -p oa-tools --all-targets --message-format short -- -D warnings
  - cargo test -p oa-tools --message-format short
context:
  - crates/oa-agent/src/lib.rs
  - crates/oa-agent/src/registry.rs
  - crates/oa-office/src/lib.rs
  - crates/oa-office/src/read.rs
  - crates/oa-office/src/edit.rs
  - docs/design/07-Agent与模型.md
max_iters: 120
---
# 任务卡 v1-C3：工具集（oa-tools）

## 背景
`oa-agent::Tool`（预读 lib.rs）是工具契约；工具通过 `ctx.office`（`OfficeDriver`）提交 `OfficeRequest` 并 `await` 回复（`Reply` 是 tokio oneshot Receiver）。编辑原语 `EditOp`、读取 `ReadQuery` 见预读的 `oa-office`。本 crate 为模型提供**少而精**的工具（小模型更容易用对），把参数翻译为 `ReadQuery` / `EditOp`。

## 公共 API
```rust
pub fn register_all(reg: &mut oa_agent::registry::ToolRegistry);   // 注册下面全部工具
```
每个工具：一个参数结构体（`#[derive(Deserialize, JsonSchema)]`，字段有英文 `///` 文档，`schema()` 用 `serde_json::to_value(schemars::schema_for!(Args))`），`description()` 为英文（≤ 350 字符，含一个简短 JSON 示例），`title()` 返回**中文**步骤标题（如 `"在 Word 中写入文本"`，带关键参数摘要，如 `"在 Word 中改写第 3–5 段"`）。

## 工具清单（名称 · 适用 · 风险 · 映射）
**通用（AppMask::ALWAYS）**
- `context.get` · Read · `Read{Summary}`；未吸附时返回 `{"attached": false}`。
- `ui.ask_user {question, options: [string]}` · Read · `ctx.services.ask_user(task, …)`（在 `tokio::task::spawn_blocking` 中调用），返回用户回答。
- `office.create {kind: "word"|"excel"|"ppt", template?: string}` · EditDoc · `OfficeRequest::Create{visible: true}`；返回新文档信息。
- `office.invoke {path, member, kind: "get"|"put"|"call", args}` · 风险：`get`→Read，其余→EditDoc · `OfficeRequest::Invoke`（驱动内有安全拒绝清单）。说明中强调"只在专用工具做不到时使用"。
- `office.save {mode: "save"|"save_as"|"export_pdf", path?}` · `save`→SaveFile，`save_as`/`export_pdf`→SaveFile · `OfficeRequest::Save`；路径必须在 `ctx.allowed_dirs` 之一下面（规范化后比较），否则 `ToolError::InvalidArgs`。
- `clipboard.read_text` · Read · `ctx.services.clipboard_text()`。
- `file.list {dir}` / `file.read_text {path, max_chars?}` · Read · 仅限 allowed_dirs；`read_text` 只读 UTF-8 文本类扩展名（txt md csv json xml html log），最多 50 000 字符。
**Word（AppMask::WORD）**
- `word.read {what: "outline"|"selection"|"paragraphs"|"section"|"table"|"review"|"find", from?, to?, index?, text?, max_chars?}` · Read → 对应 `ReadQuery`。
- `word.write_text {target, at, text, style?}` · EditDoc · `WriteText`。`target` 采用简化字符串：`"selection"`、`"document"`、`"paragraphs:3-5"`、`"find:原文片段"`（第 1 次出现）或 `"find:片段#2"`；`at`：`replace|before|after|start|end`，默认 `replace`。写一个 `parse_target(&str) -> Result<Target, String>`。
- `word.delete {target}` · EditDoc。
- `word.format {target, font?, size?, bold?, italic?, underline?, color?, highlight?, alignment?, first_line_indent_chars?, space_before_pt?, space_after_pt?, line_spacing?}` · EditDoc → `FormatText` 和/或 `FormatParagraph`（同一批 ops）。
- `word.apply_style {target, style}` · EditDoc。`word.list {target, numbered: bool|null}` · EditDoc。
- `word.find_replace {find, replace, match_case?, whole_word?, all?}` · EditDoc。
- `word.insert_table {target, at, rows: [[string]], header?, style?}` · EditDoc。`word.insert_image {target, at, path, width_pt?}` · EditDoc（path 需在 allowed_dirs）。
- `word.page {action: "page_break"|"section_break"|"header_footer"|"page_setup"|"toc", header?, footer?, page_numbers?, orientation?, paper?, margins_cm?, levels?, target?}` · EditDoc。
- `word.review {action: "comment"|"track_changes_on"|"track_changes_off", target?, text?}` · EditDoc。
**Excel（AppMask::EXCEL）**
- `excel.read {what: "sheets"|"range"|"selection"|"find", sheet?, address?, formulas?, text?, max_cells?}` · Read。
- `excel.write_range {sheet?, top_left, values: [[any]]}` · EditDoc。`excel.set_formula {sheet?, address, formula, fill_to?}` · EditDoc。
- `excel.format_cells {sheet?, address, number_format?, bold?, italic?, color?, fill?, border?, h_align?, wrap?, column_width?, autofit?}` · EditDoc。
- `excel.sort {sheet?, address, key_column, descending?, has_header?}` · EditDoc。`excel.filter {sheet?, address, on}` · EditDoc。
- `excel.conditional_format {sheet?, address, rule}` · EditDoc。`excel.create_table {…}` · EditDoc。`excel.create_chart {sheet?, source, chart_type, title?, anchor?}` · EditDoc。`excel.create_pivot {…}` · EditDoc。
- `excel.sheet {action: "add"|"rename"|"delete"|"freeze", name?, to?, cell?, sheet?}` · `delete`→Destructive，其余 EditDoc。
**PowerPoint（AppMask::PPT）**
- `ppt.read {what: "slides"|"slide"|"selection"|"find", index?, text?}` · Read（slides→Summary）。
- `ppt.add_slide {after?, layout, title?, body?: [string], notes?}` · EditDoc。
- `ppt.write_text {slide, shape: int|string, at?, text}` · EditDoc。`ppt.add_textbox {…}` / `ppt.add_shape {…}` · EditDoc。
- `ppt.slide {action: "delete"|"move"|"duplicate"|"notes", index, to?, notes?}` · `delete`→Destructive，其余 EditDoc。
- `ppt.design {theme_path?, font?}` · EditDoc。

## 执行约定
- 没有吸附文档（`ctx.doc` 为 None）而工具需要文档 → `ToolError::Retryable("No document is attached. Ask the user to dock the panel to a document, or create one with office.create.")`。
- 修改类工具统一：`OfficeRequest::Apply { session, ops, mode: ctx.write_mode.clone(), label: format!("OctoAgent · {}", title), control: ctx.control.clone(), progress: ctx.progress.clone() }`，把 `EditReport` 转为 `ToolOutput { content: JSON {summary, chars_written, cancelled, affected}, summary: report.summary, undo: Some(report.undo), snapshot: report.snapshot }`；`cancelled == true` → `ToolError::Cancelled`。
- `OfficeError` 映射：`Busy`/`InvalidArgument`/`UnknownMember` → `Retryable`（消息带上错误文本，让模型调整）；`Blocked` → `Retryable`（"blocked by security policy: …"）；`Disconnected`/`UnknownSession`/`NotAttachable` → `Fatal`；其余 → `Retryable`。
- 读类工具的 `content` 用 `ReadResult.data` 序列化，并附 `"truncated": bool`。

## 测试（`tests/tools.rs`，至少 16 个）
写一个 `FakeDriver`（实现 `OfficeDriver`，记录收到的请求并按预设回复）与 `FakeHost`（实现 `HostServices`）。覆盖：注册数量与名称唯一；每个工具的 schema 是对象且 `required` 合理；`parse_target` 各格式与错误；`word.write_text` 生成正确的 `EditOp` 与 label；`word.format` 同时生成两个 op；`excel.sheet delete` 风险为 Destructive；`office.save` 路径不在允许目录被拒；未吸附时返回 Retryable 提示；`OfficeError::Busy` 映射为 Retryable；`cancelled` 映射为 Cancelled；title 为中文。
