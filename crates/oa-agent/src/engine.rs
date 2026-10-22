//! The agent task loop (§10.3 / §10.7 / §10.9).
//!
//! [`Conversation`] keeps the transcript between tasks; [`Conversation::run_task`] runs one user
//! request through the loop of prime-agent (`pa-agent`, vendored in `third_party/pa-agent`, engine
//! decision 2026-10-01). OctoAgent's office policy hangs on the loop's hooks: approvals, argument
//! repair and guards before each call, the same-failure hint after it, the turn guards and the
//! step limit after each turn, compaction before each model call, and messages the user types
//! while the task runs ([`Steering`]). A tool-less wrap-up turn follows the step limit.

use std::sync::Arc;
use std::time::Duration;

use oa_llm::{ChatDelta, ChatMessage, ChatModel, ChatRequest, ChatResponse, ContentPart, DeltaStream};
use tokio_util::sync::CancellationToken;

use crate::context::{History, PromptInputs, SystemPrompt};
use crate::guard::{GuardConfig, Guards, turn_signature};
use crate::pinned::{ABANDONED_HEADING, Attempt, AttemptKind, AttemptLedger, Pinned, PinnedState, Recorder};
use crate::policy::{ApprovalPolicy, Decision, decide};
use crate::registry::ToolRegistry;
use crate::{AgentEvent, FinishReason, ToolContext, ToolError};

/// Summarising the older part of a long conversation (`prompts\agent\compact.md`).
pub static COMPACT: oa_core::prompts::Prompt = oa_core::prompts::Prompt {
    name: "agent/compact",
    about: "长对话压缩成摘要 / summarising the older part of a long conversation",
    default: "You compress the older part of an editing session so the work can go on without it. Write in the conversation's language, at most 450 words (about 800 Chinese characters), under these five headings, each kept exactly as written here in English:
## Requests
What the user asked for that still matters and any refinement of the conversation goal (the goal itself is kept separately).
## Done
Every change made, with where (document, heading or paragraph, sheet and range, slide) and how (tool or method).
## Facts
Names, numbers and decisions with their source; mark numbers that have no source (unverified).
## Tried and abandoned
Each approach that was tried and given up, one line each: \"- what was tried → why it failed or was dropped\" (the error, the user's refusal or undo, a wrong result). Keep every item of an earlier summary's \"Tried and abandoned\" section that still applies. Write \"- none\" if nothing was abandoned.
## Next
What remains to be done.",
};

/// The last, tool-less turn when the step limit is reached (`prompts\agent\wrap_up.md`).
pub static WRAP_UP: oa_core::prompts::Prompt = oa_core::prompts::Prompt {
    name: "agent/wrap_up",
    about: "步数用完时的收尾说明 / the closing turn when the tool-step limit is reached",
    default: "[System] The tool-call limit for this request has been reached; no more tools \
may be called. Answer directly from what you have; if the task is unfinished, say what is done \
and what remains.",
};

/// One more tool-less turn when the final answer says a window is open that the user closed
/// while the task was held (`prompts\agent\closed_window.md`; `{window}` is its title).
pub static CLOSED_WINDOW: oa_core::prompts::Prompt = oa_core::prompts::Prompt {
    name: "agent/closed_window",
    about: "回答里说已关闭的窗口还开着时的更正 / correcting an answer that calls a closed window open",
    default: "[System] The user closed \"{window}\" while the task ran; it is not open now. Your \
answer says it is open. Write your final answer again without saying it is open: say what was \
done, and that the window was closed where that matters. Do not call tools.",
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
    /// Offer `task.set_goal` / `task.update_goal` (the chat conversation; not batch sub-agents).
    pub goal_tools: bool,
    /// How long a summary of older messages may take before the mechanical digest is used.
    pub summary_deadline: Duration,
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
            goal_tools: true,
            summary_deadline: Duration::from_secs(60),
        }
    }
}

/// One user request fed into [`Conversation::run_task`].
#[derive(Default)]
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
    /// Title of the docked window ("无标题 - 画图"), when one is docked.
    pub window: Option<String>,
    /// With nothing docked: the windows open on the desktop ("title (program)"), the one in
    /// front first.
    pub desktop: Vec<String>,
    /// The user's real Desktop and Documents ([`crate::context::user_folders`]).
    pub folders: Option<String>,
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
    /// Held by the host when the user interrupts the task (see [`crate::hold`]).
    pub hold: crate::hold::TaskHold,
    /// The permission mode the user may switch while the task runs; when empty, `cfg.policy`.
    pub live_policy: crate::policy::LivePolicy,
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

/// A compaction that happened: how many leading messages the summary stands for, and the summary.
struct Compacted {
    cut: usize,
    summary: String,
    model_written: bool,
}

/// Whether `m` is the user half of a summary pair.
fn is_summary(m: &ChatMessage) -> bool {
    matches!(m, ChatMessage::User(parts)
        if matches!(parts.first(), Some(ContentPart::Text(t)) if t.starts_with("[Summary of earlier conversation]")))
}

/// Compact the history when it exceeds the budget (§10.7).
///
/// First stale tool outputs are trimmed; if still over budget, everything older than the recent
/// window — but never the current task, which starts at `task_start` — is replaced by a summary
/// (model-written within `cfg.summary_deadline`, no tools; mechanical digest on failure). The
/// summary always ends with the "Tried and abandoned" section ([`with_abandoned`]).
async fn compact_history<M: ChatModel>(
    history: &mut History,
    task_start: usize,
    cfg: &AgentConfig,
    model: &Arc<M>,
    cancel: &CancellationToken,
    pinned: &PinnedState,
) -> Option<Compacted> {
    if history.size_bytes() <= cfg.context_budget_bytes {
        return None;
    }
    history.truncate_stale_tool_outputs(2, 1024);
    if history.size_bytes() <= cfg.context_budget_bytes {
        return None;
    }
    // None: only the current task is left; it cannot be summarized away.
    let cut = history.compaction_point(cfg.keep_recent_bytes, task_start)?;
    // Only the previous summary pair would go: summarizing it again gains nothing.
    if cut <= 2 && history.messages.first().is_some_and(is_summary) {
        return None;
    }
    let digest = history.digest_before(cut);
    let req = summary_request(&history.messages[..cut], pinned);
    let (summary, model_written) = match tokio::time::timeout(
        cfg.summary_deadline,
        collect_stream(model.stream(req, cancel.child_token()).await, cancel),
    )
    .await
    {
        Ok(Ok(resp)) if !resp.text.trim().is_empty() => (resp.text, true),
        Ok(Ok(_)) => (digest, false),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "summary model failed; using mechanical digest");
            (digest, false)
        }
        Err(_) => {
            tracing::warn!("summary model timed out; using mechanical digest");
            (digest, false)
        }
    };
    let summary = with_skills(
        with_abandoned(summary, &pinned.abandoned),
        &history.messages[..cut],
    );
    history.replace_before(cut, &summary);
    tracing::info!(cut, bytes = summary.len(), model_written, "history compacted");
    Some(Compacted {
        cut,
        summary,
        model_written,
    })
}

