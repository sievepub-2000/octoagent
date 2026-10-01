//! The agent task loop (§10.3 / §10.7 / §10.9).
//!
//! [`Conversation`] keeps the transcript between tasks; [`Conversation::run_task`]
//! runs one user request through the model/tool loop with approvals, guards,
//! context compaction and a tool-less wrap-up turn at the step limit.

use std::sync::Arc;
use std::time::Duration;

use oa_llm::{
    ChatDelta, ChatMessage, ChatModel, ChatRequest, ChatResponse, ContentPart, DeltaStream, ToolCall,
};
use tokio_util::sync::CancellationToken;

use crate::context::{History, PromptInputs, clamp_output, system_prompt, wrap_untrusted};
use crate::guard::{GuardConfig, Guards, turn_signature};
use crate::policy::{ApprovalPolicy, Decision, decide};
use crate::registry::ToolRegistry;
use crate::{AgentEvent, FinishReason, ToolContext, ToolError};

/// Summarising the older part of a long conversation (`prompts\agent\compact.md`).
pub static COMPACT: oa_core::prompts::Prompt = oa_core::prompts::Prompt {
    name: "agent/compact",
    about: "长对话压缩成摘要 / summarising the older part of a long conversation",
    default: "You compress an editing session. Keep goals, changes made and where, \
key facts with provenance; mark unsourced numbers (unverified); ≤ 400 words; \
same language as the conversation.",
};

/// The last, tool-less turn when the step limit is reached (`prompts\agent\wrap_up.md`).
pub static WRAP_UP: oa_core::prompts::Prompt = oa_core::prompts::Prompt {
    name: "agent/wrap_up",
    about: "步数用完时的收尾说明 / the closing turn when the tool-step limit is reached",
    default: "[System] The tool-call limit for this request has been reached; no more tools \
may be called. Answer directly from what you have; if the task is unfinished, say what is done \
and what remains.",
};

/// Tunables for one [`Conversation`].
#[derive(Clone, Debug)]
pub struct AgentConfig {
    /// Max tool steps per task before the wrap-up turn (§10.9).
    pub max_steps: u32,
    /// Total history budget in bytes (§10.6: 256 KB).
    pub context_budget_bytes: usize,
    /// Bytes of recent history kept verbatim when compacting (§10.7: 96 KB).
    pub keep_recent_bytes: usize,
    /// Cap for a single tool result (§10.6: 24 KB).
    pub tool_output_max: usize,
    /// Approval strictness (§10.5).
    pub policy: ApprovalPolicy,
    /// "zh-CN" / "en-US" / "follow the user".
    pub reply_language: String,
    /// Extra system prompt from settings.
    pub extra_prompt: Option<String>,
    /// Sampling override for this conversation.
    pub temperature: Option<f32>,
    /// Max output tokens override.
    pub max_output_tokens: Option<u32>,
    /// (name, one-line description) skills offered in the prompt.
    pub skills: Vec<(String, String)>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_steps: 60,
            context_budget_bytes: 256 * 1024,
            keep_recent_bytes: 96 * 1024,
            tool_output_max: 24 * 1024,
            policy: ApprovalPolicy::DangerousOnly,
            reply_language: "follow the user".to_string(),
            extra_prompt: None,
            temperature: None,
            max_output_tokens: None,
            skills: Vec::new(),
        }
    }
}

/// One user request fed into [`Conversation::run_task`].
pub struct TaskInput {
    /// The user's text.
    pub text: String,
    /// PNG images attached to the message.
    pub images_png: Vec<Vec<u8>>,
    /// Docked application, if any.
    pub app: Option<oa_core::AppKind>,
    /// e.g. "Word · 季度报告.docx".
    pub doc_label: Option<String>,
    /// Document structure summary (JSON text).
    pub doc_summary: Option<String>,
    /// Document key used for session grants (§10.5 scope).
    pub scope: String,
    /// ISO date, e.g. "2026-09-12".
    pub today: String,
    /// Current year.
    pub year: i32,
}

