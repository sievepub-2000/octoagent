//! Agent host (§10): runs the agent loop beside the UI and relays what it does back to the UI.
//!
//! The UI thread owns one [`AgentHost`]. The loop itself runs on a small tokio runtime (model
//! requests stream over the network; Office calls wait on the STA workers), and everything it
//! reports comes back as [`UiMsg`]s over a channel the controller drains with a timer — the same
//! pattern as document reading. Nothing here touches Slint, so this file has no UI types in it and
//! the model/settings mapping is unit-testable.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use oa_agent::engine::{AgentConfig, AgentRunResult, Conversation, TaskDeps, TaskInput};
use oa_agent::policy::{ApprovalBroker, ApprovalPolicy, SessionGrants};
use oa_agent::registry::ToolRegistry;
use oa_agent::{AgentEvent, AttachedDoc, DocSlot, HostServices, ToolContext, WorkMode};
use oa_core::bus::ApprovalDecision;
use oa_core::settings::{AgentLanguage, LlmProfile, LlmSettings, ProviderKind, ThinkingSetting};
use oa_core::{SessionId, TaskId, WindowRef};
use oa_office::{OfficeDriver, OfficeRequest, OfficeResponse, RunControl, UndoToken, WriteMode};
use tokio_util::sync::CancellationToken;

/// What the agent side tells the UI thread.
#[derive(Debug)]
pub enum UiMsg {
    /// An event of a running task.
    Agent { task: TaskId, event: AgentEvent },
    /// The task is over (its last event, `Finished`, was sent before this).
    Ended { task: TaskId, result: AgentRunResult },
    /// A tool created a document: dock the panel to its window.
    DockTo(WindowRef),
    /// The docked window is now attached through the object model (or could not be).
    Attached(Result<String, String>),
    /// A one-line note for the conversation.
    Notice(String),
    /// Progress of a batch submitted through `workflow.submit` (§11.2).
    Workflow(oa_workflow::WorkflowEvent),
}

/// How one agent lifetime is set up. The mode is fixed until the agent is rebuilt (§11.0).
pub struct HostOptions {
    pub mode: WorkMode,
    /// Visible driver in the foreground, hidden driver in the background.
    pub office: Option<Arc<dyn OfficeDriver>>,
    /// Where background files go (created on first use).
    pub output_dir: PathBuf,
    /// Files produced at the same time in the background.
    pub concurrency: usize,
    /// Runs when the host shuts down, off the UI thread (quits hidden Office instances).
    pub on_shutdown: Option<Box<dyn FnOnce() + Send>>,
    /// Folders file tools may use besides the default one (`security.allowed_dirs`, expanded).
    pub allowed_dirs: Vec<PathBuf>,
    /// Enabled skills (offered in the prompt, loaded with `skill.load`).
    pub skills: Arc<Vec<oa_tools::skills::SkillInfo>>,
    /// Enabled MCP servers (reached with `mcp.list` / `mcp.call`).
    pub mcp: Vec<oa_tools::mcp::ServerSpec>,
    /// The local knowledge base (`kb.search` / `kb.read`), when it opened.
    pub kb: Option<Arc<oa_kb::KnowledgeBase>>,
    /// Scholarly search (`research.search` / `research.verify`), when the user turned it on.
    pub research: Option<Arc<oa_research::Research>>,
}

struct Running {
    task: TaskId,
    cancel: CancellationToken,
    control: RunControl,
}

/// Host services the tools may call; the UI-bound ones are forwarded to the UI thread.
struct UiServices {
    tx: std::sync::mpsc::Sender<UiMsg>,
}

impl HostServices for UiServices {
    fn ocr_png(&self, _png: &[u8]) -> Result<String, String> {
        Err("OCR is not available yet".into())
    }
    fn clipboard_text(&self) -> Option<String> {
        None
    }
    fn ask_user(&self, _task: TaskId, _question: &str, _options: &[String]) -> Result<String, String> {
        // The prompt tells the model to ask in its reply and end the turn instead.
        Err("ask the user in your reply and end the turn".into())
    }
    fn dock_to(&self, window: &WindowRef) -> Result<(), String> {
        self.tx.send(UiMsg::DockTo(window.clone())).map_err(|e| e.to_string())
    }
    #[cfg(windows)]
    fn recycle(&self, path: &std::path::Path) -> Result<(), String> {
        oa_platform_windows::windows_sys::recycle(path)
    }
}

