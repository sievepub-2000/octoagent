//! Agent host (§10): runs the agent loop beside the UI and relays what it does back to the UI.
//!
//! The UI thread owns one [`AgentHost`]. The loop itself runs on a small tokio runtime (model
//! requests stream over the network; Office calls wait on the STA workers), and everything it
//! reports comes back as [`UiMsg`]s over a channel the controller drains with a timer — the same
//! pattern as document reading. Nothing here touches Slint, so this file has no UI types in it and
//! the model/settings mapping is unit-testable.

use oa_agent::interrupt::{Choice, Interruption, Judgement};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use oa_agent::engine::{AgentConfig, AgentRunResult, Conversation, TaskDeps, TaskInput};
use oa_agent::policy::{ApprovalBroker, ApprovalPolicy, LivePolicy, SessionGrants};
use oa_agent::registry::ToolRegistry;
use oa_agent::{
    AgentEvent, AttachedDoc, DocSlot, HostServices, Risk, Tool, ToolContext, ToolError, ToolOutput, WorkMode,
};
use oa_core::bus::ApprovalDecision;
use oa_core::settings::{AgentLanguage, LlmProfile, LlmSettings, ProviderKind, ThinkingSetting};
use oa_core::{SessionId, TaskId, WindowRef};
use oa_kernel::{Context, Deps, FnPlugin, Kernel, PluginHandle};
use oa_office::kernel_plugin::OfficeDriverPlugin;
use oa_office::{OfficeDriver, OfficeRequest, OfficeResponse, RunControl, UndoToken, WriteMode};
use oa_tools::plugin::{DocumentToolsPlugin, ToolHub, ToolHubPlugin, contribute};
use oa_workflow::plugin::{SchedulerDepsFactory, WorkflowPlugin};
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
    /// `file.show`: open this file in its own program in front of the user and dock to it.
    ShowFile(std::path::PathBuf),
    /// The docked window is now attached through the object model (or could not be).
    Attached(Result<String, String>),
    /// A one-line note for the conversation.
    Notice(String),
    /// Progress of a batch submitted through `workflow.submit` (§11.2).
    Workflow(oa_workflow::WorkflowEvent),
    /// A memory edit from the memory page finished (or failed, with why).
    MemoryChanged(Result<(), String>),
}

/// The tool that closes the task's own document.
const CLOSE_TOOL: &str = "document.close";
/// How long after it the window going away is its doing.
const OWN_CLOSE_FOR: std::time::Duration = std::time::Duration::from_secs(10);

/// Attach `window` through the object model into `doc`: its label, or why not. A busy or hung
/// Office must not leave the attach pending for ever (2026-10-01: it never answered, and the agent
/// kept writing into the previous document).
async fn attach_window(
    office: &Arc<dyn OfficeDriver>,
    doc: &DocSlot,
    window: WindowRef,
) -> Result<String, String> {
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        office.submit(OfficeRequest::Attach {
            window: window.clone(),
        }),
    )
    .await;
    match reply {
        Err(_) => Err("Office did not answer within 30 s".into()),
        Ok(Ok(Ok(OfficeResponse::Attached { session, info }))) => {
            let label = format!("{} · {}", app_label(info.kind), info.name);
            doc.set(Some(AttachedDoc {
                session,
                app: info.app,
                kind: info.kind,
                label: label.clone(),
                window: Some(window),
            }));
            Ok(label)
        }
        Ok(Ok(Ok(other))) => Err(format!("unexpected reply: {other:?}")),
        Ok(Ok(Err(e))) => Err(e.to_string()),
        Ok(Err(_)) => Err("the Office driver stopped".into()),
    }
}

/// "N skills were drafted" for the conversation.
fn skills_drafted_note(n: usize) -> String {
    oa_i18n::tf(
        "The agent drafted {} skill(s) from what it learned. Review them under Long-term memory → Proposed skills; nothing is used until you add it.",
        &[&n.to_string()],
    )
}

/// Builds the Office driver plugin of a work mode (visible driver in the foreground, hidden
/// instances in the background).
pub type OfficePlugins = Arc<dyn Fn(WorkMode) -> OfficeDriverPlugin + Send + Sync>;

/// How one agent lifetime is set up. Everything but the mode is fixed until the agent is rebuilt;
/// the mode switches by reloading the Office and workflow plugins (§11.0).
pub struct HostOptions {
    pub mode: WorkMode,
    /// The Office driver plugins; `None` where there is no Office (not Windows).
    pub office: Option<OfficePlugins>,
    /// Where background files go (created on first use).
    pub output_dir: PathBuf,
    /// Files produced at the same time in the background.
    pub concurrency: usize,
    /// Limits of every background batch (`agent.batch_max_*`).
    pub budget: oa_workflow::Budget,
    /// Folders file tools may use besides the default one (`security.allowed_dirs`, expanded).
    pub allowed_dirs: Vec<PathBuf>,
    /// Enabled skills (offered in the prompt, loaded with `skill.load`).
    pub skills: Arc<Vec<oa_tools::skills::SkillInfo>>,
    /// Enabled MCP servers (reached with `mcp.list` / `mcp.call`).
    pub mcp: Vec<oa_tools::mcp::ServerSpec>,
    /// Installed command-line tools (reached with `cli.list` / `cli.run`).
    pub cli: Vec<oa_tools::cli::CliSpec>,
    /// prime-agent as a sub-agent (`prime.delegate`), when the user set it up.
    pub prime: Option<oa_tools::prime::PrimeSpec>,
    /// The resident guard's upkeep worker reflects on finished tasks and drafts skills
    /// (`octoagent --maintain`); this process only records them.
    pub upkeep_elsewhere: bool,
    /// The local knowledge base (`kb.search` / `kb.read`), when it opened.
    pub kb: Option<Arc<oa_kb::KnowledgeBase>>,
    /// Hybrid search over `kb` (vectors when `kb.embedding_profile` is set).
    pub kb_search: Option<Arc<oa_kb::HybridSearch>>,
    /// Scholarly search (`research.search` / `research.verify`), when the user turned it on.
    pub research: Option<Arc<oa_research::Research>>,
    /// Diagrams (`diagram.render`), when the user turned them on.
    pub diagrams: Option<Arc<oa_diagram::Diagrams>>,
    /// Image generation (`image.generate`), when the user turned it on and it is configured.
    pub images: Option<Arc<oa_image::Images>>,
    /// Where `paint.draw` keeps a PNG of every picture it pastes into Paint.
    pub pictures: PathBuf,
    /// The user's tool rules (`hooks.enabled`), already parsed.
    pub hooks: Option<oa_hooks::RulesPlugin>,
    /// The chat model when the agent starts. The workflow plugin needs a model to load; batch
    /// jobs still use the model of the last chat task (`set_job_model`).
    pub model: Option<oa_llm::ModelConfig>,
    /// Long-term memory (`memory.enabled`); it loads once the model is there.
    pub memory: Option<oa_memory::MemoryPlugin>,
    /// The agent's own browser (`browser.enabled`); it starts on the first `browser.*` call.
    pub browser: Option<oa_browser::BrowserPlugin>,
    /// Operating other programs (`desktop.enabled`; Windows only).
    pub desktop: bool,
    /// Tools of the other Office programs installed here (OneNote, Outlook, Access …), with one
    /// skill-index line per program (`oa_office_com::apps`). Empty off Windows.
    pub app_tools: Vec<Arc<dyn Tool>>,
    pub app_skills: Vec<(String, String)>,
}

struct Running {
    task: TaskId,
    cancel: CancellationToken,
    control: RunControl,
}

/// Host services the tools may call; the UI-bound ones are forwarded to the UI thread.
struct UiServices {
    tx: std::sync::mpsc::Sender<UiMsg>,
    /// The window the panel is docked to while a task runs (set when the task starts).
    docked: Arc<Mutex<Option<WindowRef>>>,
    /// The conversation's goal (batch jobs pass it to their sub-agents).
    pinned: oa_agent::pinned::Pinned,
}

#[cfg(windows)]
use oa_desktop::editor::EditorWindow;

impl HostServices for UiServices {
    #[cfg(windows)]
    fn text_window(&self) -> Option<Box<dyn oa_agent::TextWindow>> {
        let docked = self.docked.lock().ok()?.clone()?;
        EditorWindow::of(&docked).map(|w| Box::new(w) as Box<dyn oa_agent::TextWindow>)
    }
    fn ocr_png(&self, png: &[u8]) -> Result<String, String> {
        #[cfg(windows)]
        {
            oa_platform_windows::ocr::ocr_png(png)
        }
        #[cfg(not(windows))]
        {
            let _ = png;
            Err("OCR needs Windows".into())
        }
    }
    fn clipboard_text(&self) -> Option<String> {
        None
    }
    fn ask_user(&self, _task: TaskId, _question: &str, _options: &[String]) -> Result<String, String> {
        // The prompt tells the model to ask in its reply and end the turn instead.
        Err("ask the user in your reply and end the turn".into())
    }
    fn dock_to(&self, window: &WindowRef) -> Result<(), String> {
        self.tx
            .send(UiMsg::DockTo(window.clone()))
            .map_err(|e| e.to_string())
    }
    fn show_file(&self, path: &std::path::Path) -> Result<(), String> {
        self.tx
            .send(UiMsg::ShowFile(path.to_path_buf()))
            .map_err(|e| e.to_string())
    }
    #[cfg(windows)]
    fn paste_picture(&self, rgba: &[u8], width: u32, height: u32) -> Result<String, String> {
        let docked = self
            .docked
            .lock()
            .ok()
            .and_then(|d| d.clone())
            .filter(|w| w.app == oa_core::AppKind::ImageEditor)
            .ok_or("the panel is not docked to Paint")?;
        oa_platform_windows::clipboard::set_image(rgba, width, height)?;
        oa_platform_windows::input::paste_into(docked.id)?;
        tracing::info!(window = docked.id.0, width, height, "picture pasted into Paint");
        Ok(docked.title)
    }
    #[cfg(windows)]
    fn recycle(&self, path: &std::path::Path) -> Result<(), String> {
        oa_platform_windows::windows_sys::recycle(path)
    }
    fn conversation_goal(&self) -> Option<String> {
        self.pinned.snapshot().goal.map(|g| g.objective)
    }
}

/// A tool checked against the user's rules (`oa-hooks`) before and after it runs. Rules only
/// tighten: `Ask` raises the risk to `Destructive`, which every approval policy confirms;
/// `Deny` refuses the call and tells the model why.
struct HookedTool {
    inner: Arc<dyn Tool>,
    rules: Context,
}

