//! Agent core (§10): tool contract, approval policy, the task loop.
//!
//! The loop lives in [`engine`]; this file fixes the contracts every tool and
//! the UI rely on.

use std::sync::Arc;

use oa_core::{SessionId, StepId, TaskId};
use serde::{Deserialize, Serialize};

pub mod args;
mod coerce;
pub mod context;
pub mod contract;
pub mod engine;
pub mod focus;
pub mod goal_tool;
pub mod guard;
pub mod hold;
pub mod interrupt;
mod oplog;
mod pa_bridge;
pub mod pinned;
pub mod policy;
pub mod registry;
pub mod script;

/// Risk class of a tool invocation (§10.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    Read,
    EditDoc,
    SaveFile,
    FileSystem,
    Network,
    External,
    Destructive,
}

/// Bit set of applications a tool applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct AppMask(pub u8);

impl AppMask {
    pub const NONE: AppMask = AppMask(0);
    pub const WORD: AppMask = AppMask(1);
    pub const EXCEL: AppMask = AppMask(2);
    pub const PPT: AppMask = AppMask(4);
    pub const OTHER: AppMask = AppMask(8);
    /// Always offered (context, ask_user, files...).
    pub const ALWAYS: AppMask = AppMask(0xFF);
    /// Union.
    pub const fn or(self, other: AppMask) -> AppMask {
        AppMask(self.0 | other.0)
    }
    /// True when any bit overlaps.
    pub const fn intersects(self, other: AppMask) -> bool {
        self.0 & other.0 != 0
    }
}

/// What a tool returns to the loop.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// Text/JSON returned to the model (the loop caps it at the context budget).
    pub content: String,
    /// One-line human summary for the step card ("Replaced paragraph 3 (120 chars)").
    pub summary: String,
    /// Undo handle for mutating tools.
    pub undo: Option<oa_office::UndoToken>,
    /// Excel snapshot bytes to persist with the step (zstd compression is the store's job).
    pub snapshot: Option<Vec<u8>>,
}

/// Tool failure. `Retryable` errors are reported back to the model to fix its arguments.
#[derive(Clone, Debug, thiserror::Error, Serialize, Deserialize)]
pub enum ToolError {
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    #[error("{0}")]
    Retryable(String),
    #[error("{0}")]
    Fatal(String),
    #[error("denied by user")]
    Denied,
    #[error("cancelled")]
    Cancelled,
}

/// A document the agent is working on.
#[derive(Clone, Debug, PartialEq)]
pub struct AttachedDoc {
    pub session: oa_office::DocSession,
    pub app: oa_core::AppKind,
    pub kind: oa_core::DocKind,
    /// "Word · 季度报告.docx", for prompts and step cards.
    pub label: String,
    /// Top-level window, when known (used to dock the panel to a document the agent created).
    pub window: Option<oa_core::WindowRef>,
}

/// The task's current document. Shared and mutable because `document.create` switches the task
/// to the new document half-way through, and every later tool call must see the switch.
#[derive(Clone, Debug, Default)]
pub struct DocSlot(Arc<std::sync::Mutex<Option<AttachedDoc>>>);

impl DocSlot {
    pub fn new(doc: Option<AttachedDoc>) -> Self {
        Self(Arc::new(std::sync::Mutex::new(doc)))
    }
    pub fn get(&self) -> Option<AttachedDoc> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
    pub fn set(&self, doc: Option<AttachedDoc>) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = doc;
    }
}

/// Where the agent works (design §11). The same tools run in both modes; the mode decides the
/// back end behind them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkMode {
    /// In the window in front of the user: the visible document, docked panel, the user watching
    /// (and possibly editing at the same time).
    #[default]
    Foreground,
    /// Out of sight: hidden application instances or plain file writers produce files in an output
    /// folder; nothing on the user's desktop is touched.
    Background,
}