/// Everything a task needs from the outside world.
pub struct TaskDeps<M: ChatModel> {
    /// The chat model.
    pub model: Arc<M>,
    /// Tool registry.
    pub registry: Arc<ToolRegistry>,
    /// Session-scoped approvals.
    pub grants: Arc<crate::policy::SessionGrants>,
    /// Pending-approval broker the engine awaits on.
    pub broker: Arc<crate::policy::ApprovalBroker>,
    /// Template context; `step` is replaced with a fresh [`oa_core::StepId`]
    /// for every tool call.
    pub tool_ctx: ToolContext,
}

/// Why/how a task finished.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRunResult {
    /// Whether the task ended normally.
    pub ok: bool,
    /// Final assistant text (may be empty).
    pub text: String,
    /// Terminal reason.
    pub reason: FinishReason,
    /// Tool steps executed.
    pub steps: u32,
}

/// Compact the history when it exceeds the budget (§10.7).
///
/// First stale tool outputs are trimmed; if still over budget, everything older than the recent
/// window — but never the current task, which starts at `task_start` — is replaced by a summary
/// (model-written, 30 s deadline, no tools; mechanical digest on failure). Returns the new index of
/// the current task's first message.
async fn compact_history<M: ChatModel>(
    history: &mut History,
    task_start: usize,
    cfg: &AgentConfig,
    model: &Arc<M>,
    cancel: &CancellationToken,
) -> usize {
    if history.size_bytes() <= cfg.context_budget_bytes {
        return task_start;
    }
    history.truncate_stale_tool_outputs(2, 1024);
    if history.size_bytes() <= cfg.context_budget_bytes {
        return task_start;
    }
    let Some(cut) = history.compaction_point(cfg.keep_recent_bytes, task_start) else {
        // Only the current task is left; it cannot be summarized away.
        return task_start;
    };
    let digest = history.digest_before(cut);
    let mut req_messages = vec![ChatMessage::System(oa_core::prompts::text(&COMPACT).into_owned())];
    req_messages.extend(history.messages[..cut].iter().cloned());
    req_messages.push(ChatMessage::User(vec![ContentPart::Text(
        "Summarize the conversation above as instructed.".to_string(),
    )]));
    let req = ChatRequest {
        messages: req_messages,
        tools: Vec::new(),
        temperature: Some(0.0),
        max_tokens: Some(1024),
    };
    let summary = match tokio::time::timeout(
        Duration::from_secs(30),
        collect_stream(model.stream(req, cancel.child_token()).await, cancel),
    )
    .await
    {
        Ok(Ok(resp)) if !resp.text.trim().is_empty() => resp.text,
        Ok(Ok(_)) => digest,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "summary model failed; using mechanical digest");
            digest
        }
        Err(_) => {
            tracing::warn!("summary model timed out; using mechanical digest");
            digest
        }
    };
    history.replace_before(cut, &summary);
    // `cut` messages became the two-message summary pair.
    task_start - cut + 2
}

/// Lenient tool-argument parsing (§10.3 step 3): plain JSON first, then
/// simple repairs (strip code fences, trailing commas, single-quoted keys).
fn parse_args(raw: &str) -> Result<serde_json::Value, String> {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
        return Ok(v);
    }
    let mut s = raw.trim().to_string();
    if s.starts_with("```") {
        // Strip the opening fence line (``` or ```json) and the closing fence.
        if let Some((_, rest)) = s.split_once('\n') {
            s = rest.to_string();
        } else {
            s = s[3..].to_string();
        }
        if let Some(idx) = s.rfind("```") {
            s.truncate(idx);
        }
        s = s.trim().to_string();
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
        return Ok(v);
    }
    let mut fixed = String::with_capacity(s.len());
    // By character, not by byte: a byte cast to `char` turns every Chinese or accented letter
    // into mojibake, and this path is exactly where models put non-ASCII document text.
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == ',' {
            // Drop a comma whose next non-space character closes the value.
            let rest = s[i + 1..].trim_start();
            if rest.starts_with('}') || rest.starts_with(']') {
                continue;
            }
        } else if c == '\'' {
            // Single-quoted token: convert to a double-quoted JSON string,
            // escaping any double quotes inside (keys and, best-effort,
            // single-quoted string values).
            if let Some(end) = s[i + 1..].find('\'') {
                let tok = &s[i + 1..i + 1 + end];
                let after = s[i + end + 2..].trim_start();
                if after.starts_with(':')
                    || after.starts_with(',')
                    || after.starts_with('}')
                    || after.starts_with(']')
                    || after.is_empty()
                {
                    fixed.push('"');
                    fixed.push_str(&tok.replace('"', "\\\""));
                    fixed.push('"');
                    // Skip the token and its closing quote.
                    let resume = i + end + 2;
                    while chars.clone().next().is_some_and(|(j, _)| j < resume) {
                        chars.next();
                    }
                    continue;
                }
            }
        }
        fixed.push(c);
    }
    serde_json::from_str::<serde_json::Value>(&fixed).map_err(|e| format!("{e}; resend the call"))
}

