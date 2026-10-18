//! Shared offline doubles for the oa-workflow tests.
//!
//! A scripted model replays canned delta streams per job; a fake Office driver records every
//! request it receives. Both are pure in-memory so the whole batch pipeline runs offline.
//!
//! Each integration test binary compiles this module separately and uses only part of it, so
//! everything is `pub` and dead code is allowed at the crate root of each test binary.
#![allow(dead_code, unreachable_pub)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use oa_agent::HostServices;
use oa_agent::engine::AgentConfig;
use oa_agent::policy::{ApprovalBroker, SessionGrants};
use oa_agent::registry::ToolRegistry;
use oa_core::{AppKind, DocKind, SessionId, WindowId, WindowRef};
use oa_llm::{ChatDelta, ChatRequest, DeltaStream, LlmError, ModelConfig, StopReason, ThinkingLevel, Usage};
use oa_office::{
    DocInfo, DocSession, OfficeDriver, OfficeError, OfficeRequest, OfficeResponse, ReadResult, Reply,
    SaveTarget,
};
use oa_workflow::scheduler::{DynChatModel, Scheduler, SchedulerDeps};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Script turns
// ---------------------------------------------------------------------------

/// What one scripted turn of a job's sub-agent should do.
#[derive(Clone)]
pub enum Turn {
    /// Stream these text deltas, then Done(EndTurn).
    Text(Vec<String>),
    /// Emit one tool call, then Done(ToolCalls).
    Tool { name: String, args: serde_json::Value },
    /// Fail the stream request outright (a model client that cannot answer).
    Fail,
}

pub fn text(s: &str) -> Turn {
    Turn::Text(vec![s.to_string()])
}

pub fn tool(name: &str, args: serde_json::Value) -> Turn {
    Turn::Tool {
        name: name.to_string(),
        args,
    }
}

/// A `file.write` turn whose content is `body`.
pub fn write_file(name: &str, body: &str) -> Turn {
    tool(
        "file.write",
        serde_json::json!({ "name": name, "content": body, "overwrite": false }),
    )
}

/// A `file.write` turn with empty content (verification will flag it).
pub fn write_empty(name: &str) -> Turn {
    write_file(name, "")
}

pub fn file_write_args(name: &str) -> serde_json::Value {
    serde_json::json!({ "name": name })
}

// ---------------------------------------------------------------------------
// Scripted model
// ---------------------------------------------------------------------------

/// Shared observability of one scripted model.
#[derive(Clone, Default)]
pub struct ModelStats {
    /// Live sub-agents in flight (max observed = effective concurrency).
    active: Arc<AtomicUsize>,
    peak_active: Arc<AtomicUsize>,
    /// Total `stream` calls.
    streams: Arc<AtomicUsize>,
    /// Turns taken from the script (only counted by a `shared` model).
    turns_taken: Arc<AtomicUsize>,
    /// Every `stream` request, in order.
    requests: Arc<Mutex<Vec<ChatRequest>>>,
}

impl ModelStats {
    pub fn peak(&self) -> usize {
        self.peak_active.load(Ordering::SeqCst)
    }
    pub fn requests(&self) -> Vec<ChatRequest> {
        self.requests.lock().expect("lock").clone()
    }
    pub fn turns_taken(&self) -> usize {
        self.turns_taken.load(Ordering::SeqCst)
    }
    pub fn streams(&self) -> usize {
        self.streams.load(Ordering::SeqCst)
    }
}

impl ScriptedModel {
    /// The observability counters of this model.
    pub fn stats(&self) -> ModelStats {
        self.stats.clone()
    }
}

/// A `DynChatModel` that replays `turns` once, then fails every further request.
///
/// `shared` lets one model instance serve several jobs (to observe cross-job concurrency);
/// then the script is taken from `shared_turns` in order instead of the per-job queue.
pub struct ScriptedModel {
    turns: Mutex<VecDeque<Turn>>,
    shared_turns: Option<(Mutex<VecDeque<Turn>>, Arc<AtomicUsize>)>,
    /// Optional delay before the first delta of each turn (to simulate slow work).
    delay: std::time::Duration,
    stats: ModelStats,
}

impl ScriptedModel {
    pub fn new(turns: Vec<Turn>) -> Arc<Self> {
        Self::build(turns, None, std::time::Duration::ZERO)
    }