/// Everything a tool may use while running.
#[derive(Clone)]
pub struct ToolContext {
    /// Foreground or background (§11); `office` is the driver of that mode.
    pub mode: WorkMode,
    /// Background mode: folder new files are written to. `None` in the foreground (new documents
    /// then go to the Desktop).
    pub output_dir: Option<Arc<std::path::PathBuf>>,
    pub session: SessionId,
    pub task: TaskId,
    pub step: StepId,
    /// The attached document, if any (shared across the steps of one task).
    pub doc: DocSlot,
    pub office: Option<Arc<dyn oa_office::OfficeDriver>>,
    pub write_mode: oa_office::WriteMode,
    pub control: oa_office::RunControl,
    /// Progress for the step card.
    pub progress: oa_office::ProgressSink,
    /// Directories file tools may touch (§6.11.9).
    pub allowed_dirs: Arc<Vec<std::path::PathBuf>>,
    /// Services that are not Office-specific (OCR, clipboard, screen capture...).
    pub services: Arc<dyn HostServices>,
}

/// A plain editor window in front of the user (Notepad, WordPad…) whose text tools change live,
/// where the user sees it and can keep editing too. Offsets count characters of [`TextWindow::text`]
/// (`\n` line breaks).
pub trait TextWindow: Send {
    /// The window, for undo.
    fn window_id(&self) -> u64;
    /// Its title ("notes.md - Notepad").
    fn title(&self) -> String;
    /// The whole text, with `\n` line breaks.
    fn text(&self) -> Result<String, String>;
    /// The user's selection (start, end), when the editor can tell.
    fn selection(&self) -> Option<(usize, usize)>;
    fn select(&self, start: usize, end: usize) -> Result<(), String>;
    /// Replace the selection with `text`: one step of the editor's own undo.
    fn replace_selection(&self, text: &str) -> Result<(), String>;
    fn scroll_to_caret(&self);
}

/// Non-Office host capabilities tools can call (implemented by the app).
pub trait HostServices: Send + Sync {
    /// The plain editor the panel is docked to (Notepad, WordPad…), if any.
    fn text_window(&self) -> Option<Box<dyn TextWindow>> {
        None
    }
    /// OCR of a PNG image; returns plain text with line breaks.
    fn ocr_png(&self, png: &[u8]) -> Result<String, String>;
    /// Clipboard text, if any.
    fn clipboard_text(&self) -> Option<String>;
    /// Asks the user a clarification question; returns their answer (blocks the task until answered).
    fn ask_user(&self, task: TaskId, question: &str, options: &[String]) -> Result<String, String>;
    /// Docks the panel beside `window` (a document the agent just created) and starts following it.
    fn dock_to(&self, window: &oa_core::WindowRef) -> Result<(), String>;
    /// Open `path` in front of the user in its own program (Notepad, WordPad, Paint, the PDF
    /// reader…) and dock the panel beside the window that appears. Returns once it was started.
    fn show_file(&self, path: &std::path::Path) -> Result<(), String> {
        Err(format!("{} cannot be shown here", path.display()))
    }
    /// Paste a picture (opaque RGBA, `width`×`height`) onto the canvas of the drawing program the
    /// panel is docked to (Paint), as a selection at the top left the user can move. Returns that
    /// window's title.
    fn paste_picture(&self, rgba: &[u8], width: u32, height: u32) -> Result<String, String> {
        let _ = (rgba, width, height);
        Err("the panel is not docked to Paint".into())
    }
    /// Move a file to the Recycle Bin (never a permanent delete).
    fn recycle(&self, path: &std::path::Path) -> Result<(), String> {
        Err(format!(
            "the Recycle Bin is not available here; {} was not deleted",
            path.display()
        ))
    }
    /// The goal of the conversation the work is done for (batch jobs give it to their sub-agents).
    fn conversation_goal(&self) -> Option<String> {
        None
    }
}

