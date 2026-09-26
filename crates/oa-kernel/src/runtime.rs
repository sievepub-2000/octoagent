//! Lifecycle operations. Plugin code (`apply`, cleanups, listeners) is only ever called with the
//! state lock released; graph-changing operations are serialised by the re-entrant lifecycle lock.

use std::{cell::Cell, sync::Arc};

use parking_lot::{Mutex, ReentrantMutex};
use tracing::{debug, error, warn};

use crate::{
    Context, KernelError, Plugin, PluginState, PluginStateChanged,
    state::{Effect, Fiber, FiberId, State, Step},
};

const MAX_RECONCILE_STEPS: usize = 10_000;

pub(crate) struct Shared {
    pub(crate) state: Mutex<State>,
    /// Nesting depth of graph-changing operations on the owning thread.
    lifecycle: ReentrantMutex<Cell<u32>>,
}

/// Restores the lifecycle depth even if plugin code unwinds.
struct Depth<'a> {
    cell: &'a Cell<u32>,
    outer: u32,
}

impl Drop for Depth<'_> {
    fn drop(&mut self) {
        self.cell.set(self.outer);
    }
}

impl Shared {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State::new()),
            lifecycle: ReentrantMutex::new(Cell::new(0)),
        })
    }

    /// Runs a graph-changing operation. The outermost call reconciles afterwards, so nested
    /// operations (from `apply`, cleanups or listeners) only take effect once it unwinds to it.
    pub(crate) fn lifecycle<T>(self: &Arc<Self>, op: impl FnOnce() -> T) -> T {
        let guard = self.lifecycle.lock();
        let outer = guard.get();
        guard.set(outer + 1);
        let _depth = Depth { cell: &guard, outer };
        let out = op();
        if outer == 0 {
            self.reconcile();
        }
        out
    }

    pub(crate) fn load(
        self: &Arc<Self>,
        parent: FiberId,
        epoch: u64,
        plugin: Arc<dyn Plugin>,
    ) -> Option<(FiberId, Arc<str>)> {
        // Plugin code runs before the lock is taken.
        let name: Arc<str> = Arc::from(plugin.name());
        let deps = plugin.deps();
        self.lifecycle(|| {
            let mut st = self.state.lock();
            let id = st.next_id();
            st.live_mut(parent, epoch)?.effects.push(Effect::Child(id));
            st.fibers
                .insert(id, Fiber::new(name.clone(), Some(plugin), deps, Some(parent)));
            Some((id, name))
        })
    }

    fn reconcile(self: &Arc<Self>) {
        for _ in 0..MAX_RECONCILE_STEPS {
            let step = self.state.lock().next_step();
            match step {
                None => return,
                Some(Step::Deactivate(id)) => self.deactivate(id),
                Some(Step::Activate(id)) => self.activate(id),
            }
        }
        error!(
            steps = MAX_RECONCILE_STEPS,
            "plugin graph did not settle; plugins may be reloading each other"
        );
    }

    fn activate(self: &Arc<Self>, id: FiberId) {
        let (plugin, ctx) = {
            let mut st = self.state.lock();
            let epoch = st.next_id();
            let Some(fiber) = st.fibers.get_mut(&id) else {
                return;
            };
            let Some(plugin) = fiber.plugin.clone() else {
                return;
            };
            fiber.state = PluginState::Loading;
            fiber.epoch = epoch;
            fiber.error = None;
            (plugin, Context::new(self.clone(), id, epoch, fiber.name.clone()))
        };
        self.announce(ctx.name_arc(), PluginState::Loading);
        let result = plugin.apply(&ctx);

        let dispose = {
            let mut st = self.state.lock();
            let Some(deps) = st.fibers.get(&id).map(|f| f.deps.clone()) else {
                return;
            };
            let seen = st.snapshot(&deps);
            let Some(fiber) = st.fibers.get_mut(&id) else {
                return;
            };
            fiber.seen = seen;
            match &result {
                Ok(()) => fiber.state = PluginState::Active,
                Err(e) => {
                    warn!(plugin = %fiber.name, error = %e, "plugin failed to apply");
                    fiber.error = Some(Arc::from(e.to_string()));
                    fiber.state = PluginState::Unloading;
                }
            }
            fiber.dispose_requested
        };
        let dispose = if result.is_err() {
            self.rollback(id);
            self.set_state(id, PluginState::Failed)
        } else {
            self.announce(ctx.name_arc(), PluginState::Active);
            dispose
        };
        if dispose {
            self.dispose(id);
        }
    }

    /// Rolls a plugin back to `Pending` so the reconcile loop can apply it again.
    pub(crate) fn deactivate(self: &Arc<Self>, id: FiberId) {
        {
            let mut st = self.state.lock();
            let Some(fiber) = st.fibers.get_mut(&id) else {
                return;
            };
            if fiber.state != PluginState::Active {
                return;
            }
            fiber.state = PluginState::Unloading;
        }
        self.rollback(id);
        let dispose = self.set_state(id, PluginState::Pending);
        if dispose {
            self.dispose(id);
        }
    }

    /// Unloads a plugin for good. Safe to call repeatedly; cleanups run exactly once.
    pub(crate) fn dispose(self: &Arc<Self>, id: FiberId) {
        let name = {
            let mut st = self.state.lock();
            let Some(fiber) = st.fibers.get_mut(&id) else {
                return;
            };
            fiber.dispose_requested = true;
            if matches!(fiber.state, PluginState::Loading | PluginState::Unloading) {
                // Finished by whoever is running `apply` / the rollback.
                return;
            }
            fiber.state = PluginState::Unloading;
            fiber.name.clone()
        };
        self.announce(name.clone(), PluginState::Unloading);
        self.rollback(id);
        {
            let mut st = self.state.lock();
            if let Some(parent) = st.fibers.remove(&id).and_then(|f| f.parent)
                && let Some(parent) = st.fibers.get_mut(&parent)
            {
                parent
                    .effects
                    .retain(|e| !matches!(e, Effect::Child(c) if *c == id));
            }
        }
        self.announce(name, PluginState::Disposed);
    }

    /// Undoes a plugin's effects, newest first.
    fn rollback(self: &Arc<Self>, id: FiberId) {
        loop {
            let effect = self
                .state
                .lock()
                .fibers
                .get_mut(&id)
                .and_then(|f| f.effects.pop());
            match effect {
                None => return,
                Some(Effect::Child(child)) => self.dispose(child),
                Some(Effect::Service { key, entry }) => self.state.lock().withdraw(key, entry),
                Some(Effect::Listener { key, entry }) => self.state.lock().unlisten(key, entry),
                Some(Effect::Cleanup(cleanup)) => cleanup(),
            }
        }
    }

    pub(crate) fn reload(self: &Arc<Self>, id: FiberId) {
        self.lifecycle(|| {
            let state = self.state.lock().fibers.get(&id).map(|f| f.state);
            match state {
                Some(PluginState::Active) => self.deactivate(id),
                Some(PluginState::Failed) => {
                    self.set_state(id, PluginState::Pending);
                }
                _ => {}
            }
        });
    }

    /// Sets and announces a state; returns whether a dispose was requested meanwhile.
    fn set_state(&self, id: FiberId, state: PluginState) -> bool {
        let (name, dispose) = {
            let mut st = self.state.lock();
            let Some(fiber) = st.fibers.get_mut(&id) else {
                return false;
            };
            fiber.state = state;
            (fiber.name.clone(), fiber.dispose_requested)
        };
        self.announce(name, state);
        dispose
    }

    fn announce(&self, plugin: Arc<str>, state: PluginState) {
        debug!(plugin = %plugin, ?state, "plugin state changed");
        self.emit(&PluginStateChanged { plugin, state });
    }

    pub(crate) fn inactive(name: &str) -> KernelError {
        KernelError::Inactive {
            plugin: name.to_owned(),
        }
    }
}