/// Compact one-line JSON of the arguments for the approval card (≤ 400 chars).
fn compact_args_json(v: &serde_json::Value) -> String {
    let s = serde_json::to_string(v).unwrap_or_else(|_| v.to_string());
    if s.chars().count() <= 400 {
        s.to_string()
    } else {
        s.chars().take(400).collect()
    }
}

/// Missing required fields of `schema` given the parsed `args`.
fn missing_required(schema: &serde_json::Value, args: &serde_json::Value) -> Vec<String> {
    let Some(req) = schema.get("required").and_then(|r| r.as_array()) else {
        return Vec::new();
    };
    req.iter()
        .filter_map(|r| r.as_str())
        .filter(|k| args.get(*k).is_none())
        .map(str::to_string)
        .collect()
}

/// Drain a delta stream without forwarding events (summary requests).
async fn collect_stream(
    stream: Result<DeltaStream, oa_llm::LlmError>,
    cancel: &CancellationToken,
) -> Result<ChatResponse, oa_llm::LlmError> {
    collect_stream_inner(stream?, cancel, None).await
}

/// Like [`collect_stream`] but also emits Text/Reasoning events.
async fn collect_stream_with_events(
    stream: DeltaStream,
    cancel: &CancellationToken,
    events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
) -> Result<ChatResponse, oa_llm::LlmError> {
    collect_stream_inner(stream, cancel, Some(events)).await
}

async fn collect_stream_inner(
    stream: DeltaStream,
    cancel: &CancellationToken,
    events: Option<&tokio::sync::mpsc::UnboundedSender<AgentEvent>>,
) -> Result<ChatResponse, oa_llm::LlmError> {
    use futures_util::StreamExt;
    let mut stream = stream;
    let mut resp = ChatResponse::default();
    let mut partial: Vec<(String, String, String)> = Vec::new();
    loop {
        if cancel.is_cancelled() {
            return Err(oa_llm::LlmError::Cancelled);
        }
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            item = stream.next() => item,
        };
        let Some(item) = next else { break };
        let delta = item?;
        match &delta {
            ChatDelta::Text(t) => {
                if let Some(tx) = events {
                    let _ = tx.send(AgentEvent::Text(t.clone()));
                }
                resp.text.push_str(t);
            }
            ChatDelta::Reasoning(t) => {
                if let Some(tx) = events {
                    let _ = tx.send(AgentEvent::Reasoning(t.clone()));
                }
                resp.reasoning.push_str(t);
            }
            ChatDelta::ToolCallStart { index, id, name } => {
                if let Some(slot) = oa_llm::tool_slot(&mut partial, *index) {
                    if !id.is_empty() {
                        slot.0 = id.clone();
                    }
                    if !name.is_empty() {
                        slot.1 = name.clone();
                    }
                }
            }
            ChatDelta::ToolCallArgs { index, fragment } => {
                if let Some(slot) = oa_llm::tool_slot(&mut partial, *index) {
                    slot.2.push_str(fragment);
                }
            }
            ChatDelta::Usage(u) => resp.usage = u.clone(),
            ChatDelta::Done(s) => resp.stop = Some(s.clone()),
        }
    }
    resp.tool_calls = oa_llm::finish_tool_calls(partial);
    Ok(resp)
}

