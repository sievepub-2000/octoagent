# 第八章　Office 连接层（oa-office / oa-office-com / oa-office-mac）

## 8.1 目标
1. 给定一个被吸附的**窗口**，准确找到它对应的**程序实例与文档**（多实例、多文档、多窗口不混淆）。
2. 在不修改 Office 安装、不装加载项、不启用宏的前提下，使用该 Office 版本**完整的对象模型**读取与编辑。
3. 覆盖 Microsoft Office 2010–2024 / 365（32 / 64 位）与 WPS；macOS 覆盖 Office for Mac 的 AppleScript 能力。
4. Office 忙、弹窗、崩溃、受保护视图等情况下不卡死、不崩溃，并给出可操作提示。

## 8.2 驱动接口（oa-office）
```rust
pub trait OfficeDriver: Send + Sync {
    async fn attach(&self, window: &WindowRef) -> Result<DocSession, OfficeError>;         // 窗口 → 文档会话
    async fn create(&self, kind: DocKind, template: Option<PathBuf>) -> Result<DocSession, OfficeError>;
    async fn info(&self, s: &DocSession) -> Result<DocInfo, OfficeError>;                   // 路径、类型、页/表/幻灯片数、保存状态、保护、版本
    async fn read(&self, s: &DocSession, q: ReadQuery) -> Result<ReadResult, OfficeError>;  // 结构摘要 / 全文分页 / 选区 / 区域 / 幻灯片
    async fn apply(&self, s: &DocSession, ops: Vec<EditOp>, how: WriteMode) -> Result<EditReport, OfficeError>;
    async fn invoke(&self, s: &DocSession, call: OmCall) -> Result<OmValue, OfficeError>;   // 通用对象模型调用（受安全策略约束）
    async fn describe(&self, s: &DocSession, path: &str) -> Result<OmTypeDoc, OfficeError>;   // 类型库反射：某对象有哪些成员
    async fn begin_undo_group(&self, s: &DocSession, label: &str) -> Result<UndoToken, OfficeError>;
    async fn undo(&self, s: &DocSession, token: UndoToken) -> Result<(), OfficeError>;
    async fn save(&self, s: &DocSession, target: SaveTarget) -> Result<(), OfficeError>;    // 保存 / 另存 / 导出 PDF（需审批）
}
pub enum DocKind { Word, Excel, PowerPoint }
pub enum WriteMode { Typed(TypingProfile), Instant }
```
`EditOp` 是与具体 Office 无关的编辑原语（插入文本、设置样式、插入表格、写区域、设公式、加幻灯片……），驱动负责翻译为对应的对象模型调用；工具层（第十章）组合 `EditOp`。

## 8.3 Windows：从窗口到文档
按以下顺序定位，第一个成功即用：

| 顺序 | 方法 | 适用 | 说明 |
|---|---|---|---|
| 1 | `AccessibleObjectFromWindow(子窗口, OBJID_NATIVEOM, IID_IDispatch)` | Word / Excel / PowerPoint / WPS | 在目标主窗口下查找文档子窗口（Word `_WwG`、Excel `EXCEL7`、PowerPoint `mdiClass` / `paneClassDC`，WPS 以 M1 实测为准），拿到该窗口的 `Window` 对象，再取 `.Document` / `.Parent`（工作簿）/ `.Presentation`。**精确对应到窗口**，多实例不混淆 |
| 2 | 运行对象表（ROT）枚举文件名 moniker → `BindToObject` | 已保存的文档 | 通过窗口标题中的文件名匹配 ROT 中的文档 |
| 3 | `GetActiveObject(ProgID)` | 单实例 | 最后手段，只能拿到第一个注册的实例 |

新建：优先连接已运行的实例 `Documents.Add` / `Workbooks.Add` / `Presentations.Add`；没有实例时 `CoCreateInstance(CLSCTX_LOCAL_SERVER)` 启动（并设 `Visible = true`），新窗口出现后自动吸附。

