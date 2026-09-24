---
root: .
allow:
  - crates/oa-ui/ui/shell/**
check:
  - cargo clippy -p oa-ui --all-targets --message-format short -- -D warnings
context:
  - docs/modules/slint-cheatsheet.md
  - crates/oa-ui/ui/theme.slint
  - crates/oa-ui/ui/i18n.slint
  - crates/oa-ui/ui/types.slint
  - crates/oa-ui/ui/vm.slint
  - crates/oa-ui/ui/app.slint
  - crates/oa-ui/ui/components/basics.slint
  - docs/design/05-界面与主题.md
read_only:
  - i-slint-compiler-1.17.1/builtins.slint
max_iters: 140
---
# 任务卡 v1-U2：面板外壳（标题栏、吸附状态条、应用快捷栏、输入区、底栏、右侧栏）

## 背景
按设计第六章 §6.2–§6.9 实现 `shell/` 下六个文件（现在是 STUB）。组件从 `../components/basics.slint` 导入（先 read_file 看实际导出）；数据只读 `vm.slint` 的全局；**导出的组件名与 `app.slint` 中的用法一致，不要改 app.slint**。规则同 U1（只用 Theme 令牌、I18n.tr、Icon、TouchArea 悬停；每个按钮有 accessible-label）。
弹出菜单的统一做法：按钮点击时调用对应 VM 回调并传入按钮下沿的**窗口坐标**：`self.absolute-position.x`、`self.absolute-position.y + self.height`（Rust 据此填充 `MenuVM` 并打开）。

## 文件与要求
### `shell/titlebar.slint` → `export component TitleBar`（高 40）
左→右：`IconButton{icon:"menu"}` → `ShellVM.main-menu(x,y)`；标题 "OCTOAGENT"（size-title、700、letter-spacing 1px）；若 `ShellVM.show-model-badge`：模型徽标胶囊（StatusDot 状态 `ShellVM.model.health`，文字 `ShellVM.model.name`，`busy` 时 StatusDot 用 "running"）点击 → `ShellVM.model-menu(x,y)`；弹性空白；未吸附时显示 `IconButton{icon:"pin"; active: ShellVM.topmost}` → `ShellVM.toggle-topmost()`；`minimize` → `ShellVM.minimize()`；`close` → `ShellVM.close()`。
拖动：最底层一个铺满的 TouchArea，左键按下 → `ShellVM.titlebar-pressed()`，`double-clicked` → `ShellVM.titlebar-double-clicked()`（按钮在其后声明，命中优先）。
### `shell/dockstrip.slint` → `export component DockStrip`（高 32，卡片样式）
读取 `DockVM.info`：
- 左侧 `StatusDot`：idle→"idle"(灰)、docked→"ok"、minimized→"slow"、reading→"reading"、readonly→"slow"、picking→"reading"。
- 文字：idle → `I18n.tr("Not docked · drag to a window edge or click Dock", I18n.rev)`；docked → `I18n.trf2("Docked: {0} · {1}", info.process, info.doc-name, I18n.rev)`（文字区可点击 → `DockVM.doc-info()` 并设 `Nav.overlay = "doc-info"`）；minimized → `I18n.tr("Target minimized", I18n.rev)`；reading → `I18n.tr("Reading document…", I18n.rev)`；readonly → `I18n.trf("Read-only · {0}", info.reason, I18n.rev)`；picking → `I18n.trf("Click the target window… {0}", info.countdown, I18n.rev)`（countdown 转字符串）。文字 overflow: elide。
- 文字后：`ChatVM.active-kbs` 每个显示一个小 Chip（icon "book"）。
- 右侧按钮：idle 时 `Button{text: I18n.tr("Dock",…); icon:"target"; variant:"ghost"}` → `DockVM.dock-menu(x,y)`；picking 时 `Button{text: I18n.tr("Cancel",…)}` → `DockVM.cancel-pick()`；docked/minimized/readonly/reading 时三个 IconButton：`swap` → `DockVM.swap-side()`，`refresh` → `DockVM.refresh()`（reading 时图标换成 Spinner），`close` → `DockVM.undock()`。tooltip 分别为 "Switch side"、"Re-read document"、"Undock"。
### `shell/tiles.slint` → `export component TileBar`（`in property <bool> compact`）
卡片内等分排列 `TilesVM.tiles` 中 `visible` 的项：44×44 圆角色块（颜色：id word→Theme.tile-word，excel→tile-excel，ppt→tile-ppt，pdf→tile-pdf，ocr→tile-ocr）内白色粗体 glyph（多字符时 12px，否则 20px；白色是图标图形色，写注释），下方 label（compact 时不显示 label，高度相应减小）；`windows > 0` 时右上角 Badge；`active` 时色块外 2px accent 描边；hover 色块 `brighter(0.18)` + 阴影。左键 → `TilesVM.tile-clicked(id, x, y)`，右键（TouchArea `pointer-event` 中 `e.button == PointerEventButton.right && e.kind == PointerEventKind.down`）→ `TilesVM.tile-context(id, x, y)`。accessible-label: `I18n.trf("{0}: new or open document", label, I18n.rev)`。
### `shell/composer.slint` → `export component Composer`（高 76–200 随内容增高）
- 附件行（有附件时显示）：每个 `ComposerVM.attachments` 一个 closable Chip（icon 按 kind：file→"file"，image→"file"，selection/doc→"file"，kb→"book"，session→"clock"）→ close 调 `ComposerVM.remove-attachment(id)`。
- 输入框：`TextArea`，双向绑定 `ComposerVM.text`，placeholder `I18n.tr("Type an instruction…", I18n.rev)`；键盘（在包裹的 FocusScope 或 TextInput key-pressed 中）：`ctrl-enter-sends` 为假时 Enter 发送、Shift+Enter 换行；为真时 Ctrl+Enter 发送、Enter 换行；发送 = 文本去掉首尾空白非空时 `ComposerVM.send(text)` 并清空；输入框为空时 ↑ → `text = ComposerVM.history-prev()`，↓ → `history-next()`；Ctrl+V → 先调 `ComposerVM.paste-image()`，返回 true 则 accept，否则 reject（交给默认粘贴）；Esc 且 `ChatVM.running` → `ComposerVM.stop()`。字数 > 4000 时右下角显示 `{n}/∞` 的计数（text-muted）。
- 工具行：`IconButton paperclip` → attach-menu；`IconButton at` → at-menu；`IconButton bolt`（`skill` 非空时改为 Chip 显示技能名）→ skill-menu；拟人⇄即时切换 Chip：typed-mode 时文字 `I18n.trf("Typed · {0}/s", cps, I18n.rev)`，否则 `I18n.tr("Instant", I18n.rev)`，左键 `toggle-typed()`、右键 `cps-menu(x,y)`；模型 Chip（`model-short` + chevron-down）→ model-menu；弹性空白；圆形 36px 发送按钮：`ChatVM.running` 时图标 "stop"、背景 status-danger、点击 `stop()`；否则图标 "send"、背景 accent，输入为空时禁用（0.4 透明）。
- 容器描边：输入框聚焦时 accent，否则 input-border；背景 input-bg。
- 必须定义 `forward-focus` 到内部输入框（app.slint 用 `forward-focus: composer`）。
### `shell/bottombar.slint` → `export component BottomBar`（`in property <bool> compact`，高 52）
三个等宽按钮（图标在上，文字在下；compact 时只显示图标）：`gear` "Settings" → `Nav.go("settings")`；`grid` "Manage" → `Nav.go("manage")`（`ShellVM.manage-badge` > 0 时角标）；`search` "Search" → `Nav.go("search")`。当前页等于该按钮页时高亮（accent）。
### `shell/rail.slint` → `export component Rail`（宽 56，背景 `Theme.surface-sidebar` 实心，左侧 1px border-subtle）
自上而下：`ShellVM.rail` 每项一个 40×40 按钮（Icon 22px；选中 = `Nav.page == id`，或 id=="quick" 且 `Nav.overlay == "quick-settings"`；选中背景 `rail-active-bg`，图标 `rail-icon-active`，否则 `rail-icon`，hover `surface-card-hover`；`badge` > 0 显示 Badge；accessible-label `I18n.tr(item.label, I18n.rev)`）。点击："quick" → 切换 `Nav.overlay`（"" ⇄ "quick-settings"），其他 → `Nav.go(id)`。
底部：连接状态点（StatusDot `ShellVM.health`，点击 `ShellVM.health-clicked()`）与版本号文字（"v" + `ShellVM.version`，10px text-muted；`update-available` 时右上角 5px accent 圆点；点击 → `Nav.go("about")`）。
