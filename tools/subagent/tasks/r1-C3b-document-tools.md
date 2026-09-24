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
  - crates/oa-tools/src/lib.rs
  - crates/oa-tools/src/document.rs
  - crates/oa-tools/Cargo.toml
  - crates/oa-office/src/lib.rs
  - crates/oa-office/src/read.rs
  - crates/oa-office/src/edit.rs
  - crates/oa-office-com/src/save.rs
  - docs/design/10-工具契约与统一接口.md
max_iters: 140
---
# 任务卡 r1-C3b：五个文档工具实现 `oa_agent::Tool`（oa-tools）

## 背景
- 工具契约 `oa_agent::Tool`、`ToolContext`、`DocSlot`/`AttachedDoc`、`HostServices`（含 `dock_to`）、`ToolOutput`、`ToolError`、`Risk`、`AppMask` 见预读 `crates/oa-agent/src/lib.rs`。
- `crates/oa-tools/src/document.rs` 已有五个工具的**参数类型**（`ReadArgs`/`EditArgs`/`SaveArgs`/`CreateArgs`/`LocateArgs`）与路径辅助函数，**保留它们及现有测试不动**，在其下方新增实现。
- Office 驱动是消息式的：`ctx.office.as_ref()?.submit(OfficeRequest::…)` 返回 tokio oneshot `Reply`，`.await` 得到 `Result<Result<OfficeResponse, OfficeError>, RecvError>`。
- 不得修改 Cargo.toml、不得新增依赖。`oa-agent` 以外的 crate 源码只读。

## 1. 公共 API
```rust
// src/document.rs
pub struct DocumentRead;   pub struct DocumentEdit;   pub struct DocumentSave;
pub struct DocumentCreate; pub struct DocumentLocate;
// src/lib.rs
pub fn register_all(reg: &mut oa_agent::registry::ToolRegistry);   // 注册上面五个（Arc::new）
```
五个工具的 `apps()` 都是 `AppMask::ALWAYS`（统一工具，不按程序过滤）。`schema()`：`serde_json::to_value(schemars::schema_for!(XxxArgs))`，失败时返回 `{"type":"object"}`（不得 unwrap）。

## 2. 共用辅助（`document.rs` 内私有）
```rust
fn current(ctx: &ToolContext) -> Result<AttachedDoc, ToolError>;
// 无文档 → ToolError::Retryable("No document is attached. Ask the user to dock the panel beside a document, or create one with document.create.")
async fn submit(ctx: &ToolContext, req: OfficeRequest) -> Result<OfficeResponse, ToolError>;
// ctx.office 为 None → Fatal("Office automation is not available on this machine.")
// oneshot 被丢弃 → Fatal("The Office driver stopped responding.")
fn map_office_error(e: OfficeError) -> ToolError;
```
`map_office_error` 映射：
| OfficeError | ToolError | 说明文字（给模型，英文） |
|---|---|---|
| Busy(ms) | Retryable | "Office is busy (a dialog is open or the user is editing a cell). Wait a moment and retry the same call." |
| InvalidArgument / UnknownMember / Unsupported / Com | Retryable | 原错误文本（模型据此改参数或换做法） |
| ReadOnly / ProtectedView | Fatal | "The document is read-only (or in Protected View). Tell the user to enable editing, or save a copy with document.save {where: as}." |
| Blocked | Fatal | 原文本 |
| Disconnected / UnknownSession / NotAttachable | Fatal | "The document window was closed or is no longer reachable." |

## 3. 各工具
**document.read** · Risk::Read · `title` = `"读取 {doc 标签}：{查询中文名}"`（summary→"结构与正文"，paragraphs→"第 a–b 段"，range→"区域 X"，slide→"第 n 张幻灯片"，find→"查找「t」"，其余→"内容"）；`title` 拿不到文档时用 `"读取文档"`。
执行：`current` → `OfficeRequest::Read{session, query}` → `OfficeResponse::Read(r)` → `content` = `serde_json::json!({"truncated": r.truncated, "data": r.data}).to_string()`；`summary` = `"已读取"`（truncated 时 `"已读取（结果被截断，可缩小范围再读）"`）；`undo: None`。其他响应变体 → Fatal("unexpected driver reply")。

**document.edit** · Risk：`ops` 中含 `DeleteSheet` / `DeleteSlide` → `Destructive`；含 `Delete { target: Target::Document }` → `Destructive`；参数解析失败 → `EditDoc`；否则 `EditDoc`。`title` = `"{label}"`（label 为空时 `"编辑文档（{n} 项操作）"`）。
执行：参数反序列化失败 → `InvalidArgs(错误文本)`；`ops` 为空 → `InvalidArgs("ops must contain at least one operation")`；`OfficeRequest::Apply{session, ops, mode: ctx.write_mode.clone(), label, control: ctx.control.clone(), progress: ctx.progress.clone()}` → `Applied(report)`；`report.cancelled` 为 true → `Err(ToolError::Cancelled)`；成功 `content` = `json!({"summary": report.summary, "chars_written": report.chars_written, "affected": report.affected}).to_string()`，`summary` = `report.summary`，`undo: Some(report.undo)`，`snapshot: report.snapshot`。

