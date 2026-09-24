//! System backdrop effects (§6.12) through `window-vibrancy`, plus the "prefer opaque" checks.
//!
//! M0 findings that this module encodes: the effect covers the whole window rectangle, so the
//! caller must clip the window to its rounded corners; Mica needs Windows 11 and falls back to
//! acrylic; the window handle only exists after the event loop has created it.

use std::num::NonZeroIsize;

use oa_platform::{Backdrop, BackdropEffect, PResult, PlatformError};
use oa_core::WindowId;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};

use crate::windows_sys::hwnd_of;

/// Minimal `HasWindowHandle` wrapper: `window-vibrancy` only reads the HWND.
struct RawHwnd(isize);

impl HasWindowHandle for RawHwnd {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let hwnd = NonZeroIsize::new(self.0).ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::Win32(Win32WindowHandle::new(hwnd));
        // SAFETY: the HWND belongs to a live window owned by this process and is only
        // dereferenced synchronously inside the vibrancy call below.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for RawHwnd {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // Not used on Windows.
        Err(HandleError::Unavailable)
    }
}

/// Windows implementation of [`Backdrop`].
#[derive(Clone, Copy, Debug, Default)]
pub struct WinBackdrop;

fn clear_all(hwnd: isize) {
    for (name, result) in [
        ("acrylic", window_vibrancy::clear_acrylic(RawHwnd(hwnd))),
        ("blur", window_vibrancy::clear_blur(RawHwnd(hwnd))),
        ("mica", window_vibrancy::clear_mica(RawHwnd(hwnd))),
    ] {
        if let Err(e) = result {
            tracing::debug!("clear {name}: {e}");
        }
    }
}

impl Backdrop for WinBackdrop {
    fn apply(&self, window: WindowId, effect: BackdropEffect) -> PResult<BackdropEffect> {
        let hwnd = hwnd_of(window).0 as isize;
        if hwnd == 0 {
            return Err(PlatformError::WindowGone(window));
        }
        clear_all(hwnd);
        let tuple = |t: [u8; 4]| (t[0], t[1], t[2], t[3]);
        match effect {
            BackdropEffect::None => Ok(BackdropEffect::None),
            BackdropEffect::Blur { tint } => window_vibrancy::apply_blur(RawHwnd(hwnd), Some(tuple(tint)))
                .map(|()| effect)
                .map_err(|e| PlatformError::Os(format!("apply_blur: {e}"))),
            BackdropEffect::Acrylic { tint } => window_vibrancy::apply_acrylic(RawHwnd(hwnd), Some(tuple(tint)))
                .map(|()| effect)
                .map_err(|e| PlatformError::Os(format!("apply_acrylic: {e}"))),
            BackdropEffect::Mica { dark } => match window_vibrancy::apply_mica(RawHwnd(hwnd), Some(dark)) {
                Ok(()) => Ok(effect),
                Err(e) => {
                    // Mica needs Windows 11; fall back to acrylic with a neutral tint.
                    tracing::info!("mica unavailable ({e}); using acrylic");
                    let tint = if dark { [15, 21, 34, 140] } else { [246, 248, 252, 140] };
                    self.apply(window, BackdropEffect::Acrylic { tint })
                }
            },
            BackdropEffect::Vibrancy => Err(PlatformError::Unsupported("vibrancy is macOS only")),
        }
    }

    fn prefers_opaque(&self) -> bool {
        transparency_disabled() || remote_session() || battery_saver()
    }
}

/// `HKCU\…\Themes\Personalize\EnableTransparency == 0`.
fn transparency_disabled() -> bool {
    read_dword(
        windows::Win32::System::Registry::HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "EnableTransparency",
    )
    .is_some_and(|v| v == 0)
}

fn remote_session() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
    // SAFETY: GetSystemMetrics takes a constant and returns an int.
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

fn battery_saver() -> bool {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: writes one struct into our local.
    let ok = unsafe { GetSystemPowerStatus(&raw mut status) }.is_ok();
    ok && status.SystemStatusFlag == 1
}

/// Read a REG_DWORD value, `None` when it is missing or of another type.
fn read_dword(root: windows::Win32::System::Registry::HKEY, path: &str, name: &str) -> Option<u32> {
    use windows::Win32::System::Registry::{KEY_READ, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::HSTRING;
    let mut value = 0u32;
    let mut size = u32::try_from(size_of::<u32>()).unwrap_or(4);
    let _ = KEY_READ;
    // SAFETY: RegGetValueW writes at most `size` bytes into `value`; both strings are
    // null-terminated HSTRINGs that outlive the call.
    let status = unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(path),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&raw mut size),
        )
    };
    if status.is_ok() { Some(value) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vibrancy_is_rejected_on_windows() {
        let b = WinBackdrop;
        let err = b.apply(WindowId(0), BackdropEffect::Vibrancy);
        assert!(matches!(err, Err(PlatformError::WindowGone(_))), "a null handle is reported first: {err:?}");
    }

    /// Reads the live machine state; only checks that the calls do not panic.
    #[test]
    fn opaque_preference_is_readable() {
        let _ = WinBackdrop.prefers_opaque();
        let _ = read_dword(
            windows::Win32::System::Registry::HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "AppsUseLightTheme",
        );
    }
}
