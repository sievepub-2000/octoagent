//! Putting text (`CF_UNICODETEXT`: the conversation's copy buttons) or a picture (`CF_DIB`:
//! `paint.draw`) on the clipboard.

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};

/// Replace the clipboard's content with `text`.
pub fn set_text(text: &str) -> Result<(), String> {
    let wide: Vec<u8> = text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    put(u32::from(CF_UNICODETEXT.0), &wide)
}

/// Replace the clipboard's content with a picture: opaque RGBA, `width`×`height`, top row first.
pub fn set_image(rgba: &[u8], width: u32, height: u32) -> Result<(), String> {
    let dib = dib_of(rgba, width, height).ok_or("clipboard: the picture's size does not match its pixels")?;
    put(u32::from(CF_DIB.0), &dib)
}

/// A 24-bit bottom-up `CF_DIB` (BITMAPINFOHEADER + BGR rows padded to 4 bytes), which every
/// program that pastes pictures reads.
pub(crate) fn dib_of(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || rgba.len() != w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }
    let stride = (w * 3 + 3) & !3;
    let image = stride.checked_mul(h)?;
    let mut out = Vec::with_capacity(40 + image);
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&i32::try_from(width).ok()?.to_le_bytes());
    out.extend_from_slice(&i32::try_from(height).ok()?.to_le_bytes()); // positive: bottom-up
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&24u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&u32::try_from(image).ok()?.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 dpi
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for row in rgba.chunks_exact(w * 4).rev() {
        for px in row.chunks_exact(4) {
            out.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        out.resize(out.len() + (stride - w * 3), 0);
    }
    Some(out)
}

/// Replace the clipboard's content with `bytes` in `format`.
fn put(format: u32, bytes: &[u8]) -> Result<(), String> {
    // SAFETY: opens the clipboard for this thread; closed below on every path.
    unsafe { OpenClipboard(None) }.map_err(|e| format!("clipboard: {e}"))?;
    let result = (|| {
        // SAFETY: the clipboard is open.
        unsafe { EmptyClipboard() }.map_err(|e| format!("clipboard: {e}"))?;
        // SAFETY: a movable block of the content's size; filled below, then handed to the clipboard.
        let global: HGLOBAL =
            unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.map_err(|e| format!("clipboard: {e}"))?;
        // SAFETY: locks the block just allocated.
        let ptr = unsafe { GlobalLock(global) };
        if ptr.is_null() {
            // SAFETY: the block is still ours.
            let _ = unsafe { GlobalFree(Some(global)) };
            return Err("clipboard: the memory could not be locked".to_owned());
        }
        // SAFETY: `ptr` points at `bytes.len()` bytes of the locked block.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len()) };
        // SAFETY: pairs the GlobalLock above.
        let _ = unsafe { GlobalUnlock(global) };
        // SAFETY: the clipboard takes the block on success.
        if let Err(e) = unsafe { SetClipboardData(format, Some(HANDLE(global.0))) } {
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

#[cfg(test)]
mod tests {
    #[test]
    fn a_picture_becomes_a_bottom_up_24_bit_dib() {
        // 2×2: red, green / blue, white (top row first).
        let rgba = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];
        let dib = super::dib_of(&rgba, 2, 2).unwrap();
        assert_eq!(dib.len(), 40 + 2 * 8, "rows of 6 bytes padded to 8");
        assert_eq!(&dib[14..16], &24u16.to_le_bytes());
        // The bottom row comes first, in BGR.
        assert_eq!(&dib[40..46], &[255, 0, 0, 255, 255, 255]);
        assert_eq!(&dib[48..54], &[0, 0, 255, 0, 255, 0]);
        assert!(super::dib_of(&rgba, 3, 2).is_none());
    }
}