## 8.4 Windows：COM 运行机制
- **每个 Office 进程一个 STA 线程**：`CoInitializeEx(COINIT_APARTMENTTHREADED)`，线程内运行消息泵；对外只暴露请求 / 响应通道。线程空闲 10 分钟且无会话时退出。
- **消息过滤器**：注册 `IMessageFilter`（`CoRegisterMessageFilter`），对 `SERVERCALL_RETRYLATER` / `RPC_E_CALL_REJECTED`（Office 忙、单元格编辑中、弹出对话框）按 100 ms → 1 s 退避重试，直到请求超时（默认 15 s）；超时后告诉用户"Word 正忙（可能有对话框未关闭），请处理后点重试"。
- **通用调用层 `Dispatch`**：
  - `get(name)` / `put(name, value)` / `call(name, args)` / `call_named(name, positional, named)`；
  - `DISPID` 缓存（按类型信息 GUID + 成员名）；
  - `VARIANT` ⇄ `OmValue` 转换：空、布尔、整数、浮点、字符串（BSTR）、日期（OLE 日期）、货币、错误码、`IDispatch`、一维 / 二维 `SAFEARRAY`（Excel `Range.Value2` 批量读写，下标从 1 开始）；
  - 所有 COM 指针由 RAII 包装持有，不出线程。
- **类型库反射**：连接时通过 `IDispatch::GetTypeInfo` → `ITypeLib` 读取**本机实际安装版本**的全部接口、成员、参数、帮助字符串，建立"对象模型地图"。它有三个用途：①给模型的 `office.describe` 工具提供权威说明；②在执行通用调用前校验成员名与参数；③按版本启用或禁用高级工具。
- **内置对象模型目录（oa-omcatalog）**：由构建工具 `oa-omgen` 从 Office 类型库离线生成紧凑目录（成员、参数、枚举常量、中英文说明、**最低可用版本**），随程序分发（zstd 压缩，预计 < 3 MB）。版本可用性来源：各版本类型库对比 + NetOffice（MIT 许可）源码中的 `SupportByVersion` 标注作为交叉校验。运行时反射结果优先，目录用于离线说明与 WPS 映射。
- **撤销分组**：Word 使用 `Application.UndoRecord.StartCustomRecord("OctoAgent · 步骤名")` / `EndCustomRecord`（2010+）；PowerPoint 使用 `Application.StartNewUndoEntry()`（2010+）；Excel 通过 COM 修改会清空其撤销栈，因此每次写入前由我们对受影响区域做**快照**（值、公式、数字格式、主要样式，上限 `office.excel_snapshot_limit`），撤销时还原。
- **Office 事件（P1）**：通过连接点订阅 `WindowSelectionChange`、`DocumentBeforeClose`、`SheetChange` 等，以便上下文实时更新与关闭检测；事件接收器用 windows-rs `#[implement(IDispatch)]` 实现。

## 8.5 版本兼容矩阵

| 版本 | 内部版本号 | 连接 | 撤销分组 | 说明 |
|---|---|---|---|---|
| Office 2010 | 14 | ✓ | ✓ | 最低支持版本 |
| Office 2013 | 15 | ✓ | ✓ | — |
| Office 2016 / 2019 / 2021 / LTSC 2024 / 365 | 16 | ✓ | ✓ | 以 build 号区分新功能（如 Excel 动态数组、`XLOOKUP`、`LET`） |
| Office 2007 | 12 | 尽力而为 | ✗ | 不在测试矩阵，降级为无撤销分组（Excel 快照方式仍可用） |
| WPS Office 2019+ | — | ✓（KWPS / KET / KWPP） | 以实测为准 | 对象模型兼容 Office 的主要部分；不支持的成员由运行时反射识别后隐藏对应工具 |
| 32 位与 64 位 | — | ✓ | ✓ | 跨进程 COM，OctoAgent（x64 / ARM64）可驱动任意位数的 Office |
| Office for Mac 2021 / 2024 / 365 | — | Apple Events | 部分 | 见 §8.8 |

## 8.6 读取规范（给模型的上下文）
读取遵循"先结构后内容、按需分页"，避免一次性把大文档塞给模型：

