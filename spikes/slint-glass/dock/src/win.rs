//! Windows implementation of the docking engine.
//!
//! This is the **only** module of the crate that contains `unsafe`; every
//! `unsafe` block carries a `// SAFETY:` comment explaining the invariant.
//!
//! Threading model
//! ----------------
//! `Docker` lives on the UI thread that owns the panel window and pumps a
//! message loop. All WinEvent hooks are installed with `WINEVENT_OUTOFCONTEXT`,
//! so their callbacks are delivered to *this* thread's message loop, which is
//! what makes the thread-local state below free of data races: nothing else
//! can run on this thread while a callback executes.
//!
//! Reentrancy rule: `SetWindowPos` on the panel synchronously raises
//! `EVENT_OBJECT_LOCATIONCHANGE` for our own process. Callbacks therefore
//! either ignore events for the panel window outright, or guard the
//! repositioning path with a reentrancy flag, and they never call a
//! window-mutating API while a `RefCell` borrow is held.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::OnceLock;

use anyhow::Context;
use windows::core::BOOL;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent, WINEVENTPROC};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
    EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, EnumWindows, GWLP_HWNDPARENT, GWL_EXSTYLE, GetClassNameW,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    OBJID_WINDOW, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WS_EX_TOOLWINDOW,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

use crate::geometry::{dragged_away, percentile, placement, scale, snap_side};
use crate::{DockConfig, DockStatus, LatencyStats, RawHwnd, Rect, Side, WindowInfo};

/// Ring-buffer capacity for latency samples.
const SAMPLE_CAP: usize = 2048;
/// Emit a summary line every N samples.
const LOG_EVERY: u64 = 200;
/// Classes that are never valid docking targets.
const EXCLUDED_CLASSES: [&str; 3] = ["Shell_TrayWnd", "Progman", "WorkerW"];
/// Minimum edge length (physical pixels) of a candidate window.
const MIN_CANDIDATE_EDGE: i32 = 200;
/// Message-loop tick used when a WinEvent carries no meaningful timestamp.
const NO_TICK: u32 = 0;

// ---------------------------------------------------------------------------
// Raw HWND <-> windows types
// ---------------------------------------------------------------------------

/// A null `HWND`, meaning "no window".
const NULL_HWND: HWND = HWND(std::ptr::null_mut());

/// Wrap a raw HWND value back into an `HWND`.
///
/// SAFETY: the value must originate from a real `HWND` (or be 0 for "none");
/// this is the documented round-trip and performs no dereference.
#[inline]
fn hwnd_of(raw: RawHwnd) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

/// Unwrap an `HWND` into its raw value.
///
/// SAFETY: `HWND` is a transparent newtype over a pointer, so reading `.0`
/// is always valid; the result is 0 for a null handle.
#[inline]
fn raw_of(hwnd: HWND) -> RawHwnd {
    hwnd.0 as isize
}

// ---------------------------------------------------------------------------
// Small Win32 wrappers, each isolating its own unsafe
// ---------------------------------------------------------------------------

