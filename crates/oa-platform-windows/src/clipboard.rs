//! Putting text on the clipboard (`CF_UNICODETEXT`): the conversation's copy buttons.

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;

/// Replace the clipboard's content with `text`.
pub fn set_text(text: &str) -> Result<(), String> {
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    // SAFETY: opens the clipboard for this thread; closed below on every path.
    unsafe { OpenClipboard(None) }.map_err(|e| format!("clipboard: {e}"))?;
    let result = (|| {
        // SAFETY: the clipboard is open.
        unsafe { EmptyClipboard() }.map_err(|e| format!("clipboard: {e}"))?;
        // SAFETY: a movable block of the text's size; filled below, then handed to the clipboard.
        let global: HGLOBAL =
            unsafe { GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) }.map_err(|e| format!("clipboard: {e}"))?;
        // SAFETY: locks the block just allocated.
        let ptr = unsafe { GlobalLock(global) };
        if ptr.is_null() {
            // SAFETY: the block is still ours.
            let _ = unsafe { GlobalFree(Some(global)) };
            return Err("clipboard: the memory could not be locked".to_owned());
        }
        // SAFETY: `ptr` points at `wide.len()` u16s of the locked block.
        unsafe { std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len()) };
        // SAFETY: pairs the GlobalLock above.
        let _ = unsafe { GlobalUnlock(global) };
        // SAFETY: the clipboard takes the block on success.
        if let Err(e) = unsafe { SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(global.0))) } {
            // SAFETY: on failure the block is still ours.
            let _ = unsafe { GlobalFree(Some(global)) };
            return Err(format!("clipboard: {e}"));
        }
        Ok(())
    })();
    // SAFETY: pairs the OpenClipboard above.
    let _ = unsafe { CloseClipboard() };
    result
}