/// The agent side of one panel.
pub struct AgentHost {
    /// (name, one line) of the skills and MCP servers offered to the model.
    skill_index: Vec<(String, String)>,
    rt: tokio::runtime::Runtime,
    mode: WorkMode,
    output_dir: Arc<PathBuf>,
    registry: Arc<ToolRegistry>,
    grants: Arc<SessionGrants>,
    broker: Arc<ApprovalBroker>,
    office: Option<Arc<dyn OfficeDriver>>,
    doc: DocSlot,
    conversation: Arc<tokio::sync::Mutex<Conversation>>,
    session: SessionId,
    services: Arc<UiServices>,
    /// Model the batch workers use: the one of the last task, so they follow profile edits.
    job_model: Arc<Mutex<Option<oa_llm::ModelConfig>>>,
    tx: std::sync::mpsc::Sender<UiMsg>,
    rx: std::sync::mpsc::Receiver<UiMsg>,
    running: RefCell<Option<Running>>,
    allowed_dirs: Arc<Vec<PathBuf>>,
    /// A window the panel was docked to while a task ran: attached when the task ends, so the
    /// running task keeps writing into the document it started with.
    pending_attach: RefCell<Option<WindowRef>>,
    on_shutdown: Option<Box<dyn FnOnce() + Send>>,
}

impl AgentHost {
    pub fn new(opts: HostOptions) -> anyhow::Result<AgentHost> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("oa-agent")
            .enable_all()
            .build()?;
        let (tx, rx) = std::sync::mpsc::channel();
        let services = Arc::new(UiServices { tx: tx.clone() });
        let grants = Arc::new(SessionGrants::new());
        let broker = Arc::new(ApprovalBroker::new());
        let session = SessionId::new();
        let job_model: Arc<Mutex<Option<oa_llm::ModelConfig>>> = Arc::new(Mutex::new(None));

