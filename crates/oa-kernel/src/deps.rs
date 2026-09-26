use std::any::{TypeId, type_name};

/// One service a plugin depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Requirement {
    pub(crate) id: TypeId,
    pub(crate) name: &'static str,
    pub(crate) optional: bool,
}

impl Requirement {
    /// Rust type name of the service, for diagnostics.
    #[must_use]
    pub fn service_name(&self) -> &'static str {
        self.name
    }

    /// An optional dependency does not gate activation, but a change to it still reloads the plugin.
    #[must_use]
    pub fn is_optional(&self) -> bool {
        self.optional
    }
}

/// The services a plugin depends on.
///
/// A plugin stays [`Pending`](crate::PluginState::Pending) until every required service is
/// provided, and is reloaded whenever any listed service (required or optional) is replaced or
/// withdrawn.
///
/// ```
/// use oa_kernel::Deps;
/// trait Llm {}
/// trait Kb {}
/// let deps = Deps::new().require::<dyn Llm>().optional::<dyn Kb>();
/// assert_eq!(deps.iter().filter(|r| r.is_optional()).count(), 1);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Deps {
    pub(crate) items: Vec<Requirement>,
}

impl Deps {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a required service; the plugin is not applied until it is provided.
    #[must_use]
    pub fn require<S: ?Sized + 'static>(self) -> Self {
        self.with::<S>(false)
    }

    /// Adds an optional service; the plugin is reloaded when it appears, changes or goes away.
    #[must_use]
    pub fn optional<S: ?Sized + 'static>(self) -> Self {
        self.with::<S>(true)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Requirement> {
        self.items.iter()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn with<S: ?Sized + 'static>(mut self, optional: bool) -> Self {
        let id = TypeId::of::<S>();
        match self.items.iter_mut().find(|r| r.id == id) {
            // Listed twice: required wins.
            Some(existing) => existing.optional &= optional,
            None => self.items.push(Requirement {
                id,
                name: type_name::<S>(),
                optional,
            }),
        }
        self
    }
}
