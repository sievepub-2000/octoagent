# 任务卡 spike-T1：Slint 界面层（毛玻璃面板 + 主题全局 + 托盘）

## 背景
OctoAgent 是一个常驻 Windows 托盘、可吸附在 Office 窗口侧边的轻量 Agent 面板。本任务只写 **Slint 界面**，Rust 逻辑由 T2 负责。
视觉基调：深色毛玻璃（参考：深海军蓝底、半透明磨砂卡片、1px 浅色描边、琥珀色强调）。**主区域毛玻璃（半透明），右侧栏实心。**

## 你要写的文件（仅限这些）
- `ui/theme.slint` —— `export global Theme`：所有颜色、圆角、字号令牌，全部是 `in-out property`，由 Rust 在运行时写入（这里给出 glass-dark 的默认值）。
- `ui/icons.slint` —— 用 Slint `Path` 画的线性图标组件（24×24 viewbox，stroke 画法，颜色取属性）。
- `ui/components.slint` —— 可复用组件：`IconButton`、`RailButton`、`AppTile`、`ChatBubble`、`ChatInput`、`BottomBarButton`、`TitleBar`。
- `ui/app.slint` —— 主窗口 `AppWindow` 与托盘 `AppTray`，**两者都 export**。
- `src/main.rs` —— 仅一个可运行的最小装配（`AppWindow::new()?.run()`），T2 会替换它。

## 接口契约（必须逐字一致，T2 依赖它）
```slint
export struct ChatMessage { role: string, text: string }   // role: "agent" | "user" | "system"

export global Theme {
    // 颜色（默认值 = glass-dark）
    in-out property <color> glass-tint:        #0f1522b3;   // 主区域着色层（叠在系统模糊之上），约 70% 不透明
    in-out property <color> glass-card:        #ffffff0f;   // 毛玻璃内的卡片
    in-out property <color> glass-card-hover:  #ffffff1a;
    in-out property <color> glass-border:      #ffffff24;
    in-out property <color> sidebar:           #111724;     // 右侧栏：实心，不透明
    in-out property <color> sidebar-border:    #ffffff14;
    in-out property <color> sidebar-icon:      #8f9ab0;
    in-out property <color> sidebar-icon-active: #ffffff;
    in-out property <color> sidebar-active-bg: #f5a62329;
    in-out property <color> text-primary:      #f2f4f8;
    in-out property <color> text-secondary:    #a7b0c2;
    in-out property <color> text-muted:        #6e7890;
    in-out property <color> accent:            #f5a623;     // 琥珀
    in-out property <color> accent-text:       #1a1204;     // 强调色上的文字
    in-out property <color> bubble-agent:      #ffffff12;
    in-out property <color> bubble-user:       #f5a6232e;
    in-out property <color> input-bg:          #0000004d;
    in-out property <color> input-border:      #ffffff24;
    in-out property <color> tile-word:  #3b82f6;  in-out property <color> tile-excel: #22a06b;
    in-out property <color> tile-ppt:   #f0662e;  in-out property <color> tile-pdf:   #e5484d;
    in-out property <color> tile-ocr:   #8b5cf6;
    // 形状与字号
    in-out property <length> radius-window: 14px;
    in-out property <length> radius-card: 12px;
    in-out property <length> radius-control: 10px;
    in-out property <length> font-small: 12px;
    in-out property <length> font-body: 14px;
    in-out property <length> font-title: 16px;
    in-out property <bool> dark: true;                       // 供 std-widgets 的 Palette 跟随
}

export component AppWindow inherits Window {
    in-out property <[ChatMessage]> messages;
    in-out property <string> dock-status: "未吸附";
    in-out property <bool> docked: false;
    in-out property <string> theme-name: "glass-dark";
    in-out property <string> version: "v0.0.1";
    callback titlebar-pressed();          // 标题栏左键按下（Rust 调 winit drag_window）
    callback minimize-clicked();
    callback close-clicked();             // Rust 实现为：隐藏到托盘
    callback dock-clicked();              // 底栏「吸附」
    callback undock-clicked();            // 吸附状态条上的「解除」
    callback send(string);                // 输入框回车或点击发送
    callback theme-selected(string);      // "glass-dark" | "glass-light" | "solid-dark" | "solid-light"
    callback app-tile-clicked(string);    // "word" | "excel" | "ppt" | "pdf" | "ocr"
    callback rail-clicked(string);        // "settings" | "files" | "mobile" | "inbox" | "history" | "skills"
    callback settings-clicked();
    callback search-clicked();
}

export component AppTray inherits SystemTrayIcon {
    callback show-toggle();               // 左键单击托盘图标 与 菜单「显示/隐藏面板」
    callback theme-selected(string);
    callback quit();
}
```

