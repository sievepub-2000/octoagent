use thiserror::Error;

/// Errors returned by [`Context`](crate::Context) operations.
///
/// A plugin whose `apply` fails is not reported through this type: it moves to
/// [`PluginState::Failed`](crate::PluginState::Failed) and its message is available from
/// [`PluginHandle::error`](crate::PluginHandle::error).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum KernelError {
    /// The context's plugin is disposed, reloading, or this context belongs to an earlier activation.
    #[error("context of plugin `{plugin}` is no longer active")]
    Inactive { plugin: String },
    /// [`Context::require`](crate::Context::require) found no provider.
    #[error("service `{service}` is not provided")]
    ServiceMissing { service: &'static str },
}

impl KernelError {
    /// Stable error code (`OA-CORE-01xx`), used to look up the user-facing message.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Inactive { .. } => "OA-CORE-0101",
            Self::ServiceMissing { .. } => "OA-CORE-0102",
        }
    }
}
