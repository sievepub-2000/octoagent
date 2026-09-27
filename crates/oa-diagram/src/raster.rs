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
