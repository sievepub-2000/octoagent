use oa_kernel::{Context, KernelError};

/// Asked before a tool runs. `risk` is the serde name of `oa_agent::Risk` (e.g. `save_file`).
#[derive(Debug, Clone, PartialEq)]
pub struct BeforeToolCall {
    pub tool: String,
    pub risk: String,
    pub args: serde_json::Value,
}

/// Asked after a tool ran; answers are notes appended to the tool result.
#[derive(Debug, Clone, PartialEq)]
pub struct AfterToolCall {
    pub tool: String,
    pub risk: String,
    pub args: serde_json::Value,
    pub ok: bool,
}

/// Emitted when a conversation starts (for session summaries and similar hooks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStarted {
    pub session: String,
}

/// Emitted when a conversation ends or is compacted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEnded {
    pub session: String,
}

/// One hook's objection to a tool call. Hooks can only tighten: there is no "allow".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// Ask the user even if the approval policy would not.
    Ask(String),
    /// Do not run the tool; the reason goes back to the model.
    Deny(String),
}

/// All hooks' combined answer: any `Deny` wins, then any `Ask`, otherwise `Allow`.
/// Each carries the reasons of the checks at that level, in hook order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Ask(Vec<String>),
    Deny(Vec<String>),
}

/// Runs every before-tool hook and combines their checks.
pub fn before_tool(ctx: &Context, call: &BeforeToolCall) -> Verdict {
    let checks = ctx.collect::<BeforeToolCall, Check>(call);
    let (mut ask, mut deny) = (Vec::new(), Vec::new());
    for check in checks {
        match check {
            Check::Ask(reason) => ask.push(reason),
            Check::Deny(reason) => deny.push(reason),
        }
    }
    if !deny.is_empty() {
        Verdict::Deny(deny)
    } else if !ask.is_empty() {
        Verdict::Ask(ask)
    } else {
        Verdict::Allow
    }
}

/// Runs every after-tool hook and returns their notes, in hook order.
pub fn after_tool(ctx: &Context, call: &AfterToolCall) -> Vec<String> {
    ctx.collect::<AfterToolCall, String>(call)
}

/// Registers a before-tool hook owned by the plugin of `ctx`.
///
/// # Errors
/// [`KernelError::Inactive`] if that plugin is no longer active.
pub fn on_before_tool(
    ctx: &Context,
    hook: impl Fn(&BeforeToolCall) -> Option<Check> + Send + Sync + 'static,
) -> Result<(), KernelError> {
    ctx.on_query::<BeforeToolCall, Check>(hook)
}

/// Registers an after-tool hook owned by the plugin of `ctx`.
///
/// # Errors
/// [`KernelError::Inactive`] if that plugin is no longer active.
pub fn on_after_tool(
    ctx: &Context,
    hook: impl Fn(&AfterToolCall) -> Option<String> + Send + Sync + 'static,
) -> Result<(), KernelError> {
    ctx.on_query::<AfterToolCall, String>(hook)
}
