//! Windows implementation of the platform traits (§5.3).
//!
//! This crate is the only place in the workspace that talks to Win32 directly, so `unsafe` is
//! allowed here; every block documents why it is sound. Handles come from the OS and are checked
//! with `IsWindow` before use, and every buffer passed to an API is owned by the caller.
#![allow(unsafe_code)]

#[cfg(windows)]
pub mod autostart;
#[cfg(windows)]
pub mod backdrop;
pub mod classify;
#[cfg(windows)]
pub mod dialogs;
#[cfg(windows)]
pub mod frame;
pub mod identity;
#[cfg(windows)]
pub mod input;
#[cfg(windows)]
/// Reading document text out of windows that have no object model (UI Automation).
pub mod reader;
#[cfg(windows)]
pub mod stubs;
#[cfg(windows)]
pub mod windows_sys;

#[cfg(windows)]
pub use autostart::WinAutostart;
#[cfg(windows)]
pub use backdrop::WinBackdrop;
pub use classify::{classify_app, is_dockable};
#[cfg(windows)]
pub use frame::{install_frameless, remove_frameless, set_caption_band, set_locked_edges, set_min_size};
pub use identity::WinIdentity;
#[cfg(windows)]
pub use input::WinInput;
#[cfg(windows)]
pub use reader::WinReader;
#[cfg(windows)]
pub use stubs::{WinCapture, WinOcr};
#[cfg(windows)]
pub use windows_sys::{WinWindows, window_at};

/// Assemble every Windows implementation into the injectable [oa_platform::Platform].
#[cfg(windows)]
pub fn platform() -> oa_platform::Platform {
    use std::sync::Arc;
    oa_platform::Platform {
        windows: Arc::new(WinWindows),
        input: Arc::new(WinInput),
        reader: Arc::new(WinReader),
        ocr: Arc::new(WinOcr),
        capture: Arc::new(WinCapture),
        autostart: Arc::new(WinAutostart),
    }
}

/// The backdrop implementation is handed out separately: it is used by the UI thread only.
#[cfg(windows)]
pub fn backdrop() -> WinBackdrop {
    WinBackdrop
}