fn to_rect(r: RECT) -> Rect {
    Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

fn get_window_rect(hwnd: HWND) -> anyhow::Result<Rect> {
    let mut r = RECT::default();
    // SAFETY: `r` is a live stack RECT and we pass its address to an API that
    // writes exactly one RECT.
    unsafe { GetWindowRect(hwnd, &mut r) }.context("GetWindowRect failed")?;
    Ok(to_rect(r))
}

/// Visible frame bounds (excludes the invisible resize border that
/// `GetWindowRect` reports); falls back to `GetWindowRect`.
fn frame_bounds(hwnd: HWND) -> Rect {
    let mut r = RECT::default();
    // SAFETY: we pass the address of a live RECT together with its exact size,
    // which is the contract of DwmGetWindowAttribute.
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if ok.is_ok() {
        let rect = to_rect(r);
        if rect.width() > 0 && rect.height() > 0 {
            return rect;
        }
    }
    get_window_rect(hwnd).unwrap_or_default()
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    // SAFETY: live u32 on the stack plus its exact size, per the API contract.
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    ok.is_ok() && cloaked != 0
}

/// Read a window string via `GetWindowTextW` / `GetClassNameW`.
fn window_string(hwnd: HWND, getter: unsafe fn(HWND, &mut [u16]) -> i32) -> String {
    // SAFETY: both getters accept a caller-owned UTF-16 buffer of arbitrary
    // length and return the number of characters written (excluding the NUL);
    // we bound the copy by the returned length and the buffer capacity.
    unsafe {
        let mut buf = [0u16; 512];
        let n = getter(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        let n = (n as usize).min(buf.len());
        String::from_utf16_lossy(&buf[..n])
    }
}

fn title_of(hwnd: HWND) -> String {
    window_string(hwnd, GetWindowTextW)
}

fn class_of(hwnd: HWND) -> String {
    window_string(hwnd, GetClassNameW)
}

fn pid_of(hwnd: HWND) -> u32 {
    // SAFETY: the out-parameter is optional; passing a valid stack slot is
    // strictly safer than passing null.
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

fn process_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    // SAFETY: read-only query right on a pid read from a live window; the
    // handle is closed on every path below.
    let handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(_) => return String::new(),
    };
    let name = query_process_name(handle);
    // SAFETY: `handle` came from OpenProcess above and is not used afterwards.
    if let Err(err) = unsafe { CloseHandle(handle) } {
        tracing::debug!(pid, error = %err, "CloseHandle failed for a process query handle");
    }
    name
}

fn query_process_name(handle: HANDLE) -> String {
    let mut buf = [0u16; 1024];
    let mut size = buf.len() as u32;
    // SAFETY: we hand the API a valid UTF-16 buffer and pass its capacity in
    // characters through `size`; on success `size` holds the written length,
    // which we clamp to the buffer before decoding.
    let ok = unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut size) };
    if ok.is_err() {
        return String::new();
    }
    let n = (size as usize).min(buf.len());
    let full = String::from_utf16_lossy(&buf[..n]);
    Path::new(full.as_str())
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or(full)
}

fn work_area(hwnd: HWND) -> Rect {
    // SAFETY: MonitorFromWindow accepts any window handle; GetMonitorInfoW
    // requires `cbSize` to be set first (done in the initializer below), and
    // fills the RECTs of our own local MONITORINFO, which we then copy out.
    unsafe {
        let mon: HMONITOR = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            to_rect(mi.rcWork)
        } else {
            to_rect(mi.rcMonitor)
        }
    }
}

fn dpi_of(hwnd: HWND) -> u32 {
    // SAFETY: GetDpiForWindow only reads window state; a 0 return (invalid
    // handle) is normalized to the 96 dpi reference.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 96 } else { dpi }
}

fn is_tool_window(hwnd: HWND) -> bool {
    // SAFETY: reading GWL_EXSTYLE is a pure read of window state.
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    (ex as u64 & WS_EX_TOOLWINDOW.0 as u64) != 0
}

fn is_visible(hwnd: HWND) -> bool {
    // SAFETY: pure window-state query.
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

fn is_minimized(hwnd: HWND) -> bool {
    // SAFETY: pure window-state query.
    unsafe { IsIconic(hwnd).as_bool() }
}

fn set_owner(panel: HWND, owner: HWND) {
    // SAFETY: GWLP_HWNDPARENT accepts a top-level HWND or null; both operands
    // are validated by the callers (our own panel handle and a target we
    // checked to be a visible top-level window).
    unsafe { SetWindowLongPtrW(panel, GWLP_HWNDPARENT, owner.0 as isize) };
}

fn owner_of(panel: HWND) -> HWND {
    // SAFETY: reading GWLP_HWNDPARENT returns whatever owner was previously
    // set; we only store the value and hand it back later.
    HWND(unsafe { GetWindowLongPtrW(panel, GWLP_HWNDPARENT) } as *mut core::ffi::c_void)
}

/// Move/resize the panel. Only the repositioning path (guarded by
/// `Docked::relocating`) may call this while a `STATE` borrow is held,
/// because it can synchronously deliver a WinEvent to this thread.
fn apply_position(panel: HWND, rect: Rect) -> anyhow::Result<()> {
    // SAFETY: `panel` is our own window; the flags forbid Z-order and
    // activation changes, so the call cannot reorder or destroy anything.
    unsafe {
        SetWindowPos(
            panel,
            None,
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
        )
    }
    .context("SetWindowPos failed while repositioning the panel")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Timing helpers
// ---------------------------------------------------------------------------

fn perf_freq() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: single i64 out-parameter, per the API contract.
        if unsafe { QueryPerformanceFrequency(&mut f) }.is_ok() && f > 0 { f } else { 0 }
    })
}

