use std::sync::Arc;

use crate::{Context, Deps};

/// Error a plugin's `apply` may return. The plugin then moves to [`PluginState::Failed`].
pub type PluginError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// A unit of functionality that can be loaded into a [`Context`] and unloaded without residue.
///
/// Everything done through `ctx` inside [`apply`](Plugin::apply) — providing services, adding
/// listeners, loading child plugins, registering [`on_dispose`](Context::on_dispose) cleanups —
/// is recorded and rolled back in reverse order when the plugin is disposed or reloaded.
pub trait Plugin: Send + Sync + 'static {
    /// Display name, used in logs, errors and [`PluginStateChanged`](crate::PluginStateChanged).
    fn name(&self) -> &str;

    /// Services this plugin needs. Read once, when the plugin is loaded.
    fn deps(&self) -> Deps {
        Deps::new()
    }

    /// Sets the plugin up. May run many times over the plugin's life (once per activation).
    ///
    /// # Errors
    /// Any error fails this activation; effects registered so far are rolled back.
    fn apply(&self, ctx: &Context) -> Result<(), PluginError>;
}

impl<P: Plugin + ?Sized> Plugin for Arc<P> {
    fn name(&self) -> &str {
        (**self).name()
    }
    fn deps(&self) -> Deps {
        (**self).deps()
    }
    fn apply(&self, ctx: &Context) -> Result<(), PluginError> {
        (**self).apply(ctx)
    }
}

/// Lifecycle state of a loaded plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PluginState {
    /// Waiting for its parent to become active or for a required service.
    Pending,
    /// `apply` is running.
    Loading,
    Active,
    /// Its effects are being rolled back (for a reload or a dispose).
    Unloading,
    /// `apply` returned an error; retried when a dependency changes or on [`reload`](crate::PluginHandle::reload).
    Failed,
    Disposed,
}

/// A plugin written as a closure.
///
/// ```
/// use oa_kernel::{FnPlugin, Kernel, PluginState};
/// let kernel = Kernel::new();
/// let handle = kernel.context().plugin(FnPlugin::new("hello", |ctx| {
///     ctx.on_dispose(|| {})?;
///     Ok(())
/// })).unwrap();
/// assert_eq!(handle.state(), PluginState::Active);
/// ```
pub struct FnPlugin<F> {
    name: String,
    deps: Deps,
    apply: F,
}

impl<F> FnPlugin<F>
where
    F: Fn(&Context) -> Result<(), PluginError> + Send + Sync + 'static,
{
    pub fn new(name: impl Into<String>, apply: F) -> Self {
        Self {
            name: name.into(),
            deps: Deps::new(),
            apply,
        }
    }

    #[must_use]
    pub fn with_deps(mut self, deps: Deps) -> Self {
        self.deps = deps;
        self
    }
}

impl<F> Plugin for FnPlugin<F>
where
    F: Fn(&Context) -> Result<(), PluginError> + Send + Sync + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }
    fn deps(&self) -> Deps {
        self.deps.clone()
    }
    fn apply(&self, ctx: &Context) -> Result<(), PluginError> {
        (self.apply)(ctx)
    }
}
