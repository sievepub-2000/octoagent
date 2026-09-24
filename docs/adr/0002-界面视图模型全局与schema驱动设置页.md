# ADR-0002：界面采用"视图模型全局"契约与 schema 驱动的设置页

- 状态：已采纳（2026-09-12）
- 相关：§6（界面）、§3.3（模块边界）、ADR-0001（运行时国际化）

## 背景
面板有 12 个页面、6 个外壳区域、上百个配置项，而且每个面板实例（最多 5 个）状态独立。若把全部数据挂在 `AppWindow` 的属性上逐层传递，`.slint` 会充满转发代码，Rust 端也难以按功能拆分。

## 决策
1. **视图模型全局**：`crates/oa-ui/ui/vm.slint` 为每个功能区定义一个 Slint `global`（`Nav`、`ShellVM`、`MenuVM`、`DockVM`、`TilesVM`、`ChatVM`、`ComposerVM`、`SettingsVM`、`QuickVM`、`KbVM`、`HistoryVM`、`InboxVM`、`ManageVM`、`SearchVM`、`FilesVM`、`SkillsVM`、`AboutVM`、`ToastVM`、`DialogVM`）。视图直接读取全局；所有用户操作都是全局上的回调。这组全局就是 UI 与控制器之间**唯一**的接口。
2. **统一菜单**：所有弹出菜单（主菜单、磁贴菜单、吸附菜单、模型列表、消息"···"、知识库行菜单等）都走 `MenuVM`：视图只上报"哪个按钮、在哪个位置"，Rust 填充条目并打开，选中后回调 `MenuVM.activated(id)`。菜单内容（含翻译、禁用状态）完全由 Rust 决定，便于测试。
3. **schema 驱动的设置页**：设置页由 `SettingsVM.groups: [SettingGroup]` 渲染，Rust 根据设置的 JSON Schema、当前值与翻译生成条目；视图按 `kind`（toggle / slider / choice / text / secret / number / button / list / shortcut / info）通用渲染。新增配置项无需改界面代码，搜索即过滤条目。
4. **Markdown 由 Rust 切块**：Slint 的 `StyledText` 不支持标题、表格和代码块，Agent 消息由 Rust（pulldown-cmark）切成 `MdBlock` 列表，段落用 `StyledText`，其余块由 `MdView` 分别绘制。

## 后果
- 正面：视图与控制器边界清晰，可以按全局拆分任务卡并行开发；控制器可用 Slint testing 后端做无界面测试；多面板天然隔离（每个根组件实例有自己的一组全局）。
- 负面：主题与翻译需要对每个根组件实例（每个面板、托盘）分别绑定（`oa_ui::i18n::bind`、`oa_ui::theme::apply`）；设置页的特殊控件（主题卡片、语言列表）需要在通用渲染器里按组 id 例外处理。