        // Workers get every tool except `workflow.submit`: a job must not start another batch.
        let mut worker_tools = ToolRegistry::new();
        oa_tools::register_all(&mut worker_tools);
        let factory_model = Arc::clone(&job_model);
        let today = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
        let (fg, bg) = match opts.mode {
            WorkMode::Foreground => (opts.office.clone(), None),
            WorkMode::Background => (None, opts.office.clone()),
        };
        let scheduler = oa_workflow::Scheduler::new(oa_workflow::SchedulerDeps {
            model: Arc::new(move || {
                let cfg = factory_model.lock().map_err(|_| "model settings unavailable".to_owned())?.clone();
                let cfg = cfg.ok_or_else(|| "no model configured".to_owned())?;
                oa_llm::client(cfg).map(oa_workflow::scheduler::JobModel::Real).map_err(|e| e.to_string())
            }),
            registry: Arc::new(worker_tools),
            foreground_office: fg,
            background_office: bg,
            services: Arc::clone(&services) as Arc<dyn HostServices>,
            grants: Arc::clone(&grants),
            broker: Arc::clone(&broker),
            agent_config: AgentConfig::default(),
            session,
            today: format!("{:04}-{:02}-{:02}", today.year(), u8::from(today.month()), today.day()),
            year: today.year(),
        });
        let mut events = scheduler.subscribe();
        let relay_tx = tx.clone();
        rt.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match events.recv().await {
                    Ok(ev) => {
                        if relay_tx.send(UiMsg::Workflow(ev)).is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(n)) => tracing::warn!(n, "workflow events dropped"),
                    Err(RecvError::Closed) => break,
                }
            }
        });

        let mut registry = ToolRegistry::new();
        oa_tools::register_all(&mut registry);
        // Skills and MCP servers: the model sees their index in the system prompt (`skill_index`)
        // and reaches them through these tools. The hub (and the servers it started) goes away
        // with the registry when the agent is replaced.
        let mut skill_index: Vec<(String, String)> =
            opts.skills.iter().map(|s| (s.name.clone(), s.description.chars().take(160).collect())).collect();
        if !opts.skills.is_empty() {
            registry.register(Arc::new(oa_tools::skills::SkillLoad(Arc::clone(&opts.skills))));
            registry.register(Arc::new(oa_tools::skills::SkillRead(Arc::clone(&opts.skills))));
        }
        if let Some(kb) = &opts.kb {
            skill_index.push(("kb".into(), "the user's knowledge base (their documents and saved pages) - look things up with kb.search".into()));
            registry.register(Arc::new(crate::knowledge::KbSearch(Arc::clone(kb))));
            registry.register(Arc::new(crate::knowledge::KbRead(Arc::clone(kb))));
        }
        if let Some(research) = &opts.research {
            skill_index.push(("research".into(), "scholarly papers (OpenAlex, Crossref) - find sources with research.search, check every citation with research.verify before it goes into a document".into()));
            registry.register(Arc::new(oa_research::ResearchSearch(Arc::clone(research))));
            registry.register(Arc::new(oa_research::ResearchVerify(Arc::clone(research))));
        }
        if !opts.mcp.is_empty() {
            for s in &opts.mcp {
                skill_index.push((format!("mcp:{}", s.name), "MCP server - see its tools with mcp.list, run one with mcp.call".into()));
            }
            let hub = Arc::new(oa_tools::mcp::McpHub::new(opts.mcp.clone()));
            registry.register(Arc::new(oa_tools::mcp::McpList(Arc::clone(&hub))));
            registry.register(Arc::new(oa_tools::mcp::McpCall(hub)));
        }
        // Batch generation is what background mode is for. In the foreground the agent works in
        // the window the user watches: offering the batch tool there made it split a paper into
        // twelve chapter "jobs" that never appeared in the visible document (2026-09-26).
        if opts.mode == WorkMode::Background {
            oa_workflow::register(&mut registry, scheduler, opts.mode, opts.concurrency);
        }
        Ok(AgentHost {
            skill_index,
            rt,
            mode: opts.mode,
            output_dir: Arc::new(opts.output_dir),
            registry: Arc::new(registry),
            grants,
            broker,
            office: opts.office,
            doc: DocSlot::new(None),
            conversation: Arc::new(tokio::sync::Mutex::new(Conversation::new(AgentConfig::default()))),
            session,
            services,
            job_model,
            tx,
            rx,
            running: RefCell::new(None),
            allowed_dirs: Arc::new(opts.allowed_dirs),
            pending_attach: RefCell::new(None),
            on_shutdown: opts.on_shutdown,
        })
    }

    /// The mode this agent runs in, fixed for its lifetime.
    pub fn mode(&self) -> WorkMode {
        self.mode
    }

    /// Stop everything and release Office (§11.0: switching modes rebuilds the agent). Blocks
    /// the caller for at most a few seconds while running tasks wind down.
    pub fn shutdown(mut self) {
        self.stop();
        let on_shutdown = self.on_shutdown.take();
        let AgentHost { rt, .. } = self;
        rt.shutdown_timeout(std::time::Duration::from_secs(3));
        if let Some(f) = on_shutdown {
            // Quitting hidden instances waits on the STA workers; keep the UI responsive.
            let _ = std::thread::Builder::new().name("oa-office-quit".into()).spawn(f);
        }
    }

    /// A task is running.
    pub fn busy(&self) -> bool {
        self.running.borrow().is_some()
    }

    /// Next message for the UI thread, if any.
    pub fn try_recv(&self) -> Option<UiMsg> {
        let msg = self.rx.try_recv().ok()?;
        if let UiMsg::Ended { task, .. } = &msg {
            let finished = {
                let mut running = self.running.borrow_mut();
                let mine = running.as_ref().is_some_and(|r| r.task == *task);
                if mine {
                    *running = None;
                }
                mine
            };
            // The task is over: now switch to the window the panel was docked to meanwhile.
            if finished {
                if let Some(window) = self.pending_attach.borrow_mut().take() {
                    self.attach(&window);
                }
            }
        }
        Some(msg)
    }

    /// The document the agent works on, if attached.
    pub fn document(&self) -> Option<AttachedDoc> {
        self.doc.get()
    }

    /// Attach `window` through the object model so the tools can drive it. Windows without one
    /// (Notepad, WordPad) are left unattached; the keyboard channel serves them.
    pub fn attach(&self, window: &WindowRef) {
        let Some(office) = self.office.clone() else { return };
        // A background agent never touches the user's windows (§11.3).
        if self.mode == WorkMode::Background {
            return;
        }
        // A task is running: it keeps the document it works on, whatever the user docks the
        // panel to (or activates) meanwhile; the switch happens when the task ends.
        if self.busy() {
            let same = self.doc.get().is_some_and(|d| d.window.as_ref().is_some_and(|w| w.id == window.id));
            if !same {
                let label = self.doc.get().map(|d| d.label).unwrap_or_default();
                *self.pending_attach.borrow_mut() = Some(window.clone());
                let _ = self.tx.send(UiMsg::Notice(format!(
                    "正在处理「{label}」，这个任务会继续写在原文档里；任务结束后再切换到「{}」。",
                    window.title
                )));
            }
            return;
        }
        self.pending_attach.borrow_mut().take();
        if !window.app.has_object_model() {
            self.doc.set(None);
            return;
        }
        if self.doc.get().is_some_and(|d| d.window.as_ref().is_some_and(|w| w.id == window.id)) {
            return;
        }
        let (doc, tx, window) = (self.doc.clone(), self.tx.clone(), window.clone());
        self.rt.spawn(async move {
            let reply = office.submit(OfficeRequest::Attach { window: window.clone() }).await;
            let msg = match reply {
                Ok(Ok(OfficeResponse::Attached { session, info })) => {
                    let label = format!("{} · {}", app_label(info.kind), info.name);
                    doc.set(Some(AttachedDoc { session, app: info.app, kind: info.kind, label: label.clone(), window: Some(window) }));
                    Ok(label)
                }
                Ok(Ok(other)) => Err(format!("unexpected reply: {other:?}")),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err("the Office driver stopped".into()),
            };
            let _ = tx.send(UiMsg::Attached(msg));
        });
    }

    /// The panel left its document. A running task keeps its document until it ends.
    pub fn detach(&self) {
        if self.busy() {
            return;
        }
        self.doc.set(None);
    }

    /// Start a task. Returns its id, or `None` when one is already running.
    pub fn send(&self, model: oa_llm::AnyModel, cfg: AgentConfig, input: TaskInput) -> Option<TaskId> {
        if self.busy() {
            return None;
        }
        let task = TaskId::new();
        let (cancel, control) = (CancellationToken::new(), RunControl::new());
        let deps = TaskDeps {
            model: Arc::new(model),
            registry: Arc::clone(&self.registry),
            grants: Arc::clone(&self.grants),
            broker: Arc::clone(&self.broker),
            tool_ctx: ToolContext {
                mode: self.mode,
                output_dir: (self.mode == WorkMode::Background).then(|| Arc::clone(&self.output_dir)),
                session: self.session,
                task,
                step: oa_core::StepId::new(),
                doc: self.doc.clone(),
                office: self.office.clone(),
                // Decision 2026-09-25 #8: no typing rhythm for the object-model channel; the user
                // watches the real window and may edit it at the same time.
                write_mode: WriteMode::Instant,
                control: control.clone(),
                progress: Arc::new(|_| {}),
                allowed_dirs: Arc::clone(&self.allowed_dirs),
                services: Arc::clone(&self.services) as Arc<dyn HostServices>,
            },
        };
        let (conversation, tx, token) = (Arc::clone(&self.conversation), self.tx.clone(), cancel.clone());
        self.rt.spawn(async move {
            let (etx, mut erx) = tokio::sync::mpsc::unbounded_channel();
            let relay_tx = tx.clone();
            let relay = tokio::spawn(async move {
                while let Some(event) = erx.recv().await {
                    let _ = relay_tx.send(UiMsg::Agent { task, event });
                }
            });
            let result = {
                let mut conv = conversation.lock().await;
                conv.set_config(cfg);
                conv.run_task(input, &deps, token, etx).await
            };
            // The sender went away with `run_task`; wait for the relay to flush every event so
            // `Ended` is really the last message of the task.
            let _ = relay.await;
            let _ = tx.send(UiMsg::Ended { task, result });
        });
        *self.running.borrow_mut() = Some(Running { task, cancel, control });
        Some(task)
    }

    /// The model batch workers use from now on (the chat task's own).
    pub fn set_job_model(&self, config: oa_llm::ModelConfig) {
        if let Ok(mut slot) = self.job_model.lock() {
            *slot = Some(config);
        }
    }

    /// Stop the running task (the Stop button).
    pub fn stop(&self) {
        if let Some(r) = self.running.borrow().as_ref() {
            r.control.cancel();
            r.cancel.cancel();
        }
    }

    /// The user answered an approval card.
    pub fn resolve_approval(&self, request_id: u64, decision: ApprovalDecision) -> bool {
        self.broker.resolve(request_id, decision)
    }

    /// Undo one agent step (the step card's "undo").
    pub fn undo(&self, token: UndoToken) {
        let Some(office) = self.office.clone() else { return };
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let note = match office.submit(OfficeRequest::Undo { token, snapshot: None }).await {
                Ok(Ok(_)) => None,
                Ok(Err(e)) => Some(e.to_string()),
                Err(_) => Some("the Office driver stopped".into()),
            };
            if let Some(n) = note {
                let _ = tx.send(UiMsg::Notice(n));
            }
        });
    }

    /// Continue a saved conversation: the agent's context becomes `messages` (grants forgotten).
    pub fn load_conversation(&self, messages: Vec<oa_llm::ChatMessage>) {
        self.stop();
        self.grants.clear();
        let conversation = Arc::clone(&self.conversation);
        self.rt.spawn(async move {
            let mut conv = conversation.lock().await;
            *conv = Conversation::new(AgentConfig::default());
            conv.restore(messages);
        });
    }

    /// Skills and MCP servers for the system prompt.
    pub fn skill_index(&self) -> Vec<(String, String)> {
        self.skill_index.clone()
    }

    /// Start over: a new conversation, grants forgotten.
    pub fn reset(&self) {
        self.stop();
        self.grants.clear();
        let conversation = Arc::clone(&self.conversation);
        self.rt.spawn(async move {
            *conversation.lock().await = Conversation::new(AgentConfig::default());
        });
    }
}

