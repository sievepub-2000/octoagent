---
root: .
allow:
  - crates/oa-ui/ui/views/kb.slint
check:
  - cargo clippy -p oa-ui --all-targets --message-format short -- -D warnings
context:
  - docs/modules/slint-cheatsheet.md
  - crates/oa-ui/ui/theme.slint
  - crates/oa-ui/ui/types.slint
  - crates/oa-ui/ui/vm.slint
  - crates/oa-ui/ui/components/basics.slint
  - crates/oa-ui/ui/components/markdown.slint
  - docs/design/07b-知识库.md
read_only:
  - i-slint-compiler-1.17.1/builtins.slint
max_iters: 140
---
# 任务卡 v1-U5：知识库页（§12.9）

规则同 U1（Theme 令牌、I18n.tr、Icon、TouchArea 悬停、accessible-label；组件先 read_file 确认导出）。坐标：`self.absolute-position`。数据只读 `KbVM`。

## `views/kb.slint` → `export component KbView`
1. `PageHeader { title: I18n.tr("Knowledge base", …); back => { Nav.back(); } }`，右侧 `Button primary icon "plus" "New"` → `KbVM.new-menu(x,y)`。
2. `KbVM.enabled` 为假：`EmptyState { icon: "book"; title: "Knowledge base is off"; body: "Turn it on in Settings › Knowledge base"; action: "Open settings"; }` → `Nav.go("settings")`，其余不显示。
3. `KbVM.kbs` 为空：`EmptyState`（icon book，标题 "No knowledge base yet"，说明 "Create one, or open an existing Obsidian vault. Once active, the agent answers as a domain expert."，action "New" → `new-menu`）。
4. **知识库列表卡片**：`SectionHeader "My knowledge bases"`；每行：激活圆点（TouchArea：`active` 实心 accent，否则空心描边）→ `KbVM.toggle-active(id)`；名称（`is-default` 时后缀小 Chip "Default"，`obsidian` 时 Chip "Obsidian"）；统计 `I18n.trf2("{0} pages · {1} sources", pages, sources, …)`（整数转字符串）；`active` 时 Chip "Active"；右侧 IconButton more → `KbVM.row-menu(id,x,y)`。点击行其余部分 → `KbVM.selected = id; KbVM.select(id);`，选中行背景 surface-card-hover。
5. **选中库详情**（`KbVM.selected != ""`）：标题 `【名称】`（从 kbs 中找选中项：用 `for k in KbVM.kbs : if k.id == KbVM.selected : Text {…}`），下方选项卡 Chip 行 `Sources` / `Pages` / `Settings` 双向绑定 `KbVM.tab`。
   - **Sources**：
     - "添加资料"卡：`TextArea`（placeholder "Paste web links, one per line"，min-height 44）+ `Button primary "Add"`（空时禁用）→ `KbVM.add-urls(text)` 后清空；第二行 `Button "Choose files…"` → `pick-files()`，`Button ghost "Add current document"` → `add-current-doc()`，右侧说明小字 "PDF, Word, Excel, PowerPoint, HTML, TXT, Markdown, CSV, images"。
     - 忙碌：`KbVM.busy` 时一行 Spinner + `busy-text`。
     - 资料列表：每行 状态图标（queued→clock muted，fetching/converting/compiling→Spinner，stored/done→check success，failed→x-circle danger，duplicate→info muted）、标题（elide）、类型 Chip（kind）、时间、IconButton more → `source-menu(id,x,y)`；failed 时标题下 danger 小字 error。
     - 操作行：`Button "Compile wiki"` → `compile()`、`Button ghost "Check"` → `run-lint()`、`Button ghost "Rebuild index"` → `reindex()`、`Button ghost "Open in Obsidian"` → `open-obsidian()`、`Button ghost "Open folder"` → `open-folder()`（窄宽时自动换行：用两行 HorizontalLayout）。
     - 体检结果：`KbVM.lint` 非空时卡片 "Issues ({n})"，每行 kind 图标（warning）+ page + detail，底部 `Button "Let the agent fix these"` → `fix-lint()`。
   - **Pages**：左右不分栏（面板窄）：上半部分页面树（`KbVM.pages`，按 depth 缩进 12px/级，folder 行 Icon folder 且不可点，页面行 Icon file → `open-page(path)`），下半部分（有 `preview-title` 时）预览卡：标题 + `Button ghost "Cite in chat"` → `cite-page(path)`（path 取最近一次点击的页面，本地属性保存）+ `MdView { blocks: KbVM.preview; link-clicked(l) => { if (l 以 "kb:" 开头) … } }` —— Slint 无 starts-with：直接 `KbVM.open-page(l)`，由 Rust 解析。上下两部分各自可滚动，预览占 60% 高。
   - **Settings**：画像表单（本地属性保存编辑中的值，初值取 `KbVM.profile`）：`Name` TextField、`Domain description` TextArea、`Expert persona` TextArea（placeholder "e.g. You are an administrative expert familiar with GB/T 9704…"）、`Answer rules` TextArea（placeholder "e.g. Always cite knowledge-base pages; say so when the knowledge base has no answer."）、Toggle `Search automatically for every task`（auto-always；关闭时说明 "Only when you @mention this knowledge base"）；`Button primary "Save"` → `KbVM.save-profile({ name: …, description: …, persona: …, answer-rules: …, auto-always: … })`。下方 `for g in KbVM.settings`：SectionHeader(g.title) + `for item in g.items : SettingRow { item: item; }`（`import { SettingRow } from "settings.slint";`，回调由它走 `SettingsVM.*`，key 已由 Rust 加上 "kb.<id>." 前缀）。