/// One conversation (per session). Keeps history across tasks so follow-ups
/// work.
pub struct Conversation {
    history: History,
    cfg: AgentConfig,
}

impl Conversation {
    /// New conversation with the given config and empty history.
    pub fn new(cfg: AgentConfig) -> Self {
        Self {
            history: History::new(),
            cfg,
        }
    }

    /// Restore a persisted transcript; only applies to an empty history and
    /// drops a trailing unanswered user message (the loop would misfire on it).
    pub fn restore(&mut self, messages: Vec<ChatMessage>) {
        if !self.history.messages.is_empty() {
            return;
        }
        let mut msgs = messages;
        while matches!(msgs.last(), Some(ChatMessage::User(_))) {
            msgs.pop();
        }
        self.history.messages = msgs;
    }

    /// The current transcript (system prompt excluded).
    pub fn history(&self) -> &[ChatMessage] {
        &self.history.messages
    }

    /// Replace the config (settings changed mid-session).
    pub fn set_config(&mut self, cfg: AgentConfig) {
        self.cfg = cfg;
    }

    /// Run one user task through the model/tool loop.
    pub async fn run_task<M: ChatModel>(
        &mut self,
        input: TaskInput,
        deps: &TaskDeps<M>,
        cancel: CancellationToken,
        events: tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    ) -> AgentRunResult {
        let cfg = self.cfg.clone();
        let mut guards = Guards::new(GuardConfig {
            max_steps: cfg.max_steps,
            ..Default::default()
        });
        let mut wrap_up = false;
        let mut steps: u32 = 0;

        // The task's user message goes in first, so compaction can protect it.
        let mut task_start = self.history.messages.len();
        let mut parts: Vec<ContentPart> = Vec::new();
        if !input.text.is_empty() {
            parts.push(ContentPart::Text(input.text.clone()));
        }
        for img in &input.images_png {
            parts.push(ContentPart::ImagePng(img.clone()));
        }
        self.history.messages.push(ChatMessage::User(parts));

        loop {
            if cancel.is_cancelled() {
                return self.finish_cancelled(deps, &events, task_start, steps);
            }

            task_start = compact_history(&mut self.history, task_start, &cfg, &deps.model, &cancel).await;

            let sys = system_prompt(&PromptInputs {
                today: &input.today,
                year: input.year,
                reply_language: &cfg.reply_language,
                app: input.app,
                doc_label: input.doc_label.as_deref(),
                doc_summary: input.doc_summary.as_deref(),
                skills: &cfg.skills,
                extra: cfg.extra_prompt.as_deref(),
            });
            let mut messages = Vec::with_capacity(self.history.messages.len() + 2);
            messages.push(ChatMessage::System(sys));
            messages.extend(self.history.messages.iter().cloned());
            if wrap_up {
                messages.push(ChatMessage::User(vec![ContentPart::Text(
                    oa_core::prompts::text(&WRAP_UP).into_owned(),
                )]));
            }
            let tools = if wrap_up {
                Vec::new()
            } else {
                deps.registry.specs(input.app)
            };
            let req = ChatRequest {
                messages,
                tools,
                temperature: cfg.temperature,
                max_tokens: cfg.max_output_tokens,
            };

            let stream = match deps.model.stream(req, cancel.child_token()).await {
                Ok(s) => s,
                Err(oa_llm::LlmError::Cancelled) => {
                    return self.finish_cancelled(deps, &events, task_start, steps);
                }
                Err(e) => return self.fail_model(&events, &e, task_start, steps),
            };
            let resp = match collect_stream_with_events(stream, &cancel, &events).await {
                Ok(r) => r,
                Err(oa_llm::LlmError::Cancelled) => {
                    return self.finish_cancelled(deps, &events, task_start, steps);
                }
                Err(e) => return self.fail_model(&events, &e, task_start, steps),
            };
            let _ = events.send(AgentEvent::Usage {
                prompt_tokens: resp.usage.prompt_tokens,
                completion_tokens: resp.usage.completion_tokens,
                ttft_ms: resp.ttft_ms,
            });

            // No tool calls (or a wrap-up turn, where tools are not allowed) → final answer.
            if resp.tool_calls.is_empty() || wrap_up {
                let text = if resp.text.trim().is_empty() {
                    "(completed tool actions; no text reply)".to_string()
                } else {
                    resp.text.clone()
                };
                self.history.messages.push(ChatMessage::Assistant {
                    text: text.clone(),
                    tool_calls: Vec::new(),
                });
                let _ = events.send(AgentEvent::Finished {
                    ok: true,
                    text: text.clone(),
                    reason: FinishReason::Answered,
                });
                return AgentRunResult {
                    ok: true,
                    text,
                    reason: FinishReason::Answered,
                    steps,
                };
            }

            // A turn identical to the previous ones stops *before* its calls run again.
            let calls: Vec<(String, String)> = resp
                .tool_calls
                .iter()
                .map(|c| (c.name.clone(), c.arguments.clone()))
                .collect();
            if let Some(trip) = guards.on_turn_start(&turn_signature(&resp.text, &calls)) {
                return self.finish_tripped(&events, &trip, steps);
            }
            self.history.messages.push(ChatMessage::Assistant {
                text: resp.text.clone(),
                tool_calls: resp.tool_calls.clone(),
            });

            let mut all_failed = true;
            let mut stop: Option<CallOutcome> = None;
            for call in &resp.tool_calls {
                let outcome = if cancel.is_cancelled() {
                    CallOutcome::Cancelled
                } else {
                    self.execute_tool(call, &input, deps, &cfg, &mut guards, &events, &cancel)
                        .await
                };
                match outcome {
                    CallOutcome::Done { ok } => {
                        steps += 1;
                        all_failed &= !ok;
                    }
                    other => {
                        stop = Some(other);
                        break;
                    }
                }
            }
            // Every call of an assistant turn needs an answer, or the next request is rejected by
            // OpenAI-compatible servers; calls that never ran get a note saying why.
            let note = match &stop {
                Some(CallOutcome::Cancelled) => "Not run: the user stopped the task.",
                Some(CallOutcome::StepLimited) => {
                    "Not run: the tool-step limit for this request was reached."
                }
                Some(CallOutcome::Tripped(_)) => "Not run: the task was stopped by a safety guard.",
                _ => "",
            };
            self.answer_unanswered(&resp.tool_calls, note);
            match stop {
                Some(CallOutcome::Cancelled) => {
                    return self.finish_cancelled(deps, &events, task_start, steps);
                }
                Some(CallOutcome::Tripped(trip)) => return self.finish_tripped(&events, &trip, steps),
                Some(CallOutcome::StepLimited) => wrap_up = true,
                _ => {}
            }
            let count = u32::try_from(resp.tool_calls.len()).unwrap_or(u32::MAX);
            if let Some(trip) = guards.on_turn_end(count, all_failed) {
                return self.finish_tripped(&events, &trip, steps);
            }
        }
    }