    pub fn with_delay(turns: Vec<Turn>, delay: std::time::Duration) -> Arc<Self> {
        Self::build(turns, None, delay)
    }

    /// One model serving many jobs: every `stream` call takes the next turn out of one shared
    /// script, so a batch of jobs replays one long script in order.
    pub fn shared(shared_turns: Vec<Turn>) -> Arc<Self> {
        let queue = Mutex::new(shared_turns.into());
        let taken = Arc::new(AtomicUsize::new(0));
        Arc::new(Self {
            turns: Mutex::new(VecDeque::new()),
            shared_turns: Some((queue, taken)),
            delay: std::time::Duration::ZERO,
            stats: ModelStats::default(),
        })
    }

    fn build(
        turns: Vec<Turn>,
        shared: Option<(Mutex<VecDeque<Turn>>, Arc<AtomicUsize>)>,
        delay: std::time::Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(turns.into()),
            shared_turns: shared,
            delay,
            stats: ModelStats::default(),
        })
    }

    fn next_turn(&self) -> Option<Turn> {
        self.stats.turns_taken.fetch_add(1, Ordering::SeqCst);
        if let Some((queue, taken)) = &self.shared_turns {
            taken.fetch_add(1, Ordering::SeqCst);
            return queue.lock().expect("lock").pop_front();
        }
        self.turns.lock().expect("lock").pop_front()
    }
}

impl DynChatModel for ScriptedModel {
    fn config(&self) -> &ModelConfig {
        static CFG: std::sync::OnceLock<ModelConfig> = std::sync::OnceLock::new();
        CFG.get_or_init(|| ModelConfig {
            provider: oa_llm::Provider::OpenAiCompatible,
            base_url: "http://localhost:1/v1".to_string(),
            model: "scripted".to_string(),
            api_key: None,
            context_tokens: 8192,
            max_output_tokens: 256,
            temperature: 0.0,
            timeout: std::time::Duration::from_secs(5),
            retries: 0,
            proxy: None,
            compat: oa_llm::Compat::default(),
            thinking: ThinkingLevel::Default,
            endpoint: Default::default(),
        })
    }

    fn stream(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<DeltaStream, LlmError>> + Send + '_>> {
        let turn = self.next_turn();
        self.stats.requests.lock().expect("lock").push(req);
        self.stats.streams.fetch_add(1, Ordering::SeqCst);
        let delay = self.delay;
        let stats = self.stats.clone();
        Box::pin(async move {
            // Hold the "active" count for the whole turn: the agent loop awaits one turn's
            // stream to completion before starting the next, so `peak` is the number of
            // sub-agents that were in flight at the same time.
            let live = stats.active.fetch_add(1, Ordering::SeqCst) + 1;
            stats.peak_active.fetch_max(live, Ordering::SeqCst);
            let _guard = ActiveGuard(stats);
            if !delay.is_zero() {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {}
                    () = tokio::time::sleep(delay) => {}
                }
            }
            if cancel.is_cancelled() {
                return Err(LlmError::Cancelled);
            }
            let deltas: Vec<Result<ChatDelta, LlmError>> = match turn {
                Some(Turn::Text(parts)) => {
                    let mut v: Vec<Result<ChatDelta, LlmError>> =
                        parts.into_iter().map(|t| Ok(ChatDelta::Text(t))).collect();
                    v.push(Ok(ChatDelta::Usage(Usage {
                        prompt_tokens: 10,
                        completion_tokens: 5,
                    })));
                    v.push(Ok(ChatDelta::Done(StopReason::EndTurn)));
                    v
                }
                Some(Turn::Tool { name, args }) => vec![
                    Ok(ChatDelta::ToolCallStart {
                        index: 0,
                        id: format!("call-{name}"),
                        name,
                    }),
                    Ok(ChatDelta::ToolCallArgs {
                        index: 0,
                        fragment: args.to_string(),
                    }),
                    Ok(ChatDelta::Done(StopReason::ToolCalls)),
                ],
                Some(Turn::Fail) | None => vec![Err(LlmError::Protocol("script exhausted".into()))],
            };
            Ok(Box::pin(futures_util::stream::iter(deltas)) as DeltaStream)
        })
    }
}

struct ActiveGuard(ModelStats);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// Fake Office driver
// ---------------------------------------------------------------------------

