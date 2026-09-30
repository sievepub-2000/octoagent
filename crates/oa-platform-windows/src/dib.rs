//! A clipboard DIB (`CF_DIB`: BITMAPINFOHEADER, optional masks / palette, pixels) as top-down
//! RGBA. Pure, so it is tested on every platform.

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn i32_at(b: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// (width, height, RGBA) of an uncompressed 24- or 32-bit DIB (`BI_RGB`, or `BI_BITFIELDS` with
/// the usual masks); `None` for anything else.
#[must_use]
pub(crate) fn dib_to_rgba(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let header = u32_at(dib, 0)? as usize;
    let width = i32_at(dib, 4)?;
    let height = i32_at(dib, 8)?;
    let bits = u16_at(dib, 14)?;
    let compression = u32_at(dib, 16)?;
    let colors_used = u32_at(dib, 32).unwrap_or(0) as usize;
    if width <= 0 || height == 0 || !(bits == 24 || bits == 32) {
        return None;
    }
    // BI_RGB = 0, BI_BITFIELDS = 3 (three DWORD masks follow a 40-byte header).
    let masks = match compression {
        0 => 0,
        3 if header == 40 => 12,
        3 => 0,
        _ => return None,
    };
    // The header comes from the clipboard, i.e. from any program: sizes are checked, not trusted.
    let offset = header.checked_add(masks)?.checked_add(colors_used.checked_mul(4)?)?;
    let (w, h) = (width as usize, height.unsigned_abs() as usize);
    let stride = w.checked_mul(bits as usize / 8)?.div_ceil(4).checked_mul(4)?;
    let end = offset.checked_add(stride.checked_mul(h)?)?;
    let pixels = dib.get(offset..end)?;
    let mut out = vec![0u8; w.checked_mul(h)?.checked_mul(4)?];
    for y in 0..h {
        // Positive height: the rows are stored bottom-up.
        let src_row = if height > 0 { h - 1 - y } else { y };
        let row = &pixels[src_row * stride..src_row * stride + stride];
        for x in 0..w {
            let px = &row[x * (bits as usize / 8)..];
            let o = (y * w + x) * 4;
            out[o] = px[2];
            out[o + 1] = px[1];
            out[o + 2] = px[0];
            out[o + 3] = 255;
        }
    }
    Some((w as u32, h as u32, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dib(width: i32, height: i32, bits: u16, rows: &[&[u8]]) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&40u32.to_le_bytes());
        d.extend_from_slice(&width.to_le_bytes());
        d.extend_from_slice(&height.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&bits.to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
        d.extend_from_slice(&[0u8; 20]);
        for r in rows {
            d.extend_from_slice(r);
        }
        d
    }

    #[test]
    fn bottom_up_24_bit_rows_are_flipped_and_padded_rows_skipped() {
        // 1×2, 24-bit: each row is 3 bytes + 1 byte padding. Stored bottom row first.
        let d = dib(1, 2, 24, &[&[0, 0, 255, 0], &[255, 0, 0, 0]]);
        let (w, h, rgba) = dib_to_rgba(&d).unwrap();
        assert_eq!((w, h), (1, 2));
        assert_eq!(&rgba[..4], &[0, 0, 255, 255], "top row: blue");
        assert_eq!(&rgba[4..], &[255, 0, 0, 255], "bottom row: red");
    }

    #[test]
    fn top_down_32_bit_and_unsupported_formats() {
        let d = dib(2, -1, 32, &[&[1, 2, 3, 0, 4, 5, 6, 0]]);
        let (_, _, rgba) = dib_to_rgba(&d).unwrap();
        assert_eq!(rgba, vec![3, 2, 1, 255, 6, 5, 4, 255]);
        assert!(
            dib_to_rgba(&dib(1, 1, 8, &[&[0, 0, 0, 0]])).is_none(),
            "palette images are not read"
        );
        assert!(dib_to_rgba(&[1, 2, 3]).is_none());
        let huge = dib(i32::MAX, i32::MAX, 32, &[&[0, 0, 0, 0]]);
        assert!(dib_to_rgba(&huge).is_none(), "a lying header must not overflow or allocate");
    }
}
