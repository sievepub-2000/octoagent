//! Per-STA session table and the adapter contract implemented by `word`, `excel`, `ppt`.

use std::collections::HashMap;
use std::rc::Rc;

use oa_core::{AppKind, DocKind};
use oa_office::{
    DocInfo, DocSession, EditOp, EditReport, OfficeError, ProgressSink, ReadQuery, ReadResult, RunControl,
    SaveReport, SaveTarget, Target, UndoToken, WriteMode,
};

use crate::dispatch::{Arg, Dispatch};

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
    /// The file the document was opened from with `OfficeRequest::Open`, and its format: an
    /// in-place save keeps that format (and re-exports a PDF). `None` for created and attached
    /// documents.
    pub(crate) opened: Option<Rc<Opened>>,
}

/// The warning for a document that was asked for read-only and is not: the program already had it
/// open and gave that one back as it is, editable, with whatever is unsaved in it.
pub(crate) fn read_only_not_applied(requested: bool, info: &DocInfo) -> Option<String> {
    (requested && !info.read_only).then(|| {
        format!(
            "read_only was not applied: {} was already open, so edits and saves reach that open document, including any changes in it that are not saved yet",
            info.name
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(read_only: bool) -> DocInfo {
        DocInfo {
            app: AppKind::Word,
            kind: DocKind::Word,
            app_version: String::new(),
            name: "报告.docx".into(),
            path: None,
            saved: true,
            read_only,
            protected_view: false,
            units: 0,
            size_hint: 0,
        }
    }

    #[test]
    fn a_read_only_request_the_program_did_not_honour_is_said() {
        let said = read_only_not_applied(true, &info(false)).expect("warning");
        assert!(
            said.contains("报告.docx") && said.contains("not saved yet"),
            "{said}"
        );
        assert_eq!(read_only_not_applied(true, &info(true)), None);
        assert_eq!(read_only_not_applied(false, &info(false)), None);
    }
}

/// A document opened from a file by the agent (`OfficeRequest::Open`).
#[derive(Debug)]
pub(crate) struct Opened {
    /// The file it came from.
    pub(crate) path: std::path::PathBuf,
    /// It was converted from a PDF: an in-place save exports a PDF to `path` again.
    pub(crate) from_pdf: bool,
    /// Where the original was copied before the first in-place save (PDF only), once made.
    pub(crate) backup: std::cell::RefCell<Option<std::path::PathBuf>>,
}

/// What the session table keeps of an attached document between requests.
///
/// Excel stays alive for as long as any client holds its `Application` or one of its `Window`
/// objects: after the user closes the last workbook and quits, EXCEL.EXE only hides and waits for
/// those references to go (measured 2026-10-03 — a workbook created from the panel's Excel tile
/// left a hidden EXCEL.EXE behind; when the holder is killed instead, COM's cleanup of its
/// references does not end Excel either, so it stayed for good). A held `Workbook` does not keep it
/// alive: Excel disconnects it on close. So for Excel only the workbook is kept, plus the handle of
/// the window we work through, and `Application` / `Window` are looked up again for each request
/// and released when it ends. Word and PowerPoint quit regardless of outside references and keep
/// all three.
pub(crate) struct Held {
    id: DocSession,
    app: AppKind,
    kind: DocKind,
    document: Dispatch,
    /// `(Application, window)` of Word / PowerPoint; `None` for Excel.
    parts: Option<(Dispatch, Dispatch)>,
    /// Excel: `Window.Hwnd` of the window the session was opened through.
    window_hwnd: Option<i64>,
    /// See [`Session::opened`].
    opened: Option<Rc<Opened>>,
}

impl Held {
    /// Keep `s` in the session table, dropping what would keep Excel running.
    pub(crate) fn keep(s: Session) -> Self {
        let Session {
            id,
            app,
            kind,
            application,
            document,
            window,
            opened,
        } = s;
        if kind == DocKind::Excel {
            Self {
                id,
                app,
                kind,
                document,
                parts: None,
                window_hwnd: crate::word::window_hwnd(&window),
                opened,
            }
        } else {
            Self {
                id,
                app,
                kind,
                document,
                parts: Some((application, window)),
                window_hwnd: None,
                opened,
            }
        }
    }

    /// The full session for one request. Excel's `Application` and `Window` come from the
    /// workbook again: `Workbook.Application`, and among `Workbook.Windows` the one with the
    /// remembered handle (the first window when it is gone or Excel predates `Window.Hwnd`).
    pub(crate) fn session(&self) -> Result<Session, OfficeError> {
        let (application, window) = match &self.parts {
            Some((application, window)) => (application.clone(), window.clone()),
            None => (
                self.document.obj("Application")?,
                excel_window(&self.document, self.window_hwnd)?,
            ),
        };
        Ok(Session {
            id: self.id,
            app: self.app,
            kind: self.kind,
            application,
            document: self.document.clone(),
            window,
            opened: self.opened.clone(),
        })
    }
}

fn excel_window(book: &Dispatch, hwnd: Option<i64>) -> Result<Dispatch, OfficeError> {
    let windows = book.obj("Windows")?;
    let item = |i: i64| {
        windows
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
            .and_then(|o| o.object("Item"))
    };
    if let Some(hwnd) = hwnd {
        for i in 1..=windows.int("Count").unwrap_or(0) {
            if let Ok(w) = item(i) {
                if crate::word::window_hwnd(&w) == Some(hwnd) {
                    return Ok(w);
                }
            }
        }
    }
    item(1)
}

/// State owned by one STA worker.
#[derive(Default)]
pub(crate) struct StaState {
    pub(crate) sessions: HashMap<DocSession, Held>,
    /// Background mode: the hidden application instance started per document family, keyed by the
    /// worker's `launcher_key` (§11.3). One instance per family, reused by every `Create`, and
    /// quit only by `ComDriver::shutdown`.
    pub(crate) background_apps: HashMap<u32, Dispatch>,
    /// `apps::AppHost` only: the `Application` of each extra program (OneNote, Outlook …), keyed by
    /// its tool namespace. Released with the state, before the thread leaves its apartment.
    pub(crate) ext_apps: HashMap<&'static str, Dispatch>,
}

impl StaState {
    /// The session `id` for one request; drop it when the request is done (see [`Held`]).
    pub(crate) fn session(&self, id: DocSession) -> Result<Session, OfficeError> {
        self.sessions
            .get(&id)
            .ok_or(OfficeError::UnknownSession)?
            .session()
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
    /// Open the file at `path` in `application`; returns `(document, window)`. The caller has
    /// checked the path; `visible` is false in background mode. Programs whose stage has not
    /// added opening yet refuse.
    fn open_file(
        &self,
        application: &Dispatch,
        path: &str,
        read_only: bool,
        visible: bool,
    ) -> Result<(Dispatch, Dispatch), OfficeError> {
        let _ = (application, path, read_only, visible);
        Err(OfficeError::Unsupported(
            "opening this kind of file arrives in a later version".into(),
        ))
    }
    fn info(&self, s: &Session) -> Result<DocInfo, OfficeError>;
    fn read(&self, s: &Session, q: &ReadQuery) -> Result<ReadResult, OfficeError>;
    /// Apply a batch inside one undo group (Word `UndoRecord`, PowerPoint `StartNewUndoEntry`) or,
    /// for Excel, after taking a snapshot of every affected range (returned in `EditReport::snapshot`).
    fn apply(&self, s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError>;
    fn undo(&self, s: &Session, token: &UndoToken, snapshot: Option<&[u8]>) -> Result<(), OfficeError>;
    /// Select / reveal a target in the window (step card "定位").
    fn select(&self, s: &Session, target: &Target) -> Result<(), OfficeError>;
    /// Save; the report tells what else happened (a backup, fields not refreshed, a PDF
    /// re-export), empty for a plain save.
    fn save(&self, s: &Session, target: &SaveTarget) -> Result<SaveReport, OfficeError>;
    /// Close the document. `save == false` closes without saving; PowerPoint has no close flag, so
    /// it saves first only when asked. After this the session is dead.
    fn close(&self, s: &Session, save: bool) -> Result<(), OfficeError>;
}
