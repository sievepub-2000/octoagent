# Slint 1.17 速查（OctoAgent 已核实写法）

> 来源：M0 技术验证中实际编译通过的代码与 Slint 1.17.1 源码。子 agent 编写 `.slint` 时必须遵守；遇到不确定的属性先在 `i-slint-compiler-1.17.1/builtins.slint` 中搜索。

## 常见错误 → 正确写法
| 错误 | 正确 |
|---|---|
| 在 `Rectangle` 上读 `has-hover` | 放一个 `ta := TouchArea {}`，用 `ta.has-hover` / `ta.pressed` |
| `self-alignment: center` | Slint 没有这个属性。把元素放进 `VerticalLayout { alignment: center; … }` 或 `HorizontalLayout { alignment: center; … }` |
| `scale: 1.08` 做悬停放大 | 没有 `scale` 属性。用颜色变化：`background: ta.has-hover ? c.brighter(0.18) : c;` 或 `drop-shadow-blur` |
| 组件 `inherits Rectangle` 又声明 `in property <color> color` | `Rectangle` 自带 `color`（background 别名）→ 冲突。图标类组件不要继承：`export component IconX { in property <color> color; … }` |
| `dark-color-scheme: …` | 不存在。std-widgets 深浅色：`import { Palette } from "std-widgets.slint";` 在组件中 `property <bool> is-dark: Theme.dark; init => { Palette.color-scheme = is-dark ? ColorScheme.dark : ColorScheme.light; } changed is-dark => { …同上… }` |
| 使用 `ScrollView` / `TextEdit` / `LineEdit` 却没导入 | `import { ScrollView, TextEdit, LineEdit, Slider, Switch, ComboBox } from "std-widgets.slint";` |
| 用绝对 `x/y` 手算高度拼布局 | 用 `VerticalLayout` / `HorizontalLayout` / `GridLayout` + `spacing` / `padding`，让布局计算高度 |
| `visible: cond` 隐藏元素仍占位 | 需要不占位时用 `if cond : Element { … }` |
| 字符串判空 `text.is-empty()` | 用 `text == ""` 或 `text.is-empty`（属性，不带括号） |
| `mouse-cursor: PointerIconKind.hand` | `mouse-cursor: pointer;` |
| 颜色硬编码 | 一律 `Theme.xxx`；只有文件图标里的图形颜色可例外并加注释 |
| 文案裸写 `"发送"` | `I18n.tr("Send", I18n.rev)`（ADR-0001） |

## 已验证的片段
```slint
// 回车发送、Shift+Enter 换行
input := TextEdit {
    key-pressed(event) => {
        if (event.text == Key.Return && !event.modifiers.shift) {
            if (self.text != "") { root.send-requested(self.text); }
            self.text = "";
            return accept;
        }
        return reject;
    }
}
// 标题栏拖动：只在背景上按下时通知 Rust（按钮是后面的兄弟元素，命中优先）
TouchArea {
    pointer-event(event) => {
        if (event.kind == PointerEventKind.down && event.button == PointerEventButton.left) { root.titlebar-pressed(); }
    }
}
// 托盘
export component AppTray inherits SystemTrayIcon {
    icon: @image-url("icons/tray.svg"); tooltip: "OctoAgent";
    clicked => { root.show-toggle(); }
    Menu { MenuItem { title: "…"; activated => { … } } Menu { title: "子菜单"; MenuItem { … } } MenuSeparator {} }
}
// 列表
ScrollView { VerticalLayout { spacing: 10px; for m in root.messages : ChatBubble { role: m.role; text: m.text; } } }
// 条件元素
if root.docked : Rectangle { … }
```

## M0 实测补充（2026-09-12，附录 F）
| 坑 | 正确做法 |
|---|---|
| `ScrollView` 里的 `VerticalLayout` 会把少量消息拉伸填满视口 | 写 `alignment: start`（列表、设置组都要） |
| 在 `AppWindow::new()` 之后立刻取 HWND / 应用背景效果 | 句柄要到事件循环跑起来才有；software 渲染器还没有首帧回调 → 用 30 ms 轮询 `with_winit_window` 直到拿到句柄再初始化背景与吸附 |
| 系统背景效果（acrylic/blur）只覆盖圆角内 | 它铺满整个窗口矩形：Win10 用 `SetWindowRgn(CreateRoundRectRgn(...))` 裁圆角，Win11 用 `DWMWA_WINDOW_CORNER_PREFERENCE` |
| 用 femtovg（OpenGL）渲染无边框透明窗口 | Win10 上内容会整体下移一个标题栏高度 → 默认用 software 渲染器（ADR-0003），`slint::BackendSelector` 运行时选择 |
| std-widgets 的 `TextEdit` 作为输入框 | 它自带 Fluent 描边/下划线；自绘输入框用 `TextInput { single-line: false; wrap: word-wrap; }` 外包自己的 `Rectangle` |
| 从 Rust 写 `Theme` 全局的颜色 | `set_xxx(slint::Color::from_argb_u8(a, r, g, b))`，不能用 `"#rrggbb".into()`；全局要在入口 `.slint` 里 `export { Theme }` 才能从 Rust 访问 |
| 无边框窗口 + 亚克力在 Win10 上出现系统标题栏 | winit 给无边框窗口保留 `WS_CAPTION`（靠 `WM_NCCALCSIZE` 隐藏），加上亚克力后 Windows 又把标题栏画了出来 → 取窗口 HWND 后清掉 `WS_CAPTION`（保留 `WS_THICKFRAME`，原生缩放仍可用）并 `SWP_FRAMECHANGED`；winit 改窗口标志时会写回样式，用 1 秒定时器复查（`oa_platform_windows::windows_sys::strip_caption`） |
| 无边框窗口要能拖动/缩放 | 自绘热区 + winit `drag_window()` / `drag_resize_window(ResizeDirection::…)`（Slint 里用 `with_winit_window`） |

## 结构约定
- 一个 crate `oa-ui`：`ui/theme.slint`（`export global Theme`）、`ui/i18n.slint`（`export global I18n`）、`ui/components/*.slint`、`ui/views/*.slint`、`ui/app.slint`（入口，导出 `AppWindow`、`AppTray`、所有需要从 Rust 访问的全局与结构体）。
- 构建：`slint_build::compile_with_config("ui/app.slint", CompilerConfiguration::new().with_style("fluent".into()))`。
- Rust 访问全局：`app.global::<Theme>().set_surface_glass(slint::Color::from_argb_u8(a, r, g, b))`；列表模型 `Rc<VecModel<T>>`。