/// A small stateful stand-in for one Office document: answers by request kind the way the real
/// driver does (Word semantics: `Path` is the folder, `Name` the file name) and records every
/// request kind it receives.
pub struct FakeDriver {
    seen: Arc<Mutex<Vec<String>>>,
    /// (folder, file name) once saved.
    saved: Mutex<Option<(String, String)>>,
    text: String,
}

impl FakeDriver {
    /// A Word document whose body reads back as `text`.
    pub fn word(text: &str) -> Arc<Self> {
        Arc::new(Self {
            seen: Arc::new(Mutex::new(Vec::new())),
            saved: Mutex::new(None),
            text: text.to_owned(),
        })
    }

    /// Request kinds recorded so far, e.g. `["create", "info", "read", "close"]`.
    pub fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("lock").clone()
    }

    fn answer(&self, req: &OfficeRequest) -> Result<OfficeResponse, OfficeError> {
        let saved = self.saved.lock().expect("lock").clone();
        let info = |saved: &Option<(String, String)>| {
            let (dir, name) = saved
                .clone()
                .map_or((None, "文档1".to_owned()), |(d, n)| (Some(d), n));
            doc_info(AppKind::Word, &name, dir.as_deref())
        };
        match req {
            OfficeRequest::Create { .. } => Ok(OfficeResponse::Created {
                session: DocSession(9),
                info: info(&None),
                window: None,
            }),
            OfficeRequest::Info { .. } => Ok(OfficeResponse::Info(info(&saved))),
            OfficeRequest::Read { .. } => Ok(OfficeResponse::Read(ReadResult {
                data: word_summary(&self.text),
                truncated: false,
            })),
            OfficeRequest::Save {
                target: SaveTarget::SaveAs { path },
                ..
            } => {
                let p = std::path::Path::new(path);
                let dir = p.parent().map(|d| d.display().to_string()).unwrap_or_default();
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                *self.saved.lock().expect("lock") = Some((dir, name));
                Ok(OfficeResponse::Saved)
            }
            OfficeRequest::Save {
                target: SaveTarget::Save,
                ..
            } if saved.is_some() => Ok(OfficeResponse::Saved),
            OfficeRequest::Save {
                target: SaveTarget::Save,
                ..
            } => Err(OfficeError::InvalidArgument(
                "this document has never been saved".into(),
            )),
            OfficeRequest::Close { .. } => Ok(OfficeResponse::Closed),
            OfficeRequest::Apply { .. } => Err(OfficeError::Unsupported("the fake does not edit".into())),
            _ => Err(OfficeError::Unsupported("not faked".into())),
        }
    }
}

fn kind_name(req: &OfficeRequest) -> &'static str {
    match req {
        OfficeRequest::Attach { .. } => "attach",
        OfficeRequest::Create { .. } => "create",
        OfficeRequest::Detach { .. } => "detach",
        OfficeRequest::Info { .. } => "info",
        OfficeRequest::Read { .. } => "read",
        OfficeRequest::Apply { .. } => "apply",
        OfficeRequest::Invoke { .. } => "invoke",
        OfficeRequest::Describe { .. } => "describe",
        OfficeRequest::Undo { .. } => "undo",
        OfficeRequest::Select { .. } => "select",
        OfficeRequest::Save { .. } => "save",
        OfficeRequest::Close { .. } => "close",
        OfficeRequest::Open { .. } => "open",
    }
}

impl OfficeDriver for FakeDriver {
    fn submit(&self, req: OfficeRequest) -> Reply {
        self.seen.lock().expect("lock").push(kind_name(&req).to_string());
        let reply = self.answer(&req);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _ = tx.send(reply);
        rx
    }

    fn supported_apps(&self) -> Vec<AppKind> {
        vec![AppKind::Word, AppKind::Excel, AppKind::PowerPoint]
    }
}

// ---------------------------------------------------------------------------
// Host services
// ---------------------------------------------------------------------------

pub struct NoopHost;

impl HostServices for NoopHost {
    fn ocr_png(&self, _png: &[u8]) -> Result<String, String> {
        Err("no ocr".into())
    }
    fn clipboard_text(&self) -> Option<String> {
        None
    }
    fn ask_user(&self, _t: oa_core::TaskId, _q: &str, _o: &[String]) -> Result<String, String> {
        Err("no ui".into())
    }
    fn dock_to(&self, _w: &WindowRef) -> Result<(), String> {
        Err("no ui".into())
    }
}

