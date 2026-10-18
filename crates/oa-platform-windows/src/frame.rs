//! Custom window frame for the panel (the standard Win32 "client-area extension" technique used
//! by Explorer, Chromium and the Windows app SDK).
//!
//! Problem: winit keeps `WS_CAPTION` / `WS_THICKFRAME` on undecorated windows and only hides the
//! frame inside its own `WM_NCCALCSIZE`. Once an acrylic backdrop is applied, Windows paints that
//! frame again — a white caption bar plus system buttons appear, and they come back whenever the
//! window is (de)activated or resized.
//!
//! Fix: subclass the window (`SetWindowSubclass`, the documented way to extend a window someone
//! else owns) and take over the three non-client messages:
//! * `WM_NCCALCSIZE` → the client area covers the whole window (no frame, no caption);
//! * `WM_NCPAINT` → nothing to paint;
//! * `WM_NCACTIVATE` → handled with `lparam = -1`, which tells `DefWindowProc` not to redraw the
//!   frame on focus changes.
//!
//! The styles stay untouched, so `WS_THICKFRAME` keeps native resizing (`drag_resize_window`) and
//! Aero Snap working.

use oa_core::WindowId;
use oa_platform::{PResult, PlatformError};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetPropW, GetWindowRect, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT,
    HTTOP, HTTOPLEFT, HTTOPRIGHT, IsWindow, MINMAXINFO, NCCALCSIZE_PARAMS, RemovePropW, SC_MAXIMIZE,
    SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SetPropW, SetWindowPos, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_NCACTIVATE,
    WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCPAINT, WM_SYSCOMMAND,
};
use windows::core::w;

use crate::hit::{Hit, ResizeEdges, hit_test};
use crate::windows_sys::hwnd_of;

/// Subclass id; unique within the window.
const SUBCLASS_ID: usize = 0x0CA0;

/// What the hit test needs to know about one panel.
#[derive(Clone, Copy, Default)]
struct Chrome {
    /// Draggable strip in client pixels (see `set_caption_band`).
    band: Option<RECT>,
    /// Edges that offer a resize grip (see `set_resize_edges`).
    edges: ResizeEdges,
    /// Smallest size the user may drag the window to, in dip (see `set_min_size`).
    min_dip: Option<(i32, i32)>,
}

/// See `set_maximize_handler`.
type MaximizeHandler = std::rc::Rc<dyn Fn(bool)>;

