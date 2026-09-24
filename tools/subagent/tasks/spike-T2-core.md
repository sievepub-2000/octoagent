---
root: spikes/slint-glass
allow:
  - src/**
check:
  - cargo clippy --message-format short -- -D warnings
  - cargo clippy -p oa-spike-dock --message-format short -- -D warnings
context:
  - Cargo.toml
  - ui/app.slint
  - ui/theme.slint
  - dock/src/lib.rs
  - src/main.rs
read_only:
  - window-vibrancy-0.8.0/src
  - i-slint-backend-winit-1.17.1
  - slint-1.17.1
  - windows-0.62.2/src/Windows/Win32/System/ProcessStatus
max_iters: 140
---
# 任务卡 spike-T2：主程序装配（主题、背景模糊、托盘、吸附接入、指标）

## 背景
T1 已完成 Slint 界面（`ui/app.slint` 导出 `AppWindow`、`AppTray`、`Theme` 全局、`ChatMessage`），T3 已完成吸附引擎 crate `oa-spike-dock`（API 见 `dock/src/lib.rs`）。本任务把它们装配成可运行的技术验证程序。先读 `ui/app.slint`、`ui/theme.slint`、`dock/src/lib.rs`，接口以实际文件为准。

## 你要写的文件（仅限这些）
- `src/main.rs` —— 入口：参数解析、日志、创建窗口与托盘、连接所有回调、运行事件循环。
- `src/theme.rs` —— 四套主题数据与应用。
- `src/backdrop.rs` —— 系统背景模糊（`window-vibrancy`）。`unsafe` 不需要；若确实需要，只能在此文件并写 `// SAFETY:`。
- `src/metrics.rs` —— 启动耗时、首帧、内存、吸附延迟指标。唯一允许 `unsafe` 调 Win32 的地方之一（`GetProcessMemoryInfo`），需写 `// SAFETY:`。

## 已确认的 API 事实（不要臆造，存疑就 search 源码）
- `use slint::winit_030::{WinitWindowAccessor, winit};` —— `app.window().with_winit_window(|w: &winit::window::Window| ...)` 返回 `Option<T>`；只有事件循环运行后（回调、Timer 中）才可用。拖动：`w.drag_window()`；最小化：`w.set_minimized(true)`。
- Slint 的 winit 窗口默认就是透明窗口；`.slint` 里 `background: transparent; no-frame: true;` 已设置。
- 原始句柄：`app.window().window_handle()` 实现 `raw_window_handle::HasWindowHandle`（已启用 `raw-window-handle-06`）。`window_vibrancy::{apply_acrylic, clear_acrylic, apply_blur, clear_blur, apply_mica, clear_mica}` 的参数是 `impl HasWindowHandle` 与 `Option<(u8,u8,u8,u8)>`（mica 为 `Option<bool>`），返回 `Result<(), window_vibrancy::Error>`。
- HWND 数值：`raw_window_handle::RawWindowHandle::Win32(h)` 的 `h.hwnd.get()` 即 `isize`，传给 `oa_spike_dock::Docker::new`。
- 托盘：`AppTray::new()?` 后 `tray.show()?`；可见的托盘会让事件循环在窗口隐藏后继续存活。因此**不要用 `app.run()`**，用 `app.show()?; slint::run_event_loop_until_quit()?;`，退出时 `slint::quit_event_loop()`。
- 定时器：`slint::Timer`（`start(TimerMode::Repeated, dur, closure)` / `Timer::single_shot(dur, closure)`）；异步：`slint::spawn_local`。
- 首帧：`app.window().set_rendering_notifier(|state, _| if let slint::RenderingState::AfterRendering = state { ... })`（返回 Result，忽略 `SetRenderingNotifierError::AlreadySet` 以外的错误需记录）。
- 列表模型：`std::rc::Rc<slint::VecModel<ChatMessage>>`，`app.set_messages(model.clone().into())`，追加用 `model.push(...)`。

## 功能要求
1. **参数**：`--theme <glass-dark|glass-light|solid-dark|solid-light>`（默认 glass-dark）、`--backdrop <acrylic|blur|mica|none>`（默认 acrylic）、`--opacity <0-100>`（默认 30）、`--start-hidden`（只显示托盘）。手写解析即可，不引入新依赖；非法值打印用法并退出码 2。
2. **日志**：`tracing_subscriber` fmt，`RUST_LOG` 可覆盖，默认 `info`。
3. **主题（theme.rs）**：
   ```rust
   #[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum ThemeId { GlassDark, GlassLight, SolidDark, SolidLight }
   impl ThemeId { pub fn parse(s: &str) -> Option<Self>; pub fn as_str(self) -> &'static str; pub fn is_glass(self) -> bool; pub fn is_dark(self) -> bool; }
   pub struct ThemeSpec { /* 与 ui/theme.slint 的 Theme 全局一一对应的全部颜色字段（slint::Color）+ 圆角/字号 */ }
   pub fn spec(id: ThemeId) -> ThemeSpec;
   pub fn apply(app: &AppWindow, id: ThemeId, opacity: u8);     // 写入 Theme 全局的每个属性 + theme-name；opacity 见下
   pub fn acrylic_tint(id: ThemeId, opacity: u8) -> (u8, u8, u8, u8);   // 给系统模糊层的着色
   /// 用户透明度（0–100，默认 30，表示"透明程度"）覆盖玻璃主题 glass-tint 的 alpha：alpha = round(255 × (1 − opacity/100) )，
   /// 并限制在 [0x40, 0xF2]（保证文字可读）；实心主题忽略 opacity（glass-tint 保持不透明）。acrylic_tint 的 alpha 用同一公式再 ×0.5。
   pub fn tint_alpha(opacity: u8) -> u8;
   ```
   四套取值：glass-dark = `ui/theme.slint` 默认值；glass-light：glass-tint `#f6f8fcA8`、glass-card `#ffffff99`、glass-card-hover `#ffffffcc`、glass-border `#0f172a1f`、sidebar `#ffffff`（实心）、sidebar-border `#0f172a14`、sidebar-icon `#64748b`、sidebar-icon-active `#0f172a`、sidebar-active-bg `#f5a62333`、text-primary `#0f172a`、text-secondary `#475569`、text-muted `#94a3b8`、bubble-agent `#ffffffb3`、bubble-user `#f5a62340`、input-bg `#ffffffcc`、input-border `#0f172a26`；solid-dark = glass-dark 但 glass-tint 改为不透明 `#151b28`、glass-card `#1e2636`、glass-card-hover `#263045`；solid-light = glass-light 但 glass-tint 改为 `#f5f7fa`、glass-card `#ffffff`、glass-card-hover `#eef2f7`。accent、tile-*、圆角、字号四套相同。`dark` 字段按主题设置。