**document.save** · Risk：`InPlace` → `SaveFile`；`As`/`Pdf` → `SaveFile`（新路径总是去重，不会覆盖）。`title`：InPlace→`"保存 {标签}"`，As→`"另存为 {path}"`，Pdf→`"导出 PDF {path}"`。
执行：`current` → 若 `keep_original` 为 true：先 `OfficeRequest::Info{session}` 取 `DocInfo.path`，有路径时调用 `oa_office_com::save::make_backup(&path, &backup_stamp(now_local()))`（`#[cfg(windows)]`；非 Windows 跳过），失败 → Fatal；没有路径（从未保存的新文档）→ 忽略备份。然后 `OfficeRequest::Save{session, target: save_target_of(&args, doc.kind)}` → `Saved`；`content` = `json!({"saved": true, "target": <SaveTarget 的路径或 "in_place">, "backup": <备份路径或 null>}).to_string()`；`undo: None`。

**document.create** · Risk：`save_now && title.is_some()` → `SaveFile`，否则 `EditDoc`。`title`：`"新建 {Word/Excel/PowerPoint} 文档「{title}」"`（无标题时去掉「」部分）。
执行：`OfficeRequest::Create{kind, template: None, visible: true}` → `Created{session, info, window}`；若 `save_now` 且有 title：`OfficeRequest::Save{session, target: SaveTarget::SaveAs{path: new_document_path(title, kind).display().to_string()}}`；然后 `ctx.doc.set(Some(AttachedDoc{session, app: info.app, kind, label: format!("{} · {}", 程序中文名, 文件名或 info.name), window: window.clone()}))`；有 `window` 时调用 `ctx.services.dock_to(&w)`，失败只 `tracing::warn!` 不报错。`content` = `json!({"created": true, "name": 文件名或 info.name, "path": 路径或 null, "docked": bool}).to_string()`；`summary` = `"已新建 {文件名}"`；`undo: None`。
程序中文名：Word→"Word"，Excel→"Excel"，PowerPoint→"PowerPoint"。

**document.locate** · Risk::Read · `title` = `"定位到修改位置"`。描述里必须写明：**只在用户要求查看位置时使用——它会移动用户的光标/选区，而用户可能正在同一窗口里编辑**。执行：`OfficeRequest::Select{session, target}` → `Selected`；`content` = `"{\"selected\":true}"`。

每个工具的 `description()`：英文，≤ 400 字符，包含一个最小 JSON 示例（示例必须能被对应 Args 类型反序列化——写测试验证）。

## 4. 测试（`tests/document_tools.rs`，至少 22 个，离线）
写 `FakeDriver: OfficeDriver`：内部 `Mutex<Vec<String>>` 记录收到的请求种类（"read"/"apply"/"create"/"save"/"info"/"select"），按预设队列 `Mutex<VecDeque<Result<OfficeResponse, OfficeError>>>` 回复（用 `tokio::sync::oneshot::channel` 立即 send）；`FakeHost: HostServices` 记录 `dock_to` 调用。构造 `ToolContext` 的辅助函数（`services` 用 FakeHost、`progress` 用空闭包、`control` 用 `RunControl::new()`、`write_mode` 用 `WriteMode::Instant`、`allowed_dirs` 空）。覆盖：
- 无文档时 read/edit/save/locate 都返回 Retryable 且文本含 "document.create"；
- read 成功的 content 是合法 JSON 且含 truncated；
- edit：Destructive 判定三种情况；空 ops → InvalidArgs；参数 JSON 错 → InvalidArgs；cancelled → Cancelled；成功时 undo 为 Some；
- create：无标题不发 Save；有标题发 Create 再 Save(SaveAs，路径以 .docx 结尾)；`DocSlot` 被更新；有 window 时 dock_to 被调用一次；
- save：InPlace 请求顺序；`keep_original` 且 Info 无路径时不报错；
- locate 发 Select；
- 错误映射表每一行至少一个断言；`ctx.office == None` → Fatal；
- 五个工具的 description 示例都能反序列化为对应 Args；schema 都是 object 且 `register_all` 后 registry 有 5 个名字 `document.create/edit/locate/read/save`。

done 的 summary 用中文列出：每个工具的风险判定、错误映射、测试数量。
