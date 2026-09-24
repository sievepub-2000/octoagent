---
root: .
allow:
  - crates/oa-ui/ui/views/settings.slint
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
max_iters: 140
---
# 任务卡 v1-U4：设置页（由 schema 驱动的通用设置视图）

规则同 U1（Theme 令牌、I18n.tr、Icon、TouchArea 悬停、accessible-label；组件先 read_file 确认导出）。

## `views/settings.slint` → `export component SettingsView`
设置项全部由 Rust 通过 `SettingsVM.groups: [SettingGroup]` 提供（标签已翻译），本视图是**通用渲染器**，不针对具体键写界面（外观组的主题卡与语言列表例外，见下）。

### 布局
- `PageHeader { title: I18n.tr("Settings", …); back => { Nav.back(); } }`，右侧两个 ghost 按钮 `Import…` → `SettingsVM.import-settings()`、`Export…` → `SettingsVM.export-settings()`。
- 搜索框 `TextField { icon: "search"; placeholder: I18n.tr("Search settings", …); text <=> SettingsVM.query; edited(t) => { SettingsVM.search(t); } }`（Rust 按查询过滤 groups）。
- 分组导航：水平可滚动的 Chip 行，每个 group 一个（icon + title），点击滚动到该组（Flickable 的 viewport-y 设为该组的 y；各组 y 由布局得出——用 `for group[gi] in …` 渲染组卡片，并在 Chip 点击时设置一个 `property <int> jump-to` 再由各组卡片在 `changed` 中比较 gi 完成跳转；若实现困难可改为"只显示选中组"的选项卡方式，二选一，注释说明）。
- 每组：卡片，`SectionHeader { text: group.title; }`，组内 `for item in group.items` 渲染一行，底部 `Button ghost "Restore defaults"` → `SettingsVM.reset-group(group.id)`。

### 设置行（按 `item.kind`）
设置行必须写成独立组件并导出：`export component SettingRow { in property <SettingItem> item; }`（知识库页会复用它）。
公共：左侧 label（text-primary）与 description（size-small、text-muted、换行）；`modified` 为真时 label 前 6px accent 圆点；`warning` 非空时下方 status-warning 小字；`enabled` 为假时整体 0.5 透明且不响应。
| kind | 右侧控件 | 回调 |
|---|---|---|
| `toggle` | `Toggle { checked: item.value-bool; }` | `SettingsVM.set-bool(key, v)` |
| `slider` | 行下方整宽 `OaSlider { value: item.value-num; min; max; step; }` + 右侧数值文本 `{value}{unit}`（整数显示）| `changed` → `set-num(key, v)`（实时） |
| `choice` | `Select { options: item.options; index: item.option-index; }` | `selected(i)` → `choose(key, i)` |
| `text` | 行下方整宽 `TextField { text: item.value-text; }` | `accepted`/失焦 → `set-text(key, text)` |
| `secret` | `TextField { password: true; placeholder: item.value-text /* "••••1234" */ }` + `Button ghost "Save"` | `set-text(key, 输入内容)` 后清空输入 |
| `number` | 窄 `TextField`（宽 88）+ unit 文本；回车/失焦时用 `text.to-float()` 与 min/max 夹取 | `set-num(key, v)`；`!text.is-float()` 时描边 status-danger 且不提交 |
| `button` | `Button { text: item.value-text; }`（danger 键名以 "privacy.clear" 开头时 variant "danger"）| `button(key)` |
| `list` | 摘要文字（value-text）+ `Button ghost "Edit…"` | `edit-list(key)` |
| `shortcut` | 键帽样式文本（value-text，等宽，1px 描边）+ `Button ghost "Change"` | `record-shortcut(key)` |
| `info` | 只读文字（value-text，可换行） | — |

### 外观组附加（`group.id == "appearance"` 时，在该组条目之前渲染）
- **主题卡片网格**：`SettingsVM.themes` 每个一张 96×72 卡（上 2/3 swatch-bg 含 swatch-card 小矩形与 swatch-accent 圆点，下 1/3 名称；`builtin` 为假时右上角 Icon more → 菜单不需要，改为 hover 时显示小 IconButton trash → `uninstall-theme(id)`）；选中 2px accent 描边 → `select-theme(id)`；最后一张虚线卡 "Install theme…" → `install-theme()`。
- **语言列表**（`group.id == "general"` 时在该组条目之前）：`SettingsVM.languages` 每行：native-name + name（muted）+ 完成度（`completeness < 1` 时显示 "{n}%"）+ 选中勾；非内置显示 trash → `uninstall-language(locale)`；点击行 → `select-language(locale)`；末行 `Button ghost "Install language pack…"` → `install-language()`。

### 性能
设置项可能 > 120 个：避免在每行放 PopupWindow（Select 内部只在展开时实例化弹窗）；不要给每行加 drop-shadow。
