//! Command / event bus contract (§4.6).
//!
//! `Command` flows UI → services (mpsc); `Event` flows services → UI (broadcast).
//! Both are serde-serializable so tests can record/replay them and MCP can forward them.

use serde::{Deserialize, Serialize};

use crate::{DocKind, OaError, SessionId, StepId, TaskId, WindowId, WindowRef};

/// Which side of the target window a panel docks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockSide {
    Left,
    Right,
}

/// How the agent writes text into documents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteModeChoice {
    /// Human-like typing (§9).
    Typed,
    /// Direct write.
    Instant,
}

/// Decision on an approval request (§10.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    AllowForSession,
    Deny,
}

/// Attachment sent with a user message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Attachment {
    File { path: std::path::PathBuf },
    Image { png: Vec<u8> },
    Selection { window: WindowId },
}

/// UI → services.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    RunTask {
        session: SessionId,
        text: String,
        attachments: Vec<Attachment>,
        write_mode: WriteModeChoice,
        model_profile: Option<String>,
    },
    StopTask {
        task: TaskId,
    },
    PauseTask {
        task: TaskId,
    },
    ResumeTask {
        task: TaskId,
    },
    Approve {
        request_id: u64,
        decision: ApprovalDecision,
    },
    UndoStep {
        step: StepId,
    },
    UndoTask {
        task: TaskId,
    },
    DockTo {
        panel: WindowId,
        target: WindowId,
        side: Option<DockSide>,
    },
    DockToForeground {
        panel: WindowId,
    },
    Undock {
        panel: WindowId,
    },
    SwapDockSide {
        panel: WindowId,
    },
    RefreshContext {
        session: SessionId,
    },
    NewDocument {
        kind: DocKind,
        template: Option<std::path::PathBuf>,
    },
    NewSession,
    OpenSession {
        session: SessionId,
    },
    SetTheme {
        id: String,
    },
    SetGlassOpacity {
        percent: u8,
    },
    SetLanguage {
        locale: String,
    },
    InstallThemePack {
        path: std::path::PathBuf,
    },
    InstallLanguagePack {
        path: std::path::PathBuf,
    },
    SaveSettings,
    Quit,
}

/// Status of a tool step shown on a step card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Running,
    Paused,
    Done,
    Failed,
    Undone,
}

/// Dock state shown in the dock bar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DockState {
    Floating,
    Picking { secs_left: u32 },
    Docked { target: WindowRef, side: DockSide },
    TargetHidden { target: WindowRef },
    Lost { reason: String },
}

/// Services → UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    DockChanged {
        panel: WindowId,
        state: DockState,
    },
    DocumentAttached {
        session: SessionId,
        title: String,
        path: Option<String>,
        app: crate::AppKind,
        summary_chars: usize,
    },
    DocumentDetached {
        session: SessionId,
    },
    TaskStarted {
        session: SessionId,
        task: TaskId,
    },
    AssistantDelta {
        task: TaskId,
        text: String,
    },
    ReasoningDelta {
        task: TaskId,
        text: String,
    },
    /// The model's answer broke off and is being written again: drop what was shown of it.
    AnswerRestarted {
        task: TaskId,
    },
    ToolStarted {
        task: TaskId,
        step: StepId,
        tool: String,
        title: String,
    },
    ToolProgress {
        step: StepId,
        done: u32,
        total: u32,
        note: String,
    },
    StepFinished {
        step: StepId,
        status: StepStatus,
        summary: String,
        undoable: bool,
    },
    ApprovalRequested {
        request_id: u64,
        task: TaskId,
        title: String,
        detail: String,
        risk: String,
    },
    PlanProposed {
        task: TaskId,
        steps: Vec<String>,
    },
    TaskFinished {
        task: TaskId,
        ok: bool,
    },
    TypingPaused {
        task: TaskId,
        reason: String,
    },
    ModelStatus {
        profile: String,
        ok: bool,
        latency_ms: Option<u32>,
    },
    ThemeChanged {
        id: String,
    },
    LanguageChanged {
        locale: String,
    },
    Notice {
        text: String,
    },
    Error {
        error: OaError,
    },
}
