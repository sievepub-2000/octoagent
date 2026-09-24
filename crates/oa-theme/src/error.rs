//! Crate-local error type with stable error codes (appendix E, OA-THEME-NNNN).

use oa_core::error::{ErrorCode, ErrorDomain};

/// All failures produced by `oa-theme`.
#[derive(Debug, thiserror::Error)]
pub enum ThemeError {
    /// A theme.toml / color literal could not be parsed.
    #[error("theme parse error: {0}")]
    Parse(String),
    /// Underlying filesystem failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Malformed or unreadable zip archive.
    #[error("zip error: {0}")]
    Zip(String),
    /// Theme pack is structurally invalid (missing files, bad manifest, bad paths).
    #[error("invalid theme pack: {0}")]
    InvalidPack(String),
    /// Pack requires an app version range that does not match this build.
    #[error("theme pack requires app version {required}, this build is {actual}")]
    Incompatible {
        /// The `app_version` requirement declared by the pack.
        required: String,
        /// The running app version (`CARGO_PKG_VERSION`).
        actual: String,
    },
    /// A token does not reach the required contrast ratio against its backdrop.
    #[error("contrast check failed for token '{token}': ratio {ratio:.2} < required")]
    ContrastFailed {
        /// Design-token name (e.g. `text.primary`).
        token: String,
        /// Measured contrast ratio.
        ratio: f64,
    },
    /// A pack with the same (or newer) version is already installed.
    #[error("theme '{0}' is already installed")]
    AlreadyInstalled(String),
    /// No theme with the requested id is known.
    #[error("unknown theme: {0}")]
    UnknownTheme(String),
    /// Built-in themes cannot be uninstalled or overwritten.
    #[error("built-in theme '{0}' cannot be modified")]
    BuiltinLocked(String),
}

impl ThemeError {
    const FIRST: u16 = 1;

    fn number(&self) -> u16 {
        match self {
            Self::Parse(_) => Self::FIRST,
            Self::Io(_) => Self::FIRST + 1,
            Self::Zip(_) => Self::FIRST + 2,
            Self::InvalidPack(_) => Self::FIRST + 3,
            Self::Incompatible { .. } => Self::FIRST + 4,
            Self::ContrastFailed { .. } => Self::FIRST + 5,
            Self::AlreadyInstalled(_) => Self::FIRST + 6,
            Self::UnknownTheme(_) => Self::FIRST + 7,
            Self::BuiltinLocked(_) => Self::FIRST + 8,
        }
    }
}

impl oa_core::error::HasErrorCode for ThemeError {
    fn code(&self) -> ErrorCode {
        ErrorCode::new(ErrorDomain::Theme, self.number())
    }
}
