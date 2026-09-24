# 任务卡 spike-T3：磁吸 / 吸附引擎（Windows，独立 crate `oa-spike-dock`）

## 背景
OctoAgent 面板要能吸附在任意 Office（或其它程序）主窗口的左/右外侧，目标窗口移动、缩放、最小化、还原、关闭时面板跟随或解除；用户拖动面板靠近某窗口边缘时自动磁吸。本 crate 只用 Win32（`windows 0.62`），**不依赖 Slint**，由 T2 在主程序中接入。

## 你要写的文件（仅限这些）
- `dock/src/lib.rs` —— 公共 API、类型、非 Windows 平台的桩实现（全部返回 `anyhow::bail!("docking is only implemented on Windows")`）。
- `dock/src/geometry.rs` —— **纯函数**几何计算（无 unsafe、无 Win32 调用），配完整单元测试。
- `dock/src/win.rs` —— Windows 实现（`#[cfg(windows)]`），**unsafe 只允许出现在这个文件**，每处写 `// SAFETY:`。

## 公共 API（必须逐字一致，T2 依赖）
```rust
pub type RawHwnd = isize;                         // HWND 的原始值（hwnd.0 as isize），不对外暴露 windows 类型

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side { Left, Right }

#[derive(Clone, Debug, PartialEq)]
pub enum DockStatus {
    Idle,
    Docked { target_title: String, process: String, side: Side },
    TargetMinimized,
    Lost { reason: String },                      // 目标被关闭 / 句柄失效
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatencyStats { pub samples: u64, pub p50_us: u64, pub p95_us: u64, pub max_us: u64, pub max_event_age_ms: u64 }

#[derive(Clone, Copy, Debug)]
pub struct DockConfig { pub snap_threshold_dip: i32, pub undock_threshold_dip: i32, pub gap_dip: i32 }
impl Default for DockConfig { fn default() -> Self { Self { snap_threshold_dip: 24, undock_threshold_dip: 48, gap_dip: 0 } } }

#[derive(Clone, Debug)]
pub struct WindowInfo { pub hwnd: RawHwnd, pub title: String, pub class: String, pub process: String, pub rect: Rect }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect { pub left: i32, pub top: i32, pub right: i32, pub bottom: i32 }   // 物理像素
impl Rect { pub fn width(&self) -> i32; pub fn height(&self) -> i32; }

/// 必须在拥有面板窗口、并运行消息循环的 UI 线程上创建和调用（WinEvent 钩子用 WINEVENT_OUTOFCONTEXT，回调在安装钩子的线程上执行）。
/// 非 Send / 非 Sync。
pub struct Docker { /* 私有 */ }
impl Docker {
    pub fn new(panel: RawHwnd, config: DockConfig, on_status: impl Fn(DockStatus) + 'static) -> anyhow::Result<Docker>;
    pub fn dock_to(&self, target: RawHwnd, side: Option<Side>) -> anyhow::Result<()>;   // None = 自动选择屏幕空间更大的一侧
    pub fn dock_to_foreground(&self) -> anyhow::Result<()>;   // 当前前台窗口（排除面板自身及本进程窗口）
    pub fn undock(&self);
    pub fn is_docked(&self) -> bool;
    pub fn latency(&self) -> LatencyStats;
    pub fn candidates(&self) -> Vec<WindowInfo>;              // 可吸附的顶层应用窗口
}
impl Drop for Docker { /* 卸载全部钩子、恢复 owner */ }
```