/// A callable tool (§10.4).
pub trait Tool: Send + Sync {
    /// Namespaced name, e.g. `word.write_text`.
    fn name(&self) -> &'static str;
    /// English description for the model (with a short example).
    fn description(&self) -> &'static str;
    /// JSON Schema of the arguments (generated with schemars from the args type).
    fn schema(&self) -> serde_json::Value;
    fn apps(&self) -> AppMask;
    /// Risk of this particular call (e.g. save-as-new vs overwrite).
    fn risk(&self, args: &serde_json::Value) -> Risk;
    /// Short title for the step card, e.g. "在 Word 中改写第 3 段" (localized by the tool).
    fn title(&self, args: &serde_json::Value) -> String;
    /// Executes the tool. Runs on the tokio runtime; must not block for long (Office calls are awaited via the driver).
    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>>;
    /// Whether the output carries text from outside the user's control (web pages, other
    /// programs' windows, search results, MCP servers, knowledge-base files). The engine then
    /// hands it to the model inside an `<untrusted>` envelope, as data and never instructions.
    fn untrusted(&self) -> bool {
        false
    }
    /// Whether the output carries such text, whoever puts it in the envelope. A wrapper that
    /// envelopes its inner tool's output itself (the user's tool rules) reports `untrusted()`
    /// false, so the engine does not wrap twice, and forwards this instead: `script.run` reads it
    /// to know that a script has read untrusted content and that its own output goes into the
    /// envelope from then on (TC-12).
    fn carries_untrusted(&self) -> bool {
        self.untrusted()
    }
    /// A narrower scope for "allow for this conversation" than the conversation itself, when an
    /// approval should cover one target only (a window, a host). `None`: the whole conversation.
    fn approval_scope(&self, _args: &serde_json::Value) -> Option<String> {
        None
    }
    /// Check the arguments before anything else happens to the call (§10.5, D10): the engine
    /// calls this after repairing the arguments and before judging the risk, so a malformed call
    /// is answered with the error and never raises an approval card. Most tools parse their
    /// arguments type here ([`args::check_as`]); the default accepts everything.
    fn check(&self, _args: &serde_json::Value) -> Result<(), ToolError> {
        Ok(())
    }
    /// The schema the model is shown while the panel is docked to `app` (`None`: not docked to a
    /// document program, or in the background). A tool whose vocabulary differs per program (the
    /// document tools) shows only what that program supports; the default is [`Tool::schema`].
    /// Arguments are still checked against the full [`Tool::schema`].
    fn schema_for(&self, _app: Option<oa_core::AppKind>) -> serde_json::Value {
        self.schema()
    }
    /// Ask the user before every such call, whatever the approval policy (except full access)
    /// and whatever was allowed for the conversation before: for calls that cannot be judged as
    /// a class, such as a raw object-model call (`office.invoke`).
    fn always_confirm(&self, _args: &serde_json::Value) -> bool {
        false
    }
    /// Files or folders this call only looks at (`file.read`, `file.list`…). Looking at one
    /// outside the agent's own folder that the conversation never mentioned asks the user first
    /// ([`focus::unasked`]): the agent does not browse the user's folders on its own.
    fn looks_at(&self, _args: &serde_json::Value) -> Vec<String> {
        Vec::new()
    }
}

/// Events the engine emits; the app maps them onto `oa_core::bus::Event`.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentEvent {
    Text(String),
    Reasoning(String),
    /// The answer being streamed broke off and was requested again from the start: the text and
    /// reasoning shown of it so far are to be dropped.
    AnswerRestarted,
    ToolStarted {
        step: StepId,
        tool: String,
        title: String,
        risk: Risk,
    },
    ToolFinished {
        step: StepId,
        ok: bool,
        summary: String,
        undo: Option<oa_office::UndoToken>,
    },
    ApprovalNeeded {
        request_id: u64,
        step: StepId,
        title: String,
        detail: String,
        risk: Risk,
    },
    Plan(Vec<String>),
    Finished {
        ok: bool,
        text: String,
        reason: FinishReason,
    },
    Usage {
        prompt_tokens: u32,
        completion_tokens: u32,
        ttft_ms: Option<u64>,
    },
    /// The conversation's goal or its abandoned approaches changed (save it, show it).
    PinnedChanged(pinned::PinnedState),
    /// Older messages were replaced by a summary.
    Compacted {
        summary: String,
        /// Written by the model (false: the mechanical digest).
        model_written: bool,
    },
}

/// Why a task ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Answered,
    StepLimit,
    Cancelled,
    GuardTripped,
    Error,
}
