//! Windows Office driver (§8.3–§8.7).
//!
//! `ComDriver` implements [`oa_office::OfficeDriver`]. Each Office process gets one STA worker
//! thread; requests are routed to the worker that owns the target session and answered through a
//! oneshot channel. COM pointers never leave their worker thread.
#![cfg_attr(windows, allow(unsafe_code))]
// COM/FFI layer: every unsafe block carries a SAFETY comment
// Temporary: helpers below are consumed by the Word/Excel/PowerPoint adapters (task cards v1-B3..B5).
// Remove this allow when the adapters land (tracked in the M3 review checklist).
#![cfg_attr(windows, allow(dead_code))]

/// OneNote, Outlook, Access, Publisher, Project and Visio: their own tool sets (§11.7).
#[cfg(windows)]
pub mod apps;
#[cfg(windows)]
mod attach;
#[cfg(windows)]
mod background;
#[cfg(windows)]
mod describe;
#[cfg(windows)]
mod dispatch;
#[cfg(windows)]
mod excel;
#[cfg(windows)]
mod filter;
#[cfg(windows)]
mod hang;
#[cfg(windows)]
mod hresult;
#[cfg(windows)]
mod macro_ops;
// Used by the Windows-only dispatch and policy modules; kept on every platform for its tests.
#[cfg_attr(not(windows), allow(dead_code))]
mod path;
#[cfg(windows)]
pub mod policy;
#[cfg(windows)]
mod ppt;
#[cfg(windows)]
pub mod save;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod sta;
#[cfg(windows)]
mod typing;
#[cfg(windows)]
mod variant;
#[cfg(windows)]
mod view;
#[cfg(windows)]
mod watchdog;

#[cfg(windows)]
mod excel_chart;
#[cfg(windows)]
mod excel_data;
#[cfg(windows)]
mod excel_edit;
#[cfg(windows)]
mod excel_format;
pub mod plugin;
// Planning of PowerPoint batches: used by the Windows-only editor, tested on every platform.
#[cfg(all(test, windows))]
mod catalog_tests;
#[cfg_attr(not(windows), allow(dead_code))]
mod ppt_batch;
#[cfg(windows)]
mod ppt_edit;
#[cfg(all(test, windows))]
mod smoke_tests;
// Real-Excel tests of stage S2 (ignored by default; hidden private instances only).
#[cfg(all(test, windows))]
mod excel_smoke_tests;
// Independent real-Excel check of stage S2 (ignored by default; hidden private instances only).
#[cfg(all(test, windows))]
mod excel_verify_tests;
#[cfg(all(test, windows))]
mod ppt_smoke_tests;
#[cfg(windows)]
mod word;
#[cfg(windows)]
mod word_edit;
#[cfg(windows)]
mod word_format;
#[cfg(windows)]
mod word_layout;
#[cfg(windows)]
mod word_markdown;

#[cfg(windows)]
pub use driver::ComDriver;

#[cfg(windows)]
mod driver {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    /// `office.excel_snapshot_limit` default: cells one range may contribute to an Excel undo snapshot.
    const DEFAULT_SNAPSHOT_CELLS: u32 = 200_000;

    use oa_core::{AppKind, DocKind};
    use oa_office::{
        DocSession, OfficeDriver, OfficeError, OfficeRequest, OfficeResponse, OmCallKind, Reply,
    };
    use parking_lot::Mutex;

    use crate::background::{Acquisition, ArgSpec};
    use crate::dispatch::Arg;
    use crate::session::{Adapter, ApplyCtx, Held, Session, StaState};
    use crate::sta::StaWorker;

