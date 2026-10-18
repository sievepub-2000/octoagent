//! [`WindowSystem`] for Windows: enumeration, geometry, ownership, visibility (§5.2, §7.2).
//!
//! Geometry uses the DWM *visible* frame (`DWMWA_EXTENDED_FRAME_BOUNDS`), not `GetWindowRect`,
//! because Windows 10 windows carry invisible resize borders that would leave a gap between the
//! panel and the target (verified in M0).

use oa_core::{PhysRect, WindowId, WindowRef};
use oa_platform::{PResult, PlatformError, WindowFilter, WindowState, WindowSystem};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, MAX_PATH, POINT, RECT, TRUE};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, EnumWindows, GWL_EXSTYLE, GWLP_HWNDPARENT, GetForegroundWindow,
    GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    RealGetWindowClassW, SW_HIDE, SW_MAXIMIZE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowPlacement, SetWindowPos, ShowWindow, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED, WS_EX_TOOLWINDOW,
};

use crate::classify::classify_app;

/// Windows implementation of [`WindowSystem`].
#[derive(Clone, Copy, Debug, Default)]
pub struct WinWindows;

/// `WindowId` carries the raw HWND value.
pub(crate) fn hwnd_of(id: WindowId) -> HWND {
    #[allow(clippy::cast_possible_truncation)] // WindowId stores the pointer-sized HWND
    HWND(id.0 as *mut core::ffi::c_void)
}

pub(crate) fn id_of(hwnd: HWND) -> WindowId {
    WindowId(hwnd.0 as u64)
}

fn alive(hwnd: HWND, id: WindowId) -> PResult<()> {
    // SAFETY: IsWindow only reads the handle table; any value is a valid argument.
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        Ok(())
    } else {
        Err(PlatformError::WindowGone(id))
    }
}

fn last_error(what: &str) -> PlatformError {
    PlatformError::Os(format!("{what}: {}", std::io::Error::last_os_error()))
}

/// Window title (empty when the window has none).
fn window_title(hwnd: HWND) -> String {
    // SAFETY: both calls take a window handle and write into our own buffer.
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; usize::try_from(len).unwrap_or(0) + 1];
        let n = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..usize::try_from(n.max(0)).unwrap_or(0)])
    }
}

/// Real window class (`RealGetWindowClassW` sees through superclassing, e.g. Office frames).
fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: writes at most `buf.len()` UTF-16 units into our buffer.
    let n = unsafe { RealGetWindowClassW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n as usize])
}

fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: writes one u32 into our local.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    pid
}

/// Executable file name of `pid` ("winword.exe"), empty when it cannot be queried.
fn process_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    // SAFETY: the handle is closed below; QueryFullProcessImageNameW writes into our buffer and
    // updates `len` with the number of characters written.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; MAX_PATH as usize];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            windows::core::PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit(['\\', '/']).next().unwrap_or(&path).to_owned()
    }
}

/// True while DWM reports the window as cloaked (UWP suspended, virtual desktop, hidden shell windows).
fn cloaked(hwnd: HWND) -> bool {
    let mut value = 0u32;
    // SAFETY: DwmGetWindowAttribute writes `size_of::<u32>()` bytes into `value`.
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut value).cast(),
            u32::try_from(size_of::<u32>()).unwrap_or(4),
        )
    };
    ok.is_ok() && value != 0
}

fn rect_to_phys(r: RECT) -> PhysRect {
    PhysRect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    }
}

/// Visible frame of a window: DWM extended bounds, falling back to `GetWindowRect`.
fn visible_frame(hwnd: HWND) -> Option<PhysRect> {
    let mut r = RECT::default();
    // SAFETY: writes a RECT into our local; the size argument matches.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            u32::try_from(size_of::<RECT>()).unwrap_or(16),
        )
    };
    if dwm.is_ok() && r.right > r.left && r.bottom > r.top {
        return Some(rect_to_phys(r));
    }
    let mut g = RECT::default();
    // SAFETY: same contract as above.
    if unsafe { GetWindowRect(hwnd, &raw mut g) }.is_ok() {
        Some(rect_to_phys(g))
    } else {
        None
    }
}