    /// Execute one tool call end-to-end; the result goes into history.
    #[allow(clippy::too_many_arguments)] // the loop's whole state; bundling it would only rename it
    async fn execute_tool<M: ChatModel>(
        &mut self,
        call: &ToolCall,
        input: &TaskInput,
        deps: &TaskDeps<M>,
        cfg: &AgentConfig,
        guards: &mut Guards,
        events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> CallOutcome {
        let step = oa_core::StepId::new();
        let args = match parse_args(&call.arguments) {
            Ok(v) => {
                guards.on_parse_success();
                v
            }
            Err(e) => {
                self.push_tool_result(&call.id, &format!("ERROR: arguments are not valid JSON: {e}"));
                return guards
                    .on_parse_failure()
                    .map_or(CallOutcome::Done { ok: false }, CallOutcome::Tripped);
            }
        };
        let Some(tool) = deps.registry.get(&call.name) else {
            let names = deps.registry.names(input.app).join(", ");
            self.push_tool_result(
                &call.id,
                &format!("ERROR: unknown tool `{}`. Available tools: {names}", call.name),
            );
            return guards
                .on_unknown_tool()
                .map_or(CallOutcome::Done { ok: false }, CallOutcome::Tripped);
        };
        guards.on_known_tool();
        let missing = missing_required(&tool.schema(), &args);
        if !missing.is_empty() {
            self.push_tool_result(
                &call.id,
                &format!("ERROR: missing required field(s): {}", missing.join(", ")),
            );
            return CallOutcome::Done { ok: false };
        }

        // Approval (§10.5).
        let risk = tool.risk(&args);
        let title = tool.title(&args);
        let scope = match tool.approval_scope(&args) {
            Some(narrow) => format!("{}#{}:{narrow}", input.scope, tool.name()),
            None => input.scope.clone(),
        };
        if decide(cfg.policy, risk, deps.grants.is_granted(risk, &scope)) == Decision::Ask {
            let (request_id, rx) = deps.broker.request();
            let _ = events.send(AgentEvent::ApprovalNeeded {
                request_id,
                step,
                title: title.clone(),
                detail: compact_args_json(&args),
                risk,
            });
            let decision = tokio::select! {
                biased;
                () = cancel.cancelled() => return CallOutcome::Cancelled,
                r = rx => r,
            };
            match decision {
                Ok(oa_core::bus::ApprovalDecision::AllowOnce) => {}
                Ok(oa_core::bus::ApprovalDecision::AllowForSession) => deps.grants.grant(risk, &scope),
                // A dropped request (`cancel_all`) counts as a denial, as the broker documents.
                Ok(oa_core::bus::ApprovalDecision::Deny) | Err(_) => {
                    self.push_tool_result(
                        &call.id,
                        "The user denied this action. Do not retry it; adjust the plan or ask the user.",
                    );
                    return CallOutcome::Done { ok: false };
                }
            }
        }

        if guards.on_step().is_some() {
            return CallOutcome::StepLimited;
        }
        // Logged before the call too: a call that never returns (a hung Office) is then still
        // attributable to its tool and arguments.
        tracing::info!(step = ?step, tool = tool.name(), args = %call.arguments.chars().take(300).collect::<String>(), "tool start");
        let _ = events.send(AgentEvent::ToolStarted {
            step,
            tool: tool.name().to_string(),
            title: title.clone(),
            risk,
        });
        let mut ctx = deps.tool_ctx.clone();
        ctx.step = step;
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                // Tell a running Office write to stop at its next beat, too.
                ctx.control.cancel();
                Err(ToolError::Cancelled)
            }
            r = tool.run(&ctx, args) => r,
        };
        let (ok, mut content, summary, undo) = match result {
            Ok(out) => {
                let content = clamp_output(&out.content, cfg.tool_output_max);
                let content = if tool.untrusted() {
                    wrap_untrusted(tool.name(), &content)
                } else {
                    content
                };
                (true, content, out.summary, out.undo)
            }
            Err(ToolError::Cancelled) => {
                let _ = events.send(AgentEvent::ToolFinished {
                    step,
                    ok: false,
                    summary: String::new(),
                    undo: None,
                });
                return CallOutcome::Cancelled;
            }
            Err(ToolError::InvalidArgs(m) | ToolError::Retryable(m)) => {
                (false, format!("ERROR: {m}"), m, None)
            }
            Err(ToolError::Fatal(m)) => (false, format!("FATAL: {m}"), m, None),
            Err(ToolError::Denied) => (false, "ERROR: denied by user".to_string(), String::new(), None),
        };
        // One line per call in the local log, arguments shortened (they may carry document text):
        // enough to see which target an edit used when a result looks wrong afterwards.
        tracing::info!(
            step = ?step,
            tool = tool.name(),
            ok,
            summary = %summary.chars().take(200).collect::<String>(),
            "tool call"
        );
        if let Some(hint) = guards.on_tool_result(tool.name(), &call.arguments, ok) {
            content.push('\n');
            content.push_str(&hint);
        }
        self.push_tool_result(&call.id, &content);
        let _ = events.send(AgentEvent::ToolFinished {
            step,
            ok,
            summary,
            undo,
        });
        CallOutcome::Done { ok }
    }

    fn push_tool_result(&mut self, call_id: &str, content: &str) {
        self.history.messages.push(ChatMessage::Tool {
            call_id: call_id.to_string(),
            content: content.to_string(),
        });
    }

    /// Give every call of the last assistant turn that has no result yet the `note` as its result.
    fn answer_unanswered(&mut self, calls: &[ToolCall], note: &str) {
        for call in calls {
            let answered = self
                .history
                .messages
                .iter()
                .rev()
                .any(|m| matches!(m, ChatMessage::Tool { call_id, .. } if *call_id == call.id));
            if !answered {
                self.push_tool_result(&call.id, note);
            }
        }
    }

    /// The user stopped the task. What already happened stays in the history (the document may have
    /// changed); a request that never got any answer is removed so it is not re-read next time.
    fn finish_cancelled<M: ChatModel>(
        &mut self,
        deps: &TaskDeps<M>,
        events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
        task_start: usize,
        steps: u32,
    ) -> AgentRunResult {
        if self.history.messages.len() == task_start + 1 {
            self.history.messages.truncate(task_start);
        }
        deps.tool_ctx.control.cancel();
        let _ = events.send(AgentEvent::Finished {
            ok: false,
            text: String::new(),
            reason: FinishReason::Cancelled,
        });
        AgentRunResult {
            ok: false,
            text: String::new(),
            reason: FinishReason::Cancelled,
            steps,
        }
    }

    fn finish_tripped(
        &self,
        events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
        trip: &crate::guard::GuardTrip,
        steps: u32,
    ) -> AgentRunResult {
        let text = guard_message(trip);
        let _ = events.send(AgentEvent::Finished {
            ok: false,
            text: text.clone(),
            reason: FinishReason::GuardTripped,
        });
        AgentRunResult {
            ok: false,
            text,
            reason: FinishReason::GuardTripped,
            steps,
        }
    }

    /// Model failure: roll the transcript back to before this task's user message (so a retry
    /// starts clean) and report the error.
    fn fail_model(
        &mut self,
        events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
        e: &oa_llm::LlmError,
        task_start: usize,
        steps: u32,
    ) -> AgentRunResult {
        tracing::error!(error = %e, "model request failed");
        self.history.messages.truncate(task_start);
        let text = format!("Model error: {e}");
        let _ = events.send(AgentEvent::Finished {
            ok: false,
            text: text.clone(),
            reason: FinishReason::Error,
        });
        AgentRunResult {
            ok: false,
            text,
            reason: FinishReason::Error,
            steps,
        }
    }
}

