---
root: .
allow:
  - crates/oa-agent/src/registry.rs
  - crates/oa-agent/src/policy.rs
  - crates/oa-agent/src/guard.rs
check:
  - cargo clippy -p oa-agent --all-targets --message-format short -- -D warnings
  - cargo test -p oa-agent --message-format short
context:
  - crates/oa-agent/src/lib.rs
  - crates/oa-llm/src/lib.rs
  - docs/design/07-Agent与模型.md
max_iters: 80
---
# 任务卡 v1-C1：工具注册表、审批策略、护栏（oa-agent）

## 背景
`oa-agent/src/lib.rs`（预读）已定义 `Tool`、`Risk`、`AppMask`、`ToolOutput`、`AgentEvent` 等契约；`oa-llm`（预读）定义了 `ToolSpec`。本任务实现三个纯逻辑模块，供引擎（v1-C2）使用。设计依据：`07-Agent与模型.md` §10.4、§10.5、§10.9。

## registry.rs
```rust
pub struct ToolRegistry { /* Vec<Arc<dyn Tool>> + name index */ }
impl ToolRegistry {
    pub fn new() -> Self;
    pub fn register(&mut self, tool: std::sync::Arc<dyn crate::Tool>);   // 重名时后注册者覆盖并 warn
    pub fn get(&self, name: &str) -> Option<std::sync::Arc<dyn crate::Tool>>;
    /// Tools offered to the model for the attached app (§10.4: filtered to keep small models focused).
    pub fn available(&self, app: Option<oa_core::AppKind>) -> Vec<std::sync::Arc<dyn crate::Tool>>;
    pub fn specs(&self, app: Option<oa_core::AppKind>) -> Vec<oa_llm::ToolSpec>;   // name/description/schema
    pub fn names(&self, app: Option<oa_core::AppKind>) -> Vec<&'static str>;
}
impl Default for ToolRegistry;
/// Map an AppKind to the AppMask bit: Word/WpsWriter→WORD, Excel/WpsSheets→EXCEL, PowerPoint/WpsPresentation→PPT, 其他→OTHER；None（未吸附）→OTHER。
pub fn mask_for(app: Option<oa_core::AppKind>) -> crate::AppMask;
```
`available` 规则：`tool.apps()` 与 `mask_for(app)` 相交，或 `tool.apps() == AppMask::ALWAYS`。结果按名称排序（稳定前缀，利于模型服务端前缀缓存）。

## policy.rs（§10.5 审批矩阵）
```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum ApprovalPolicy { EveryStep, DangerousOnly, FullAuto }
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum Decision { Allow, Ask }
/// `granted`: the user already chose "allow for session" for this (risk, scope).
pub fn decide(policy: ApprovalPolicy, risk: crate::Risk, granted: bool) -> Decision;
pub struct SessionGrants { /* Mutex<HashSet<(Risk, String)>> */ }
impl SessionGrants { pub fn new() -> Self; pub fn grant(&self, risk: crate::Risk, scope: &str); pub fn is_granted(&self, risk: crate::Risk, scope: &str) -> bool; pub fn clear(&self); }
/// Pending approval requests: the engine registers one and awaits the user's decision.
pub struct ApprovalBroker { /* Mutex<HashMap<u64, tokio::sync::oneshot::Sender<oa_core::bus::ApprovalDecision>>> + AtomicU64 */ }
impl ApprovalBroker {
    pub fn new() -> Self;
    pub fn request(&self) -> (u64, tokio::sync::oneshot::Receiver<oa_core::bus::ApprovalDecision>);
    pub fn resolve(&self, id: u64, d: oa_core::bus::ApprovalDecision) -> bool;   // 未知 id 返回 false
    pub fn cancel_all(&self);                                                   // 丢弃全部（等待方收到 Err → 视为 Deny）
}
```
矩阵（"✓"=Allow，"?"=Ask）：
| 风险 | EveryStep | DangerousOnly | FullAuto |
|---|---|---|---|
| Read | ✓ | ✓ | ✓ |
| EditDoc | ? | ✓ | ✓ |
| SaveFile | ? | ? | ✓ |
| FileSystem | ? | ? | ? |
| Destructive | ? | ? | ? |
| Network / External | ? | ?（granted 时 ✓） | ?（granted 时 ✓） |
另外：任何策略下，`granted == true` 且风险不是 Destructive 时返回 Allow（EveryStep 下 EditDoc granted 也 Allow）。Destructive 永远 Ask。

## guard.rs（§10.9 护栏）
```rust
#[derive(Clone, Debug, PartialEq, Eq)] pub enum GuardTrip { IdenticalTurns, AllErrorTurns, ParseFailures, UnknownTools, StepLimit }
pub struct GuardConfig { pub max_steps: u32 /*60*/, pub identical_turns: u32 /*3*/, pub all_error_turns: u32 /*8*/, pub parse_failures: u32 /*3*/, pub unknown_tools: u32 /*3*/, pub same_failure: u32 /*2*/ }
impl Default for GuardConfig;
pub struct Guards { /* counters */ }
impl Guards {
    pub fn new(cfg: GuardConfig) -> Self;
    /// Called once per model turn with a signature of (assistant text + tool calls) and whether every tool in it failed.
    pub fn on_turn(&mut self, signature: &str, tool_count: u32, all_failed: bool) -> Option<GuardTrip>;
    pub fn on_step(&mut self) -> Option<GuardTrip>;                  // 每执行一个工具调用一次；超过 max_steps → StepLimit
    pub fn on_parse_failure(&mut self) -> Option<GuardTrip>;         // 连续计数；on_parse_success 清零
    pub fn on_parse_success(&mut self);
    pub fn on_unknown_tool(&mut self) -> Option<GuardTrip>;
    /// Same tool + same args failing again: returns a hint for the model ("try a different approach"), no trip.
    pub fn on_tool_result(&mut self, tool: &str, args: &str, ok: bool) -> Option<String>;
    pub fn steps(&self) -> u32;
}
pub fn turn_signature(text: &str, calls: &[(String, String)]) -> String;   // 规范化：去首尾空白 + 工具名与参数（参数 JSON 解析后按键排序再序列化，解析失败用原文）
```
规则：`on_turn` 中相同签名连续出现达到阈值 → IdenticalTurns（不同签名重置）；`tool_count > 0 && all_failed` 连续达到阈值 → AllErrorTurns（出现成功重置）；纯文本回合（tool_count == 0）不计入错误回合。

## 测试（至少 20 个）
registry：过滤（Word 吸附时出现 word.* 与 ALWAYS 工具、不出现 excel.*）、排序、覆盖注册、`mask_for`；policy：矩阵每个格子各至少一个断言、granted 行为、Destructive 永远 Ask、broker 请求/解决/未知 id/cancel_all；guard：三种连续计数与重置、StepLimit、签名规范化（JSON 键顺序不同视为相同）、同一失败提示。测试里用一个最小的假 `Tool` 实现。