// Per-panel chrome. Thread-local because a window's messages are always handled on the thread that
// created it, which for the panel is the same UI thread that sets these values.
thread_local! {
    static CHROME: std::cell::RefCell<std::collections::HashMap<isize, Chrome>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static ON_MAXIMIZE: std::cell::RefCell<std::collections::HashMap<isize, MaximizeHandler>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

fn with_chrome<T>(hwnd: HWND, f: impl FnOnce(&Chrome) -> T) -> T {
    CHROME.with(|c| f(c.borrow().get(&(hwnd.0 as isize)).unwrap_or(&Chrome::default())))
}

fn edit_chrome(window: WindowId, f: impl FnOnce(&mut Chrome)) {
    let key = hwnd_of(window).0 as isize;
    CHROME.with(|c| f(c.borrow_mut().entry(key).or_default()));
}

/// Which edges start a resize: all of them while floating; while docked only the edge facing the
/// document (the docking engine turns that into a new panel width, §6.3), and only its outer half
/// band, so the collapse grip drawn on that edge keeps the rest; none while collapsed or maximized.
pub fn set_resize_edges(window: WindowId, edges: ResizeEdges) {
    edit_chrome(window, |c| c.edges = edges);
}

/// What a title-bar double-click and the system's "maximize" command (Win+↑, Alt+Space) do: the
/// panel's own maximize, not Windows' — a frameless window maximized by Windows reaches past the
/// screen, and a docked one must be detached first. `handler(false)` toggles, `handler(true)`
/// asks for maximized. It runs inside the window procedure, so it should only schedule the work.
pub fn set_maximize_handler(window: WindowId, handler: impl Fn(bool) + 'static) {
    let key = hwnd_of(window).0 as isize;
    ON_MAXIMIZE.with(|m| {
        m.borrow_mut().insert(key, std::rc::Rc::new(handler));
    });
}

/// Run the window's maximize handler; false when it has none.
fn maximize_requested(hwnd: HWND, maximize: bool) -> bool {
    let handler = ON_MAXIMIZE.with(|m| m.borrow().get(&(hwnd.0 as isize)).cloned());
    match handler {
        Some(h) => {
            h(maximize);
            true
        }
        None => false,
    }
}

/// The smallest size (dip) the window may be resized to.
///
/// Slint's layout minimum is not passed to Windows for this frameless window, so the panel could
/// be dragged down to ~250 px, pushing the right-hand icon column out of the window (2026-09-25).
/// `WM_GETMINMAXINFO` now reports this minimum, scaled to the window's DPI.
pub fn set_min_size(window: WindowId, width_dip: i32, height_dip: i32) {
    edit_chrome(window, |c| {
        c.min_dip = Some((width_dip.max(1), height_dip.max(1)))
    });
}

/// Declare which part of the client area acts as the window's caption (title bar).
///
/// Inside that rectangle the hit test answers `HTCAPTION`, so Windows runs *its own* move loop:
/// the window follows the pointer from the first pixel, Aero Snap and double-click-to-maximise
/// work, and no code of ours is involved in the drag. This is the only way a custom-drawn title
/// bar behaves exactly like a normal window's.
///
/// `rect` is in client pixels relative to the window's top-left corner (`None` clears it). The
/// buttons drawn in the title bar must stay outside it, or they would become part of the caption
/// and stop being clickable.
pub fn set_caption_band(window: WindowId, rect: Option<(i32, i32, i32, i32)>) {
    edit_chrome(window, |c| {
        c.band = rect.map(|(left, top, right, bottom)| RECT {
            left,
            top,
            right,
            bottom,
        });
    });
}

/// Forget everything the hit test knows about a window (called when its frame is removed).
fn clear_chrome(window: WindowId) {
    let key = hwnd_of(window).0 as isize;
    CHROME.with(|c| {
        c.borrow_mut().remove(&key);
    });
    ON_MAXIMIZE.with(|m| {
        m.borrow_mut().remove(&key);
    });
}

/// Take over the non-client area of `window` so Windows never paints a frame or caption.
///
/// Idempotent and cheap when the frame is already ours: the panel re-checks every few hundred
/// milliseconds, and `SWP_FRAMECHANGED` makes Windows recompute and repaint the frame each time.
pub fn install_frameless(window: WindowId) -> PResult<()> {
    let hwnd = hwnd_of(window);
    // SAFETY: IsWindow validates the handle; SetWindowSubclass is the documented API for adding a
    // window procedure to a window owned by another component (here: winit).
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err(PlatformError::WindowGone(window));
        }
        // A window property records the install: it dies with the window, so a recreated window
        // (even one that reuses the handle value) is subclassed again.
        if !GetPropW(hwnd, w!("OctoAgentFrameless")).0.is_null() {
            return Ok(());
        }
        if !SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, 0).as_bool() {
            return Err(PlatformError::Os("SetWindowSubclass failed".into()));
        }
        // Any non-null value marks the install; it is never dereferenced.
        let marker = windows::Win32::Foundation::HANDLE(std::ptr::dangling_mut::<core::ffi::c_void>());
        let _ = SetPropW(hwnd, w!("OctoAgentFrameless"), Some(marker));
        // Ask Windows to recompute the frame with the new WM_NCCALCSIZE answer.
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
    Ok(())
}

/// Remove the subclass (used when a panel window is closed).
pub fn remove_frameless(window: WindowId) {
    clear_chrome(window);
    let hwnd = hwnd_of(window);
    // SAFETY: removing a subclass we installed; a missing entry simply returns false.
    unsafe {
        let _ = RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID);
        let _ = RemovePropW(hwnd, w!("OctoAgentFrameless"));
    }
}

