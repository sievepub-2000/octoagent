# oa-kernel：可逆插件内核（K1）

> 对应整合路线 K1（`docs/调研-ECC-Cordis-WeKnora整合-2026-09-26.md` §2.1、§4），用户已于 2026-09-26 确认。作者：云端 Claude，2026-09-26。
> 设计参考 Cordis（shigma，MIT）的范式和 rutis（eric8810，MIT）的契约测试思路；**没有复制两者的代码**，全部自写。

## 1. 职责与边界

把 OctoAgent 的各个模块（模型、工具、Office 前台 / 后台驱动、工作流、记忆、hooks……）统一成"可装可卸、卸载即还原"的插件。内核只负责五件事：

| 支柱 | 做什么 |
|---|---|
| 插件装配 | `ctx.plugin(p)` 装载插件；插件在自己的上下文（Context）里调用 `apply` |
| 生命周期 | 六个状态：`Pending` → `Loading` → `Active` → `Unloading` → `Disposed`，失败为 `Failed`；父插件卸载时级联卸载子插件，清理**恰好执行一次** |
| 服务注册表 | 按类型登记服务：`ctx.provide::<dyn Llm>(arc)`、`ctx.get::<dyn Llm>()`；同一类型可多次提供，**后提供的覆盖先提供的，卸载后自动退回前一个** |
| 副作用（Effect） | 插件在 `apply` 里做的每一件事（提供服务、注册监听、装载子插件、`on_dispose` 清理函数）都记在它名下，卸载时**逆序回滚** |
| 依赖驱动重载 | 插件声明依赖（`Deps::new().require::<dyn Llm>()`）；必需依赖没到齐就停在 `Pending`；依赖的服务被替换或撤下时，插件自动卸载并在依赖满足后重新 `apply` |
| 事件总线 | 按事件类型派发，四种语义：`emit`（通知所有）、`bail`（第一个有结果的）、`collect`（收集所有结果）、`waterfall`（逐个改写） |

**不做**：异步运行时、线程调度、配置读取、插件发现与加载 DLL。插件的异步工作由插件自己起任务，并用 `on_dispose` 登记停止函数。

## 2. 对外接口

```rust
pub struct Kernel;                    // 根；Drop 时卸载全部插件
impl Kernel {
    pub fn new() -> Self;
    pub fn context(&self) -> Context;  // 根上下文
    pub fn stats(&self) -> KernelStats; // 插件 / 服务 / 监听 / 副作用计数，用于"零残留"检查
    pub fn shutdown(&self);
}

pub trait Plugin: Send + Sync + 'static {
    fn name(&self) -> &str;
    fn deps(&self) -> Deps { Deps::new() }
    fn apply(&self, ctx: &Context) -> Result<(), PluginError>;
}
pub struct FnPlugin<F>;               // 用闭包写的插件：FnPlugin::new("name", |ctx| { … Ok(()) })

#[derive(Clone)] pub struct Context;  // Send + Sync
impl Context {
    pub fn plugin(&self, p: impl Plugin) -> Result<PluginHandle, KernelError>;
    pub fn provide<S: ?Sized + Send + Sync + 'static>(&self, s: Arc<S>) -> Result<(), KernelError>;
    pub fn get<S: ?Sized + Send + Sync + 'static>(&self) -> Option<Arc<S>>;
    pub fn require<S: ?Sized + Send + Sync + 'static>(&self) -> Result<Arc<S>, KernelError>;
    pub fn on_dispose(&self, f: impl FnOnce() + Send + 'static) -> Result<(), KernelError>;
    pub fn handle(&self) -> PluginHandle;   // 自己的句柄，例如监听到变化时重载自己
    // 事件
    pub fn on<E>(&self, f: impl Fn(&E)) -> Result<(), KernelError>;
    pub fn on_query<E, R>(&self, f: impl Fn(&E) -> Option<R>) -> Result<(), KernelError>;
    pub fn on_waterfall<E>(&self, f: impl Fn(E) -> E) -> Result<(), KernelError>;
    pub fn emit<E>(&self, e: &E);
    pub fn bail<E, R>(&self, e: &E) -> Option<R>;
    pub fn collect<E, R>(&self, e: &E) -> Vec<R>;
    pub fn waterfall<E>(&self, e: E) -> E;
}

#[derive(Clone)] pub struct PluginHandle; // state() / error() / dispose() / reload()
```

