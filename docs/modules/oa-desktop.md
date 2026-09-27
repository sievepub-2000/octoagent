# oa-desktop 电脑操作（E3，2026-09-27）

原生的电脑操作层，替代 Cua 侧车方案：吸收 `docs/实测-CuaDriver-Windows-2026-09-25.md` 里 Cua Driver 的设计（UIA 界面树快照、元素令牌、快照过期即拒绝、后台优先），但**不引入 Cua 二进制**，也不加任何新依赖（`windows` 0.62 的 feature、工作区已有的 `image`）。只在 Windows 上编译出功能；Linux 上只编译与平台无关的 `model` 模块（有测试）。

## 工作方式

- **工作线程**：一个线程持有 COM（MTA）、`IUIAutomation` 和当前快照的元素指针；COM 指针不出这个线程。工具通过通道发命令、等回复（在 `spawn_blocking` 里等），任何线程都能调用。
- **快照** `desktop.snapshot {window}`：列出窗口里可见、可用的元素（按钮、复选框、下拉框、编辑框、链接、列表项、菜单项、单选、滑块、标签页、树节点、数据项、文档、拆分按钮、表头项），每个带令牌 `s<代>e<序号>`、名称、当前值（密码框的值从不读出）、可在后台做的动作和屏幕坐标。最多列 200 个元素、扫描 4000 个节点。不带参数时列出打开的窗口（不含 OctoAgent 自己的窗口）。
- **令牌过期**：每拍一次快照代数加一，旧令牌一律拒绝（`stale_element_token`）；窗口已关闭时同样拒绝。
- **后台动作** `desktop.act`：`invoke` / `toggle`（返回切换后的状态）/ `expand` / `collapse` / `select`，都走 UI Automation 模式，不抢焦点。
- **后台输入** `desktop.type`：先用 `ValuePattern.SetValue`（`replace` 或 `append`）并回读校验；不行再对经典 Edit / RichEdit 控件发 `WM_SETTEXT` 或 `EM_SETSEL` + `EM_REPLACESEL`，同样回读校验——这一条正好补上实测里 Cua Driver 在记事本上写不进去的问题。两种都不行时明确报错，并建议用 `foreground:true`。
- **前台兜底**：`action:"click"`（真实鼠标点击：先把窗口带到前台，确认前台确实是它才用 `SendInput` 点击）和 `desktop.type {foreground:true}`（聚焦元素后用现有的 `WinInput::type_text` 真实打字）。这两种调用的风险是 `Destructive`，**任何审批策略下每次都要用户确认**；未知动作按最坏情况处理。
- **截图兜底** `desktop.screenshot {window, question}`：用 `PrintWindow`（`PW_RENDERFULLCONTENT`，窗口被遮挡也能画出）截图，编码为 PNG 后交给当前聊天模型的视觉能力回答；截图同时存到输出目录。
- **Office 一律拒绝**：快照和截图都会拒绝 `has_object_model()` 的窗口（Word / Excel / PowerPoint / WPS），并提示改用 document 工具——Office 走 COM。

## 工具与风险

| 工具 | 风险 |
|---|---|
| `desktop.snapshot {window?}` | Read |
| `desktop.act {element, action}` | External；`click` 为 Destructive |
| `desktop.type {element, text, mode?, foreground?}` | External；`foreground:true` 为 Destructive |
| `desktop.screenshot {window, question?}` | Read |

`DesktopPlugin` 提供 `Desktop` 工作线程并贡献四个工具；有 `ModelProfile` 时用它看截图（可选依赖）。

## 未做 / 待定

- **未接进 app**：建议照 E1 的写法加设置 `desktop.enabled`（默认值请本机定）并在 agent 内核里装 `DesktopPlugin`。
- 未在 Windows 上跑过（云端只能交叉编译检查）。建议真机测：记事本（经典 Edit：后台写入 + 回读）、写字板（RichEdit）、设置页（UWP：Invoke / Toggle）、资源管理器（列表项 Select、菜单 Expand），以及前台点击时的审批弹框。
- 拖拽、滚动、快捷键组合没有做；需要时再加动作。
