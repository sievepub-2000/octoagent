//! Diagrams and charts (roadmap S2): the model writes a small JSON spec, it is validated with
//! repair hints (the archify approach, which suits small models), laid out and drawn as SVG in
//! pure Rust, and rasterized to PNG with resvg. [`DiagramRender`] is the `diagram.render` tool;
//! inserting the image into Word / PowerPoint is left to the Office tools.
//!
//! ```
//! use oa_diagram::{Diagram, render_svg};
//! let spec: Diagram = serde_json::from_value(serde_json::json!({
//!     "kind": "graph",
//!     "title": "下单流程",
//!     "nodes": [
//!         { "id": "web", "label": "网页", "shape": "round" },
//!         { "id": "api", "label": "订单服务" },
//!         { "id": "db", "label": "数据库", "shape": "cylinder" }
//!     ],
//!     "edges": [
//!         { "from": "web", "to": "api", "label": "HTTPS" },
//!         { "from": "api", "to": "db" }
//!     ]
//! })).unwrap();
//! let svg = render_svg(&spec).unwrap();
//! assert!(svg.contains("订单服务"));
//! ```

mod chart;
mod error;
mod graph;
mod paint;
mod raster;
mod route;
mod sequence;
mod spec;
mod svg;
mod tool;
mod validate;

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use error::DiagramError;
pub use paint::PaintDraw;
pub use spec::{
    ChartSpec, ChartType, Diagram, Direction, Edge, GraphSpec, Group, LineStyle, Message, MessageStyle, Node,
    Participant, SequenceSpec, Series, Shape,
};
pub use tool::DiagramRender;
pub use validate::{
    Issue, MAX_CATEGORIES, MAX_EDGE_LABEL, MAX_EDGES, MAX_GROUPS, MAX_LABEL, MAX_MESSAGES, MAX_NODES,
    MAX_PARTICIPANTS, MAX_PIE_SLICES, MAX_SERIES, MAX_TITLE, validate,
};

/// Where and how finished diagrams are written.
#[derive(Debug, Clone)]
pub struct DiagramConfig {
    /// Folder the app owns for generated images; created on first use.
    pub output_dir: PathBuf,
    /// PNG pixels per SVG pixel.
    pub scale: f32,
}

impl Default for DiagramConfig {
    fn default() -> Self {
        Self {
            output_dir: std::env::temp_dir().join("OctoAgent").join("diagrams"),
            scale: 2.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// Raster image, for inserting into documents (default).
    #[default]
    Png,
    /// Vector image.
    Svg,
}

/// A diagram written to disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Saved {
    pub path: PathBuf,
    pub format: Format,
    /// Pixel size of the file (PNG) or of the canvas (SVG).
    pub width: u32,
    pub height: u32,
}

/// Validates and lays out `diagram` as an SVG document.
///
/// # Errors
/// [`DiagramError::Invalid`] with every problem found.
pub fn render_svg(diagram: &Diagram) -> Result<String, DiagramError> {
    let issues = validate(diagram);
    if !issues.is_empty() {
        return Err(DiagramError::Invalid(issues));
    }
    Ok(match diagram {
        Diagram::Graph(g) => graph::render(g),
        Diagram::Sequence(s) => sequence::render(s),
        Diagram::Chart(c) => chart::render(c),
    })
}

/// Renders `diagram` to PNG bytes; returns them with the pixel size.
///
/// # Errors
/// [`DiagramError::Invalid`] or [`DiagramError::Render`].
pub fn render_png(diagram: &Diagram, scale: f32) -> Result<(Vec<u8>, u32, u32), DiagramError> {
    raster::png(&render_svg(diagram)?, scale)
}

/// Renders diagrams into the configured folder.
#[derive(Debug, Clone, Default)]
pub struct Diagrams {
    config: DiagramConfig,
}

impl Diagrams {
    #[must_use]
    pub fn new(config: DiagramConfig) -> Self {
        Self { config }
    }

    #[must_use]
    pub fn config(&self) -> &DiagramConfig {
        &self.config
    }

    /// Renders and writes a new file (never overwrites); `name` defaults to the title.
    /// Blocking: call from a blocking thread.
    ///
    /// # Errors
    /// [`DiagramError`] for an invalid spec, a render failure or a write failure.
    pub fn save(&self, diagram: &Diagram, format: Format, name: Option<&str>) -> Result<Saved, DiagramError> {
        let svg = render_svg(diagram)?;
        let (bytes, width, height) = match format {
            Format::Png => raster::png(&svg, self.config.scale)?,
            Format::Svg => {
                let (w, h) = raster::size(&svg)?;
                (svg.into_bytes(), w, h)
            }
        };
        let dir = &self.config.output_dir;
        std::fs::create_dir_all(dir).map_err(io_error(dir))?;
        let ext = match format {
            Format::Png => "png",
            Format::Svg => "svg",
        };
        let stem = file_stem(name.or(diagram.title()).unwrap_or("diagram"));
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let path = dir.join(format!("{stem}-{}.{ext}", &unique[..8]));
        std::fs::write(&path, bytes).map_err(io_error(&path))?;
        tracing::info!(path = %path.display(), width, height, "diagram saved");
        Ok(Saved {
            path,
            format,
            width,
            height,
        })
    }
}

fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> DiagramError + use<> {
    let path = path.display().to_string();
    move |source| DiagramError::Io { path, source }
}

/// A safe file name stem: letters (any script), digits, `-` and `_`; at most 40 characters.
fn file_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed: String = cleaned.trim_matches('-').chars().take(40).collect();
    if trimmed.is_empty() {
        "diagram".to_owned()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::file_stem;

    #[test]
    fn file_stems_are_safe() {
        assert_eq!(file_stem("系统 架构/v2"), "系统-架构-v2");
        assert_eq!(file_stem("../../etc"), "etc");
        assert_eq!(file_stem("***"), "diagram");
        assert_eq!(file_stem(&"长".repeat(60)).chars().count(), 40);
    }
}