fn monitor_work_area(hwnd: HWND) -> Option<PhysRect> {
    // SAFETY: MonitorFromWindow always returns a monitor with MONITOR_DEFAULTTONEAREST;
    // GetMonitorInfoW fills the struct whose cbSize we set.
    unsafe {
        let monitor: HMONITOR = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &raw mut info).as_bool() {
            Some(rect_to_phys(info.rcWork))
        } else {
            None
        }
    }
}

fn describe_hwnd(hwnd: HWND) -> WindowRef {
    let pid = pid_of(hwnd);
    let process = process_name(pid);
    let class = window_class(hwnd);
    WindowRef {
        id: id_of(hwnd),
        pid,
        app: classify_app(&process, &class),
        title: window_title(hwnd),
        process,
        class,
    }
}

/// Shell windows that must never be offered as docking targets.
fn is_shell_class(class: &str) -> bool {
    matches!(
        class,
        "Shell_TrayWnd"
            | "Progman"
            | "WorkerW"
            | "Windows.UI.Core.CoreWindow"
            | "ApplicationFrameWindow"
            | "Shell_SecondaryTrayWnd"
    )
}

struct EnumCtx {
    filter: WindowFilter,
    out: Vec<WindowRef>,
}

/// `EnumWindows` callback: keep real, visible, non-cloaked, titled top-level windows.
unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    // SAFETY: `lparam` is the `&mut EnumCtx` we passed to EnumWindows and outlives the call.
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
    // SAFETY: reads of window state with a handle from the enumeration itself.
    let (visible, iconic) = unsafe { (IsWindowVisible(hwnd).as_bool(), IsIconic(hwnd).as_bool()) };
    if !visible || iconic || cloaked(hwnd) {
        return TRUE;
    }
    // SAFETY: GetWindowLongPtrW reads the style of a live window.
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if ex & WS_EX_TOOLWINDOW.0 != 0 {
        return TRUE;
    }
    let class = window_class(hwnd);
    if is_shell_class(&class) {
        return TRUE;
    }
    let title = window_title(hwnd);
    if title.trim().is_empty() {
        return TRUE;
    }
    let Some(frame) = visible_frame(hwnd) else {
        return TRUE;
    };
    if frame.w < ctx.filter.min_size || frame.h < ctx.filter.min_size {
        return TRUE;
    }
    let info = describe_hwnd(hwnd);
    if ctx.filter.exclude_pid == Some(info.pid) {
        return TRUE;
    }
    if ctx.filter.office_only && !info.app.has_object_model() {
        return TRUE;
    }
    ctx.out.push(info);
    TRUE
}

impl WindowSystem for WinWindows {
    fn enumerate(&self, filter: &WindowFilter) -> PResult<Vec<WindowRef>> {
        let mut ctx = EnumCtx {
            filter: filter.clone(),
            out: Vec::new(),
        };
        // SAFETY: `enum_proc` only touches the context pointer we pass, and the context lives
        // until EnumWindows returns.
        unsafe { EnumWindows(Some(enum_proc), LPARAM((&raw mut ctx) as isize)) }
            .map_err(|e| PlatformError::Os(format!("EnumWindows: {e}")))?;
        Ok(ctx.out)
    }

    fn describe(&self, id: WindowId) -> PResult<WindowRef> {
        let hwnd = hwnd_of(id);
        alive(hwnd, id)?;
        Ok(describe_hwnd(hwnd))
    }

    fn frame(&self, id: WindowId) -> PResult<PhysRect> {
        let hwnd = hwnd_of(id);
        alive(hwnd, id)?;
        visible_frame(hwnd).ok_or(PlatformError::WindowGone(id))
    }

    fn work_area(&self, id: WindowId) -> PResult<PhysRect> {
        let hwnd = hwnd_of(id);
        alive(hwnd, id)?;
        monitor_work_area(hwnd).ok_or_else(|| last_error("GetMonitorInfoW"))
    }

