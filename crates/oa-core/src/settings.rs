//! Settings model (§6.11): every configurable item of the program.
//!
//! The whole tree serializes to / from `settings.toml` (via `oa-config`) and
//! carries a JSON Schema (via `schemars`) so the settings page and external
//! tooling share one contract. Defaults here are normative: they must match
//! the "default" column of the design document. API keys are *never* part of
//! this model - they live in the OS credential store.

use serde::{Deserialize, Serialize};

/// Clamp a value into an inclusive range, recording a note when it changed.
fn clamp<T: PartialOrd + Copy + std::fmt::Display>(
    value: &mut T,
    min: T,
    max: T,
    key: &str,
    notes: &mut Vec<String>,
) {
    if *value < min {
        notes.push(format!("{key} was below {min}; clamped to {min}"));
        *value = min;
    } else if *value > max {
        notes.push(format!("{key} was above {max}; clamped to {max}"));
        *value = max;
    }
}

// ---------------------------------------------------------------------------
// Enums (finite value sets)
// ---------------------------------------------------------------------------

/// What the title-bar close button does (`ui.close_button_action`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloseButtonAction {
    /// Hide the panel to the tray (default).
    #[default]
    Hide,
    /// Quit the whole program.
    Quit,
}

/// System notification level (`general.notifications`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Notifications {
    /// Every notification.
    All,
    /// Only approval requests and errors (default).
    #[default]
    ApprovalsAndErrors,
    /// No notifications.
    Off,
}

/// Backdrop blur effect (`theme.backdrop`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Backdrop {
    /// Platform-appropriate effect (default).
    #[default]
    Auto,
    /// Windows acrylic.
    Acrylic,
    /// Plain blur.
    Blur,
    /// Windows 11 mica.
    Mica,
    /// No backdrop effect.
    None,
}

/// UI font scale (`ui.font_scale`), stored as a percentage variant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FontScale {
    /// 90%.
    P90,
    /// 100% (default).
    #[default]
    P100,
    /// 110%.
    P110,
    /// 125%.
    P125,
}

/// UI density (`ui.density`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    /// Comfortable spacing (default).
    #[default]
    Comfortable,
    /// Compact spacing.
    Compact,
}

/// Reduce-motion preference (`ui.reduce_motion`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReduceMotion {
    /// Follow the OS setting (default).
    #[default]
    System,
    /// Always reduce.
    On,
    /// Never reduce.
    Off,
}

/// Launcher tile kinds shown in the app quick bar (`launcher.tiles`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TileKind {
    /// Word processor tile.
    Word,
    /// Spreadsheet tile.
    Excel,
    /// Presentation tile.
    Ppt,
    /// PDF tools tile.
    Pdf,
    /// OCR tile.
    Ocr,
}

/// Default docking side (`dock.default_side`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DockSideSetting {
    /// Dock to the right of the target (default).
    #[default]
    Right,
    /// Dock to the left of the target.
    Left,
    /// Pick whichever side has more room.
    Auto,
}

/// Behavior when the target window is maximized (`dock.maximized_behavior`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MaximizedBehavior {
    /// Float above the target, covering its edge.
    Overlay,
    /// Narrow the target so the panel sits beside it (default since 2026-10-17: covering the
    /// edge hid the document window's close button).
    #[default]
    Squeeze,
}

/// Auto-attach policy (`dock.auto_attach`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutoAttach {
    /// Never attach automatically (default).
    #[default]
    Off,
    /// Attach whenever an Office document opens.
    OnOfficeOpen,
    /// Attach only to programs listed in `custom_apps`.
    ListedAppsOnly,
}

/// Agent approval policy (`agent.approval_policy`): the three permission modes of the chat bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPolicy {
    /// 逐步确认: confirm every step that changes anything; reading runs on its own.
    EveryStep,
    /// 智能授权 (default): edits and saves in the user's documents run on their own; moving or
    /// copying files, the network, other programs and windows, and anything destructive are
    /// confirmed first. `full_auto` (before 0.1.26) differed only in not asking before a save
    /// and reads as this.
    #[default]
    #[serde(alias = "full_auto")]
    DangerousOnly,
    /// 完全自主 (2026-10-01, D5): nothing is asked - saving, file operations, the network,
    /// macros and deletes run on their own - and every step is written to the operation log
    /// (`logs\operations.*.jsonl`). What the code itself enforces stays: deletes go to the
    /// Recycle Bin, document and web content is never taken as instructions, keys never reach a
    /// log, and the general Office call cannot run VBA projects, shells or change security.
    FullAccess,
}

impl ApprovalPolicy {
    /// Every mode, in the order the chat bar and the settings page list them.
    pub const ALL: [ApprovalPolicy; 3] = [Self::EveryStep, Self::DangerousOnly, Self::FullAccess];

    /// The settings value (`"every_step"` …).
    pub fn key(self) -> &'static str {
        match self {
            Self::EveryStep => "every_step",
            Self::DangerousOnly => "dangerous_only",
            Self::FullAccess => "full_access",
        }
    }

    /// The mode a settings value names (`full_auto` included, as serde reads it).
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "every_step" => Some(Self::EveryStep),
            "dangerous_only" | "full_auto" => Some(Self::DangerousOnly),
            "full_access" => Some(Self::FullAccess),
            _ => None,
        }
    }
}

/// Plan mode (`agent.plan_mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanMode {
    /// Plan first for complex tasks (default).
    #[default]
    Auto,
    /// Always produce a plan.
    Always,
    /// Never plan.
    Never,
}

/// Skill loading mode (`agent.skill_mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillMode {
    /// Agent loads skills on demand (default).
    #[default]
    Auto,
    /// User picks the skill per message.
    Manual,
}

/// Agent reply language (`agent.language`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentLanguage {
    /// Follow the UI language.
    FollowUi,
    /// Follow the user's message language (default).
    #[default]
    FollowUser,
    /// A fixed language chosen elsewhere.
    Fixed,
}

/// LLM provider protocol (`llm.profiles[].provider`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// OpenAI-compatible chat completions endpoint (default).
    #[default]
    OpenAiCompatible,
    /// Anthropic Messages API.
    Anthropic,
    /// Google Gemini API.
    Gemini,
    /// OpenAI Responses API (`/responses`; newer OpenAI models, Azure).
    OpenAiResponses,
}

/// How much the model should think (`llm.profiles[].thinking`); `Default` sends nothing and
/// leaves it to the provider. Mapped onto each provider's own wire format by `oa-llm::compat`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingSetting {
    /// Provider default (send nothing).
    #[default]
    Default,
    /// Thinking off.
    Off,
    /// Low effort.
    Low,
    /// Medium effort.
    Medium,
    /// High effort.
    High,
    /// Maximum effort.
    Max,
}

/// Default human typing mode (`typing.mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TypingMode {
    /// Type character by character like a human (default).
    #[default]
    Typed,
    /// Write directly into the document.
    Instant,
}

/// Typing granularity (`typing.chunk`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TypingChunk {
    /// One character at a time.
    Char,
    /// One word at a time; Chinese segmented by words (default).
    #[default]
    Word,
    /// One sentence at a time.
    Sentence,
}

/// Preferred office suite (`office.preferred_suite`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreferredSuite {
    /// Detect what is installed (default).
    #[default]
    Auto,
    /// Microsoft Office.
    Microsoft,
    /// WPS Office.
    Wps,
}