/// "Word" / "Excel" / "PowerPoint" for document labels.
fn app_label(kind: oa_core::DocKind) -> &'static str {
    match kind {
        oa_core::DocKind::Word => "Word",
        oa_core::DocKind::Excel => "Excel",
        oa_core::DocKind::PowerPoint => "PowerPoint",
    }
}

/// The scholarly search client when `research.enabled` is on. It goes through the same proxy as
/// the models (`llm.proxy`, else the system proxy).
pub fn research_client(settings: &oa_core::settings::Settings) -> Option<Arc<oa_research::Research>> {
    if !settings.research.enabled {
        return None;
    }
    let cfg = oa_research::ResearchConfig {
        mailto: settings.research.email.clone().filter(|m| m.contains('@')),
        proxy: settings.llm.proxy.clone().filter(|p| !p.trim().is_empty()),
        ..Default::default()
    };
    match oa_research::Research::new(cfg) {
        Ok(r) => Some(Arc::new(r)),
        Err(e) => {
            tracing::warn!("scholarly search is off: {e}");
            None
        }
    }
}

/// The profile tasks run with: `llm.role_mapping.chat`, else `llm.default_profile`, else the first.
pub fn chat_profile(llm: &LlmSettings) -> Option<&LlmProfile> {
    let wanted = llm.role_mapping.chat.as_deref().unwrap_or(&llm.default_profile);
    llm.profiles.iter().find(|p| p.id == wanted).or_else(|| llm.profiles.first())
}

