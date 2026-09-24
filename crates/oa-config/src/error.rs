//! Crate-local error type for settings persistence, paths and credentials.
//!
//! Each variant maps to a stable `OA-<DOMAIN>-<NNNN>` code so the UI can show
//! a localized "what happened + how to fix it" message (see `oa_core::error`).

use std::path::PathBuf;

use oa_core::error::{ErrorCode, ErrorDomain, HasErrorCode};

/// Anything that can go wrong while loading/saving settings, resolving paths
/// or talking to the OS credential store.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The OS did not report a home directory, so no default layout exists.
    #[error("no home directory")]
    NoHome,
    /// Filesystem I/O failed; the path that failed is carried for the UI.
    #[error("io error at {path}: {source}")]
    Io {
        /// Path the failed operation targeted.
        path: PathBuf,
        /// Underlying OS error.
        source: std::io::Error,
    },
    /// Serializing settings to TOML failed (should only happen on OOM-like conditions).
    #[error("toml serialize: {0}")]
    Serialize(String),
    /// The OS credential store rejected an operation.
    #[error("credential store: {0}")]
    Keyring(String),
}

impl HasErrorCode for ConfigError {
    fn code(&self) -> ErrorCode {
        match self {
            Self::NoHome => ErrorCode::new(ErrorDomain::Core, 101),
            Self::Io { .. } => ErrorCode::new(ErrorDomain::Core, 102),
            Self::Serialize(_) => ErrorCode::new(ErrorDomain::Core, 103),
            Self::Keyring(_) => ErrorCode::new(ErrorDomain::Sec, 101),
        }
    }
}