/// Human-readable reason for a guard trip (§10.9).
fn guard_message(trip: &crate::guard::GuardTrip) -> String {
    use crate::guard::GuardTrip as G;
    match trip {
        G::IdenticalTurns => "Stopped: the same turn repeated three times in a row.",
        G::AllErrorTurns => "Stopped: every tool call failed in too many consecutive turns.",
        G::ParseFailures => "Stopped: tool arguments could not be parsed three times in a row.",
        G::UnknownTools => "Stopped: unknown tools were called three times in a row.",
        G::StepLimit => "Stopped: the tool-step limit for this task was reached.",
    }
    .to_string()
}

/// Result of handling one tool call inside the loop.
enum CallOutcome {
    /// Call finished (result already in history).
    Done { ok: bool },
    /// The user stopped the task.
    Cancelled,
    /// The step limit tripped; the loop continues with a tool-less wrap-up turn.
    StepLimited,
    /// A guard stopped the task.
    Tripped(crate::guard::GuardTrip),
}

#[cfg(test)]
mod parse_args_tests {
    use super::parse_args;

    #[test]
    fn repairs_keep_non_ascii_text_intact() {
        let v = parse_args("{'text': \"季度报告 – café\", \"n\": 1,}").expect("repaired");
        assert_eq!(v["text"], "季度报告 – café");
        assert_eq!(v["n"], 1);
    }
}