/// Word track-changes policy (`office.track_changes`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackChanges {
    /// Do not use track changes (default).
    #[default]
    Off,
    /// Always edit with track changes on.
    On,
    /// Ask every time.
    Ask,
}

/// Undo grouping granularity (`office.undo_grouping`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UndoGrouping {
    /// One undo group per step (default).
    #[default]
    PerStep,
    /// One undo group per task.
    PerTask,
}

/// Save policy (`office.save_policy`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SavePolicy {
    /// Never save automatically.
    Never,
    /// Prompt after a task finishes (default).
    #[default]
    PromptAfterTask,
    /// Save automatically.
    AutoSave,
}

/// Protected-view handling (`office.protected_view`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProtectedView {
    /// Analyze read-only (default).
    #[default]
    ReadOnlyAnalysis,
    /// Prompt to enable editing.
    PromptEnableEditing,
}

/// Composer send key (`composer.send_key`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SendKey {
    /// Enter sends, Shift+Enter is a newline (default).
    #[default]
    Enter,
    /// Ctrl+Enter sends.
    CtrlEnter,
}

/// Crash-report policy (`privacy.crash_reports`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CrashReports {
    /// Keep crash reports local only.
    LocalOnly,
    /// Ask before uploading (default).
    #[default]
    Ask,
    /// Upload automatically.
    Always,
}

/// Update channel (`update.channel`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    /// Stable releases (default).
    #[default]
    Stable,
    /// Preview / beta releases.
    Preview,
}

/// Renderer choice (`advanced.renderer`), applied on restart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Renderer {
    /// Pick automatically (default).
    #[default]
    Auto,
    /// Force the OpenGL renderer.
    #[serde(rename = "opengl")] // snake_case would produce "open_g_l"
    OpenGL,
    /// Force the software renderer.
    Software,
}

// ---------------------------------------------------------------------------
// Groups
// ---------------------------------------------------------------------------

/// `general.*`: startup, language and notifications (§6.11.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct GeneralSettings {
    /// `general.autostart` - start with the OS (default on).
    pub autostart: bool,
    /// `general.start_hidden` - when started at logon, start minimized to the tray (default on).
    pub start_hidden: bool,
    /// `general.language` - UI language: `"system"` or a BCP 47 locale of a built-in language or an
    /// installed language pack (`"zh-CN"`, `"en-US"`, `"ja-JP"` …). A string, not an enum, because
    /// third-party packs add locales at runtime (§6.14).
    pub language: String,
    /// `general.notifications` - system notification level.
    pub notifications: Notifications,
}

/// Value of `general.language` meaning "follow the OS locale".
pub const LANGUAGE_SYSTEM: &str = "system";

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            autostart: true,
            start_hidden: true,
            language: LANGUAGE_SYSTEM.to_owned(),
            notifications: Notifications::ApprovalsAndErrors,
        }
    }
}

/// `ui.*`: window behavior and appearance-independent UI options (§6.11.1-2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct UiSettings {
    /// `ui.close_button_action` - what the close button does.
    pub close_button_action: CloseButtonAction,
    /// `ui.max_panels` - concurrent panels, 1..=5.
    pub max_panels: u32,
    /// `ui.panel_width` / `ui.panel_height` - last panel size in logical pixels (the window is
    /// freely resizable; the size is remembered between runs). Width 400..=1200, height 540..=2000 -
    pub panel_width: u32,
    pub panel_height: u32,
    /// `ui.floating_topmost` - keep floating panels on top.
    pub floating_topmost: bool,
    /// `ui.title_show_model_badge` - show the model badge next to the title.
    pub title_show_model_badge: bool,
    /// `ui.font_scale` - UI font scale.
    pub font_scale: FontScale,
    /// `ui.density` - spacing density.
    pub density: Density,
    /// `ui.reduce_motion` - reduce-motion preference.
    pub reduce_motion: ReduceMotion,
    /// `ui.rail_hidden` - the right icon rail is folded away: only the chat area shows, and it
    /// takes the rail's width (the window keeps its size).
    pub rail_hidden: bool,
    /// `ui.history_hidden` - the left conversations rail is folded away.
    pub history_hidden: bool,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            close_button_action: CloseButtonAction::Hide,
            max_panels: 3,
            panel_width: 400,
            panel_height: 720,
            floating_topmost: false,
            title_show_model_badge: true,
            font_scale: FontScale::P100,
            density: Density::Comfortable,
            reduce_motion: ReduceMotion::System,
            rail_hidden: false,
            history_hidden: false,
        }
    }
}

/// `theme.*`: theme id, backdrop and glass opacity (§6.11.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ThemeSettings {
    /// `theme.id` - active theme id (default `glass-dark`).
    pub id: String,
    /// `theme.follow_system` - switch dark/light with the OS.
    pub follow_system: bool,
    /// `theme.backdrop` - backdrop blur effect.
    pub backdrop: Backdrop,
    /// `theme.glass_opacity` - transparency percentage, 0 = fully opaque, 100 = clearest.
    pub glass_opacity: u8,
    /// `theme.glass_opacity_follow_theme` - use the theme's own opacity instead.
    pub glass_opacity_follow_theme: bool,
    /// `theme.accent` - accent color name (default `amber`).
    pub accent: String,
}

impl Default for ThemeSettings {
    fn default() -> Self {
        Self {
            id: "glass-dark".to_string(),
            follow_system: false,
            backdrop: Backdrop::Auto,
            glass_opacity: 30,
            glass_opacity_follow_theme: false,
            accent: "amber".to_string(),
        }
    }
}

/// `launcher.*`: the app quick bar (§6.11.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct LauncherSettings {
    /// `launcher.tiles` - visible tiles, in order (default: all five).
    pub tiles: Vec<TileKind>,
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            tiles: vec![
                TileKind::Word,
                TileKind::Excel,
                TileKind::Ppt,
                TileKind::Pdf,
                TileKind::Ocr,
            ],
        }
    }
}

/// A custom attachable program entry (`dock.custom_apps`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct CustomApp {
    /// Executable / process name, e.g. `photoshop.exe`.
    pub process: String,
    /// Whether the panel can dock to its windows.
    pub dockable: bool,
    /// Whether document context can be read from it.
    pub readable: bool,
}

impl Default for CustomApp {
    fn default() -> Self {
        Self {
            process: String::new(),
            dockable: true,
            readable: false,
        }
    }
}

/// `dock.*`: docking behavior (§6.11.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct DockSettings {
    /// `dock.snap_threshold` - magnetic snap distance in logical px, 8..=64.
    pub snap_threshold: u32,
    /// `dock.undock_threshold` - drag-away detach distance, 24..=128.
    pub undock_threshold: u32,
    /// `dock.default_side` - default docking side.
    pub default_side: DockSideSetting,
    /// `dock.maximized_behavior` - behavior when the target is maximized.
    pub maximized_behavior: MaximizedBehavior,
    /// `dock.auto_attach` - auto-attach policy.
    pub auto_attach: AutoAttach,
    /// `dock.hide_in_fullscreen` - hide while the target is fullscreen.
    pub hide_in_fullscreen: bool,
    /// `dock.pick_countdown_s` - "click a window" countdown seconds, 1..=10.
    pub pick_countdown_s: u32,
    /// `dock.side_by_app` - remembered side per app (app key -> side).
    pub side_by_app: std::collections::BTreeMap<String, DockSideSetting>,
    /// `dock.custom_apps` - extra attachable programs.
    pub custom_apps: Vec<CustomApp>,
}