    fn adapter(kind: DocKind) -> &'static dyn Adapter {
        match kind {
            DocKind::Word => &crate::word::WORD,
            DocKind::Excel => &crate::excel::EXCEL,
            DocKind::PowerPoint => &crate::ppt::PPT,
        }
    }

    /// ProgID used to start or find an application for `kind`.
    fn prog_id(kind: DocKind, wps: bool) -> &'static str {
        match (kind, wps) {
            (DocKind::Word, false) => "Word.Application",
            (DocKind::Excel, false) => "Excel.Application",
            (DocKind::PowerPoint, false) => "PowerPoint.Application",
            (DocKind::Word, true) => "KWPS.Application",
            (DocKind::Excel, true) => "KET.Application",
            (DocKind::PowerPoint, true) => "KWPP.Application",
        }
    }

    /// Worker key: the Office process id, or a synthetic key for documents we created ourselves.
    fn launcher_key(kind: DocKind) -> u32 {
        u32::MAX - kind as u32
    }

    /// Inverse of [`launcher_key`]: which document family owns a synthetic worker key.
    fn kind_of_launcher_key(key: u32) -> Option<DocKind> {
        match u32::MAX.checked_sub(key)? {
            0 => Some(DocKind::Word),
            1 => Some(DocKind::Excel),
            2 => Some(DocKind::PowerPoint),
            _ => None,
        }
    }

    /// Convert a pure [`ArgSpec`] into a COM argument.
    fn arg_of(spec: ArgSpec) -> Arg<'static> {
        match spec {
            ArgSpec::Bool(b) => Arg::Bool(b),
            ArgSpec::Int(i) => Arg::I32(i),
        }
    }

    /// Quit a hidden background instance we started. Refusals are logged, never fatal: a stuck
    /// Office process must not fail an otherwise finished workflow.
    /// Quit a *visible* program that has no open document left (hidden background instances are
    /// managed by their own cache). Other documents the user has open keep it running.
    fn quit_if_empty(kind: DocKind, app: &crate::dispatch::Dispatch) {
        let visible = app.val("Visible").ok().and_then(|v| v.as_bool()).unwrap_or(false);
        if !visible {
            return;
        }
        // Excel keeps hidden workbooks (PERSONAL.XLSB) open: count the windows the user can see.
        let open = match kind {
            DocKind::Word => app.obj("Documents").and_then(|d| d.int("Count")),
            DocKind::Excel => app.obj("Windows").and_then(|ws| {
                let n = ws.int("Count")?;
                let mut shown = 0;
                for i in 1..=n {
                    let w = ws
                        .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(i32::MAX))])?
                        .object("Item")?;
                    if w.val("Visible").ok().and_then(|v| v.as_bool()).unwrap_or(false) {
                        shown += 1;
                    }
                }
                Ok(shown)
            }),
            DocKind::PowerPoint => app.obj("Presentations").and_then(|d| d.int("Count")),
        };
        if open.is_ok_and(|n| n == 0) {
            let r = match kind {
                DocKind::Word => app.call("Quit", &[Arg::I32(crate::background::WORD_QUIT_SAVE_CHANGES)]),
                DocKind::Excel | DocKind::PowerPoint => app.call("Quit", &[]),
            };
            if let Err(e) = r {
                tracing::debug!(error = %e, "the program with no document left did not quit");
            }
        }
    }

    fn quit_background_app(kind: DocKind, app: &crate::dispatch::Dispatch) {
        let result = match kind {
            // `Application.Quit([SaveChanges])`; wdDoNotSaveChanges so no dialog can block us.
            DocKind::Word => app.call("Quit", &[Arg::I32(crate::background::WORD_QUIT_SAVE_CHANGES)]),
            DocKind::Excel => app.call("Quit", &[]),
            // PowerPoint: only when it holds nothing of the user's (see `may_quit_background_app`).
            DocKind::PowerPoint => match app.obj("Presentations").and_then(|p| p.int("Count")) {
                Ok(count) if crate::background::may_quit_background_app(kind, count) => app.call("Quit", &[]),
                Ok(count) => {
                    tracing::info!(count, "PowerPoint still holds presentations; leaving it running");
                    return;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "cannot read Presentations.Count; leaving PowerPoint running");
                    return;
                }
            },
        };
        if let Err(e) = result {
            tracing::warn!(error = %e, "background instance refused Quit");
        }
    }

    /// The application a `Create` should use: the user's running one in foreground mode, a fresh
    /// hidden instance (started once per family, then cached on the STA worker) in background.
    fn create_application(
        st: &mut StaState,
        key: u32,
        prog: &str,
        kind: DocKind,
        background: bool,
        pids: &crate::watchdog::PidTable,
    ) -> Result<crate::dispatch::Dispatch, OfficeError> {
        match crate::background::acquisition(background) {
            Acquisition::ReuseRunning => crate::attach::application(prog),
            Acquisition::NewHiddenInstance => {
                if let Some(app) = st.background_apps.get(&key) {
                    return Ok(app.clone());
                }
                let app = crate::attach::new_instance(prog)?;
                // Hide and silence before any document exists, so nothing ever flashes on screen.
                for (name, spec) in crate::background::background_app_properties(kind) {
                    if let Err(e) = app.put(name, arg_of(spec)) {
                        tracing::debug!(property = name, error = %e, "background instance rejected property");
                    }
                }
                // Remember which process this is, so a hung call can end exactly this instance.
                match crate::watchdog::server_pid(kind, &app) {
                    Some(pid) => {
                        pids.lock().insert(key, pid);
                    }
                    None => tracing::warn!(
                        ?kind,
                        "process of the hidden instance unknown; a hung call cannot be recovered"
                    ),
                }
                st.background_apps.insert(key, app.clone());
                Ok(app)
            }
        }
    }

    /// The application kind a ProgID drives (WPS's ProgIDs start with K).
    fn app_kind(prog: &str, kind: DocKind) -> AppKind {
        match (prog.starts_with('K'), kind) {
            (true, DocKind::Word) => AppKind::WpsWriter,
            (true, DocKind::Excel) => AppKind::WpsSheets,
            (true, DocKind::PowerPoint) => AppKind::WpsPresentation,
            (false, DocKind::Word) => AppKind::Word,
            (false, DocKind::Excel) => AppKind::Excel,
            (false, DocKind::PowerPoint) => AppKind::PowerPoint,
        }
    }

    /// The program's name for messages, by family and suite.
    fn program_label(kind: DocKind) -> &'static str {
        match kind {
            DocKind::Word => "Microsoft Word or WPS Writer",
            DocKind::Excel => "Microsoft Excel or WPS Spreadsheets",
            DocKind::PowerPoint => "Microsoft PowerPoint or WPS Presentation",
        }
    }

    /// The application, document and window of an `Open`: the application as `Create` gets it,
    /// then the adapter's `open_file`. A missing program is said plainly.
    #[allow(clippy::too_many_arguments)]
    fn open_document(
        st: &mut StaState,
        key: u32,
        prog: &str,
        kind: DocKind,
        background: bool,
        pids: &crate::watchdog::PidTable,
        path: &str,
        read_only: bool,
        visible: bool,
    ) -> Result<
        (
            crate::dispatch::Dispatch,
            crate::dispatch::Dispatch,
            crate::dispatch::Dispatch,
        ),
        OfficeError,
    > {
        let application = create_application(st, key, prog, kind, background, pids).map_err(|e| match e {
            OfficeError::Unsupported(m) if m.contains("not installed") => OfficeError::Unsupported(format!(
                "{} is not installed on this computer, so {path} cannot be opened (document.open needs one of them)",
                program_label(kind)
            )),
            other => other,
        })?;
        if visible {
            let _ = application.put("Visible", Arg::Bool(true));
        }
        let (document, window) = adapter(kind).open_file(&application, path, read_only, visible)?;
        Ok((application, document, window))
    }

    struct Inner {
        workers: Mutex<HashMap<u32, Arc<StaWorker>>>,
        sessions: Mutex<HashMap<DocSession, u32>>,
        next: AtomicU64,
        com_timeout_ms: u32,
        prefer_wps: bool,
        /// Background workflow mode (§11.3): every `Create` runs in a fresh hidden instance and
        /// `Attach` is refused, so the user's own Office windows are never touched.
        background: bool,
        /// Background mode: process ids of the hidden instances we started, by worker key.
        pids: crate::watchdog::PidTable,
        /// Foreground: top-level window of each session, to notice a hung Office (see `hang`).
        hwnds: std::sync::Arc<Mutex<HashMap<DocSession, isize>>>,
        /// Most cells one range may contribute to an Excel undo snapshot (`office.excel_snapshot_limit`).
        snapshot_cells: AtomicU32,
    }

    /// The Windows COM Office driver.
    ///
    /// Constructed either in foreground mode ([`ComDriver::new`], attaches to and creates visible
    /// documents in the user's Office) or in background mode ([`ComDriver::background`], a private
    /// set of hidden instances that the user never sees).
    #[derive(Clone)]
    pub struct ComDriver {
        inner: Arc<Inner>,
    }

    impl Drop for ComDriver {
        /// Dropping the driver does **not** quit the Office applications it started: quitting an
        /// Office process is a visible, potentially data-losing action, so it happens only through
        /// an explicit [`ComDriver::shutdown`]. Background callers must call `shutdown` when the
        /// workflow ends (or after the idle timeout) or the hidden instances keep running.
        fn drop(&mut self) {}
    }

    impl ComDriver {
        /// `com_timeout_ms`: how long a busy Office is retried before `OfficeError::Busy` (settings `office.com_timeout_s`).
        pub fn new(com_timeout_ms: u32, prefer_wps: bool) -> Self {
            Self::with_mode(com_timeout_ms, prefer_wps, false)
        }

        /// A background driver (§11.3): `Create` starts a fresh, hidden, alert-free instance per
        /// document family instead of reusing the user's, `Attach` is refused, and nothing is ever
        /// docked. `com_timeout_ms` has the same meaning as in [`ComDriver::new`].
        pub fn background(com_timeout_ms: u32) -> Self {
            Self::with_mode(com_timeout_ms, false, true)
        }

        fn with_mode(com_timeout_ms: u32, prefer_wps: bool, background: bool) -> Self {
            Self {
                inner: Arc::new(Inner {
                    workers: Mutex::default(),
                    sessions: Mutex::default(),
                    next: AtomicU64::new(1),
                    com_timeout_ms,
                    prefer_wps,
                    background,
                    pids: std::sync::Arc::default(),
                    hwnds: std::sync::Arc::default(),
                    snapshot_cells: AtomicU32::new(DEFAULT_SNAPSHOT_CELLS),
                }),
            }
        }

        /// How many cells one range may contribute to an Excel undo snapshot; larger edits still run
        /// and report that they cannot be undone (`office.excel_snapshot_limit`, 1 000–1 000 000).
        pub fn set_snapshot_cells(&self, cells: u32) {
            self.inner
                .snapshot_cells
                .store(cells.clamp(1_000, 1_000_000), Ordering::Relaxed);
        }

        /// True when this driver runs hidden instances in the background.
        pub fn is_background(&self) -> bool {
            self.inner.background
        }

        /// The process ids of the hidden instances this driver started and still runs (tests:
        /// exactly the processes a test may wait for and end — never another Excel).
        #[cfg(test)]
        pub(crate) fn instance_pids(&self) -> Vec<u32> {
            self.inner.pids.lock().values().copied().collect()
        }

        /// Quit every hidden application instance this driver started (§11.3: the workflow quits
        /// its instances when it ends or after the idle timeout). Foreground drivers do nothing —
        /// their Office instances belong to the user.
        ///
        /// PowerPoint is only quit when it holds no presentation, because it is a single-instance
        /// program and could be showing the user's deck even though we activated it.
        ///
        /// Blocks until every STA worker has answered, so do not call it from a Tokio runtime
        /// worker thread; call it from a plain thread (or `spawn_blocking`).
        pub fn shutdown(&self) {
            if !self.inner.background {
                return;
            }
            let keys: Vec<u32> = {
                let map = self.inner.workers.lock();
                map.keys().copied().collect()
            };
            for key in keys {
                let worker = self.inner.workers.lock().get(&key).cloned();
                let Some(worker) = worker else { continue };
                let Some(kind) = kind_of_launcher_key(key) else {
                    continue;
                };
                let (tx, rx) = std::sync::mpsc::channel::<()>();
                let pids = std::sync::Arc::clone(&self.inner.pids);
                let ok = worker.run(Box::new(move |st| {
                    // Every document / window object still held keeps the Office process alive
                    // after `Quit` (measured 2026-09-25: hidden WINWORD/EXCEL lingered), so the
                    // sessions go first and the application reference last.
                    st.sessions.clear();
                    if let Some(app) = st.background_apps.remove(&key) {
                        quit_background_app(kind, &app);
                        drop(app);
                    }
                    pids.lock().remove(&key);
                    let _ = tx.send(());
                }));
                if !ok {
                    tracing::warn!(key, "STA worker gone during shutdown");
                    continue;
                }
                // The STA thread pumps its own queue; waiting here keeps shutdown ordered. A
                // hidden instance stuck in a dialog never answers: end it, which frees the worker.
                let limit = crate::watchdog::deadline(self.inner.com_timeout_ms)
                    .min(std::time::Duration::from_secs(30));
                if rx.recv_timeout(limit).is_err() {
                    let pid = self.inner.pids.lock().remove(&key);
                    match (pid, crate::watchdog::killable_exe(kind)) {
                        (Some(pid), Some(exe)) => {
                            let ended = crate::watchdog::terminate(pid, exe);
                            tracing::warn!(key, pid, ended, "hidden instance did not quit; ended it");
                            if rx.recv_timeout(std::time::Duration::from_secs(15)).is_err() {
                                // Still stuck: leave the worker behind rather than hang the caller.
                                tracing::error!(key, "STA worker still blocked after ending its instance");
                                self.inner.workers.lock().remove(&key);
                                std::mem::forget(worker);
                                continue;
                            }
                        }
                        _ => {
                            tracing::error!(
                                key,
                                "hidden instance did not quit and cannot be ended; leaving it"
                            );
                            self.inner.workers.lock().remove(&key);
                            std::mem::forget(worker);
                            continue;
                        }
                    }
                }
                // Quit alone is not enough: Office keeps a hidden process alive while any proxy in
                // this apartment is still referenced (measured 2026-09-25: WINWORD/EXCEL lingered
                // after a successful Quit). Dropping the worker joins its thread, whose
                // CoUninitialize releases every remaining reference.
                self.inner.workers.lock().remove(&key);
                drop(worker);
            }
            self.inner.sessions.lock().clear();
        }

        /// Remove a session from the driver's routing table. `Close` must do this even when the
        /// document itself refused to close, otherwise later requests would be routed to a document
        /// that may already be gone.
        fn forget_session(&self, session: DocSession) {
            self.inner.sessions.lock().remove(&session);
            self.inner.hwnds.lock().remove(&session);
        }

        fn worker(&self, key: u32) -> Result<Arc<StaWorker>, OfficeError> {
            let mut map = self.inner.workers.lock();
            if let Some(w) = map.get(&key) {
                return Ok(w.clone());
            }
            let w = Arc::new(
                StaWorker::spawn(format!("oa-sta-{key}"), self.inner.com_timeout_ms)
                    .map_err(|e| OfficeError::Com(format!("cannot start STA worker: {e}")))?,
            );
            map.insert(key, w.clone());
            Ok(w)
        }

        fn key_of(&self, s: DocSession) -> Result<u32, OfficeError> {
            self.inner
                .sessions
                .lock()
                .get(&s)
                .copied()
                .ok_or(OfficeError::UnknownSession)
        }

        fn dispatch_job(
            &self,
            key: u32,
            reply: tokio::sync::oneshot::Sender<Result<OfficeResponse, OfficeError>>,
            f: impl FnOnce(&mut StaState) -> Result<OfficeResponse, OfficeError> + Send + 'static,
        ) {
            // Background: every call into our hidden instance is watched (see `watchdog`).
            let watched = if self.inner.background {
                kind_of_launcher_key(key)
            } else {
                None
            };
            let limit = crate::watchdog::deadline(self.inner.com_timeout_ms);
            let (pids, inner) = (
                std::sync::Arc::clone(&self.inner.pids),
                std::sync::Arc::clone(&self.inner),
            );
            match self.worker(key) {
                Ok(w) => {
                    let ok = w.run(Box::new(move |st| {
                        let Some(kind) = watched else {
                            let _ = reply.send(f(st));
                            return;
                        };
                        let watch = crate::watchdog::watch(&pids, key, kind, limit);
                        let result = f(st);
                        if watch.fired() {
                            // The instance is gone: forget it and every document it held, so the
                            // next `Create` starts a fresh one.
                            st.sessions.clear();
                            st.background_apps.remove(&key);
                            inner.sessions.lock().retain(|_, k| *k != key);
                            let _ = reply.send(Err(OfficeError::Com(format!(
                                "the hidden {kind:?} instance stopped responding for {}s (Office probably opened a \
                                 dialog) and was ended; its unsaved document is lost — create it again",
                                limit.as_secs()
                            ))));
                            return;
                        }
                        drop(watch);
                        let _ = reply.send(result);
                    }));
                    if !ok {
                        // A dead worker left in the table would fail every later request too: drop
                        // it, and the next request starts a fresh one. (The reply sender went down
                        // with the job, so this caller sees the driver gone.)
                        tracing::warn!(key, "STA worker gone; it will be restarted");
                        self.inner.workers.lock().remove(&key);
                    }
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            }
        }
    }

    impl OfficeDriver for ComDriver {
        fn supported_apps(&self) -> Vec<AppKind> {
            vec![
                AppKind::Word,
                AppKind::Excel,
                AppKind::PowerPoint,
                AppKind::WpsWriter,
                AppKind::WpsSheets,
                AppKind::WpsPresentation,
            ]
        }

        fn submit(&self, req: OfficeRequest) -> Reply {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let this = self.clone();
            match req {
                OfficeRequest::Attach { window } => {
                    if self.inner.background {
                        // Background mode has no windows to look at, and attaching would mean reading
                        // — or worse, editing — a document the user is working in.
                        let _ = tx.send(Err(OfficeError::Unsupported(
                            "background mode has no windows to attach".into(),
                        )));
                        return rx;
                    }
                    let Some(kind) = window.app.family() else {
                        let _ = tx.send(Err(OfficeError::NotAttachable));
                        return rx;
                    };
                    let id = DocSession(self.inner.next.fetch_add(1, Ordering::Relaxed));
                    self.inner.sessions.lock().insert(id, window.pid);
                    self.inner.hwnds.lock().insert(id, window.id.0 as isize);
                    self.dispatch_job(window.pid, tx, move |st| {
                        let win = crate::attach::window_object(window.id.0 as isize, window.app)?;
                        let a = adapter(kind);
                        let (application, document) = a.open(&win)?;
                        let s = Session {
                            id,
                            app: window.app,
                            kind,
                            application,
                            document,
                            window: win,
                            opened: None,
                        };
                        let info = a.info(&s)?;
                        st.sessions.insert(id, Held::keep(s));
                        Ok(OfficeResponse::Attached { session: id, info })
                    });
                }
                OfficeRequest::Create {
                    kind,
                    template,
                    visible,
                } => {
                    let id = DocSession(self.inner.next.fetch_add(1, Ordering::Relaxed));
                    let key = launcher_key(kind);
                    self.inner.sessions.lock().insert(id, key);
                    let prog = prog_id(kind, self.inner.prefer_wps);
                    let background = self.inner.background;
                    // The mode decides visibility, not the caller: a background driver never shows
                    // anything, and a foreground driver never creates anything hidden — foreground
                    // mode is strictly foreground (user decision 2026-09-26).
                    let _requested = visible;
                    let visible = !background;
                    let pids = std::sync::Arc::clone(&self.inner.pids);
                    let hwnds = std::sync::Arc::clone(&self.inner.hwnds);
                    self.dispatch_job(key, tx, move |st| {
                        let application = create_application(st, key, prog, kind, background, &pids)?;
                        if visible {
                            let _ = application.put("Visible", Arg::Bool(true));
                        }
                        let a = adapter(kind);
                        let (document, window) = a.create(&application, template.as_deref(), visible)?;
                        let app = if prog.starts_with('K') {
                            match kind {
                                DocKind::Word => AppKind::WpsWriter,
                                DocKind::Excel => AppKind::WpsSheets,
                                DocKind::PowerPoint => AppKind::WpsPresentation,
                            }
                        } else {
                            match kind {
                                DocKind::Word => AppKind::Word,
                                DocKind::Excel => AppKind::Excel,
                                DocKind::PowerPoint => AppKind::PowerPoint,
                            }
                        };
                        // The panel docks to the document it just created, so report its window.
                        // `Window.Hwnd` exists from Office 2013 on; older versions report nothing
                        // and the caller falls back to finding the new top-level window itself.
                        let handle = crate::word::window_hwnd(&window);
                        let s = Session {
                            id,
                            app,
                            kind,
                            application,
                            document,
                            window,
                            opened: None,
                        };
                        let info = a.info(&s)?;
                        let window_ref = handle.map(|h| oa_core::WindowRef {
                            id: oa_core::WindowId(h as u64),
                            pid: 0,
                            app,
                            title: info.name.clone(),
                            process: String::new(),
                            class: String::new(),
                        });
                        st.sessions.insert(id, Held::keep(s));
                        if let (false, Some(h)) = (background, handle) {
                            hwnds.lock().insert(id, h as isize);
                        }
                        // Background: nothing to dock to, so no window is reported back.
                        Ok(OfficeResponse::Created {
                            session: id,
                            info,
                            window: if background { None } else { window_ref },
                        })
                    });
                }
                OfficeRequest::Open {
                    kind,
                    path,
                    read_only,
                    visible,
                } => {
                    let id = DocSession(self.inner.next.fetch_add(1, Ordering::Relaxed));
                    let key = launcher_key(kind);
                    self.inner.sessions.lock().insert(id, key);
                    let prog = prog_id(kind, self.inner.prefer_wps);
                    let background = self.inner.background;
                    // As for `Create`: the mode decides visibility, not the caller.
                    let _requested = visible;
                    let visible = !background;
                    let pids = std::sync::Arc::clone(&self.inner.pids);
                    let hwnds = std::sync::Arc::clone(&self.inner.hwnds);
                    let inner = std::sync::Arc::clone(&self.inner);
                    self.dispatch_job(key, tx, move |st| {
                        let opened =
                            open_document(st, key, prog, kind, background, &pids, &path, read_only, visible);
                        if opened.is_err() {
                            inner.sessions.lock().remove(&id);
                        }
                        let (application, document, window) = opened?;
                        let app = app_kind(prog, kind);
                        let handle = crate::word::window_hwnd(&window);
                        let from_pdf = std::path::Path::new(&path)
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
                        let s = Session {
                            id,
                            app,
                            kind,
                            application,
                            document,
                            window,
                            opened: Some(std::rc::Rc::new(crate::session::Opened {
                                path: std::path::PathBuf::from(&path),
                                from_pdf,
                                backup: std::cell::RefCell::new(None),
                            })),
                        };
                        let info = adapter(kind).info(&s)?;
                        let window_ref = handle.map(|h| oa_core::WindowRef {
                            id: oa_core::WindowId(h as u64),
                            pid: 0,
                            app,
                            title: info.name.clone(),
                            process: String::new(),
                            class: String::new(),
                        });
                        st.sessions.insert(id, Held::keep(s));
                        if let (false, Some(h)) = (background, handle) {
                            hwnds.lock().insert(id, h as isize);
                        }
                        let mut warnings = if from_pdf {
                            vec![oa_office::FROM_PDF_WARNING.to_owned()]
                        } else {
                            Vec::new()
                        };
                        // A document the program already had open is used as it is, whatever was
                        // asked: it is editable, and it may hold changes nobody has saved yet.
                        warnings.extend(crate::session::read_only_not_applied(read_only, &info));
                        Ok(OfficeResponse::Opened {
                            session: id,
                            info,
                            window: if background { None } else { window_ref },
                            warnings,
                        })
                    });
                }
                OfficeRequest::Detach { session } => match self.key_of(session) {
                    Ok(key) => {
                        self.inner.sessions.lock().remove(&session);
                        self.inner.hwnds.lock().remove(&session);
                        self.dispatch_job(key, tx, move |st| {
                            st.sessions.remove(&session);
                            Ok(OfficeResponse::Detached)
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                    }
                },
                other => {
                    let session = match &other {
                        OfficeRequest::Info { session }
                        | OfficeRequest::Read { session, .. }
                        | OfficeRequest::Apply { session, .. }
                        | OfficeRequest::Invoke { session, .. }
                        | OfficeRequest::Describe { session, .. }
                        | OfficeRequest::Select { session, .. }
                        | OfficeRequest::Save { session, .. }
                        | OfficeRequest::Close { session, .. } => *session,
                        OfficeRequest::Undo { token, .. } => match token {
                            oa_office::UndoToken::UndoGroup { session, .. }
                            | oa_office::UndoToken::Snapshot { session, .. } => *session,
                            oa_office::UndoToken::None => {
                                let _ = tx.send(Ok(OfficeResponse::Undone));
                                return rx;
                            }
                            // Restored by the app from its backup, never by Office.
                            oa_office::UndoToken::FileBackup { .. }
                            | oa_office::UndoToken::EditorText { .. } => {
                                let _ = tx.send(Err(OfficeError::Unsupported(
                                    "a file step is undone from its backup, not by Office".into(),
                                )));
                                return rx;
                            }
                        },
                        OfficeRequest::Attach { .. }
                        | OfficeRequest::Create { .. }
                        | OfficeRequest::Open { .. }
                        | OfficeRequest::Detach { .. } => unreachable_route(),
                    };
                    match this.key_of(session) {
                        Ok(key) => {
                            // A closed document is dropped from the routing table whatever the
                            // application answered: we must not keep pointing at a dead document.
                            let hwnd = this.inner.hwnds.lock().get(&session).copied();
                            if matches!(other, OfficeRequest::Close { .. }) {
                                this.forget_session(session);
                            }
                            let cells = self.inner.snapshot_cells.load(Ordering::Relaxed);
                            match hwnd {
                                // Foreground: never queue more work behind a hung Office.
                                Some(h) if crate::hang::is_hung(h) => {
                                    let _ = tx.send(Err(OfficeError::NotResponding));
                                }
                                Some(h) => {
                                    let (itx, irx) = tokio::sync::oneshot::channel();
                                    self.dispatch_job(key, itx, move |st| handle(st, session, other, cells));
                                    crate::hang::relay(h, irx, tx);
                                }
                                None => {
                                    self.dispatch_job(key, tx, move |st| handle(st, session, other, cells))
                                }
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                        }
                    }
                }
            }
            rx
        }
    }

    #[allow(clippy::panic)] // statically impossible: those variants are matched earlier
    fn unreachable_route() -> DocSession {
        panic!("attach/create/detach are routed before this point")
    }

    fn handle(
        st: &mut StaState,
        session: DocSession,
        req: OfficeRequest,
        snapshot_cells: u32,
    ) -> Result<OfficeResponse, OfficeError> {
        let s = &st.session(session)?;
        let a = adapter(s.kind);
        match req {
            OfficeRequest::Info { .. } => Ok(OfficeResponse::Info(a.info(s)?)),
            OfficeRequest::Read { query, .. } => Ok(OfficeResponse::Read(a.read(s, &query)?)),
            OfficeRequest::Apply {
                ops,
                mode,
                label,
                control,
                progress,
                ..
            } => {
                let ctx = ApplyCtx {
                    mode: &mode,
                    control: &control,
                    progress: &progress,
                    label: &label,
                    snapshot_cells,
                };
                Ok(OfficeResponse::Applied(a.apply(s, &ops, &ctx)?))
            }
            OfficeRequest::Invoke { call, .. } => {
                crate::policy::check(&call)?;
                let target = s.document.walk(&call.path)?;
                let args: Vec<Arg<'_>> = call.args.iter().map(Arg::Json).collect();
                let out = match call.kind {
                    OmCallKind::Get => target.get(&call.member, &args)?.value(),
                    OmCallKind::Call => target.call(&call.member, &args)?.value(),
                    OmCallKind::Put => {
                        let v = call
                            .args
                            .first()
                            .ok_or_else(|| OfficeError::InvalidArgument("put needs one argument".into()))?;
                        target.put(&call.member, Arg::Json(v))?;
                        serde_json::Value::Null
                    }
                };
                Ok(OfficeResponse::Invoked(out))
            }
            OfficeRequest::Describe { type_name, .. } => Ok(OfficeResponse::Described(
                crate::describe::describe(s, &type_name)?,
            )),
            OfficeRequest::Undo { token, snapshot } => {
                a.undo(s, &token, snapshot.as_deref())?;
                Ok(OfficeResponse::Undone)
            }
            OfficeRequest::Select { target, .. } => {
                a.select(s, &target)?;
                Ok(OfficeResponse::Selected)
            }
            OfficeRequest::Save { target, .. } => {
                let report = a.save(s, &target)?;
                Ok(if report.is_empty() {
                    OfficeResponse::Saved
                } else {
                    OfficeResponse::SavedWith(report)
                })
            }
            OfficeRequest::Close { save, .. } => {
                let (application, kind) = (s.application.clone(), s.kind);
                a.close(s, save)?;
                // The document object is dead from here on; drop the session with it.
                st.sessions.remove(&session);
                // A program window the user sees, left with no document, goes as well: closing the
                // last document used to leave an empty Word / Excel / PowerPoint frame behind.
                quit_if_empty(kind, &application);
                Ok(OfficeResponse::Closed)
            }
            OfficeRequest::Attach { .. }
            | OfficeRequest::Create { .. }
            | OfficeRequest::Open { .. }
            | OfficeRequest::Detach { .. } => Err(OfficeError::InvalidArgument("misrouted request".into())),
        }
    }

    #[cfg(test)]
    mod tests {
        use oa_core::{AppKind, WindowId, WindowRef};
        use oa_office::{DocSession, OfficeRequest, Target};

        use super::*;

        fn window_ref(app: AppKind) -> WindowRef {
            WindowRef {
                id: WindowId(1),
                pid: 0,
                app,
                title: String::new(),
                process: String::new(),
                class: String::new(),
            }
        }

        #[tokio::test]
        async fn background_driver_refuses_attach_without_touching_com() {
            // Rejected in `submit`, before the request reaches any STA worker, so no Office is
            // started and no window is opened: this test is safe on a machine without Office.
            let driver = ComDriver::background(1_000);
            let reply = driver.submit(OfficeRequest::Attach {
                window: window_ref(AppKind::Word),
            });
            let err = reply
                .await
                .expect("reply")
                .expect_err("background attach is refused");
            assert!(
                matches!(&err, OfficeError::Unsupported(m) if m.contains("background mode has no windows to attach")),
                "{err}"
            );
        }

        #[tokio::test]
        async fn background_close_of_an_unknown_session_is_reported_and_not_routed() {
            let driver = ComDriver::background(1_000);
            let reply = driver.submit(OfficeRequest::Close {
                session: DocSession(9_999),
                save: false,
            });
            assert!(matches!(
                reply.await.expect("reply"),
                Err(OfficeError::UnknownSession)
            ));
        }

        #[tokio::test]
        async fn foreground_attach_still_routes_to_a_worker() {
            // The foreground path must keep working: the only way to tell "routed" from "refused
            // up front" without Office is the error kind — a refused attach is `Unsupported`, a
            // routed one fails inside the worker with `NotAttachable`.
            let driver = ComDriver::new(1_000, false);
            let reply = driver.submit(OfficeRequest::Attach {
                window: window_ref(AppKind::Word),
            });
            let err = reply.await.expect("reply").expect_err("no such window");
            assert!(matches!(err, OfficeError::NotAttachable), "{err}");
        }

        #[tokio::test]
        async fn foreground_select_of_an_unknown_session_is_unknown_session() {
            let driver = ComDriver::new(1_000, false);
            let reply = driver.submit(OfficeRequest::Select {
                session: DocSession(42),
                target: Target::Selection,
            });
            assert!(matches!(
                reply.await.expect("reply"),
                Err(OfficeError::UnknownSession)
            ));
        }

        #[tokio::test]
        async fn shutdown_of_a_fresh_background_driver_is_a_no_op() {
            // No worker, no cached instance: nothing to quit, nothing to hang on. Run on a
            // blocking thread because `shutdown` waits for its STA workers.
            let driver = ComDriver::background(1_000);
            tokio::task::spawn_blocking(move || {
                driver.shutdown();
            })
            .await
            .expect("shutdown task");
        }

        #[test]
        fn foreground_shutdown_touches_nothing() {
            let driver = ComDriver::new(1_000, false);
            driver.shutdown();
            assert!(!driver.is_background());
        }

        #[test]
        fn launcher_keys_roundtrip_to_their_document_family() {
            for kind in [DocKind::Word, DocKind::Excel, DocKind::PowerPoint] {
                assert_eq!(kind_of_launcher_key(launcher_key(kind)), Some(kind), "{kind:?}");
            }
            // A real process id is not a launcher key, so shutdown must skip it.
            assert_eq!(kind_of_launcher_key(1234), None);
        }
    }
}
