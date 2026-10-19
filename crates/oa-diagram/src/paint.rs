//! `paint.draw`: the model draws a picture as SVG and it lands on the canvas of the Paint window
//! the panel is docked to (0.1.25: "画一只猫" with Paint docked was drawn with PowerPoint shapes).

use std::{future::Future, path::PathBuf, pin::Pin};

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use serde::Deserialize;

use crate::raster;

/// Largest picture pasted, in pixels: smaller than Paint's default canvas, so Paint never asks
/// whether to enlarge it.
const MAX_W: u32 = 800;
const MAX_H: u32 = 600;

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DrawArgs {
    /// The whole picture as one SVG document (`<svg xmlns="http://www.w3.org/2000/svg"
    /// width=".." height="..">…</svg>`), at most 800×600.
    pub(crate) svg: String,
    /// File name for the PNG copy, without extension (default "picture").
    #[serde(default)]
    pub(crate) name: Option<String>,
}

/// `paint.draw`. Pictures are kept as PNG files in `.0` as well.
pub struct PaintDraw(pub PathBuf);

impl Tool for PaintDraw {
    fn name(&self) -> &'static str {
        "paint.draw"
    }

    fn description(&self) -> &'static str {
        "Draw a picture on the canvas of Paint, docked beside the panel: write it as one SVG \
         (shapes and paths with fills and strokes, a white background, at most 800×600). It is \
         pasted onto the canvas as a selection the user can move, and saved as a PNG too (its path \
         is returned). Example: {\"svg\":\"<svg xmlns='http://www.w3.org/2000/svg' width='400' \
         height='300'><rect width='400' height='300' fill='white'/><circle cx='200' cy='160' r='80' \
         fill='orange'/></svg>\",\"name\":\"cat\"}"
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(DrawArgs)).unwrap_or_default()
    }

    fn apps(&self) -> AppMask {
        AppMask::OTHER
    }

    /// Adds to the picture the user watches; Paint's own undo takes it back.
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::EditDoc
    }

    fn title(&self, _args: &serde_json::Value) -> String {
        oa_i18n::t("Drawing in Paint")
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args: DrawArgs = serde_json::from_value(args).map_err(|e| {
                ToolError::InvalidArgs(format!("{e}. Check field names and values against the schema."))
            })?;
            let dir = self.0.clone();
            let services = ctx.services.clone();
            let (path, pasted, w, h) = tokio::task::spawn_blocking(move || {
                let (rgba, png, w, h) = raster::picture(&args.svg, MAX_W, MAX_H).map_err(|e| {
                    ToolError::InvalidArgs(format!("{e}; fix the SVG and call paint.draw again"))
                })?;
                let path = save(&dir, args.name.as_deref(), &png)?;
                let pasted = services.paste_picture(&rgba, w, h);
                Ok::<_, ToolError>((path, pasted, w, h))
            })
            .await
            .map_err(|e| ToolError::Fatal(format!("the drawing stopped: {e}")))??;
            let shown = path.display().to_string();
            match pasted {
                Ok(window) => Ok(ToolOutput {
                    content: serde_json::json!({
                        "pasted_into": window,
                        "width": w,
                        "height": h,
                        "png": shown,
                        "note": "the picture is on the canvas as a selection at the top left; the user can move it",
                    })
                    .to_string(),
                    summary: oa_i18n::tf("Drew a {}×{} picture in Paint", &[&w.to_string(), &h.to_string()]),
                    undo: None,
                    snapshot: None,
                }),
                // The PNG is there: the model can say so and offer to open it in Paint.
                Err(why) => Err(ToolError::InvalidArgs(format!(
                    "the picture could not be put on Paint's canvas ({why}); it was saved as {shown}. \
                     Tell the user in one sentence and offer to open that file in Paint (file.show); \
                     do not draw it in another program"
                ))),
            }
        })
    }
}

/// Writes `png` under `dir` as a new file.
fn save(dir: &std::path::Path, name: Option<&str>, png: &[u8]) -> Result<PathBuf, ToolError> {
    std::fs::create_dir_all(dir).map_err(|e| ToolError::Retryable(format!("{}: {e}", dir.display())))?;
    let stem = crate::file_stem(name.unwrap_or("picture"));
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let path = dir.join(format!("{stem}-{}.png", &unique[..8]));
    std::fs::write(&path, png).map_err(|e| ToolError::Retryable(format!("{}: {e}", path.display())))?;
    tracing::info!(path = %path.display(), "paint picture saved");
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_svg_picture_fits_the_canvas_on_white() {
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='1600' height='600'>\
                   <circle cx='800' cy='300' r='200' fill='#f80'/></svg>";
        let (rgba, png, w, h) = raster::picture(svg, MAX_W, MAX_H).unwrap();
        assert_eq!((w, h), (800, 300), "scaled down to the width");
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        assert_eq!(&rgba[..4], &[255, 255, 255, 255], "a white, opaque corner");
        assert!(png.starts_with(b"\x89PNG"));
        let small = "<svg xmlns='http://www.w3.org/2000/svg' width='200' height='100'/>";
        assert_eq!(
            raster::picture(small, MAX_W, MAX_H).unwrap().2,
            200,
            "never enlarged"
        );
        assert!(raster::picture("<not svg", MAX_W, MAX_H).is_err());
    }

    #[test]
    fn the_png_copy_is_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let a = save(dir.path(), Some("猫"), b"x").unwrap();
        let b = save(dir.path(), Some("猫"), b"x").unwrap();
        assert_ne!(a, b);
        assert!(a.file_name().unwrap().to_string_lossy().starts_with("猫-"));
    }
}