impl HookedTool {
    fn verdict(&self, args: &serde_json::Value) -> oa_hooks::Verdict {
        oa_hooks::before_tool(
            &self.rules,
            &oa_hooks::BeforeToolCall {
                tool: self.inner.name().to_owned(),
                risk: risk_name(self.inner.risk(args)).to_owned(),
                args: args.clone(),
            },
        )
    }
}

impl Tool for HookedTool {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn description(&self) -> &'static str {
        self.inner.description()
    }
    fn schema(&self) -> serde_json::Value {
        self.inner.schema()
    }
    fn schema_for(&self, app: Option<oa_core::AppKind>) -> serde_json::Value {
        self.inner.schema_for(app)
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        self.inner.check(args)
    }
    fn always_confirm(&self, args: &serde_json::Value) -> bool {
        self.inner.always_confirm(args)
    }
    fn apps(&self) -> oa_agent::AppMask {
        self.inner.apps()
    }
    fn risk(&self, args: &serde_json::Value) -> Risk {
        match self.verdict(args) {
            oa_hooks::Verdict::Ask(_) => Risk::Destructive,
            _ => self.inner.risk(args),
        }
    }
    // The inner tool's output is wrapped here, before the rule notes, so the notes stay outside
    // the envelope; the engine then has nothing left to wrap.
    fn untrusted(&self) -> bool {
        false
    }
    // …but the output still carries what the inner tool read: a script that called it is tainted.
    fn carries_untrusted(&self) -> bool {
        self.inner.carries_untrusted()
    }
    fn approval_scope(&self, args: &serde_json::Value) -> Option<String> {
        self.inner.approval_scope(args)
    }
    fn title(&self, args: &serde_json::Value) -> String {
        let title = self.inner.title(args);
        match self.verdict(args) {
            oa_hooks::Verdict::Ask(reasons) => format!("{title}（{}）", reasons.join("；")),
            _ => title,
        }
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            if let oa_hooks::Verdict::Deny(reasons) = self.verdict(&args) {
                return Err(ToolError::InvalidArgs(format!(
                    "blocked by the user's tool rules: {}; do not retry this call",
                    reasons.join("; ")
                )));
            }
            let risk = risk_name(self.inner.risk(&args)).to_owned();
            let mut out = self.inner.run(ctx, args.clone()).await;
            if self.inner.untrusted() {
                out = wrap_untrusted_result(self.inner.name(), out);
            }
            let notes = oa_hooks::after_tool(
                &self.rules,
                &oa_hooks::AfterToolCall {
                    tool: self.inner.name().to_owned(),
                    risk,
                    args,
                    ok: out.is_ok(),
                },
            );
            if let (Ok(output), false) = (&mut out, notes.is_empty()) {
                output.content.push_str("\n\n[tool rules] ");
                output.content.push_str(&notes.join("\n"));
            }
            out
        })
    }
}

/// An untrusted tool's result with its text inside the untrusted envelope — the output and,
/// because a failing tool's message can carry the same outside text (`cli.run` returns stdout in
/// its error), the error message too. [`HookedTool`] reports itself trusted so the engine does not
/// wrap twice, which is why it has to do this for both.
fn wrap_untrusted_result(name: &str, out: Result<ToolOutput, ToolError>) -> Result<ToolOutput, ToolError> {
    let cap = oa_agent::engine::AgentConfig::default().tool_output_max;
    let wrap = |text: &str| {
        let clamped =
            oa_agent::context::clamp_output(text, cap.saturating_sub(oa_agent::context::UNTRUSTED_HEADROOM));
        oa_agent::context::wrap_untrusted(name, &clamped)
    };
    match out {
        Ok(mut output) => {
            output.content = wrap(&output.content);
            Ok(output)
        }
        Err(ToolError::InvalidArgs(m)) => Err(ToolError::InvalidArgs(wrap(&m))),
        Err(ToolError::Retryable(m)) => Err(ToolError::Retryable(wrap(&m))),
        Err(ToolError::Fatal(m)) => Err(ToolError::Fatal(wrap(&m))),
        Err(other) => Err(other),
    }
}

/// `tools`, each checked against the user's rules when there are rules (`rules` is the kernel
/// context the rules plugin is loaded in).
fn guarded(tools: impl IntoIterator<Item = Arc<dyn Tool>>, rules: Option<&Context>) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    for tool in tools {
        match rules {
            Some(rules) => registry.register(Arc::new(HookedTool {
                inner: tool,
                rules: rules.clone(),
            })),
            None => registry.register(tool),
        }
    }
    registry
}

/// Contributes a fixed set of tools to the hub.
fn tools_plugin(name: &'static str, tools: Vec<Arc<dyn Tool>>) -> impl oa_kernel::Plugin {
    FnPlugin::new(name, move |ctx| {
        contribute(ctx, tools.iter().cloned())?;
        Ok(())
    })
    .with_deps(Deps::new().require::<ToolHub>())
}

/// The agent side of one panel.
///
/// Its parts are `oa-kernel` plugins (K2): the tool hub and the tool sets, the model, the
/// Office driver of the current mode, the workflow scheduler (background only) and the user's
/// tool rules. Switching the work mode reloads the Office and workflow plugins.
pub struct AgentHost {
    /// (name, one line) of the skills and MCP servers offered to the model.
    skill_index: Vec<(String, String)>,
    /// Skill name → the programs it is for (only skills that name some).
    skill_apps: Vec<(String, Vec<String>)>,
    rt: tokio::runtime::Runtime,
    kernel: Kernel,
    hub: Arc<ToolHub>,
    /// The Office driver and workflow plugins of the current mode.
    mode_plugins: RefCell<Vec<PluginHandle>>,
    office_plugins: Option<OfficePlugins>,
    hooks: bool,
    concurrency: usize,
    budget: oa_workflow::Budget,
    upkeep_elsewhere: bool,
    mode: Cell<WorkMode>,
    output_dir: Arc<PathBuf>,
    grants: Arc<SessionGrants>,
    broker: Arc<ApprovalBroker>,
    /// The permission mode of the chat bar, read by the running task before every tool call.
    live_policy: LivePolicy,
    doc: DocSlot,
    conversation: Arc<tokio::sync::Mutex<Conversation>>,
    /// Messages typed while a task runs; they join it after its current turn (§10.3).
    steering: oa_agent::engine::Steering,
    /// The conversation's goal and abandoned approaches (S6), kept across resets and mode switches.
    pinned: oa_agent::pinned::Pinned,
    /// A reset / restore the UI asked for, applied by whoever takes the conversation lock next.
    conversation_change: Arc<Mutex<Option<ConversationChange>>>,
    session: SessionId,
    services: Arc<UiServices>,
    /// Model the batch workers use: the one of the last task, so they follow profile edits.
    job_model: Arc<Mutex<Option<oa_llm::ModelConfig>>>,
    tx: std::sync::mpsc::Sender<UiMsg>,
    rx: std::sync::mpsc::Receiver<UiMsg>,
    running: RefCell<Option<Running>>,
    /// Holds the running task while the user decides how to go on after taking its window away.
    hold: oa_agent::hold::TaskHold,
    /// What took the window away, while the task is held.
    interruption: RefCell<Option<Interruption>>,
    /// The agent asked to dock to a window (`DockTo` names it, `file.show` does not): the next
    /// dock to it is the task following its document, not the user (see `oa_agent::interrupt`).
    expected_dock: RefCell<Option<(Option<oa_core::WindowId>, std::time::Instant)>>,
    /// When the task last started or finished closing its own document (`document.close`): the
    /// window going away then is the task's doing.
    closing: Arc<Mutex<Option<std::time::Instant>>>,
    allowed_dirs: Arc<Vec<PathBuf>>,
    /// A window the panel was docked to while a task ran: attached when the task ends, so the
    /// running task keeps writing into the document it started with.
    pending_attach: RefCell<Option<WindowRef>>,
    /// The saved conversation the next task belongs to (memory's source and distillation unit).
    conversation_id: RefCell<Option<String>>,
    /// Hybrid knowledge-base search, kept for the background vector sync.
    kb_search: Option<Arc<oa_kb::HybridSearch>>,
}