## geometry.rs（纯函数 + 单元测试，至少 12 个测试）
```rust
pub fn scale(dip: i32, dpi: u32) -> i32;                       // dip * dpi / 96，四舍五入
/// 计算吸附后面板位置。panel_w 为面板当前宽度（物理像素）；work 为目标所在显示器工作区。
/// 规则：Right → x = target.right + gap；Left → x = target.left - panel_w - gap；y = target.top；h = target.height()。
/// 若选定侧放不下（超出 work），自动换另一侧；两侧都放不下时，放在目标内侧贴边（覆盖目标边缘），返回实际使用的 Side。
/// side = None 时选择 work 内剩余空间更大的一侧。高度不得超过 work 高度，y 需夹在 work 内。
pub fn placement(target: Rect, panel_w: i32, side: Option<Side>, work: Rect, gap: i32) -> (Rect, Side);
/// 磁吸判定：面板与候选窗口垂直重叠 ≥ 面板高度的 50%，且 |panel.left - cand.right| ≤ threshold → Some(Right)；
/// |panel.right - cand.left| ≤ threshold → Some(Left)；否则 None。两者都满足时取距离更近者。
pub fn snap_side(panel: Rect, cand: Rect, threshold: i32) -> Option<Side>;
/// 吸附状态下，面板偏离"应在位置"超过 threshold（任一边）时返回 true（用户把它拖走了 → 解除吸附）。
pub fn dragged_away(actual: Rect, expected: Rect, threshold: i32) -> bool;
pub fn percentile(sorted_us: &[u64], p: f64) -> u64;           // 最近秩法，空切片返回 0
```

## 已核实的 windows 0.62 API 签名（直接使用，不必再查）
```rust
use windows::Win32::Foundation::{HWND, RECT, LPARAM, CloseHandle, HANDLE};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
// SetWinEventHook(eventmin: u32, eventmax: u32, hmod: Option<HMODULE>, pfn: WINEVENTPROC, idprocess: u32, idthread: u32, dwflags: u32) -> HWINEVENTHOOK
// WINEVENTPROC = Option<unsafe extern "system" fn(HWINEVENTHOOK, u32 /*event*/, HWND, i32 /*idObject*/, i32 /*idChild*/, u32 /*thread*/, u32 /*dwmsEventTime*/)>
// UnhookWinEvent(h) -> BOOL
use windows::Win32::UI::WindowsAndMessaging::*;
// SetWindowPos(hwnd, hwndinsertafter: Option<HWND>, x, y, cx, cy, SET_WINDOW_POS_FLAGS) -> windows::core::Result<()>
// SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, isize) -> isize ; GetWindowLongPtrW(hwnd, GWL_EXSTYLE) -> isize
// EnumWindows(Some(enum_proc), LPARAM) -> Result<()>，enum_proc: unsafe extern "system" fn(HWND, LPARAM) -> BOOL
// GetForegroundWindow() -> HWND ; GetWindowTextW(hwnd, &mut [u16]) -> i32 ; GetClassNameW(hwnd, &mut [u16]) -> i32
// GetWindowThreadProcessId(hwnd, Option<*mut u32>) -> u32 ; IsIconic(hwnd) -> BOOL ; IsWindowVisible(hwnd) -> BOOL
// GetWindowRect(hwnd, *mut RECT) -> Result<()>
// 常量：EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_DESTROY, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND,
//       EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS（均为 u32）；
//       OBJID_WINDOW 为 OBJECT_IDENTIFIER(0)（与回调的 i32 比较用 OBJID_WINDOW.0）；CHILDID_SELF = 0；
//       SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER；GWLP_HWNDPARENT；GWL_EXSTYLE；WS_EX_TOOLWINDOW.0
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_CLOAKED};
// DwmGetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE, *mut c_void, u32) -> Result<()>
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, GetMonitorInfoW, MONITORINFO, MONITOR_DEFAULTTONEAREST};
// MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) -> HMONITOR ; GetMonitorInfoW(hmon, *mut MONITORINFO) -> BOOL（先设 cbSize）
use windows::Win32::UI::HiDpi::GetDpiForWindow;          // GetDpiForWindow(hwnd) -> u32
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};   // (*mut i64) -> Result<()>
use windows::Win32::System::SystemInformation::GetTickCount;   // () -> u32
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, GetCurrentProcessId,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_NAME_WIN32};
// OpenProcess(PROCESS_ACCESS_RIGHTS, bool, u32) -> Result<HANDLE> ; QueryFullProcessImageNameW(HANDLE, PROCESS_NAME_FORMAT, PWSTR, *mut u32) -> Result<()>
```
- `HWND` 在 0.62 是 `HWND(pub *mut core::ffi::c_void)`：`RawHwnd` → `HWND(raw as *mut core::ffi::c_void)`；反向 `hwnd.0 as isize`。`HWND` 不是 `Send`。
- `BOOL` 用 `.as_bool()` 判断；`windows::core::Result` 可用 `?` 并通过 `anyhow::Context` 加上下文。