/// Build the model client config for a profile. `api_key` comes from the OS credential store.
pub fn model_config(profile: &LlmProfile, llm: &LlmSettings, api_key: Option<String>) -> oa_llm::ModelConfig {
    let provider = match profile.provider {
        ProviderKind::Anthropic => oa_llm::Provider::Anthropic,
        ProviderKind::Gemini => oa_llm::Provider::Gemini,
        ProviderKind::OpenAiResponses => oa_llm::Provider::OpenAiResponses,
        ProviderKind::OpenAiCompatible => oa_llm::Provider::OpenAiCompatible,
    };
    oa_llm::ModelConfig {
        provider,
        base_url: profile.base_url.clone(),
        model: profile.model.clone(),
        api_key: api_key.filter(|k| !k.trim().is_empty()),
        context_tokens: profile.context_tokens,
        max_output_tokens: profile.max_output_tokens,
        temperature: profile.temperature,
        timeout: std::time::Duration::from_secs(u64::from(profile.timeout_s.max(llm.timeout_s).max(10))),
        retries: llm.retry,
        proxy: llm.proxy.clone().filter(|p| !p.trim().is_empty()),
        compat: compat_for(&profile.preset),
        thinking: thinking_level(profile.thinking),
    }
}

/// Dialect of a profile's preset: a local runtime preset, a models.dev provider id, or generic.
pub fn compat_for(preset: &str) -> oa_llm::Compat {
    match oa_llm::catalog::LOCAL_PRESETS.iter().find(|p| p.id == preset) {
        // A self-hosted runtime is always reached directly (see `Compat::direct`).
        Some(local) => oa_llm::Compat { thinking_wire: local.thinking_wire, direct: true, ..oa_llm::Compat::default() },
        None => oa_llm::Compat::for_provider(preset),
    }
}