/// Width of the resize grab band, in physical pixels: the same value Windows uses for a normal
/// sizing frame (`SM_CXSIZEFRAME + SM_CXPADDEDBORDER`), scaled to the window's DPI.
///
/// A normal window puts part of that band outside its visible edge; ours has no frame at all, so
/// the whole band sits just inside the edge.
fn sizing_border(hwnd: HWND) -> i32 {
    // SAFETY: both calls are pure metric queries; a zero DPI means "unknown" and falls back to 96.
    let (frame, padded, dpi) = unsafe {
        (
            GetSystemMetricsForDpi(SM_CXSIZEFRAME, 96),
            GetSystemMetricsForDpi(SM_CXPADDEDBORDER, 96),
            GetDpiForWindow(hwnd),
        )
    };
    let base = (frame + padded).clamp(4, 16);
    let dpi = if dpi == 0 {
        96
    } else {
        i32::try_from(dpi).unwrap_or(96)
    };
    (base * dpi) / 96
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        // Client area = window rectangle: keep the proposed rectangle unchanged.
        WM_NCCALCSIZE if wparam.0 != 0 => {
            // SAFETY: for `wparam != 0` Windows guarantees `lparam` points at NCCALCSIZE_PARAMS.
            let params = unsafe { &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS) };
            // rgrc[0] is the new window rectangle; leaving it as-is removes the whole frame.
            let _ = params.rgrc[0];
            LRESULT(0)
        }
        WM_NCPAINT => LRESULT(0),
        // Give the outer border back to the system so resizing feels exactly like a normal window
        // (same grab width, same cursors, Aero Snap, double-click-to-maximise on an edge). The
        // width is the one Windows itself uses for a sizing frame, not a guess.
        WM_NCHITTEST => {
            let mut r = RECT::default();
            // SAFETY: reads the window rectangle of a live window into our local.
            let got = unsafe { GetWindowRect(hwnd, &raw mut r) };
            if got.is_err() {
                // SAFETY: fall back to the default handling.
                return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            }
            #[allow(clippy::cast_possible_truncation)] // screen coordinates fit in i32
            let (x, y) = (
                (lparam.0 & 0xFFFF) as i16 as i32,
                ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            );
            let border = sizing_border(hwnd);
            let chrome = with_chrome(hwnd, |c| *c);
            let band = chrome.band.map(|b| (b.left, b.top, b.right, b.bottom));
            let ht = match hit_test(
                (r.left, r.top, r.right, r.bottom),
                (x, y),
                border,
                chrome.edges,
                band,
            ) {
                Hit::TopLeft => HTTOPLEFT,
                Hit::TopRight => HTTOPRIGHT,
                Hit::BottomLeft => HTBOTTOMLEFT,
                Hit::BottomRight => HTBOTTOMRIGHT,
                Hit::Top => HTTOP,
                Hit::Bottom => HTBOTTOM,
                Hit::Left => HTLEFT,
                Hit::Right => HTRIGHT,
                Hit::Caption => HTCAPTION,
                Hit::Client => HTCLIENT,
            };
            LRESULT(ht as isize)
        }
        // A double-click on the title bar maximizes / restores the panel our way (see
        // `set_maximize_handler`), as does the system's maximize command.
        WM_NCLBUTTONDBLCLK if wparam.0 == HTCAPTION as usize && maximize_requested(hwnd, false) => LRESULT(0),
        WM_SYSCOMMAND if (wparam.0 & 0xFFF0) == SC_MAXIMIZE as usize && maximize_requested(hwnd, true) => {
            LRESULT(0)
        }
        // Minimum track size: whatever winit reports, never smaller than the panel's layout needs.
        WM_GETMINMAXINFO => {
            // SAFETY: chaining first lets winit fill the structure; then we only raise its minimum.
            let r = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if let Some((w, h)) = with_chrome(hwnd, |c| c.min_dip) {
                // SAFETY: for WM_GETMINMAXINFO `lparam` points at a MINMAXINFO owned by the caller.
                let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                // SAFETY: pure metric query on a live window; 0 means unknown -> 96.
                let dpi = i32::try_from(unsafe { GetDpiForWindow(hwnd) })
                    .ok()
                    .filter(|d| *d > 0)
                    .unwrap_or(96);
                info.ptMinTrackSize.x = info.ptMinTrackSize.x.max(w * dpi / 96);
                info.ptMinTrackSize.y = info.ptMinTrackSize.y.max(h * dpi / 96);
            }
            r
        }
        // Move/resize loop: acrylic on Windows 10 makes the window trail the pointer, so the loop
        // runs with plain blur (see `backdrop::begin_move_loop`).
        WM_ENTERSIZEMOVE => {
            crate::backdrop::begin_move_loop(hwnd.0 as isize);
            // SAFETY: chaining to the next window procedure of this subclass chain.
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
        WM_EXITSIZEMOVE => {
            crate::backdrop::end_move_loop(hwnd.0 as isize);
            // SAFETY: as above.
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
        // `lparam = -1` keeps DefWindowProc from redrawing the (non-existent) frame on focus change.
        WM_NCACTIVATE => {
            // SAFETY: chaining to the next window procedure of this subclass chain.
            unsafe { DefSubclassProc(hwnd, msg, wparam, LPARAM(-1)) }
        }
        // SAFETY: everything else goes to winit's own window procedure.
        _ => unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installing_on_a_dead_window_reports_it() {
        assert!(matches!(
            install_frameless(WindowId(0)),
            Err(PlatformError::WindowGone(_))
        ));
    }
}
