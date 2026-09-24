---
root: .
allow:
  - crates/oa-ui/ui/views/history.slint
  - crates/oa-ui/ui/views/inbox.slint
  - crates/oa-ui/ui/views/manage.slint
  - crates/oa-ui/ui/views/search.slint
  - crates/oa-ui/ui/views/files.slint
  - crates/oa-ui/ui/views/skills.slint
  - crates/oa-ui/ui/views/about.slint
  - crates/oa-ui/ui/views/mobile.slint
check:
  - cargo clippy -p oa-ui --all-targets --message-format short -- -D warnings
context:
  - docs/modules/slint-cheatsheet.md
  - crates/oa-ui/ui/theme.slint
  - crates/oa-ui/ui/types.slint
  - crates/oa-ui/ui/vm.slint
  - crates/oa-ui/ui/components/basics.slint
read_only:
  - i-slint-compiler-1.17.1/builtins.slint
max_iters: 160
---
# 任务卡 v1-U6：其余页面（历史、收件箱、管理、搜索、文件、技能与模板、关于、手机联动）

规则同 U1（Theme 令牌、I18n.tr、Icon、TouchArea 悬停、accessible-label；组件先 read_file 确认导出）。每页顶部 `PageHeader { title: …; back => { Nav.back(); } }`，内容区可滚动；列表为空时 `EmptyState`。坐标：`self.absolute-position`。

| 文件 → 组件 | 内容 |
|---|---|
| `history.slint` → `HistoryView` | 搜索框（双向 `HistoryVM.query`，edited → `HistoryVM.search(t)`）；`HistoryVM.sessions` 按 `group`（如"今天""昨天""更早"，Rust 已排序）分段：当某行 group 与上一行不同时在其前显示 SectionHeader（用 `for s[i] in …`，比较 `HistoryVM.sessions[i - 1].group`，i==0 时总显示）；行：app 小色块、title、doc（muted）、time、pinned 图钉；点击 → `open(id)`，more → `row-menu(id,x,y)`。空："No conversations yet"。 |
| `inbox.slint` → `InboxView` | 头部右侧 `Button ghost "Mark all read"` → `mark-all-read()`；行：kind 图标（approval→shield warning 色，done→check success，failed→x-circle danger，file→file info）、title、detail、time、unread 圆点；approval 行显示 `Allow`/`Deny` → `action(id,"allow"/"deny")`；failed 行 `Retry` → "retry"；file 行 `Open` → "open-file"；行尾 IconButton close → "dismiss"；点击行 → `open(id)`。空："Nothing here"。 |
| `manage.slint` → `ManageView` | 四个卡片分段：`Panels`（`ManageVM.panels`：title、detail、StatusDot(health)；按钮 `Switch`→("panel",id,"switch")、`Undock`→"undock"、`Close`→"close"）；`Tasks`（`ManageVM.tasks`：title、status 文字、ProgressBar(progress)；`Pause`/`Resume`（status=="paused"）、`Stop`、`View`）；`Office connections`（`ManageVM.office`：title（如 "Word 2021 · 64 位 · PID 1234"）、detail、StatusDot；`Reconnect`）；`Models`（`ManageVM.models`：title、detail（延迟/用量）、StatusDot；`Test`）。所有按钮 → `ManageVM.action(kind, id, action)`，kind 为 "panel"/"task"/"office"/"model"。 |
| `search.slint` → `SearchView` | 搜索框（双向 `SearchVM.query`，accepted 或 edited 后 300ms 防抖 → `search(q, filter-index)`；防抖用 `Timer { interval: 300ms; running: …; triggered => … }`）；筛选 Chip 行 `SearchVM.filters`（选中 = `filter-index`，点击后重新 search）；`searching` 时 Spinner；结果行：app 色块、title、snippet（2 行 elide 用 wrap + max-height）、time → `open(session-id)`。空结果 "No results"。 |
| `files.slint` → `FilesView` | 当前文件夹行（Icon folder + `FilesVM.folder` elide + `Button ghost "Open folder"` → `open-folder()`）；`FilesVM.files` 按 group 分段（同历史页的分段写法）；行：Icon file、name、kind Chip、time；点击 → `open(path)`；IconButton paperclip tooltip "Attach to chat" → `attach(path)`；more → `row-menu(path,x,y)`。 |
| `skills.slint` → `SkillsView` | 选项卡 Chip：`Skills` / `Templates` / `Prompts` 双向 `SkillsVM.tab`（"skill"/"template"/"prompt"）；头部右侧 `Button "Import…"` → `import-pack()`；只显示 `kind == SkillsVM.tab` 的行：name、description（2 行）、source Chip（builtin/mine/imported）、Toggle(enabled) → `toggle(id, v)`；点击行 → `open(id)`；more → `row-menu`。 |
| `about.slint` → `AboutView` | 大号 "OCTOAGENT" 字标 + 版本 `AboutVM.version`、`build`；`update-status` 文字 + `Button primary "Check for updates"` → `check-update()`；`license-text`（可滚动、size-small）；`Button ghost "Third-party notices"` → `open-notices()`；`Button ghost "Open log folder"` → `open-log-folder()`；底部 "Made with Slint" 署名文字（Slint 版权协议要求，必须保留）。 |
| `mobile.slint` → `MobileView` | P2 占位：EmptyState（icon phone，标题 "Mobile companion"，说明 "Pair your phone to follow progress and approve actions. Coming in a later version."）。 |
