//! Crate error type with stable user-facing error codes (§12, appendix E).

use oa_core::error::{ErrorCode, ErrorDomain, HasErrorCode};

/// Knowledge-base error (vault IO, fetching, conversion, validation).
#[derive(Debug, thiserror::Error)]
pub enum KbError {
    /// Local filesystem failure.
    #[error("knowledge base file error: {0}")]
    Io(#[from] std::io::Error),
    /// Network fetch failed (status, transport, timeout).
    #[error("fetch failed: {0}")]
    Http(String),
    /// Blocked by policy (SSRF, non-http scheme, disallowed content type).
    #[error("blocked by policy: {0}")]
    Blocked(String),
    /// Format not supported by any converter.
    #[error("unsupported source: {0}")]
    Unsupported(String),
    /// Payload exceeds the configured size limit.
    #[error("content exceeds the {limit_mb} MB limit")]
    TooLarge {
        /// Limit in megabytes.
        limit_mb: u64,
    },
    /// Conversion to Markdown failed.
    #[error("conversion failed: {0}")]
    Convert(String),
    /// Invalid input (bad path, bad URL, existing non-empty directory, ...).
    #[error("invalid input: {0}")]
    Invalid(String),
}

impl HasErrorCode for KbError {
    fn code(&self) -> ErrorCode {
        // New Doc-domain codes OA-DOC-0101.. reserved for oa-kb.
        match self {
            KbError::Io(_) => ErrorCode::new(ErrorDomain::Doc, 101),
            KbError::Http(_) => ErrorCode::new(ErrorDomain::Doc, 102),
            KbError::Blocked(_) => ErrorCode::new(ErrorDomain::Doc, 103),
            KbError::Unsupported(_) => ErrorCode::new(ErrorDomain::Doc, 104),
            KbError::TooLarge { .. } => ErrorCode::new(ErrorDomain::Doc, 105),
            KbError::Convert(_) => ErrorCode::new(ErrorDomain::Doc, 106),
            KbError::Invalid(_) => ErrorCode::new(ErrorDomain::Doc, 107),
        }
    }
}