内核自己发出一个事件：`PluginStateChanged { plugin, state }`，界面和日志可以订阅。

## 3. 内部结构

- `state.rs`：纯数据。插件纤程（fiber）表（`BTreeMap`，按装载顺序遍历，保证确定性）、服务栈、监听表、`next_step()`（算出下一步该卸载谁、装载谁）。
- `runtime.rs`：生命周期操作 `load` / `activate` / `deactivate` / `dispose` / `rollback` / `reconcile`。
- `context.rs`：`Kernel`、`Context`、`PluginHandle`。
- `events.rs`：四种派发。

**调和（reconcile）循环**：每次改变插件图的操作（装载、卸载、提供或撤下服务、重载）完成后，最外层调用会循环执行 `next_step()`：先卸载依赖已变化的 `Active` 插件，再装载父插件已激活且必需依赖齐全的 `Pending` 插件（`Failed` 插件只在依赖变化后重试），直到稳定（上限 10 000 步，超过记 `error` 日志）。

**过期上下文**：每次激活给插件分配新的纪元（epoch），`Context` 记住自己的纪元。插件被重载后，后台线程里残留的旧 `Context` 不能再登记任何副作用（返回 `OA-CORE-0101`），避免卸载后留下残留。

## 4. 线程与生命周期

- `Context`、`PluginHandle` 是 `Send + Sync`，可以交给后台线程。
- 内部两把锁：`state`（普通互斥锁，只在读写数据时短暂持有，**调用插件代码时从不持有**）和 `lifecycle`（可重入锁，串行化改变插件图的操作）。
- 在 `apply` 或清理函数里嵌套装载 / 卸载是允许的：嵌套装载的子插件在父插件 `apply` 返回、父插件变为 `Active` 后才会 `apply`；嵌套卸载立即执行。
- **约束**：`apply` 和清理函数不得阻塞等待另一个线程去做装载 / 卸载 / `provide`（那个线程拿不到 `lifecycle` 锁，会死锁）。`emit`、`get`、`on` 不拿 `lifecycle` 锁，可以放心在任何线程调用。
- 派发事件时先取监听者快照再逐个调用；派发中新增的监听者本轮不调用。

## 5. 错误与错误码

| 错误码 | 变体 | 含义 |
|---|---|---|
| OA-CORE-0101 | `Inactive` | 上下文所属插件已卸载、正在重载，或是上一次激活留下的旧上下文 |
| OA-CORE-0102 | `ServiceMissing` | `require` 的服务没有提供者 |

插件 `apply` 返回的错误不作为 `KernelError` 抛出，而是让插件进入 `Failed` 状态，已登记的副作用全部回滚，错误信息可从 `PluginHandle::error()` 读取。

## 6. 配置项

无。

## 7. 性能预算

插件数量预计在百级以内。`next_step()` 每步线性扫描，调和一次 O(n²) 可接受；事件派发只克隆监听者的 `Arc`，不持锁调用。

## 8. 安全考虑

内核不接触文档内容、网络和文件。第三方插件（将来的 DLL / 脚本插件）的权限控制不在 K1 范围，K2 装载外部插件前另行设计。

## 9. 测试策略

`tests/contract.rs` 按五大支柱写契约测试，另加 proptest：随机装载 / 卸载 / 提供服务 / 重载序列之后关闭内核，`stats()` 必须归零、每个清理函数恰好执行一次。

## 10. 未决问题

- 异步派发（`parallel`）：K1 只提供同步派发。K2 把 office / llm 装进插件时，如果确有需要再加。
- 插件配置热更新（Cordis 的 `ctx.config` + 重载）：K2 结合 `oa-config` 设计。
- `apply` 里 panic 目前不捕获（发布版 `panic = "abort"`）。

## 11. 验证情况（2026-09-26，Linux）

