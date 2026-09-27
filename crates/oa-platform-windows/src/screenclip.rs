//! A screen region chosen by the user with Windows' own snipping (`ms-screenclip:`): the picture
//! lands on the clipboard, which is watched until it changes. No capture code of our own and no
//! extra program.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_DIB;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::w;

/// Opens the snipping overlay and waits (up to `timeout`) for the user's selection; returns it as
/// (width, height, RGBA). `Ok(None)` when the user cancelled or nothing arrived in time.
pub fn capture_region(timeout: Duration) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
    // SAFETY: reads a counter.
    let before = unsafe { GetClipboardSequenceNumber() };
    // SAFETY: opens a URI with the shell; all strings are static and NUL-terminated.
    let started = unsafe { ShellExecuteW(None, w!("open"), w!("ms-screenclip:"), None, None, SW_SHOWNORMAL) };
    if started.0 as isize <= 32 {
        return Err("Windows' screen snipping is not available on this computer".into());
    }
    let since = Instant::now();
    while since.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(200));
        // SAFETY: reads a counter.
        if unsafe { GetClipboardSequenceNumber() } == before {
            continue;
        }
        // SAFETY: checks a clipboard format.
        if unsafe { IsClipboardFormatAvailable(u32::from(CF_DIB.0)) }.is_err() {
            continue;
        }
        return read_dib().map(Some);
    }
    Ok(None)
}

/// The clipboard's `CF_DIB` as RGBA.
fn read_dib() -> Result<(u32, u32, Vec<u8>), String> {
    // SAFETY: opens the clipboard for this thread; closed below on every path.
    unsafe { OpenClipboard(None) }.map_err(|e| format!("clipboard: {e}"))?;
    let result = (|| {
        // SAFETY: the clipboard is open; the handle stays owned by the clipboard.
        let handle =
            unsafe { GetClipboardData(u32::from(CF_DIB.0)) }.map_err(|e| format!("clipboard: {e}"))?;
        let global = HGLOBAL(handle.0);
        // SAFETY: locks the clipboard's global memory for reading; unlocked right after the copy.
        let ptr = unsafe { GlobalLock(global) };
        if ptr.is_null() {
            return Err("the clipboard picture could not be read".to_owned());
        }
        // SAFETY: `ptr` points at the locked block of `GlobalSize` bytes.
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), GlobalSize(global)) }.to_vec();
        // SAFETY: pairs the GlobalLock above.
        let _ = unsafe { GlobalUnlock(global) };
        crate::dib::dib_to_rgba(&bytes)
            .ok_or_else(|| "the clipboard picture has an unusual format".to_owned())
    })();
    // SAFETY: pairs the OpenClipboard above.
    let _ = unsafe { CloseClipboard() };
    result
}