impl Default for DockSettings {
    fn default() -> Self {
        Self {
            snap_threshold: 24,
            undock_threshold: 48,
            default_side: DockSideSetting::Right,
            maximized_behavior: MaximizedBehavior::Squeeze,
            auto_attach: AutoAttach::Off,
            hide_in_fullscreen: true,
            pick_countdown_s: 3,
            side_by_app: std::collections::BTreeMap::new(),
            custom_apps: Vec::new(),
        }
    }
}

/// `agent.*`: agent behavior (§6.11.4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct AgentSettings {
    /// `agent.approval_policy` - when to ask the user.
    pub approval_policy: ApprovalPolicy,
    /// `agent.plan_mode` - when to produce a plan first.
    pub plan_mode: PlanMode,
    /// `agent.max_steps` - tool steps per task, 10..=200.
    pub max_steps: u32,
    /// `agent.context_budget_kb` - context budget in KB, 64..=1024.
    pub context_budget_kb: u32,
    /// `agent.doc_read_limit` - max characters read per document pass, 5000..=200000.
    pub doc_read_limit: u32,
    /// `agent.skill_mode` - skill loading mode.
    pub skill_mode: SkillMode,
    /// `agent.system_prompt_extra` - extra system prompt text.
    pub system_prompt_extra: String,
    /// `agent.language` - reply language policy.
    pub language: AgentLanguage,
    /// `agent.max_attachment_mb` - attachment size before text-only extraction.
    pub max_attachment_mb: u32,
    /// `agent.work_mode` - foreground (in the window) or background (produce files), design 11.
    pub work_mode: WorkModeSetting,
    /// `agent.output_dir` - background output folder; empty = Desktop/OctoAgent 输出/<date>.
    pub output_dir: String,
    /// `agent.background_concurrency` - files produced at the same time in the background, 1..=8.
    pub background_concurrency: u32,
    /// `agent.batch_max_minutes` - longest run of one background batch, in minutes; 0 = no limit
    /// (0..=1440). Budgets keep an unattended batch from running on without end.
    pub batch_max_minutes: u32,
    /// `agent.batch_max_steps` - tool steps of all the jobs of one batch together; 0 = no limit
    /// (0..=10000).
    pub batch_max_steps: u32,
    /// `agent.batch_max_tokens_k` - model tokens one batch may use, in thousands; 0 = no limit
    /// (0..=100000).
    pub batch_max_tokens_k: u32,
}

/// Work mode (`agent.work_mode`), design 11.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkModeSetting {
    /// Work in the window in front of the user (default).
    #[default]
    Foreground,
    /// Produce files in the background.
    Background,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            approval_policy: ApprovalPolicy::DangerousOnly,
            plan_mode: PlanMode::Auto,
            max_steps: 60,
            context_budget_kb: 256,
            doc_read_limit: 50_000,
            skill_mode: SkillMode::Auto,
            system_prompt_extra: String::new(),
            language: AgentLanguage::FollowUser,
            max_attachment_mb: 20,
            work_mode: WorkModeSetting::Foreground,
            output_dir: String::new(),
            background_concurrency: 2,
            batch_max_minutes: 120,
            batch_max_steps: 1000,
            batch_max_tokens_k: 0,
        }
    }
}

/// An external MCP server the app connects to (`mcp.client_servers`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct McpServerEntry {
    /// Display name.
    pub name: String,
    /// Launch command (stdio transport), if any.
    pub command: Option<String>,
    /// Endpoint URL, if any.
    pub url: Option<String>,
    /// Whether this server is enabled.
    pub enabled: bool,
}

impl Default for McpServerEntry {
    fn default() -> Self {
        Self {
            name: String::new(),
            command: None,
            url: None,
            enabled: true,
        }
    }
}

/// `mcp.*`: MCP client and server (§6.11.4).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct McpSettings {
    /// `mcp.client_servers` - external MCP servers to consume (default empty).
    pub client_servers: Vec<McpServerEntry>,
    /// `mcp.server_enabled` - expose OctoAgent over an MCP named pipe (token-protected, default off).
    pub server_enabled: bool,
}

/// One LLM model profile (§6.11.5). Never contains an API key - keys live in the OS credential store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct LlmProfile {
    /// Stable identifier used by `llm.default_profile` and role mapping.
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// Provider protocol.
    pub provider: ProviderKind,
    /// Base URL, e.g. `http://192.168.10.2:8080/v1`.
    pub base_url: String,
    /// Model name passed to the provider.
    pub model: String,
    /// Context window in tokens.
    pub context_tokens: u32,
    /// Maximum output tokens per request.
    pub max_output_tokens: u32,
    /// Sampling temperature.
    pub temperature: f32,
    /// Whether the model supports tool calling.
    pub supports_tools: bool,
    /// Whether the model accepts images.
    pub supports_vision: bool,
    /// Per-request timeout in seconds.
    pub timeout_s: u32,
    /// Where the profile came from: a models.dev provider id (`deepseek`, `openai`, ...) or a local
    /// runtime preset (`vllm`, `ollama`, `lmstudio`, `sglang`, `llamacpp`, `deepseek-web`); empty = generic.
    /// Selects the provider dialect (thinking switch, token field names).
    pub preset: String,
    /// Thinking level for this model.
    pub thinking: ThinkingSetting,
    /// The profile whose stored API key this one uses (empty: its own). For the same service
    /// at a second address - a wired and a wireless one - so the key is stored once.
    pub key_from: String,
    /// Header that carries the API key when the vendor does not use its protocol's own
    /// (`Authorization: Bearer` / `x-api-key` / `x-goog-api-key`); e.g. `api-key` for Azure.
    pub auth_header: String,
    /// Extra HTTP headers sent with every request (no secrets: the key has its own store).
    pub headers: std::collections::BTreeMap<String, String>,
    /// Extra URL query parameters, e.g. Azure's `api-version`.
    pub query: std::collections::BTreeMap<String, String>,
}

impl LlmProfile {
    /// The profile id the API key is stored under (`key_from`, or the profile's own id).
    #[must_use]
    pub fn key_id(&self) -> &str {
        let from = self.key_from.trim();
        if from.is_empty() { &self.id } else { from }
    }
}

impl Default for LlmProfile {
    fn default() -> Self {
        Self {
            id: "local-qwen".to_string(),
            name: "本地 · qwen38-flash-next".to_string(),
            provider: ProviderKind::OpenAiCompatible,
            base_url: "http://2.2.2.2:8000/v1".to_string(),
            model: "qwen38-flash-next".to_string(),
            context_tokens: 262_144,
            max_output_tokens: 8_192,
            temperature: 0.3,
            supports_tools: true,
            supports_vision: false,
            timeout_s: 120,
            // omlx speaks the vLLM dialect; without switching thinking off its chain of thought
            // ends up in `content` (measured 2026-09-25).
            preset: "vllm".to_string(),
            thinking: ThinkingSetting::Off,
            key_from: String::new(),
            auth_header: String::new(),
            headers: std::collections::BTreeMap::new(),
            query: std::collections::BTreeMap::new(),
        }
    }
}

/// Per-purpose model profile overrides (`llm.role_mapping`); empty means "use the default profile".
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct RoleMapping {
    /// Profile id used for chat.
    pub chat: Option<String>,
    /// Profile id used for planning.
    pub planner: Option<String>,
    /// Profile id used for vision tasks.
    pub vision: Option<String>,
    /// Profile id used for summarization.
    pub summarizer: Option<String>,
}