    fn scale_factor(&self, id: WindowId) -> PResult<f64> {
        let hwnd = hwnd_of(id);
        alive(hwnd, id)?;
        // SAFETY: reads the DPI of a live window; returns 0 on failure, handled below.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi == 0 {
            Ok(1.0)
        } else {
            Ok(f64::from(dpi) / 96.0)
        }
    }

    fn foreground(&self) -> PResult<Option<WindowRef>> {
        // SAFETY: no arguments; returns null when there is no foreground window.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            Ok(None)
        } else {
            Ok(Some(describe_hwnd(hwnd)))
        }
    }

    fn state(&self, id: WindowId) -> PResult<WindowState> {
        let hwnd = hwnd_of(id);
        alive(hwnd, id)?;
        // SAFETY: state queries on a live window handle.
        let (visible, iconic, zoomed) = unsafe {
            (
                IsWindowVisible(hwnd).as_bool(),
                IsIconic(hwnd).as_bool(),
                IsZoomed(hwnd).as_bool(),
            )
        };
        if iconic {
            return Ok(WindowState::Minimized);
        }
        if !visible || cloaked(hwnd) {
            return Ok(WindowState::Hidden);
        }
        if zoomed {
            return Ok(WindowState::Maximized);
        }
        // Full screen = the window covers its whole monitor (work area plus the taskbar strip).
        if let (Some(frame), Some(work)) = (visible_frame(hwnd), monitor_work_area(hwnd)) {
            if frame.x <= work.x
                && frame.y <= work.y
                && frame.right() >= work.right()
                && frame.bottom() > work.bottom()
            {
                return Ok(WindowState::FullScreen);
            }
        }
        Ok(WindowState::Normal)
    }

    fn set_frame(&self, id: WindowId, rect: PhysRect, flags: oa_platform::FrameFlags) -> PResult<()> {
        let hwnd = hwnd_of(id);
        alive(hwnd, id)?;
        let mut swp = SWP_NOOWNERZORDER;
        if flags.no_activate {
            swp |= SWP_NOACTIVATE;
        }
        if flags.keep_z_order {
            swp |= SWP_NOZORDER;
        }
        // A maximized window keeps snapping back to full size (and keeps its maximized look):
        // restore it first, without activating it, so the new rectangle sticks (2026-10-17: a
        // maximized Word stayed under the panel, its close button covered).
        // SAFETY: state query and ShowWindow on a live window handle.
        unsafe {
            if IsZoomed(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
        // The caller works in visible-frame coordinates; SetWindowPos works in window coordinates.
        // On Windows 10 the two differ by the invisible resize border, so the delta is added back.
        let (dx, dy, dw, dh) = frame_to_window_delta(hwnd);
        // SAFETY: moves a live window; all arguments are plain integers.
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                rect.x + dx,
                rect.y + dy,
                rect.w + dw,
                rect.h + dh,
                swp,
            )
            .map_err(|e| PlatformError::Os(format!("SetWindowPos: {e}")))
        }
    }

    fn maximize(&self, id: WindowId) -> PResult<()> {
        let hwnd = hwnd_of(id);
        alive(hwnd, id)?;
        // SAFETY: placement query/update and ShowWindow on a live window handle; the placement
        // struct is our own local with its length set.
        unsafe {
            if IsIconic(hwnd).as_bool() {
                // Minimized (e.g. the app quits while the document is in the taskbar): do not pop it
                // up, just make it come back maximized.
                let mut wp = WINDOWPLACEMENT {
                    length: u32::try_from(std::mem::size_of::<WINDOWPLACEMENT>()).unwrap_or(0),
                    ..Default::default()
                };
                GetWindowPlacement(hwnd, &mut wp)
                    .map_err(|e| PlatformError::Os(format!("GetWindowPlacement: {e}")))?;
                wp.flags |= WPF_RESTORETOMAXIMIZED;
                wp.showCmd = SW_SHOWMINNOACTIVE.0 as u32;
                SetWindowPlacement(hwnd, &wp)
                    .map_err(|e| PlatformError::Os(format!("SetWindowPlacement: {e}")))
            } else {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                Ok(())
            }
        }
    }

    fn normal_frame(&self, id: WindowId) -> PResult<Option<PhysRect>> {
        let hwnd = hwnd_of(id);
        alive(hwnd, id)?;
        let mut wp = WINDOWPLACEMENT {
            length: u32::try_from(size_of::<WINDOWPLACEMENT>()).unwrap_or(0),
            ..Default::default()
        };
        // SAFETY: placement query on a live window handle into our own local with its length set.
        unsafe { GetWindowPlacement(hwnd, &raw mut wp) }
            .map_err(|e| PlatformError::Os(format!("GetWindowPlacement: {e}")))?;
        // The normal position is in workspace coordinates (relative to the work area, not the
        // screen) and covers the whole window rectangle, invisible resize borders included.
        // SAFETY: MonitorFromWindow always returns a monitor with MONITOR_DEFAULTTONEAREST;
        // GetMonitorInfoW fills the struct whose cbSize we set.
        let (ox, oy) = unsafe {
            let monitor: HMONITOR = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &raw mut info).as_bool() {
                (
                    info.rcWork.left - info.rcMonitor.left,
                    info.rcWork.top - info.rcMonitor.top,
                )
            } else {
                (0, 0)
            }
        };
        let window = rect_to_phys(wp.rcNormalPosition);
        if window.w <= 0 || window.h <= 0 {
            return Ok(None);
        }
        let (dx, dy, dw, dh) = frame_to_window_delta(hwnd);
        Ok(Some(PhysRect {
            x: window.x + ox - dx,
            y: window.y + oy - dy,
            w: window.w - dw,
            h: window.h - dh,
        }))
    }

    fn set_owner(&self, panel: WindowId, owner: Option<WindowId>) -> PResult<()> {
        let hwnd = hwnd_of(panel);
        alive(hwnd, panel)?;
        let owner_handle = owner.map_or(0isize, |o| hwnd_of(o).0 as isize);
        // SAFETY: GWLP_HWNDPARENT sets the owner window; 0 clears it. Both handles are validated.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner_handle) };
        Ok(())
    }

    fn show(&self, id: WindowId, visible: bool) -> PResult<()> {
        let hwnd = hwnd_of(id);
        alive(hwnd, id)?;
        // SAFETY: ShowWindow on a live handle; the return value only reports the previous state.
        let _was_visible = unsafe { ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        Ok(())
    }

    fn set_topmost(&self, id: WindowId, topmost: bool) -> PResult<()> {
        let hwnd = hwnd_of(id);
        alive(hwnd, id)?;
        // SAFETY: only changes the Z order band of a live window.
        unsafe {
            SetWindowPos(
                hwnd,
                Some(if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST }),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .map_err(|e| PlatformError::Os(format!("SetWindowPos(topmost): {e}")))
        }
    }

    fn bring_to_front(&self, id: WindowId) -> PResult<()> {
        let hwnd = hwnd_of(id);
        alive(hwnd, id)?;
        // SAFETY: foreground handover; AllowSetForegroundWindow relaxes the foreground lock that
        // Windows applies when our process was not the last one to receive input.
        unsafe {
            if SetForegroundWindow(hwnd).as_bool() {
                let _ = SetFocus(Some(hwnd));
                return Ok(());
            }
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            if SetForegroundWindow(hwnd).as_bool() {
                let _ = SetFocus(Some(hwnd));
                Ok(())
            } else {
                Err(last_error("SetForegroundWindow"))
            }
        }
    }

    fn current_pid(&self) -> u32 {
        std::process::id()
    }

    fn identify(&self, window: &oa_core::WindowRef) -> oa_platform::PResult<oa_core::AppIdentity> {
        crate::identity::WinIdentity.identify(window)
    }
}

