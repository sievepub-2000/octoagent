//! Hooks (roadmap M3): deterministic checks that run outside the model, before and after tool
//! calls and at session boundaries.
//!
//! Hooks are `oa-kernel` query listeners, so they belong to the plugin that registered them and
//! disappear when it unloads. They can only make the agent stricter — refuse a call or require
//! approval — never skip an approval the policy demands. Rules can also be declared in TOML and
//! loaded with [`RulesPlugin`].
//!
//! ```
//! use oa_hooks::{BeforeToolCall, RulesPlugin, Verdict, before_tool};
//! use oa_kernel::Kernel;
//!
//! let rules = RulesPlugin::from_toml("defaults", r#"
//!     schema_version = 1
//!     [[rules]]
//!     name = "macro files"
//!     event = "before_tool"
//!     risks = ["save_file"]
//!     arg = { key = "path", contains = ".docm" }
//!     action = "ask"
//!     message = "This file can contain macros."
//! "#).unwrap();
//!
//! let kernel = Kernel::new();
//! let ctx = kernel.context();
//! ctx.plugin(rules).unwrap();
//! let call = BeforeToolCall {
//!     tool: "document.save".into(),
//!     risk: "save_file".into(),
//!     args: serde_json::json!({ "path": "report.docm" }),
//! };
//! assert_eq!(before_tool(&ctx, &call), Verdict::Ask(vec!["This file can contain macros.".into()]));
//! ```

mod error;
mod events;
mod rules;

pub use error::HookError;
pub use events::{
    AfterToolCall, BeforeToolCall, Check, SessionEnded, SessionStarted, Verdict, after_tool, before_tool,
    on_after_tool, on_before_tool,
};
pub use rules::{
    ArgMatch, HookEvent, RISK_NAMES, RULES_SCHEMA_VERSION, Rule, RuleAction, RulesFile, RulesPlugin,
    rules_schema,
};
