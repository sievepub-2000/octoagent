//! OctoAgent application: service assembly and the UI controller.
//!
//! The controller owns every service and fills the view-model globals of `oa-ui`
//! (ADR-0002); the UI itself holds no business state. Start-up order (§4.4):
//! command line → single instance → paths & settings → logging → language →
//! renderer → panel + tray → services → event loop.

pub mod agent_host;
pub mod attachments;
pub mod bridge;
pub mod cli;
pub mod envelope;
pub mod extensions;
pub mod guard_link;
pub mod history;
pub mod i18n;
#[cfg(windows)]
pub mod installed;
pub mod journal;
pub mod knowledge;
pub mod maintain;
pub mod memory;
pub mod model_watch;
pub mod provision;
pub mod reading;
pub mod rt;
pub mod startup;
pub mod templates;
pub mod trust;
pub mod wake;
pub mod writer;

pub use startup::run;