fn perf_now() -> i64 {
    let mut v = 0i64;
    // SAFETY: single i64 out-parameter, per the API contract.
    if unsafe { QueryPerformanceCounter(&mut v) }.is_ok() { v } else { 0 }
}

/// Microseconds elapsed between two performance-counter readings.
fn micros_between(start: i64, end: i64, freq: i64) -> u64 {
    if freq <= 0 {
        return 0;
    }
    let delta = (end - start).max(0);
    ((i128::from(delta) * 1_000_000) / i128::from(freq)).max(0) as u64
}

/// Time a WinEvent already spent in the queue, in milliseconds. Both counters
/// are wrapping u32 ticks, so wrapping subtraction yields the true difference.
fn event_age_ms(event_tick: u32) -> u64 {
    if event_tick == NO_TICK {
        return 0;
    }
    // SAFETY: GetTickCount takes no arguments and only reads a tick counter.
    let now = unsafe { GetTickCount() };
    now.wrapping_sub(event_tick) as u64
}

// ---------------------------------------------------------------------------
// Thread-local state
// ---------------------------------------------------------------------------

struct Docked {
    target: RawHwnd,
    side: Side,
    title: String,
    process: String,
    minimized: bool,
    /// Set while we reposition the panel, to swallow the resulting
    /// self-inflicted `EVENT_OBJECT_LOCATIONCHANGE`.
    relocating: bool,
}

struct Inner {
    panel: RawHwnd,
    config: DockConfig,
    on_status: Box<dyn Fn(DockStatus)>,
    panel_hooks: Vec<HWINEVENTHOOK>,
    target_hooks: Vec<HWINEVENTHOOK>,
    docked: Option<Docked>,
    /// Panel owner (`GWLP_HWNDPARENT`) captured before we first touch it.
    saved_owner: RawHwnd,
    owner_saved: bool,
    samples: Vec<u64>,
    sample_total: u64,
    max_event_age_ms: u64,
}

impl Inner {
    fn report(&self, status: DockStatus) {
        (self.on_status)(status);
    }

    fn status_of_docked(&self) -> Option<DockStatus> {
        self.docked.as_ref().map(|d| DockStatus::Docked {
            target_title: d.title.clone(),
            process: d.process.clone(),
            side: d.side,
        })
    }

    fn record(&mut self, us: u64, age_ms: u64) {
        if self.samples.len() >= SAMPLE_CAP {
            self.samples.remove(0);
        }
        self.samples.push(us);
        self.sample_total += 1;
        self.max_event_age_ms = self.max_event_age_ms.max(age_ms);
        if self.sample_total % LOG_EVERY == 0 {
            let stats = self.latency();
            tracing::info!(
                samples = stats.samples,
                p50_us = stats.p50_us,
                p95_us = stats.p95_us,
                max_us = stats.max_us,
                max_event_age_ms = stats.max_event_age_ms,
                "dock follow-up latency summary"
            );
        }
    }

    fn latency(&self) -> LatencyStats {
        let mut sorted = self.samples.clone();
        sorted.sort_unstable();
        LatencyStats {
            samples: self.sample_total,
            p50_us: percentile(&sorted, 50.0),
            p95_us: percentile(&sorted, 95.0),
            max_us: sorted.last().copied().unwrap_or(0),
            max_event_age_ms: self.max_event_age_ms,
        }
    }

    /// Where the panel belongs right now, or `None` when the target is
    /// minimized or hidden (then the panel must stay put).
    fn expected_rect(&self, docked: &Docked) -> Option<(Rect, Side)> {
        let target = hwnd_of(docked.target);
        if docked.minimized || is_minimized(target) || !is_visible(target) {
            return None;
        }
        let panel = hwnd_of(self.panel);
        let panel_w = get_window_rect(panel).ok()?.width();
        if panel_w <= 0 {
            return None;
        }
        let gap = scale(self.config.gap_dip, dpi_of(panel));
        Some(placement(frame_bounds(target), panel_w, Some(docked.side), work_area(target), gap))
    }

