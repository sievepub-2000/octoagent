use std::{
    any::{TypeId, type_name},
    fmt,
    sync::Arc,
};

use crate::{
    KernelError, Plugin, PluginState,
    runtime::Shared,
    state::{Effect, Entry, FiberId, ROOT},
};

/// The root of a plugin tree. Dropping it (or calling [`shutdown`](Self::shutdown)) disposes
/// every plugin, running all cleanups exactly once.
pub struct Kernel {
    root: Context,
}

/// Counts of everything the kernel holds, for zero-residue checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KernelStats {
    /// Loaded plugins, excluding the root.
    pub plugins: usize,
    /// Service providers, including shadowed ones.
    pub services: usize,
    pub listeners: usize,
    /// Recorded effects not yet rolled back (child plugins, services, listeners, cleanups).
    pub effects: usize,
}

impl Kernel {
    #[must_use]
    pub fn new() -> Self {
        Self {
            root: Context::new(Shared::new(), ROOT, 0, Arc::from("root")),
        }
    }

    /// The root context. Plugins loaded here live until they are disposed or the kernel shuts down.
    #[must_use]
    pub fn context(&self) -> Context {
        self.root.clone()
    }

    #[must_use]
    pub fn stats(&self) -> KernelStats {
        let st = self.root.shared.state.lock();
        KernelStats {
            plugins: st.fibers.keys().filter(|&&id| id != ROOT).count(),
            services: st.services.values().map(Vec::len).sum(),
            listeners: st.listeners.values().map(Vec::len).sum(),
            effects: st.fibers.values().map(|f| f.effects.len()).sum(),
        }
    }

    /// Disposes every plugin, newest first. Afterwards the root context is inactive.
    pub fn shutdown(&self) {
        let shared = &self.root.shared;
        shared.lifecycle(|| shared.dispose(ROOT));
    }
}

impl Default for Kernel {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Kernel {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl fmt::Debug for Kernel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kernel").field("stats", &self.stats()).finish()
    }
}

/// A plugin's view of the kernel. Cheap to clone and `Send + Sync`.
///
/// Everything registered through a context is owned by its plugin and undone when the plugin
/// unloads. Once the plugin is disposed or reloaded, the context (and its clones) can no longer
/// register anything and those calls return [`KernelError::Inactive`].
#[derive(Clone)]
pub struct Context {
    pub(crate) shared: Arc<Shared>,
    pub(crate) fiber: FiberId,
    pub(crate) epoch: u64,
    pub(crate) name: Arc<str>,
}

impl Context {
    pub(crate) fn new(shared: Arc<Shared>, fiber: FiberId, epoch: u64, name: Arc<str>) -> Self {
        Self {
            shared,
            fiber,
            epoch,
            name,
        }
    }

    pub(crate) fn name_arc(&self) -> Arc<str> {
        self.name.clone()
    }

    /// Name of the plugin this context belongs to (`"root"` for the kernel's context).
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Handle to this context's plugin, e.g. to reload itself when something it took a snapshot
    /// of has changed.
    #[must_use]
    pub fn handle(&self) -> PluginHandle {
        PluginHandle {
            shared: self.shared.clone(),
            fiber: self.fiber,
            name: self.name.clone(),
        }
    }

