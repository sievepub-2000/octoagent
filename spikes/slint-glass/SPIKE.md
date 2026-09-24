# M0 技术验证：Slint 毛玻璃侧边面板

- 负责人（设计 / 验收）：Claude（主导）　编码：子 agent `qwen3.8-flash-next`
- 目标：在正式立项前，用最小可运行程序验证 Rust + Slint 路线能否满足 OctoAgent 的界面与窗口需求。
- 结论门槛：V1–V4、V6–V9 全部通过 → 确认 Slint 路线；V2 / V7 / V11 任一不达标 → 启用备选方案（见文末）。

## 工程约定

| 项 | 约定 |
|---|---|
| 位置 | `spikes/slint-glass`（独立 crate，不进正式 workspace） |
| 工具链 | Rust 1.98.1（`.tools/cargo`），MSVC 14.44（`D:\BuildTools`），`tools/dev-env.ps1` |
| 版次 | Rust 2024 edition；`slint =1.17.1`；`window-vibrancy 0.8`；`windows 0.62` |
| 目录 | `ui/`（.slint）· `src/main.rs`（装配）· `src/theme.rs` · `src/backdrop.rs` · `src/dock/`（Windows 吸附）· `src/metrics.rs` |
| 编码规则 | 不用 `static mut`；`unsafe` 只能出现在 `src/dock/` 与 `src/backdrop.rs`，每处写 `// SAFETY:` 说明；非测试代码禁止 `unwrap()`/`expect()`（启动阶段 `expect` 需带原因）；日志用 `tracing` |

## 验证项与验收标准

| 编号 | 验证项 | 验收标准 | 测量方法 |
|---|---|---|---|
| V1 | 构建 | debug / release 均构建通过，`cargo clippy -- -D warnings` 零告警 | 构建日志；记录 release exe 大小 |
| V2 | 毛玻璃 | 主区域为半透明着色层 + 系统背景模糊；右侧栏为实心；Win10 下 `acrylic` 与 `blur` 两种模式均可切换 | 截图对比；启动参数 `--backdrop acrylic\|blur\|mica\|none` |
| V3 | 无边框窗口 | 自绘标题栏可拖动；最小化；关闭按钮隐藏到托盘；窗口圆角 14 px | 手动操作 + 截图 |
| V4 | 主题运行时切换 | `glass-dark`（默认）/ `glass-light` / `solid-dark` / `solid-light` 四套，切换无闪烁、无残影；所有颜色只来自 `Theme` 全局 | 托盘菜单与设置按钮切换；代码审查确认无硬编码颜色 |
| V5 | 中文与输入法 | 中文渲染清晰；输入框内微软拼音候选框位置正确 | **需人工确认**（截图 + 用户试用） |
| V6 | 托盘 | Slint `SystemTrayIcon`：左键单击切换显示/隐藏；右键菜单含"显示面板 / 主题 ▸ / 退出" | 手动操作 |
| V7 | 吸附跟随 | 可吸附到目标窗口左/右外侧、高度与目标一致；目标移动、缩放、最小化、还原、关闭时正确跟随或解除；拖动面板靠近任意顶层窗口左右边缘 ≤ 24 逻辑像素时自动磁吸；有"解除吸附" | 以记事本和 Word 为目标实测；日志记录每次跟随延迟 |
| V8 | Z 序 | 吸附后面板始终在目标之上，但**不是**全局置顶（切到其他程序时不遮挡） | 手动切换窗口观察 |
| V9 | 资源占用 | 冷启动到首帧 ≤ 500 ms（本机 i5-3210M）；面板可见时工作集 ≤ 80 MB、隐藏 10 s 后 ≤ 40 MB；空闲 CPU ≈ 0% | `metrics.rs` 打点（`GetProcessMemoryInfo`）；三种渲染器各测一次 |
| V10 | 高 DPI | 125% / 150% 缩放下文字与图标清晰、布局不变形 | `SLINT_SCALE_FACTOR=1.25/1.5` 模拟 + 截图 |
| V11 | 背景模糊拖动性能 | 吸附跟随时 p95 延迟 ≤ 16 ms、无明显拖影；若 Win10 acrylic 超标，则 Win10 默认改用 `blur` | 跟随延迟日志（WinEvent 事件时间 → `SetWindowPos` 返回） |
| V12 | macOS 可编译性（尽力项） | `cargo check --target aarch64-apple-darwin` 通过；实机效果待 Mac 设备验证 | 交叉检查 |

## 界面（验证版，按用户初稿精简）

```
┌──────────────────────────────────────────┬──────┐
│ ≡  OCTOAGENT                 ─  ✕        │  ⚙   │  ← 标题栏（可拖动）
│ ┌──────────────────────────────────────┐ │  📁  │
│ │ Word  Excel  PPT  PDF  OCR           │ │  📱  │  ← 应用快捷栏（通用文档图标，不使用微软商标）
│ └──────────────────────────────────────┘ │  📥  │
│ ┌──────────────────────────────────────┐ │  🕘  │  右侧栏：实心
│ │ Agent：How can I help you today?     │ │  🗂  │
│ │                     User：整理我的文件 │ │      │
│ │ …（毛玻璃聊天区）                      │ │      │
│ └──────────────────────────────────────┘ │      │
│ ┌──────────────────────────────────────┐ │      │
│ │ ✍ 输入指令…                     [📎] │ │      │
│ └──────────────────────────────────────┘ │      │
│  ⚙ 设置     📌 吸附      🔍 搜索           │ v0.0 │  ← 底栏
└──────────────────────────────────────────┴──────┘
```

## 备选方案

- V2 / V11 不达标：Win10 改用 `DwmEnableBlurBehindWindow` 模糊或"伪毛玻璃"（静态模糊壁纸快照 + 着色层）；macOS 保持 `NSVisualEffectView`。
- V7 / V8 不达标：改为吸附时临时设 `HWND_TOPMOST`，在前台窗口切换事件中动态取消。
- Slint 整体不达标：退回 Win32 + Direct2D/DirectWrite 自绘（macOS 端另行评估）。