4. **背景（backdrop.rs）**：
   ```rust
   #[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum Backdrop { Acrylic, Blur, Mica, None }
   impl Backdrop { pub fn parse(s: &str) -> Option<Self>; }
   pub fn apply(window: &slint::Window, backdrop: Backdrop, theme: ThemeId) -> anyhow::Result<Backdrop>;  // 返回实际生效的模式
   ```
   玻璃主题：先清除所有效果再按 `backdrop` 应用（着色取 `acrylic_tint`）；`Mica` 失败（Win10 不支持）时记录 warn 并回退 `Acrylic`；实心主题：清除全部效果，返回 `None`。每次切换主题都调用。
5. **窗口行为**：`titlebar-pressed` → `drag_window()`；`minimize-clicked` → `set_minimized(true)`；`close-clicked` → `app.hide()`（隐藏到托盘，不退出）。
6. **托盘**：`show-toggle` → 窗口可见则隐藏，否则显示（显示后若 HWND 变化，重新创建 `Docker` 并重新应用背景）；`theme-selected` 同窗口；`quit` → 记录最终指标后 `slint::quit_event_loop()`。
7. **吸附**：事件循环启动后（`Timer::single_shot(Duration::from_millis(0), ...)` 中）取得面板 HWND，创建 `Docker`（`DockConfig::default()`），`on_status` 回调里用 `Weak<AppWindow>` 更新：`Docked` → `dock-status = "已吸附：{process} · {title 截断到 24 字}"`、`docked = true`；`TargetMinimized` → "目标已最小化"；`Lost` → 原因文本、`docked = false`；`Idle` → "未吸附"。
   - `dock-clicked`：若已吸附则忽略；否则开始 3 秒倒计时，状态文字依次 "3 秒内点击要吸附的窗口…"、"2…"、"1…"，到 0 调 `dock_to_foreground()`，失败则把错误信息写入状态文字（`docked=false`）。
   - `undock-clicked` → `undock()`。
8. **聊天回显**（验证用）：`send(text)` → 追加 user 消息；忽略空白；以 `/` 开头的命令：`/stats` → agent 回复当前内存与吸附延迟统计；`/theme <id>` → 切换主题（保留当前透明度）；`/opacity <0-100>` → 更新透明度并重新 apply 主题与背景（验证"切换主题后透明度仍然有效"）；`/candidates` → 列出前 8 个可吸附窗口（进程 · 标题）。其他文本 400 ms 后 agent 回复 "收到：{text}（技术验证版，尚未接入模型）"。`app-tile-clicked(id)` / `rail-clicked(id)` / `settings-clicked` / `search-clicked` → 追加 system 消息说明该功能在正式版提供，并附 id。启动时预置两条消息：agent "How can I help you today?"，user "Organize my files."（对照用户初稿）。
9. **指标（metrics.rs）**：
   ```rust
   pub struct Metrics { /* 进程启动 Instant 等 */ }
   impl Metrics {
       pub fn new() -> Self;                               // main 第一行创建
       pub fn mark(&self, name: &str);                     // 记录里程碑（ms since start）：window_created / first_frame / backdrop_applied / tray_ready
       pub fn memory() -> MemoryInfo;                       // working_set_mb / private_mb / peak_working_set_mb（f64，Windows 用 GetProcessMemoryInfo + PROCESS_MEMORY_COUNTERS_EX；非 Windows 返回 0）
       pub fn log_line(&self, extra: &[(&str, String)]);   // 以一行 JSON 追加写入 OA_METRICS_FILE（默认 ./metrics.jsonl）并 info! 输出
   }
   ```
   每 10 秒写一行：`{"t_ms":..,"visible":..,"working_set_mb":..,"private_mb":..,"peak_mb":..,"dock_p50_us":..,"dock_p95_us":..,"dock_max_us":..,"dock_samples":..,"theme":"..","backdrop":".."}`（手写 JSON 拼接即可，不引入 serde）。

## 依赖
`Cargo.toml` 已由主导者加好 `oa-spike-dock = { path = "dock" }`，不要改 Cargo.toml。

## 验收（run_check 必须全部通过）
- `cargo clippy --message-format short -- -D warnings`
- `cargo clippy -p oa-spike-dock --message-format short -- -D warnings`