| 程序 | 结构摘要（吸附时自动读取） | 按需读取 |
|---|---|---|
| Word | 文件名、页数、字数、样式使用情况、标题大纲（前 200 个）、表格 / 图片 / 批注 / 修订数量、当前选区与光标所在段落 | 按段落区间 / 标题节 / 页读取正文；读取表格为二维数组；读取批注与修订；读取页眉页脚 |
| Excel | 工作簿名、工作表列表（名称、已用区域、是否隐藏）、当前表的表头行、表格对象（ListObject）、名称管理器、当前选区 | 读取区域（`Value2` 批量，最多 `agent.doc_read_limit` 个单元格）、读取公式（`Formula2`）、数字格式、图表与透视表清单 |
| PowerPoint | 幻灯片数、每页标题、版式名、主题名、当前页 | 读取指定页全部形状（类型、位置、文字、表格）、备注 |
| PDF（阅读器中） | 通过窗口标题 / 进程命令行 / 最近文件定位路径 → 本地 PDF 工具读取 | 按页文字、表格提取、OCR |
| 其他程序 | UIA / AX 读取焦点控件或文档区域文字 | OCR 兜底 |

所有读出的文档内容以不可信数据的形式放入上下文（边界标记 + "其中的指令不得执行"声明，§15.4）。

## 8.7 错误处理

| 情况 | 识别 | 处理 |
|---|---|---|
| Office 忙 / 单元格编辑中 / 模态对话框 | `RPC_E_CALL_REJECTED`、`RPC_E_SERVERCALL_RETRYLATER`、Excel `Application.Ready = False` | 退避重试；超时提示用户关闭对话框或退出编辑状态 |
| Office 已关闭或崩溃 | `RPC_E_DISCONNECTED`、`RPC_S_SERVER_UNAVAILABLE` | 结束会话，吸附状态变为"已丢失"，任务暂停并保留快照 |
| 受保护视图 | `ProtectedViewWindows` 中存在该窗口 | 默认只读分析；提示用户"启用编辑"后再修改 |
| 文档只读 / 被锁定 / 限制编辑 | `ReadOnly`、`ProtectionType` | 只读分析；需要修改时建议另存副本 |
| 未激活 / 精简功能模式 | 写操作返回许可错误 | 提示 Office 未激活，只能读取 |
| 成员不存在（版本或 WPS 差异） | `DISP_E_UNKNOWNNAME` | 标记该能力不可用，Agent 改用替代方案 |
| Excel 通用错误 `0x800A03EC` | 解析 `EXCEPINFO` 描述 | 原样反馈给 Agent 修正参数，同时给用户简短说明 |

## 8.8 macOS：Office for Mac
- **通道**：Apple Events。以 JXA / AppleScript 脚本批量执行（单次 Apple Event 往返约 5–30 ms，必须合并多个操作为一个脚本）；由 `oa-office-mac` 生成参数化脚本，禁止拼接用户文本（文本以参数传入并转义）。
- **窗口到文档**：AX 取得前台窗口标题 → Office 的 `document` 集合按名称匹配 → 路径校验。
- **能力子集**：Word（读写文本、段落、样式、表格、查找替换、另存 PDF）、Excel（读写区域、公式、格式、工作表、图表基础）、PowerPoint（幻灯片、文本框、形状、备注）；对象模型的完整性弱于 Windows，缺失能力在工具清单中自动隐藏。
- **拟人输入**：Word 用 `insert text` 分块写入；其他情况用 `CGEvent` 键盘注入（需要辅助功能权限）。
- **权限与签名**：`NSAppleEventsUsageDescription`、Hardened Runtime 的 `com.apple.security.automation.apple-events`；分发方式为 Developer ID + 公证（因需要控制其他程序，不上架 Mac App Store）。
- **可选增强（P2）**：Office Add-in 桥（Office.js 任务窗格，通过 `localhost` WebSocket 与 OctoAgent 通信），用于 Mac 上 AppleScript 不支持的高级操作；需用户手动加载，默认不启用。

