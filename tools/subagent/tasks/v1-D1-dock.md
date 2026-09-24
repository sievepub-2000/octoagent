---
root: .
allow:
  - crates/oa-dock/src/**
  - crates/oa-dock/Cargo.toml
check:
  - cargo clippy -p oa-dock --all-targets --message-format short -- -D warnings
  - cargo test -p oa-dock --message-format short
context:
  - crates/oa-platform/src/lib.rs
  - crates/oa-core/src/bus.rs
  - crates/oa-dock/Cargo.toml
  - spikes/slint-glass/dock/src/geometry.rs
  - spikes/slint-glass/dock/src/lib.rs
  - docs/design/04-平台与吸附.md
read_only:
  - windows-0.62.2/src/Windows/Win32/UI/Accessibility
  - windows-0.62.2/src/Windows/Win32/UI/WindowsAndMessaging
max_iters: 140
---
# 任务卡 v1-D1：吸附引擎正式版（oa-dock）

## 背景
M0 技术验证工程 `spikes/slint-glass/dock`（预读 `geometry.rs`、`lib.rs`）已经在实机验证过：跟随 p95 1.8 ms、贴 DWM 可见边框无缝、owner 机制保证 Z 序。正式版把它重写为**平台无关的状态机 + 几何**（`oa-dock`）加上 **Windows 事件源**，窗口操作一律通过 `oa_platform::WindowSystem`（预读）而不是直接调 Win32；只有 WinEvent 钩子是 Windows 专有代码。设计见预读的第五、七章。

`geometry.rs` 里已验证的算法**直接移植**（保持函数与测试）：`snap_side`、`dragged_away`、`percentile`、放置算法（`placement`）。坐标一律物理像素。

## 模块与公共 API（逐字一致）
```rust
// geometry.rs —— 纯函数，移植自 spike（把 Rect 换成 oa_core::PhysRect，Side 换成 oa_core::bus::DockSide）
pub fn placement(target: PhysRect, work: PhysRect, panel_w: i32, side: DockSide, gap: i32, maximized: MaximizedBehavior) -> Placement;
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct Placement { pub rect: PhysRect, pub side: DockSide, pub overlay: bool /* 覆盖在目标之上（两侧都放不下） */ }
pub fn snap_side(panel: PhysRect, candidate: PhysRect, threshold: i32) -> Option<DockSide>;   // 垂直重叠 ≥ 面板高度 50%
pub fn dragged_away(actual: PhysRect, expected: PhysRect, threshold: i32) -> bool;
pub fn percentile(sorted: &[u64], p: f64) -> u64;
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum MaximizedBehavior { Overlay, Squeeze }

// lib.rs
#[derive(Clone, Copy, Debug)] pub struct DockConfig {
    pub snap_threshold_dip: i32, pub undock_threshold_dip: i32, pub gap_dip: i32,
    pub maximized: MaximizedBehavior, pub hide_in_fullscreen: bool,
    pub min_width_dip: i32, pub max_width_dip: i32,      // 320 / 640
}
impl Default for DockConfig;                              // 24 / 48 / 0 / Overlay / true / 320 / 640

