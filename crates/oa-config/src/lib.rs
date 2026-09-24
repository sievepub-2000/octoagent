//! OctoAgent settings persistence, data paths and OS credential store.
//!
//! - [`paths`]: canonical directory layout (`OA_DATA_DIR` overrides the root).
//! - [`store`]: atomic, corruption-tolerant `settings.toml` load/save.
//! - [`secrets`]: OS credential store for API keys (never in settings files).

pub mod error;
pub mod paths;
pub mod secrets;
pub mod store;

pub use error::ConfigError;
pub use paths::Paths;
pub use secrets::Secrets;
pub use store::{SettingsStore, settings_json_schema};