// ---------------------------------------------------------------------------
// Office reply builders
// ---------------------------------------------------------------------------

pub fn doc_info(app: AppKind, name: &str, path: Option<&str>) -> DocInfo {
    DocInfo {
        app,
        kind: app.family().unwrap_or(DocKind::Word),
        app_version: "16.0".into(),
        name: name.into(),
        path: path.map(str::to_owned),
        saved: path.is_some(),
        read_only: false,
        protected_view: false,
        units: 1,
        size_hint: 120,
    }
}

pub fn window_ref(app: AppKind, title: &str) -> WindowRef {
    WindowRef {
        id: WindowId(1),
        pid: 4242,
        app,
        title: title.into(),
        process: "WINWORD.EXE".into(),
        class: "OpusApp".into(),
    }
}

pub fn created(app: AppKind, name: &str) -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Created {
        session: DocSession(9),
        info: doc_info(app, name, None),
        window: Some(window_ref(app, name)),
    })
}

pub fn info_reply(path: Option<&str>) -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Info(doc_info(AppKind::Word, "报告.docx", path)))
}

pub fn saved() -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Saved)
}

pub fn read_reply(data: serde_json::Value) -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Read(ReadResult {
        data,
        truncated: false,
    }))
}

pub fn closed() -> Result<OfficeResponse, OfficeError> {
    Ok(OfficeResponse::Closed)
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A scheduler wired with fakes, plus its event receiver.
pub struct Harness {
    pub scheduler: Arc<Scheduler>,
    pub events: broadcast::Receiver<AgentEventOrWorkflow>,
    pub registry: Arc<ToolRegistry>,
    pub broker: Arc<ApprovalBroker>,
}

/// The scheduler's event type, aliased so the harness field reads uniformly.
pub type AgentEventOrWorkflow = oa_workflow::WorkflowEvent;

impl Harness {
    /// Background scheduler with `background_office` as its hidden driver and `file.write`
    /// registered.
    pub fn background(office: Option<Arc<FakeDriver>>) -> Self {
        Self::build(office)
    }

    /// Foreground scheduler with `office` as its visible driver.
    pub fn foreground(office: Option<Arc<FakeDriver>>) -> Self {
        Self::build(office)
    }

    fn build(office: Option<Arc<FakeDriver>>) -> Self {
        Self::build_with(
            office,
            Arc::new(|| Err("no real model in offline tests".to_string())),
        )
    }

    /// Background scheduler whose *default* factory is scripted, for callers that cannot pass
    /// a factory per run (the `workflow.submit` tool).
    pub fn background_scripted(office: Option<Arc<FakeDriver>>, turns: Vec<Turn>) -> Self {
        Self::build_with(
            office,
            Arc::new(move || {
                Ok(oa_workflow::scheduler::JobModel::Scripted(
                    ScriptedModel::new(turns.clone()) as Arc<dyn DynChatModel>,
                ))
            }),
        )
    }

    fn build_with(office: Option<Arc<FakeDriver>>, model: oa_workflow::scheduler::ModelFactory) -> Self {
        let broker = Arc::new(ApprovalBroker::new());
        let mut reg = ToolRegistry::new();
        oa_tools::register_all(&mut reg);
        let registry = Arc::new(reg);
        let dyn_office: Option<Arc<dyn OfficeDriver>> = office.map(|d| d as Arc<dyn OfficeDriver>);
        let deps = SchedulerDeps {
            model,
            registry: Arc::clone(&registry),
            foreground_office: dyn_office.clone(),
            background_office: dyn_office,
            services: Arc::new(NoopHost),
            grants: Arc::new(SessionGrants::new()),
            broker: Arc::clone(&broker),
            agent_config: AgentConfig::default(),
            session: SessionId::new(),
            today: "2026-09-12".into(),
            year: 2026,
        };
        let scheduler = Scheduler::new(deps);
        let events = scheduler.subscribe();
        Self {
            scheduler,
            events,
            registry,
            broker,
        }
    }

    /// Answer every approval a job asks for with "allow once", as the user clicking the card in
    /// the panel would (the broker is the one the app shares between chat and batch jobs).
    pub fn auto_approve(&self) {
        let mut rx = self.scheduler.subscribe();
        let broker = Arc::clone(&self.broker);
        tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                if let oa_workflow::WorkflowEvent::Agent {
                    event: oa_agent::AgentEvent::ApprovalNeeded { request_id, .. },
                    ..
                } = ev
                {
                    broker.resolve(request_id, oa_core::bus::ApprovalDecision::AllowOnce);
                }
            }
        });
    }

    /// Drain every event currently buffered on the channel.
    pub fn drain(&mut self) -> Vec<oa_workflow::WorkflowEvent> {
        let mut out = Vec::new();
        while let Ok(e) = self.events.try_recv() {
            out.push(e);
        }
        out
    }
}