- `cargo test -p oa-kernel`：26 项契约测试 + 1 项 proptest（256 组随机序列）+ 3 项文档测试全部通过。
- proptest 做过变异检查：故意让回滚跳过清理函数，测试能找出最小失败序列。
- `cargo clippy -p oa-kernel --all-targets -- -D warnings` 零警告；`cargo fmt -p oa-kernel -- --check` 无改动。
- 纯 Rust、不依赖平台，Windows 编译由 CI 验证。K1 不涉及 Office 和界面，没有需要真机验证的部分。

## 12. 如何把现有子系统装成插件（K2 范例）

以 `oa_llm::LlmPlugin`（`crates/oa-llm/src/plugin.rs`）为例，改造分三步，**原有公开接口一律不改**：

1. **定一个服务类型**，代表这个子系统对外提供的东西。能做成 trait 对象就用 `dyn Trait`；像 `ChatModel` 这种不能做成 trait 对象的，就包一个具体类型（这里是 `ModelProfile`，每次调用 `client()` 新建客户端）。
2. **写插件**：在 `apply` 里先做会失败的检查（失败时插件进入 `Failed`，什么都不留下），再 `ctx.provide(...)`；需要停止的东西（线程、任务、Office 进程）用 `ctx.on_dispose(...)` 登记。
3. **声明依赖**：用到别的服务的插件写 `Deps::new().require::<ModelProfile>()`，服务换了会自动重载，不需要手写"重启 agent"。

```rust
impl Plugin for LlmPlugin {
    fn name(&self) -> &str { &self.name }                    // "llm:<model>"
    fn apply(&self, ctx: &Context) -> Result<(), PluginError> {
        crate::client(self.config.clone())?;                   // 配置不对就 Failed
        ctx.provide(Arc::new(ModelProfile { config: self.config.clone() }))?;
        Ok(())
    }
}

// app 里：换模型 = 卸载旧的、装载新的
let llm = ctx.plugin(LlmPlugin::new(cfg))?;
// …用户在设置里换了模型…
llm.dispose();
let llm = ctx.plugin(LlmPlugin::new(new_cfg))?;
```

**office 照此办理（本机负责，草图）**：定义服务 `dyn OfficeDriver`；前台、后台驱动各做一个插件，`apply` 里启动 STA 线程并 `provide::<dyn OfficeDriver>`，`on_dispose` 里停线程。工作模式切换 = `dispose` 当前模式的插件，再 `plugin` 另一个模式的插件；依赖 `dyn OfficeDriver` 的插件（文档工具、工作流）会自动随之重载。

**已实现（C2）**：`oa_office::kernel_plugin::{OfficeDriverPlugin, OfficeMode, OpenedDriver}`（平台无关，提供 `dyn OfficeDriver` 与 `OfficeMode`，卸载时执行 `release`；测试可装假驱动）；`oa_office_com::plugin::{foreground, background}` 用 `ComDriver` 构造它，插件名 `office-com:foreground` / `office-com:background`。释放方式与 K2 之前的 app 相同：前台不退出任何 Office；后台在独立线程 `oa-office-quit` 上调 `ComDriver::shutdown`。非 Windows 上两个插件进入 `Failed`。

**app 已改用内核装配（C3）**：`AgentHost` 内含一个 `Kernel`，装配顺序：`ToolHubPlugin` → `DocumentToolsPlugin` → 技能 / kb / 学术检索 / MCP / 图表 / 生图各一个工具插件（按设置）→ 用户工具规则 `RulesPlugin`（`hooks.enabled`）→ `LlmPlugin`（启动时的对话模型）→ `workflow-relay`（依赖 `Scheduler`，把批量进度转给 UI）→ 当前模式的 Office 插件 +（仅后台）`WorkflowPlugin`。工作模式切换 = `AgentHost::switch_mode`：停掉任务、卸载 Office 与 workflow 插件（后台隐藏实例在 `oa-office-quit` 线程退出）、装载另一模式的插件、对话重开；失败时退回整体重建。与 K2 之前一致之处：前台不注册 `workflow.submit`；批量任务仍用"最近一次对话任务的模型"（`SchedulerDepsFactory` 忽略插件给的模型工厂和工具快照，子任务仍只有文档工具）。工具规则在 app 层包装工具实现：`Ask` → 风险升为 `Destructive`（所有策略都会弹审批）并把原因写进审批标题；`Deny` → 不执行并告诉模型原因；执行后的 `note` 追加到工具结果。