## 已核实的 Slint 1.17 API 事实（直接使用，不必再查）
- std-widgets 导入：`import { ScrollView, TextEdit } from "std-widgets.slint";`
- `TextEdit` 有 `in-out property <string> text`、`callback edited(string)`、`callback key-pressed(KeyEvent) -> EventResult`。Enter 发送 / Shift+Enter 换行写法：
  ```slint
  input := TextEdit {
      key-pressed(event) => {
          if (event.text == Key.Return && !event.modifiers.shift) {
              root.send-requested(self.text);   // 你的组件回调
              self.text = "";
              return accept;
          }
          return reject;
      }
  }
  ```
  `KeyEvent` 字段：`text`、`modifiers { alt, control, meta, shift }`、`repeat`。常量 `Key.Return`、`Key.Escape`。
- 指针事件：`TouchArea { pointer-event(e) => { if (e.kind == PointerEventKind.down && e.button == PointerEventButton.left) { root.titlebar-pressed(); } } }`。
- 托盘：`export component AppTray inherits SystemTrayIcon { icon: @image-url("icons/tray.svg"); tooltip: "OctoAgent"; clicked => { root.show-toggle(); } Menu { MenuItem { title: "显示/隐藏面板"; activated => { root.show-toggle(); } } Menu { title: "主题"; MenuItem { title: "毛玻璃·深色"; activated => { root.theme-selected("glass-dark"); } } ... } MenuSeparator {} MenuItem { title: "退出"; activated => { root.quit(); } } } }`（`SystemTrayIcon` 只能有一个 `Menu` 子元素）。
- 让 std-widgets 跟随深浅色：在 `AppWindow` 内写 `init => { Palette.color-scheme = Theme.dark ? ColorScheme.dark : ColorScheme.light; }` 不可行时，改用属性绑定 `Palette.color-scheme: ...`，以编译通过为准。
- 图片：`Image { source: @image-url("icons/x.svg"); }`，路径相对当前 .slint 文件。
- 颜色字面量 `#rrggbbaa` 可用；长度单位 `px`、`phx`（物理像素）。

