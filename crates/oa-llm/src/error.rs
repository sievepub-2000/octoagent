//! Crate-local error type for model access.
//!
//! Variants map to stable `OA-LLM-<NNNN>` codes (appendix E): network and
//! timeout issues share 0001, protocol/parse issues 0002, auth issues 0003.
//! Error messages must never contain the API key.

use oa_core::error::{ErrorCode, ErrorDomain, HasErrorCode};

/// Anything that can go wrong while talking to a model provider.
#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    /// The provider answered with a non-success HTTP status; `body` is a
    /// truncated copy of the response body (already scrubbed of the api key).
    #[error("http status {status}: {body}")]
    Http {
        /// HTTP status code.
        status: u16,
        /// Truncated response body for diagnostics.
        body: String,
    },
    /// Connection/transport failure before any data arrived.
    #[error("network error: {0}")]
    Network(String),
    /// Overall request deadline or 30s first-byte deadline exceeded.
    #[error("request timed out")]
    Timeout,
    /// The caller cancelled via `CancellationToken`.
    #[error("request cancelled")]
    Cancelled,
    /// SSE stream or JSON payload did not match the expected protocol.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The service answers but has nothing to answer with for a while (it asks to wait longer
    /// than is worth waiting in a request: e.g. ds-free-api when every DeepSeek account is
    /// limited or muted). Not retried: the task fails at once and a fallback model can take over.
    #[error("service unavailable: {0}")]
    Unavailable(String),
    /// The provider rejected our credentials (401/403).
    #[error("unauthorized: api key missing or rejected")]
    Unauthorized,
}

impl LlmError {
    /// Whether a fresh attempt of the *same* request may be made after this
    /// error (only valid before any stream data was received).
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Network(_) | Self::Timeout => true,
            Self::Http { status, .. } => *status == 429 || *status >= 500,
            Self::Protocol(_) | Self::Cancelled | Self::Unauthorized | Self::Unavailable(_) => false,
        }
    }

    /// Build an `Http`/`Unauthorized` error from a status code and body,
    /// scrubbing `secret` (the api key) out of the body text.
    pub fn from_status(status: u16, body: &str, secret: Option<&str>) -> Self {
        if status == 401 || status == 403 {
            return Self::Unauthorized;
        }
        // Scrubbed before the cut: a key straddling the cut would otherwise leak its first half.
        let body = match secret.filter(|k| !k.is_empty()) {
            Some(key) => body.replace(key, "[redacted]"),
            None => body.to_owned(),
        };
        let text: String = body.chars().take(512).collect();
        Self::Http { status, body: text }
    }
}

/// Whether an error text (an [`LlmError`] shown as text, maybe inside a longer message) says the
/// service is unavailable for now (see [`LlmError::Unavailable`]).
#[must_use]
pub fn says_unavailable(text: &str) -> bool {
    text.contains("service unavailable: ")
}

impl HasErrorCode for LlmError {
    fn code(&self) -> ErrorCode {
        match self {
            Self::Network(_) | Self::Timeout | Self::Unavailable(_) => ErrorCode::new(ErrorDomain::Llm, 1),
            Self::Http { status, .. } if *status == 401 || *status == 403 => {
                ErrorCode::new(ErrorDomain::Llm, 3)
            }
            Self::Http { .. } => ErrorCode::new(ErrorDomain::Llm, 1),
            Self::Protocol(_) => ErrorCode::new(ErrorDomain::Llm, 2),
            Self::Cancelled => ErrorCode::new(ErrorDomain::Llm, 4),
            Self::Unauthorized => ErrorCode::new(ErrorDomain::Llm, 3),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_map_as_specified() {
        assert_eq!(LlmError::Network("x".into()).code().number, 1);
        assert_eq!(LlmError::Timeout.code().number, 1);
        assert_eq!(LlmError::Protocol("x".into()).code().number, 2);
        assert_eq!(LlmError::Unauthorized.code().number, 3);
        assert_eq!(
            LlmError::Http {
                status: 401,
                body: String::new()
            }
            .code()
            .number,
            3
        );
        assert_eq!(
            LlmError::Http {
                status: 500,
                body: String::new()
            }
            .code()
            .number,
            1
        );
    }

    #[test]
    fn retryable_rules() {
        assert!(LlmError::Network("x".into()).is_retryable());
        assert!(LlmError::Timeout.is_retryable());
        assert!(
            LlmError::Http {
                status: 429,
                body: String::new()
            }
            .is_retryable()
        );
        assert!(
            LlmError::Http {
                status: 503,
                body: String::new()
            }
            .is_retryable()
        );
        assert!(
            !LlmError::Http {
                status: 400,
                body: String::new()
            }
            .is_retryable()
        );
        assert!(!LlmError::Cancelled.is_retryable());
    }

    #[test]
    fn status_error_scrubs_key() {
        let e = LlmError::from_status(500, r#"{"error":"bad sk-SECRETkey"}"#, Some("sk-SECRETkey"));
        let msg = e.to_string();
        assert!(msg.contains("[redacted]"), "{msg}");
        assert!(!msg.contains("sk-SECRETkey"), "{msg}");
        // A key straddling the 512-character cut leaves no part behind.
        let key = "sk-0123456789abcdef";
        let body = format!("{}{key}", "x".repeat(505));
        let msg = LlmError::from_status(500, &body, Some(key)).to_string();
        assert!(!msg.contains("sk-0123"), "{msg}");
    }

    #[test]
    fn auth_status_becomes_unauthorized() {
        assert_eq!(
            LlmError::from_status(403, "forbidden sk-abc", Some("sk-abc")).code(),
            LlmError::Unauthorized.code()
        );
    }
}
