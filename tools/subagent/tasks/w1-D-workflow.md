---
root: .
allow:
  - crates/oa-workflow/src/**
  - crates/oa-workflow/tests/**
check:
  - cargo clippy -p oa-workflow --all-targets --message-format short -- -D warnings
  - cargo test -p oa-workflow --message-format short
context:
  - docs/design/11-双模式工作流.md
  - crates/oa-workflow/Cargo.toml
  - crates/oa-agent/src/lib.rs
  - crates/oa-agent/src/engine.rs
  - crates/oa-agent/src/registry.rs
  - crates/oa-agent/src/policy.rs
  - crates/oa-agent/tests/engine.rs
  - crates/oa-tools/src/lib.rs
  - crates/oa-tools/src/verify.rs
  - crates/oa-office/src/lib.rs
  - crates/oa-llm/src/types.rs
max_iters: 160
---
# 任务卡 w1-D：工作流调度器 + `workflow.submit` 工具（oa-workflow）

## 背景（先读 docs/design/11-双模式工作流.md 全文）
两种工作模式（前台/后台）走**同一个调度接口**。一个 Workflow = 模式 + 若干 Job；一个 Job = 一个产出文件，由一个**子 agent**（独立的 `oa_agent::engine::Conversation`）完成。crate 骨架与依赖已建好（预读 Cargo.toml），不得改 Cargo.toml。`oa_tools::verify`（`verify_summary` / `verify_text_file`）由另一张卡提供（预读）；`OfficeRequest::Close { session, save }` 由另一张卡加入（若编译时不存在，见 §4 的处理方式）。

## 1. 类型（src/lib.rs + src/types.rs）
```rust
pub use oa_agent::WorkMode;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)] pub struct WorkflowId(pub uuid::Uuid);  // new(): v7
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)] pub struct JobId(pub uuid::Uuid);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)] #[serde(rename_all = "snake_case")]
pub enum OutputKind { Docx, Xlsx, Pptx, Markdown, Text, Csv, Html, Json }
impl OutputKind { pub fn extension(self) -> &'static str; pub fn doc_kind(self) -> Option<oa_core::DocKind>; /* docx→Word, xlsx→Excel, pptx→PowerPoint, 其他 None */ }
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct JobSpec {
    /// What this file is, e.g. "客户A报价单". Also the file name (without extension).
    pub title: String,
    pub kind: OutputKind,
    /// Everything the file must contain, specific to this one file.
    pub instruction: String,
}
#[derive(Clone, Debug)] pub struct Job { pub id: JobId, pub spec: JobSpec }
#[derive(Clone, Debug)] pub struct Workflow { pub id: WorkflowId, pub mode: WorkMode, pub title: String, pub jobs: Vec<Job>, pub concurrency: usize, pub output_dir: Option<std::path::PathBuf> }
#[derive(Clone, Debug, PartialEq, Serialize)] #[serde(tag = "status", rename_all = "snake_case")]
pub enum JobOutcome { Done { path: String, verified: bool, notes: Vec<String> }, Failed { error: String }, Cancelled }
#[derive(Clone, Debug)]
pub enum WorkflowEvent {
    Started { workflow: WorkflowId, mode: WorkMode, title: String, jobs: Vec<(JobId, String, OutputKind)> },
    JobStarted { workflow: WorkflowId, job: JobId },
    JobStep { workflow: WorkflowId, job: JobId, title: String },          // 来自子 agent 的 ToolStarted
    Agent { workflow: WorkflowId, job: JobId, event: oa_agent::AgentEvent }, // 原样转发（前台用于对话区）
    JobFinished { workflow: WorkflowId, job: JobId, outcome: JobOutcome },
    Finished { workflow: WorkflowId, done: usize, failed: usize, cancelled: usize },
}
```

## 2. 调度器（src/scheduler.rs）
```rust
/// Builds a fresh chat client for each job (the app builds it from settings).
pub type ModelFactory = Arc<dyn Fn() -> Result<oa_llm::AnyModel, String> + Send + Sync>;
pub struct SchedulerDeps {
    pub model: ModelFactory,
    pub registry: Arc<oa_agent::registry::ToolRegistry>,   // 子 agent 用的工具（不含 workflow.submit）
    pub foreground_office: Option<Arc<dyn oa_office::OfficeDriver>>,
    pub background_office: Option<Arc<dyn oa_office::OfficeDriver>>,
    pub services: Arc<dyn oa_agent::HostServices>,
    pub grants: Arc<oa_agent::policy::SessionGrants>,
    pub broker: Arc<oa_agent::policy::ApprovalBroker>,
    pub agent_config: oa_agent::engine::AgentConfig,
    pub session: oa_core::SessionId,
    pub today: String, pub year: i32,
}
pub struct Scheduler { /* deps + event sender: tokio::sync::broadcast::Sender<WorkflowEvent> (容量 1024) */ }
impl Scheduler {
    pub fn new(deps: SchedulerDeps) -> Arc<Self>;
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<WorkflowEvent>;
    /// Run a workflow to the end. Returns one outcome per job, in job order.
    pub async fn run(&self, wf: Workflow, cancel: tokio_util::sync::CancellationToken) -> Vec<(JobId, JobOutcome)>;
}
```
**run 规则**：
- 前台：`concurrency` 强制为 1；后台：`concurrency.clamp(1, 8)`，用 `tokio::sync::Semaphore` 并行。
- 每个 Job：
  1. 新 `Conversation`（`deps.agent_config` 的副本；**后台模式把 policy 设为 FullAuto**——后台批量生成不逐个弹审批；Destructive 仍会问，因为 decide() 本身对 Destructive 永远 Ask）。
  2. `ToolContext`：`mode = wf.mode`，`output_dir = wf.output_dir`（Arc），`office = 前台/后台对应的 driver`，`doc = DocSlot::new(None)`（每个 Job 自己的），`write_mode = Instant`，`control = RunControl::new()`（cancel 时 cancel），其余取 deps。
  3. 构造子 agent 的输入 `TaskInput.text`（英文，放进一个函数 `job_prompt(&Job, mode) -> String` 并测试）：说明"你只负责产出这一个文件"、文件类型与名字（`{title}.{ext}`）、具体要求 `instruction`；Office 类要求先 `document.create`（kind 与 title 与文件名一致）再 `document.edit`，最后 `document.save`；文本类要求用 `file.write`，name 用 `{title}.{ext}`；最后一句话回复写了什么。
  4. `run_task`；子 agent 事件：`ToolStarted` → 发 `JobStep`，所有事件 → `Agent`。
  5. **找产出物**：Office 类 → 取该 Job 的 `DocSlot` 里的文档：`Read { query: Summary }` → `oa_tools::verify::verify_summary`；有问题且修正轮数 < 2 → 在同一 Conversation 再跑一轮，输入 "The saved file has problems: …; fix them and save again." → 再校验。最后 `document` 的路径：再发一次 `Info` 取 `DocInfo.path`（None → Failed "the document was never saved"）。后台模式结束时发 `Close { session, save: true }`（前台不关，留给用户看）。文本类 → 预期路径 `output_dir/{safe title}.{ext}`（前台时为桌面）；若不存在，找目录里以该 stem 开头、同扩展名、修改时间晚于 Job 开始的文件；用 `verify_text_file` 校验（同样最多 2 轮修正）。
  6. 发 `JobFinished`。子 agent 结果 `ok=false` → Failed（带 text）；取消 → Cancelled。
- 全部结束发 `Finished`。任何 panic-free：Job 之间互不影响。

## 3. `workflow.submit` 工具（src/tool.rs）
```rust
pub struct SubmitArgs {
    /// A short name for the whole batch, e.g. "五家客户的报价单".
    pub title: String,
    /// One entry per file to produce.
    pub jobs: Vec<JobSpec>,
}
pub struct WorkflowSubmit { scheduler: Arc<Scheduler> }   // impl oa_agent::Tool
```
- name `workflow.submit`；apps ALWAYS；risk：后台 → `SaveFile`，前台 → `EditDoc`；title：`"批量生成 {n} 个文件：{title}"`。
- run：jobs 为空或超过 50 → InvalidArgs；按 `ctx.mode` 建 Workflow（`output_dir = ctx.output_dir`，concurrency：后台 2，前台 1），`scheduler.run(wf, 一个随 ctx.control 取消的 token)`；返回 content JSON：`{"done": n, "failed": m, "files": [{"title","path","verified"}], "failures": [{"title","error"}]}`，summary `"完成 n 个，失败 m 个"`。
- description（英文 ≤ 500 字符）：何时用（用户要多个文件 / 后台模式要产出文件时）、每个 job 的 instruction 要写全该文件独有的要求、示例 JSON。
- `pub fn register(reg: &mut ToolRegistry, scheduler: Arc<Scheduler>)`。

## 4. 与并行卡片的依赖
若编译时 `OfficeRequest::Close` 还不存在：把"后台结束时关闭文档"封装在 `fn close_doc(...)` 里，用 `#[cfg(any())]` 之类的方式**不要**——直接改为：发送 `OfficeRequest::Detach { session }` 并在代码里留 `// TODO(w1-B): switch to Close { save: true }`（主导者会在合并时替换）。`oa_tools::verify` 若不存在同理：在本 crate 内写一个最小的本地实现 `verify_local`（只检查非空）并留 TODO。

## 5. 测试（至少 20 个，tests/scheduler.rs，全部离线）
复用 oa-agent tests/engine.rs 的思路写 `ScriptedModel`（ChatModel）与 `FakeDriver`（OfficeDriver：Create 返回 Created、Read 返回预设 summary、Info 返回带 path 的 DocInfo、Save/Close/Detach 返回成功，并记录请求序列）。`ModelFactory` 为每个 Job 返回同一脚本的新实例。覆盖：前台强制串行（用计数器验证同时运行数 ≤1）；后台并行度=2（两个 Job 同时处于运行中）；文本类 Job 用 `tempfile` output_dir，脚本让模型调 `file.write`，产出被找到并 verified；Office 类 Job：Create(visible=false 在后台) → edit → save → Read 校验 → Close/Detach；校验失败触发修正轮且最多 2 轮；子 agent 失败 → Failed；取消 → Cancelled 且未开始的 Job 不启动；事件顺序（Started → JobStarted → … → JobFinished → Finished）；`job_prompt` 包含文件名与扩展名；`workflow.submit` 参数校验（空 / 超 50）与返回 JSON 形状；后台 policy 为 FullAuto。

done 的 summary：模块、每个公共 API、依赖卡片的 TODO 位置、测试数量。