## 布局要求（AppWindow）
- `no-frame: true; background: transparent;` 首选尺寸 400×720，最小 340×520，`title: "OctoAgent"`。
- 最外层一个圆角矩形（`Theme.radius-window`，`clip: true`，1px `Theme.glass-border` 描边），内部 `HorizontalLayout`：
  - **主区域**（占满剩余宽度，背景 `Theme.glass-tint`，padding 12px，垂直排列）：
    1. `TitleBar`：高 40px；左侧"≡"菜单图标 + 粗体 "OCTOAGENT"；右侧最小化、关闭两个 `IconButton`。空白区域左键按下触发 `titlebar-pressed()`（用 `TouchArea` 的 `pointer-event`，只在 `PointerEventKind.down` 且 `PointerEventButton.left` 时触发，按钮区域不触发）。
    2. 吸附状态条：高 32px 圆角卡片，文字 `dock-status`；`docked` 为 true 时右侧显示「解除」小按钮（触发 `undock-clicked()`），为 false 时文字用 `Theme.text-muted`。
    3. 应用快捷栏：一张 `Theme.glass-card` 圆角卡片，内含 5 个 `AppTile`（Word / Excel / PPT / PDF / OCR）等分排列。`AppTile` = 44×44 圆角色块（颜色取 `tile-*`），色块内白色粗体字母 "W" / "X" / "P" / "PDF" / "OCR"，下方 12px 标签；**不要使用任何微软商标图形**。点击触发 `app-tile-clicked(id)`。悬停时色块略微放大或提亮。
    4. 聊天区（`vertical-stretch: 1`）：`ScrollView`（来自 std-widgets）内 `for m in messages` 渲染 `ChatBubble`：agent 左对齐，带 "Agent" 标签和机器人线性图标；user 右对齐，带 "User" 标签；system 居中、小号、`text-muted`。气泡最大宽度为可用宽度 85%，文字自动换行（`wrap: word-wrap`）。
    5. `ChatInput`：高 76px，`Theme.input-bg` + 1px `input-border`，聚焦时描边变 `accent`；内部用 std-widgets 的 `TextEdit`（多行，保证中文输入法可用），右下角"发送"按钮（琥珀色圆形）。Enter 发送、Shift+Enter 换行（在 `TextEdit` 的 `key-pressed` 里处理，发送后清空）。占位文字 "输入指令，Enter 发送…"。
    6. 底栏：3 个 `BottomBarButton`（图标在上、文字在下）：设置 / 吸附（`docked` 时文字变「已吸附」且图标高亮）/ 搜索，分别触发 `settings-clicked()` / `dock-clicked()` / `search-clicked()`。
  - **右侧栏**（宽 56px，背景 `Theme.sidebar` **实心**，左侧 1px `sidebar-border`）：从上到下 6 个 `RailButton`（设置、文件、手机、收件箱、历史、技能），当前选中项背景 `sidebar-active-bg` + 图标 `sidebar-icon-active`；点击触发 `rail-clicked(id)` 并切换选中；最底部显示 `version`（10px，`text-muted`）。每个 RailButton 悬停显示 tooltip 文字不做要求，但要有悬停背景。
- 所有颜色、圆角、字号**只能**取自 `Theme`，禁止硬编码颜色（图标内部路径的 stroke 也取属性）。
- 在 `AppWindow` 里加一个绑定：`Palette.color-scheme: Theme.dark ? ColorScheme.dark : ColorScheme.light;`，使 std-widgets 跟随主题。

## AppTray
- `icon`：用 `@image-url("icons/tray.svg")`，你需要同时写一个简单的 `ui/icons/tray.svg`（32×32，琥珀色圆角方块内一个白色 "O"）。
- `tooltip: "OctoAgent";`；左键单击（内置 `clicked` 回调）→ `show-toggle()`。
- 菜单：「显示/隐藏面板」→ `show-toggle()`；子菜单「主题」含四项（毛玻璃·深色 / 毛玻璃·浅色 / 实心·深色 / 实心·浅色）→ `theme-selected(id)`；分隔线；「退出」→ `quit()`。

## 图标（ui/icons.slint）
写这些组件，每个都有 `in property <color> color;` 和 `in property <length> size: 20px;`：`IconMenu`、`IconMinimize`、`IconClose`、`IconGear`、`IconFolder`、`IconPhone`、`IconInbox`、`IconClock`、`IconLayers`、`IconSearch`、`IconPin`、`IconSend`、`IconBot`、`IconUser`、`IconPaperclip`。用 `Path { viewbox-width: 24; viewbox-height: 24; stroke: root.color; stroke-width: 1.8px; fill: transparent; commands: "..."; }` 画简单几何线条即可，清晰可辨认优先。

## 验收（run_check 必须通过）
- `cargo clippy --message-format short -- -D warnings`
- `src/main.rs` 最小装配能编译：`fn main() -> Result<(), slint::PlatformError> { let w = AppWindow::new()?; let _tray = AppTray::new()?; w.run() }`，用 `slint::include_modules!();`。
