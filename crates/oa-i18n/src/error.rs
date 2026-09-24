//! Crate-local error type with stable error codes (appendix E, OA-I18N-NNNN).

use oa_core::error::{ErrorCode, ErrorDomain};

/// All failures produced by `oa-i18n`.
#[derive(Debug, thiserror::Error)]
pub enum I18nError {
    /// PO syntax error at the given 1-based line.
    #[error("PO parse error at line {line}: {msg}")]
    Parse {
        /// 1-based line number where the problem was detected.
        line: usize,
        /// Human-readable description of the problem.
        msg: String,
    },
    /// Underlying filesystem failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Malformed or unreadable zip archive.
    #[error("zip error: {0}")]
    Zip(String),
    /// Language pack is structurally invalid (missing files, bad manifest...).
    #[error("invalid language pack: {0}")]
    InvalidPack(String),
    /// Pack requires an app version range that does not match this build.
    #[error("language pack requires app version {required}, this build is {actual}")]
    Incompatible {
        /// The `app_version` requirement declared by the pack.
        required: String,
        /// The running app version (`CARGO_PKG_VERSION`).
        actual: String,
    },
    /// A pack for the same locale is already installed and is not older.
    #[error("language pack for '{0}' is already installed")]
    AlreadyInstalled(String),
    /// No catalog is available for the requested locale.
    #[error("unknown locale: {0}")]
    UnknownLocale(String),
    /// Built-in languages cannot be uninstalled or overwritten.
    #[error("built-in language '{0}' cannot be modified")]
    BuiltinLocked(String),
}

impl I18nError {
    const FIRST: u16 = 1;

    fn number(&self) -> u16 {
        match self {
            Self::Parse { .. } => Self::FIRST,
            Self::Io(_) => Self::FIRST + 1,
            Self::Zip(_) => Self::FIRST + 2,
            Self::InvalidPack(_) => Self::FIRST + 3,
            Self::Incompatible { .. } => Self::FIRST + 4,
            Self::AlreadyInstalled(_) => Self::FIRST + 5,
            Self::UnknownLocale(_) => Self::FIRST + 6,
            Self::BuiltinLocked(_) => Self::FIRST + 7,
        }
    }
}

impl oa_core::error::HasErrorCode for I18nError {
    fn code(&self) -> ErrorCode {
        ErrorCode::new(ErrorDomain::I18n, self.number())
    }
}