## win.rs 实现要点
- 状态放在 `thread_local! { static STATE: RefCell<Option<Inner>> }`，钩子回调是 `unsafe extern "system" fn`，在回调里 `STATE.with(...)`。**禁止 `static mut`**。注意回调里不要持有 `RefCell` 借用时再调用会重入回调的 API（`SetWindowPos` 可能同步触发本进程的 `LOCATIONCHANGE`；对面板自身的事件要先释放借用或直接忽略面板 hwnd 的 LOCATIONCHANGE）。
- `Docker::new` 安装**面板所在进程**的钩子：`EVENT_SYSTEM_MOVESIZESTART..=EVENT_SYSTEM_MOVESIZEEND`，只处理 hwnd == panel 的事件：
  - 未吸附：`MOVESIZEEND` 时枚举候选窗口，用 `snap_side` 找到最近的可吸附窗口 → `dock_to(cand, Some(side))`。
  - 已吸附：`MOVESIZEEND` 时若 `dragged_away` → `undock()`，否则调用一次重新定位（弹回）。
- `dock_to` 为目标进程安装钩子（`idProcess` = 目标 pid，`WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS`）：
  - `EVENT_OBJECT_LOCATIONCHANGE`：仅处理 `hwnd == target && idObject == OBJID_WINDOW(0) && idChild == CHILDID_SELF(0)` → 重新定位。
  - `EVENT_SYSTEM_MINIMIZESTART` → 状态 `TargetMinimized`；`EVENT_SYSTEM_MINIMIZEEND` → 重新定位并回到 `Docked`。
  - `EVENT_OBJECT_DESTROY`（hwnd == target、idObject == OBJID_WINDOW）→ `undock()` 并发 `Lost { reason: "目标窗口已关闭" }`。
  - 设置 owner：`SetWindowLongPtrW(panel, GWLP_HWNDPARENT, target)`，使面板始终在目标之上且不全局置顶；`undock` 时恢复为 0。
- 重新定位：`DwmGetWindowAttribute(target, DWMWA_EXTENDED_FRAME_BOUNDS)` 取可见边框（不要用 `GetWindowRect`，它含不可见的缩放边框）；面板宽度用面板当前 `GetWindowRect` 宽度；工作区用 `MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST)` + `GetMonitorInfoW`；阈值与间距用 `GetDpiForWindow(panel)` 经 `scale` 换算；`SetWindowPos(panel, None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER)`。目标最小化（`IsIconic`）或不可见时不移动。
- 延迟统计：回调入口 `QueryPerformanceCounter` → `SetWindowPos` 返回后再取，计算微秒；事件排队时长 = `GetTickCount() - dwmsEventTime`（毫秒）。保留最近 2048 个样本，`latency()` 用 `percentile` 计算。每 200 个样本 `tracing::info!` 一次汇总。
- 候选窗口（`candidates`）：`EnumWindows`，排除：不可见、最小化、`WS_EX_TOOLWINDOW`、无标题、`DWMWA_CLOAKED` 非 0、本进程窗口、类名 `Shell_TrayWnd` / `Progman` / `WorkerW`、宽或高 < 200。进程名用 `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `QueryFullProcessImageNameW` 取文件名。
- `dock_to_foreground`：`GetForegroundWindow()`，若是面板或本进程窗口则报错 "请先点击要吸附的目标窗口"。
- `Drop`：`UnhookWinEvent` 全部钩子，恢复 owner。
- 所有 Win32 错误转为 `anyhow` 错误并带上下文（`.context("...")`），不要 panic。

## 验收（run_check 必须全部通过）
- `cargo clippy -p oa-spike-dock --message-format short -- -D warnings`
- `cargo test -p oa-spike-dock --message-format short`
