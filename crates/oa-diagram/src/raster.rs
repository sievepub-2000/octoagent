//! SVG → PNG with resvg (the same renderer Slint uses).

use std::sync::{Arc, OnceLock};

use resvg::{tiny_skia, usvg};

use crate::DiagramError;

/// System fonts, loaded once per process (tens of milliseconds).
fn fonts() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            Arc::new(db)
        })
        .clone()
}

fn tree(svg: &str) -> Result<usvg::Tree, DiagramError> {
    let options = usvg::Options {
        fontdb: fonts(),
        ..usvg::Options::default()
    };
    usvg::Tree::from_str(svg, &options).map_err(|e| DiagramError::Render(e.to_string()))
}

/// Canvas size in CSS pixels.
pub(crate) fn size(svg: &str) -> Result<(u32, u32), DiagramError> {
    let size = tree(svg)?.size().to_int_size();
    Ok((size.width(), size.height()))
}

/// PNG bytes and pixel size at `scale` (2.0 = sharp on high-DPI screens and in print).
pub(crate) fn png(svg: &str, scale: f32) -> Result<(Vec<u8>, u32, u32), DiagramError> {
    let tree = tree(svg)?;
    let size = tree
        .size()
        .to_int_size()
        .scale_by(scale)
        .ok_or_else(|| DiagramError::Render(format!("invalid scale {scale}")))?;
    let mut pixmap = tiny_skia::Pixmap::new(size.width(), size.height()).ok_or_else(|| {
        DiagramError::Render(format!("canvas {}x{} is too large", size.width(), size.height()))
    })?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let bytes = pixmap
        .encode_png()
        .map_err(|e| DiagramError::Render(e.to_string()))?;
    Ok((bytes, size.width(), size.height()))
}

/// A picture for a canvas: `svg` on white, scaled down to fit `max_w`×`max_h` (never up).
/// Returns opaque RGBA, its PNG and the pixel size.
pub(crate) fn picture(
    svg: &str,
    max_w: u32,
    max_h: u32,
) -> Result<(Vec<u8>, Vec<u8>, u32, u32), DiagramError> {
    let tree = tree(svg)?;
    let size = tree.size();
    let (w, h) = (size.width().max(1.0), size.height().max(1.0));
    let scale = (max_w as f32 / w).min(max_h as f32 / h).min(1.0);
    let (pw, ph) = (
        ((w * scale).round() as u32).max(1),
        ((h * scale).round() as u32).max(1),
    );
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph)
        .ok_or_else(|| DiagramError::Render(format!("canvas {pw}x{ph} is too large")))?;
    // Opaque, so the premultiplied pixels are the plain ones.
    pixmap.fill(tiny_skia::Color::WHITE);
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let png = pixmap
        .encode_png()
        .map_err(|e| DiagramError::Render(e.to_string()))?;
    Ok((pixmap.take(), png, pw, ph))
}
