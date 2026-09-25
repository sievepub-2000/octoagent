# Cua Driver Windows 实测报告

**日期**：2026-09-25　**机器**：3 号机，Windows 10 企业版 LTSC 2021，i5-3210M
**对象**：`trycua/cua` 仓库 `libs/cua-driver`，版本 0.28.4，从源码 `cargo build --release -p cua-driver` 构建
**脚本**：`research/_eval/scripts/cua_spike_mcp.py`（MCP stdio 单会话，逐步记录耗时与前台窗口）
**目的**：决定 R5B 计算机操作层是**内嵌 Cua Driver** 还是**自研**（用户决定：先实测，看效果再定）

---

## 1. 结论

| 维度 | 结果 | 评价 |
|---|---|---|
| **不抢焦点** | 启动记事本、启动 Word、读界面树、后台点击菜单、后台按键、后台打字——**全程前台窗口一次未变** | ✅ 核心卖点成立 |
| **读界面（UIA 树）** | 记事本 11 个可交互元素 / 0.35 s；Word 44 个（含功能区"自动保存/保存"等）/ 0.48 s；中文标签完整；带编号、动作列表、坐标 | ✅ 比我们现有的 UIA 读取更完整、更适合给模型看 |
| **安全设计** | 元素用 `element_token` 引用，快照过期即拒绝（`stale_element_token`）；后台送不达时返回结构化错误并建议升级，不会偷偷抢前台 | ✅ 与我们的护栏理念一致 |
| **后台写字（经典 Win32 记事本）** | `type_text`（PostMessage WM_CHAR）**未写入**，驱动自己检测到并报告"未送达，请用 foreground"；`set_value`：经典 Edit 控件没有 ValuePattern，**拒绝** | ❌ 经典 Win32 编辑框必须走前台模式 |
| 前台模式（短暂切前台 + SendInput） | **未测**：会短暂夺取用户当前窗口焦点，若激活失败按键可能打进用户正在用的窗口 | ⚠️ 需要在无人使用的会话里测 |
| 启动速度 | 启动应用 0.8 s（记事本）/ 4.2 s（Word 冷启动）；单次工具调用 13–480 ms | ✅ |
| 体积 | `cua-driver.exe` 单文件 **32.4 MB**，无额外 DLL | ⚠️ 比我们整个主程序还大 |
| 构建 | 需 Rust **1.97.1**（仓库钉死），本机 release 构建 **20.5 分钟**；依赖 tokio full、image、ort（动态加载）、uniffi 等 | ⚠️ 与我们工作区工具链不同，不适合作为 crate 直接并入 |
| **遥测** | **默认开启**；可用 `cua-driver telemetry disable` 或环境变量 `CUA_DRIVER_RS_TELEMETRY_ENABLED=0` 关闭 | ⚠️ 内嵌必须强制关闭 |
| 许可 | 驱动 MIT；感知扩展（OmniParser）AGPL-3.0 | 只用驱动本体 |
| 运行方式 | 需要常驻 daemon（命名管道 `\\.\pipe\cua-driver`）或 `cua-driver mcp`（stdio）；另有 `EmbeddedCuaDriverHost` 由宿主拉起私有 daemon | 适合"侧车进程" |

**建议**：
1. **采用，但作为可选的侧车进程（MCP stdio），不作为 crate 并入**。理由：工具链钉死 1.97.1、依赖重、构建 20 分钟、单文件 32 MB；而它最有价值的部分（UIA 快照 + token 安全 + 后台 invoke）通过 MCP 就能完整使用。我们在 R5B 已规划 `rmcp` 客户端，接它的成本最低。
2. **Office 继续走 COM**（它读 Word 只能看到功能区按钮，不能改文档内容；我们的 COM 通道能）。
3. **经典 Win32 编辑框的后台写入用我们自己的办法补**：`EM_REPLACESEL` / `WM_SETTEXT` 直接发给 Edit/RichEdit 子窗口（不需要前台、可立即回读校验）——这是 Cua Driver 没做的，正好互补。
4. 分发时：侧车默认不装，用户在"电脑操作"设置里开启时下载/启用；启动参数强制关闭遥测；不启用感知扩展。
5. 待补测：前台模式（需在无人操作的会话里跑，例如 Windows Sandbox）、UWP/WinUI3 应用（本机 LTSC 无这类内置应用）、Chrome/Electron 应用。

---

## 2. 原始记录（节选）

```
fg before                      : 'Claude'
launch notepad        785 ms   fg 'Claude'   ✅ Launched … in background
tree notepad          351 ms   fg 'Claude'   elements=11  [0] Edit "文本编辑器" [actions=set_value,scroll] …
set_value notepad      16 ms   fg 'Claude'   ERROR element [0] does not implement ValuePattern
type_text (bg)       1151 ms   fg 'Claude'   Sent 7 chars via PostMessage, but the field's value did not contain the text — retry with foreground
expand menu (bg)      681 ms   fg 'Claude'   ✅ Performed PostMessage click on [10]
launch word          4174 ms   fg 'Claude'   ✅ Launched WINWORD.EXE in background
tree word             479 ms   fg 'Claude'   elements=44  Ribbon / 快速访问工具栏 / [0] Button "自动保存" …
foreground_never_changed = true
```

## 3. 复现

```powershell
. .\tools\dev-env.ps1
$env:CARGO_TARGET_DIR = 'research\build\cua-target'
cd research\repos\cua\libs\cua-driver\rust ; cargo build --release -p cua-driver
python research\_eval\scripts\cua_spike_mcp.py
```
注意：Windows PowerShell 5.1 会吃掉命令行 JSON 参数里的引号，`cua-driver call` 要用 stdin 传参；CLI 每次调用是独立会话，`element_token` 不能跨调用使用——要用 MCP 单会话。
