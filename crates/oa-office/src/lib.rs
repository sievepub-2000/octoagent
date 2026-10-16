//! Office driver contract (§8.2).
//!
//! COM objects must never leave their STA thread, so drivers are message based:
//! callers `submit` an [`OfficeRequest`] and await the reply. The Windows COM
//! driver (`oa-office-com`) and a future macOS Apple Events driver implement
//! [`OfficeDriver`]; tools in `oa-tools` only speak these types.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use oa_core::{AppKind, DocKind, WindowRef};
use serde::{Deserialize, Serialize};

pub mod catalog;
pub mod edit;
pub mod excelkit;
pub mod format_caps;
pub mod kernel_plugin;
pub mod ladder;
pub mod pace;
pub mod plugin;
pub mod pptkit;
pub mod pubkit;
pub mod read;
pub mod strict;
pub mod textspan;
pub mod values;
pub mod vocab;
pub mod wordkit;

pub use edit::{
    BreakKind, CalculatedField, CellFormat, EdgeBorder, EditOp, InsertAt, LabelSpec, NumberLevel,
    ParagraphFormat, PivotGroup, PivotValue, PivotValueSpec, SeriesSpec, ShapeRef, SortKey, Target,
    TextFormat, TrendlineSpec,
};
pub use format_caps::FormatCaps;
pub use ladder::{SizeName, SizeSpec};
pub use plugin::{OfficeAppPlugin, PluginStatus, not_yet, plugin_for, plugins};
pub use pptkit::{
    CellFill, DiagramEdge, DiagramNode, GlowSpec, Gradient, GradientStop, MorphChange, ShadowSpec,
    ShapeStyle, SmartArtItem, TextFrameSpec, ThemeColors,
};
pub use read::{RangeValues, ReadQuery, ReadResult};
pub use textspan::{CharSpan, FindSpan, TextSpan};
pub use values::{
    Alignment, BorderWeight, Caps, Color, Emphasis, Highlight, LineRule, Orientation, Position, Underline,
    UnderlineStyle,
};
pub use vocab::{
    AfterEffect, Aggregate, AlertStyle, AlignTo, AnimBy, AnimClass, AnimDirection, AnimEffect, AnimKind,
    AnimTrigger, ArrangeAction, ArrowHead, AutoFit, AxisGroup, Bevel, BorderEdge, BorderLine,
    CaptionPosition, ChartType, CompareOp, ConditionKind, ConnectorKind, DashStyle, FilterKind, Flip,
    FlowDirection, GradientKind, GroupBy, HeaderFooterKind, IconSet, LabelPosition, LegendPosition,
    MarkerStyle, Material, MergeMode, MorphMode, NumberingPreset, Numerals, PageNumberStyle, PlotBy, RefShow,
    SectionStart, ShowAs, StatMeasure, StyleKind, TabLeader, TextOrientation, TransitionEffect,
    TrendlineKind, ValidationKind, VerticalAlign,
};

/// Paths the [`lenient_enum!`] macro expands to, so crates using it need no direct dependency
/// on these.
#[doc(hidden)]
pub use schemars as __schemars;
#[doc(hidden)]
pub use serde as __serde;
#[doc(hidden)]
pub use serde_json as __serde_json;

/// Opaque handle of an attached document (index into the driver's session table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DocSession(pub u64);

/// Undo handle returned for every mutating step (§10.8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UndoToken {
    /// Word `UndoRecord` / PowerPoint `StartNewUndoEntry` group: undo `count` entries.
    UndoGroup {
        session: DocSession,
        label: String,
        count: u32,
    },
    /// Excel snapshot stored by the caller (oa-store) under this id.
    Snapshot {
        session: DocSession,
        snapshot_id: String,
    },
    /// A file changed outside Office (text, Markdown, image): `backup` is the copy taken before
    /// the change; `None` when the step created the file (undo then removes it).
    FileBackup { path: String, backup: Option<String> },
    /// Text changed live in a plain editor window (Notepad, WordPad): undo puts `before` back if
    /// the text is still `after` (the user's own Ctrl+Z in the editor works step by step too).
    EditorText {
        window: u64,
        before: String,
        after: String,
    },
    /// Nothing to undo (read-only step).
    None,
}

/// Facts about an attached document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DocInfo {
    pub app: AppKind,
    pub kind: DocKind,
    pub app_version: String,
    pub name: String,
    pub path: Option<String>,
    pub saved: bool,
    pub read_only: bool,
    pub protected_view: bool,
    /// Word: pages; Excel: sheets; PowerPoint: slides.
    pub units: u32,
    /// Word: characters; Excel: used cells of the active sheet; PowerPoint: shapes.
    pub size_hint: u64,
}