/// A factory handing every job its own scripted model built from `turns`.
pub fn scripted_factory(turns: Vec<Turn>) -> oa_workflow::scheduler::ScriptedFactory {
    Arc::new(move || -> Result<Arc<dyn DynChatModel>, String> {
        Ok(ScriptedModel::new(turns.clone()) as Arc<dyn DynChatModel>)
    })
}

/// A factory whose `i`-th call returns `turns[i]` (one script per job, in job order).
pub fn scripted_factory_per_job(scripts: Vec<Vec<Turn>>) -> oa_workflow::scheduler::ScriptedFactory {
    let next = Arc::new(AtomicUsize::new(0));
    Arc::new(move || -> Result<Arc<dyn DynChatModel>, String> {
        let i = next.fetch_add(1, Ordering::SeqCst);
        let turns = scripts.get(i).cloned().unwrap_or_else(|| vec![Turn::Fail]);
        Ok(ScriptedModel::new(turns) as Arc<dyn DynChatModel>)
    })
}

/// A factory that always fails (a model client that cannot be created).
pub fn failing_factory() -> oa_workflow::scheduler::ScriptedFactory {
    Arc::new(|| Err("the model client could not start".to_string()))
}

/// A factory whose `Err` jobs are chosen by index: `scripts[i]` is `Some(turns)` for a working
/// job, `None` for a job whose factory errors.
pub fn scripted_factory_selecting(
    scripts: Vec<Option<Vec<Turn>>>,
) -> oa_workflow::scheduler::ScriptedFactory {
    let next = Arc::new(AtomicUsize::new(0));
    Arc::new(move || -> Result<Arc<dyn DynChatModel>, String> {
        let i = next.fetch_add(1, Ordering::SeqCst);
        match scripts.get(i) {
            Some(Some(turns)) => Ok(ScriptedModel::new(turns.clone()) as Arc<dyn DynChatModel>),
            _ => Err("the model client could not start".to_string()),
        }
    })
}

/// A factory handing every job the *same* shared model (so its counters see the whole batch).
pub fn shared_model_factory(model: Arc<ScriptedModel>) -> oa_workflow::scheduler::ScriptedFactory {
    Arc::new(move || -> Result<Arc<dyn DynChatModel>, String> { Ok(model.clone() as Arc<dyn DynChatModel>) })
}

/// A factory that hands every job the same shared model replaying one long script.
pub fn shared_scripted_factory(
    turns: Vec<Turn>,
) -> (Arc<ScriptedModel>, oa_workflow::scheduler::ScriptedFactory) {
    let model = ScriptedModel::shared(turns);
    let factory = shared_model_factory(model.clone());
    (model, factory)
}

/// A fresh cancellation token (a named helper so tests read uniformly).
pub fn fresh_cancel() -> CancellationToken {
    CancellationToken::new()
}

/// The `ReadQuery::Summary` reply data a Word document should carry to verify clean.
pub fn word_summary(text: &str) -> serde_json::Value {
    serde_json::json!({ "text": text })
}

/// The canned `ModelConfig` every scripted model reports (a stable offline endpoint).
pub fn scripted_config() -> ModelConfig {
    ModelConfig {
        provider: oa_llm::Provider::OpenAiCompatible,
        base_url: "http://localhost:1/v1".to_string(),
        model: "scripted".to_string(),
        api_key: None,
        context_tokens: 8192,
        max_output_tokens: 256,
        temperature: 0.0,
        timeout: std::time::Duration::from_secs(5),
        retries: 0,
        proxy: None,
        compat: oa_llm::Compat::default(),
        thinking: ThinkingLevel::Default,
        endpoint: Default::default(),
    }
}
