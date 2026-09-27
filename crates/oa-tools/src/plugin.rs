//! Kernel plugins (roadmap K2): a tool hub other plugins contribute tools to.
//!
//! [`ToolHubPlugin`] provides a [`ToolHub`]. A plugin adds tools with [`contribute`]; they are
//! withdrawn automatically when that plugin unloads, and [`ToolsChanged`] is emitted each time
//! the set changes so the app can take a fresh [`ToolHub::registry`] snapshot for the agent.
//! [`DocumentToolsPlugin`] contributes the tools of [`register_all`](crate::register_all).

use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicU64, Ordering},
};

use oa_agent::{Tool, registry::ToolRegistry};
use oa_kernel::{Context, Deps, KernelError, Plugin, PluginError};

/// Emitted after tools are added to or withdrawn from the [`ToolHub`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolsChanged;

/// The tools currently contributed by loaded plugins.
#[derive(Default)]
pub struct ToolHub {
    tools: Mutex<Vec<(u64, Arc<dyn Tool>)>>,
    next: AtomicU64,
}

impl ToolHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot as a [`ToolRegistry`]. Registration order is kept, so a later contribution with
    /// the same name replaces an earlier one, as with [`ToolRegistry::register`].
    pub fn registry(&self) -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        for (_, tool) in self.lock().iter() {
            registry.register(tool.clone());
        }
        registry
    }

    /// Number of contributed tools (duplicates by name included).
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    fn add(&self, tool: Arc<dyn Tool>) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.lock().push((id, tool));
        id
    }

    fn remove(&self, ids: &[u64]) {
        self.lock().retain(|(id, _)| !ids.contains(id));
    }

    fn lock(&self) -> MutexGuard<'_, Vec<(u64, Arc<dyn Tool>)>> {
        // The list stays consistent even if a holder panicked: every mutation is a single call.
        self.tools.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Adds `tools` to the [`ToolHub`] on behalf of the plugin owning `ctx`; they are withdrawn when
/// it unloads. Call it from `apply` of a plugin that requires `ToolHub`.
///
/// # Errors
/// [`KernelError::ServiceMissing`] without a hub, [`KernelError::Inactive`] if the plugin is gone.
pub fn contribute(ctx: &Context, tools: impl IntoIterator<Item = Arc<dyn Tool>>) -> Result<(), KernelError> {
    let hub = ctx.require::<ToolHub>()?;
    let ids: Vec<u64> = tools.into_iter().map(|tool| hub.add(tool)).collect();
    let (cleanup_hub, cleanup_ids, events) = (hub.clone(), ids.clone(), ctx.clone());
    if let Err(e) = ctx.on_dispose(move || {
        cleanup_hub.remove(&cleanup_ids);
        events.emit(&ToolsChanged);
    }) {
        hub.remove(&ids);
        return Err(e);
    }
    ctx.emit(&ToolsChanged);
    Ok(())
}

/// Provides an empty [`ToolHub`].
pub struct ToolHubPlugin;

impl Plugin for ToolHubPlugin {
    fn name(&self) -> &str {
        "tools"
    }

    fn apply(&self, ctx: &Context) -> Result<(), PluginError> {
        ctx.provide(Arc::new(ToolHub::new()))?;
        Ok(())
    }
}

/// Contributes the document and file tools of [`register_all`](crate::register_all).
pub struct DocumentToolsPlugin;

impl Plugin for DocumentToolsPlugin {
    fn name(&self) -> &str {
        "tools:document"
    }

    fn deps(&self) -> Deps {
        Deps::new().require::<ToolHub>()
    }

    fn apply(&self, ctx: &Context) -> Result<(), PluginError> {
        let mut registry = ToolRegistry::new();
        crate::register_all(&mut registry);
        contribute(ctx, registry.iter().cloned())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use oa_agent::{AppMask, Risk, ToolContext, ToolError, ToolOutput};
    use oa_kernel::{FnPlugin, Kernel, KernelStats, PluginState};

    use super::*;

    struct Fake(&'static str);

    impl Tool for Fake {
        fn name(&self) -> &'static str {
            self.0
        }
        fn description(&self) -> &'static str {
            "test tool"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        fn apps(&self) -> AppMask {
            AppMask::ALWAYS
        }
        fn risk(&self, _: &serde_json::Value) -> Risk {
            Risk::Read
        }
        fn title(&self, _: &serde_json::Value) -> String {
            self.0.to_owned()
        }
        fn run<'a>(
            &'a self,
            _: &'a ToolContext,
            _: serde_json::Value,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>>
        {
            Box::pin(async { Err(ToolError::Fatal("fake".into())) })
        }
    }

    fn contributes(names: &'static [&'static str]) -> impl Plugin {
        FnPlugin::new("contributor", move |ctx| {
            contribute(ctx, names.iter().map(|n| Arc::new(Fake(n)) as Arc<dyn Tool>))?;
            Ok(())
        })
        .with_deps(Deps::new().require::<ToolHub>())
    }

    #[test]
    fn contributed_tools_are_withdrawn_with_their_plugin() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        ctx.plugin(ToolHubPlugin).unwrap();
        let hub = ctx.get::<ToolHub>().unwrap();
        let a = ctx.plugin(contributes(&["a.one", "a.two"])).unwrap();
        let _b = ctx.plugin(contributes(&["b.one"])).unwrap();
        assert_eq!(hub.registry().names(None), ["a.one", "a.two", "b.one"]);
        a.dispose();
        assert_eq!(hub.registry().names(None), ["b.one"]);
    }

    #[test]
    fn a_later_contribution_with_the_same_name_wins() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        ctx.plugin(ToolHubPlugin).unwrap();
        ctx.plugin(contributes(&["x"])).unwrap();
        ctx.plugin(contributes(&["x"])).unwrap();
        let hub = ctx.get::<ToolHub>().unwrap();
        assert_eq!(hub.len(), 2);
        assert_eq!(hub.registry().names(None), ["x"]);
    }

    #[test]
    fn contributors_wait_for_the_hub_and_changes_are_announced() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let changes = Arc::new(AtomicUsize::new(0));
        let c = changes.clone();
        ctx.plugin(FnPlugin::new("observer", move |ctx| {
            let c = c.clone();
            ctx.on::<ToolsChanged>(move |_| {
                c.fetch_add(1, Ordering::SeqCst);
            })?;
            Ok(())
        }))
        .unwrap();
        let contributor = ctx.plugin(contributes(&["t"])).unwrap();
        assert_eq!(contributor.state(), PluginState::Pending);
        let hub = ctx.plugin(ToolHubPlugin).unwrap();
        assert_eq!(contributor.state(), PluginState::Active);
        contributor.dispose();
        assert_eq!(changes.load(Ordering::SeqCst), 2);
        hub.dispose();
        assert_eq!(
            kernel.stats(),
            KernelStats {
                plugins: 1,
                listeners: 1,
                effects: 2,
                ..Default::default()
            }
        );
    }

    #[test]
    fn document_tools_plugin_offers_the_register_all_set() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        ctx.plugin(ToolHubPlugin).unwrap();
        let handle = ctx.plugin(DocumentToolsPlugin).unwrap();
        let mut expected = ToolRegistry::new();
        crate::register_all(&mut expected);
        let hub = ctx.get::<ToolHub>().unwrap();
        assert_eq!(hub.registry().names(None), expected.names(None));
        assert!(hub.registry().get("document.read").is_some());
        handle.dispose();
        assert!(hub.is_empty());
    }
}