/// 吸附引擎：每个面板一个实例。必须在拥有面板窗口、且运行消息循环的线程上创建与使用（WinEvent 回调在安装线程上），因此既不是 Send 也不是 Sync。
pub struct Dock { /* ... */ }
impl Dock {
    /// `panel` 为面板窗口；`on_event` 在状态变化时调用（同一线程）。
    /// `windows` 来自 `oa_platform::Platform::windows`，`tracker` 由本 crate 的 `win::WinTracker` 提供。
    pub fn new(panel: WindowId, windows: std::sync::Arc<dyn oa_platform::WindowSystem>,
               tracker: std::rc::Rc<dyn oa_platform::WindowTracker>, config: DockConfig,
               on_event: Box<dyn Fn(DockEvent)>) -> Result<Dock, oa_platform::PlatformError>;
    pub fn state(&self) -> DockState;                                         // oa_core::bus::DockState
    pub fn dock_to(&self, target: WindowId, side: Option<DockSide>) -> Result<(), oa_platform::PlatformError>;
    pub fn dock_to_foreground(&self) -> Result<(), oa_platform::PlatformError>;
    pub fn undock(&self);
    pub fn swap_side(&self) -> Result<(), oa_platform::PlatformError>;
    /// 面板宽度（逻辑像素）改变后重新定位，并记忆到 `width_by_app`。
    pub fn set_panel_width(&self, dip: i32) -> Result<(), oa_platform::PlatformError>;
    pub fn candidates(&self) -> Vec<oa_core::WindowRef>;                       // 可吸附窗口（排除自己与其它面板）
    /// 用户拖动面板结束时调用：按 §7.4 找最近的可吸附边缘，命中则吸附并返回 true。
    pub fn try_snap_after_drag(&self) -> bool;
    /// 已吸附时用户拖动面板：超过解除阈值则解除并返回 true，否则弹回原位。
    pub fn check_drag_away(&self) -> bool;
    pub fn latency(&self) -> Latency;
    /// 记忆的每个程序的吸附侧与宽度，供设置持久化（`dock.side_by_app`）。
    pub fn memory(&self) -> Memory;
    pub fn set_memory(&self, m: Memory);
    pub fn set_config(&self, c: DockConfig);
}
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Memory { pub side_by_app: std::collections::BTreeMap<String, DockSide>, pub width_by_app: std::collections::BTreeMap<String, i32> }
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)] pub struct Latency { pub samples: u64, pub p50_us: u64, pub p95_us: u64, pub max_us: u64 }
#[derive(Clone, Debug, PartialEq)] pub enum DockEvent {
    State(oa_core::bus::DockState),          // 状态变化（含 Docked / TargetHidden / Lost / Floating）
    Followed { us: u64 },                     // 一次跟随重定位完成（诊断用，不必每次都上界面）
}
```
## 行为要求
- **状态机**按 §7.1；`Picking` 由应用层做倒计时，引擎只提供 `dock_to_foreground`。
- **事件源**：本 crate 的 `win.rs` 实现 `pub struct WinTracker; impl oa_platform::WindowTracker`（`watch`：`SetWinEventHook` 监听 `EVENT_OBJECT_LOCATIONCHANGE`、`EVENT_SYSTEM_MINIMIZESTART/END`、`EVENT_OBJECT_DESTROY`、`EVENT_SYSTEM_FOREGROUND`，`WINEVENT_OUTOFCONTEXT` 且只挂目标进程，回调里只处理 `idObject == OBJID_WINDOW && idChild == 0` 且 hwnd 等于被监听窗口，映射为 `WindowEvent::{Moved,Minimized,Restored,Destroyed,Foreground}`；`watch_own_moves`：监听面板自己的 `EVENT_SYSTEM_MOVESIZESTART/END` → `OwnMoveEvent`。钩子句柄放进 `WatchHandle`，Drop 时 `UnhookWinEvent`。回调要把事件投递给同线程的 `Dock`，可用 `thread_local!` 的注册表按 hwnd 找回调）。
- **跟随**：收到 `Moved` 后**不排队、不防抖**，直接重定位（`WindowSystem::set_frame` 带 `no_activate + keep_z_order`），记录耗时到 `Latency`。
- **Z 序**：吸附时 `WindowSystem::set_owner(panel, Some(target))`；解除时 `set_owner(panel, None)`。
- **目标最小化 / 隐藏 / 全屏**：进入 `TargetHidden` 并隐藏面板（`hide_in_fullscreen` 为假时全屏不隐藏）；还原后重新定位并显示。
- **目标关闭**：`Lost { reason }`，`set_owner(None)`，面板保持在原位置。
- **DPI**：`DockConfig` 的阈值是逻辑像素，比较前按目标窗口的 `scale_factor` 换算成物理像素；跨显示器移动时重新取工作区与缩放。
- **记忆**：吸附成功后把 `side` 与当前宽度按 `WindowInfo.process`（小写）写入 `Memory`。
- **Squeeze 模式**：吸附时把目标窗口缩窄 `panel_w + gap`（`set_frame`），记录原矩形，解除或目标关闭时恢复。
- 平台无关部分（状态机、几何、记忆、延迟统计）放在 `state.rs`/`geometry.rs` 并**可测试**：为 `WindowSystem` 与 `WindowTracker` 写测试替身（`tests/fake.rs` 里的 `FakeWindows` / `FakeTracker`，用 `Mutex<HashMap<WindowId, (WindowRef, PhysRect, WindowState)>>` 模拟窗口、记录 `set_frame` 调用，`FakeTracker` 保存 sink 供测试主动投递事件），验证：吸附到右侧的矩形、空间不足翻到左侧、两侧都放不下时 Overlay、目标移动后跟随（调用 `on_location_change(target)` 之类的内部入口）、目标最小化→隐藏→还原、目标销毁→Lost、拖离解除、磁吸命中最近边、记忆按进程名生效、Squeeze 恢复原矩形。
- Windows 专有代码放 `win.rs`（`#[cfg(windows)]`，`#![allow(unsafe_code)]` 在 crate 顶部并写明原因，每个 unsafe 块写 `// SAFETY:`）；非 Windows 下 `Dock::new` 返回 `PlatformError::Unsupported`。
- `Cargo.toml` 可以添加 `oa-platform`、`oa-core`、`serde`、`tracing`、`windows`（`Win32_UI_Accessibility`、`Win32_UI_WindowsAndMessaging`、`Win32_Foundation`）依赖，全部 `workspace = true`。

## 测试
至少 14 个：几何（移植 spike 的全部测试）+ 上面列出的状态机场景（用 FakeWindows）+ `Latency` 百分位 + `Memory` 序列化往返。
