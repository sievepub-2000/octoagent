//! Capabilities that are not needed before M6 (§21.1): they report `Unsupported` so the rest of
//! the platform can be assembled today, and each is replaced by a real implementation later.
//! `ScreenCapture` → GDI BitBlt (OCR is implemented in `ocr.rs`). (`AccessibilityReader` has moved to
//! `reader.rs` — it is implemented.)

use oa_core::{PhysRect, WindowId};
use oa_platform::{PResult, PlatformError, ScreenCapture};

/// Screen capture (M6).
#[derive(Clone, Copy, Debug, Default)]
pub struct WinCapture;

impl ScreenCapture for WinCapture {
    fn capture(&self, _rect: PhysRect) -> PResult<(u32, u32, Vec<u8>)> {
        Err(PlatformError::Unsupported(
            "screen capture arrives with the OCR milestone",
        ))
    }

    fn capture_window(&self, _id: WindowId) -> PResult<(u32, u32, Vec<u8>)> {
        Err(PlatformError::Unsupported(
            "screen capture arrives with the OCR milestone",
        ))
    }
}
