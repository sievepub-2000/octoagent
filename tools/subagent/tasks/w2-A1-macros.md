---
root: .
allow:
  - crates/oa-office/src/edit.rs
  - crates/oa-office-com/src/macro_ops.rs
  - crates/oa-office-com/src/lib.rs
  - crates/oa-office-com/src/word_edit.rs
  - crates/oa-office-com/src/excel_edit.rs
  - crates/oa-office-com/src/ppt_edit.rs
  - crates/oa-office-com/src/policy.rs
  - crates/oa-agent/src/context.rs
check:
  - cargo clippy -p oa-office -p oa-office-com -p oa-tools -p oa-agent --all-targets --message-format short -- -D warnings
  - cargo test -p oa-office -p oa-office-com -p oa-agent --message-format short
context:
  - crates/oa-office/src/edit.rs
  - .tmp/salvage/macro_ops.rs
max_iters: 80
---
# 任务卡 w2-A1：宏（三个程序通用）

`.tmp/salvage/macro_ops.rs` 是上一次尝试留下的草稿（未编译通过），可以参考或复用，但以本卡为准；新文件写到 `crates/oa-office-com/src/macro_ops.rs` 并在 lib.rs 里 `mod macro_ops;`（cfg(windows)，与其它模块一致）。

## 通用规则
- 新增 `EditOp` 变体写在 `crates/oa-office/src/edit.rs`，每个变体带英文 `///` 文档（模型看到的就是这些）；op 名 serde 为 snake_case，与已有变体一致。
- 各程序的执行入口是 `*_edit.rs` 里对 `EditOp` 的 `match`，末尾已有 `other => Err(OfficeError::Unsupported(..))`，**只在需要的程序里加分支**。若编译器报某处 `match` 不完整（如 `op_name`、描述函数），补上对应分支即可。
- 你**无法真机运行 Office**：测试只测纯逻辑（常量映射、参数校验、serde 往返、错误文案）。把映射写成独立的纯函数（`fn effect_id(name) -> Result<i32, OfficeError>` 之类）以便测试。
- 不改 Cargo.toml；非测试代码不 `unwrap`；先 `run_check`，让编译器告诉你缺什么，不要长时间翻代码。大文件只按需 `read_file` 局部（给 start_line）。

## 1. 宏（三个程序通用）
```rust
/// Run a macro that already exists in the document or its template (VBA `Application.Run`).
/// `name` is the macro name, optionally qualified ("Module1.FormatReport"); up to 10 arguments.
/// Only when the user asked for this macro by name.
RunMacro { name: String, args: Vec<serde_json::Value> },
/// Add a VBA module with `code` to the document (needs "Trust access to the VBA project object
/// model" enabled by the user in the Trust Center; the document must be saved as a macro-enabled
/// file: .docm / .xlsm / .pptm).
AddMacroModule { module: String, code: String },
```
- 执行：`Application.Run(name, args…)`（Word/Excel/PowerPoint 都有；Excel 的宏名可带工作簿前缀 `'Book1.xlsm'!Macro`，原样传）；返回值（若有）放进 `affected` 描述里。
- `AddMacroModule`：`Document(Workbook/Presentation).VBProject.VBComponents.Add(1 /*vbext_ct_StdModule*/)`，`.Name = module`，`.CodeModule.AddFromString(code)`。**访问 VBProject 失败**（信任中心未开启时 COM 报错）→ 返回 `OfficeError::Blocked("需要在 Office 信任中心开启"信任对 VBA 工程对象模型的访问"——这是安全设置，请用户自己打开")`。**绝不**去改注册表 `AccessVBOM`。
- `EditOp::is_destructive()` 把 `RunMacro`、`AddMacroModule` 归为 Destructive（宏可以做任何事 → 永远弹审批）。
- `oa-office-com/src/policy.rs` 若有禁止 `Run` 的规则，只对通用 `Invoke` 路径保留；这两个显式 EditOp 走审批而不是被静默拒绝。
- `oa-agent/src/context.rs` 的系统提示把 "Never execute macros." 改为："Run or add a macro only when the user explicitly asks for it by name or purpose; it always needs the user's approval."

完成标准：至少 10 个测试（serde 往返、>10 个参数报 InvalidArgument、两个变体 `is_destructive()` 为 true、Blocked 文案、系统提示新旧文案）。