fn thinking_level(t: ThinkingSetting) -> oa_llm::ThinkingLevel {
    match t {
        ThinkingSetting::Default => oa_llm::ThinkingLevel::Default,
        ThinkingSetting::Off => oa_llm::ThinkingLevel::Off,
        ThinkingSetting::Low => oa_llm::ThinkingLevel::Low,
        ThinkingSetting::Medium => oa_llm::ThinkingLevel::Medium,
        ThinkingSetting::High => oa_llm::ThinkingLevel::High,
        ThinkingSetting::Max => oa_llm::ThinkingLevel::Max,
    }
}

/// Engine configuration from `agent.*` settings.
pub fn agent_config(s: &oa_core::settings::AgentSettings, ui_locale: &str) -> AgentConfig {
    use oa_core::settings::ApprovalPolicy as P;
    AgentConfig {
        max_steps: s.max_steps,
        context_budget_bytes: usize::try_from(s.context_budget_kb).unwrap_or(256).saturating_mul(1024),
        policy: match s.approval_policy {
            P::EveryStep => ApprovalPolicy::EveryStep,
            P::DangerousOnly => ApprovalPolicy::DangerousOnly,
            P::FullAuto => ApprovalPolicy::FullAuto,
        },
        reply_language: match s.language {
            AgentLanguage::FollowUi => ui_locale.to_owned(),
            AgentLanguage::FollowUser | AgentLanguage::Fixed => "follow the user".to_owned(),
        },
        extra_prompt: Some(s.system_prompt_extra.clone()).filter(|e| !e.trim().is_empty()),
        ..AgentConfig::default()
    }
}