impl AgentHost {
    pub fn new(opts: HostOptions) -> anyhow::Result<AgentHost> {
        let steering = oa_agent::engine::Steering::default();
        let pinned = oa_agent::pinned::Pinned::default();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("oa-agent")
            .enable_all()
            .build()?;
        let (tx, rx) = crate::wake::channel("agent");
        let services = Arc::new(UiServices {
            tx: tx.clone(),
            docked: Arc::new(Mutex::new(None)),
            pinned: pinned.clone(),
        });
        let kernel = Kernel::new();
        let ctx = kernel.context();
        // Plugins that run background work (memory's distillation) spawn it on this runtime.
        let _runtime = rt.enter();
        ctx.plugin(ToolHubPlugin)?;
        let hub = ctx
            .get::<ToolHub>()
            .ok_or_else(|| anyhow::anyhow!("the tool hub did not load"))?;
        ctx.plugin(DocumentToolsPlugin)?;

        // Skills and MCP servers: the model sees their index in the system prompt (`skill_index`)
        // and reaches them through these tools. The MCP hub (and the servers it started) goes
        // away with the kernel when the agent is replaced.
        let mut skill_index: Vec<(String, String)> = opts
            .skills
            .iter()
            .map(|s| (s.name.clone(), s.description.chars().take(160).collect()))
            .collect();
        let skill_apps: Vec<(String, Vec<String>)> = opts
            .skills
            .iter()
            .filter(|s| !s.apps.is_empty())
            .map(|s| (s.name.clone(), s.apps.clone()))
            .collect();
        if !opts.skills.is_empty() {
            ctx.plugin(tools_plugin(
                "skills",
                vec![
                    Arc::new(oa_tools::skills::SkillLoad(Arc::clone(&opts.skills))),
                    Arc::new(oa_tools::skills::SkillRead(Arc::clone(&opts.skills))),
                ],
            ))?;
        }
        let kb_search = opts.kb_search.clone();
        if let Some(kb) = &opts.kb {
            skill_index.push((
                "kb".into(),
                "the user's knowledge base (their documents and saved pages) - look things up with kb.search"
                    .into(),
            ));
            ctx.plugin(tools_plugin(
                "kb",
                vec![
                    Arc::new(crate::knowledge::KbSearch {
                        kb: Arc::clone(kb),
                        hybrid: opts.kb_search.clone(),
                    }),
                    Arc::new(crate::knowledge::KbRead(Arc::clone(kb))),
                    Arc::new(crate::knowledge::KbLint(Arc::clone(kb))),
                ],
            ))?;
        }
        if let Some(research) = &opts.research {
            skill_index.push(("research".into(), "scholarly papers (OpenAlex, Crossref) - find sources with research.search, check every citation with research.verify before it goes into a document".into()));
            ctx.plugin(tools_plugin(
                "research",
                vec![
                    Arc::new(oa_research::ResearchSearch(Arc::clone(research))),
                    Arc::new(oa_research::ResearchVerify(Arc::clone(research))),
                ],
            ))?;
        }
        if !opts.mcp.is_empty() {
            for s in &opts.mcp {
                // The local knowledge base: the model guessed "search" and "list_tools" for it.
                let line = if s.name.eq_ignore_ascii_case("weknora") {
                    "local knowledge base (WeKnora) MCP server - run mcp.list {\"server\":\"weknora\"} first, then mcp.call with a listed name, e.g. list_knowledge_bases, search_knowledge, read_document"
                } else {
                    "MCP server - see its tools with mcp.list, run one with mcp.call"
                };
                skill_index.push((format!("mcp:{}", s.name), line.into()));
            }
            let mcp = Arc::new(
                oa_tools::mcp::McpHub::new(opts.mcp.clone())
                    .with_on_use(Arc::new(crate::guard_link::service_used)),
            );
            ctx.plugin(tools_plugin(
                "mcp",
                vec![
                    Arc::new(oa_tools::mcp::McpList(Arc::clone(&mcp))),
                    Arc::new(oa_tools::mcp::McpCall(mcp)),
                ],
            ))?;
        }
        if !opts.cli.is_empty() {
            for t in &opts.cli {
                skill_index.push((
                    format!("cli:{}", t.name),
                    format!(
                        "command-line tool - {} (see cli.list, run with cli.run)",
                        t.description
                    ),
                ));
            }
            let tools = Arc::new(opts.cli.clone());
            ctx.plugin(tools_plugin(
                "cli",
                vec![
                    Arc::new(oa_tools::cli::CliList(Arc::clone(&tools))),
                    Arc::new(oa_tools::cli::CliRun(tools)),
                ],
            ))?;
        }
        if let Some(prime) = &opts.prime {
            skill_index.push((
                "prime-agent".into(),
                "sub-agent for tasks best done by writing code over many files (prime.delegate; slow, approved each time)"
                    .into(),
            ));
            ctx.plugin(tools_plugin(
                "prime-agent",
                vec![Arc::new(oa_tools::prime::PrimeDelegate(prime.clone()))],
            ))?;
        }
        if !opts.app_tools.is_empty() {
            skill_index.extend(opts.app_skills.iter().cloned());
            ctx.plugin(tools_plugin("office-apps", opts.app_tools.clone()))?;
        }
        // Drawing on Paint's canvas needs no setting: it is offered only with Paint docked.
        ctx.plugin(tools_plugin(
            "paint",
            vec![Arc::new(oa_diagram::PaintDraw(opts.pictures.clone()))],
        ))?;
        if let Some(diagrams) = &opts.diagrams {
            ctx.plugin(tools_plugin(
                "diagram",
                vec![Arc::new(oa_diagram::DiagramRender(Arc::clone(diagrams)))],
            ))?;
        }
        if let Some(images) = &opts.images {
            ctx.plugin(tools_plugin(
                "image",
                vec![Arc::new(oa_image::ImageGenerate(Arc::clone(images)))],
            ))?;
        }
        let hooks = opts.hooks.is_some();
        if let Some(rules) = opts.hooks {
            ctx.plugin(rules)?;
        }
        if let Some(memory) = opts.memory {
            ctx.plugin(memory)?;
        }
        if let Some(browser) = opts.browser {
            ctx.plugin(browser)?;
        }
        #[cfg(windows)]
        if opts.desktop {
            ctx.plugin(oa_desktop::DesktopPlugin)?;
        }
        // Notepad / WordPad beside the panel: read and change their text live (offered while the
        // panel is docked to a program without an object model).
        #[cfg(windows)]
        {
            skill_index.push((
                "editor".into(),
                "Notepad / WordPad beside the panel - read it with editor.read, change it live with editor.edit (the user watches and may type too)"
                    .into(),
            ));
            ctx.plugin(tools_plugin("editor", oa_tools::files::tools::editor_tools()))?;
        }
        if let Some(model) = opts.model {
            // A model the client cannot be built from leaves the plugin failed: no batches then,
            // and chat tasks report the same problem when they start.
            ctx.plugin(oa_llm::LlmPlugin::new(model))?;
        }
        // Batch progress reaches the UI from whichever scheduler is loaded.
        let (relay_tx, handle) = (tx.clone(), rt.handle().clone());
        ctx.plugin(
            FnPlugin::new("workflow-relay", move |ctx| {
                let mut events = ctx.require::<oa_workflow::Scheduler>()?.subscribe();
                let (tx, stop) = (relay_tx.clone(), CancellationToken::new());
                let stopped = stop.clone();
                handle.spawn(async move {
                    use tokio::sync::broadcast::error::RecvError;
                    loop {
                        let ev = tokio::select! {
                            () = stopped.cancelled() => break,
                            ev = events.recv() => ev,
                        };
                        match ev {
                            Ok(ev) => {
                                if tx.send(UiMsg::Workflow(ev)).is_err() {
                                    break;
                                }
                            }
                            Err(RecvError::Lagged(n)) => tracing::warn!(n, "workflow events dropped"),
                            Err(RecvError::Closed) => break,
                        }
                    }
                });
                ctx.on_dispose(move || stop.cancel())?;
                Ok(())
            })
            .with_deps(Deps::new().require::<oa_workflow::Scheduler>()),
        )?;

        let host = AgentHost {
            skill_index,
            skill_apps,
            rt,
            kernel,
            hub,
            mode_plugins: RefCell::new(Vec::new()),
            office_plugins: opts.office,
            hooks,
            concurrency: opts.concurrency,
            budget: opts.budget,
            upkeep_elsewhere: opts.upkeep_elsewhere,
            mode: Cell::new(opts.mode),
            output_dir: Arc::new(opts.output_dir),
            grants: Arc::new(SessionGrants::new()),
            broker: Arc::new(ApprovalBroker::new()),
            live_policy: LivePolicy::default(),
            doc: DocSlot::new(None),
            conversation: Arc::new(tokio::sync::Mutex::new(Conversation::with_shared(
                AgentConfig::default(),
                steering.clone(),
                pinned.clone(),
            ))),
            steering,
            pinned,
            conversation_change: Arc::new(Mutex::new(None)),
            session: SessionId::new(),
            services,
            job_model: Arc::new(Mutex::new(None)),
            tx,
            rx,
            running: RefCell::new(None),
            hold: oa_agent::hold::TaskHold::default(),
            interruption: RefCell::new(None),
            expected_dock: RefCell::new(None),
            closing: Arc::new(Mutex::new(None)),
            allowed_dirs: Arc::new(opts.allowed_dirs),
            pending_attach: RefCell::new(None),
            conversation_id: RefCell::new(None),
            kb_search,
        };
        host.load_mode(opts.mode)?;
        host.warm_embeddings();
        Ok(host)
    }

    /// Wake the on-demand embedding service in the background (when the agent is built and when
    /// a task starts), so knowledge-base searches use vectors from the first query on.
    fn warm_embeddings(&self) {
        if let Some(search) = self.kb_search.clone().filter(|s| s.semantic()) {
            self.rt.spawn(async move {
                search.warm_up().await;
            });
        }
    }

    /// Loads the Office driver of `mode` and, in the background, the workflow scheduler.
    fn load_mode(&self, mode: WorkMode) -> anyhow::Result<()> {
        let ctx = self.kernel.context();
        let mut loaded = Vec::new();
        let office = match &self.office_plugins {
            Some(make) => {
                let handle = ctx.plugin(make(mode))?;
                loaded.push(handle);
                ctx.get::<dyn OfficeDriver>()
            }
            None => None,
        };
        // Batch generation is what background mode is for. In the foreground the agent works in
        // the window the user watches: offering the batch tool there made it split a paper into
        // twelve chapter "jobs" that never appeared in the visible document (2026-09-26).
        if mode == WorkMode::Background {
            loaded.push(
                ctx.plugin(
                    WorkflowPlugin::new(mode, self.concurrency, self.scheduler_deps(mode, office))
                        .with_budget(self.budget),
                )?,
            );
        }
        *self.mode_plugins.borrow_mut() = loaded;
        self.mode.set(mode);
        Ok(())
    }

    /// What the workflow plugin builds its scheduler from. Workers get the document tools only
    /// (as before K2; never `workflow.submit`: a job must not start another batch) and the model
    /// of the last chat task.
    fn scheduler_deps(&self, mode: WorkMode, office: Option<Arc<dyn OfficeDriver>>) -> SchedulerDepsFactory {
        let job_model = Arc::clone(&self.job_model);
        let services = Arc::clone(&self.services) as Arc<dyn HostServices>;
        let (grants, broker, session) = (Arc::clone(&self.grants), Arc::clone(&self.broker), self.session);
        let live_policy = self.live_policy.clone();
        // Batch workers follow the user's tool rules like the chat does.
        let rules = self.hooks.then(|| self.kernel.context());
        let (fg, bg) = match mode {
            WorkMode::Foreground => (office, None),
            WorkMode::Background => (None, office),
        };
        Arc::new(move |_profile_model, _hub_tools| {
            let mut document_tools = ToolRegistry::new();
            oa_tools::register_all(&mut document_tools);
            let worker_tools = guarded(document_tools.iter().cloned(), rules.as_ref());
            let factory_model = Arc::clone(&job_model);
            let today = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
            oa_workflow::SchedulerDeps {
                model: Arc::new(move || {
                    let cfg = factory_model
                        .lock()
                        .map_err(|_| "model settings unavailable".to_owned())?
                        .clone();
                    let cfg = cfg.ok_or_else(|| "no model configured".to_owned())?;
                    oa_llm::client(cfg)
                        .map(oa_workflow::scheduler::JobModel::Real)
                        .map_err(|e| e.to_string())
                }),
                registry: Arc::new(worker_tools),
                foreground_office: fg.clone(),
                background_office: bg.clone(),
                services: Arc::clone(&services),
                grants: Arc::clone(&grants),
                broker: Arc::clone(&broker),
                // Batch jobs follow the chat bar's permission mode as it is when the batch starts.
                agent_config: AgentConfig {
                    policy: live_policy.get().unwrap_or_default(),
                    ..AgentConfig::default()
                },
                session,
                today: format!(
                    "{:04}-{:02}-{:02}",
                    today.year(),
                    u8::from(today.month()),
                    today.day()
                ),
                year: today.year(),
            }
        })
    }