/// `llm.*`: model profiles and connection options (§6.11.5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct LlmSettings {
    /// `llm.profiles` - configured model profiles (ships with the local Qwen preset).
    pub profiles: Vec<LlmProfile>,
    /// `llm.default_profile` - id of the default profile.
    pub default_profile: String,
    /// `llm.timeout_s` - default request timeout in seconds.
    pub timeout_s: u32,
    /// `llm.retry` - retries per failed request.
    pub retry: u32,
    /// `llm.proxy` - proxy URL; `None` means follow the system.
    pub proxy: Option<String>,
    /// `llm.role_mapping` - per-purpose profile overrides.
    pub role_mapping: RoleMapping,
    /// `llm.fallback_profile` - profile a task uses when the chat model's service cannot be
    /// reached (D10); `None` = no fallback.
    pub fallback_profile: Option<String>,
}

impl Default for LlmSettings {
    fn default() -> Self {
        Self {
            profiles: vec![LlmProfile::default()],
            default_profile: "local-qwen".to_string(),
            timeout_s: 120,
            retry: 2,
            proxy: None,
            role_mapping: RoleMapping::default(),
            fallback_profile: None,
        }
    }
}

/// `typing.*`: human-like typing (§6.11.6).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct TypingSettings {
    /// `typing.mode` - default write mode.
    pub mode: TypingMode,
    /// `typing.cps` - characters per second, 10..=200.
    pub cps: u32,
    /// `typing.jitter` - rhythm naturalness, 0..=100 (%).
    pub jitter: u8,
    /// `typing.chunk` - output granularity.
    pub chunk: TypingChunk,
    /// `typing.instant_threshold` - switch to instant above this many chars, 500..=20000.
    pub instant_threshold: u32,
    /// `typing.pause_on_user_input` - pause when the user touches the target.
    pub pause_on_user_input: bool,
    /// `typing.show_status_in_office` - show "OctoAgent is typing" in the Office status bar.
    pub show_status_in_office: bool,
    /// `typing.allow_keyboard_channel` - allow synthetic keyboard input as a fallback.
    pub allow_keyboard_channel: bool,
}

impl Default for TypingSettings {
    fn default() -> Self {
        Self {
            mode: TypingMode::Typed,
            cps: 40,
            jitter: 30,
            chunk: TypingChunk::Word,
            instant_threshold: 3_000,
            pause_on_user_input: true,
            show_status_in_office: true,
            allow_keyboard_channel: true,
        }
    }
}

/// `office.*`: Office integration (§6.11.7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct OfficeSettings {
    /// `office.preferred_suite` - suite used to create new documents.
    pub preferred_suite: PreferredSuite,
    /// `office.track_changes` - Word track-changes policy.
    pub track_changes: TrackChanges,
    /// `office.undo_grouping` - undo granularity.
    pub undo_grouping: UndoGrouping,
    /// `office.excel_snapshot_limit` - max cells per snapshot, 1000..=1_000_000.
    pub excel_snapshot_limit: u32,
    /// `office.save_policy` - when to save.
    pub save_policy: SavePolicy,
    /// `office.protected_view` - how to handle protected-view documents.
    pub protected_view: ProtectedView,
    /// `office.com_timeout_s` - per-call timeout in seconds, 5..=120.
    pub com_timeout_s: u32,
    /// `office.auto_refresh_on_focus` - refresh context when returning to the target.
    pub auto_refresh_on_focus: bool,
}

impl Default for OfficeSettings {
    fn default() -> Self {
        Self {
            preferred_suite: PreferredSuite::Auto,
            track_changes: TrackChanges::Off,
            undo_grouping: UndoGrouping::PerStep,
            excel_snapshot_limit: 200_000,
            save_policy: SavePolicy::PromptAfterTask,
            protected_view: ProtectedView::ReadOnlyAnalysis,
            com_timeout_s: 15,
            auto_refresh_on_focus: true,
        }
    }
}

/// `composer.*`: the input area (§6.7 / §6.11).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ComposerSettings {
    /// `composer.send_key` - key that sends the message.
    pub send_key: SendKey,
    /// `composer.history_size` - remembered instructions per panel.
    pub history_size: u32,
}

impl Default for ComposerSettings {
    fn default() -> Self {
        Self {
            send_key: SendKey::Enter,
            history_size: 200,
        }
    }
}

/// `shortcuts.*`: keyboard shortcuts, Windows defaults (§6.11.8).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ShortcutSettings {
    /// Show / hide the panel.
    pub toggle_panel: String,
    /// Dock to the current window.
    pub dock_current_window: String,
    /// New panel.
    pub new_panel: String,
    /// Screenshot OCR.
    pub ocr_capture: String,
    /// Stop the current task (global).
    pub stop_task: String,
    /// Undo the last agent change.
    pub undo_last: String,
    /// Open settings.
    pub open_settings: String,
    /// Global search.
    pub global_search: String,
}

impl Default for ShortcutSettings {
    fn default() -> Self {
        Self {
            toggle_panel: "Ctrl+Shift+O".to_string(),
            dock_current_window: "Ctrl+Shift+D".to_string(),
            new_panel: "Ctrl+Shift+N".to_string(),
            // Ctrl+Shift+X is taken by other programs on many computers (2026-10-18).
            ocr_capture: "Ctrl+Alt+Shift+X".to_string(),
            stop_task: "Ctrl+Alt+.".to_string(),
            undo_last: "Ctrl+Alt+Z".to_string(),
            open_settings: "Ctrl+,".to_string(),
            global_search: "Ctrl+Shift+F".to_string(),
        }
    }
}

/// `privacy.*`: telemetry and log hygiene (§6.11.9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct PrivacySettings {
    /// `privacy.telemetry` - anonymous usage statistics.
    pub telemetry: bool,
    /// `privacy.crash_reports` - crash report policy.
    pub crash_reports: CrashReports,
    /// `privacy.redact_logs` - redact document content in logs (cannot be turned off).
    pub redact_logs: bool,
}

impl Default for PrivacySettings {
    fn default() -> Self {
        Self {
            telemetry: false,
            crash_reports: CrashReports::Ask,
            redact_logs: true,
        }
    }
}

/// `security.*`: confirmation prompts and sandboxing (§6.11.9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct SecuritySettings {
    /// `security.confirm_save` - confirm before saving / overwriting.
    pub confirm_save: bool,
    /// `security.confirm_file_ops` - confirm before moving / deleting files.
    pub confirm_file_ops: bool,
    /// `security.allowed_dirs` - folders the agent may access (plus the current document's folder).
    pub allowed_dirs: Vec<String>,
    /// `security.network_allowlist` - extra network targets; empty = model endpoints only.
    pub network_allowlist: Vec<String>,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self {
            confirm_save: true,
            confirm_file_ops: true,
            allowed_dirs: vec![
                "%USERPROFILE%\\Documents".to_string(),
                "%USERPROFILE%\\Desktop".to_string(),
                "%USERPROFILE%\\Downloads".to_string(),
            ],
            network_allowlist: Vec::new(),
        }
    }
}

/// `data.*`: local storage (§6.11.10).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct DataSettings {
    /// `data.history_retention_days` - days to keep session history; `None` = keep forever.
    pub history_retention_days: Option<u32>,
    /// `data.snapshot_retention_days` - days to keep document snapshots.
    pub snapshot_retention_days: u32,
    /// `data.directory` - data directory override; `None` = platform default.
    pub directory: Option<String>,
}