/// Difference between the window rect and the DWM visible frame: `(dx, dy, dw, dh)`.
fn frame_to_window_delta(hwnd: HWND) -> (i32, i32, i32, i32) {
    let mut g = RECT::default();
    // SAFETY: writes a RECT into our local.
    if unsafe { GetWindowRect(hwnd, &raw mut g) }.is_err() {
        return (0, 0, 0, 0);
    }
    let Some(frame) = visible_frame(hwnd) else {
        return (0, 0, 0, 0);
    };
    let window = rect_to_phys(g);
    (
        window.x - frame.x,
        window.y - frame.y,
        window.w - frame.w,
        window.h - frame.h,
    )
}

/// Clip a window to a rounded rectangle so the system backdrop (which fills the whole window
/// rectangle on Windows 10, M0 finding) follows the panel's corners. `radius` is in physical
/// pixels; `square_left` / `square_right` keep the side glued to a docked target sharp.
pub fn set_rounded_region(id: WindowId, radius: i32, square_left: bool, square_right: bool) -> PResult<()> {
    use windows::Win32::Graphics::Gdi::{
        CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, RGN_OR, SetWindowRgn,
    };
    let hwnd = hwnd_of(id);
    alive(hwnd, id)?;
    let mut r = RECT::default();
    // SAFETY: writes a RECT into our local.
    unsafe { GetWindowRect(hwnd, &raw mut r) }
        .map_err(|e| PlatformError::Os(format!("GetWindowRect: {e}")))?;
    if radius <= 0 {
        // Square window: no clipping at all (the backdrop already matches the window rectangle).
        // SAFETY: passing a null region removes any region previously set on our own window.
        unsafe {
            let _ = SetWindowRgn(hwnd, None, true);
        }
        return Ok(());
    }
    let (w, h) = (r.right - r.left + 1, r.bottom - r.top + 1);
    if w <= 0 || h <= 0 {
        return Err(PlatformError::WindowGone(id));
    }
    let d = (radius * 2).max(0);
    // SAFETY: every region handle created here is either combined into `rgn` (and then deleted)
    // or handed to SetWindowRgn, which takes ownership.
    unsafe {
        let rgn = CreateRoundRectRgn(0, 0, w, h, d, d);
        // Squaring a side means filling its rounded corners back in with a plain strip.
        for (square, x0, x1) in [
            (square_left, 0, radius.min(w)),
            (square_right, (w - radius).max(0), w),
        ] {
            if square && x1 > x0 {
                let patch = CreateRectRgn(x0, 0, x1, h);
                let _ = CombineRgn(Some(rgn), Some(rgn), Some(patch), RGN_OR);
                let _ = DeleteObject(patch.into());
            }
        }
        if SetWindowRgn(hwnd, Some(rgn), true) == 0 {
            let _ = DeleteObject(rgn.into());
            return Err(last_error("SetWindowRgn"));
        }
    }
    Ok(())
}