/// Human-like typing parameters (§9.3), produced from settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TypingProfile {
    pub cps: u32,
    pub jitter: f32,
    pub chunk: TypingChunk,
    pub instant_threshold: usize,
    pub pause_on_user_input: bool,
    pub show_status: bool,
}

/// Output granularity of typed text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TypingChunk {
    Char,
    Word,
    Sentence,
}

/// How an `Apply` request writes text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WriteMode {
    Typed(TypingProfile),
    Instant,
}

/// Pause / cancel switch shared between the agent and the STA worker while typing.
#[derive(Clone, Debug, Default)]
pub struct RunControl(Arc<AtomicU8>);

impl RunControl {
    const RUN: u8 = 0;
    const PAUSE: u8 = 1;
    const CANCEL: u8 = 2;
    /// New control in the running state.
    pub fn new() -> Self {
        Self(Arc::new(AtomicU8::new(Self::RUN)))
    }
    pub fn pause(&self) {
        let _ = self
            .0
            .compare_exchange(Self::RUN, Self::PAUSE, Ordering::SeqCst, Ordering::SeqCst);
    }
    pub fn resume(&self) {
        let _ = self
            .0
            .compare_exchange(Self::PAUSE, Self::RUN, Ordering::SeqCst, Ordering::SeqCst);
    }
    pub fn cancel(&self) {
        self.0.store(Self::CANCEL, Ordering::SeqCst);
    }
    pub fn is_paused(&self) -> bool {
        self.0.load(Ordering::SeqCst) == Self::PAUSE
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst) == Self::CANCEL
    }
}

/// Progress callback for long operations (typed writing, bulk writes). Called on the STA thread.
pub type ProgressSink = Arc<dyn Fn(Progress) + Send + Sync>;

/// Progress report of an `Apply`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Progress {
    Typing { done_chars: u32, total_chars: u32 },
    Op { index: u32, total: u32, note: String },
    PausedByUser,
}

/// Result of an `Apply`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditReport {
    pub undo: UndoToken,
    /// Short English description of what changed (fed back to the model).
    pub summary: String,
    pub chars_written: u64,
    pub cancelled: bool,
    /// Human-readable location of each change ("paragraph 3", "Sheet1!A1:C3", "slide 2"), for
    /// the step card and its "定位" button; not object-model paths.
    pub affected: Vec<String>,
    /// Excel only: pre-change snapshot payload the caller must persist to make undo possible.
    pub snapshot: Option<Vec<u8>>,
    /// What the batch created, changed, deleted, moved or saved, each with a reference the write
    /// operations accept (D7). Empty until a driver fills it.
    #[serde(default)]
    pub changes: Vec<Change>,
    /// Things the model should know although the batch succeeded (a deprecated way of writing an
    /// argument, a value that was taken as the nearest valid one).
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// What a driver appends to [`EditReport::summary`] when part of the batch cannot be undone
/// (Excel: a deleted sheet). The step card looks for exactly these words and says so in the
/// user's language, so both sides use this constant.
pub const NOT_FULLY_UNDONE: &str = "(cannot be fully undone)";

/// What happened to an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeAction {
    Created,
    Modified,
    Deleted,
    Moved,
    Saved,
}

/// One change of a batch, reported back so a later call can address the object directly.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub action: ChangeAction,
    /// A reference in the form the write operations accept, e.g. `{"slide":3,"shape":"Rectangle 5"}`,
    /// `{"sheet":"Sheet1","chart":"Chart 2"}`, `{"paragraphs":[4,6]}`.
    #[serde(rename = "ref")]
    pub reference: serde_json::Value,
    /// A short English note ("2 slides", "levels 1-3").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Generic object-model call (§8.4 `office.invoke`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct OmCall {
    /// Dotted path from the document, e.g. `Paragraphs(3).Range` or `ActiveSheet.Range("A1:B2")`.
    pub path: String,
    /// Member to get/put/call on the object at `path`.
    pub member: String,
    pub kind: OmCallKind,
    #[serde(default)]
    pub args: Vec<serde_json::Value>,
}

/// Access kind of an `OmCall`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OmCallKind {
    Get,
    Put,
    Call,
}

