//! Per-STA session table and the adapter contract implemented by `word`, `excel`, `ppt`.

use std::collections::HashMap;

use oa_core::{AppKind, DocKind};
use oa_office::{
    DocInfo, DocSession, EditOp, EditReport, OfficeError, ProgressSink, ReadQuery, ReadResult, RunControl,
    SaveTarget, Target, UndoToken, WriteMode,
};

use crate::dispatch::Dispatch;

/// An attached document. Lives only on its STA thread.
pub(crate) struct Session {
    pub(crate) id: DocSession,
    pub(crate) app: AppKind,
    pub(crate) kind: DocKind,
    /// `Application`
    pub(crate) application: Dispatch,
    /// Word `Document` / Excel `Workbook` / PowerPoint `Presentation`
    pub(crate) document: Dispatch,
    /// Word/Excel `Window`, PowerPoint `DocumentWindow`
    pub(crate) window: Dispatch,
}

/// State owned by one STA worker.
#[derive(Default)]
pub(crate) struct StaState {
    pub(crate) sessions: HashMap<DocSession, Session>,
    /// Background mode: the hidden application instance started per document family, keyed by the
    /// worker's `launcher_key` (§11.3). One instance per family, reused by every `Create`, and
    /// quit only by `ComDriver::shutdown`.
    pub(crate) background_apps: HashMap<u32, Dispatch>,
    /// `apps::AppHost` only: the `Application` of each extra program (OneNote, Outlook …), keyed by
    /// its tool namespace. Released with the state, before the thread leaves its apartment.
    pub(crate) ext_apps: HashMap<&'static str, Dispatch>,
}

impl StaState {
    pub(crate) fn session(&self, id: DocSession) -> Result<&Session, OfficeError> {
        self.sessions.get(&id).ok_or(OfficeError::UnknownSession)
    }
}

/// Inputs of an `Apply`.
pub(crate) struct ApplyCtx<'a> {
    pub(crate) mode: &'a WriteMode,
    pub(crate) control: &'a RunControl,
    pub(crate) progress: &'a ProgressSink,
    /// Undo-group label shown in Office's undo list, e.g. "OctoAgent · 改写第 3 段".
    pub(crate) label: &'a str,
    /// Most cells one range may contribute to an Excel undo snapshot (`office.excel_snapshot_limit`).
    pub(crate) snapshot_cells: u32,
}

/// One implementation per document family. All methods run on the session's STA thread.
pub(crate) trait Adapter: Sync {
    /// From the window object returned by `attach::window_object`, get `(Application, document)`.
    fn open(&self, window: &Dispatch) -> Result<(Dispatch, Dispatch), OfficeError>;
    /// Create a new document in `application`; returns `(document, window)`.
    ///
    /// `visible` is false in background mode: Word gets `Documents.Add(Visible:=False)`,
    /// PowerPoint gets `Presentations.Add(WithWindow:=msoFalse)` (and therefore has no
    /// `DocumentWindow`, so the returned window is the presentation itself as a placeholder), and
    /// Excel's new workbook simply inherits the invisible application.
    fn create(
        &self,
        application: &Dispatch,
        template: Option<&str>,
        visible: bool,
    ) -> Result<(Dispatch, Dispatch), OfficeError>;
    fn info(&self, s: &Session) -> Result<DocInfo, OfficeError>;
    fn read(&self, s: &Session, q: &ReadQuery) -> Result<ReadResult, OfficeError>;
    /// Apply a batch inside one undo group (Word `UndoRecord`, PowerPoint `StartNewUndoEntry`) or,
    /// for Excel, after taking a snapshot of every affected range (returned in `EditReport::snapshot`).
    fn apply(&self, s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError>;
    fn undo(&self, s: &Session, token: &UndoToken, snapshot: Option<&[u8]>) -> Result<(), OfficeError>;
    /// Select / reveal a target in the window (step card "定位").
    fn select(&self, s: &Session, target: &Target) -> Result<(), OfficeError>;
    fn save(&self, s: &Session, target: &SaveTarget) -> Result<(), OfficeError>;
    /// Close the document. `save == false` closes without saving; PowerPoint has no close flag, so
    /// it saves first only when asked. After this the session is dead.
    fn close(&self, s: &Session, save: bool) -> Result<(), OfficeError>;
}