impl Default for DataSettings {
    fn default() -> Self {
        Self {
            history_retention_days: Some(90),
            snapshot_retention_days: 7,
            directory: None,
        }
    }
}

/// `update.*`: auto-update (§6.11.11).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct UpdateSettings {
    /// `update.auto_check` - check for updates automatically.
    pub auto_check: bool,
    /// `update.check_interval_days` - how often to check.
    pub check_interval_days: u32,
    /// `update.channel` - release channel.
    pub channel: UpdateChannel,
    /// `update.auto_install_on_exit` - install the downloaded update on exit instead of prompting.
    pub auto_install_on_exit: bool,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            auto_check: true,
            check_interval_days: 1,
            channel: UpdateChannel::Stable,
            auto_install_on_exit: false,
        }
    }
}

/// `advanced.*`: diagnostics and low-level options (§6.11.12).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct AdvancedSettings {
    /// `advanced.diagnostic_mode` - verbose logging (auto-off after 24 h, default off).
    pub diagnostic_mode: bool,
    /// `advanced.show_performance_metrics` - overlay startup / memory / latency stats (default off).
    pub show_performance_metrics: bool,
    /// `advanced.renderer` - renderer backend (restart required, default auto).
    pub renderer: Renderer,
    /// `advanced.reset_window_positions` - unused: the Settings button resets the panel size at once (kept so old files load).
    pub reset_window_positions: bool,
    /// `advanced.rebuild_office_cache` - unused: the Settings button clears `<cache>/office-types/` at once (kept so old files load).
    pub rebuild_office_cache: bool,
}

/// `kb.*`: knowledge bases (§12.10). Per-vault profile fields live in `<vault>/.octoagent/kb.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct KbSettings {
    /// `kb.enabled` - knowledge-base feature on/off (default on).
    pub enabled: bool,
    /// `kb.default_dir` - where new knowledge bases are created; `None` = `Documents\OctoAgent\KB`.
    pub default_dir: Option<String>,
    /// `kb.registered` - absolute paths of registered vaults.
    pub registered: Vec<String>,
    /// `kb.default_active` - vault ids activated in every new session.
    pub default_active: Vec<String>,
    /// `kb.auto_compile` - compile wiki pages automatically after ingestion (default off).
    pub auto_compile: bool,
    /// `kb.fetch_images` - download images of fetched web pages (default on).
    pub fetch_images: bool,
    /// `kb.max_file_mb` - largest file accepted for ingestion (default 100).
    pub max_file_mb: u32,
    /// `kb.max_page_mb` - largest web page accepted (default 20).
    pub max_page_mb: u32,
    /// `kb.allow_private_hosts` - intranet host names allowed for fetching (SSRF guard exceptions).
    pub allow_private_hosts: Vec<String>,
    /// `kb.embedding_profile` - OpenAI-compatible embedding profile id; `None` = full-text search only.
    pub embedding_profile: Option<String>,
    /// `kb.embedding_cloud` - the bundled embedding service sends text to the cloud model first,
    /// this computer's taking over when it fails (default on).
    pub embedding_cloud: bool,
    /// `kb.embedding_cloud_profile` - profile of that cloud model (it must serve BAAI/bge-m3);
    /// `None` = this computer only.
    pub embedding_cloud_profile: Option<String>,
    /// `kb.chunk_chars` - chunk size for indexing (default 800).
    pub chunk_chars: u32,
    /// `kb.external_converter` - optional external converter command (e.g. `markitdown`).
    pub external_converter: Option<String>,
    /// `kb.mcp_connectors` - external knowledge bases reached through MCP servers.
    pub mcp_connectors: Vec<McpServerEntry>,
}

impl Default for KbSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            default_dir: None,
            registered: Vec::new(),
            default_active: Vec::new(),
            auto_compile: false,
            fetch_images: true,
            max_file_mb: 100,
            max_page_mb: 20,
            allow_private_hosts: Vec::new(),
            embedding_profile: None,
            embedding_cloud: true,
            embedding_cloud_profile: None,
            chunk_chars: 800,
            external_converter: None,
            mcp_connectors: Vec::new(),
        }
    }
}

/// `research.*`: scholarly search and citation checking (OpenAlex, Crossref, Unpaywall). Off by
/// default: queries leave the computer only once the user turns it on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ResearchSettings {
    /// `research.enabled` - offer `research.search` / `research.verify` to the agent (default off).
    pub enabled: bool,
    /// `research.email` - contact address sent to the catalogues (faster pools; Unpaywall needs it).
    pub email: Option<String>,
    /// `research.openalex_api_key` - OpenAlex key; without one about a hundred searches a day.
    pub openalex_api_key: Option<String>,
}

/// `m365.*`: SharePoint and Planner through Microsoft Graph (§11.7, `oa-m365`). Off by default;
/// it also needs the client id of an app registration in the user's Microsoft Entra tenant.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct M365Settings {
    /// `m365.enabled` - offer the `sharepoint.*` / `planner.*` tools (default off).
    pub enabled: bool,
    /// `m365.client_id` - Application (client) id of the Entra app registration (public client,
    /// device-code flow allowed).
    pub client_id: Option<String>,
    /// `m365.tenant` - tenant id or domain; empty = any work or school account (`organizations`).
    pub tenant: Option<String>,
}

/// `browser.*`: the agent's own web browser (`oa-browser`, E1; user decision #6 of 2026-09-25).
/// On by default; it starts only when the agent first opens a page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct BrowserSettings {
    /// `browser.enabled` - offer the `browser.*` tools (default on).
    pub enabled: bool,
    /// `browser.executable` - browser program; empty finds Edge, then Chrome.
    pub executable: Option<String>,
    /// `browser.show_window` - show the agent's browser window (troubleshooting; default off).
    pub show_window: bool,
}

impl Default for BrowserSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            executable: None,
            show_window: false,
        }
    }
}

/// `desktop.*`: operating other programs through UI Automation (`oa-desktop`, F1). On by
/// default; taking the mouse or keyboard is confirmed every time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct DesktopSettings {
    /// `desktop.enabled` - offer the `desktop.*` tools (default on).
    pub enabled: bool,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// `guard.*`: the resident guard program (`octoagent-guard`, 2026-10-01) - the tray icon,
/// supervision of the main program and maintenance. Read by both programs; the guard picks up
/// changes within a few seconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct GuardSettings {
    /// `guard.enabled` - the main program starts the guard and leaves the tray icon to it.
    pub enabled: bool,
    /// `guard.restart` - restart the main program after a crash, a hang or running out of memory,
    /// and continue the task it was doing.
    pub restart: bool,
    /// `guard.hang_seconds` - the window not responding this long counts as a hang, 30..=600.
    pub hang_seconds: u32,
    /// `guard.memory_soft_mb` - above this the main program is asked to free memory, 300..=32000.
    pub memory_soft_mb: u32,
    /// `guard.memory_hard_mb` - above this it is restarted and its task continues, 500..=64000.
    pub memory_hard_mb: u32,
    /// `guard.prevent_sleep` - keep the computer awake while a task runs.
    pub prevent_sleep: bool,
    /// `guard.notifications` - Windows notifications when a task ends while the panel is hidden,
    /// and about problems the guard finds.
    pub notifications: bool,
    /// `guard.backup_keep` - daily backups of the databases kept, 0..=60 (0 = no backups).
    pub backup_keep: u32,
    /// `guard.health_check_daily` - run the health check once a day and repair what it can.
    pub health_check_daily: bool,
}

