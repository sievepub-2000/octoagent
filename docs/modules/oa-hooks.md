# oa-hooks：确定性检查（M3-H1）

> 对应整合路线 M3（`docs/调研-ECC-Cordis-WeKnora整合-2026-09-26.md` §2.2「hooks：以 `hooks` 服务落地，用于确定性检查」）。作者：云端主开发会话，2026-09-27。
> 吸收 ECC hooks 的思路（在模型上下文之外执行的确定性检查），不引入其 Node 运行时。

## 1. 职责与边界

在 agent 调用工具的前后、会话开始和结束时，运行**不经过模型的确定性检查**。例如"保存 .docm 前必须审批""写文件后提醒核对""禁止在某目录下删除文件"。

- **只能收紧，不能放宽**：hook 可以拒绝一次调用，或者要求用户审批；**不能**跳过审批矩阵（`oa_agent::policy::decide`）要求的审批，`Destructive` 永远要审批。
- **不依赖 `oa-agent`**：将来由 agent 引擎调用本模块，反向依赖会成环。工具名、风险等级用字符串传，取值就是 `oa_agent::Risk` 的 serde 名（`read`、`edit_doc`、`save_file`、`file_system`、`network`、`external`、`destructive`），由测试保证两边一致。
- 本模块**不接入**引擎和 app，接入由本机决定（见 §9）。

## 2. 对外接口

```rust
// 事件（经 oa-kernel 派发）
pub struct BeforeToolCall { pub tool: String, pub risk: String, pub args: serde_json::Value }
pub struct AfterToolCall  { pub tool: String, pub risk: String, pub args: serde_json::Value, pub ok: bool }
pub struct SessionStarted { pub session: String }
pub struct SessionEnded   { pub session: String }

pub enum Check { Ask(String), Deny(String) }                 // 单个 hook 的意见
pub enum Verdict { Allow, Ask(Vec<String>), Deny(Vec<String>) } // 汇总：有 Deny 取 Deny，否则有 Ask 取 Ask

// 引擎侧调用
pub fn before_tool(ctx: &Context, call: &BeforeToolCall) -> Verdict;
pub fn after_tool(ctx: &Context, call: &AfterToolCall) -> Vec<String>;   // 追加到工具结果里的提示

// 插件侧注册（随插件卸载自动撤下）
pub fn on_before_tool(ctx, f: impl Fn(&BeforeToolCall) -> Option<Check>) -> Result<(), KernelError>;
pub fn on_after_tool(ctx, f: impl Fn(&AfterToolCall) -> Option<String>) -> Result<(), KernelError>;

// 声明式规则
pub struct RulesPlugin;  // RulesPlugin::from_toml(name, text) -> Result<Self, HookError>
pub fn rules_schema() -> serde_json::Value;  // 规则文件的 JSON Schema
```

## 3. 规则文件（TOML）

```toml
schema_version = 1

[[rules]]
name = "启用宏的文档保存前要审批"
event = "before_tool"          # before_tool | after_tool
tools = ["document.save"]      # 可选；支持 * 通配；不写 = 任何工具
risks = ["save_file"]          # 可选；不写 = 任何风险
arg = { key = "path", contains = ".docm" }   # 可选；参数里某个字段包含某段文字（不分大小写）
action = "ask"                 # before_tool：ask | deny；after_tool：note
message = "这个文件可以包含宏，保存前请确认。"

[[rules]]
name = "写文件失败后提示检查路径"
event = "after_tool"
tools = ["file.*"]
ok = false                     # 仅 after_tool：true = 只看成功，false = 只看失败，不写 = 都看
action = "note"
message = "写入失败时先确认路径在允许的文件夹里。"
```

加载时校验：TOML 语法、`schema_version`、未知字段、`action` 与 `event` 是否搭配、风险名是否存在、`tools` 通配是否为空。任何一条不合格，整个文件拒绝加载（不做"部分生效"）。

## 4. 内部结构

- `events.rs`：事件类型、`Check` / `Verdict`、`before_tool` / `after_tool` 汇总、注册辅助函数。
- `rules.rs`：规则文件模型、校验、匹配（通配、参数包含）、`RulesPlugin`。
- `error.rs`：`HookError`。

## 5. 线程与生命周期

与 `oa-kernel` 相同：派发时先取监听者快照，不持锁调用；hook 必须快速返回、不做 I/O（它们在每次工具调用的关键路径上）。

## 6. 错误与错误码

| 错误码 | 变体 | 含义 |
|---|---|---|
| OA-AGENT-0201 | `Parse` | 规则文件不是合法 TOML，或含未知字段 |
| OA-AGENT-0202 | `Version` | `schema_version` 不支持 |
| OA-AGENT-0203 | `InvalidRule` | 某条规则不合格（动作与事件不搭、风险名不存在、通配为空） |

## 7. 性能预算

每次工具调用额外遍历一遍规则，规则数预计几十条以内，微秒级。

## 8. 安全考虑

- 规则文件只能收紧行为，恶意或写错的规则最多导致"多问一次"或"被拒绝"，不会放行原本要审批的操作。
- 规则消息会显示给用户、追加到给模型的工具结果中；不含文档正文。

## 9. 接入建议（C3 已在 app 层实施，见 `oa-kernel.md` §12 末尾；引擎内接入仍待定）

在 `oa-agent/src/engine.rs` 审批矩阵之前：`Deny` → 不执行，把原因作为工具结果返回给模型；`Ask` → 即使矩阵允许也弹审批，原因放进审批详情。工具执行后：`after_tool` 返回的提示追加到工具结果末尾。会话开始 / 结束时 `emit(SessionStarted / SessionEnded)`，供后续 M3 的会话摘要使用。

## 10. 测试策略

单元测试覆盖汇总规则、通配、参数匹配、各类校验错误；集成测试用 `oa-kernel` 装载 `RulesPlugin` 与自定义 hook 插件，验证卸载后 hook 失效；dev-dependency 上用 `oa_agent::Risk` 的 serde 名校验风险名表。

## 11. 未决问题

- 规则文件放在哪里、设置里怎么编辑：交给本机结合 `oa-config` 决定。
- "本能"（instincts，带置信度的行为模式）与会话摘要属于 M3 后续步骤，另行设计。

## 12. 验证情况（2026-09-27，Linux）

- `cargo test -p oa-hooks`：3 项单元测试（通配、参数匹配、汇总）+ 9 项集成测试（规则 ask / deny / 放行、after_tool 成功失败过滤、多插件汇总与卸载、无 hook 时放行、会话事件、整文件拒绝的各类校验错误、空文件、JSON Schema）+ 1 项文档测试全部通过。
- 风险名表与 `oa_agent::Risk` 的 serde 名一致（dev-dependency 测试）。
- `cargo clippy -p oa-hooks --all-targets -- -D warnings` 零警告；新文件按 `rustfmt.toml` 格式化。
- 纯 Rust，不涉及 Office 和界面；尚未接入引擎，接入见 §9。
