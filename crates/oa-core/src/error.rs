//! Stable, user-facing error codes (§1.4.2, appendix E).
//!
//! Every crate keeps its own `thiserror` enum and maps variants to an
//! [`ErrorCode`]; the UI looks the code up in the i18n catalog to show
//! "what happened + how to fix it".

use serde::{Deserialize, Serialize};

/// Error domain, the middle part of `OA-<DOMAIN>-<NNNN>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ErrorDomain {
    Core,
    Ui,
    Dock,
    Office,
    Input,
    Agent,
    Llm,
    Doc,
    Store,
    Sec,
    Upd,
    Plat,
    I18n,
    Theme,
}

/// `OA-<DOMAIN>-<NNNN>`. Codes are never reused once released.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ErrorCode {
    pub domain: ErrorDomain,
    pub number: u16,
}

impl ErrorCode {
    /// Build a code.
    pub const fn new(domain: ErrorDomain, number: u16) -> Self {
        Self { domain, number }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let d = match self.domain {
            ErrorDomain::Core => "CORE",
            ErrorDomain::Ui => "UI",
            ErrorDomain::Dock => "DOCK",
            ErrorDomain::Office => "OFFICE",
            ErrorDomain::Input => "INPUT",
            ErrorDomain::Agent => "AGENT",
            ErrorDomain::Llm => "LLM",
            ErrorDomain::Doc => "DOC",
            ErrorDomain::Store => "STORE",
            ErrorDomain::Sec => "SEC",
            ErrorDomain::Upd => "UPD",
            ErrorDomain::Plat => "PLAT",
            ErrorDomain::I18n => "I18N",
            ErrorDomain::Theme => "THEME",
        };
        write!(f, "OA-{d}-{:04}", self.number)
    }
}

/// Implemented by every crate error so the UI can show a localized message.
pub trait HasErrorCode {
    /// The stable code for this error.
    fn code(&self) -> ErrorCode;
}

/// Error value carried on the event bus (already stripped of document content and secrets).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct OaError {
    pub code: ErrorCode,
    /// English technical message for logs.
    pub message: String,
}

impl OaError {
    /// Wrap any coded error.
    pub fn from_coded(e: &(impl HasErrorCode + std::fmt::Display)) -> Self {
        Self {
            code: e.code(),
            message: e.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_pads_number() {
        assert_eq!(
            ErrorCode::new(ErrorDomain::Office, 3).to_string(),
            "OA-OFFICE-0003"
        );
        assert_eq!(ErrorCode::new(ErrorDomain::I18n, 12).to_string(), "OA-I18N-0012");
    }
}