/// A summary that lacks the "Tried and abandoned" section gets it from the ledger (or "- none"),
/// so the section survives an edited compaction prompt, a small model and the mechanical digest.
#[must_use]
pub fn with_abandoned(summary: String, ledger: &AttemptLedger) -> String {
    if summary
        .lines()
        .any(|l| l.trim_start().starts_with(ABANDONED_HEADING))
    {
        return summary;
    }
    let body = if ledger.is_empty() {
        "- none".to_owned()
    } else {
        ledger.render(crate::pinned::LEDGER_RENDER_BYTES)
    };
    format!("{}\n\n{ABANDONED_HEADING}\n{body}", summary.trim_end())
}

/// Heading of the summary section naming the skills loaded before the cut.
pub const SKILLS_HEADING: &str = "## Skills in use";
const SKILLS_LINE: &str = "- load again with skill.load before relying on them: ";
/// Images whose pictures the transcript keeps between tasks (older ones become `[image]`).
const KEEP_IMAGES: usize = 2;

/// Skills loaded with `skill.load` in `older` (also those an earlier summary named): their
/// instructions go with the cut, so the summary names them and the model loads them again
/// instead of working from a vague memory of them.
fn loaded_skills(older: &[ChatMessage]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut add = |n: &str| {
        let n = n.trim();
        if !n.is_empty() && !names.iter().any(|x| x == n) {
            names.push(n.to_owned());
        }
    };
    for m in older {
        match m {
            ChatMessage::Assistant { tool_calls, .. } => {
                for c in tool_calls.iter().filter(|c| c.name == "skill.load") {
                    if let Some(n) = crate::pa_bridge::args_value(&c.arguments)
                        .get("name")
                        .and_then(|v| v.as_str())
                    {
                        add(n);
                    }
                }
            }
            ChatMessage::User(parts) => {
                for p in parts {
                    if let ContentPart::Text(t) = p {
                        for l in t.lines().filter_map(|l| l.strip_prefix(SKILLS_LINE)) {
                            l.split(", ").for_each(&mut add);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    names
}

/// `summary` with the [`SKILLS_HEADING`] section when skills were loaded before the cut.
fn with_skills(summary: String, older: &[ChatMessage]) -> String {
    let names = loaded_skills(older);
    if names.is_empty() {
        return summary;
    }
    format!(
        "{}\n\n{SKILLS_HEADING}\n{SKILLS_LINE}{}",
        summary.trim_end(),
        names.join(", ")
    )
}

/// The model request that summarizes `older` with the compaction prompt, told about the goal
/// (kept separately) and the failures OctoAgent recorded.
fn summary_request(older: &[ChatMessage], pinned: &PinnedState) -> ChatRequest {
    let mut messages = vec![ChatMessage::System(oa_core::prompts::text(&COMPACT).into_owned())];
    messages.extend(older.iter().cloned());
    let mut ask =
        "Summarize the conversation above as instructed. Keep the five headings exactly as written in the instructions."
            .to_string();
    if let Some(goal) = &pinned.goal {
        let objective: String = goal.objective.chars().take(300).collect();
        ask.push_str(&format!(
            "\nThe conversation goal is kept separately (do not restate it): {objective}"
        ));
    }
    if !pinned.abandoned.is_empty() {
        ask.push_str("\nFailures OctoAgent recorded (put the ones that still matter under \"## Tried and abandoned\"):\n");
        ask.push_str(&pinned.abandoned.render(1500));
    }
    messages.push(ChatMessage::User(vec![ContentPart::Text(ask)]));
    ChatRequest {
        messages,
        tools: Vec::new(),
        temperature: Some(0.0),
        max_tokens: Some(1536),
    }
}

/// Summarize the older part of a saved conversation ahead of time (D1, run by the guard's
/// upkeep worker while OctoAgent is idle): when the whole conversation is over
/// `cfg.context_budget_bytes`, everything before the newest `cfg.keep_recent_bytes` is summarized
/// with the compaction prompt, so reopening it does not wait for the model in the middle of the
/// next task. Returns how many leading messages the summary stands for, and the summary; `None`
/// when the conversation fits or the model gave nothing usable (no mechanical digest is kept:
/// in-task compaction still has that fallback).
pub async fn summarize_conversation<M: ChatModel>(
    messages: &[ChatMessage],
    cfg: &AgentConfig,
    model: &Arc<M>,
    pinned: &PinnedState,
    cancel: &CancellationToken,
) -> Option<(usize, String)> {
    let mut history = History {
        messages: messages.to_vec(),
    };
    if history.size_bytes() <= cfg.context_budget_bytes {
        return None;
    }
    history.truncate_stale_tool_outputs(2, 1024);
    if history.size_bytes() <= cfg.context_budget_bytes {
        return None;
    }
    let cut = history.compaction_point(cfg.keep_recent_bytes, history.messages.len())?;
    let req = summary_request(&history.messages[..cut], pinned);
    // In the background: no user is waiting, a slow local model gets its time.
    match tokio::time::timeout(
        Duration::from_secs(180),
        collect_stream(model.stream(req, cancel.child_token()).await, cancel),
    )
    .await
    {
        Ok(Ok(resp)) if !resp.text.trim().is_empty() && resp.stop != Some(oa_llm::StopReason::MaxTokens) => {
            Some((
                cut,
                with_skills(
                    with_abandoned(resp.text, &pinned.abandoned),
                    &history.messages[..cut],
                ),
            ))
        }
        Ok(Ok(_)) => None,
        Ok(Err(e)) => {
            tracing::info!(error = %e, "conversation summary not made");
            None
        }
        Err(_) => {
            tracing::info!("conversation summary timed out");
            None
        }
    }
}

/// A saved conversation with a stored summary applied: its first `cut` messages replaced by the
/// summary pair, exactly as compaction would have done. Unchanged when `cut` does not fit.
#[must_use]
pub fn with_summary(messages: Vec<ChatMessage>, cut: usize, summary: &str) -> Vec<ChatMessage> {
    if cut == 0 || cut > messages.len() || summary.trim().is_empty() {
        return messages;
    }
    let mut history = History { messages };
    history.replace_before(cut, summary);
    history.messages
}

/// Lenient tool-argument parsing (§10.3 step 3): plain JSON first, then
/// simple repairs (strip code fences, trailing commas, single-quoted keys).
pub(crate) fn parse_args(raw: &str) -> Result<serde_json::Value, String> {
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

/// Messages the user typed while a task runs (steering, §10.3): handed to the model after the
/// current turn instead of waiting for the task to end.
#[derive(Clone, Default)]
pub struct Steering(Arc<std::sync::Mutex<Vec<String>>>);

impl Steering {
    /// Queue a message for the running task (or the next one, when none runs).
    pub fn push(&self, text: impl Into<String>) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(text.into());
    }

    /// Take what is queued (the loop does this between turns; the host after a task, for
    /// messages that arrived too late to join it).
    pub fn drain(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// How many messages wait to be read.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Nothing waits to be read.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One conversation (per session). Keeps history across tasks so follow-ups
/// work.
pub struct Conversation {
    history: History,
    cfg: AgentConfig,
    steering: Steering,
    /// The goal and the abandoned approaches (kept by the host across resets).
    pinned: Pinned,
    /// Tasks run in this conversation (numbers the ledger entries).
    tasks: u32,
    /// The pinned generation of the task running now.
    generation: u64,
}

/// The system prompt of a running task, with the pinned state as it is now: rendered again only
/// when what it shows changed (the goal) or after a compaction, so the provider's prefix cache
/// keeps working through progress notes and new ledger entries.
struct LivePrompt {
    base: SystemPrompt,
    pinned: Pinned,
    epoch: std::sync::atomic::AtomicU64,
    cache: std::sync::Mutex<Option<(u64, u64, String)>>,
}

impl LivePrompt {
    fn current(&self) -> String {
        let key = (
            self.pinned.revision(),
            self.epoch.load(std::sync::atomic::Ordering::SeqCst),
        );
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((r, e, text)) = cache.as_ref()
            && (*r, *e) == key
        {
            return text.clone();
        }
        let text = self.base.render(&self.pinned.snapshot());
        *cache = Some((key.0, key.1, text.clone()));
        text
    }

    fn bump_epoch(&self) {
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The compaction of the running task's transcript, kept so every turn applies the same one
/// (pa-agent's context only grows; the summary replaces its first `cut` messages).
#[derive(Clone, Default)]
struct Compaction {
    cut: usize,
    summary: String,
}

/// The checks every tool call passes before it runs, whether the model asked for it directly or a
/// script did (`script.run`): the task's guards and step limit, argument repair, required fields,
/// the tool's own argument check ([`crate::Tool::check`]) and the approval of §10.5.
pub(crate) struct Gate {
    state: Arc<std::sync::Mutex<TaskState>>,
    registry: Arc<ToolRegistry>,
    grants: Arc<crate::policy::SessionGrants>,
    broker: Arc<crate::policy::ApprovalBroker>,
    events: tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    /// The policy the task started with, and the one the user switched to since (chat bar).
    policy: ApprovalPolicy,
    live_policy: crate::policy::LivePolicy,
    scope_base: String,
    /// Tools offered in this task (a script may not reach past them).
    offered: std::collections::HashSet<&'static str>,
    /// Denied calls go into the conversation's ledger.
    recorder: Option<Recorder>,
    /// What the user wrote in this conversation (`focus::unasked`).
    asked: String,
    /// Held by the host when the user interrupts the task.
    hold: crate::hold::TaskHold,
}

impl Gate {
    /// The approval policy in force for the next call: a switch in the chat bar applies at once.
    fn policy(&self) -> ApprovalPolicy {
        self.live_policy.get().unwrap_or(self.policy)
    }

    /// Names of the tools this task offers (what a script may call).
    pub(crate) fn tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.offered.iter().map(|n| (*n).to_owned()).collect();
        names.sort();
        names
    }

    /// Admit one call: the tool and its step plan, or the text the caller gets instead of a run.
    pub(crate) async fn admit(
        &self,
        name: &str,
        args: &serde_json::Value,
    ) -> Result<(Arc<dyn crate::Tool>, crate::pa_bridge::StepPlan), String> {
        if let Some(note) = self.hold.wait().await {
            return Err(note);
        }
        {
            let mut st = lock_state(&self.state);
            if st.tripped.is_some() {
                return Err("Not run: the task was stopped by a safety guard.".into());
            }
            if st.wrap_up {
                return Err("Not run: the tool-step limit for this request was reached.".into());
            }
            // Arguments that could not even be repaired.
            if let serde_json::Value::String(raw) = args {
                let why = parse_args(raw).err().unwrap_or_default();
                if let Some(trip) = st.guards.on_parse_failure() {
                    st.tripped = Some(trip);
                }
                return Err(format!("ERROR: arguments are not valid JSON: {why}"));
            }
            st.guards.on_parse_success();
        }
        let tool = self
            .registry
            .get(name)
            .filter(|t| self.offered.contains(t.name()))
            .ok_or_else(|| format!("ERROR: unknown tool `{name}`"))?;
        lock_state(&self.state).guards.on_known_tool();
        // Values sent as strings take the schema's types: risk, title and run all see the same.
        let args = &crate::coerce::to_schema(&tool.schema(), args.clone());
        let missing = missing_required(&tool.schema(), args);
        if !missing.is_empty() {
            return Err(format!(
                "ERROR: missing required field(s): {}",
                missing.join(", ")
            ));
        }
        // The tool's own argument check (D10), before the risk is judged: a call that cannot run
        // is answered with what is wrong and never raises an approval card.
        if let Err(e) = tool.check(args) {
            return Err(match e {
                ToolError::Fatal(m) => format!("FATAL: {m}"),
                ToolError::InvalidArgs(m) => format!("ERROR: invalid arguments: {m}"),
                other => format!("ERROR: {other}"),
            });
        }
        // Approval (§10.5).
        let step = oa_core::StepId::new();
        let risk = tool.risk(args);
        let title = tool.title(args);
        let policy = self.policy();
        let scope = match tool.approval_scope(args) {
            Some(narrow) => format!("{}#{}:{narrow}", self.scope_base, tool.name()),
            None => self.scope_base.clone(),
        };
        // A call the tool wants confirmed every time asks under every policy but full access,
        // and an earlier "allow for this conversation" does not cover it.
        let every_time = tool.always_confirm(args) && policy != ApprovalPolicy::FullAccess;
        // A look at files the user never mentioned, outside the agent's own folder (`focus`):
        // asked about per folder, under every policy but full access.
        let unasked = crate::focus::unasked(&tool.looks_at(args), &self.asked);
        let look_scope = unasked
            .first()
            .filter(|_| policy != ApprovalPolicy::FullAccess)
            .map(|p| format!("{}#look:{}", self.scope_base, crate::focus::folder_of(p)))
            .filter(|s| !self.grants.is_granted(crate::Risk::Read, s));
        let ask_title = match unasked.first() {
            Some(p) if look_scope.is_some() => {
                oa_i18n::tf("{} (your request does not mention {})", &[&title, p])
            }
            _ => title.clone(),
        };
        if every_time
            || look_scope.is_some()
            || decide(policy, risk, self.grants.is_granted(risk, &scope)) == Decision::Ask
        {
            let (request_id, rx) = self.broker.request();
            let _ = self.events.send(AgentEvent::ApprovalNeeded {
                request_id,
                step,
                title: ask_title,
                detail: compact_args_json(args),
                risk,
            });
            match rx.await {
                Ok(oa_core::bus::ApprovalDecision::AllowOnce) => {}
                Ok(oa_core::bus::ApprovalDecision::AllowForSession) if !every_time => {
                    self.grants.grant(risk, &scope);
                    if let Some(look) = &look_scope {
                        self.grants.grant(crate::Risk::Read, look);
                    }
                }
                Ok(oa_core::bus::ApprovalDecision::AllowForSession) => {}
                // A dropped request (`cancel_all`) counts as a denial, as the broker documents.
                Ok(oa_core::bus::ApprovalDecision::Deny) | Err(_) => {
                    crate::oplog::record(name, &title, risk, &args.to_string(), "denied", "", "");
                    if let Some(r) = &self.recorder {
                        r.denied(name, args);
                    }
                    return Err(
                        "The user denied this action. Do not retry it; adjust the plan or ask the user."
                            .into(),
                    );
                }
            }
        }
        {
            let mut st = lock_state(&self.state);
            if st.guards.on_step().is_some() {
                st.wrap_up = true;
                return Err("Not run: the tool-step limit for this request was reached.".into());
            }
        }
        Ok((tool, crate::pa_bridge::StepPlan { step, title, risk }))
    }
}

/// The task state, also when a hook panicked while holding it.
fn lock_state(s: &std::sync::Mutex<TaskState>) -> std::sync::MutexGuard<'_, TaskState> {
    s.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What the hooks of one task share (guards, approvals, steps).
struct TaskState {
    guards: Guards,
    /// The guard that stopped the task, if one did.
    tripped: Option<crate::guard::GuardTrip>,
    /// The step limit was reached: the remaining calls are not run, a tool-less turn follows.
    wrap_up: bool,
    /// Identity of the assistant turn whose calls are being checked (to see a new turn).
    turn: Option<(i64, String)>,
    /// The calls of that turn (name, arguments), for the ledger when a guard stops the task.
    last_calls: Vec<(String, String)>,
    /// The turn whose calls waited while the task was held, and what they are answered with:
    /// none of its calls runs, and none counts as a failure for the guards.
    held_turn: Option<((i64, String), String)>,
    /// Ids of the calls not run because the task was held.
    held_calls: std::collections::HashSet<String>,
}

impl Conversation {
    /// New conversation with the given config and empty history.
    pub fn new(cfg: AgentConfig) -> Self {
        Self::with_steering(cfg, Steering::default())
    }

    /// New conversation reading typed-ahead messages from `steering` (the host keeps one queue
    /// across conversation resets).
    pub fn with_steering(cfg: AgentConfig, steering: Steering) -> Self {
        Self::with_shared(cfg, steering, Pinned::default())
    }

    /// New conversation sharing the host's steering queue and pinned state.
    pub fn with_shared(cfg: AgentConfig, steering: Steering, pinned: Pinned) -> Self {
        Self {
            history: History::new(),
            cfg,
            steering,
            pinned,
            tasks: 0,
            generation: 0,
        }
    }

    /// The goal and abandoned approaches of this conversation (a handle; keep a clone).
    pub fn pinned(&self) -> Pinned {
        self.pinned.clone()
    }

    /// The user said the last answer was wrong: it goes into the ledger as rejected.
    pub fn note_rejected(&self, feedback: &str) {
        let Some(answer) = self.history.messages.iter().rev().find_map(|m| match m {
            ChatMessage::Assistant { text, tool_calls }
                if tool_calls.is_empty() && !text.trim().is_empty() =>
            {
                Some(text.trim().lines().next().unwrap_or_default().to_owned())
            }
            _ => None,
        }) else {
            return;
        };
        let answer: String = answer.chars().take(120).collect();
        let feedback: String = feedback.trim().chars().take(160).collect();
        self.pinned.record(
            self.pinned.generation(),
            Attempt::new(
                AttemptKind::Rejected,
                None,
                &format!("the previous result: {answer}"),
                &format!("the user said: {feedback}"),
                self.tasks,
            ),
        );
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

    /// The queue for messages typed while a task runs (keep a clone: the conversation itself is
    /// busy while its task runs).
    pub fn steering(&self) -> Steering {
        self.steering.clone()
    }

    /// Run one user task through the model/tool loop (the vendored prime-agent loop, with
    /// OctoAgent's approvals, guards, compaction and untrusted-content envelope on its hooks).
    #[allow(clippy::too_many_lines)] // the hooks are wired here, side by side, on purpose
    pub async fn run_task<M: ChatModel + 'static>(
        &mut self,
        input: TaskInput,
        deps: &TaskDeps<M>,
        cancel: CancellationToken,
        events: tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    ) -> AgentRunResult {
        use pa_agent::agent_loop::{AgentEventSink, AgentLoopConfig, run_agent_loop};
        use pa_agent::types::{AgentContext, AgentEvent as PaEvent, AgentMessage, BeforeToolCallResult};

        if cancel.is_cancelled() {
            return self.finish_cancelled(deps, &events, self.history.messages.len(), 0);
        }
        let cfg = self.cfg.clone();
        let pa_model = crate::pa_bridge::model_of(deps.model.config());

        // The task's user message goes in first, so compaction can protect it.
        let task_start = self.history.messages.len();
        let mut parts: Vec<ContentPart> = Vec::new();
        if !input.text.is_empty() {
            parts.push(ContentPart::Text(input.text.clone()));
        }
        for img in &input.images_png {
            parts.push(ContentPart::ImagePng(img.clone()));
        }
        let prompt = ChatMessage::User(parts);
        self.history.messages.push(prompt.clone());

        self.tasks += 1;
        self.generation = self.pinned.generation();
        let recorder = Recorder {
            pinned: self.pinned.clone(),
            generation: self.generation,
            task: self.tasks,
        };
        let live = Arc::new(LivePrompt {
            base: SystemPrompt::build(&PromptInputs {
                today: &input.today,
                year: input.year,
                reply_language: &cfg.reply_language,
                app: input.app,
                doc_label: input.doc_label.as_deref(),
                doc_summary: input.doc_summary.as_deref(),
                skills: &cfg.skills,
                extra: cfg.extra_prompt.as_deref(),
                window: input.window.as_deref(),
                desktop: &input.desktop,
                folders: input.folders.as_deref(),
            }),
            pinned: self.pinned.clone(),
            epoch: std::sync::atomic::AtomicU64::new(0),
            cache: std::sync::Mutex::new(None),
        });
        let system = live.current();

        // The stop button aborts the loop and asks a running Office write to stop at its next beat.
        let abort = pa_agent::abort::AbortController::new();
        let signal = abort.signal();
        let watcher = {
            let (cancel, control, abort) = (cancel.clone(), deps.tool_ctx.control.clone(), abort.clone());
            tokio::spawn(async move {
                cancel.cancelled().await;
                control.cancel();
                abort.abort();
            })
        };

        let tainted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let run = Arc::new(crate::pa_bridge::ToolRun {
            ctx: deps.tool_ctx.clone(),
            events: events.clone(),
            plans: std::sync::Mutex::new(std::collections::HashMap::new()),
            steps: std::sync::atomic::AtomicU32::new(0),
            output_max: cfg.tool_output_max,
            recorder: Some(recorder.clone()),
            tainted: Arc::clone(&tainted),
        });
        // With a plain editor docked, other sources only when the request names them (see `focus`).
        let offered: Vec<Arc<dyn crate::Tool>> = deps
            .registry
            .available(input.app)
            .into_iter()
            .filter(|t| crate::focus::keep_tool(input.app, t.name(), &input.text))
            .collect();
        // What the user wrote in this conversation: the files they named may be looked at.
        let asked: String = self
            .history
            .messages
            .iter()
            .filter_map(|m| match m {
                ChatMessage::User(parts) => Some(parts),
                _ => None,
            })
            .flatten()
            .filter_map(|p| match p {
                ContentPart::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        // The docked document is the user's choice too (a PDF's label carries its path).
        let asked = match &input.doc_label {
            Some(label) => format!("{asked}\n{label}"),
            None => asked,
        };
        let tools: Vec<Arc<dyn pa_agent::types::AgentTool>> = offered
            .iter()
            .cloned()
            .map(|t| {
                Arc::new(crate::pa_bridge::ToolAdapter::new(t, Arc::clone(&run), input.app))
                    as Arc<dyn pa_agent::types::AgentTool>
            })
            .collect();
        // What the tool list costs every request (the prompt budget of small local models).
        let tool_bytes: usize = tools
            .iter()
            .map(|t| t.name().len() + t.description().len() + t.parameters().to_string().len())
            .sum();
        tracing::info!(tools = tools.len(), tool_bytes, system_bytes = system.len(), app = ?input.app, "task tool list");
        let state = Arc::new(std::sync::Mutex::new(TaskState {
            guards: Guards::new(GuardConfig {
                max_steps: cfg.max_steps,
                ..Default::default()
            }),
            tripped: None,
            wrap_up: false,
            turn: None,
            last_calls: Vec::new(),
            held_turn: None,
            held_calls: std::collections::HashSet::new(),
        }));

        let stats = crate::pa_bridge::StreamStats::default();
        let mut tools = tools;
        let stream = crate::pa_bridge::stream_fn(
            Arc::clone(&deps.model),
            cancel.clone(),
            cfg.temperature,
            cfg.max_output_tokens,
            stats.clone(),
        );
        let mut loop_cfg = AgentLoopConfig::new(pa_model.clone(), AgentLoopConfig::default_convert_to_llm());
        loop_cfg.tool_execution = pa_agent::types::ToolExecutionMode::Parallel;

        // ── unknown tools: name the available ones; three in a row stop the task ──
        {
            let mut names: Vec<&'static str> = offered.iter().map(|t| t.name()).collect();
            if !names.is_empty() {
                names.push(crate::script::SCRIPT_TOOL);
                if cfg.goal_tools {
                    names.push(crate::goal_tool::SET_GOAL_TOOL);
                    names.push(crate::goal_tool::UPDATE_GOAL_TOOL);
                }
            }
            let (state, names) = (Arc::clone(&state), names.join(", "));
            loop_cfg.unknown_tool_message = Some(Arc::new(move |call: &pa_agent::types::ToolCall| {
                let mut st = lock_state(&state);
                if st.tripped.is_some() {
                    return "Not run: the task was stopped by a safety guard.".to_owned();
                }
                if let Some(trip) = st.guards.on_unknown_tool() {
                    st.tripped = Some(trip);
                }
                format!("ERROR: unknown tool `{}`. Available tools: {names}", call.name)
            }));
        }

        // ── before each call: the turn guard here, then the gate (shared with scripts) ──
        let gate = Arc::new(Gate {
            state: Arc::clone(&state),
            registry: Arc::clone(&deps.registry),
            grants: Arc::clone(&deps.grants),
            broker: Arc::clone(&deps.broker),
            events: events.clone(),
            policy: cfg.policy,
            live_policy: deps.live_policy.clone(),
            scope_base: input.scope.clone(),
            offered: offered.iter().map(|t| t.name()).collect(),
            asked,
            recorder: Some(recorder.clone()),
            hold: deps.hold.clone(),
        });
        {
            let (state, gate, run) = (Arc::clone(&state), Arc::clone(&gate), Arc::clone(&run));
            loop_cfg.before_tool_call = Some(Arc::new(move |call, _signal| {
                let (state, gate, run) = (Arc::clone(&state), Arc::clone(&gate), Arc::clone(&run));
                Box::pin(async move {
                    let block = |reason: &str| {
                        Ok(Some(BeforeToolCallResult {
                            block: true,
                            reason: Some(reason.to_owned()),
                        }))
                    };
                    // Held (the user interrupted the task): this call and the rest of its turn
                    // are not run; they are answered with what changed once the user chose.
                    let held_key = (
                        i64::try_from(call.context.messages.len()).unwrap_or(i64::MAX),
                        call.assistant_message
                            .tool_calls()
                            .iter()
                            .map(|c| c.id.as_str())
                            .collect::<Vec<_>>()
                            .join(","),
                    );
                    if let Some(note) = gate.hold.wait().await {
                        let mut st = lock_state(&state);
                        st.held_turn = Some((held_key, note.clone()));
                        st.held_calls.insert(call.tool_call.id.clone());
                        return block(&note);
                    }
                    {
                        let mut st = lock_state(&state);
                        if let Some((key, note)) = &st.held_turn
                            && *key == held_key
                        {
                            let note = note.clone();
                            st.held_calls.insert(call.tool_call.id.clone());
                            return block(&note);
                        }
                    }
                    {
                        let mut st = lock_state(&state);
                        if st.tripped.is_some() {
                            return block("Not run: the task was stopped by a safety guard.");
                        }
                        // The first call of a turn: a turn identical to the previous ones stops
                        // *before* its calls run again. The loop's context grows by every turn and
                        // its results, and stays put while one turn's calls are checked: its
                        // length identifies the turn.
                        let turn_id = (
                            i64::try_from(call.context.messages.len()).unwrap_or(i64::MAX),
                            call.assistant_message
                                .tool_calls()
                                .iter()
                                .map(|c| c.id.as_str())
                                .collect::<Vec<_>>()
                                .join(","),
                        );
                        if st.turn.as_ref() != Some(&turn_id) {
                            st.turn = Some(turn_id);
                            let text: String = call
                                .assistant_message
                                .content
                                .iter()
                                .filter_map(|c| match c {
                                    pa_agent::types::AssistantContent::Text(t) => Some(t.text.as_str()),
                                    _ => None,
                                })
                                .collect();
                            let calls: Vec<(String, String)> = call
                                .assistant_message
                                .tool_calls()
                                .iter()
                                .map(|c| (c.name.clone(), crate::pa_bridge::args_text(&c.arguments)))
                                .collect();
                            let tripped = st.guards.on_turn_start(&turn_signature(&text, &calls));
                            st.last_calls = calls;
                            if let Some(trip) = tripped {
                                st.tripped = Some(trip);
                                return block("Not run: the task was stopped by a safety guard.");
                            }
                        }
                    }
                    // `script.run` and the goal tools are not registry tools: no gate (a script's
                    // calls pass it one by one), no step.
                    if [
                        crate::script::SCRIPT_TOOL,
                        crate::goal_tool::SET_GOAL_TOOL,
                        crate::goal_tool::UPDATE_GOAL_TOOL,
                    ]
                    .contains(&call.tool_call.name.as_str())
                    {
                        lock_state(&state).guards.on_known_tool();
                        return Ok(None);
                    }
                    match gate.admit(&call.tool_call.name, &call.args).await {
                        Ok((_, plan)) => {
                            run.plans
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .insert(call.tool_call.id.clone(), plan);
                            Ok(None)
                        }
                        Err(why) => block(&why),
                    }
                })
            }));
        }

        // ── after each call: "try a different approach" when the same call keeps failing ──
        {
            let state = Arc::clone(&state);
            loop_cfg.after_tool_call = Some(Arc::new(move |call, _signal| {
                let state = Arc::clone(&state);
                Box::pin(async move {
                    if lock_state(&state).held_calls.contains(&call.tool_call.id) {
                        return Ok(None);
                    }
                    let raw = crate::pa_bridge::args_text(&call.args);
                    let hint =
                        lock_state(&state)
                            .guards
                            .on_tool_result(&call.tool_call.name, &raw, !call.is_error);
                    Ok(hint.map(|hint| {
                        let mut content = call.result.content.clone();
                        content.push(pa_agent::types::ToolResultContent::text(format!("\n{hint}")));
                        pa_agent::types::AfterToolCallResult {
                            content: Some(content),
                            ..Default::default()
                        }
                    }))
                })
            }));
        }

        // ── after each turn: all-failing turns; stop for a guard, the step limit or the stop button ──
        {
            let (state, cancel) = (Arc::clone(&state), cancel.clone());
            loop_cfg.should_stop_after_turn = Some(Arc::new(move |turn| {
                let (state, cancel) = (Arc::clone(&state), cancel.clone());
                Box::pin(async move {
                    let mut st = lock_state(&state);
                    let count = u32::try_from(turn.tool_results.len()).unwrap_or(u32::MAX);
                    let all_failed = turn.tool_results.iter().all(|r| r.is_error);
                    // A turn the user's interruption kept from running is no failure.
                    let held = !turn.tool_results.is_empty()
                        && turn
                            .tool_results
                            .iter()
                            .all(|r| st.held_calls.contains(&r.tool_call_id));
                    if held {
                        return Ok(st.tripped.is_some() || st.wrap_up || cancel.is_cancelled());
                    }
                    if st.tripped.is_none()
                        && let Some(trip) = st.guards.on_turn_end(count, all_failed)
                    {
                        st.tripped = Some(trip);
                    }
                    Ok(st.tripped.is_some() || st.wrap_up || cancel.is_cancelled())
                })
            }));
        }

        // ── messages typed while the task runs ──
        {
            let steering = self.steering.clone();
            loop_cfg.get_steering_messages = Some(Arc::new(move || {
                let messages: Vec<AgentMessage> =
                    steering.drain().into_iter().map(AgentMessage::user).collect();
                Box::pin(async move { Ok(messages) })
            }));
        }

        // ── compaction before each model call (§10.7) ──
        let compaction: Arc<std::sync::Mutex<Option<Compaction>>> = Arc::default();
        {
            let (compaction, model, cancel, cfg) = (
                Arc::clone(&compaction),
                Arc::clone(&deps.model),
                cancel.clone(),
                cfg.clone(),
            );
            let (pa_model, live, events) = (pa_model.clone(), Arc::clone(&live), events.clone());
            loop_cfg.transform_context = Some(Arc::new(move |messages: Vec<AgentMessage>, _signal| {
                let (compaction, model, cancel, cfg, pa_model, live, events) = (
                    Arc::clone(&compaction),
                    Arc::clone(&model),
                    cancel.clone(),
                    cfg.clone(),
                    pa_model.clone(),
                    Arc::clone(&live),
                    events.clone(),
                );
                Box::pin(async move {
                    let chat: Vec<ChatMessage> = messages
                        .iter()
                        .filter_map(crate::pa_bridge::to_chat_message)
                        .collect();
                    let done = compaction
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    let mut history = History { messages: chat };
                    let mut start = task_start;
                    if let Some(c) = &done {
                        history.replace_before(c.cut, &c.summary);
                        start = start - c.cut + 2;
                    }
                    let pinned = live.pinned.snapshot();
                    if let Some(Compacted {
                        cut: cut_now,
                        summary,
                        model_written,
                    }) = compact_history(&mut history, start, &cfg, &model, &cancel, &pinned).await
                    {
                        // The prefix changed anyway: the system prompt now shows this task's dead
                        // ends too.
                        live.bump_epoch();
                        let _ = events.send(AgentEvent::Compacted {
                            summary: summary.clone(),
                            model_written,
                        });
                        // Recorded against the original transcript (where an earlier summary pair
                        // stood for its first `cut` messages), so the next turns apply it without
                        // asking the model again.
                        let cut = match &done {
                            Some(c) => c.cut + cut_now.saturating_sub(2),
                            None => cut_now,
                        };
                        *compaction
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(Compaction { cut, summary });
                    }
                    Ok(crate::pa_bridge::to_agent_messages(&history.messages, &pa_model))
                })
            }));
        }

        // ── events: streamed text and reasoning, usage ──
        let emit: AgentEventSink = {
            let (events, stats) = (events.clone(), stats.clone());
            Arc::new(move |event: PaEvent| {
                match &event {
                    PaEvent::MessageUpdate {
                        assistant_message_event,
                        ..
                    } => match assistant_message_event.as_ref() {
                        pa_agent::stream::AssistantMessageEvent::TextDelta { delta, .. } => {
                            if stats.take_restart() {
                                let _ = events.send(AgentEvent::AnswerRestarted);
                            }
                            let _ = events.send(AgentEvent::Text(delta.clone()));
                        }
                        pa_agent::stream::AssistantMessageEvent::ThinkingDelta { delta, .. } => {
                            if stats.take_restart() {
                                let _ = events.send(AgentEvent::AnswerRestarted);
                            }
                            let _ = events.send(AgentEvent::Reasoning(delta.clone()));
                        }
                        _ => {}
                    },
                    PaEvent::MessageEnd {
                        message: AgentMessage::Standard(pa_agent::types::Message::Assistant(a)),
                    } if !matches!(
                        a.stop_reason,
                        pa_agent::types::StopReason::Aborted | pa_agent::types::StopReason::Error
                    ) =>
                    {
                        let _ = events.send(AgentEvent::Usage {
                            prompt_tokens: u32::try_from(a.usage.input).unwrap_or(u32::MAX),
                            completion_tokens: u32::try_from(a.usage.output).unwrap_or(u32::MAX),
                            ttft_ms: stats.ttft_ms(),
                        });
                    }
                    _ => {}
                }
                Box::pin(async { Ok(()) })
            })
        };

        if !tools.is_empty() {
            tools.push(Arc::new(crate::script::ScriptTool::new(
                Arc::clone(&gate),
                Arc::clone(&run),
            )));
            if cfg.goal_tools {
                let goal_ctx = Arc::new(crate::goal_tool::GoalCtx {
                    pinned: self.pinned.clone(),
                    generation: self.generation,
                    task: self.tasks,
                    events: events.clone(),
                    broker: Arc::clone(&deps.broker),
                    tainted: Arc::clone(&tainted),
                    calls: std::sync::atomic::AtomicU32::new(0),
                });
                tools.extend(crate::goal_tool::tools(&goal_ctx));
            }
        }
        {
            let live = Arc::clone(&live);
            loop_cfg.get_system_prompt = Some(Arc::new(move || live.current()));
        }
        let prior = crate::pa_bridge::to_agent_messages(&self.history.messages[..task_start], &pa_model);
        let prompts = crate::pa_bridge::to_agent_messages(std::slice::from_ref(&prompt), &pa_model);
        let context = AgentContext {
            system_prompt: system.clone(),
            messages: prior,
            tools,
        };
        let outcome = run_agent_loop(prompts, context, &loop_cfg, emit, Some(&signal), Some(&stream)).await;
        watcher.abort();
        let steps = run.steps.load(std::sync::atomic::Ordering::SeqCst);

        let produced = match outcome {
            Ok(messages) => messages,
            Err(e) if pa_agent::abort::is_abort_error(&e) || cancel.is_cancelled() => {
                return self.finish_cancelled(deps, &events, task_start, steps);
            }
            Err(e) => return self.fail_model(&events, &e.to_string(), task_start, steps),
        };

        // The produced messages after the prompt, in OctoAgent's transcript shape. A response cut
        // off by the stop button or a model error leaves nothing (as before).
        let mut model_failure: Option<String> = None;
        let mut appended: Vec<ChatMessage> = Vec::new();
        for m in produced.iter().skip(1) {
            if let AgentMessage::Standard(pa_agent::types::Message::Assistant(a)) = m {
                match a.stop_reason {
                    pa_agent::types::StopReason::Aborted => continue,
                    pa_agent::types::StopReason::Error => {
                        model_failure = Some(
                            a.error_message
                                .clone()
                                .unwrap_or_else(|| "the response failed".into()),
                        );
                        continue;
                    }
                    _ => {}
                }
            }
            if let Some(c) = crate::pa_bridge::to_chat_message(m) {
                appended.push(c);
            }
        }
        if let Some(why) = model_failure
            && !cancel.is_cancelled()
        {
            return self.fail_model(&events, &why, task_start, steps);
        }
        // Calls the stop button cut off say so.
        let stopped_note = "Not run: the user stopped the task.";
        if cancel.is_cancelled() {
            for m in &mut appended {
                if let ChatMessage::Tool { content, .. } = m
                    && (content == pa_agent::abort::ABORT_ERROR_MESSAGE
                        || content == "Tool execution aborted")
                {
                    *content = stopped_note.to_owned();
                }
            }
        }
        self.history.messages.extend(appended);
        self.history.keep_recent_images(KEEP_IMAGES);
        // Apply the compaction the turns used to the kept transcript as well.
        if let Some(c) = compaction
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            self.history.replace_before(c.cut, &c.summary);
        }
        let (tripped, wrap_up, last_calls) = {
            let st = lock_state(&state);
            (st.tripped.clone(), st.wrap_up, st.last_calls.clone())
        };
        let note = if cancel.is_cancelled() {
            stopped_note
        } else if tripped.is_some() {
            "Not run: the task was stopped by a safety guard."
        } else {
            "Not run: the tool-step limit for this request was reached."
        };
        self.answer_unanswered(note);

        if cancel.is_cancelled() {
            return self.finish_cancelled(deps, &events, task_start, steps);
        }
        if let Some(trip) = tripped {
            recorder.guard(&guard_message(&trip), &last_calls);
            return self.finish_tripped(&events, &trip, steps);
        }
        if wrap_up {
            return self
                .wrap_up(&live.current(), deps, &cfg, &cancel, &events, task_start, steps)
                .await;
        }
        let text = match self.history.messages.last() {
            Some(ChatMessage::Assistant { text, tool_calls }) if tool_calls.is_empty() => text.clone(),
            _ => String::new(),
        };
        let text = self
            .unclaim_closed(text, task_start, &live.current(), deps, &cfg, &cancel, &events)
            .await;
        self.answered(&events, text, steps)
    }

    /// The final answer must not say a window is open that the user closed while the task was
    /// held (0.1.25: "已在记事本中打开《晚归.txt》" after the user had closed it). The model writes it
    /// once more; when that fails, or still claims it, a line saying it was closed is added.
    #[allow(clippy::too_many_arguments)] // the task's whole state; bundling it would only rename it
    async fn unclaim_closed<M: ChatModel>(
        &mut self,
        text: String,
        task_start: usize,
        system: &str,
        deps: &TaskDeps<M>,
        cfg: &AgentConfig,
        cancel: &CancellationToken,
        events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    ) -> String {
        let results = self
            .history
            .messages
            .get(task_start..)
            .unwrap_or_default()
            .iter()
            .filter_map(|m| match m {
                ChatMessage::Tool { content, .. } => Some(content.as_str()),
                _ => None,
            });
        let closed = crate::interrupt::closed_during(results);
        let Some(window) = closed
            .iter()
            .find(|w| crate::interrupt::claims_open(&text, w))
            .cloned()
        else {
            return text;
        };
        tracing::info!(%window, "the answer calls a window open that the user closed; asking again");
        let mut messages = Vec::with_capacity(self.history.messages.len() + 2);
        messages.push(ChatMessage::System(system.to_owned()));
        messages.extend(self.history.messages.iter().cloned());
        messages.push(ChatMessage::User(vec![ContentPart::Text(
            oa_core::prompts::text(&CLOSED_WINDOW).replace("{window}", &window),
        )]));
        let req = ChatRequest {
            messages,
            tools: Vec::new(),
            temperature: cfg.temperature,
            max_tokens: cfg.max_output_tokens,
        };
        // The first answer was streamed into the chat already: it is replaced, not added to.
        let _ = events.send(AgentEvent::AnswerRestarted);
        let again = match deps.model.stream(req, cancel.child_token()).await {
            Ok(stream) => collect_stream_with_events(stream, cancel, events).await.ok(),
            Err(_) => None,
        };
        if let Some(resp) = &again {
            let _ = events.send(AgentEvent::Usage {
                prompt_tokens: resp.usage.prompt_tokens,
                completion_tokens: resp.usage.completion_tokens,
                ttft_ms: resp.ttft_ms,
            });
        }
        match again {
            Some(resp)
                if !resp.text.trim().is_empty() && !crate::interrupt::claims_open(&resp.text, &window) =>
            {
                resp.text
            }
            _ => {
                let fixed = format!(
                    "{text}\n\n{}",
                    oa_i18n::tf("({} was closed during the task.)", &[&window])
                );
                // Whatever the failed turn streamed goes; the chat shows the answer with the note.
                let _ = events.send(AgentEvent::AnswerRestarted);
                let _ = events.send(AgentEvent::Text(fixed.clone()));
                fixed
            }
        }
    }

    /// The final, tool-less turn after the step limit (§10.9).
    #[allow(clippy::too_many_arguments)] // the task's whole state; bundling it would only rename it
    async fn wrap_up<M: ChatModel>(
        &mut self,
        system: &str,
        deps: &TaskDeps<M>,
        cfg: &AgentConfig,
        cancel: &CancellationToken,
        events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
        task_start: usize,
        steps: u32,
    ) -> AgentRunResult {
        let mut messages = Vec::with_capacity(self.history.messages.len() + 2);
        messages.push(ChatMessage::System(system.to_owned()));
        messages.extend(self.history.messages.iter().cloned());
        messages.push(ChatMessage::User(vec![ContentPart::Text(
            oa_core::prompts::text(&WRAP_UP).into_owned(),
        )]));
        let req = ChatRequest {
            messages,
            tools: Vec::new(),
            temperature: cfg.temperature,
            max_tokens: cfg.max_output_tokens,
        };
        let stream = match deps.model.stream(req, cancel.child_token()).await {
            Ok(s) => s,
            Err(oa_llm::LlmError::Cancelled) => {
                return self.finish_cancelled(deps, events, task_start, steps);
            }
            Err(e) => return self.fail_model(events, &e.to_string(), task_start, steps),
        };
        let resp = match collect_stream_with_events(stream, cancel, events).await {
            Ok(r) => r,
            Err(oa_llm::LlmError::Cancelled) => {
                return self.finish_cancelled(deps, events, task_start, steps);
            }
            Err(e) => return self.fail_model(events, &e.to_string(), task_start, steps),
        };
        let _ = events.send(AgentEvent::Usage {
            prompt_tokens: resp.usage.prompt_tokens,
            completion_tokens: resp.usage.completion_tokens,
            ttft_ms: resp.ttft_ms,
        });
        self.answered(events, resp.text, steps)
    }

    /// The task ended with an answer (an empty one is noted, so the transcript stays readable).
    fn answered(
        &mut self,
        events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
        text: String,
        steps: u32,
    ) -> AgentRunResult {
        let text = if text.trim().is_empty() {
            "(completed tool actions; no text reply)".to_string()
        } else {
            text
        };
        match self.history.messages.last_mut() {
            Some(ChatMessage::Assistant {
                text: last,
                tool_calls,
            }) if tool_calls.is_empty() => {
                last.clone_from(&text);
            }
            _ => self.history.messages.push(ChatMessage::Assistant {
                text: text.clone(),
                tool_calls: Vec::new(),
            }),
        }
        self.flush_pinned(events);
        let _ = events.send(AgentEvent::Finished {
            ok: true,
            text: text.clone(),
            reason: FinishReason::Answered,
        });
        AgentRunResult {
            ok: true,
            text,
            reason: FinishReason::Answered,
            steps,
        }
    }

    /// Every call of the last assistant turns that has no result yet gets `note` as its result:
    /// OpenAI-compatible servers reject a transcript with an unanswered call.
    fn answer_unanswered(&mut self, note: &str) {
        let answered: std::collections::HashSet<String> = self
            .history
            .messages
            .iter()
            .filter_map(|m| match m {
                ChatMessage::Tool { call_id, .. } => Some(call_id.clone()),
                _ => None,
            })
            .collect();
        let missing: Vec<(usize, Vec<String>)> = self
            .history
            .messages
            .iter()
            .enumerate()
            .filter_map(|(i, m)| match m {
                ChatMessage::Assistant { tool_calls, .. } => {
                    let ids: Vec<String> = tool_calls
                        .iter()
                        .filter(|c| !answered.contains(&c.id))
                        .map(|c| c.id.clone())
                        .collect();
                    (!ids.is_empty()).then_some((i, ids))
                }
                _ => None,
            })
            .collect();
        // Insert after each assistant turn (and its existing results), last first so the indexes
        // stay valid.
        for (i, ids) in missing.into_iter().rev() {
            let mut at = i + 1;
            while matches!(self.history.messages.get(at), Some(ChatMessage::Tool { .. })) {
                at += 1;
            }
            for id in ids.into_iter().rev() {
                self.history.messages.insert(
                    at,
                    ChatMessage::Tool {
                        call_id: id,
                        content: note.to_owned(),
                    },
                );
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
        self.flush_pinned(events);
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
        self.flush_pinned(events);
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
        why: &str,
        task_start: usize,
        steps: u32,
    ) -> AgentRunResult {
        tracing::error!(error = %why, "model request failed");
        self.history.messages.truncate(task_start);
        let text = format!("Model error: {why}");
        self.flush_pinned(events);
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

impl Conversation {
    /// The pinned state changed during the task: tell the host once, before the task ends.
    fn flush_pinned(&self, events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>) {
        if self.cfg.goal_tools
            && let Some(state) = self.pinned.take_dirty(self.generation)
        {
            let _ = events.send(AgentEvent::PinnedChanged(state));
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

#[cfg(test)]
mod skills_in_summary_tests {
    use super::*;

    #[test]
    fn loaded_skills_survive_compaction_and_later_summaries() {
        let call = |name: &str| ChatMessage::Assistant {
            text: String::new(),
            tool_calls: vec![oa_llm::ToolCall {
                id: "c".into(),
                name: "skill.load".into(),
                arguments: format!("{{\"name\":\"{name}\"}}"),
            }],
        };
        let older = vec![
            call("ppt-design"),
            call("ppt-design"),
            call("chinese-plain-writing"),
        ];
        let first = with_skills("## Task\nslides".into(), &older);
        assert!(
            first.ends_with(&format!(
                "{SKILLS_HEADING}\n{SKILLS_LINE}ppt-design, chinese-plain-writing"
            )),
            "{first}"
        );
        // A later compaction keeps the names the first summary carried.
        let again = with_skills(
            "s2".into(),
            &[
                ChatMessage::User(vec![ContentPart::Text(first)]),
                call("poster-design"),
            ],
        );
        assert!(
            again.ends_with("ppt-design, chinese-plain-writing, poster-design"),
            "{again}"
        );
        assert_eq!(with_skills("plain".into(), &[]), "plain");
    }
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