    /// Switch the work mode in place (§11.0): the running task stops, the Office driver and the
    /// workflow plugins of the old mode unload (hidden instances quit), those of `mode` load, and
    /// the conversation starts over, as a rebuilt agent did before K2.
    pub fn switch_mode(&self, mode: WorkMode) -> anyhow::Result<()> {
        self.stop();
        self.broker.cancel_all();
        for handle in self.mode_plugins.borrow_mut().drain(..).rev() {
            handle.dispose();
        }
        self.running.borrow_mut().take();
        self.pending_attach.borrow_mut().take();
        self.doc.set(None);
        self.grants.clear();
        // The next task must start from a fresh context, and the stopped task may still hold the
        // conversation while it winds down: the reset is applied by whoever takes it next.
        self.change_conversation(ConversationChange::Fresh);
        self.load_mode(mode)
    }

    /// Hybrid knowledge-base search, when the knowledge base opened.
    pub fn kb_search(&self) -> Option<Arc<oa_kb::HybridSearch>> {
        self.kb_search.clone()
    }

    /// Long-term memory, when it is on and loaded.
    pub fn memory(&self) -> Option<Arc<oa_memory::Memory>> {
        self.kernel.context().get::<oa_memory::Memory>()
    }

    /// Rewrite a remembered note (the memory page); it is re-embedded off the UI thread and
    /// [`UiMsg::MemoryChanged`] reports the outcome.
    pub fn update_memory(&self, id: String, content: String, importance: u8) {
        let Some(memory) = self.memory() else { return };
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let result = memory
                .update(&id, &content, importance)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = tx.send(UiMsg::MemoryChanged(result));
        });
    }

    /// Draft skills from what was learned, now (`/refine`); a note in the conversation reports
    /// how many, and the memory page lists them for the user to accept or dismiss.
    pub fn refine_skills(&self) {
        let Some(memory) = self.memory().filter(|m| m.enabled()) else {
            let _ = self.tx.send(UiMsg::Notice(oa_i18n::t(
                "Long-term memory is off: there is nothing learned to draft skills from.",
            )));
            return;
        };
        let installed = self.installed_names();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let note = match memory.refine_now(&installed).await {
                Ok(0) => oa_i18n::t(
                    "No new skill to propose yet: it takes at least two well-supported habits or lessons about the same kind of task.",
                ),
                Ok(n) => skills_drafted_note(n),
                Err(e) => oa_i18n::tf("Could not draft skills: {}", &[&e.to_string()]),
            };
            let _ = tx.send(UiMsg::Notice(note));
            let _ = tx.send(UiMsg::MemoryChanged(Ok(())));
        });
    }

    /// Names of the skills, servers and tools offered now (a draft must not repeat one).
    fn installed_names(&self) -> Vec<String> {
        self.skill_index.iter().map(|(name, _)| name.clone()).collect()
    }

    /// The saved conversation the next tasks belong to (`None` for an unsaved chat).
    pub fn set_conversation(&self, id: Option<String>) {
        let changed = *self.conversation_id.borrow() != id;
        *self.conversation_id.borrow_mut() = id;
        // Another conversation: the pages of the last one are not its business.
        if changed && let Some(browser) = self.kernel.context().get::<oa_browser::Browser>() {
            self.rt.spawn(async move { browser.close().await });
        }
    }

    /// The Office driver of the current mode, if any.
    fn office(&self) -> Option<Arc<dyn OfficeDriver>> {
        self.kernel.context().get::<dyn OfficeDriver>()
    }

    /// The tools of the next task: the hub's current set, checked against the user's rules.
    fn registry(&self) -> Arc<ToolRegistry> {
        let tools = self.hub.registry();
        if !self.hooks {
            return Arc::new(tools);
        }
        let rules = self.kernel.context();
        Arc::new(guarded(tools.iter().cloned(), Some(&rules)))
    }

    /// The mode this agent runs in.
    pub fn mode(&self) -> WorkMode {
        self.mode.get()
    }

    /// Stop everything and release Office. Blocks the caller for at most a few seconds while
    /// running tasks wind down; hidden Office instances quit on their own thread.
    pub fn shutdown(self) {
        self.stop();
        let AgentHost {
            rt,
            kernel,
            mode_plugins,
            ..
        } = self;
        // Plugins first, while the runtime can still run their clean-up (the scheduler draining,
        // relays ending); then the runtime.
        for handle in mode_plugins.into_inner().into_iter().rev() {
            handle.dispose();
        }
        drop(kernel);
        rt.shutdown_timeout(std::time::Duration::from_secs(3));
    }

    /// Hand a message to the running task: the model reads it after its current turn. False when
    /// no task runs (send it as a task instead).
    pub fn steer(&self, text: &str) -> bool {
        if !self.busy() || text.trim().is_empty() {
            return false;
        }
        self.steering.push(text.trim());
        true
    }

    /// Messages handed to the running task that the model has not read yet.
    pub fn steering_pending(&self) -> usize {
        self.steering.len()
    }

    /// Messages typed while the last task ran that it ended before reading.
    pub fn take_late_messages(&self) -> Vec<String> {
        self.steering.drain()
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
            // Distil the conversation later (only when memory writes on its own, see `schedule_extraction`).
            if finished
                && let (Some(memory), Some(id)) = (self.memory(), self.conversation_id.borrow().as_deref())
            {
                memory.schedule_extraction(id);
            }
            if finished {
                self.interruption.borrow_mut().take();
                self.hold.resume("");
            }
            // The task is over: now switch to the window the panel was docked to meanwhile.
            if finished {
                // Take it out first: the borrow of an `if let` scrutinee lives through the block,
                // and `attach` borrows `pending_attach` again (a double borrow would panic).
                let pending = self.pending_attach.borrow_mut().take();
                if let Some(window) = pending {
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
        let Some(office) = self.office() else { return };
        // A background agent never touches the user's windows (§11.3).
        if self.mode() == WorkMode::Background {
            return;
        }
        // A task is running: it keeps the document it works on, whatever the user docks the
        // panel to (or activates) meanwhile; the switch happens when the task ends.
        if self.busy() {
            let same = self
                .doc
                .get()
                .is_some_and(|d| d.window.as_ref().is_some_and(|w| w.id == window.id));
            if !same {
                let label = self.doc.get().map(|d| d.label).unwrap_or_default();
                *self.pending_attach.borrow_mut() = Some(window.clone());
                // Held: the card asks what to do instead.
                if self.interruption.borrow().is_some() {
                    return;
                }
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
        if self
            .doc
            .get()
            .is_some_and(|d| d.window.as_ref().is_some_and(|w| w.id == window.id))
        {
            return;
        }
        let (doc, tx, window) = (self.doc.clone(), self.tx.clone(), window.clone());
        // The document the agent held belongs to another window: it must not be used meanwhile.
        self.doc.set(None);
        self.rt.spawn(async move {
            let msg = attach_window(&office, &doc, window).await;
            let _ = tx.send(UiMsg::Attached(msg));
        });
    }

    /// The panel left its document. A running task keeps its document until it ends.
    pub fn detach(&self) {
        if self.busy() {
            // Undocked during a task: do not switch to the window docked to meanwhile either.
            self.pending_attach.borrow_mut().take();
            return;
        }
        self.pending_attach.borrow_mut().take();
        self.doc.set(None);
    }

    /// Start a task. Returns its id, or `None` when one is already running.
    pub fn send(&self, model: oa_llm::AnyModel, cfg: AgentConfig, input: TaskInput) -> Option<TaskId> {
        if self.busy() {
            return None;
        }
        self.warm_embeddings();
        let task = TaskId::new();
        let (cancel, control) = (CancellationToken::new(), RunControl::new());
        // A new task starts unheld.
        self.hold.resume("");
        self.interruption.borrow_mut().take();
        self.live_policy.set(cfg.policy);
        let deps = TaskDeps {
            hold: self.hold.clone(),
            live_policy: self.live_policy.clone(),
            model: Arc::new(model),
            registry: self.registry(),
            grants: Arc::clone(&self.grants),
            broker: Arc::clone(&self.broker),
            tool_ctx: ToolContext {
                mode: self.mode(),
                output_dir: (self.mode() == WorkMode::Background).then(|| Arc::clone(&self.output_dir)),
                session: self.session,
                task,
                step: oa_core::StepId::new(),
                doc: self.doc.clone(),
                office: self.office(),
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
        let pending_change = Arc::clone(&self.conversation_change);
        let memory = self.memory().filter(|m| m.enabled());
        let installed = self.installed_names();
        let upkeep_here = !self.upkeep_elsewhere;
        let session = self.session.to_string();
        let mut cfg = cfg;
        if memory.is_none() {
            // Without this the model answers "记住了" and nothing is kept (seen 2026-09-27).
            let note = "Long-term memory is off in this app: nothing you are told is kept after this \
                        conversation. If the user asks you to remember something, say that long-term \
                        memory is turned off (Settings → Agent) instead of claiming you will remember it.";
            cfg.extra_prompt = Some(match cfg.extra_prompt.take() {
                Some(extra) => format!("{extra}\n\n{note}"),
                None => note.to_owned(),
            });
        }
        // What the task was, for the experience it leaves behind (self-learning, `oa_memory::learn`).
        let request = input.text.clone();
        let program = input.app.map(|a| format!("{a:?}")).unwrap_or_default();
        let started = std::time::Instant::now();
        let closing = Arc::clone(&self.closing);
        self.rt.spawn(async move {
            let mut end_guard = EndGuard {
                tx: tx.clone(),
                task,
                armed: true,
            };
            let explicit = oa_memory::Memory::detect_explicit(&input.text);
            if let Some(memory) = &memory {
                // "不对，太长了" after a task corrects it: the strongest evidence for learning.
                if let Err(e) = memory.note_feedback(&session, &request) {
                    tracing::debug!(error = %e, "memory: correction not noted");
                }
                let recall = memory.recall(&input.text).await;
                if !recall.prompt.is_empty() {
                    cfg.extra_prompt = Some(match cfg.extra_prompt.take() {
                        Some(extra) => format!("{extra}\n\n{}", recall.prompt),
                        None => recall.prompt,
                    });
                }
            }
            let (etx, mut erx) = tokio::sync::mpsc::unbounded_channel();
            let relay_tx = tx.clone();
            // Whether the model kept a note itself during this task (memory.remember succeeded).
            // Also which tools ran and how each ended, for the experience.
            let relay = tokio::spawn(async move {
                let mut started_tools = std::collections::HashMap::new();
                let mut tools: Vec<(String, bool)> = Vec::new();
                let mut remembered = false;
                while let Some(event) = erx.recv().await {
                    match &event {
                        oa_agent::AgentEvent::ToolStarted { step, tool, .. } => {
                            if tool == CLOSE_TOOL
                                && let Ok(mut at) = closing.lock()
                            {
                                *at = Some(std::time::Instant::now());
                            }
                            started_tools.insert(*step, tool.clone());
                        }
                        oa_agent::AgentEvent::ToolFinished { step, ok, .. } => {
                            if started_tools.get(step).is_some_and(|t| t == CLOSE_TOOL)
                                && let Ok(mut at) = closing.lock()
                            {
                                *at = Some(std::time::Instant::now());
                            }
                            if let Some(tool) = started_tools.remove(step) {
                                remembered |= *ok && tool == "memory.remember";
                                tools.push((tool, *ok));
                            }
                        }
                        _ => {}
                    }
                    let _ = relay_tx.send(UiMsg::Agent { task, event });
                }
                (remembered, tools)
            });
            let result = {
                let mut conv = conversation.lock().await;
                // A reset or restore asked for before this task started goes first.
                apply_change(&mut conv, &pending_change);
                conv.set_config(cfg);
                // "不对，太长了": the previous answer goes into the ledger as rejected.
                if oa_memory::looks_like_correction(&request) {
                    conv.note_rejected(&request);
                }
                conv.run_task(input, &deps, token, etx).await
            };
            // The sender went away with `run_task`; wait for the relay to flush every event so
            // `Ended` is really the last message of the task.
            let (remembered, tools) = relay.await.unwrap_or_else(|e| {
                tracing::warn!(error = %e, "the event relay of the task stopped unexpectedly");
                (false, Vec::new())
            });
            // "记住……" the model did not act on is kept as said: a fallback, so one request is
            // not stored twice (the model's notes are sharper and carry a topic).
            if let (Some(memory), Some(content), false) = (&memory, explicit, remembered) {
                let mut draft =
                    oa_memory::MemoryDraft::explicit(oa_memory::Memory::infer_kind(&content), content);
                draft.topic = oa_memory::Memory::infer_topic(&draft.content);
                draft.source_session = session.clone();
                draft.source_message = format!("task:{task}");
                if let Err(e) = memory.remember(draft).await {
                    tracing::info!(error = %e, "memory: explicit note not kept");
                }
            }
            // The agent's own experience of this task; reflection turns several into habits and
            // lessons (Hindsight-style self-learning, `oa_memory::learn`).
            if let Some(memory) = &memory {
                let outcome = match result.reason {
                    oa_agent::FinishReason::Answered if result.ok => oa_memory::Outcome::Done,
                    oa_agent::FinishReason::Cancelled => oa_memory::Outcome::Stopped,
                    _ => oa_memory::Outcome::Failed,
                };
                let draft = oa_memory::ExperienceDraft {
                    session_id: session.clone(),
                    request,
                    outcome: Some(outcome),
                    steps: result.steps,
                    tools,
                    app: program,
                    duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                };
                if let Err(e) = memory.record_experience(draft) {
                    tracing::debug!(error = %e, "memory: experience not recorded");
                }
            }
            end_guard.armed = false;
            let _ = tx.send(UiMsg::Ended { task, result });
            // After the task, off the user's path: reflect once enough experiences gathered (or
            // leave it to the guard's upkeep worker).
            if let Some(memory) = memory.as_ref().filter(|_| upkeep_here)
                && let Some(report) = memory.reflect_if_due().await
            {
                tracing::info!(?report, "memory: reflected on recent tasks");
                // Something new is in use: perhaps enough for a skill (at most daily; the user
                // decides on every draft in the memory page).
                if report.activated > 0
                    && let Some(n) = memory.refine_if_due(&installed).await
                    && n > 0
                {
                    tracing::info!(drafts = n, "memory: skills proposed");
                    let _ = tx.send(UiMsg::Notice(skills_drafted_note(n)));
                    let _ = tx.send(UiMsg::MemoryChanged(Ok(())));
                }
            }
        });
        *self.running.borrow_mut() = Some(Running {
            task,
            cancel,
            control,
        });
        Some(task)
    }

    /// The model batch workers use from now on (the chat task's own).
    pub fn set_job_model(&self, config: oa_llm::ModelConfig) {
        if let Ok(mut slot) = self.job_model.lock() {
            *slot = Some(config);
        }
    }

    /// The window the panel is docked to for the task about to start (the live editor tools work
    /// on it).
    pub fn set_docked(&self, window: Option<WindowRef>) {
        if let Ok(mut slot) = self.services.docked.lock() {
            *slot = window;
        }
    }

    /// Stop the running task (the Stop button).
    pub fn stop(&self) {
        if let Some(r) = self.running.borrow().as_ref() {
            r.control.cancel();
            r.cancel.cancel();
        }
        // Calls waiting on a held task let go; the cancelled task runs none of them.
        // Also while a chosen window is still being attached (no card, but still held).
        if self.interruption.borrow_mut().take().is_some() || self.hold.is_held() {
            self.hold.resume("Not run: the user stopped the task.");
        }
    }

    /// The window the running task works in (the one docked when it started, or the one it
    /// opened itself or the user chose to continue in).
    pub fn task_window(&self) -> Option<WindowRef> {
        self.services.docked.lock().ok().and_then(|d| d.clone())
    }

    /// The agent is about to dock the panel to a window it opened (`None`: whatever `file.show`
    /// opens next).
    pub fn expect_dock(&self, window: Option<oa_core::WindowId>) {
        *self.expected_dock.borrow_mut() = Some((window, std::time::Instant::now()));
    }

    /// The dock engine's new state. While a task runs on a window, a change that takes that
    /// window away holds the task and is returned (also when a held task's card should now offer
    /// the window the panel moved to); everything else returns `None`.
    pub fn dock_changed(&self, state: &oa_core::bus::DockState) -> Option<Interruption> {
        if !self.busy() {
            return None;
        }
        // No window yet when the task started with the panel floating: the first dock (the
        // document it opens itself) makes one the task's.
        let task = self.task_window();
        // Cloned out first: an `if let` scrutinee's borrow would live through the block.
        let held = self.interruption.borrow().clone();
        if let Some(held) = held {
            let task = task?;
            // Held, and the panel moved on: the card offers to continue there.
            return match state {
                oa_core::bus::DockState::Docked { target, .. }
                    if target.id != task.id && held.new_target().is_none_or(|t| t.id != target.id) =>
                {
                    let updated = Interruption::Switched {
                        from: held.from().clone(),
                        to: target.clone(),
                    };
                    *self.interruption.borrow_mut() = Some(updated.clone());
                    Some(updated)
                }
                _ => None,
            };
        }
        // The task closed its document itself: its window going is no interruption, and no
        // window is the task's any more.
        let own_close = self
            .closing
            .lock()
            .ok()
            .and_then(|at| *at)
            .is_some_and(|at| at.elapsed() < OWN_CLOSE_FOR);
        if own_close && matches!(state, oa_core::bus::DockState::Lost { .. }) {
            if let Ok(mut slot) = self.services.docked.lock() {
                *slot = None;
            }
            return None;
        }
        let expected = *self.expected_dock.borrow();
        match oa_agent::interrupt::judge_dock(state, task.as_ref(), expected.as_ref()) {
            Judgement::Same => None,
            Judgement::Follow(window) => {
                if task.is_some() {
                    tracing::info!(title = %window.title, "the task follows the window it opened");
                } else {
                    tracing::info!(title = %window.title, "the task works in the window it docked to");
                }
                self.expected_dock.borrow_mut().take();
                if let Ok(mut slot) = self.services.docked.lock() {
                    *slot = Some(window);
                }
                None
            }
            Judgement::Interrupt(why) => self
                .interrupt(why)
                .then(|| self.interruption.borrow().clone())
                .flatten(),
        }
    }

    /// Hold the running task for `why` (a dialog, a lost document, a dock change). False when no
    /// task runs or it is held already.
    pub fn interrupt(&self, why: Interruption) -> bool {
        if !self.busy() || self.interruption.borrow().is_some() {
            return false;
        }
        tracing::info!(reason = %why.reason(), "task held: the user took its window away");
        self.hold.hold(why.reason());
        // A write in progress (typing) pauses at its next beat.
        if let Some(r) = self.running.borrow().as_ref() {
            r.control.pause();
        }
        *self.interruption.borrow_mut() = Some(why);
        true
    }

    /// Why the running task is held, when it is.
    pub fn held(&self) -> Option<Interruption> {
        self.interruption.borrow().clone()
    }

    /// The user chose how a held task goes on. The calls that waited are not run; the model is
    /// told what changed. Continuing in another window attaches it first.
    pub fn continue_held(&self, choice: Choice) {
        let Some(why) = self.interruption.borrow_mut().take() else {
            return;
        };
        let note = oa_agent::interrupt::resume_note(&why, &choice);
        tracing::info!(?choice, "held task continues");
        if let Some(r) = self.running.borrow().as_ref() {
            r.control.resume();
        }
        match choice {
            Choice::ContinueNew(window) => {
                self.pending_attach.borrow_mut().take();
                if let Ok(mut slot) = self.services.docked.lock() {
                    *slot = Some(window.clone());
                }
                // The document of the old window must not be used any more.
                self.doc.set(None);
                match self.office().filter(|_| window.app.has_object_model()) {
                    Some(office) => {
                        let (doc, tx, hold) = (self.doc.clone(), self.tx.clone(), self.hold.clone());
                        // Held again while attaching (the user moved on once more): that hold stays.
                        let generation = hold.generation();
                        self.rt.spawn(async move {
                            let msg = attach_window(&office, &doc, window).await;
                            let note = match &msg {
                                Ok(_) => note,
                                Err(e) => format!("{note} (Attaching it failed: {e}.)"),
                            };
                            let _ = tx.send(UiMsg::Attached(msg));
                            hold.resume_if(generation, note);
                        });
                    }
                    // Editors, picture editors, PDF readers…: their tools use the window itself.
                    None => self.hold.resume(note),
                }
            }
            Choice::ContinueOld => self.hold.resume(note),
            Choice::Steer(text) => {
                self.steering.push(text);
                self.hold.resume(note);
            }
        }
    }

    /// The user answered an approval card.
    /// The user picked another permission mode: the running task's next tool call already
    /// follows it, as do the tasks and batches still to come.
    pub fn set_policy(&self, p: oa_core::settings::ApprovalPolicy) {
        self.live_policy.set(engine_policy(p));
    }

    pub fn resolve_approval(&self, request_id: u64, decision: ApprovalDecision) -> bool {
        self.broker.resolve(request_id, decision)
    }

    /// Undo one agent step (the step card's "undo").
    pub fn undo(&self, token: UndoToken) {
        let tx = self.tx.clone();
        // A file changed outside Office (text.edit, image.edit, pdf.edit): put its backup back; a
        // file the step created goes to the Recycle Bin.
        if matches!(token, UndoToken::FileBackup { .. }) {
            if let Err(e) = oa_tools::files::restore(&token, |p| self.services.recycle(p)) {
                let _ = tx.send(UiMsg::Notice(e));
            }
            return;
        }
        // Text typed into Notepad / WordPad: put the text back, unless the user changed it since.
        if let UndoToken::EditorText {
            window,
            before,
            after,
        } = &token
        {
            #[cfg(windows)]
            {
                let docked = self.services.docked.lock().ok().and_then(|d| d.clone());
                let note = match docked
                    .filter(|d| d.id.0 == *window)
                    .as_ref()
                    .and_then(EditorWindow::of)
                {
                    None => {
                        Some("the editor of that step is not docked any more; use Ctrl+Z in it".to_owned())
                    }
                    Some(w) => match oa_agent::TextWindow::text(&w) {
                        Ok(now) if now == *after => {
                            let end = now.chars().count();
                            oa_agent::TextWindow::select(&w, 0, end)
                                .and_then(|()| oa_agent::TextWindow::replace_selection(&w, before))
                                .err()
                        }
                        Ok(_) => {
                            Some("the text was changed after this step; use Ctrl+Z in the editor".to_owned())
                        }
                        Err(e) => Some(e),
                    },
                };
                if let Some(n) = note {
                    let _ = tx.send(UiMsg::Notice(n));
                }
            }
            #[cfg(not(windows))]
            let _ = (window, before, after);
            return;
        }
        let Some(office) = self.office() else { return };
        self.rt.spawn(async move {
            let note = match office
                .submit(OfficeRequest::Undo {
                    token,
                    snapshot: None,
                })
                .await
            {
                Ok(Ok(_)) => None,
                Ok(Err(e)) => Some(e.to_string()),
                Err(_) => Some("the Office driver stopped".into()),
            };
            if let Some(n) = note {
                let _ = tx.send(UiMsg::Notice(n));
            }
        });
    }

    /// Continue a saved conversation: the agent's context becomes `messages` and its pinned state
    /// `state` (grants forgotten).
    pub fn load_conversation(
        &self,
        messages: Vec<oa_llm::ChatMessage>,
        state: oa_agent::pinned::PinnedState,
    ) {
        self.stop();
        self.grants.clear();
        self.pinned.replace(state);
        self.change_conversation(ConversationChange::Restore(messages));
    }

    /// The user set or cleared the conversation goal.
    pub fn set_goal(&self, goal: Option<oa_agent::pinned::TaskGoal>) -> oa_agent::pinned::PinnedState {
        self.pinned.set_goal(goal)
    }

    /// The user marked the goal achieved, or working again.
    pub fn set_goal_status(
        &self,
        status: oa_agent::pinned::GoalStatus,
    ) -> Option<oa_agent::pinned::PinnedState> {
        self.pinned.set_status(status)
    }

    /// The conversation's pinned state now.
    pub fn pinned(&self) -> oa_agent::pinned::PinnedState {
        self.pinned.snapshot()
    }

    /// Which conversation the pinned state belongs to (a state reported for an older one is old).
    pub fn pinned_generation(&self) -> u64 {
        self.pinned.generation()
    }

    /// The user undid a step: what it did goes into the ledger.
    pub fn note_undone(&self, title: &str, tool: &str) -> oa_agent::pinned::PinnedState {
        self.pinned.record(
            self.pinned.generation(),
            oa_agent::pinned::Attempt::new(
                oa_agent::pinned::AttemptKind::Undone,
                (!tool.is_empty()).then_some(tool),
                title,
                "the user undid this step",
                0,
            ),
        );
        self.pinned.snapshot()
    }

    /// Queue `change` and apply it as soon as the conversation is free. A task that takes the
    /// conversation first applies it before it runs, so a reset can never land in (and wipe) a
    /// conversation that started after it was asked for.
    fn change_conversation(&self, change: ConversationChange) {
        if let Ok(mut slot) = self.conversation_change.lock() {
            *slot = Some(change);
        }
        let (conversation, pending) = (
            Arc::clone(&self.conversation),
            Arc::clone(&self.conversation_change),
        );
        self.rt.spawn(async move {
            let mut conv = conversation.lock().await;
            apply_change(&mut conv, &pending);
        });
    }

    /// Skills and MCP servers for the system prompt.
    /// Names of the tools the next task is offered (in the current mode).
    pub fn tool_names(&self) -> Vec<&'static str> {
        self.registry().iter().map(|t| t.name()).collect()
    }

    /// The index for a task on `app` (the docked program): skills made for other programs are
    /// named on one line only, so the prompt carries what fits and the rest stays reachable.
    pub fn skill_index(&self, app: Option<oa_core::AppKind>) -> Vec<(String, String)> {
        index_for(&self.skill_index, &self.skill_apps, app)
    }

    /// Start over: a new conversation, grants forgotten.
    pub fn reset(&self) {
        self.stop();
        self.grants.clear();
        self.pinned.reset();
        self.change_conversation(ConversationChange::Fresh);
    }
}

/// See [`AgentHost::skill_index`]. With no program docked every skill is listed in full.
fn index_for(
    index: &[(String, String)],
    apps: &[(String, Vec<String>)],
    app: Option<oa_core::AppKind>,
) -> Vec<(String, String)> {
    let Some(app) = app else {
        return index.to_vec();
    };
    let key = format!("{app:?}").to_ascii_lowercase();
    let mut out = Vec::with_capacity(index.len());
    let mut elsewhere = Vec::new();
    for (name, desc) in index {
        match apps.iter().find(|(n, _)| n == name) {
            Some((_, for_apps)) if !for_apps.contains(&key) => elsewhere.push(name.as_str()),
            _ => out.push((name.clone(), desc.clone())),
        }
    }
    if !elsewhere.is_empty() {
        out.push((
            "skills for other programs".into(),
            format!(
                "{} (load one by name with skill.load when the task needs that program)",
                elsewhere.join(", ")
            ),
        ));
    }
    out
}

/// What [`AgentHost::change_conversation`] queued.
enum ConversationChange {
    /// A new, empty conversation.
    Fresh,
    /// A saved conversation continued.
    Restore(Vec<oa_llm::ChatMessage>),
}

/// Applies the queued change, if any, to the locked conversation.
fn apply_change(conv: &mut Conversation, pending: &Mutex<Option<ConversationChange>>) {
    let change = pending.lock().ok().and_then(|mut slot| slot.take());
    // The typed-ahead queue and the pinned state belong to the host, not to one conversation
    // (the host replaces the pinned state itself when it resets or restores).
    let (steering, pinned) = (conv.steering(), conv.pinned());
    match change {
        Some(ConversationChange::Fresh) => {
            *conv = Conversation::with_shared(AgentConfig::default(), steering, pinned)
        }
        Some(ConversationChange::Restore(messages)) => {
            *conv = Conversation::with_shared(AgentConfig::default(), steering, pinned);
            conv.restore(messages);
        }
        None => {}
    }
}

/// Sends [`UiMsg::Ended`] if a task's future goes away without sending it itself — a panic in a
/// tool or the model client unwinds the future — so the host never stays busy for good.
struct EndGuard {
    tx: std::sync::mpsc::Sender<UiMsg>,
    task: TaskId,
    armed: bool,
}

impl Drop for EndGuard {
    fn drop(&mut self) {
        if self.armed {
            tracing::error!(task = %self.task, "the task stopped unexpectedly");
            let _ = self.tx.send(UiMsg::Ended {
                task: self.task,
                result: AgentRunResult {
                    ok: false,
                    text: String::new(),
                    reason: oa_agent::FinishReason::Error,
                    steps: 0,
                },
            });
        }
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
        openalex_api_key: settings
            .research
            .openalex_api_key
            .clone()
            .filter(|k| !k.trim().is_empty()),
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

/// The Microsoft 365 refresh token in the Windows credential store. Entra refresh tokens can be
/// longer than one credential holds (2,560 bytes), so it is kept in numbered parts.
///
/// The parts of one token belong to a generation (`m365/refresh/<generation>/<part>`), and the
/// pointer `m365/refresh` = `<generation>:<parts>` names the current one. A new token is written
/// completely under the next generation before the pointer moves, and only then is the old
/// generation deleted: a failure part-way leaves the previous sign-in intact.
struct M365TokenStore<B = CredentialStore>(B);

/// Where secrets live: the Windows credential store (or a map in tests).
trait SecretBackend {
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, value: &str) -> Result<(), String>;
    fn delete(&self, account: &str);
}

/// The Windows credential store.
struct CredentialStore;

impl SecretBackend for CredentialStore {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        oa_config::Secrets::get(account).map_err(|e| e.to_string())
    }
    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        oa_config::Secrets::set(account, value).map_err(|e| e.to_string())
    }
    fn delete(&self, account: &str) {
        let _ = oa_config::Secrets::delete(account);
    }
}

impl<B: SecretBackend> M365TokenStore<B> {
    const POINTER: &'static str = "m365/refresh";
    const PART: usize = 1000;
    const MAX_PARTS: usize = 16;

    fn part(generation: u32, i: usize) -> String {
        format!("{}/{generation}/{i}", Self::POINTER)
    }

    /// `(generation, parts)` of the current token.
    fn current(&self) -> Option<(u32, usize)> {
        let pointer = self.0.get(Self::POINTER).ok().flatten()?;
        let (generation, parts) = pointer.split_once(':')?;
        Some((generation.parse().ok()?, parts.parse().ok()?))
    }

    fn delete_generation(&self, generation: u32, parts: usize) {
        for i in 0..parts {
            self.0.delete(&Self::part(generation, i));
        }
    }
}

impl<B: SecretBackend + Send + Sync> oa_m365::TokenStore for M365TokenStore<B> {
    fn load(&self) -> Option<String> {
        let (generation, parts) = self.current()?;
        let mut token = String::new();
        for i in 0..parts.min(Self::MAX_PARTS) {
            match self.0.get(&Self::part(generation, i)) {
                Ok(Some(part)) => token.push_str(&part),
                Ok(None) => {
                    tracing::warn!("the saved Microsoft 365 sign-in is incomplete; sign in again");
                    return None;
                }
                Err(e) => {
                    tracing::warn!("reading the Microsoft 365 sign-in: {e}");
                    return None;
                }
            }
        }
        (!token.is_empty()).then_some(token)
    }

    fn save(&self, refresh_token: Option<&str>) {
        let old = self.current();
        let Some(token) = refresh_token.filter(|t| !t.is_empty()) else {
            // Sign-out: forget the pointer first, then the parts.
            self.0.delete(Self::POINTER);
            if let Some((generation, parts)) = old {
                self.delete_generation(generation, parts);
            }
            return;
        };
        let chars: Vec<char> = token.chars().collect();
        if chars.len() > Self::PART * Self::MAX_PARTS {
            tracing::warn!("the Microsoft 365 sign-in is too long to keep; it lasts until the app closes");
            return;
        }
        let generation = old.map_or(0, |(g, _)| g.wrapping_add(1));
        let parts: Vec<String> = chars.chunks(Self::PART).map(|p| p.iter().collect()).collect();
        for (i, part) in parts.iter().enumerate() {
            if let Err(e) = self.0.set(&Self::part(generation, i), part) {
                tracing::warn!("keeping the Microsoft 365 sign-in: {e}");
                // Undo the half-written generation; the previous token stays as it was.
                self.delete_generation(generation, i);
                return;
            }
        }
        if let Err(e) = self
            .0
            .set(Self::POINTER, &format!("{generation}:{}", parts.len()))
        {
            tracing::warn!("keeping the Microsoft 365 sign-in: {e}");
            self.delete_generation(generation, parts.len());
            return;
        }
        if let Some((old_generation, old_parts)) = old.filter(|(g, _)| *g != generation) {
            self.delete_generation(old_generation, old_parts);
        }
    }
}

/// SharePoint and Planner (`m365.enabled` with a client id). Downloads go to `download_dir`.
pub fn m365_client(
    settings: &oa_core::settings::Settings,
    download_dir: std::path::PathBuf,
) -> Option<Arc<oa_m365::M365>> {
    if !settings.m365.enabled {
        return None;
    }
    let client_id = settings
        .m365
        .client_id
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    if client_id.is_empty() {
        tracing::info!("Microsoft 365 is on but has no client id; its tools stay off");
        return None;
    }
    let mut cfg = oa_m365::M365Config::new(
        client_id,
        settings.m365.tenant.as_deref().unwrap_or(""),
        download_dir,
    );
    cfg.proxy = settings.llm.proxy.clone().filter(|p| !p.trim().is_empty());
    match oa_m365::M365::new(cfg, Arc::new(M365TokenStore(CredentialStore))) {
        Ok(m) => Some(m),
        Err(e) => {
            tracing::warn!("Microsoft 365 is off: {e}");
            None
        }
    }
}

/// Diagram rendering when `diagram.enabled` is on. Pictures go to `<data>/diagrams`.
pub fn diagram_service(
    settings: &oa_core::settings::Settings,
    data_dir: &std::path::Path,
) -> Option<Arc<oa_diagram::Diagrams>> {
    settings.diagram.enabled.then(|| {
        Arc::new(oa_diagram::Diagrams::new(oa_diagram::DiagramConfig {
            output_dir: data_dir.join("diagrams"),
            scale: 2.0,
        }))
    })
}

/// Image generation when `image.enabled` is on and the service has a key (and, for Seedream, a
/// model). `key` is the API key saved with `image.key_profile`. Pictures go to `<data>/images`.
pub fn image_service(
    settings: &oa_core::settings::Settings,
    data_dir: &std::path::Path,
    key: Option<String>,
) -> Option<Arc<oa_image::Images>> {
    use oa_core::settings::ImageService;
    let s = &settings.image;
    if !s.enabled {
        return None;
    }
    let Some(key) = key.filter(|k| !k.trim().is_empty()) else {
        tracing::warn!("image generation is on but the chosen model profile has no API key");
        return None;
    };
    let model = s.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
    let provider = match s.service {
        ImageService::Wanx => oa_image::ImageProvider::wanx(key, model),
        ImageService::Openai => oa_image::ImageProvider::openai(key, model),
        ImageService::Seedream => {
            let Some(model) = model else {
                tracing::warn!("Seedream needs its model or endpoint id (image.model)");
                return None;
            };
            oa_image::ImageProvider::seedream(key, model)
        }
    };
    let cfg = oa_image::ImageConfig {
        providers: vec![provider],
        output_dir: data_dir.join("images"),
        proxy: settings.llm.proxy.clone().filter(|p| !p.trim().is_empty()),
        ..Default::default()
    };
    match oa_image::Images::new(cfg) {
        Ok(images) => Some(Arc::new(images)),
        Err(e) => {
            tracing::warn!("image generation is off: {e}");
            None
        }
    }
}

/// The user's tool rules when `hooks.enabled` is on: `hooks.rules_file`, else
/// `<data>/hooks.toml`. A missing or invalid file is reported and leaves the rules off.
pub fn hook_rules(
    settings: &oa_core::settings::Settings,
    hooks_dir: &std::path::Path,
) -> Result<Option<oa_hooks::RulesPlugin>, String> {
    // Every rules file installed in extensions\hooks, in name order, unless switched off.
    let mut files: Vec<PathBuf> = std::fs::read_dir(hooks_dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("toml")))
                .filter(|p| {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    !settings
                        .extensions
                        .disabled_hooks
                        .iter()
                        .any(|d| d.eq_ignore_ascii_case(&name))
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    // The extra file of `hooks.rules_file`, when switched on.
    if settings.hooks.enabled
        && let Some(extra) = settings
            .hooks
            .rules_file
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
    {
        files.push(PathBuf::from(extra));
    }
    if files.is_empty() {
        return Ok(None);
    }
    let mut texts = Vec::new();
    let mut problems = Vec::new();
    for path in &files {
        match std::fs::read_to_string(path) {
            Ok(text) => texts.push((path.display().to_string(), text)),
            Err(e) => problems.push(format!("{}: {e}", path.display())),
        }
    }
    let (plugin, bad) = oa_hooks::RulesPlugin::from_files("user", &texts);
    problems.extend(bad);
    for p in &problems {
        tracing::warn!("hook rules: {p}");
    }
    if plugin.is_empty() {
        return if problems.is_empty() {
            Ok(None)
        } else {
            Err(problems.join("; "))
        };
    }
    tracing::info!(rules = plugin.len(), files = texts.len(), "hook rules loaded");
    Ok(Some(plugin))
}

/// The profile tasks run with: `llm.role_mapping.chat`, else `llm.default_profile`, else the first.
pub fn chat_profile(llm: &LlmSettings) -> Option<&LlmProfile> {
    let wanted = llm.role_mapping.chat.as_deref().unwrap_or(&llm.default_profile);
    llm.profiles
        .iter()
        .find(|p| p.id == wanted)
        .or_else(|| llm.profiles.first())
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
        endpoint: oa_llm::Endpoint {
            auth_header: profile.auth_header.trim().to_owned(),
            headers: profile.headers.clone().into_iter().collect(),
            query: profile.query.clone().into_iter().collect(),
        },
    }
}

/// Dialect of a profile's preset: a local runtime preset, a models.dev provider id, or generic.
pub fn compat_for(preset: &str) -> oa_llm::Compat {
    match oa_llm::catalog::LOCAL_PRESETS.iter().find(|p| p.id == preset) {
        // A self-hosted runtime is always reached directly (see `Compat::direct`).
        Some(local) => oa_llm::Compat {
            thinking_wire: local.thinking_wire,
            direct: true,
            ..oa_llm::Compat::default()
        },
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

/// The engine's approval policy for a permission mode of the settings.
pub fn engine_policy(p: oa_core::settings::ApprovalPolicy) -> ApprovalPolicy {
    use oa_core::settings::ApprovalPolicy as P;
    match p {
        P::EveryStep => ApprovalPolicy::EveryStep,
        P::DangerousOnly => ApprovalPolicy::DangerousOnly,
        P::FullAccess => ApprovalPolicy::FullAccess,
    }
}

/// Engine configuration from `agent.*` settings.
pub fn agent_config(s: &oa_core::settings::AgentSettings, ui_locale: &str) -> AgentConfig {
    let budget = usize::try_from(s.context_budget_kb)
        .unwrap_or(256)
        .saturating_mul(1024);
    AgentConfig {
        max_steps: s.max_steps,
        context_budget_bytes: budget,
        // The recent window compaction keeps follows the budget (3/8 of it: 96 KB of the default
        // 256 KB). A fixed 96 KB made any budget below it unenforceable: nothing could be cut.
        keep_recent_bytes: budget / 8 * 3,
        policy: engine_policy(s.approval_policy),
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
mod token_store_tests {
    use std::collections::HashMap;

    use oa_m365::TokenStore as _;

    use super::*;

    /// Secrets in a map; `fail_after` makes the n-th write from now on fail.
    #[derive(Default)]
    struct Map {
        values: Mutex<HashMap<String, String>>,
        fail_after: Mutex<Option<usize>>,
    }

    impl SecretBackend for Map {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            Ok(self
                .values
                .lock()
                .map_err(|e| e.to_string())?
                .get(account)
                .cloned())
        }
        fn set(&self, account: &str, value: &str) -> Result<(), String> {
            let mut fail = self.fail_after.lock().map_err(|e| e.to_string())?;
            if let Some(n) = fail.as_mut() {
                if *n == 0 {
                    return Err("credential store refused".into());
                }
                *n -= 1;
            }
            self.values
                .lock()
                .map_err(|e| e.to_string())?
                .insert(account.to_owned(), value.to_owned());
            Ok(())
        }
        fn delete(&self, account: &str) {
            if let Ok(mut v) = self.values.lock() {
                v.remove(account);
            }
        }
    }

    #[test]
    fn a_long_token_round_trips_and_a_new_one_replaces_it_completely() {
        let store = M365TokenStore(Map::default());
        let long: String = "x".repeat(2500);
        store.save(Some(&long));
        assert_eq!(store.load().as_deref(), Some(long.as_str()));
        store.save(Some("short"));
        assert_eq!(store.load().as_deref(), Some("short"));
        let keys = store.0.values.lock().map(|v| v.len()).unwrap_or(0);
        assert_eq!(keys, 2, "pointer + one part: the old generation is gone");
        store.save(None);
        assert_eq!(store.load(), None);
        assert_eq!(store.0.values.lock().map(|v| v.len()).unwrap_or(9), 0);
    }

    #[test]
    fn a_failed_write_keeps_the_previous_sign_in() {
        let store = M365TokenStore(Map::default());
        store.save(Some(&"a".repeat(1500)));
        // The second part of the new token cannot be written.
        if let Ok(mut f) = store.0.fail_after.lock() {
            *f = Some(1);
        }
        store.save(Some(&"b".repeat(2500)));
        assert_eq!(store.load(), Some("a".repeat(1500)), "old token intact");
        if let Ok(mut f) = store.0.fail_after.lock() {
            *f = None;
        }
        let parts = store.0.values.lock().map(|v| v.len()).unwrap_or(0);
        assert_eq!(parts, 3, "pointer + the two old parts; nothing half-written left");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skills_for_other_programs_are_named_on_one_line() {
        let index: Vec<(String, String)> = ["poster-design", "ppt-design", "long-article"]
            .iter()
            .map(|n| ((*n).to_owned(), format!("{n} text")))
            .collect();
        let apps = vec![
            ("poster-design".to_owned(), vec!["publisher".to_owned()]),
            ("ppt-design".to_owned(), vec!["powerpoint".to_owned()]),
        ];
        assert_eq!(index_for(&index, &apps, None), index);
        let ppt = index_for(&index, &apps, Some(oa_core::AppKind::PowerPoint));
        let names: Vec<&str> = ppt.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["ppt-design", "long-article", "skills for other programs"]);
        assert!(ppt[2].1.starts_with("poster-design ("), "{}", ppt[2].1);
    }

    #[test]
    fn an_untrusted_tool_s_error_text_stays_inside_the_envelope() {
        match wrap_untrusted_result("cli.run", Err(ToolError::Retryable("<injected>".into()))) {
            Err(ToolError::Retryable(m)) => {
                assert!(m.starts_with("<untrusted source=\"cli.run\">"), "{m}");
                assert!(m.contains("<injected>"), "{m}");
            }
            other => panic!("expected a wrapped retryable error, got {other:?}"),
        }
        assert!(matches!(
            wrap_untrusted_result("cli.run", Err(ToolError::Cancelled)),
            Err(ToolError::Cancelled)
        ));
    }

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
        assert_eq!(
            compat_for(&p.preset).thinking_wire,
            oa_llm::ThinkingWire::GeminiThinking
        );
    }

    #[test]
    fn self_hosted_presets_connect_directly_and_cloud_ones_do_not() {
        assert!(
            compat_for("vllm").direct,
            "the default local profile (omlx on 2.2.2.2) bypasses proxies"
        );
        assert!(compat_for("ollama").direct);
        assert!(
            !compat_for("openai").direct,
            "cloud providers keep the system proxy"
        );
        assert!(!compat_for("").direct);
    }

    #[test]
    fn scholarly_search_is_off_until_turned_on() {
        let mut settings = oa_core::settings::Settings::default();
        assert!(
            research_client(&settings).is_none(),
            "nothing leaves the computer by default"
        );
        settings.research.enabled = true;
        settings.research.email = Some("not an address".into());
        assert!(research_client(&settings).is_some());
    }

    #[test]
    fn diagrams_images_and_rules_are_off_until_turned_on() {
        let dir = std::env::temp_dir().join(format!("oa-host-test-{}", std::process::id()));
        let mut settings = oa_core::settings::Settings::default();
        assert!(diagram_service(&settings, &dir).is_none());
        assert!(image_service(&settings, &dir, Some("k".into())).is_none());
        assert!(matches!(hook_rules(&settings, &dir), Ok(None)));
        settings.diagram.enabled = true;
        assert!(diagram_service(&settings, &dir).is_some());
        settings.image.enabled = true;
        assert!(image_service(&settings, &dir, None).is_none(), "no key, no tool");
        assert!(image_service(&settings, &dir, Some("k".into())).is_some());
        settings.image.service = oa_core::settings::ImageService::Seedream;
        assert!(
            image_service(&settings, &dir, Some("k".into())).is_none(),
            "Seedream needs a model id"
        );
        settings.image.model = Some("ep-123".into());
        assert!(image_service(&settings, &dir, Some("k".into())).is_some());
        settings.hooks.enabled = true;
        settings.hooks.rules_file = Some(dir.join("missing.toml").display().to_string());
        assert!(
            hook_rules(&settings, &dir).is_err(),
            "a missing rules file is reported"
        );
    }

    struct Echo;

    impl Tool for Echo {
        fn name(&self) -> &'static str {
            "file.delete"
        }
        fn description(&self) -> &'static str {
            "test"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        fn apps(&self) -> oa_agent::AppMask {
            oa_agent::AppMask::ALWAYS
        }
        fn risk(&self, _: &serde_json::Value) -> Risk {
            Risk::FileSystem
        }
        fn title(&self, _: &serde_json::Value) -> String {
            "delete".into()
        }
        fn run<'a>(
            &'a self,
            _: &'a ToolContext,
            _: serde_json::Value,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>>
        {
            Box::pin(async {
                Ok(ToolOutput {
                    content: "done".into(),
                    summary: String::new(),
                    undo: None,
                    snapshot: None,
                })
            })
        }
    }

    #[test]
    fn rules_can_ask_first_or_refuse_but_never_loosen() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let rules = r#"
            schema_version = 1
            [[rules]]
            name = "files"
            event = "before_tool"
            tools = ["file.*"]
            action = "ask"
            message = "files need a look"
        "#;
        ctx.plugin(oa_hooks::RulesPlugin::from_toml("t", rules).unwrap())
            .unwrap();
        let tool = HookedTool {
            inner: Arc::new(Echo),
            rules: ctx.clone(),
        };
        let args = serde_json::json!({});
        assert_eq!(tool.risk(&args), Risk::Destructive, "ask = always confirmed");
        assert!(tool.title(&args).contains("files need a look"));
    }

    #[test]
    fn guarded_registries_apply_the_rules_to_every_tool_and_only_when_there_are_rules() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let rules = r#"
            schema_version = 1
            [[rules]]
            name = "files"
            event = "before_tool"
            tools = ["file.*"]
            action = "ask"
            message = "files need a look"
        "#;
        ctx.plugin(oa_hooks::RulesPlugin::from_toml("t", rules).unwrap())
            .unwrap();
        let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(Echo)];
        let args = serde_json::json!({});
        let checked = guarded(tools.clone(), Some(&ctx));
        assert!(checked.iter().all(|t| t.risk(&args) == Risk::Destructive));
        let plain = guarded(tools, None);
        assert!(plain.iter().all(|t| t.risk(&args) != Risk::Destructive));
    }

    /// A tool that uses every hook the engine reads besides `risk` and `run`.
    struct Picky;

    impl Tool for Picky {
        fn name(&self) -> &'static str {
            "office.invoke"
        }
        fn description(&self) -> &'static str {
            "test"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object", "properties": { "full": { "type": "string" } } })
        }
        fn schema_for(&self, app: Option<oa_core::AppKind>) -> serde_json::Value {
            match app {
                Some(oa_core::AppKind::Word) => {
                    serde_json::json!({ "type": "object", "properties": { "word": { "type": "string" } } })
                }
                _ => self.schema(),
            }
        }
        fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
            match args.get("full") {
                Some(_) => Ok(()),
                None => Err(ToolError::InvalidArgs("missing field `full`".into())),
            }
        }
        fn always_confirm(&self, _: &serde_json::Value) -> bool {
            true
        }
        fn untrusted(&self) -> bool {
            true
        }
        fn approval_scope(&self, _: &serde_json::Value) -> Option<String> {
            Some("one target".into())
        }
        fn apps(&self) -> oa_agent::AppMask {
            oa_agent::AppMask::ALWAYS
        }
        fn risk(&self, _: &serde_json::Value) -> Risk {
            Risk::EditDoc
        }
        fn title(&self, _: &serde_json::Value) -> String {
            "invoke".into()
        }
        fn run<'a>(
            &'a self,
            _: &'a ToolContext,
            _: serde_json::Value,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>>
        {
            Box::pin(async {
                Ok(ToolOutput {
                    content: "{}".into(),
                    summary: String::new(),
                    undo: None,
                    snapshot: None,
                })
            })
        }
    }

    #[test]
    fn the_rules_wrapper_forwards_every_check_the_engine_relies_on() {
        // With tool rules installed every tool is wrapped; a hook it fails to forward falls back
        // to the trait's default, silently: no per-program schema, no argument check before the
        // approval, no "ask every time" for office.invoke, no tainting of script.run.
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let rules = r#"
            schema_version = 1
            [[rules]]
            name = "files"
            event = "before_tool"
            tools = ["file.*"]
            action = "ask"
            message = "files need a look"
        "#;
        ctx.plugin(oa_hooks::RulesPlugin::from_toml("t", rules).unwrap())
            .unwrap();
        let registry = guarded(vec![Arc::new(Picky) as Arc<dyn Tool>], Some(&ctx));
        let tool = registry.get("office.invoke").expect("registered");
        for app in [None, Some(oa_core::AppKind::Word), Some(oa_core::AppKind::Excel)] {
            assert_eq!(tool.schema_for(app), Picky.schema_for(app), "{app:?}");
        }
        assert!(tool.check(&serde_json::json!({})).is_err());
        assert!(tool.check(&serde_json::json!({ "full": "x" })).is_ok());
        assert!(tool.always_confirm(&serde_json::json!({})));
        assert_eq!(
            tool.approval_scope(&serde_json::json!({})).as_deref(),
            Some("one target")
        );
        assert_eq!(
            tool.risk(&serde_json::json!({})),
            Risk::EditDoc,
            "no rule matched"
        );
        // It envelopes the output itself, but what it read is still untrusted.
        assert!(!tool.untrusted());
        assert!(tool.carries_untrusted());
    }

    #[test]
    fn a_blank_key_is_no_key() {
        let llm = LlmSettings::default();
        let cfg = model_config(&llm.profiles[0], &llm, Some("  ".into()));
        assert_eq!(cfg.api_key, None);
    }

    #[test]
    fn catalog_presets_pick_their_dialect() {
        assert_eq!(
            compat_for("openai").max_tokens_field,
            oa_llm::MaxTokensField::MaxCompletionTokens
        );
        assert_eq!(
            compat_for("alibaba-cn").thinking_wire,
            oa_llm::ThinkingWire::EnableThinking
        );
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
        assert_eq!(
            chat_profile(&llm).map(|p| p.id.as_str()),
            Some("local-qwen"),
            "falls back to the first profile"
        );
    }

    #[test]
    fn agent_settings_map_onto_the_engine() {
        let s = oa_core::settings::AgentSettings {
            approval_policy: oa_core::settings::ApprovalPolicy::EveryStep,
            context_budget_kb: 128,
            language: AgentLanguage::FollowUi,
            ..Default::default()
        };
        let cfg = agent_config(&s, "zh-CN");
        assert!(
            cfg.keep_recent_bytes < cfg.context_budget_bytes,
            "compaction can always get under the budget"
        );
        assert_eq!(cfg.policy, ApprovalPolicy::EveryStep);
        assert_eq!(cfg.context_budget_bytes, 128 * 1024);
        assert_eq!(cfg.reply_language, "zh-CN");
        assert_eq!(cfg.extra_prompt, None);
    }

    #[test]
    fn every_permission_mode_maps_onto_its_engine_policy() {
        use oa_core::settings::ApprovalPolicy as P;
        assert_eq!(engine_policy(P::EveryStep), ApprovalPolicy::EveryStep);
        assert_eq!(engine_policy(P::DangerousOnly), ApprovalPolicy::DangerousOnly);
        assert_eq!(engine_policy(P::FullAccess), ApprovalPolicy::FullAccess);
    }
}
