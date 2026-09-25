---
root: .
allow:
  - crates/oa-tools/src/**
  - crates/oa-tools/tests/**
check:
  - cargo clippy -p oa-tools --all-targets --message-format short -- -D warnings
  - cargo test -p oa-tools --message-format short
context:
  - docs/design/11-双模式工作流.md
  - crates/oa-agent/src/lib.rs
  - crates/oa-tools/src/lib.rs
  - crates/oa-tools/src/document.rs
  - crates/oa-tools/tests/document_tools.rs
  - crates/oa-office/src/lib.rs
max_iters: 140
---
# 任务卡 w1-C：双模式下的文档工具 + `file.write` + 产出校验（oa-tools）

## 背景（先读 docs/design/11-双模式工作流.md §11.2、§11.3）
`oa_agent::ToolContext` 新增了 `mode: WorkMode`（Foreground/Background）与 `output_dir: Option<Arc<PathBuf>>`。同一套工具在两种模式下都要能用；模式只决定后端。另一张卡正在给 `oa_office::OfficeRequest` 加 `Close { session, save }` / `OfficeResponse::Closed`——**本卡不要依赖它**（不要引用这两个变体），校验里的"重新打开"用 Read 实现。
不得改 Cargo.toml、不得加依赖；不要 unwrap。

## 1. 已有工具的双模式行为（document.rs）
- **路径**：新函数 `fn output_path(ctx, title_or_name, kind) -> PathBuf`：后台模式且有 `output_dir` → 放到 `output_dir` 下（名字规则同 `new_document_path`：safe_stem + 扩展名 + 去重）；前台 → 现有桌面规则。`document.create` 与 `document.save {where: as}` 的"只有文件名"情况都走它（后台模式下给了绝对路径也要**强制落在 output_dir 里**——取文件名部分；防止模型把文件写到任意位置）。
- **document.create**：后台模式 → `OfficeRequest::Create { visible: false }`，**不调用** `services.dock_to`，返回 content 里 `"docked": false, "mode": "background"`；标题缺失时后台模式默认用 `"未命名"` 并且**必须保存**（后台产出物一定是文件）。
- **document.locate**：后台模式 → `ToolError::Retryable("document.locate is only available in the foreground mode")`（让模型别再调）。
- **description** 各补一句：在后台模式下文件保存到输出文件夹，看不到窗口。

## 2. 新工具 `file.write`（新文件 src/file.rs，`register_all` 注册，共 6 个工具）
```rust
/// Arguments of `file.write`.
pub struct FileWriteArgs {
    /// File name (no folder). The extension picks the format: .md .txt .csv .html .json
    pub name: String,
    /// Full file content. For .csv, a header row first; for .json, valid JSON.
    pub content: String,
    /// Replace an existing file with the same name in the output folder (default false = make the name unique).
    #[serde(default)] pub overwrite: bool,
}
```
- 只允许扩展名 `md|markdown|txt|csv|html|htm|json`（大小写不敏感），其他 → `InvalidArgs` 并列出允许的扩展名（docx/xlsx/pptx 提示改用 document.create）。
- 目标目录：后台 = `output_dir`；前台 = 桌面。名字经 `safe_stem` 净化；不覆盖时去重。
- `.json` 写前用 serde_json 校验合法，不合法 → `InvalidArgs`（附解析错误）。`.csv` 校验每行字段数一致（按 RFC4180 的简单解析：引号内逗号不算分隔），不一致 → `InvalidArgs` 指出第几行。
- 以 UTF-8 写（.csv 写 UTF-8 BOM，便于 Excel 打开中文）；写后**回读比对**，不一致 → `Fatal`。
- Risk：`SaveFile`（覆盖已有文件时 `Destructive`）。`apps() = ALWAYS`。title：`"写入 {name}"`。
- 返回 content：`{"path": ..., "bytes": n, "verified": true}`。

## 3. 产出校验（新文件 src/verify.rs，公开给调度器用）
```rust
pub struct Verdict { pub ok: bool, pub problems: Vec<String> }
/// Inspect a document read summary (the JSON `data` of a Read(Summary)) of a finished job.
/// Excel: any cell value that is an error literal (#REF!, #VALUE!, #NAME?, #DIV/0!, #N/A, #NUM!, #NULL!, #SPILL!, #CALC!) → problem naming the sheet/cell if present in the JSON.
/// Word: empty body text → problem. PowerPoint: zero slides or every slide without text → problem.
pub fn verify_summary(kind: oa_core::DocKind, summary: &serde_json::Value) -> Verdict;
/// For file.write outputs: re-read the file and check it is non-empty and (json) parses / (csv) has consistent columns.
pub fn verify_text_file(path: &std::path::Path) -> Verdict;
```
JSON 形状不确定时要宽松：递归遍历所有字符串值找错误字面量；找不到结构就只做"非空"检查。

## 4. 测试（至少 20 个，扩充 tests/document_tools.rs，另建 tests/file_tools.rs）
后台 create：Create 的 visible=false、不 dock、路径在 output_dir、无标题仍保存为"未命名"；后台 save-as 给绝对路径被强制落回 output_dir；后台 locate 报 Retryable；前台行为不变（现有测试全过）；file.write：各扩展名、非法扩展名、json 非法、csv 列数不一致（含引号内逗号的合法行）、去重与 overwrite、Destructive 判定、csv 有 BOM、回读校验；verify_summary：Excel 错误值（嵌套 JSON 深处）、Word 空文、PPT 零页；verify_text_file。测试用 `tempfile` 做 output_dir。

done 的 summary：每个工具的模式差异、file.write 规则、校验规则、测试数量。
