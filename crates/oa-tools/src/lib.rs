//! Tool implementations (§10.4): what the agent can actually do.
//!
//! A tool is a named, schema-described operation the model may call. The set is deliberately
//! small and wide — see [`document`] for why — and every tool's arguments are a Rust type whose
//! JSON Schema is generated with `schemars`, so the contract the model sees and the contract the
//! driver executes are the same declaration.
//!
//! [`register_all`] is the one call the app makes to offer the tool set (the document and file
//! tools, `office.describe`, `document.capabilities` and `office.invoke`); [`verify`] is what the
//! scheduler runs over each finished artefact (§11.3).

pub mod capabilities;
pub mod cli;
pub mod cli_anything;
pub mod describe;
pub mod document;
pub mod file;
pub mod file_ops;
pub mod files;
pub mod invoke;
pub mod mcp;
pub mod plugin;
pub mod prime;
pub mod skills;
pub mod verify;

pub use document::register_all;
