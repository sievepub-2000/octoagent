//! Plain data behind the kernel's state lock. Nothing here calls plugin code.

use std::{
    any::{Any, TypeId},
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use crate::{Deps, Plugin, PluginState};

pub(crate) type FiberId = u64;
pub(crate) type AnyArc = Arc<dyn Any + Send + Sync>;

pub(crate) const ROOT: FiberId = 0;

/// Something a plugin did that must be undone when it unloads.
pub(crate) enum Effect {
    Child(FiberId),
    Service { key: TypeId, entry: u64 },
    Listener { key: ListenerKey, entry: u64 },
    Cleanup(Box<dyn FnOnce() + Send>),
}

/// One loaded plugin (Cordis calls this a fiber).
pub(crate) struct Fiber {
    pub(crate) name: Arc<str>,
    /// `None` only for the root.
    pub(crate) plugin: Option<Arc<dyn Plugin>>,
    pub(crate) deps: Deps,
    pub(crate) parent: Option<FiberId>,
    pub(crate) state: PluginState,
    /// Changes on every activation; contexts from an earlier activation are stale.
    pub(crate) epoch: u64,
    pub(crate) effects: Vec<Effect>,
    /// Top provider of each dependency when the plugin last finished `apply`.
    pub(crate) seen: Vec<Option<u64>>,
    pub(crate) error: Option<Arc<str>>,
    pub(crate) dispose_requested: bool,
}

impl Fiber {
    pub(crate) fn new(
        name: Arc<str>,
        plugin: Option<Arc<dyn Plugin>>,
        deps: Deps,
        parent: Option<FiberId>,
    ) -> Self {
        Self {
            name,
            plugin,
            deps,
            parent,
            state: PluginState::Pending,
            epoch: 0,
            effects: Vec::new(),
            seen: Vec::new(),
            error: None,
            dispose_requested: false,
        }
    }
}

pub(crate) struct Entry {
    pub(crate) id: u64,
    pub(crate) value: AnyArc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Dispatch {
    Notify,
    Query,
    Waterfall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ListenerKey {
    dispatch: Dispatch,
    event: TypeId,
    output: TypeId,
}

impl ListenerKey {
    pub(crate) fn of<E: 'static, R: 'static>(dispatch: Dispatch) -> Self {
        Self {
            dispatch,
            event: TypeId::of::<E>(),
            output: TypeId::of::<R>(),
        }
    }
}

pub(crate) enum Step {
    Deactivate(FiberId),
    Activate(FiberId),
}

pub(crate) struct State {
    next_id: u64,
    pub(crate) fibers: BTreeMap<FiberId, Fiber>,
    /// Provider stack per service type; the last entry is the visible one.
    pub(crate) services: HashMap<TypeId, Vec<Entry>>,
    pub(crate) listeners: HashMap<ListenerKey, Vec<Entry>>,
}

impl State {
    pub(crate) fn new() -> Self {
        let mut root = Fiber::new(Arc::from("root"), None, Deps::new(), None);
        root.state = PluginState::Active;
        Self {
            next_id: ROOT + 1,
            fibers: BTreeMap::from([(ROOT, root)]),
            services: HashMap::new(),
            listeners: HashMap::new(),
        }
    }

    /// Unique id for fibers, entries and epochs.
    pub(crate) fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// The fiber, if `epoch` is its current activation and it may still register effects.
    pub(crate) fn live_mut(&mut self, id: FiberId, epoch: u64) -> Option<&mut Fiber> {
        self.fibers
            .get_mut(&id)
            .filter(|f| f.epoch == epoch && matches!(f.state, PluginState::Loading | PluginState::Active))
    }

    pub(crate) fn service(&self, key: TypeId) -> Option<&AnyArc> {
        self.services.get(&key)?.last().map(|e| &e.value)
    }

    pub(crate) fn withdraw(&mut self, key: TypeId, entry: u64) {
        remove_entry(&mut self.services, key, entry);
    }

    pub(crate) fn unlisten(&mut self, key: ListenerKey, entry: u64) {
        remove_entry(&mut self.listeners, key, entry);
    }

    pub(crate) fn snapshot(&self, deps: &Deps) -> Vec<Option<u64>> {
        deps.iter()
            .map(|r| self.services.get(&r.id).and_then(|s| s.last()).map(|e| e.id))
            .collect()
    }

    fn ready(&self, deps: &Deps) -> bool {
        deps.iter()
            .all(|r| r.optional || self.services.contains_key(&r.id))
    }

    fn parent_active(&self, fiber: &Fiber) -> bool {
        fiber.parent.is_none_or(|p| {
            self.fibers
                .get(&p)
                .is_some_and(|pf| pf.state == PluginState::Active)
        })
    }

    /// What the reconcile loop should do next: unload plugins whose dependencies changed first,
    /// then apply plugins that became ready. `None` when the graph is settled.
    pub(crate) fn next_step(&self) -> Option<Step> {
        let loaded = || self.fibers.iter().filter(|(_, f)| f.plugin.is_some());
        let stale = loaded().find(|(_, f)| {
            f.state == PluginState::Active && (!self.ready(&f.deps) || self.snapshot(&f.deps) != f.seen)
        });
        if let Some((&id, _)) = stale {
            return Some(Step::Deactivate(id));
        }
        loaded()
            .find(|(_, f)| {
                let retry = match f.state {
                    PluginState::Pending => true,
                    PluginState::Failed => self.snapshot(&f.deps) != f.seen,
                    _ => false,
                };
                retry && self.parent_active(f) && self.ready(&f.deps)
            })
            .map(|(&id, _)| Step::Activate(id))
    }
}

fn remove_entry<K: std::hash::Hash + Eq>(map: &mut HashMap<K, Vec<Entry>>, key: K, entry: u64) {
    if let Some(entries) = map.get_mut(&key) {
        entries.retain(|e| e.id != entry);
        if entries.is_empty() {
            map.remove(&key);
        }
    }
}
