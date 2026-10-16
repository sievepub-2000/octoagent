//! The bridge between OctoAgent and the vendored prime-agent loop (`pa-agent`, engine decision
//! 2026-10-01): transcripts in both shapes, OctoAgent's model clients as a pa-agent stream
//! function, and OctoAgent's tools as pa-agent tools.
//!
//! OctoAgent keeps its transcript as `oa_llm::ChatMessage` (that is what is saved, restored and
//! compacted); pa-agent works on `AgentMessage`. A task converts the transcript in, runs the loop,
//! and converts what the loop produced back out.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use futures_util::StreamExt as _;
use oa_llm::{ChatDelta, ChatMessage, ChatModel, ChatRequest, ContentPart, ToolSpec};
use pa_agent::abort::AbortSignal;
use pa_agent::stream::{AssistantMessageEvent, LlmContext, ModelStream, StreamFn, StreamRequestOptions};
use pa_agent::types::{
    AgentMessage, AgentTool, AgentToolResult, AgentToolUpdateCallback, AssistantContent, AssistantMessage,
    ImageContent, Message, Model, StopReason, TextContent, ThinkingContent, ToolCall, ToolExecutionMode,
    ToolResultContent, ToolResultMessage, Usage, UserContent, UserMessage, UserPart,
};
use tokio_util::sync::CancellationToken;

use crate::context::{clamp_output, wrap_untrusted};
use crate::{AgentEvent, Risk, Tool, ToolContext, ToolError};

/// Marks an error tool result in OctoAgent's transcript (it has no error flag of its own).
fn is_error_text(content: &str) -> bool {
    content.starts_with("ERROR:") || content.starts_with("FATAL:") || content.starts_with("Not run:")
}

// ── base64 (images travel base64-encoded inside pa-agent messages) ─────────────────────────

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(B64[usize::try_from((n >> shift) & 63).unwrap_or(0)]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub(crate) fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| {
        B64.iter()
            .position(|x| *x == c)
            .and_then(|p| u32::try_from(p).ok())
    };
    let bytes: Vec<u8> = s
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            n |= val(*c)? << (18 - 6 * u32::try_from(i).unwrap_or(0));
        }
        let take = chunk.len().saturating_sub(1);
        out.extend_from_slice(&n.to_be_bytes()[1..=take.min(3)]);
    }
    Some(out)
}

// ── transcripts ────────────────────────────────────────────────────────────────────────────

/// Tool-call arguments as pa-agent carries them: the parsed JSON object, or the raw text as a
/// JSON string when it could not be repaired (the host reports that to the model).
pub(crate) fn args_value(raw: &str) -> serde_json::Value {
    match crate::engine::parse_args(raw) {
        // The whole object written out as a string once more (`"{\"a\": 1}"`).
        Ok(serde_json::Value::String(inner)) => match crate::engine::parse_args(&inner) {
            Ok(v @ serde_json::Value::Object(_)) => v,
            _ => serde_json::Value::String(raw.to_owned()),
        },
        Ok(v) => v,
        Err(_) => serde_json::Value::String(raw.to_owned()),
    }
}

/// The arguments text for OctoAgent's transcript (and the next request to the model).
pub(crate) fn args_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(raw) => raw.clone(),
        other => other.to_string(),
    }
}

