---
root: .
allow:
  - crates/oa-office/src/lib.rs
  - crates/oa-office-com/src/**
check:
  - cargo clippy -p oa-office -p oa-office-com --all-targets --message-format short -- -D warnings
  - cargo test -p oa-office -p oa-office-com --message-format short
  - cargo check -p oa-tools -p octoagent --message-format short
context:
  - docs/design/11-双模式工作流.md
  - crates/oa-office/src/lib.rs
  - crates/oa-office-com/src/lib.rs
  - crates/oa-office-com/src/attach.rs
  - crates/oa-office-com/src/session.rs
  - crates/oa-office-com/src/sta.rs
  - crates/oa-office-com/src/word.rs
  - crates/oa-office-com/src/excel.rs
  - crates/oa-office-com/src/ppt.rs
max_iters: 140
---
# 任务卡 w1-B：后台 Office 驱动（独立隐藏实例）+ 关闭文档请求

## 背景（先读 docs/design/11-双模式工作流.md §11.3）
OctoAgent 新增"后台工作流模式"：批量生成文件，**绝不能碰用户正在用的 Office**。现在的 `ComDriver` 用 `attach::application(prog_id)` 先 `GetActiveObject` 复用用户正在运行的实例——后台模式必须改为**新起独立实例并隐藏**。前台行为保持不变。
不得改 Cargo.toml、不得加依赖；`unsafe` 只能在 attach.rs / sta.rs，每块 `// SAFETY:`；不要 unwrap。**你无法验证真实 Office 行为**，按下面给的官方对象模型写；测试只测纯逻辑。

## 1. oa-office 契约增量（lib.rs）
- `OfficeRequest` 增加 `Close { session: DocSession, save: bool }`：关闭文档（save=false 时不保存直接关），并从会话表移除。
- `OfficeResponse` 增加 `Closed`。

## 2. oa-office-com
- `ComDriver` 增加构造函数 `pub fn background(com_timeout_ms: u32) -> Self`（`new` 不变，即前台）。内部 `Inner` 加字段 `background: bool`。后台驱动：
  - `Attach` 请求 → `Err(OfficeError::Unsupported("background mode has no windows to attach"))`。
  - `Create`：**不调用** `GetActiveObject`；新函数 `attach::new_instance(prog_id)` 只做 `CoCreateInstance(CLSCTX_LOCAL_SERVER)`。每种程序（按 `launcher_key`）在该 STA worker 上**只起一次**并缓存在 `StaState`（新字段 `background_apps: HashMap<u32, Dispatch>`），后续 Create 复用这个隐藏实例。起好后：`Visible = False`、`DisplayAlerts = False`（Word 用 0 即 wdAlertsNone，Excel 用 False，PowerPoint 用 1 即 ppAlertsNone）、Excel 额外 `ScreenUpdating = False`；Word 额外 `ScreenUpdating = False`。
  - 适配器 `create` 需要知道是否后台：给 `Adapter::create` 增加参数 `visible: bool`（前台路径传 true）。PowerPoint：`Presentations.Add(WithWindow)` 传 `msoFalse`(0) 表示无窗口，此时没有 DocumentWindow——`window` 用 presentation 自己占位（`window_hwnd` 返回 None 即可），`select` 在无窗口时返回 `Unsupported`。Word/Excel：`Documents.Add` / `Workbooks.Add` 后 `window.Visible` 保持 False 即可（Word：`Documents.Add(Visible:=False)` 第 4 个参数；Excel 新工作簿随应用不可见）。
  - `Create` 的回复里 `window: None`（后台不吸附）。
  - `Close { session, save }`：Word `Document.Close(SaveChanges)`（0=不保存 wdDoNotSaveChanges，-1=保存）；Excel `Workbook.Close(SaveChanges: bool)`；PowerPoint `Presentation.Save()`（若 save）然后 `Presentation.Close()`。前台驱动也支持 Close（同样语义）。
  - `ComDriver::shutdown(&self)`：后台驱动对每个缓存的隐藏实例调用 `Quit`（Word `Quit(0)` 不保存；Excel `Quit()`；PowerPoint 只有当 `Presentations.Count == 0` 且该实例是我们起的时才 `Quit()`，否则跳过——PowerPoint 是单实例程序，可能与用户共享）。`Drop` 时不自动 quit（显式调用），在 doc comment 写明。
  - `OfficeDriver::supported_apps` 不变。
- `ApplyCtx`/执行器不改：后台复用全部 EditOp 执行器。

## 3. 纯逻辑与测试（至少 12 个）
把"后台/前台决定用哪种获取实例的方式""每种程序的 alerts 常量""Close 的 SaveChanges 参数编码""PowerPoint 是否允许 Quit（我们起的 + 无演示文稿）"写成可测试的私有纯函数并测试；另测 `OfficeRequest::Close` / `OfficeResponse::Closed` 能构造与匹配；后台驱动对 Attach 返回 Unsupported（不需要 COM，走 submit → reply 路径：可在测试里构造 `ComDriver::background(1000)` 并 submit Attach，await 回复——这不会触碰 COM，因为在分派到 STA 之前就拒绝）。
`cargo check -p oa-tools -p octoagent` 必须通过：若 `Adapter::create` 签名改动影响到其他调用点，一并修（只允许改 allow 列出的文件；octoagent 里若有调用点需要改，写进 summary 由主导者改）。

done 的 summary：改动点、每个对象模型调用、需要主导者改的地方、测试数量、风险（未真机）。
