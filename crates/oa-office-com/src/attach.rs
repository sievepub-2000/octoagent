//! Window → document object (§8.3, method 1): find the document child window under the Office
//! frame and ask it for its native object model with `AccessibleObjectFromWindow(OBJID_NATIVEOM)`.
//! This maps a specific window to its own document even with several Office instances running.

use oa_core::AppKind;
use oa_office::OfficeError;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Com::IDispatch;
use windows::Win32::UI::Accessibility::AccessibleObjectFromWindow;
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetClassNameW};
use windows_core::{BOOL, Interface};

use crate::dispatch::Dispatch;

/// OBJID_NATIVEOM
const OBJID_NATIVEOM: u32 = 0xFFFF_FFF0;

/// Document-pane window classes per application, most specific first.
/// WPS entries are best guesses; the generic fallback below covers the rest (verified in M3 testing).
pub(crate) fn candidate_classes(app: AppKind) -> &'static [&'static str] {
    match app {
        AppKind::Word | AppKind::WpsWriter => &["_WwG", "_WwB", "OpusApp"],
        AppKind::Excel | AppKind::WpsSheets => &["EXCEL7", "XLDESK", "EXCEL<"],
        AppKind::PowerPoint | AppKind::WpsPresentation => &["mdiClass", "paneClassDC", "PPTFrameClass"],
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
        if raw.is_null() {
            None
        } else {
            Some(IDispatch::from_raw(raw))
        }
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
    let mut attempt = 0;
    loop {
        attempt += 1;
        // SAFETY: standard out-of-process activation of a registered local server.
        match unsafe { CoCreateInstance::<_, IDispatch>(&clsid, None, CLSCTX_LOCAL_SERVER) } {
            Ok(d) => return Ok(Dispatch::new(d)),
            Err(e) if attempt < START_ATTEMPTS && slow_start(e.code().0) => {
                tracing::info!(prog_id, attempt, error = %e, "Office is slow to start; retrying");
                crate::sta::pumped_sleep(START_RETRY_MS);
                // It may have come up meanwhile: attach to it rather than starting another.
                let mut unk: Option<IUnknown> = None;
                // SAFETY: as above.
                if unsafe { GetActiveObject(&clsid, None, &mut unk) }.is_ok() {
                    if let Some(d) = unk.and_then(|u| u.cast::<IDispatch>().ok()) {
                        return Ok(Dispatch::new(d));
                    }
                }
            }
            Err(e) => return Err(OfficeError::Com(format!("cannot start {prog_id}: {e}"))),
        }
    }
}

/// Attempts to start an Office server before giving up.
const START_ATTEMPTS: u32 = 3;
/// Pause between attempts, in ms.
const START_RETRY_MS: u64 = 2_000;

/// Start failures that mean "not yet", not "never": `CO_E_SERVER_EXEC_FAILURE` (0x80080005, the
/// server took too long to register — measured 2026-09-26 on a cold Excel start from the tile)
/// and `RPC_E_SERVERCALL_RETRYLATER` (0x8001010A).
fn slow_start(hresult: i32) -> bool {
    #[allow(clippy::cast_possible_wrap)] // HRESULT bit patterns
    let codes = [0x8008_0005_u32 as i32, 0x8001_010A_u32 as i32];
    codes.contains(&hresult)
}

/// A brand-new out-of-process instance of `prog_id`, never the running one (§11.3).
///
/// `CoCreateInstance` with `CLSCTX_LOCAL_SERVER` and no outer unknown starts a fresh local-server
/// process (Word/Excel run one process per automation server; PowerPoint is single-instance, so
/// there the caller must additionally keep everything windowless). Unlike [`application`] this
/// never calls `GetActiveObject`, which is what keeps a background workflow away from the
/// documents the user has open.
pub(crate) fn new_instance(prog_id: &str) -> Result<Dispatch, OfficeError> {
    use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CLSIDFromProgID, CoCreateInstance};
    use windows_core::{HSTRING, PCWSTR};

    let name = HSTRING::from(prog_id);
    // SAFETY: `name` is a valid NUL-terminated wide string for the duration of the call.
    let clsid = unsafe { CLSIDFromProgID(PCWSTR(name.as_ptr())) }
        .map_err(|_| OfficeError::Unsupported(format!("{prog_id} is not installed")))?;
    let mut attempt = 0;
    loop {
        attempt += 1;
        // SAFETY: standard out-of-process activation of a registered local server; the returned
        // IDispatch owns one reference which `Dispatch` takes over.
        match unsafe { CoCreateInstance::<_, IDispatch>(&clsid, None, CLSCTX_LOCAL_SERVER) } {
            Ok(d) => return Ok(Dispatch::new(d)),
            Err(e) if attempt < START_ATTEMPTS && slow_start(e.code().0) => {
                tracing::info!(prog_id, attempt, error = %e, "hidden Office instance is slow to start; retrying");
                crate::sta::pumped_sleep(START_RETRY_MS);
            }
            Err(e) => return Err(OfficeError::Com(format!("cannot start {prog_id}: {e}"))),
        }
    }
}

/// Returns the Office `Window` object (Word/Excel) or `DocumentWindow` (PowerPoint) of `top`.
pub(crate) fn window_object(top: isize, app: AppKind) -> Result<Dispatch, OfficeError> {
    let top = HWND(top as *mut core::ffi::c_void);
    let mut search = Search {
        wanted: candidate_classes(app),
        found: Vec::new(),
    };
    // SAFETY: `collect` only dereferences lparam as the Search that lives on this stack frame during the call.
    unsafe {
        let _ = EnumChildWindows(
            Some(top),
            Some(collect),
            LPARAM(std::ptr::from_mut(&mut search) as isize),
        );
    }
    search.found.sort_by_key(|(rank, _)| *rank);
    for (_, child) in search.found.iter().chain(std::iter::once(&(usize::MAX, top))) {
        if let Some(d) = native_om(*child) {
            return Ok(Dispatch::new(d));
        }
    }
    Err(OfficeError::NotAttachable)
}

#[cfg(test)]
mod start_tests {
    use super::slow_start;

    #[test]
    fn only_not_yet_failures_are_retried() {
        #[allow(clippy::cast_possible_wrap)]
        let (exec_failure, retry_later, class_not_reg) = (
            0x8008_0005_u32 as i32,
            0x8001_010A_u32 as i32,
            0x8004_0154_u32 as i32,
        );
        assert!(slow_start(exec_failure));
        assert!(slow_start(retry_later));
        assert!(
            !slow_start(class_not_reg),
            "an Office that is not installed is not retried"
        );
    }
}
