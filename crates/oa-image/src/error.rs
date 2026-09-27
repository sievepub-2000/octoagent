use thiserror::Error;

/// Errors from generating or saving images. Messages never include the API key.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ImageError {
    #[error("no image service is configured")]
    NoProvider,
    #[error("unknown image service `{0}`")]
    UnknownProvider(String),
    #[error("image service `{0}` has no API key")]
    MissingKey(String),
    #[error("network error talking to `{provider}`: {detail}")]
    Network { provider: String, detail: String },
    #[error("`{provider}` answered HTTP {status}: {message}")]
    Status {
        provider: String,
        status: u16,
        message: String,
    },
    #[error("unexpected response from `{provider}`: {detail}")]
    Parse { provider: String, detail: String },
    /// The service refused or failed the job (e.g. content moderation).
    #[error("`{provider}` could not generate the image: {message}")]
    Rejected { provider: String, message: String },
    #[error("`{provider}` did not finish within {seconds} s")]
    Timeout { provider: String, seconds: u64 },
    #[error("`{provider}` returned something that is not an image")]
    NotAnImage { provider: String },
    #[error("could not save the image to {path}: {source}")]
    Io { path: String, source: std::io::Error },
}

impl ImageError {
    /// Stable error code (`OA-DOC-02xx`), used to look up the user-facing message.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoProvider => "OA-DOC-0201",
            Self::UnknownProvider(_) => "OA-DOC-0202",
            Self::MissingKey(_) => "OA-DOC-0203",
            Self::Network { .. } => "OA-DOC-0204",
            Self::Status { .. } => "OA-DOC-0205",
            Self::Parse { .. } => "OA-DOC-0206",
            Self::Rejected { .. } => "OA-DOC-0207",
            Self::Timeout { .. } => "OA-DOC-0208",
            Self::NotAnImage { .. } => "OA-DOC-0209",
            Self::Io { .. } => "OA-DOC-0210",
        }
    }

    /// Worth retrying later (network trouble, rate limits, server errors, timeouts).
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Network { .. } | Self::Timeout { .. } | Self::Io { .. } => true,
            Self::Status { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }
}
