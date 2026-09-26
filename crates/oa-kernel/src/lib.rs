//! Reversible plugin kernel (roadmap K1), after the Cordis paradigm.
//!
//! Modules plug into a [`Kernel`] as [`Plugin`]s. Everything a plugin does through its
//! [`Context`] — providing services, listening to events, loading child plugins, registering
//! cleanups — is an *effect* recorded under that plugin and rolled back in reverse order when it
//! unloads, so unloading leaves nothing behind. Plugins declare the services they need
//! ([`Deps`]); they wait until those are provided and reload when a provider changes.
//!
//! ```
//! use std::sync::Arc;
//! use oa_kernel::{Deps, FnPlugin, Kernel, PluginState};
//!
//! trait Greeter: Send + Sync { fn greet(&self) -> String; }
//! struct English;
//! impl Greeter for English { fn greet(&self) -> String { "hello".into() } }
//!
//! let kernel = Kernel::new();
//! let ctx = kernel.context();
//!
//! // Waits for a Greeter.
//! let user = ctx.plugin(
//!     FnPlugin::new("user", |ctx| {
//!         let greeting = ctx.require::<dyn Greeter>()?.greet();
//!         ctx.on::<String>(move |_| drop(greeting.clone()))?;
//!         Ok(())
//!     })
//!     .with_deps(Deps::new().require::<dyn Greeter>()),
//! ).unwrap();
//! assert_eq!(user.state(), PluginState::Pending);
//!
//! let provider = ctx.plugin(FnPlugin::new("english", |ctx| {
//!     ctx.provide::<dyn Greeter>(Arc::new(English))?;
//!     Ok(())
//! })).unwrap();
//! assert_eq!(user.state(), PluginState::Active);
//!
//! // Withdrawing the service sends its user back to waiting, with its listener removed.
//! provider.dispose();
//! assert_eq!(user.state(), PluginState::Pending);
//! assert_eq!(kernel.stats().listeners, 0);
//! ```

mod context;
mod deps;
mod error;
mod events;
mod plugin;
mod runtime;
mod state;

pub use context::{Context, Kernel, KernelStats, PluginHandle};
pub use deps::{Deps, Requirement};
pub use error::KernelError;
pub use events::PluginStateChanged;
pub use plugin::{FnPlugin, Plugin, PluginError, PluginState};
