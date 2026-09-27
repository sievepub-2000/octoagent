use thiserror::Error;

use crate::Issue;

/// Errors from validating, rendering or saving a diagram.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DiagramError {
    /// The spec breaks one or more rules; every issue carries a repair hint.
    #[error("the diagram spec has {} problem(s)", .0.len())]
    Invalid(Vec<Issue>),
    #[error("could not rasterize the diagram: {0}")]
    Render(String),
    #[error("could not save the diagram to {path}: {source}")]
    Io { path: String, source: std::io::Error },
}

impl DiagramError {
    /// Stable error code (`OA-DOC-01xx`), used to look up the user-facing message.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "OA-DOC-0101",
            Self::Render(_) => "OA-DOC-0102",
            Self::Io { .. } => "OA-DOC-0103",
        }
    }
}
