//! Window → document object (§8.3, method 1): find the document child window under the Office
//! frame and ask it for its native object model with `AccessibleObjectFromWindow(OBJID_NATIVEOM)`.
//! This maps a specific window to its own document even with several Office instances running.

use oa_core::AppKind;
use oa_office::OfficeError;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Com::IDispatch;
use windows::Win32::UI::Accessibility::AccessibleObjectFromWindow;
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetAncestor, GetClassNameW, GA_ROOT};
use windows_core::{BOOL, Interface};

use crate::dispatch::{Arg, Dispatch};

/// OBJID_NATIVEOM
const OBJID_NATIVEOM: u32 = 0xFFFF_FFF0;

/// Document-pane window classes per application, most specific first.
/// WPS entries are best guesses; the generic fallback below covers the rest (verified in M3 testing).
pub(crate) fn candidate_classes(app: AppKind) -> &'static [&'static str] {
    match app {
        AppKind::Word | AppKind::WpsWriter => &["_WwG", "_WwB", "OpusApp"],
        AppKind::Excel | AppKind::WpsSheets => &["EXCEL7", "XLDESK", "EXCEL<"],
        AppKind::PowerPoint | AppKind::WpsPresentation => &["mdiClass", "paneClassDC", "PPTFrameClass"],
        // A Visio document window does not answer OBJID_NATIVEOM at all, so there is no child
        // class worth enumerating; `window_object` resolves Visio through the application's
        // `Windows` collection instead.
        AppKind::Visio => &[],
        _ => &[],
    }
}

fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: hwnd may be stale; GetClassNameW then returns 0 and we get an empty string.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0)])
}

struct Search {
    wanted: &'static [&'static str],
    found: Vec<(usize, HWND)>,
}

unsafe extern "system" fn collect(child: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam carries the &mut Search passed to EnumChildWindows below; it outlives the enumeration.
    let search = unsafe { &mut *(lparam.0 as *mut Search) };
    let class = class_of(child);
    if let Some(rank) = search.wanted.iter().position(|c| *c == class) {
        search.found.push((rank, child));
    }
    BOOL(1)
}

fn native_om(hwnd: HWND) -> Option<IDispatch> {
    let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: out-pointer is a local; on success it holds an AddRef'ed IDispatch that `from_raw` takes over.
    unsafe {
        AccessibleObjectFromWindow(hwnd, OBJID_NATIVEOM, &IDispatch::IID, &mut raw).ok()?;
        if raw.is_null() { None } else { Some(IDispatch::from_raw(raw)) }
    }
}

/// Running instance of `prog_id` (e.g. `Word.Application`), or a newly started one.
pub(crate) fn application(prog_id: &str) -> Result<Dispatch, OfficeError> {
    use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CLSIDFromProgID, CoCreateInstance};
    use windows::Win32::System::Ole::GetActiveObject;
    use windows_core::{HSTRING, IUnknown, PCWSTR};

    let name = HSTRING::from(prog_id);
    // SAFETY: `name` is a valid NUL-terminated wide string for the duration of the call.
    let clsid = unsafe { CLSIDFromProgID(PCWSTR(name.as_ptr())) }
        .map_err(|_| OfficeError::Unsupported(format!("{prog_id} is not installed")))?;
    let mut unk: Option<IUnknown> = None;
    // SAFETY: out-parameter is a local Option<IUnknown>; on success it owns one reference.
    if unsafe { GetActiveObject(&clsid, None, &mut unk) }.is_ok() {
        if let Some(d) = unk.and_then(|u| u.cast::<IDispatch>().ok()) {
            return Ok(Dispatch::new(d));
        }
    }
    // SAFETY: standard out-of-process activation of a registered local server.
    let d: IDispatch = unsafe { CoCreateInstance(&clsid, None, CLSCTX_LOCAL_SERVER) }
        .map_err(|e| OfficeError::Com(format!("cannot start {prog_id}: {e}")))?;
    Ok(Dispatch::new(d))
}

/// Returns the Office `Window` object (Word/Excel) or `DocumentWindow` (PowerPoint) of `top`.
///
/// Visio is a different story: its document windows never answer `OBJID_NATIVEOM`, so the only
/// documented way to get the `Window` of a given HWND is to walk `Application.Windows` and match
/// `Window.WindowHandle32`. A child window of the frame counts too, because the panel may be docked
/// to (or the window may consist of) a child pane whose handle is the one the caller has.
pub(crate) fn window_object(top: isize, app: AppKind) -> Result<Dispatch, OfficeError> {
    if app == AppKind::Visio {
        return visio_window(top);
    }
    let top = HWND(top as *mut core::ffi::c_void);
    let mut search = Search { wanted: candidate_classes(app), found: Vec::new() };
    // SAFETY: `collect` only dereferences lparam as the Search that lives on this stack frame during the call.
    unsafe {
        let _ = EnumChildWindows(Some(top), Some(collect), LPARAM(std::ptr::from_mut(&mut search) as isize));
    }
    search.found.sort_by_key(|(rank, _)| *rank);
    for (_, child) in search.found.iter().chain(std::iter::once(&(usize::MAX, top))) {
        if let Some(d) = native_om(*child) {
            return Ok(Dispatch::new(d));
        }
    }
    Err(OfficeError::NotAttachable)
}

/// The Visio `Window` whose `WindowHandle32` is `top` or lives inside it.
fn visio_window(top: isize) -> Result<Dispatch, OfficeError> {
    let application = application("Visio.Application")?;
    let windows = match application.obj("Windows") {
        Ok(w) => w,
        Err(e) => {
            tracing::debug!("Visio exposed no Windows collection: {e}");
            return Err(OfficeError::NotAttachable);
        }
    };
    let count = windows.int("Count").unwrap_or(0);
    for i in 1..=count {
        let Ok(window) = windows.call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))]).and_then(|o| o.object("Item")) else {
            continue;
        };
        // `WindowHandle32` is the HWND of the window Visio draws in; a stale window reports 0.
        let handle = match window.int("WindowHandle32") {
            Ok(h) if h != 0 => h as isize,
            _ => continue,
        };
        if handle == top || root_of(handle) == top {
            return Ok(window);
        }
    }
    Err(OfficeError::NotAttachable)
}

/// The root (top-level) window of `hwnd`, or `hwnd` itself when the query fails.
fn root_of(hwnd: isize) -> isize {
    let hwnd = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: GetAncestor only reads window state; a stale handle yields NULL and we keep `hwnd`.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let raw = root.0 as isize;
    if raw == 0 { hwnd.0 as isize } else { raw }
}