/// Snake-case name of a risk, as the approval card's translation context expects.
pub fn risk_name(r: oa_agent::Risk) -> &'static str {
    use oa_agent::Risk as R;
    match r {
        R::Read => "read",
        R::EditDoc => "edit_doc",
        R::SaveFile => "save_file",
        R::FileSystem => "file_system",
        R::Network => "network",
        R::External => "external",
        R::Destructive => "destructive",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_profile_talks_to_omlx_with_thinking_off() {
        let llm = LlmSettings::default();
        let p = chat_profile(&llm).expect("a default profile");
        let cfg = model_config(p, &llm, Some("k".into()));
        assert_eq!(cfg.base_url, "http://2.2.2.2:8000/v1");
        assert_eq!(cfg.compat.thinking_wire, oa_llm::ThinkingWire::ChatTemplateKwargs);
        assert_eq!(cfg.thinking, oa_llm::ThinkingLevel::Off);
        assert_eq!(cfg.api_key.as_deref(), Some("k"));
    }

    #[test]
    fn every_protocol_reaches_its_own_adapter() {
        let llm = LlmSettings::default();
        let mut p = llm.profiles[0].clone();
        for (kind, want) in [
            (ProviderKind::Gemini, oa_llm::Provider::Gemini),
            (ProviderKind::OpenAiResponses, oa_llm::Provider::OpenAiResponses),
            (ProviderKind::Anthropic, oa_llm::Provider::Anthropic),
            (ProviderKind::OpenAiCompatible, oa_llm::Provider::OpenAiCompatible),
        ] {
            p.provider = kind;
            assert_eq!(model_config(&p, &llm, None).provider, want);
        }
        p.preset = "google".into();
        assert_eq!(compat_for(&p.preset).thinking_wire, oa_llm::ThinkingWire::GeminiThinking);
    }

    #[test]
    fn self_hosted_presets_connect_directly_and_cloud_ones_do_not() {
        assert!(compat_for("vllm").direct, "the default local profile (omlx on 2.2.2.2) bypasses proxies");
        assert!(compat_for("ollama").direct);
        assert!(!compat_for("openai").direct, "cloud providers keep the system proxy");
        assert!(!compat_for("").direct);
    }

    #[test]
    fn scholarly_search_is_off_until_turned_on() {
        let mut settings = oa_core::settings::Settings::default();
        assert!(research_client(&settings).is_none(), "nothing leaves the computer by default");
        settings.research.enabled = true;
        settings.research.email = Some("not an address".into());
        assert!(research_client(&settings).is_some());
    }

    #[test]
    fn a_blank_key_is_no_key() {
        let llm = LlmSettings::default();
        let cfg = model_config(&llm.profiles[0], &llm, Some("  ".into()));
        assert_eq!(cfg.api_key, None);
    }

    #[test]
    fn catalog_presets_pick_their_dialect() {
        assert_eq!(compat_for("openai").max_tokens_field, oa_llm::MaxTokensField::MaxCompletionTokens);
        assert_eq!(compat_for("alibaba-cn").thinking_wire, oa_llm::ThinkingWire::EnableThinking);
        assert_eq!(compat_for("").thinking_wire, oa_llm::ThinkingWire::None);
    }

    #[test]
    fn the_chat_role_mapping_wins_over_the_default() {
        let mut llm = LlmSettings::default();
        let mut other = llm.profiles[0].clone();
        other.id = "second".into();
        llm.profiles.push(other);
        llm.role_mapping.chat = Some("second".into());
        assert_eq!(chat_profile(&llm).map(|p| p.id.as_str()), Some("second"));
        llm.role_mapping.chat = Some("missing".into());
        assert_eq!(chat_profile(&llm).map(|p| p.id.as_str()), Some("local-qwen"), "falls back to the first profile");
    }

    #[test]
    fn agent_settings_map_onto_the_engine() {
        let s = oa_core::settings::AgentSettings {
            approval_policy: oa_core::settings::ApprovalPolicy::FullAuto,
            context_budget_kb: 128,
            language: AgentLanguage::FollowUi,
            ..Default::default()
        };
        let cfg = agent_config(&s, "zh-CN");
        assert_eq!(cfg.policy, ApprovalPolicy::FullAuto);
        assert_eq!(cfg.context_budget_bytes, 128 * 1024);
        assert_eq!(cfg.reply_language, "zh-CN");
        assert_eq!(cfg.extra_prompt, None);
    }
}
