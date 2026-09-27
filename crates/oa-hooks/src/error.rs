use thiserror::Error;

/// Errors loading hook rules. A file with any error is rejected as a whole.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum HookError {
    #[error("hook rules are not valid: {0}")]
    Parse(String),
    #[error("hook rules schema_version {found} is not supported (expected {expected})")]
    Version { found: u32, expected: u32 },
    #[error("hook rule `{rule}`: {reason}")]
    InvalidRule { rule: String, reason: String },
}

impl HookError {
    /// Stable error code (`OA-AGENT-02xx`), used to look up the user-facing message.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Parse(_) => "OA-AGENT-0201",
            Self::Version { .. } => "OA-AGENT-0202",
            Self::InvalidRule { .. } => "OA-AGENT-0203",
        }
    }
}