/// Drop `WS_CAPTION` from a frameless window (keeping `WS_THICKFRAME`, so native resizing still
/// works) and ask Windows to recompute the frame.
///
/// winit keeps `WS_CAPTION` on undecorated windows and hides the frame in `WM_NCCALCSIZE`; with the
/// acrylic backdrop applied, Windows 10 paints that caption anyway - a white title bar appears over
/// our own (M0 finding). winit rewrites the style whenever its window flags change, so the caller
/// re-runs this from time to time; the call is a no-op when the bit is already clear.
/// Returns true when the style was changed.
pub fn strip_caption(id: WindowId) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, SWP_FRAMECHANGED, WS_CAPTION};
    let hwnd = hwnd_of(id);
    // SAFETY: IsWindow guards the handle; the style calls only read/write the window's own style.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let caption = WS_CAPTION.0 as isize;
        if style & caption == 0 {
            return false;
        }
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !caption);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        true
    }
}

/// Stop DWM from painting the non-client area of a frameless window.
///
/// winit keeps `WS_CAPTION` on undecorated windows (it hides the frame in `WM_NCCALCSIZE`), and on
/// Windows 10 the acrylic backdrop makes DWM paint that caption again — a white title bar appears
/// over our own title bar (M0 finding, reproduced in the app). Disabling non-client rendering
/// keeps the styles (so native resizing still works) and hides the frame for good.
pub fn disable_nc_rendering(id: WindowId) {
    use windows::Win32::Graphics::Dwm::{DWMNCRP_DISABLED, DWMWA_NCRENDERING_POLICY, DwmSetWindowAttribute};
    let hwnd = hwnd_of(id);
    let policy: i32 = DWMNCRP_DISABLED.0;
    // SAFETY: DwmSetWindowAttribute reads `size_of::<i32>()` bytes from our local.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            (&raw const policy).cast(),
            u32::try_from(size_of::<i32>()).unwrap_or(4),
        )
    };
}