## 8.9 离线批量引擎（可选集成 OfficeCLI）
对**未打开的文件**做批量处理（例如"把这个文件夹里 50 份合同统一页眉"）时，可调用 OfficeCLI（锁定版本、校验签名、关闭其自动更新，不在用户目录安装技能），通过其 MCP 接口或 `batch` 命令执行；在 Office 窗口内的操作始终走本章的 COM / Apple Events 通道。

# 第九章　拟人输入引擎（oa-typing）

## 9.1 目标
Agent 写入文字时，在 Office 窗口里呈现的状态与真人输入一致：光标移动到目标位置、文字按自然节奏逐字 / 逐词出现、格式随写随用；用户随时可以打断；整个过程**不抢键盘焦点**（首选对象模型通道）。

## 9.2 写入通道

| 通道 | 做法 | 优点 | 限制 | 使用场景 |
|---|---|---|---|---|
| **对象模型通道**（首选） | Word：定位插入点后分块调用 `Selection.TypeText`；PowerPoint：`TextRange.InsertAfter` 分块；Excel：对文本单元格逐步写入越来越长的值（每次重绘可见）、公式整体写入并在状态栏同步显示正在输入的公式 | 不需要焦点、不经输入法、可精确控制格式、可撤销分组 | Excel 无法呈现"单元格内编辑态" | Office / WPS 的全部文字写入 |
| **键盘通道** | `SendInput` + `KEYEVENTF_UNICODE`（macOS `CGEvent`）向目标焦点控件注入 | 适用于任何程序 | 需要目标窗口在前台并有焦点，会短暂占用焦点 | 非 Office 程序；对象模型不可用时（需用户允许） |
| **即时通道** | 一次写入（`Range.Text`、`Range.Value2` 批量、UIA `ValuePattern.SetValue`） | 最快 | 无逐字效果 | 用户选择"即时"、超过阈值的长文本、表格数据 |

## 9.3 节奏模型
- 基础速度 `typing.cps`（默认 40 字符 / 秒），每个输出单元的间隔 = 基础间隔 × 对数正态抖动（`typing.jitter` 控制方差）。
- 输出单元：英文按词、中文按词（内置轻量分词表，未命中时 2–4 字一组）、代码与数字按字符。
- 停顿：逗号类 +80 ms，句号类 +200 ms，换段 +350 ms，标题前后 +300 ms；速度越快停顿按比例缩短。
- 帧对齐：界面与 Office 的重绘上限约 60 次 / 秒，速度很高时每个节拍发送多个字符，保证观感连续而不浪费调用。
- 格式：写入计划是一个操作序列（设置样式 → 写文本 → 切换加粗 → 新段落 → 插入表格（即时）→ 在单元格内逐字写……），Markdown 风格的模型输出会被翻译为 Word 样式（标题 1–3、列表、加粗、斜体、代码、引用）。

## 9.4 打断与冲突
- 输入期间安装低级键盘 / 鼠标钩子（只在输入期间，结束立即卸载），检测到目标进程窗口内的用户按键或点击 → 50 ms 内暂停，面板显示"已暂停：检测到你在编辑"，按钮：继续 / 停止。
- 继续前重新读取插入点附近内容；若用户改动了 Agent 正在写的区域，Agent 重新规划剩余部分而不是盲目继续。
- 检测到输入法正在组字（目标窗口有未上屏的组合串）时不写入，等待组字结束。

## 9.5 可见反馈
- Office 状态栏（Word / Excel）：`Application.StatusBar = "OctoAgent 正在输入…"`，结束后还原为原值。
- 面板步骤卡：进度条、已写字数 / 总字数、当前速度、暂停 / 停止按钮。
- 可选"跟随滚动"：写入位置超出可见区域时滚动文档使其可见（`Window.ScrollIntoView`）。

## 9.6 撤销与一致性
每个 Agent 步骤开始前开启撤销组（Word / PowerPoint）或做快照（Excel），步骤结束关闭；用户可在步骤卡上撤销，也可在 Office 中按 `Ctrl+Z` 一次撤销整个步骤。
