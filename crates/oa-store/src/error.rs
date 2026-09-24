//! Crate-local error type with stable user-facing error codes (appendix E).

use oa_core::error::{ErrorCode, ErrorDomain, HasErrorCode};

/// All failures produced by the local store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// SQLite reported an error (message already contains the SQLite text).
    #[error("sqlite error: {0}")]
    Sqlite(String),
    /// A schema migration failed or the database is at an unknown version.
    #[error("migration error: {0}")]
    Migration(String),
    /// The requested row does not exist.
    #[error("row not found")]
    NotFound,
    /// Stored data could not be parsed back (corrupt row).
    #[error("corrupt data: {0}")]
    Corrupt(String),
}

impl HasErrorCode for StoreError {
    fn code(&self) -> ErrorCode {
        let number = match self {
            Self::Sqlite(_) => 1,
            Self::Migration(_) => 2,
            Self::NotFound => 3,
            Self::Corrupt(_) => 4,
        };
        ErrorCode::new(ErrorDomain::Store, number)
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e.to_string())
    }
}

impl From<rusqlite_migration::Error> for StoreError {
    fn from(e: rusqlite_migration::Error) -> Self {
        Self::Migration(e.to_string())
    }
}

impl From<uuid::Error> for StoreError {
    fn from(e: uuid::Error) -> Self {
        Self::Corrupt(format!("invalid uuid column: {e}"))
    }
}
