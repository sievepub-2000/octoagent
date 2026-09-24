//! System backdrop blur (Windows DWM) via `window-vibrancy`.
//!
//! Glass themes get the requested effect (with a tint derived from the
//! palette + user opacity); solid themes clear every effect so the window is
//! fully opaque. Mica falls back to acrylic on Windows 10 where it is
//! unsupported.

use std::num::NonZeroIsize;

use anyhow::Result;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle,
    Win32WindowHandle, WindowHandle,
};
use slint::winit_030::WinitWindowAccessor;
use tracing::debug;

use crate::theme::{self, ThemeId};

/// Which system backdrop effect to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backdrop {
    Acrylic,
    Blur,
    Mica,
    None,
}

impl Backdrop {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "acrylic" => Some(Self::Acrylic),
            "blur" => Some(Self::Blur),
            "mica" => Some(Self::Mica),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acrylic => "acrylic",
            Self::Blur => "blur",
            Self::Mica => "mica",
            Self::None => "none",
        }
    }
}

/// A `HasWindowHandle` adapter over the raw HWND number of the panel window.
/// `window-vibrancy` only reads `hwnd` from the raw handle, so a minimal
/// adapter is enough and avoids depending on Slint's own handle plumbing.
struct HwndHandle(isize);

impl HasWindowHandle for HwndHandle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let hwnd = NonZeroIsize::new(self.0).ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::Win32(Win32WindowHandle::new(hwnd));
        // SAFETY: the HWND comes from the live winit window and stays valid
        // for the duration of the vibrancy call; `borrow_raw` documents that
        // the caller guarantees the handle's validity for the returned
        // (unconstrained) lifetime, which holds here because the vibrancy
        // functions dereference it synchronously.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for HwndHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // Not needed: window-vibrancy only uses the window handle on Windows.
        Err(HandleError::Unavailable)
    }
}

/// Current panel HWND as a raw number (None before the window is created).
fn hwnd_of(window: &slint::Window) -> Option<isize> {
    window
        .with_winit_window(|w| {
            use raw_window_handle::HasWindowHandle as _;
            match w.window_handle().ok().map(|h| h.as_raw()) {
                Some(RawWindowHandle::Win32(h)) => Some(h.hwnd.get()),
                _ => None,
            }
        })
        .flatten()
}

/// Remove every known vibrancy effect; failures are expected on platforms or
/// Windows versions that lack the API, so they are only logged at debug.
fn clear_all(hwnd: Option<isize>) {
    let Some(h) = hwnd else { return };
    for name in ["acrylic", "blur", "mica"] {
        let w = HwndHandle(h);
        let r = match name {
            "acrylic" => window_vibrancy::clear_acrylic(w),
            "blur" => window_vibrancy::clear_blur(w),
            _ => window_vibrancy::clear_mica(w),
        };
        if let Err(e) = r {
            debug!("clear {name} failed: {e}");
        }
    }
}

/// Apply one effect through the raw-HWND adapter.
fn apply_one(
    hwnd: isize,
    b: Backdrop,
    tint: (u8, u8, u8, u8),
    dark: bool,
) -> std::result::Result<(), window_vibrancy::Error> {
    let w = HwndHandle(hwnd);
    match b {
        Backdrop::Acrylic => window_vibrancy::apply_acrylic(w, Some(tint)),
        Backdrop::Blur => window_vibrancy::apply_blur(w, Some(tint)),
        Backdrop::Mica => window_vibrancy::apply_mica(w, Some(dark)),
        Backdrop::None => Ok(()),
    }
}

/// Apply the backdrop effect; returns the effect that actually took effect.
pub fn apply(window: &slint::Window, backdrop: Backdrop, theme: ThemeId) -> Result<Backdrop> {
    let hwnd = hwnd_of(window).ok_or_else(|| {
        anyhow::anyhow!("backdrop: window not created yet (no HWND); call after show()")
    })?;
    clear_all(Some(hwnd));

    if !theme.is_glass() || backdrop == Backdrop::None {
        // Solid themes (or explicit none): no system blur at all.
        return Ok(Backdrop::None);
    }

    let tint = theme::acrylic_tint(theme, crate::user_opacity());
    match backdrop {
        Backdrop::Acrylic => {
            apply_one(hwnd, Backdrop::Acrylic, tint, theme.is_dark())?;
            Ok(Backdrop::Acrylic)
        }
        Backdrop::Blur => {
            apply_one(hwnd, Backdrop::Blur, tint, theme.is_dark())?;
            Ok(Backdrop::Blur)
        }
        Backdrop::Mica => match apply_one(hwnd, Backdrop::Mica, tint, theme.is_dark()) {
            Ok(()) => Ok(Backdrop::Mica),
            Err(e) => {
                // Mica needs Windows 11; fall back to acrylic on Windows 10.
                tracing::warn!("mica unsupported ({e}), falling back to acrylic");
                apply_one(hwnd, Backdrop::Acrylic, tint, theme.is_dark())?;
                Ok(Backdrop::Acrylic)
            }
        },
        Backdrop::None => Ok(Backdrop::None),
    }
}