/// Documentation of an object-model type obtained by type-library reflection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OmTypeDoc {
    pub type_name: String,
    pub members: Vec<OmMemberDoc>,
    /// `Application.Version` of the Office that answered ("16.0"); keys the on-disk cache.
    #[serde(default)]
    pub version: String,
}

/// One member of an object-model type.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OmMemberDoc {
    pub name: String,
    pub kind: String,
    pub params: Vec<String>,
    pub returns: String,
    pub doc: String,
}

/// Where `Save` writes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SaveTarget {
    Save,
    SaveAs { path: String },
    ExportPdf { path: String },
}

/// What a save did besides saving, when there is something to tell (a backup it made, fields it
/// could not refresh, a format that changes the layout).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SaveReport {
    /// Things the model and the user should know although the save succeeded.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// A copy of the file as it was, made before this save (full path).
    #[serde(default)]
    pub backup: Option<String>,
}

impl SaveReport {
    /// Nothing to tell.
    pub fn is_empty(&self) -> bool {
        self.warnings.is_empty() && self.backup.is_none()
    }
}

/// The warning every save and open of a document converted from a PDF carries.
pub const FROM_PDF_WARNING: &str = "converted from PDF; the layout may differ from the original";

/// Requests handled by a driver.
pub enum OfficeRequest {
    Attach {
        window: WindowRef,
    },
    Create {
        kind: DocKind,
        template: Option<String>,
        visible: bool,
    },
    /// Open an existing file (docx, doc, rtf, odt, txt, html, pdf …) in its program, as a new
    /// session. The file keeps its format when it is saved in place.
    Open {
        kind: DocKind,
        /// Full path, already checked against the allowed folders by the caller.
        path: String,
        /// Open it read-only.
        read_only: bool,
        /// Show its window (foreground mode); the driver's mode decides, as for `Create`.
        visible: bool,
    },
    Detach {
        session: DocSession,
    },
    Info {
        session: DocSession,
    },
    Read {
        session: DocSession,
        query: ReadQuery,
    },
    Apply {
        session: DocSession,
        ops: Vec<EditOp>,
        mode: WriteMode,
        label: String,
        control: RunControl,
        progress: ProgressSink,
    },
    Invoke {
        session: DocSession,
        call: OmCall,
    },
    Describe {
        session: DocSession,
        type_name: String,
    },
    Undo {
        token: UndoToken,
        snapshot: Option<Vec<u8>>,
    },
    Select {
        session: DocSession,
        target: Target,
    },
    Save {
        session: DocSession,
        target: SaveTarget,
    },
    /// Close the document and drop it from the driver's session table.
    ///
    /// `save == false` closes without saving (Word `wdDoNotSaveChanges`, Excel
    /// `Close(SaveChanges:=False)`); PowerPoint has no "close without saving" flag, so the
    /// document is saved first only when `save == true`.
    Close {
        session: DocSession,
        save: bool,
    },
}

/// Replies, one variant per request kind.
#[derive(Debug)]
pub enum OfficeResponse {
    Attached {
        session: DocSession,
        info: DocInfo,
    },
    Created {
        session: DocSession,
        info: DocInfo,
        window: Option<WindowRef>,
    },
    /// Reply to [`OfficeRequest::Open`].
    Opened {
        session: DocSession,
        info: DocInfo,
        window: Option<WindowRef>,
        /// e.g. [`FROM_PDF_WARNING`].
        warnings: Vec<String>,
    },
    Detached,
    Info(DocInfo),
    Read(ReadResult),
    Applied(EditReport),
    Invoked(serde_json::Value),
    Described(OmTypeDoc),
    Undone,
    Selected,
    Saved,
    /// A save with something to report ([`SaveReport`]); a plain save answers `Saved`.
    SavedWith(SaveReport),
    /// Reply to [`OfficeRequest::Close`].
    Closed,
}

/// Driver errors (§8.7).
#[derive(Debug, Clone, thiserror::Error, Serialize, Deserialize)]
pub enum OfficeError {
    #[error("office is busy (dialog open or cell in edit mode); gave up after {0} ms")]
    Busy(u64),
    #[error("connection to the office application was lost")]
    Disconnected,
    #[error("document is in protected view")]
    ProtectedView,
    #[error("document is read-only: {0}")]
    ReadOnly(String),
    #[error("member not available in this office version: {0}")]
    UnknownMember(String),
    #[error("blocked by security policy: {0}")]
    Blocked(String),
    #[error("office reported an error: {0}")]
    Com(String),
    #[error("window is not an attachable office document window")]
    NotAttachable,
    #[error("unknown session")]
    UnknownSession,
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("operation not supported by this driver: {0}")]
    Unsupported(String),
    /// The application's window stopped responding (Windows reports it hung) while a call was
    /// pending or before one was sent. Nothing more is sent until it responds again.
    #[error("the office application is not responding")]
    NotResponding,
}

