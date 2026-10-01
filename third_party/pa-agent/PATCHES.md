# Local changes to the vendored pa-agent

1. **`proxy.rs` removed** (and its `pub mod`). It is the HTTP proxy transport of prime-agent's
   daemon and needs `reqwest 0.12` with rustls; OctoAgent streams through its own `oa-llm`.
2. **`AgentTool::validates_arguments`** (default `true`). A tool that returns `false` receives its
   arguments without the built-in JSON-Schema check: OctoAgent repairs malformed arguments and
   reports missing fields in its own words, in `before_tool_call`.
3. **`AgentLoopConfig::unknown_tool_message`** (default `None`). When set, its text is the error
   result of a call to a tool that does not exist (OctoAgent lists the available tools there).
4. Cargo metadata: explicit version/edition/license instead of prime-agent's workspace
   inheritance; dependencies from OctoAgent's workspace; `serde_json` without `preserve_order`
   (enabling it would change JSON key order across all of OctoAgent through feature unification).