    /// Snap the panel back next to the target and record the latency.
    fn relocate(&mut self, event_tick: u32) {
        let start = perf_now();
        let freq = perf_freq();
        let age = event_age_ms(event_tick);

        let Some((rect, side)) = self.docked.as_ref().and_then(|d| self.expected_rect(d)) else { return };
        let panel = hwnd_of(self.panel);

        if let Some(d) = self.docked.as_mut() {
            d.side = side;
            d.relocating = true;
        }
        // The nested LOCATIONCHANGE this triggers is swallowed by `relocating`.
        let result = apply_position(panel, rect);
        if let Some(d) = self.docked.as_mut() {
            d.relocating = false;
        }

        match result {
            Ok(()) => self.record(micros_between(start, perf_now(), freq), age),
            Err(err) => tracing::warn!(error = %err, "failed to reposition the docked panel"),
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<Inner>> = const { RefCell::new(None) };
}

/// Borrow the docking state (if any) for the duration of `f`.
///
/// Avoid calling window-mutating Win32 APIs inside `f`: the `RefCell` borrow is
/// held and a nested callback would panic. The single exception is panel
/// repositioning, which is protected by `Docked::relocating`.
fn with_state<T>(f: impl FnOnce(&mut Inner) -> T) -> Option<T> {
    STATE.with(|slot| slot.borrow_mut().as_mut().map(f))
}

// ---------------------------------------------------------------------------
// Candidate enumeration
// ---------------------------------------------------------------------------

fn own_pid() -> u32 {
    // SAFETY: no arguments, pure read of the current process id.
    unsafe { GetCurrentProcessId() }
}

fn is_candidate(hwnd: HWND, own_pid: u32) -> bool {
    if hwnd == NULL_HWND || !is_visible(hwnd) || is_minimized(hwnd) {
        return false;
    }
    if is_tool_window(hwnd) || is_cloaked(hwnd) {
        return false;
    }
    let class = class_of(hwnd);
    if EXCLUDED_CLASSES.iter().any(|c| c.eq_ignore_ascii_case(&class)) {
        return false;
    }
    if title_of(hwnd).trim().is_empty() {
        return false;
    }
    if pid_of(hwnd) == own_pid {
        return false;
    }
    match get_window_rect(hwnd) {
        Ok(rect) => rect.width() >= MIN_CANDIDATE_EDGE && rect.height() >= MIN_CANDIDATE_EDGE,
        Err(_) => false,
    }
}

fn collect_candidates() -> Vec<WindowInfo> {
    let shared = Rc::new(RefCell::new(Vec::<WindowInfo>::new()));
    // Leak the Rc for the duration of the enumeration; the callback clones it
    // (refcount only) and we reclaim the box below.
    let leaked = Box::leak(Box::new(Rc::clone(&shared)));
    let lparam = LPARAM(std::ptr::from_mut(leaked) as isize);

    // SAFETY: `lparam` points at a live `Rc<RefCell<Vec<WindowInfo>>>` for the
    // whole call. The callback only performs read-only window queries and an
    // Rc clone/drop, so it cannot re-enter our docking state. EnumWindows is
    // synchronous and returns before we reclaim the box.
    let enumerated = unsafe { EnumWindows(Some(enum_candidate_proc), lparam) };
    if enumerated.is_err() {
        tracing::debug!("EnumWindows reported a failure while enumerating candidates");
    }

    // SAFETY: reclaims exactly the box leaked above; the callback never copies
    // the pointer, so this is the single owner of that allocation.
    let reclaimed = unsafe { Box::from_raw(lparam.0 as *mut Rc<RefCell<Vec<WindowInfo>>>) };
    drop(reclaimed);

    let mut result: Vec<WindowInfo> = shared.borrow_mut().drain(..).collect();
    result.sort_by(|a, b| {
        let area = |w: &WindowInfo| i64::from(w.rect.width()) * i64::from(w.rect.height());
        area(b).cmp(&area(a))
    });
    result
}

unsafe extern "system" fn enum_candidate_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the pointer leaked by `collect_candidates`; the box
    // behind it stays alive for the entire enumeration, so the Rc reference is
    // valid. We clone the Rc (refcount bump only) and drop it at the end.
    let shared = unsafe {
        match (lparam.0 as *const Rc<RefCell<Vec<WindowInfo>>>).as_ref() {
            Some(rc) => Rc::clone(rc),
            None => return true.into(),
        }
    };
    if is_candidate(hwnd, own_pid()) {
        let info = WindowInfo {
            hwnd: raw_of(hwnd),
            title: title_of(hwnd),
            class: class_of(hwnd),
            process: process_name(pid_of(hwnd)),
            rect: frame_bounds(hwnd),
        };
        shared.borrow_mut().push(info);
    }
    true.into()
}

// ---------------------------------------------------------------------------
// Hook installation / removal
// ---------------------------------------------------------------------------

fn install_hook(pid: u32, min: u32, max: u32, skip_own: bool, proc: WINEVENTPROC) -> Option<HWINEVENTHOOK> {
    let flags = WINEVENT_OUTOFCONTEXT | if skip_own { WINEVENT_SKIPOWNPROCESS } else { 0 };
    // SAFETY: `proc` is one of the `unsafe extern "system"` fns below, which
    // only touch this thread's state and read-only window APIs. The hook is
    // out-of-context, so the callback runs on this thread's message loop, and
    // it is unhooked in `Drop` while the state still exists.
    let hook = unsafe { SetWinEventHook(min, max, None::<HMODULE>, proc, pid, 0, flags) };
    if hook.0.is_null() {
        tracing::warn!(pid, event_min = min, event_max = max, "SetWinEventHook returned a null hook");
        None
    } else {
        Some(hook)
    }
}

fn remove_hooks(hooks: &mut Vec<HWINEVENTHOOK>) {
    for hook in hooks.drain(..) {
        // SAFETY: each handle comes from `SetWinEventHook` and is unhooked at
        // most once because the vector is drained.
        if !unsafe { UnhookWinEvent(hook) }.as_bool() {
            tracing::debug!("UnhookWinEvent failed for an already-dead hook");
        }
    }
}

// ---------------------------------------------------------------------------
// Core operations (shared by the public API and the hook callbacks)
// ---------------------------------------------------------------------------

fn dock_to_inner(inner: &mut Inner, target: RawHwnd, side: Option<Side>) -> anyhow::Result<()> {
    if target == 0 || target == inner.panel {
        anyhow::bail!("请先点击要吸附的目标窗口");
    }
    let target_h = hwnd_of(target);
    let panel_h = hwnd_of(inner.panel);
    if !is_visible(target_h) {
        anyhow::bail!("目标窗口不可见");
    }

    let panel_w = get_window_rect(panel_h).context("cannot read the panel rectangle")?.width();
    if panel_w <= 0 {
        anyhow::bail!("面板窗口宽度为 0，无法吸附");
    }
    let gap = scale(inner.config.gap_dip, dpi_of(panel_h));
    let (rect, used_side) = placement(frame_bounds(target_h), panel_w, side, work_area(target_h), gap);

    // Remember the original owner once so that Drop can restore it exactly.
    if !inner.owner_saved {
        inner.saved_owner = raw_of(owner_of(panel_h));
        inner.owner_saved = true;
    }
    // Owner = target keeps the panel above the target without global topmost.
    set_owner(panel_h, target_h);
    apply_position(panel_h, rect).context("failed to place the panel next to the target")?;

    let pid = pid_of(target_h);
    remove_hooks(&mut inner.target_hooks);
    let mut hooks = Vec::new();
    for (first, last) in [
        (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        (EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY),
    ] {
        if let Some(hook) = install_hook(pid, first, last, true, Some(target_event_proc)) {
            hooks.push(hook);
        }
    }
    inner.target_hooks = hooks;
    if inner.target_hooks.is_empty() {
        tracing::warn!(pid, "no WinEvent hook could be installed for the target process");
    }

    let title = title_of(target_h);
    let process = process_name(pid);
    inner.docked = Some(Docked {
        target,
        side: used_side,
        title: title.clone(),
        process: process.clone(),
        minimized: false,
        relocating: false,
    });
    inner.report(DockStatus::Docked { target_title: title, process, side: used_side });
    tracing::info!(target, side = ?used_side, "panel docked");
    Ok(())
}

/// `reason = Some(..)` reports `Lost` instead of `Idle`.
fn undock_inner(inner: &mut Inner, reason: Option<String>) {
    if inner.docked.is_none() && reason.is_none() {
        return;
    }
    remove_hooks(&mut inner.target_hooks);
    if inner.owner_saved {
        set_owner(hwnd_of(inner.panel), hwnd_of(inner.saved_owner));
    }
    inner.docked = None;
    inner.report(match reason {
        Some(reason) => DockStatus::Lost { reason },
        None => DockStatus::Idle,
    });
    tracing::debug!("panel undocked");
}

fn foreground_target(panel: RawHwnd) -> anyhow::Result<RawHwnd> {
    // SAFETY: GetForegroundWindow takes no arguments and returns a live HWND
    // or NULL, which we translate into an error below.
    let fg = unsafe { GetForegroundWindow() };
    let raw = raw_of(fg);
    if raw == 0 || raw == panel {
        anyhow::bail!("请先点击要吸附的目标窗口");
    }
    if pid_of(fg) == own_pid() {
        anyhow::bail!("请先点击要吸附的目标窗口");
    }
    Ok(raw)
}

// ---------------------------------------------------------------------------
// WinEvent callbacks
// ---------------------------------------------------------------------------

/// Panel-process hook: the user dragged or resized the panel itself.
unsafe extern "system" fn panel_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    event_tick: u32,
) {
    if event != EVENT_SYSTEM_MOVESIZEEND {
        return;
    }

    // Decide from the state, then act after the borrow is released.
    enum Action {
        Nothing,
        Snap(RawHwnd, Side),
        Undock,
        Reposition,
    }
    let action = with_state(|inner| {
        if raw_of(hwnd) != inner.panel {
            return Action::Nothing;
        }
        let panel = hwnd_of(inner.panel);
        if !is_visible(panel) {
            return Action::Nothing;
        }
        let Ok(actual) = get_window_rect(panel) else { return Action::Nothing };

        let Some(docked) = inner.docked.as_ref() else {
            // Free-floating: snap to the closest candidate edge.
            let threshold = scale(inner.config.snap_threshold_dip, dpi_of(panel));
            let mut best: Option<(i32, RawHwnd, Side)> = None;
            for cand in collect_candidates() {
                let Some(side) = snap_side(actual, cand.rect, threshold) else { continue };
                let dist = if side == Side::Right {
                    (actual.left - cand.rect.right).abs()
                } else {
                    (actual.right - cand.rect.left).abs()
                };
                if best.is_none_or(|(best_dist, _, _)| dist < best_dist) {
                    best = Some((dist, cand.hwnd, side));
                }
            }
            return match best {
                Some((_, target, side)) => Action::Snap(target, side),
                None => Action::Nothing,
            };
        };

        let threshold = scale(inner.config.undock_threshold_dip, dpi_of(panel));
        match inner.expected_rect(docked) {
            // Target minimized/hidden: leave the panel where the user put it.
            None => Action::Nothing,
            Some((expected, _)) if dragged_away(actual, expected, threshold) => Action::Undock,
            Some(_) => Action::Reposition,
        }
    })
    .unwrap_or(Action::Nothing);

    match action {
        Action::Nothing => {}
        Action::Snap(target, side) => {
            match with_state(|inner| dock_to_inner(inner, target, Some(side))) {
                Some(Ok(())) => tracing::debug!(target, "panel snapped to a window"),
                Some(Err(err)) => tracing::warn!(error = %err, "snap to window failed"),
                None => tracing::debug!("docking state vanished before snapping"),
            }
        }
        Action::Undock => {
            with_state(|inner| undock_inner(inner, None));
        }
        Action::Reposition => {
            with_state(|inner| inner.relocate(event_tick));
        }
    }
}

/// Target-process hook: follow the target, react to minimize / destroy.
unsafe extern "system" fn target_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    event_tick: u32,
) {
    // Only whole-window events for the window we are currently docked to.
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
        return;
    }
    let watched = with_state(|inner| inner.docked.as_ref().map(|d| d.target)).flatten();
    let Some(watched) = watched else { return };
    if raw_of(hwnd) != watched {
        return;
    }

    match event {
        EVENT_OBJECT_LOCATIONCHANGE => {
            with_state(|inner| {
                if inner.docked.as_ref().is_some_and(|d| d.relocating) {
                    return; // our own SetWindowPos echoing back
                }
                inner.relocate(event_tick);
            });
        }
        EVENT_SYSTEM_MINIMIZESTART => {
            with_state(|inner| {
                if let Some(docked) = inner.docked.as_mut() {
                    docked.minimized = true;
                }
                inner.report(DockStatus::TargetMinimized);
            });
        }
        EVENT_SYSTEM_MINIMIZEEND => {
            with_state(|inner| {
                if let Some(docked) = inner.docked.as_mut() {
                    docked.minimized = false;
                }
                inner.relocate(event_tick);
                if let Some(status) = inner.status_of_docked() {
                    inner.report(status);
                }
            });
        }
        EVENT_OBJECT_DESTROY => {
            with_state(|inner| undock_inner(inner, Some("目标窗口已关闭".to_string())));
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Public inner type used by `crate::Docker`
// ---------------------------------------------------------------------------

/// Windows backing state for [`crate::Docker`].
///
/// Not `Send`: it owns thread-affine WinEvent hooks and relies on the
/// thread-local state slot those callbacks read.
pub struct DockerInner {
    panel: RawHwnd,
}

impl DockerInner {
    pub fn new(panel: RawHwnd, config: DockConfig, on_status: impl Fn(DockStatus) + 'static) -> anyhow::Result<DockerInner> {
        if panel == 0 {
            anyhow::bail!("invalid panel window handle");
        }
        if !is_visible(hwnd_of(panel)) {
            tracing::warn!("panel window is not visible yet; docking is still armed");
        }

        if STATE.with(|slot| slot.borrow().is_some()) {
            anyhow::bail!("a Docker already exists on this thread");
        }
        STATE.with(|slot| {
            *slot.borrow_mut() = Some(Inner {
                panel,
                config,
                on_status: Box::new(on_status),
                panel_hooks: Vec::new(),
                target_hooks: Vec::new(),
                docked: None,
                saved_owner: 0,
                owner_saved: false,
                samples: Vec::new(),
                sample_total: 0,
                max_event_age_ms: 0,
            });
        });

        // Panel-process hook: catches the user dragging/resizing the panel.
        let hook = install_hook(
            own_pid(),
            EVENT_SYSTEM_MOVESIZESTART,
            EVENT_SYSTEM_MOVESIZEEND,
            false,
            Some(panel_event_proc),
        );
        let armed = match hook {
            Some(hook) => with_state(|inner| {
                inner.panel_hooks.push(hook);
            })
            .is_some(),
            None => false,
        };
        if !armed {
            STATE.with(|slot| {
                *slot.borrow_mut() = None;
            });
            anyhow::bail!("failed to install the panel move/size event hook");
        }

        Ok(DockerInner { panel })
    }

    pub fn dock_to(&self, target: RawHwnd, side: Option<Side>) -> anyhow::Result<()> {
        with_state(|inner| dock_to_inner(inner, target, side)).context("no Docker is alive on this thread")?
    }

    pub fn dock_to_foreground(&self) -> anyhow::Result<()> {
        let target = foreground_target(self.panel)?;
        self.dock_to(target, None)
    }

    pub fn undock(&self) {
        with_state(|inner| undock_inner(inner, None));
    }

    pub fn is_docked(&self) -> bool {
        with_state(|inner| inner.docked.is_some()).unwrap_or(false)
    }

    pub fn latency(&self) -> LatencyStats {
        with_state(|inner| inner.latency()).unwrap_or_default()
    }

    pub fn candidates(&self) -> Vec<WindowInfo> {
        collect_candidates()
    }
}

impl Drop for DockerInner {
    fn drop(&mut self) {
        let taken = STATE.with(|slot| slot.borrow_mut().take());
        if let Some(mut inner) = taken {
            undock_inner(&mut inner, None);
            remove_hooks(&mut inner.panel_hooks);
            remove_hooks(&mut inner.target_hooks);
            // Belt and braces: restore the owner exactly as it was found.
            if inner.owner_saved {
                set_owner(hwnd_of(inner.panel), hwnd_of(inner.saved_owner));
            }
            let stats = inner.latency();
            tracing::info!(
                samples = stats.samples,
                p50_us = stats.p50_us,
                p95_us = stats.p95_us,
                max_us = stats.max_us,
                max_event_age_ms = stats.max_event_age_ms,
                "docking engine shutting down"
            );
        }
    }
}