impl OfficeError {
    /// The application answered and refused this call (bad argument, a member it lacks, an
    /// object-model error) — it is still responsive, so it can be asked to undo.
    #[must_use]
    pub fn is_rejection(&self) -> bool {
        matches!(
            self,
            Self::Com(_)
                | Self::InvalidArgument(_)
                | Self::Unsupported(_)
                | Self::UnknownMember(_)
                | Self::Blocked(_)
        )
    }

    /// The same error with `note` appended to its message (variants without a message are kept).
    #[must_use]
    pub fn with_note(self, note: &str) -> Self {
        let add = |m: String| format!("{m} ({note})");
        match self {
            Self::Com(m) => Self::Com(add(m)),
            Self::InvalidArgument(m) => Self::InvalidArgument(add(m)),
            Self::Unsupported(m) => Self::Unsupported(add(m)),
            Self::UnknownMember(m) => Self::UnknownMember(add(m)),
            Self::Blocked(m) => Self::Blocked(add(m)),
            Self::ReadOnly(m) => Self::ReadOnly(add(m)),
            other => other,
        }
    }
}

impl oa_core::error::HasErrorCode for OfficeError {
    fn code(&self) -> oa_core::ErrorCode {
        use oa_core::error::ErrorDomain::Office;
        let n = match self {
            Self::Busy(_) => 1,
            Self::Disconnected => 2,
            Self::ProtectedView => 3,
            Self::UnknownMember(_) => 4,
            Self::Blocked(_) => 5,
            Self::ReadOnly(_) => 6,
            Self::Com(_) => 7,
            Self::NotAttachable => 8,
            Self::UnknownSession => 9,
            Self::InvalidArgument(_) => 10,
            Self::Unsupported(_) => 11,
            Self::NotResponding => 12,
        };
        oa_core::ErrorCode::new(Office, n)
    }
}

/// Reply channel type.
pub type Reply = tokio::sync::oneshot::Receiver<Result<OfficeResponse, OfficeError>>;

/// A running driver. `submit` never blocks; the work happens on the driver's STA thread(s).
pub trait OfficeDriver: Send + Sync {
    fn submit(&self, req: OfficeRequest) -> Reply;
    /// Applications this driver can attach to on this machine (installed + running detection).
    fn supported_apps(&self) -> Vec<AppKind>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_request_and_closed_reply_construct_and_match() {
        let req = OfficeRequest::Close {
            session: DocSession(7),
            save: false,
        };
        match req {
            OfficeRequest::Close { session, save } => {
                assert_eq!(session, DocSession(7));
                assert!(!save, "save == false means discard unsaved edits");
            }
            _ => panic!("expected Close"),
        }
        let req = OfficeRequest::Close {
            session: DocSession(7),
            save: true,
        };
        assert!(matches!(req, OfficeRequest::Close { save: true, .. }));
        assert!(matches!(OfficeResponse::Closed, OfficeResponse::Closed));
    }

    #[test]
    fn an_edit_report_without_changes_still_reads_and_changes_name_their_ref() {
        let old = serde_json::json!({
            "undo": "None", "summary": "wrote 3 characters", "chars_written": 3,
            "cancelled": false, "affected": ["paragraph 2"], "snapshot": null
        });
        let report: EditReport = serde_json::from_value(old).expect("old reports still parse");
        assert!(report.changes.is_empty() && report.warnings.is_empty());
        let change = Change {
            action: ChangeAction::Created,
            reference: serde_json::json!({ "slide": 3, "shape": "Rectangle 5" }),
            detail: None,
        };
        let v = serde_json::to_value(&change).expect("serialize");
        assert_eq!(
            v,
            serde_json::json!({ "action": "created", "ref": { "slide": 3, "shape": "Rectangle 5" } })
        );
    }

    #[test]
    fn close_carries_the_same_error_codes_as_the_rest_of_the_contract() {
        use oa_core::error::HasErrorCode;
        let e = OfficeError::Unsupported("background mode has no windows to attach".into());
        assert_eq!(
            e.code(),
            oa_core::ErrorCode::new(oa_core::error::ErrorDomain::Office, 11)
        );
        assert!(e.to_string().contains("background mode"));
    }
}
