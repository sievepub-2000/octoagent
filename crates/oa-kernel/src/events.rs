//! Typed event bus. Listeners are keyed by event type (and output type for queries), belong to
//! the plugin that registered them, and are removed when it unloads.

use std::sync::Arc;

use crate::{
    Context, KernelError, PluginState,
    runtime::Shared,
    state::{AnyArc, Dispatch, Effect, Entry, ListenerKey},
};

type Notify<E> = dyn Fn(&E) + Send + Sync;
type Query<E, R> = dyn Fn(&E) -> Option<R> + Send + Sync;
type Waterfall<E> = dyn Fn(E) -> E + Send + Sync;

/// Emitted by the kernel on every lifecycle transition of every plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginStateChanged {
    pub plugin: Arc<str>,
    pub state: PluginState,
}

impl Shared {
    /// Snapshot of the listeners for `key`; called without holding the lock.
    fn listeners<L: ?Sized + 'static>(&self, key: ListenerKey) -> Vec<Arc<L>> {
        let st = self.state.lock();
        st.listeners
            .get(&key)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|e| e.value.downcast_ref::<Arc<L>>().cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn emit<E: 'static>(&self, event: &E) {
        for listener in self.listeners::<Notify<E>>(ListenerKey::of::<E, ()>(Dispatch::Notify)) {
            listener(event);
        }
    }
}

impl Context {
    /// Calls `listener` for every [`emit`](Self::emit) of `E` until this plugin unloads.
    ///
    /// # Errors
    /// [`KernelError::Inactive`] if this context's plugin is no longer active.
    pub fn on<E: 'static>(&self, listener: impl Fn(&E) + Send + Sync + 'static) -> Result<(), KernelError> {
        let listener: Arc<Notify<E>> = Arc::new(listener);
        self.listen(ListenerKey::of::<E, ()>(Dispatch::Notify), Arc::new(listener))
    }

    /// Answers [`bail`](Self::bail) and [`collect`](Self::collect) queries of `E` with results of
    /// type `R`; return `None` to pass.
    ///
    /// # Errors
    /// [`KernelError::Inactive`] if this context's plugin is no longer active.
    pub fn on_query<E: 'static, R: 'static>(
        &self,
        listener: impl Fn(&E) -> Option<R> + Send + Sync + 'static,
    ) -> Result<(), KernelError> {
        let listener: Arc<Query<E, R>> = Arc::new(listener);
        self.listen(ListenerKey::of::<E, R>(Dispatch::Query), Arc::new(listener))
    }

    /// Transforms the value passed to [`waterfall`](Self::waterfall).
    ///
    /// # Errors
    /// [`KernelError::Inactive`] if this context's plugin is no longer active.
    pub fn on_waterfall<E: 'static>(
        &self,
        listener: impl Fn(E) -> E + Send + Sync + 'static,
    ) -> Result<(), KernelError> {
        let listener: Arc<Waterfall<E>> = Arc::new(listener);
        self.listen(ListenerKey::of::<E, E>(Dispatch::Waterfall), Arc::new(listener))
    }

    /// Calls every `E` listener, in registration order.
    pub fn emit<E: 'static>(&self, event: &E) {
        self.shared.emit(event);
    }

    /// Asks `E` query listeners in registration order and returns the first answer.
    pub fn bail<E: 'static, R: 'static>(&self, event: &E) -> Option<R> {
        let key = ListenerKey::of::<E, R>(Dispatch::Query);
        self.shared
            .listeners::<Query<E, R>>(key)
            .into_iter()
            .find_map(|listener| listener(event))
    }

    /// Asks every `E` query listener and returns all answers, in registration order.
    pub fn collect<E: 'static, R: 'static>(&self, event: &E) -> Vec<R> {
        let key = ListenerKey::of::<E, R>(Dispatch::Query);
        self.shared
            .listeners::<Query<E, R>>(key)
            .into_iter()
            .filter_map(|listener| listener(event))
            .collect()
    }

    /// Passes `value` through every `E` waterfall listener in registration order.
    pub fn waterfall<E: 'static>(&self, value: E) -> E {
        let key = ListenerKey::of::<E, E>(Dispatch::Waterfall);
        self.shared
            .listeners::<Waterfall<E>>(key)
            .into_iter()
            .fold(value, |value, listener| listener(value))
    }

    fn listen(&self, key: ListenerKey, value: AnyArc) -> Result<(), KernelError> {
        let mut st = self.shared.state.lock();
        let entry = st.next_id();
        st.live_mut(self.fiber, self.epoch)
            .ok_or_else(|| Shared::inactive(&self.name))?
            .effects
            .push(Effect::Listener { key, entry });
        st.listeners
            .entry(key)
            .or_default()
            .push(Entry { id: entry, value });
        Ok(())
    }
}