fn user_message(parts: &[ContentPart]) -> UserMessage {
    let only_text = parts.iter().all(|p| matches!(p, ContentPart::Text(_)));
    let content = if only_text {
        UserContent::Text(
            parts
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text(t) => Some(t.as_str()),
                    ContentPart::ImagePng(_) => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    } else {
        UserContent::Parts(
            parts
                .iter()
                .map(|p| match p {
                    ContentPart::Text(t) => UserPart::Text(TextContent {
                        text: t.clone(),
                        text_signature: None,
                    }),
                    ContentPart::ImagePng(png) => UserPart::Image(ImageContent {
                        data: base64_encode(png),
                        mime_type: "image/png".into(),
                    }),
                })
                .collect(),
        )
    };
    UserMessage {
        content,
        timestamp: pa_agent::now_ms(),
    }
}

fn empty_assistant(model: &Model) -> AssistantMessage {
    AssistantMessage {
        content: Vec::new(),
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        response_model: None,
        response_id: None,
        diagnostics: None,
        usage: Usage::zero(),
        stop_reason: StopReason::Stop,
        stop_reason_raw: None,
        error_message: None,
        timestamp: pa_agent::now_ms(),
    }
}

/// OctoAgent's transcript as pa-agent messages (system prompts are left out: the loop sends its
/// own).
pub(crate) fn to_agent_messages(history: &[ChatMessage], model: &Model) -> Vec<AgentMessage> {
    // Tool results name their tool in pa-agent; OctoAgent's only know the call id.
    let mut names: HashMap<&str, &str> = HashMap::new();
    let mut out = Vec::with_capacity(history.len());
    for m in history {
        match m {
            ChatMessage::System(_) => {}
            ChatMessage::User(parts) => out.push(AgentMessage::from(user_message(parts))),
            ChatMessage::Assistant { text, tool_calls } => {
                let mut a = empty_assistant(model);
                if !text.is_empty() {
                    a.content.push(AssistantContent::Text(TextContent {
                        text: text.clone(),
                        text_signature: None,
                    }));
                }
                for c in tool_calls {
                    names.insert(c.id.as_str(), c.name.as_str());
                    a.content.push(AssistantContent::ToolCall(ToolCall {
                        id: c.id.clone(),
                        name: c.name.clone(),
                        arguments: args_value(&c.arguments),
                        thought_signature: None,
                    }));
                }
                if !tool_calls.is_empty() {
                    a.stop_reason = StopReason::ToolUse;
                }
                out.push(AgentMessage::from(a));
            }
            ChatMessage::Tool { call_id, content } => out.push(AgentMessage::from(ToolResultMessage {
                tool_call_id: call_id.clone(),
                tool_name: names
                    .get(call_id.as_str())
                    .map(|n| (*n).to_owned())
                    .unwrap_or_default(),
                content: vec![ToolResultContent::text(content.clone())],
                details: None,
                is_error: is_error_text(content),
                timestamp: pa_agent::now_ms(),
            })),
        }
    }
    out
}

fn result_text(content: &[ToolResultContent]) -> String {
    content
        .iter()
        .map(|c| match c {
            ToolResultContent::Text(t) => t.text.as_str(),
            ToolResultContent::Image(_) => "[image]",
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One pa-agent message in OctoAgent's transcript shape (`None` for a custom message). Thinking
/// is left out: reasoning is shown to the user, never fed back.
pub(crate) fn to_chat_message(m: &AgentMessage) -> Option<ChatMessage> {
    match m {
        AgentMessage::Standard(Message::User(u)) => Some(ChatMessage::User(match &u.content {
            UserContent::Text(t) => vec![ContentPart::Text(t.clone())],
            UserContent::Parts(parts) => parts
                .iter()
                .map(|p| match p {
                    UserPart::Text(t) => ContentPart::Text(t.text.clone()),
                    UserPart::Image(img) => {
                        ContentPart::ImagePng(base64_decode(&img.data).unwrap_or_default())
                    }
                })
                .collect(),
        })),
        AgentMessage::Standard(Message::Assistant(a)) => Some(ChatMessage::Assistant {
            text: a
                .content
                .iter()
                .filter_map(|c| match c {
                    AssistantContent::Text(t) => Some(t.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(""),
            tool_calls: a
                .tool_calls()
                .into_iter()
                .map(|c| oa_llm::ToolCall {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    arguments: args_text(&c.arguments),
                })
                .collect(),
        }),
        AgentMessage::Standard(Message::ToolResult(r)) => Some(ChatMessage::Tool {
            call_id: r.tool_call_id.clone(),
            content: result_text(&r.content),
        }),
        AgentMessage::Custom(_) => None,
    }
}

/// The model descriptor pa-agent needs, from OctoAgent's model config.
pub(crate) fn model_of(cfg: &oa_llm::ModelConfig) -> Model {
    Model {
        id: cfg.model.clone(),
        name: cfg.model.clone(),
        api: format!("{:?}", cfg.provider),
        provider: format!("{:?}", cfg.provider),
        base_url: cfg.base_url.clone(),
        reasoning: false,
        cost: pa_agent::types::UsageCost::default(),
        context_window: u64::from(cfg.context_tokens),
        max_tokens: u64::from(cfg.max_output_tokens),
    }
}

// ── the model stream ───────────────────────────────────────────────────────────────────────

/// What the stream adapter learnt about the last response (pa-agent's message has no slot for
/// the time to first token).
#[derive(Clone, Default)]
pub(crate) struct StreamStats(Arc<Mutex<Option<u64>>>, Arc<std::sync::atomic::AtomicBool>);

impl StreamStats {
    pub(crate) fn ttft_ms(&self) -> Option<u64> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The answer being streamed started over (the connection dropped and the request was sent
    /// again): what was shown of it should go. Reading clears it.
    pub(crate) fn take_restart(&self) -> bool {
        self.1.swap(false, std::sync::atomic::Ordering::SeqCst)
    }
}

/// Times one answer is requested again after its stream broke off (a dropped connection or a
/// stalled stream; not an error the provider answered with).
const STREAM_RESTARTS: u32 = 1;

/// The LLM-bound context as OctoAgent's request.
pub(crate) fn request_of(
    context: &LlmContext,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
) -> ChatRequest {
    let mut messages = Vec::with_capacity(context.messages.len() + 1);
    if let Some(system) = context.system_prompt.as_ref().filter(|s| !s.is_empty()) {
        messages.push(ChatMessage::System(system.clone()));
    }
    messages.extend(
        context
            .messages
            .iter()
            .filter_map(|m| to_chat_message(&AgentMessage::Standard(m.clone()))),
    );
    ChatRequest {
        messages,
        tools: context
            .tools
            .iter()
            .map(|t| ToolSpec {
                name: t.name.clone(),
                description: t.description.clone(),
                parameters: t.parameters.clone(),
            })
            .collect(),
        temperature,
        max_tokens,
    }
}

/// OctoAgent's model client as a pa-agent stream function. Request failures before the first
/// byte fail the call (the task then rolls back, as before); failures mid-stream end the stream
/// with an error message. `cancel` is the task's stop button.
pub(crate) fn stream_fn<M: ChatModel + 'static>(
    model: Arc<M>,
    cancel: CancellationToken,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    stats: StreamStats,
) -> StreamFn {
    Arc::new(
        move |pa_model: Model, context: LlmContext, _options: StreamRequestOptions| {
            let (model, cancel, stats) = (Arc::clone(&model), cancel.clone(), stats.clone());
            Box::pin(async move {
                let request = request_of(&context, temperature, max_tokens);
                let started = Instant::now();
                *stats.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
                let deltas = match model.stream(request.clone(), cancel.child_token()).await {
                    Ok(s) => s,
                    Err(oa_llm::LlmError::Cancelled) => return Err(pa_agent::abort::aborted_error()),
                    Err(e) => return Err(anyhow::Error::new(ModelError(e.to_string()))),
                };
                let (handle, consumer) = pa_agent::stream::event_stream();
                let again = Again {
                    model,
                    request,
                    cancel,
                };
                tokio::spawn(pump(deltas, handle, pa_model, started, stats, again));
                Ok(Box::new(consumer) as Box<dyn ModelStream>)
            })
        },
    )
}

/// A model request that failed before streaming (its text is shown as "Model error: …").
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct ModelError(pub(crate) String);

/// What it takes to send the same request again.
struct Again<M> {
    model: Arc<M>,
    request: ChatRequest,
    cancel: CancellationToken,
}

/// Turn OctoAgent's deltas into pa-agent's event protocol. A stream that breaks off (network,
/// stall) is requested again once, from the start: nothing of a broken answer has run yet (tool
/// calls run when the answer is complete), and [`StreamStats::take_restart`] tells the host to
/// drop what it showed.
async fn pump<M: ChatModel + 'static>(
    mut deltas: oa_llm::DeltaStream,
    out: pa_agent::stream::AssistantMessageEventStreamHandle,
    model: Model,
    started: Instant,
    stats: StreamStats,
    again: Again<M>,
) {
    let mut restarts = 0u32;
    let mut partial = empty_assistant(&model);
    let mut text = String::new();
    let mut thinking = String::new();
    let mut calls: Vec<oa_llm::PartialToolCall> = Vec::new();
    let mut first = true;
    let snapshot =
        |text: &str, thinking: &str, calls: &[oa_llm::PartialToolCall], base: &AssistantMessage| {
            let mut m = base.clone();
            m.content.clear();
            if !thinking.is_empty() {
                m.content.push(AssistantContent::Thinking(ThinkingContent {
                    thinking: thinking.to_owned(),
                    thinking_signature: None,
                    redacted: None,
                }));
            }
            if !text.is_empty() {
                m.content.push(AssistantContent::Text(TextContent {
                    text: text.to_owned(),
                    text_signature: None,
                }));
            }
            for (id, name, args) in calls.iter().filter(|(_, n, _)| !n.is_empty()) {
                m.content.push(AssistantContent::ToolCall(ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: args_value(args),
                    thought_signature: None,
                }));
            }
            m
        };
    out.push(AssistantMessageEvent::Start {
        partial: partial.clone(),
    });
    let mut failure: Option<(StopReason, String)> = None;
    while let Some(item) = deltas.next().await {
        if first {
            first = false;
            *stats.0.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        }
        match item {
            Ok(ChatDelta::Text(t)) => {
                text.push_str(&t);
                partial = snapshot(&text, &thinking, &calls, &partial);
                out.push(AssistantMessageEvent::TextDelta {
                    content_index: 0,
                    delta: t,
                    partial: partial.clone(),
                });
            }
            Ok(ChatDelta::Reasoning(t)) => {
                thinking.push_str(&t);
                partial = snapshot(&text, &thinking, &calls, &partial);
                out.push(AssistantMessageEvent::ThinkingDelta {
                    content_index: 0,
                    delta: t,
                    partial: partial.clone(),
                });
            }
            Ok(ChatDelta::ToolCallStart { index, id, name }) => {
                if let Some(slot) = oa_llm::tool_slot(&mut calls, index) {
                    if !id.is_empty() {
                        slot.0 = id;
                    }
                    if !name.is_empty() {
                        slot.1 = name;
                    }
                }
            }
            Ok(ChatDelta::ToolCallArgs { index, fragment }) => {
                if let Some(slot) = oa_llm::tool_slot(&mut calls, index) {
                    slot.2.push_str(&fragment);
                }
            }
            Ok(ChatDelta::Usage(u)) => {
                partial.usage.input = u64::from(u.prompt_tokens);
                partial.usage.output = u64::from(u.completion_tokens);
                partial.usage.total_tokens = partial.usage.input + partial.usage.output;
            }
            Ok(ChatDelta::Done(reason)) => {
                partial.stop_reason = match reason {
                    oa_llm::StopReason::MaxTokens => StopReason::Length,
                    _ => StopReason::Stop,
                };
            }
            Err(oa_llm::LlmError::Cancelled) => {
                failure = Some((StopReason::Aborted, "Request was aborted".into()));
                break;
            }
            Err(e @ (oa_llm::LlmError::Network(_) | oa_llm::LlmError::Timeout))
                if restarts < STREAM_RESTARTS =>
            {
                restarts += 1;
                tracing::warn!(error = %e, "the model's answer broke off; asking again");
                match again
                    .model
                    .stream(again.request.clone(), again.cancel.child_token())
                    .await
                {
                    Ok(fresh) => {
                        deltas = fresh;
                        text.clear();
                        thinking.clear();
                        calls.clear();
                        partial = empty_assistant(&model);
                        stats.1.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    Err(oa_llm::LlmError::Cancelled) => {
                        failure = Some((StopReason::Aborted, "Request was aborted".into()));
                        break;
                    }
                    Err(again_failed) => {
                        failure = Some((StopReason::Error, again_failed.to_string()));
                        break;
                    }
                }
            }
            Err(e) => {
                failure = Some((StopReason::Error, e.to_string()));
                break;
            }
        }
    }
    let usage = partial.usage.clone();
    let stop = partial.stop_reason;
    let mut message = snapshot(&text, &thinking, &calls, &partial);
    message.usage = usage;
    message.timestamp = pa_agent::now_ms();
    match failure {
        Some((reason, why)) => {
            message.stop_reason = reason;
            message.error_message = Some(why);
            out.push(AssistantMessageEvent::Error {
                reason,
                error: message,
            });
        }
        None => {
            message.stop_reason = if message.tool_calls().is_empty() {
                stop
            } else {
                StopReason::ToolUse
            };
            out.push(AssistantMessageEvent::Done {
                reason: message.stop_reason,
                message,
            });
        }
    }
    out.end(None);
}

// ── tools ──────────────────────────────────────────────────────────────────────────────────

/// What `before_tool_call` decided for one call, picked up when it runs.
#[derive(Clone)]
pub(crate) struct StepPlan {
    pub(crate) step: oa_core::StepId,
    pub(crate) title: String,
    pub(crate) risk: Risk,
}

/// State the tool adapters share with the engine during one task.
pub(crate) struct ToolRun {
    pub(crate) ctx: ToolContext,
    pub(crate) events: tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    pub(crate) plans: Mutex<HashMap<String, StepPlan>>,
    pub(crate) steps: std::sync::atomic::AtomicU32,
    pub(crate) output_max: usize,
    /// Failures and their later successes go into the conversation's ledger.
    pub(crate) recorder: Option<crate::pinned::Recorder>,
    /// An untrusted tool ran in this task (a goal the model sets now asks the user first).
    pub(crate) tainted: Arc<std::sync::atomic::AtomicBool>,
}

/// One OctoAgent tool as a pa-agent tool.
pub(crate) struct ToolAdapter {
    pub(crate) tool: Arc<dyn Tool>,
    pub(crate) name: String,
    pub(crate) description: String,
    /// The schema for the program the task started docked to.
    pub(crate) parameters: serde_json::Value,
    /// The document family `parameters` was made for (`None`: every program's schema).
    family: Option<oa_core::DocKind>,
    /// The schemas of the other families (Word, Excel, PowerPoint), made when `document.create`
    /// first switches the task to a document of that family.
    switched: [std::sync::OnceLock<serde_json::Value>; 3],
    pub(crate) run: Arc<ToolRun>,
}

impl ToolAdapter {
    /// The tool as the model sees it while the panel is docked to `app`: its schema is the one
    /// for that program ([`Tool::schema_for`]).
    pub(crate) fn new(tool: Arc<dyn Tool>, run: Arc<ToolRun>, app: Option<oa_core::AppKind>) -> Self {
        Self {
            name: tool.name().to_owned(),
            description: tool.description().to_owned(),
            parameters: tool.schema_for(app),
            family: app.and_then(oa_core::AppKind::family),
            switched: Default::default(),
            tool,
            run,
        }
    }
}

impl AgentTool for ToolAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    /// Read again for every model request: once `document.create` has switched the task to a
    /// document of another program, the model is shown that program's schema, not the one of
    /// the program the task started in. (A task that started with every program's schema keeps
    /// it: it already lists everything.)
    fn parameters(&self) -> &serde_json::Value {
        if let Some(started) = self.family
            && let Some(doc) = self.run.ctx.doc.get()
            && doc.kind != started
        {
            let slot = match doc.kind {
                oa_core::DocKind::Word => 0,
                oa_core::DocKind::Excel => 1,
                oa_core::DocKind::PowerPoint => 2,
            };
            return self.switched[slot].get_or_init(|| self.tool.schema_for(Some(doc.app)));
        }
        &self.parameters
    }

    fn label(&self) -> &str {
        &self.name
    }

    // OctoAgent repairs malformed arguments and words missing fields itself (before_tool_call).
    fn validates_arguments(&self) -> bool {
        false
    }

    // Reading may run side by side; anything that changes a document runs one call at a time.
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        (self.tool.risk(&serde_json::Value::Null) != Risk::Read).then_some(ToolExecutionMode::Sequential)
    }

    fn execute(
        self: Arc<Self>,
        tool_call_id: String,
        params: serde_json::Value,
        _signal: AbortSignal,
        _on_update: AgentToolUpdateCallback,
    ) -> pa_agent::BoxFut<'static, anyhow::Result<AgentToolResult>> {
        Box::pin(async move {
            let plan = self
                .run
                .plans
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&tool_call_id)
                .unwrap_or_else(|| StepPlan {
                    step: oa_core::StepId::new(),
                    title: self.tool.title(&params),
                    risk: self.tool.risk(&params),
                });
            match run_planned(&self.run, &self.tool, plan, params, Delivery::Model).await {
                Ok(content) => Ok(AgentToolResult::text(content)),
                Err(Failure::Cancelled) => Err(pa_agent::abort::aborted_error()),
                Err(Failure::Failed(content)) => Err(anyhow::Error::msg(content)),
            }
        })
    }
}

/// Where a result goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// To the model: capped, and untrusted output inside its envelope.
    Model,
    /// To a `script.run` program: as the tool wrote it, so JSON stays JSON. The script's own
    /// output, which may carry it on, gets the envelope instead (see `script`).
    Script,
}

/// A script keeps tool results in its memory, not in the context: a generous cap only.
pub(crate) const SCRIPT_RESULT_MAX: usize = 8 * 1024 * 1024;

/// How a tool run ended badly.
pub(crate) enum Failure {
    /// The stop button.
    Cancelled,
    /// The text the model gets ("ERROR: …", "FATAL: …").
    Failed(String),
}

/// The message of a failed call as the model gets it: in the envelope for an untrusted tool.
fn error_text(tool: &Arc<dyn Tool>, delivery: Delivery, message: &str) -> String {
    if delivery == Delivery::Model && tool.untrusted() {
        wrap_untrusted(tool.name(), message)
    } else {
        message.to_owned()
    }
}

/// Run one admitted call: its step card, the tool itself, the output cap and envelope (for the
/// model), the log.
pub(crate) async fn run_planned(
    run: &ToolRun,
    tool: &Arc<dyn Tool>,
    plan: StepPlan,
    params: serde_json::Value,
    delivery: Delivery,
) -> Result<String, Failure> {
    // The same conversion the gate judged the call on (`Gate::admit`).
    let params = crate::coerce::to_schema(&tool.schema(), params);
    // Logged before the call too: a call that never returns (a hung Office) is then still
    // attributable to its tool and arguments.
    let params_text = params.to_string();
    tracing::info!(step = ?plan.step, tool = tool.name(), args = %params_text.chars().take(300).collect::<String>(), "tool start");
    let _ = run.events.send(AgentEvent::ToolStarted {
        step: plan.step,
        tool: tool.name().to_string(),
        title: plan.title.clone(),
        risk: plan.risk,
    });
    let mut ctx = run.ctx.clone();
    ctx.step = plan.step;
    let result = tool.run(&ctx, params.clone()).await;
    if tool.carries_untrusted() {
        run.tainted.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    let (ok, content, summary, undo) = match result {
        Ok(out) => {
            let content = match delivery {
                Delivery::Script => clamp_output(&out.content, SCRIPT_RESULT_MAX),
                Delivery::Model if tool.untrusted() => {
                    wrap_untrusted(tool.name(), &clamp_output(&out.content, run.output_max))
                }
                Delivery::Model => clamp_output(&out.content, run.output_max),
            };
            (true, content, out.summary, out.undo)
        }
        Err(ToolError::Cancelled) => {
            let _ = run.events.send(AgentEvent::ToolFinished {
                step: plan.step,
                ok: false,
                summary: String::new(),
                undo: None,
            });
            return Err(Failure::Cancelled);
        }
        // An error of a tool that reads from outside can quote it (a program's output, a page):
        // the model gets it as data too.
        Err(ToolError::InvalidArgs(m) | ToolError::Retryable(m)) => (
            false,
            format!("ERROR: {}", error_text(tool, delivery, &m)),
            m,
            None,
        ),
        Err(ToolError::Fatal(m)) => (
            false,
            format!("FATAL: {}", error_text(tool, delivery, &m)),
            m,
            None,
        ),
        Err(ToolError::Denied) => (false, "ERROR: denied by user".to_string(), String::new(), None),
    };
    run.steps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Some(r) = &run.recorder {
        r.outcome(tool.as_ref(), &params, ok, &summary);
    }
    // One line per call in the local log, arguments shortened (they may carry document text):
    // enough to see which target an edit used when a result looks wrong afterwards.
    // The operation log (D5): one record per step, in every approval mode.
    let doc = run.ctx.doc.get().map(|d| d.label).unwrap_or_default();
    crate::oplog::record(
        tool.name(),
        &plan.title,
        plan.risk,
        &params_text,
        if ok { "done" } else { "failed" },
        &summary,
        &doc,
    );
    tracing::info!(
        step = ?plan.step,
        tool = tool.name(),
        ok,
        summary = %summary.chars().take(200).collect::<String>(),
        "tool call"
    );
    let _ = run.events.send(AgentEvent::ToolFinished {
        step: plan.step,
        ok,
        summary,
        undo,
    });
    if ok {
        Ok(content)
    } else {
        Err(Failure::Failed(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips() {
        for data in [&b""[..], b"a", b"ab", b"abc", b"\x00\xff\x10binary\x89PNG"] {
            let enc = base64_encode(data);
            assert_eq!(base64_decode(&enc).as_deref(), Some(data), "{enc}");
        }
        assert_eq!(base64_encode(b"Man"), "TWFu");
        assert_eq!(base64_encode(b"Ma"), "TWE=");
    }

    #[test]
    fn transcripts_survive_the_round_trip() {
        let model = Model::unknown();
        let history = vec![
            ChatMessage::User(vec![
                ContentPart::Text("写一段".into()),
                ContentPart::ImagePng(vec![1, 2, 3]),
            ]),
            ChatMessage::Assistant {
                text: "ok".into(),
                tool_calls: vec![oa_llm::ToolCall {
                    id: "c1".into(),
                    name: "document.edit".into(),
                    arguments: "{\"a\":1}".into(),
                }],
            },
            ChatMessage::Tool {
                call_id: "c1".into(),
                content: "ERROR: boom".into(),
            },
            ChatMessage::Assistant {
                text: "done".into(),
                tool_calls: vec![],
            },
        ];
        let agent = to_agent_messages(&history, &model);
        match &agent[2] {
            AgentMessage::Standard(Message::ToolResult(r)) => {
                assert!(r.is_error);
                assert_eq!(r.tool_name, "document.edit");
            }
            other => panic!("{other:?}"),
        }
        let back: Vec<ChatMessage> = agent.iter().filter_map(to_chat_message).collect();
        assert_eq!(back, history);
    }

    #[test]
    fn unrepairable_arguments_travel_as_their_raw_text() {
        let v = args_value("{bad");
        assert_eq!(v, serde_json::Value::String("{bad".into()));
        assert_eq!(args_text(&v), "{bad");
        assert_eq!(args_text(&args_value("{'a': 1}")), "{\"a\":1}");
    }

    #[test]
    fn arguments_written_out_as_a_string_twice_are_read() {
        assert_eq!(args_value(r#""{\"a\": 1}""#), serde_json::json!({ "a": 1 }));
        // A plain string stays what it was: not an object, reported as invalid arguments.
        assert_eq!(
            args_value(r#""hello""#),
            serde_json::Value::String(r#""hello""#.into())
        );
    }
}
