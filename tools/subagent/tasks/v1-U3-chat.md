---
root: .
allow:
  - crates/oa-ui/ui/views/chat.slint
  - crates/oa-ui/ui/views/docinfo.slint
  - crates/oa-ui/ui/views/quick.slint
check:
  - cargo clippy -p oa-ui --all-targets --message-format short -- -D warnings
context:
  - docs/modules/slint-cheatsheet.md
  - crates/oa-ui/ui/theme.slint
  - crates/oa-ui/ui/types.slint
  - crates/oa-ui/ui/vm.slint
  - crates/oa-ui/ui/app.slint
  - crates/oa-ui/ui/components/basics.slint
  - crates/oa-ui/ui/components/markdown.slint
read_only:
  - i-slint-compiler-1.17.1/builtins.slint
max_iters: 140
---
# 任务卡 v1-U3：对话区、文档信息浮层、快速设置浮层

规则同 U1/U2（Theme 令牌、I18n.tr、Icon、TouchArea 悬停、accessible-label；组件先 read_file 确认导出）。坐标传递：`self.absolute-position.x/y`。

## `views/chat.slint` → `export component ChatView`（§6.6）
- 顶部：`ChatVM.progress >= 0` 或 `ChatVM.running` 时显示 2px `ProgressBar`（running 且 progress < 0 → 不确定进度）。
- `ChatVM.paused-banner` 非空时：琥珀描边横幅（Icon "pause"、文字、`Button "Continue"` → `ChatVM.resume-paused()`）。
- 列表：`ScrollView`（或 `Flickable`）+ `VerticalLayout`，`for item in ChatVM.items` 按 `item.kind` 渲染：
  - `user`：右对齐气泡（最大宽 85%，背景 `chat-bubble-user`，圆角 radius-card），头部小字 `I18n.tr("You", …)` + time；正文 Text（wrap）；有 attachments 时下方显示 Chip 列；气泡下方 hover 时显示 `IconButton undo(图标用 "refresh") tooltip "Send again"` → `item-action(id,"resend")` 与 `more` → `ChatVM.item-menu(id,x,y)`。
  - `agent`：左对齐气泡（最大宽 92%，背景 `chat-bubble-agent`），头部 Icon "bot"(accent) + "Agent" + model（text-muted）；正文 `MdView { blocks: item.blocks; streaming: item.streaming; link-clicked(l) => { ChatVM.link-clicked(item.id, l); } }`；hover 时显示 `copy`→"copy"、`more`→item-menu。
  - `step`：缩进 16px 的紧凑卡片：左侧 app 色块小图标（20px，颜色同磁贴规则，kb→Icon "book"），标题 + 副标题（subtitle，text-muted）；右侧状态：running → Spinner + `typed` 字数；paused → Icon pause(warning)；done → Icon check(success)；failed → Icon x-circle(danger)；undone → Icon undo(muted) 且标题删除线效果用 text-muted 表示；running 时底部 ProgressBar(value: progress)；`kb-hits > 0` 时副标题用 `I18n.trn("Knowledge base: {n} hit", "Knowledge base: {n} hits", kb-hits, …)`。
    操作行：`can-undo` → `Button ghost "Undo"`→"undo"；`Button ghost "Locate"`→"locate"；`Button ghost "Details"`→ 本地切换展开（展开后显示 `item.detail`，等宽字体，可选中不需要）；running 时 `Pause`/`Stop`（paused 时 `Resume`）；failed 时显示 `error-code` + `error-hint` 与 `Retry`→"retry"。
  - `approval`：琥珀色 1px 描边卡片，标题 `I18n.tr("Needs your confirmation", …)`，正文 title + subtitle；status 为 pending 时三个按钮 `Allow once`(primary)→"allow-once"、`Allow for this session`→"allow-session"、`Deny`(danger)→"deny"；否则显示结果文字（已允许 / 本会话已允许 / 已拒绝）。
  - `plan`：编号清单卡片（`plan-steps` 前加 "1." "2." …），status proposed 时按钮 `Start`(primary)→"plan-start"、`Edit plan`→"plan-edit"、`Cancel`→"plan-cancel"。
  - `system`：居中小字 text-muted；`error-code` 非空时文字用 status-danger，并显示 `Retry`→"retry" 与 `Open settings`→"open-settings"（ghost 按钮）。
- 顶部 `hidden-earlier > 0` 时第一项之前显示 `Button ghost I18n.trn("Show {n} earlier message", "Show {n} earlier messages", …)` → `ChatVM.load-earlier()`。
- **自动滚动**：新增条目时若用户位于底部（viewport 距底 < 40px）则滚到底；否则在右下显示圆形 `IconButton arrow-down` 浮动按钮，点击滚到底。实现：Flickable 的 `viewport-y` 与 `viewport-height`；用 `changed` 监听 `ChatVM.items.length`。
- **空状态**（items 为空）：居中 Icon bot 48px、`ChatVM.welcome`（为空时 `I18n.tr("How can I help you today?", …)`）、下面每个 `ChatVM.suggestions` 一个可点击卡片 → `ChatVM.suggestion-clicked(text)`。

## `views/docinfo.slint` → `export component DocInfoOverlay`
覆盖整个父区域：半透明遮罩（点击关闭 → `Nav.overlay = ""`），顶部下方 80px 处居中卡片（背景 surface-overlay）：标题 `DockVM.info.doc-name`，下面 `for label[i] in DockVM.details.labels : KeyValueRow { label: label; value: DockVM.details.values[i]; }`；底部 `Button "Close"` → `Nav.overlay = ""`。Esc 同关闭。

## `views/quick.slint` → `export component QuickSettings`（§6.9 ⚙ 快速设置）
右侧贴近右侧栏弹出的浮层卡片（宽 280，距右 4px、距顶 48px；外部点击关闭 → `Nav.overlay = ""`）：
1. **主题**：`SettingsVM.themes` 的色块网格（每行 4 个 44×32 圆角块，上半 swatch-bg、左下 swatch-card、右下 swatch-accent 小圆；选中 2px accent 描边；hover 显示 name）→ `SettingsVM.select-theme(id)`。
2. **透明度**：标题行 `I18n.tr("Transparency", …)` + 当前值 "{n}%"；`OaSlider { value: QuickVM.opacity; min: 0; max: 100; step: 1; enabled: QuickVM.opacity-applies && !QuickVM.opacity-follow-theme; changed(v) => { SettingsVM.set-num("theme.glass_opacity", v); } }`；`opacity-applies` 为假时下方小字 `I18n.tr("Solid themes are opaque", …)`；`contrast-warning` 非空时显示 warning 色小字。
3. **拟人输入**：Toggle（`QuickVM.typed-mode` → `SettingsVM.set-bool("typing.mode_typed", v)`）+ 速度 OaSlider（10–200，`SettingsVM.set-num("typing.cps", v)`，右侧 "{n}/s"）。
4. **模型**：一行显示 `QuickVM.model` + chevron → `ShellVM.model-menu(x,y)`。
5. **界面语言**：`Select { options: <SettingsVM.languages 的 native-name 列表> }` —— Slint 不能在绑定里 map 数组，所以改为：`for lang in SettingsVM.languages` 渲染可点击行（选中打勾）→ `SettingsVM.select-language(locale)`，最多显示 4 行，超出部分可滚动。
6. **修订模式（Word）**：Toggle `QuickVM.track-changes` → `SettingsVM.set-bool("office.track_changes", v)`。
7. 底部 `Button ghost "Open full settings"` → `Nav.overlay = ""; Nav.go("settings");`。