    /// Whether this context can still register effects.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.shared
            .state
            .lock()
            .live_mut(self.fiber, self.epoch)
            .is_some()
    }

    /// Loads a child plugin. It is applied once this plugin is active and its required services
    /// are provided, and it is disposed when this plugin unloads.
    ///
    /// # Errors
    /// [`KernelError::Inactive`] if this context's plugin is no longer active.
    pub fn plugin(&self, plugin: impl Plugin) -> Result<PluginHandle, KernelError> {
        self.plugin_arc(Arc::new(plugin))
    }

    /// [`plugin`](Self::plugin) for an already shared plugin, e.g. to load the same one twice.
    ///
    /// # Errors
    /// [`KernelError::Inactive`] if this context's plugin is no longer active.
    pub fn plugin_arc(&self, plugin: Arc<dyn Plugin>) -> Result<PluginHandle, KernelError> {
        let (fiber, name) = self
            .shared
            .load(self.fiber, self.epoch, plugin)
            .ok_or_else(|| Shared::inactive(&self.name))?;
        Ok(PluginHandle {
            shared: self.shared.clone(),
            fiber,
            name,
        })
    }

    /// Provides `service` as `S` (usually a trait object, e.g. `ctx.provide::<dyn Llm>(arc)`).
    /// It shadows earlier providers of `S` until this plugin unloads, then the previous one is
    /// visible again. Plugins that depend on `S` reload.
    ///
    /// # Errors
    /// [`KernelError::Inactive`] if this context's plugin is no longer active.
    pub fn provide<S>(&self, service: Arc<S>) -> Result<(), KernelError>
    where
        S: ?Sized + Send + Sync + 'static,
    {
        let key = TypeId::of::<S>();
        self.shared.lifecycle(|| {
            let mut st = self.shared.state.lock();
            let entry = st.next_id();
            st.live_mut(self.fiber, self.epoch)
                .ok_or_else(|| Shared::inactive(&self.name))?
                .effects
                .push(Effect::Service { key, entry });
            st.services.entry(key).or_default().push(Entry {
                id: entry,
                value: Arc::new(service),
            });
            Ok(())
        })
    }

    /// The current provider of `S`, if any.
    #[must_use]
    pub fn get<S>(&self) -> Option<Arc<S>>
    where
        S: ?Sized + Send + Sync + 'static,
    {
        self.shared
            .state
            .lock()
            .service(TypeId::of::<S>())?
            .downcast_ref::<Arc<S>>()
            .cloned()
    }

    /// Like [`get`](Self::get), for services the plugin declared as required.
    ///
    /// # Errors
    /// [`KernelError::ServiceMissing`] if nothing provides `S`.
    pub fn require<S>(&self) -> Result<Arc<S>, KernelError>
    where
        S: ?Sized + Send + Sync + 'static,
    {
        self.get::<S>().ok_or(KernelError::ServiceMissing {
            service: type_name::<S>(),
        })
    }

    /// Runs `cleanup` exactly once when this plugin unloads, in reverse registration order with
    /// its other effects.
    ///
    /// # Errors
    /// [`KernelError::Inactive`] if this context's plugin is no longer active; `cleanup` is then
    /// dropped without running.
    pub fn on_dispose(&self, cleanup: impl FnOnce() + Send + 'static) -> Result<(), KernelError> {
        let mut st = self.shared.state.lock();
        st.live_mut(self.fiber, self.epoch)
            .ok_or_else(|| Shared::inactive(&self.name))?
            .effects
            .push(Effect::Cleanup(Box::new(cleanup)));
        Ok(())
    }
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("plugin", &self.name)
            .field("active", &self.is_active())
            .finish()
    }
}

/// Handle to a loaded plugin. Dropping it does not unload the plugin.
#[derive(Clone)]
pub struct PluginHandle {
    shared: Arc<Shared>,
    fiber: FiberId,
    name: Arc<str>,
}

impl PluginHandle {
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn state(&self) -> PluginState {
        self.shared
            .state
            .lock()
            .fibers
            .get(&self.fiber)
            .map_or(PluginState::Disposed, |f| f.state)
    }

    /// Message of the error that made the plugin [`Failed`](PluginState::Failed).
    #[must_use]
    pub fn error(&self) -> Option<String> {
        self.shared
            .state
            .lock()
            .fibers
            .get(&self.fiber)?
            .error
            .as_deref()
            .map(str::to_owned)
    }

    /// Unloads the plugin and its children. Idempotent.
    pub fn dispose(&self) {
        self.shared.lifecycle(|| self.shared.dispose(self.fiber));
    }

    /// Rolls the plugin back and applies it again; retries a failed plugin.
    pub fn reload(&self) {
        self.shared.reload(self.fiber);
    }
}

impl fmt::Debug for PluginHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PluginHandle")
            .field("plugin", &self.name)
            .field("state", &self.state())
            .finish()
    }
}