/// Windows 11 rounds windows itself; ask DWM for the small corner radius so the region above and
/// the system rounding agree. Fails silently on Windows 10 (attribute unknown).
pub fn set_dwm_round_corners(id: WindowId, rounded: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND};
    let hwnd = hwnd_of(id);
    let pref: i32 = if rounded {
        DWMWCP_ROUND.0
    } else {
        DWMWCP_DONOTROUND.0
    };
    // SAFETY: DwmSetWindowAttribute reads `size_of::<i32>()` bytes from our local.
    let _ = unsafe {
        windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const pref).cast(),
            u32::try_from(size_of::<i32>()).unwrap_or(4),
        )
    };
}

/// Screen point → window under it (used by "click the target window" docking).
/// Move a file to the Recycle Bin (`SHFileOperationW` with `FOF_ALLOWUNDO`): restorable, never a
/// permanent delete, and silent (no confirmation, progress or error UI).
pub fn recycle(path: &std::path::Path) -> Result<(), String> {
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };
    // `pFrom` takes wildcards: a pattern like `C:\work\*.docx` would send every match to the bin.
    // One exact, absolute path is all this function is for.
    let text = path.as_os_str().to_string_lossy();
    if !path.is_absolute() || text.contains(['*', '?', '\u{fffd}']) {
        return Err(format!(
            "{} is not one exact absolute path; nothing was moved to the Recycle Bin",
            path.display()
        ));
    }
    // pFrom is a list of NUL-terminated paths ending with an extra NUL.
    let mut from: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    from.push(0);
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: windows::core::PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    // SAFETY: `op` points at `from`, which lives until the call returns.
    let rc = unsafe { SHFileOperationW(&raw mut op) };
    if rc != 0 || op.fAnyOperationsAborted.as_bool() {
        return Err(format!(
            "could not move {} to the Recycle Bin (code {rc})",
            path.display()
        ));
    }
    Ok(())
}

/// Visible dialog boxes (`#32770`) owned by process `pid`, as (handle, title). Office shows its
/// message boxes and prompts this way; while one is open, every automation call waits for it.
pub fn dialogs_of(pid: u32) -> Vec<(isize, String)> {
    struct Ctx {
        pid: u32,
        out: Vec<(isize, String)>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        // SAFETY: `lparam` is the `Ctx` that lives on `dialogs_of`'s stack during EnumWindows.
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        let mut pid = 0u32;
        // SAFETY: plain queries on a window handle handed to us by EnumWindows.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == ctx.pid && IsWindowVisible(hwnd).as_bool() {
                let mut class = [0u16; 16];
                let n = RealGetWindowClassW(hwnd, &mut class);
                if n > 0 && String::from_utf16_lossy(&class[..n as usize]) == "#32770" {
                    let mut title = [0u16; 256];
                    let t = GetWindowTextW(hwnd, &mut title);
                    let t = usize::try_from(t).unwrap_or(0);
                    ctx.out
                        .push((hwnd.0 as isize, String::from_utf16_lossy(&title[..t])));
                }
            }
        }
        windows::core::BOOL(1)
    }
    let mut ctx = Ctx { pid, out: Vec::new() };
    // SAFETY: the callback only touches `ctx` for the duration of this call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut ctx as isize)) };
    ctx.out
}

pub fn window_at(point: (i32, i32)) -> Option<WindowRef> {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, WindowFromPoint};
    // SAFETY: both calls take plain values and return a handle or null.
    unsafe {
        let hwnd = WindowFromPoint(POINT {
            x: point.0,
            y: point.1,
        });
        if hwnd.0.is_null() {
            return None;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let top = if root.0.is_null() { hwnd } else { root };
        Some(describe_hwnd(top))
    }
}

/// Whether window `id` still exists and belongs to process `pid` (a window handle can be reused
/// by another program after its own closed).
#[must_use]
pub fn window_alive(id: WindowId, pid: u32) -> bool {
    let hwnd = hwnd_of(id);
    // SAFETY: IsWindow and GetWindowThreadProcessId only read the handle table and write into our
    // local.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let mut owner = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&raw mut owner));
        owner == pid
    }
}

/// Give the memory this process is not using back to Windows (the guard asked: memory is high).
pub fn trim_working_set() {
    // SAFETY: the pseudo handle of the current process needs no closing.
    unsafe {
        let _ = windows::Win32::System::ProcessStatus::K32EmptyWorkingSet(
            windows::Win32::System::Threading::GetCurrentProcess(),
        );
    }
}

