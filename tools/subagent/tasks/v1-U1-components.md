---
root: .
allow:
  - crates/oa-ui/ui/components/**
check:
  - cargo clippy -p oa-ui --all-targets --message-format short -- -D warnings
context:
  - docs/modules/slint-cheatsheet.md
  - crates/oa-ui/ui/theme.slint
  - crates/oa-ui/ui/i18n.slint
  - crates/oa-ui/ui/icons.slint
  - crates/oa-ui/ui/types.slint
  - crates/oa-ui/ui/vm.slint
  - crates/oa-ui/ui/app.slint
read_only:
  - i-slint-compiler-1.17.1/builtins.slint
  - i-slint-compiler-1.17.1/widgets/fluent
max_iters: 140
---
# 任务卡 v1-U1：OctoAgent 组件库（Slint）

## 背景
正式界面 crate `oa-ui` 的骨架已由主导者写好：`theme.slint`（令牌）、`i18n.slint`（翻译）、`icons.slint`（`Icon { name: "gear"; }`）、`types.slint`（结构体）、`vm.slint`（视图模型全局）、`app.slint`（布局）。你要写**通用组件**，供后续外壳与页面使用。**先完整阅读预读的速查表**；不确定的属性去 `builtins.slint` 搜索。

## 硬性规则
- 颜色、圆角、字号、间距、动画时长只能来自 `Theme.*`；文案只能用 `I18n.tr("English source", I18n.rev)`；图标只能用 `Icon`。
- 悬停/按下只能来自 `TouchArea`（`ta.has-hover`、`ta.pressed`）。
- 每个可交互组件设置 `accessible-role`、`accessible-label`（按钮用其文字或 tooltip），可聚焦组件支持键盘（空格/回车触发，`FocusScope` 或 `forward-focus`）。
- 动画：`animate background { duration: Theme.motion-fast; }`。
- 不修改 `components/` 以外的文件。

## 要写的文件与组件（名称、属性、回调逐字一致）
### `components/basics.slint`
```slint
export component IconButton   // 方形图标按钮
  in property <string> icon; in property <string> tooltip; in property <bool> active; in property <bool> enabled: true;
  in property <length> size: 30px; in property <length> icon-size: 18px; in property <color> tint: Theme.text-secondary;
  in property <int> badge: 0;                      // >0 时右上角显示数字角标（>99 显示 99+）
  callback clicked();
  // active: 图标用 Theme.accent；hover: 背景 Theme.surface-card-hover；disabled: 半透明 0.4 且不响应
export component Button      // 文字按钮，可带图标
  in property <string> text; in property <string> icon; in property <string> variant: "secondary"; // "primary" | "secondary" | "ghost" | "danger"
  in property <bool> enabled: true; in property <bool> busy: false;   // busy: 显示 Spinner，不响应点击
  callback clicked();
  // 高度 Theme.control-height，圆角 Theme.radius-control；primary 背景 accent（hover accent-hover，pressed accent-pressed），文字 text-on-accent；
  // secondary 背景 surface-card + 1px border-subtle；ghost 透明；danger 文字 status-danger + 描边
export component Chip          // 胶囊
  in property <string> text; in property <string> icon; in property <bool> selected; in property <bool> closable;
  callback clicked(); callback close();
export component Badge         // 数字角标
  in property <int> count;
export component StatusDot
  in property <string> status;  // "ok"/"docked" → status-success；"slow"/"minimized"/"paused" → status-warning；"down"/"failed" → status-danger；
                                // "reading"/"running" → status-info（呼吸动画，reduce-motion 时静止）；其他 → text-muted
  in property <length> size: 8px;
export component Card          // 卡片容器：@children；背景 surface-card，1px border-subtle，圆角 radius-card，顶部 1px Theme.highlight
  in property <bool> hoverable: false; in property <length> pad: Theme.space-m;
  callback clicked();
export component Toggle        // 开关 36×20
  in-out property <bool> checked; in property <bool> enabled: true; callback toggled(bool);
export component OaSlider      // 自绘滑块：轨道 4px、已填部分 accent、拇指 16px；拖动或点击轨道；方向键 ±step，PageUp/Down ±10 step
  in-out property <float> value; in property <float> min: 0; in property <float> max: 100; in property <float> step: 1;
  in property <bool> enabled: true;
  callback changed(float);     // 拖动中实时触发（已按 step 取整并夹在 [min,max]）
  callback released(float);    // 松开时触发
export component TextField     // 单行输入框（基于 TextInput）
  in-out property <string> text; in property <string> placeholder; in property <bool> password; in property <bool> enabled: true;
  in property <string> icon;   // 左侧图标，可空
  callback edited(string); callback accepted(string);
  // 聚焦时描边 accent-focus；placeholder 用 text-muted
export component TextArea      // 多行输入（TextInput single-line:false, wrap word-wrap），外包 Flickable 自动滚动到光标
  in-out property <string> text; in property <string> placeholder; in property <length> min-height: 60px; in property <length> max-height: 160px;
  in property <bool> enabled: true; callback edited(string);
export component Select        // 下拉框：点击弹出 PopupWindow 列表（最多 8 行可滚动），当前项打勾
  in property <[string]> options; in-out property <int> index; in property <bool> enabled: true; callback selected(int);
export component ProgressBar   // value 0..1；value < 0 为不确定进度（左右往返动画）
  in property <float> value; in property <length> thickness: 2px;
export component Spinner       // 旋转圆弧（animation-tick()），reduce-motion 不适用（它是必要的忙碌指示）
  in property <length> size: 16px; in property <color> tint: Theme.accent;
export component Divider       // 1px border-subtle 水平线
export component SectionHeader // 小标题：size-small、text-muted、字重 600
  in property <string> text;
export component PageHeader    // 页面顶部："← 返回对话" + 标题 + 右侧 @children（操作按钮）
  in property <string> title; callback back();    // back 默认由调用方连接到 Nav.back()
export component EmptyState    // 图标 + 标题 + 说明 + 可选按钮
  in property <string> icon; in property <string> title; in property <string> body; in property <string> action;
  callback action-clicked();
export component KeyValueRow   // 左 label（text-secondary）右 value（text-primary，可选中复制不需要）
  in property <string> label; in property <string> value;
```
### `components/menu.slint`
`export component PopupMenuLayer` —— 读取 `MenuVM`：
- `MenuVM.open` 为真时：铺满父元素的透明 `TouchArea`（点击空白处 → `MenuVM.open = false; MenuVM.closed();`），以及位于 `(MenuVM.x, MenuVM.y)` 的菜单卡片（若超出父元素右/下边界则向左/上平移，保证完整可见）。
- 卡片：背景 `Theme.surface-overlay`，1px `border-strong`，圆角 `radius-card`，阴影 `drop-shadow-blur: 24px; drop-shadow-color: #00000059`（阴影色是唯一允许的字面颜色，写注释），最小宽度 `MenuVM.min-width`，最大高度 父高度 − 16px（超出可滚动）。
- 条目按 `MenuEntry.kind` 渲染：`item`（文字 + 右侧快捷键 text-muted）、`check`（左侧勾 Icon "check"，未选中留空位）、`separator`（Divider）、`header`（SectionHeader 样式，不可点）、`submenu`（右侧 chevron-right，点击时 `MenuVM.activated(id)`，由 Rust 替换 entries 实现下钻）。`depth` 为 1 时左缩进 12px。`enabled` 为假时 text-muted 且不响应。
- 点击可用条目：`MenuVM.open = false; MenuVM.activated(entry.id);`（submenu 例外：不关闭）。
- 键盘：打开后获得焦点；↑/↓ 在可用条目间移动高亮（跳过 separator/header/禁用项），Enter 触发，Esc 关闭（同点击空白）。
### `components/overlays.slint`
- `export component ToastLayer`：底部居中堆叠 `ToastVM.toasts`（最多 3 条，最新在下），每条卡片：左侧状态图标（info/check/warning/x-circle，对应 status 色）、文字（最多 3 行）、可选 action 按钮（`ToastVM.action(id)`）、关闭按钮（`ToastVM.dismiss(id)`）。不拦截其他区域的点击（只有卡片本身有 TouchArea）。
- `export component ConfirmLayer`：`DialogVM.confirm.visible` 为真时显示全区域遮罩（`Theme.surface-overlay`，拦截点击）与居中对话框：标题、正文（可换行）、按钮 `cancel`（secondary）与 `ok`（`danger` 为真时 variant "danger"，否则 "primary"）→ `DialogVM.answered(token, true/false)`；Esc = 取消，Enter = 确定。
### `components/markdown.slint`
`export component MdView` —— `in property <[MdBlock]> blocks; in property <bool> streaming; in property <color> text-color: Theme.text-primary; callback link-clicked(string);`
按 `kind` 渲染（VerticalLayout，spacing Theme.space-s）：`para` → `StyledText { text: b.styled; default-color: root.text-color; link-color: Theme.accent; default-font-size: Theme.size-body; link-clicked(l) => { root.link-clicked(l); } }`；
`h1/h2/h3` → Text（size-heading/size-title/size-body，字重 700，换行）；`code` → 卡片（背景 `Theme.input-bg`，等宽字体 `Theme.font-family-mono`，右上角显示 lang 与"复制"IconButton → `root.link-clicked("copy:" + b.text)`），内容可水平滚动；
`table` → `GridLayout` 不支持动态列，所以用：每行一个 HorizontalLayout，行数 = cells.length / cols，单元格 `Text { text: b.cells[row * b.cols + col]; }` 用嵌套 `for` 生成，表头行加粗、底部 1px 分隔；`quote` → 左侧 3px accent 竖条 + StyledText（text-secondary）；`hr` → Divider。
`streaming` 为真时在末尾显示闪烁光标（2px×1em，accent，500ms 闪烁，用 `animation-tick()` 计算）。

## 验收
`cargo clippy -p oa-ui` 通过（它会编译全部 `.slint`）。另外在 `components/gallery.slint` 写一个 `export component Gallery inherits Window`，把每个组件各放一个示例（不被 app.slint 引用，仅供 slint-viewer 预览；它也必须能编译：在 gallery 里 `import` 所有组件即可，编译检查由主导者用 slint-viewer 完成）。
