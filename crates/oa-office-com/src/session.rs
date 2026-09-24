//! Per-STA session table and the adapter contract implemented by `word`, `excel`, `ppt`.

use std::collections::HashMap;

use oa_core::{AppKind, DocKind};
use oa_office::{DocInfo, DocSession, EditOp, EditReport, OfficeError, ProgressSink, ReadQuery, ReadResult, RunControl, SaveTarget, Target, UndoToken, WriteMode};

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
}

/// One implementation per document family. All methods run on the session's STA thread.
pub(crate) trait Adapter: Sync {
    /// From the window object returned by `attach::window_object`, get `(Application, document)`.
    fn open(&self, window: &Dispatch) -> Result<(Dispatch, Dispatch), OfficeError>;
    /// Create a new document in `application`; returns `(document, window)`.
    fn create(&self, application: &Dispatch, template: Option<&str>) -> Result<(Dispatch, Dispatch), OfficeError>;
    fn info(&self, s: &Session) -> Result<DocInfo, OfficeError>;
    fn read(&self, s: &Session, q: &ReadQuery) -> Result<ReadResult, OfficeError>;
    /// Apply a batch inside one undo group (Word `UndoRecord`, PowerPoint `StartNewUndoEntry`) or,
    /// for Excel, after taking a snapshot of every affected range (returned in `EditReport::snapshot`).
    fn apply(&self, s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError>;
    fn undo(&self, s: &Session, token: &UndoToken, snapshot: Option<&[u8]>) -> Result<(), OfficeError>;
    /// Select / reveal a target in the window (step card "定位").
    fn select(&self, s: &Session, target: &Target) -> Result<(), OfficeError>;
    fn save(&self, s: &Session, target: &SaveTarget) -> Result<(), OfficeError>;
}