/// End this process now with `code`, without the DLL detach notifications `ExitProcess` sends.
///
/// Measured 2026-10-17 (0.1.20 install test): after Quit, with Word once docked and closed, the
/// process stayed in termination for 20+ minutes with one thread in a wait — a library's detach
/// routine waiting on something that never came — holding the exe so msiexec could not replace it.
/// Everything worth keeping (settings, databases, logs) is flushed before this is called.
pub fn end_process(code: u32) -> ! {
    // SAFETY: the pseudo handle of the current process needs no closing; TerminateProcess on it
    // does not return when it succeeds.
    unsafe {
        let _ = windows::Win32::System::Threading::TerminateProcess(
            windows::Win32::System::Threading::GetCurrentProcess(),
            code,
        );
    }
    std::process::exit(code as i32)
}

/// Whether this process runs elevated (as administrator).
///
/// An elevated panel is invisible to UI Automation clients that are not elevated themselves
/// (inspect.exe, test scripts, screen readers started normally): Windows blocks their
/// `WM_GETOBJECT`, so they see the window frame and no controls (0.1.20, 2026-10-18).
pub fn process_is_elevated() -> bool {
    // SAFETY: a pure query of the current process token; no arguments.
    unsafe { windows::Win32::UI::Shell::IsUserAnAdmin() }.as_bool()
}

/// The program Windows opens files with this extension (".pdf") with: what a double-click in
/// Explorer would start. `None` when there is no association or it is not a plain program (a
/// Store app's handler).
pub fn associated_program(ext: &str) -> Option<std::path::PathBuf> {
    use windows::Win32::UI::Shell::{
        ASSOCF_INIT_IGNOREUNKNOWN, ASSOCF_NOTRUNCATE, ASSOCSTR_EXECUTABLE, AssocQueryStringW,
    };
    let ext = windows_core::HSTRING::from(ext);
    let mut buf = vec![0u16; 1024];
    let mut len = u32::try_from(buf.len()).unwrap_or(1024);
    // SAFETY: `buf` holds `len` UTF-16 units and outlives the call, which writes at most that many.
    let hr = unsafe {
        AssocQueryStringW(
            ASSOCF_NOTRUNCATE | ASSOCF_INIT_IGNOREUNKNOWN,
            ASSOCSTR_EXECUTABLE,
            &ext,
            windows_core::PCWSTR::null(),
            Some(windows_core::PWSTR(buf.as_mut_ptr())),
            &raw mut len,
        )
    };
    if hr.is_err() {
        return None;
    }
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    let path = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..end]));
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_classes_are_filtered() {
        assert!(is_shell_class("Shell_TrayWnd"));
        assert!(is_shell_class("Progman"));
        assert!(!is_shell_class("OpusApp"));
    }

    #[test]
    fn window_id_round_trip() {
        let hwnd = HWND(0x1234 as *mut core::ffi::c_void);
        assert_eq!(hwnd_of(id_of(hwnd)).0, hwnd.0);
    }

    #[test]
    fn rect_conversion() {
        let r = rect_to_phys(RECT {
            left: 10,
            top: 20,
            right: 110,
            bottom: 220,
        });
        assert_eq!((r.x, r.y, r.w, r.h), (10, 20, 100, 200));
        assert_eq!((r.right(), r.bottom()), (110, 220));
    }

    /// Needs a desktop session: enumerating must find at least this test runner's console or
    /// another visible window, and the foreground window must describe cleanly.
    #[test]
    #[ignore = "needs an interactive desktop"]
    fn enumerate_and_describe_live_windows() {
        let w = WinWindows;
        let list = w
            .enumerate(&WindowFilter {
                exclude_pid: None,
                min_size: 100,
                office_only: false,
            })
            .expect("enumerate");
        assert!(!list.is_empty(), "no top-level windows found");
        let first = &list[0];
        assert!(!first.title.is_empty());
        assert!(w.frame(first.id).is_ok());
        assert!(w.work_area(first.id).is_ok());
        assert!(w.scale_factor(first.id).expect("dpi") >= 1.0);
    }
}
