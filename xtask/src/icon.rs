//! `cargo xtask icon`: the program icon, rendered from the brand SVG.
//!
//! `assets/brand/octoagent.svg` is drawn at the sizes Windows asks for (title bars, the taskbar,
//! Explorer's views) and written as `assets/brand/octoagent.ico` with PNG-compressed entries
//! (supported by every Windows since Vista). The `.ico` is committed; build scripts only embed it.

use std::path::Path;

use resvg::{tiny_skia, usvg};

/// Sizes in an icon Windows picks from; 256 is Explorer's largest view.
const SIZES: &[u32] = &[16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

pub(crate) fn generate(root: &Path) -> Result<(), String> {
    let brand = root.join("assets").join("brand");
    let svg =
        std::fs::read(brand.join("octoagent.svg")).map_err(|e| format!("reading the brand SVG: {e}"))?;
    let tree = usvg::Tree::from_data(&svg, &usvg::Options::default()).map_err(|e| e.to_string())?;
    let mut images = Vec::new();
    for &size in SIZES {
        images.push((size, render(&tree, size)?));
    }
    let ico = ico_file(&images);
    let out = brand.join("octoagent.ico");
    std::fs::write(&out, &ico).map_err(|e| format!("writing {}: {e}", out.display()))?;
    println!(
        "{} ({} sizes, {} KB)",
        out.display(),
        SIZES.len(),
        ico.len() / 1024
    );
    Ok(())
}

/// The SVG scaled to a `size`×`size` PNG.
fn render(tree: &usvg::Tree, size: u32) -> Result<Vec<u8>, String> {
    let mut pixmap = tiny_skia::Pixmap::new(size, size).ok_or("empty canvas")?;
    let source = tree.size();
    #[allow(clippy::cast_precision_loss)] // icon sizes are tiny
    let scale = size as f32 / source.width().max(source.height());
    resvg::render(
        tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().map_err(|e| e.to_string())
}

/// An `.ico` container: `ICONDIR`, one `ICONDIRENTRY` per image, then the PNG data.
fn ico_file(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let count = u16::try_from(images.len()).unwrap_or(u16::MAX);
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&count.to_le_bytes());
    let mut offset = 6 + 16 * u32::from(count);
    for (size, png) in images {
        let side = if *size >= 256 {
            0
        } else {
            u8::try_from(*size).unwrap_or(0)
        }; // 0 means 256
        out.extend_from_slice(&[side, side, 0, 0]); // width, height, palette, reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // colour planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        let len = u32::try_from(png.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += len;
    }
    for (_, png) in images {
        out.extend_from_slice(png);
    }
    out
}
