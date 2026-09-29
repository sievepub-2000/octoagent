use thiserror::Error;

/// Errors from the memory store and its write path.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum MemoryError {
    #[error("memory is turned off")]
    Disabled,
    #[error("memory item not found")]
    NotFound,
    #[error("memory content is empty")]
    Empty,
    /// Redaction left almost nothing: the statement was mostly credentials or identity numbers.
    #[error("the statement was mostly sensitive material and was not stored")]
    Sensitive,
    /// The user deleted the same statement (or rejected one derived from the same message).
    #[error("the user previously asked to forget this")]
    PreviouslyForgotten,
    /// A proposal can no longer be applied: its target changed, or it expired.
    #[error("the memory changed since this proposal was made")]
    Conflict,
    #[error("memory store: {0}")]
    Store(#[from] rusqlite::Error),
    /// Learning could not run: no model, or its answer could not be read.
    #[error("learning: {0}")]
    Learning(String),
}

impl MemoryError {
    /// Stable error code (`OA-AGENT-03xx`), used to look up the user-facing message.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Disabled => "OA-AGENT-0301",
            Self::NotFound => "OA-AGENT-0302",
            Self::Empty => "OA-AGENT-0303",
            Self::Sensitive => "OA-AGENT-0304",
            Self::PreviouslyForgotten => "OA-AGENT-0305",
            Self::Conflict => "OA-AGENT-0306",
            Self::Store(_) => "OA-AGENT-0307",
            Self::Learning(_) => "OA-AGENT-0308",
        }
    }
}