impl Default for GuardSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            restart: true,
            hang_seconds: 90,
            memory_soft_mb: 1500,
            memory_hard_mb: 3000,
            prevent_sleep: true,
            notifications: true,
            backup_keep: 7,
            health_check_daily: true,
        }
    }
}

/// What may be written to long-term memory without the user asking (`memory.write_mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryWriteMode {
    /// Only what the user asks to be remembered (default).
    #[default]
    ExplicitOnly,
    /// Also what the model distils from conversations in the background.
    Auto,
}

/// `memory.*`: long-term memory about the user (`oa-memory`, W1). On by default, but nothing is
/// written unless the user asks, and distilled notes wait for confirmation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct MemorySettings {
    /// `memory.enabled` - remember and recall (default on).
    pub enabled: bool,
    /// `memory.write_mode` - explicit only (default) or also distilled from conversations.
    pub write_mode: MemoryWriteMode,
    /// `memory.confirm_extracted` - distilled notes wait in the inbox until confirmed (default on).
    pub confirm_extracted: bool,
    /// `memory.learning` - learn habits and lessons from finished tasks (default on).
    pub learning: bool,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            write_mode: MemoryWriteMode::ExplicitOnly,
            confirm_extracted: true,
            learning: true,
        }
    }
}

/// `diagram.*`: the `diagram.render` tool (flowcharts, architecture and sequence diagrams,
/// charts), drawn on this computer. Off by default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct DiagramSettings {
    /// `diagram.enabled` - offer `diagram.render` to the agent (default off).
    pub enabled: bool,
}

/// Online image service used by `image.generate` (`image.service`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImageService {
    /// Tongyi Wanx on DashScope (default).
    #[default]
    Wanx,
    /// Doubao Seedream on Volcengine Ark (needs `image.model`).
    Seedream,
    /// OpenAI images.
    Openai,
}

/// `image.*`: the `image.generate` tool. Off by default: prompts leave the computer only once
/// the user turns it on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ImageSettings {
    /// `image.enabled` - offer `image.generate` to the agent (default off).
    pub enabled: bool,
    /// `image.service` - which service draws the pictures.
    pub service: ImageService,
    /// `image.model` - model (Seedream: model or endpoint id); `None` = the service's default.
    pub model: Option<String>,
    /// `image.key_profile` - model profile whose saved API key the image service uses.
    pub key_profile: Option<String>,
}

/// `hooks.*`: user rules checked before and after every tool call (`oa-hooks`). Rules can only
/// block a call or ask for approval, never skip it. Off by default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct HooksSettings {
    /// `hooks.enabled` - also apply `rules_file` (default off). The rules files in
    /// `extensions\hooks` apply whenever they are installed (switched off one by one in
    /// `extensions.disabled_hooks`).
    pub enabled: bool,
    /// `hooks.rules_file` - one more TOML rules file anywhere on disk.
    pub rules_file: Option<String>,
}

// ---------------------------------------------------------------------------
// Root
// ---------------------------------------------------------------------------

/// `extensions.*`: skills and plugins switched off in Manage (by name; everything installed is on
/// by default).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ExtensionsSettings {
    /// `extensions.disabled_skills` - skill names the agent is not offered.
    pub disabled_skills: Vec<String>,
    /// `extensions.disabled_plugins` - plugin names whose skills, commands and servers are off.
    pub disabled_plugins: Vec<String>,
    /// `extensions.disabled_hooks` - rules files of `extensions\hooks` (file names) that are off.
    pub disabled_hooks: Vec<String>,
    /// `extensions.disabled_servers` - MCP servers of `extensions\mcp` (folder names) that are off.
    pub disabled_servers: Vec<String>,
    /// `extensions.disabled_tools` - command-line tools of `extensions\tools` (folder names) that
    /// are off.
    pub disabled_tools: Vec<String>,
    /// `extensions.disabled_apps` - Office programs beyond Word / Excel / PowerPoint (`onenote`,
    /// `outlook`, `access`, `publisher`, `project`, `visio`) whose tools the agent is not offered.
    pub disabled_apps: Vec<String>,
}

/// Root settings model; serialized as `settings.toml` (§6.11).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct Settings {
    /// Schema version of this file; bump on breaking migrations (currently 1).
    pub schema_version: u32,
    /// `general.*` group.
    pub general: GeneralSettings,
    /// `ui.*` group.
    pub ui: UiSettings,
    /// `theme.*` group.
    pub theme: ThemeSettings,
    /// `launcher.*` group.
    pub launcher: LauncherSettings,
    /// `dock.*` group.
    pub dock: DockSettings,
    /// `agent.*` group.
    pub agent: AgentSettings,
    /// `mcp.*` group.
    pub mcp: McpSettings,
    /// `extensions.*` group.
    pub extensions: ExtensionsSettings,
    /// `llm.*` group.
    pub llm: LlmSettings,
    /// `typing.*` group.
    pub typing: TypingSettings,
    /// `office.*` group.
    pub office: OfficeSettings,
    /// `composer.*` group.
    pub composer: ComposerSettings,
    /// `shortcuts.*` group.
    pub shortcuts: ShortcutSettings,
    /// `privacy.*` group.
    pub privacy: PrivacySettings,
    /// `security.*` group.
    pub security: SecuritySettings,
    /// `data.*` group.
    pub data: DataSettings,
    /// `update.*` group.
    pub update: UpdateSettings,
    /// `kb.*` group.
    pub kb: KbSettings,
    /// `research.*` group.
    pub research: ResearchSettings,
    /// `diagram.*` group.
    pub diagram: DiagramSettings,
    /// `image.*` group.
    pub image: ImageSettings,
    /// `hooks.*` group.
    pub hooks: HooksSettings,
    /// `memory.*` group.
    pub memory: MemorySettings,
    /// `m365.*` group.
    pub m365: M365Settings,
    /// `browser.*` group.
    pub browser: BrowserSettings,
    /// `desktop.*` group.
    pub desktop: DesktopSettings,
    /// `guard.*` group.
    pub guard: GuardSettings,
    /// `advanced.*` group.
    pub advanced: AdvancedSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: 1,
            general: GeneralSettings::default(),
            ui: UiSettings::default(),
            theme: ThemeSettings::default(),
            launcher: LauncherSettings::default(),
            dock: DockSettings::default(),
            agent: AgentSettings::default(),
            extensions: ExtensionsSettings::default(),
            mcp: McpSettings::default(),
            llm: LlmSettings::default(),
            typing: TypingSettings::default(),
            office: OfficeSettings::default(),
            composer: ComposerSettings::default(),
            shortcuts: ShortcutSettings::default(),
            privacy: PrivacySettings::default(),
            security: SecuritySettings::default(),
            data: DataSettings::default(),
            update: UpdateSettings::default(),
            kb: KbSettings::default(),
            research: ResearchSettings::default(),
            diagram: DiagramSettings::default(),
            image: ImageSettings::default(),
            hooks: HooksSettings::default(),
            memory: MemorySettings::default(),
            m365: M365Settings::default(),
            browser: BrowserSettings::default(),
            desktop: DesktopSettings::default(),
            guard: GuardSettings::default(),
            advanced: AdvancedSettings::default(),
        }
    }
}

