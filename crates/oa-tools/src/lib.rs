//! Tool implementations (§10.4): what the agent can actually do.
//!
//! A tool is a named, schema-described operation the model may call. The set is deliberately
//! small and wide — see [`document`] for why — and every tool's arguments are a Rust type whose
//! JSON Schema is generated with `schemars`, so the contract the model sees and the contract the
//! driver executes are the same declaration.

pub mod document;