impl Settings {
    /// Clamp every out-of-range value back into the documented range.
    ///
    /// Returns one English note per corrected field (empty when the input was valid).
    pub fn validate(&mut self) -> Vec<String> {
        let mut notes = Vec::new();

        clamp(&mut self.ui.max_panels, 1, 5, "ui.max_panels", &mut notes);
        clamp(&mut self.ui.panel_width, 400, 1200, "ui.panel_width", &mut notes);
        clamp(
            &mut self.ui.panel_height,
            540,
            2000,
            "ui.panel_height",
            &mut notes,
        );

        clamp(
            &mut self.theme.glass_opacity,
            0,
            100,
            "theme.glass_opacity",
            &mut notes,
        );

        clamp(
            &mut self.dock.snap_threshold,
            8,
            64,
            "dock.snap_threshold",
            &mut notes,
        );
        clamp(
            &mut self.dock.undock_threshold,
            24,
            128,
            "dock.undock_threshold",
            &mut notes,
        );
        clamp(
            &mut self.dock.pick_countdown_s,
            1,
            10,
            "dock.pick_countdown_s",
            &mut notes,
        );

        clamp(&mut self.agent.max_steps, 10, 200, "agent.max_steps", &mut notes);
        clamp(
            &mut self.guard.hang_seconds,
            30,
            600,
            "guard.hang_seconds",
            &mut notes,
        );
        clamp(
            &mut self.guard.memory_soft_mb,
            300,
            32_000,
            "guard.memory_soft_mb",
            &mut notes,
        );
        clamp(
            &mut self.guard.memory_hard_mb,
            500,
            64_000,
            "guard.memory_hard_mb",
            &mut notes,
        );
        if self.guard.memory_hard_mb <= self.guard.memory_soft_mb {
            self.guard.memory_hard_mb = (self.guard.memory_soft_mb * 2).min(64_000);
            notes.push(format!(
                "guard.memory_hard_mb must be above guard.memory_soft_mb; set to {}",
                self.guard.memory_hard_mb
            ));
        }
        clamp(
            &mut self.guard.backup_keep,
            0,
            60,
            "guard.backup_keep",
            &mut notes,
        );
        clamp(
            &mut self.agent.background_concurrency,
            1,
            8,
            "agent.background_concurrency",
            &mut notes,
        );
        clamp(
            &mut self.agent.batch_max_minutes,
            0,
            1440,
            "agent.batch_max_minutes",
            &mut notes,
        );
        clamp(
            &mut self.agent.batch_max_steps,
            0,
            10_000,
            "agent.batch_max_steps",
            &mut notes,
        );
        clamp(
            &mut self.agent.batch_max_tokens_k,
            0,
            100_000,
            "agent.batch_max_tokens_k",
            &mut notes,
        );
        clamp(
            &mut self.agent.context_budget_kb,
            64,
            1024,
            "agent.context_budget_kb",
            &mut notes,
        );
        clamp(
            &mut self.agent.doc_read_limit,
            5_000,
            200_000,
            "agent.doc_read_limit",
            &mut notes,
        );

        clamp(&mut self.typing.cps, 10, 200, "typing.cps", &mut notes);
        clamp(&mut self.typing.jitter, 0, 100, "typing.jitter", &mut notes);
        clamp(
            &mut self.typing.instant_threshold,
            500,
            20_000,
            "typing.instant_threshold",
            &mut notes,
        );

        clamp(
            &mut self.office.excel_snapshot_limit,
            1_000,
            1_000_000,
            "office.excel_snapshot_limit",
            &mut notes,
        );
        clamp(
            &mut self.office.com_timeout_s,
            5,
            120,
            "office.com_timeout_s",
            &mut notes,
        );

        clamp(&mut self.kb.max_file_mb, 1, 2_048, "kb.max_file_mb", &mut notes);
        clamp(&mut self.kb.max_page_mb, 1, 200, "kb.max_page_mb", &mut notes);
        clamp(&mut self.kb.chunk_chars, 200, 4_000, "kb.chunk_chars", &mut notes);

        for profile in &mut self.llm.profiles {
            clamp(
                &mut profile.temperature,
                0.0,
                2.0,
                &format!("llm.profiles[{}].temperature", profile.id),
                &mut notes,
            );
            clamp(
                &mut profile.timeout_s,
                5,
                600,
                &format!("llm.profiles[{}].timeout_s", profile.id),
                &mut notes,
            );
        }

        notes
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_may_use_another_profiles_key() {
        let mut p = LlmProfile::default();
        assert_eq!(p.key_id(), "local-qwen");
        p.id = "local-qwen-wifi".into();
        p.key_from = " local-qwen ".into();
        assert_eq!(p.key_id(), "local-qwen");
        // Older files without the field read as "its own key".
        let old: LlmProfile = serde_json::from_str(r#"{"id": "x"}"#).expect("profile");
        assert_eq!(old.key_id(), "x");
    }

    #[test]
    fn default_general_group_matches_doc() {
        let s = Settings::default();
        assert!(s.general.autostart);
        assert!(s.general.start_hidden);
        assert_eq!(s.general.language, LANGUAGE_SYSTEM);
        assert_eq!(s.general.notifications, Notifications::ApprovalsAndErrors);
    }

    #[test]
    fn default_ui_group_matches_doc() {
        let s = Settings::default();
        assert_eq!(s.ui.close_button_action, CloseButtonAction::Hide);
        assert_eq!(s.ui.max_panels, 3);
        assert!(!s.ui.floating_topmost);
        assert_eq!(s.ui.font_scale, FontScale::P100);
        assert_eq!(s.ui.density, Density::Comfortable);
        assert_eq!(s.ui.reduce_motion, ReduceMotion::System);
    }

    #[test]
    fn default_theme_group_matches_doc() {
        let s = Settings::default();
        assert_eq!(s.theme.id, "glass-dark");
        assert!(!s.theme.follow_system);
        assert_eq!(s.theme.backdrop, Backdrop::Auto);
        assert_eq!(s.theme.glass_opacity, 30);
        assert!(!s.theme.glass_opacity_follow_theme);
        assert_eq!(s.theme.accent, "amber");
    }

    #[test]
    fn default_dock_group_matches_doc() {
        let s = Settings::default();
        assert_eq!(s.dock.snap_threshold, 24);
        assert_eq!(s.dock.undock_threshold, 48);
        assert_eq!(s.dock.default_side, DockSideSetting::Right);
        assert_eq!(s.dock.maximized_behavior, MaximizedBehavior::Squeeze);
        assert_eq!(s.dock.auto_attach, AutoAttach::Off);
        assert!(s.dock.hide_in_fullscreen);
        assert_eq!(s.dock.pick_countdown_s, 3);
        assert!(s.dock.custom_apps.is_empty());
    }

    #[test]
    fn default_agent_group_matches_doc() {
        let s = Settings::default();
        assert_eq!(s.agent.approval_policy, ApprovalPolicy::DangerousOnly);
        assert_eq!(s.agent.plan_mode, PlanMode::Auto);
        assert_eq!(s.agent.max_steps, 60);
        assert_eq!(s.agent.context_budget_kb, 256);
        assert_eq!(s.agent.doc_read_limit, 50_000);
        assert_eq!(s.agent.skill_mode, SkillMode::Auto);
        assert_eq!(s.agent.language, AgentLanguage::FollowUser);
        assert!(s.agent.system_prompt_extra.is_empty());
        assert!(!s.mcp.server_enabled);
        assert!(s.mcp.client_servers.is_empty());
    }

    #[test]
    fn default_llm_preset_matches_doc() {
        let s = Settings::default();
        assert_eq!(s.llm.profiles.len(), 1);
        let p = &s.llm.profiles[0];
        assert_eq!(p.id, "local-qwen");
        assert_eq!(p.name, "本地 · qwen38-flash-next");
        assert_eq!(p.provider, ProviderKind::OpenAiCompatible);
        assert_eq!(p.base_url, "http://2.2.2.2:8000/v1");
        assert_eq!(p.model, "qwen38-flash-next");
        assert_eq!(p.context_tokens, 262_144);
        assert_eq!(p.preset, "vllm");
        assert_eq!(p.thinking, ThinkingSetting::Off);
        assert_eq!(p.max_output_tokens, 8_192);
        assert!((p.temperature - 0.3).abs() < f32::EPSILON);
        assert!(p.supports_tools);
        assert!(!p.supports_vision);
        assert_eq!(p.timeout_s, 120);
        assert_eq!(s.llm.default_profile, "local-qwen");
        assert_eq!(s.llm.timeout_s, 120);
        assert_eq!(s.llm.retry, 2);
        assert_eq!(s.llm.proxy, None);
    }

    #[test]
    fn default_typing_office_composer_match_doc() {
        let s = Settings::default();
        assert_eq!(s.typing.mode, TypingMode::Typed);
        assert_eq!(s.typing.cps, 40);
        assert_eq!(s.typing.jitter, 30);
        assert_eq!(s.typing.chunk, TypingChunk::Word);
        assert_eq!(s.typing.instant_threshold, 3_000);
        assert_eq!(s.office.preferred_suite, PreferredSuite::Auto);
        assert_eq!(s.office.excel_snapshot_limit, 200_000);
        assert_eq!(s.office.save_policy, SavePolicy::PromptAfterTask);
        assert_eq!(s.office.com_timeout_s, 15);
        assert_eq!(s.composer.send_key, SendKey::Enter);
    }

    #[test]
    fn default_shortcuts_privacy_security_update_match_doc() {
        let s = Settings::default();
        assert_eq!(s.shortcuts.toggle_panel, "Ctrl+Shift+O");
        assert_eq!(s.shortcuts.dock_current_window, "Ctrl+Shift+D");
        assert_eq!(s.shortcuts.new_panel, "Ctrl+Shift+N");
        assert_eq!(s.shortcuts.ocr_capture, "Ctrl+Alt+Shift+X");
        assert_eq!(s.shortcuts.stop_task, "Ctrl+Alt+.");
        assert_eq!(s.shortcuts.undo_last, "Ctrl+Alt+Z");
        assert_eq!(s.shortcuts.open_settings, "Ctrl+,");
        assert_eq!(s.shortcuts.global_search, "Ctrl+Shift+F");
        assert!(!s.privacy.telemetry);
        assert_eq!(s.privacy.crash_reports, CrashReports::Ask);
        assert!(s.privacy.redact_logs);
        assert_eq!(
            s.security.allowed_dirs,
            vec![
                "%USERPROFILE%\\Documents".to_string(),
                "%USERPROFILE%\\Desktop".to_string(),
                "%USERPROFILE%\\Downloads".to_string()
            ]
        );
        assert!(s.security.network_allowlist.is_empty());
        assert_eq!(s.update.channel, UpdateChannel::Stable);
        assert!(s.update.auto_check);
        assert_eq!(s.data.history_retention_days, Some(90));
        assert_eq!(s.data.snapshot_retention_days, 7);
        assert_eq!(s.schema_version, 1);
    }

    #[test]
    fn json_roundtrip_equals_default() {
        let s = Settings::default();
        let text = serde_json::to_string(&s).expect("serialize");
        let back: Settings = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(s, back);
    }

    #[test]
    fn missing_fields_deserialize_to_defaults() {
        let json = r#"{ "schema_version": 1, "theme": { "id": "solid-dark" }, "typing": { "cps": 80 } }"#;
        let s: Settings = serde_json::from_str(json).expect("deserialize partial");
        assert_eq!(s.theme.id, "solid-dark");
        assert_eq!(s.theme.accent, "amber");
        assert_eq!(s.typing.cps, 80);
        assert_eq!(s.typing.mode, TypingMode::Typed);
        assert_eq!(s.dock, DockSettings::default());
        assert_eq!(s.llm, LlmSettings::default());
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let json = r#"{ "schema_version": 1, "future_group": { "x": 1 }, "theme": { "id": "glass-dark", "not_a_key": true } }"#;
        let s: Settings = serde_json::from_str(json).expect("unknown fields tolerated");
        assert_eq!(s.theme.id, "glass-dark");
        assert_eq!(s.ui, UiSettings::default());
    }

    #[test]
    fn validate_clamps_out_of_range_values() {
        let mut s = Settings::default();
        s.dock.snap_threshold = 100;
        s.typing.cps = 500;
        s.theme.glass_opacity = 250;
        s.ui.max_panels = 0;
        s.agent.max_steps = 5;
        let notes = s.validate();
        assert_eq!(notes.len(), 5, "notes: {notes:?}");
        assert_eq!(s.dock.snap_threshold, 64);
        assert_eq!(s.typing.cps, 200);
        assert_eq!(s.theme.glass_opacity, 100);
        assert_eq!(s.ui.max_panels, 1);
        assert_eq!(s.agent.max_steps, 10);
        assert!(notes.iter().all(|n| n.contains("clamped")));
    }

    #[test]
    fn validate_keeps_valid_values_and_returns_no_notes() {
        let mut s = Settings::default();
        let notes = s.validate();
        assert!(notes.is_empty(), "unexpected corrections: {notes:?}");
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn validate_clamps_llm_profile_fields() {
        let mut s = Settings::default();
        s.llm.profiles[0].temperature = 9.0;
        s.llm.profiles[0].timeout_s = 1;
        let notes = s.validate();
        assert_eq!(notes.len(), 2, "notes: {notes:?}");
        assert!((s.llm.profiles[0].temperature - 2.0).abs() < f32::EPSILON);
        assert_eq!(s.llm.profiles[0].timeout_s, 5);
    }

    #[test]
    fn enum_serde_uses_snake_case() {
        let json = serde_json::to_string(&Backdrop::Acrylic).expect("serialize");
        assert_eq!(json, "\"acrylic\"");
        let p: ApprovalPolicy = serde_json::from_str("\"dangerous_only\"").expect("deserialize");
        assert_eq!(p, ApprovalPolicy::DangerousOnly);
        let n: Notifications = serde_json::from_str("\"approvals_and_errors\"").expect("deserialize");
        assert_eq!(n, Notifications::ApprovalsAndErrors);
    }

    #[test]
    fn approval_policy_has_three_modes_and_reads_the_old_full_auto() {
        let p: ApprovalPolicy = serde_json::from_str("\"full_auto\"").expect("deserialize");
        assert_eq!(
            p,
            ApprovalPolicy::DangerousOnly,
            "full_auto reads as smart approval"
        );
        for p in ApprovalPolicy::ALL {
            let json = serde_json::to_string(&p).expect("serialize");
            assert_eq!(json, format!("\"{}\"", p.key()));
            assert_eq!(ApprovalPolicy::from_key(p.key()), Some(p));
        }
        assert_eq!(
            ApprovalPolicy::from_key("full_auto"),
            Some(ApprovalPolicy::DangerousOnly)
        );
        assert_eq!(ApprovalPolicy::from_key("nope"), None);
    }

    #[test]
    fn json_schema_can_be_generated() {
        // A schema must exist for the settings page and third-party validation.
        let schema = schemars::schema_for!(Settings);
        let text = serde_json::to_string(&schema).expect("schema serializes");
        assert!(text.contains("glass_opacity"));
    }
}
