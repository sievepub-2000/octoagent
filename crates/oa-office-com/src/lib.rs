//! Windows Office driver (§8.3–§8.7).
//!
//! `ComDriver` implements [`oa_office::OfficeDriver`]. Each Office process gets one STA worker
//! thread; requests are routed to the worker that owns the target session and answered through a
//! oneshot channel. COM pointers never leave their worker thread.
#![cfg_attr(windows, allow(unsafe_code))] // COM/FFI layer: every unsafe block carries a SAFETY comment
// Temporary: helpers below are consumed by the Word/Excel/PowerPoint adapters (task cards v1-B3..B5).
// Remove this allow when the adapters land (tracked in the M3 review checklist).
#![cfg_attr(windows, allow(dead_code))]

#[cfg(windows)]
mod attach;
#[cfg(windows)]
mod dispatch;
#[cfg(windows)]
mod excel;
#[cfg(windows)]
mod filter;
#[cfg(windows)]
mod hresult;
mod path;
#[cfg(windows)]
mod policy;
#[cfg(windows)]
mod ppt;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod sta;
#[cfg(windows)]
mod typing;
#[cfg(windows)]
mod variant;
#[cfg(windows)]
pub mod save;
#[cfg(all(test, windows))]
mod smoke_tests;
#[cfg(windows)]
mod visio;
#[cfg(windows)]
mod visio_edit;
#[cfg(windows)]
mod word;
#[cfg(windows)]
mod word_edit;
#[cfg(windows)]
mod excel_edit;
#[cfg(windows)]
mod ppt_edit;

#[cfg(windows)]
pub use driver::ComDriver;

#[cfg(windows)]
mod driver {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use oa_core::{AppKind, DocKind};
    use oa_office::{DocSession, OfficeDriver, OfficeError, OfficeRequest, OfficeResponse, OmCallKind, Reply};
    use parking_lot::Mutex;

    use crate::dispatch::Arg;
    use crate::session::{Adapter, ApplyCtx, Session, StaState};
    use crate::sta::StaWorker;

    fn adapter(kind: DocKind) -> &'static dyn Adapter {
        match kind {
            DocKind::Word => &crate::word::WORD,
            DocKind::Excel => &crate::excel::EXCEL,
            DocKind::PowerPoint => &crate::ppt::PPT,
            DocKind::Visio => &crate::visio::VISIO,
        }
    }

    /// ProgID used to start or find an application for `kind`.
    fn prog_id(kind: DocKind, wps: bool) -> &'static str {
        match (kind, wps) {
            (DocKind::Word, false) => "Word.Application",
            (DocKind::Excel, false) => "Excel.Application",
            (DocKind::PowerPoint, false) => "PowerPoint.Application",
            // Visio has no WPS counterpart; WPS never asks for this kind.
            (DocKind::Visio, false) => "Visio.Application",
            (DocKind::Visio, true) => "Visio.Application",
            (DocKind::Word, true) => "KWPS.Application",
            (DocKind::Excel, true) => "KET.Application",
            (DocKind::PowerPoint, true) => "KWPP.Application",
        }
    }

    /// Worker key: the Office process id, or a synthetic key for documents we created ourselves.
    fn launcher_key(kind: DocKind) -> u32 {
        u32::MAX - kind as u32
    }

    struct Inner {
        workers: Mutex<HashMap<u32, Arc<StaWorker>>>,
        sessions: Mutex<HashMap<DocSession, u32>>,
        next: AtomicU64,
        com_timeout_ms: u32,
        prefer_wps: bool,
    }

    /// The Windows COM Office driver.
    #[derive(Clone)]
    pub struct ComDriver {
        inner: Arc<Inner>,
    }

    impl ComDriver {
        /// `com_timeout_ms`: how long a busy Office is retried before `OfficeError::Busy` (settings `office.com_timeout_s`).
        pub fn new(com_timeout_ms: u32, prefer_wps: bool) -> Self {
            Self {
                inner: Arc::new(Inner {
                    workers: Mutex::default(),
                    sessions: Mutex::default(),
                    next: AtomicU64::new(1),
                    com_timeout_ms,
                    prefer_wps,
                }),
            }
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
            self.inner.sessions.lock().get(&s).copied().ok_or(OfficeError::UnknownSession)
        }

        fn dispatch_job(&self, key: u32, reply: tokio::sync::oneshot::Sender<Result<OfficeResponse, OfficeError>>, f: impl FnOnce(&mut StaState) -> Result<OfficeResponse, OfficeError> + Send + 'static) {
            match self.worker(key) {
                Ok(w) => {
                    let ok = w.run(Box::new(move |st| {
                        let _ = reply.send(f(st));
                    }));
                    if !ok {
                        tracing::warn!(key, "STA worker gone");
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
            vec![AppKind::Word, AppKind::Excel, AppKind::PowerPoint, AppKind::Visio, AppKind::WpsWriter, AppKind::WpsSheets, AppKind::WpsPresentation]
        }

        fn submit(&self, req: OfficeRequest) -> Reply {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let this = self.clone();
            match req {
                OfficeRequest::Attach { window } => {
                    let Some(kind) = window.app.family() else {
                        let _ = tx.send(Err(OfficeError::NotAttachable));
                        return rx;
                    };
                    let id = DocSession(self.inner.next.fetch_add(1, Ordering::Relaxed));
                    self.inner.sessions.lock().insert(id, window.pid);
                    self.dispatch_job(window.pid, tx, move |st| {
                        let win = crate::attach::window_object(window.id.0 as isize, window.app)?;
                        let a = adapter(kind);
                        let (application, document) = a.open(&win)?;
                        let s = Session { id, app: window.app, kind, application, document, window: win };
                        let info = a.info(&s)?;
                        st.sessions.insert(id, s);
                        Ok(OfficeResponse::Attached { session: id, info })
                    });
                }
                OfficeRequest::Create { kind, template, visible } => {
                    let id = DocSession(self.inner.next.fetch_add(1, Ordering::Relaxed));
                    let key = launcher_key(kind);
                    self.inner.sessions.lock().insert(id, key);
                    let prog = prog_id(kind, self.inner.prefer_wps);
                    self.dispatch_job(key, tx, move |st| {
                        let application = crate::attach::application(prog)?;
                        if visible {
                            let _ = application.put("Visible", Arg::Bool(true));
                        }
                        let a = adapter(kind);
                        let (document, window) = a.create(&application, template.as_deref())?;
                        let app = if prog.starts_with('K') {
                            match kind { DocKind::Word => AppKind::WpsWriter, DocKind::Excel => AppKind::WpsSheets, DocKind::PowerPoint => AppKind::WpsPresentation, DocKind::Visio => AppKind::Visio }
                        } else {
                            match kind { DocKind::Word => AppKind::Word, DocKind::Excel => AppKind::Excel, DocKind::PowerPoint => AppKind::PowerPoint, DocKind::Visio => AppKind::Visio }
                        };
                        // The panel docks to the document it just created, so report its window.
                        // `Window.Hwnd` exists from Office 2013 on; older versions report nothing
                        // and the caller falls back to finding the new top-level window itself.
                        let handle = crate::word::window_hwnd(&window);
                        let s = Session { id, app, kind, application, document, window };
                        let info = a.info(&s)?;
                        let window_ref = handle.map(|h| oa_core::WindowRef {
                            id: oa_core::WindowId(h as u64),
                            pid: 0,
                            app,
                            title: info.name.clone(),
                            process: String::new(),
                            class: String::new(),
                        });
                        st.sessions.insert(id, s);
                        Ok(OfficeResponse::Created { session: id, info, window: window_ref })
                    });
                }
                OfficeRequest::Detach { session } => match self.key_of(session) {
                    Ok(key) => {
                        self.inner.sessions.lock().remove(&session);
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
                        | OfficeRequest::Save { session, .. } => *session,
                        OfficeRequest::Undo { token, .. } => match token {
                            oa_office::UndoToken::UndoGroup { session, .. } | oa_office::UndoToken::Snapshot { session, .. } => *session,
                            oa_office::UndoToken::None => {
                                let _ = tx.send(Ok(OfficeResponse::Undone));
                                return rx;
                            }
                        },
                        OfficeRequest::Attach { .. } | OfficeRequest::Create { .. } | OfficeRequest::Detach { .. } => unreachable_route(),
                    };
                    match this.key_of(session) {
                        Ok(key) => self.dispatch_job(key, tx, move |st| handle(st, session, other)),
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

    fn handle(st: &mut StaState, session: DocSession, req: OfficeRequest) -> Result<OfficeResponse, OfficeError> {
        let s = st.session(session)?;
        let a = adapter(s.kind);
        match req {
            OfficeRequest::Info { .. } => Ok(OfficeResponse::Info(a.info(s)?)),
            OfficeRequest::Read { query, .. } => Ok(OfficeResponse::Read(a.read(s, &query)?)),
            OfficeRequest::Apply { ops, mode, label, control, progress, .. } => {
                let ctx = ApplyCtx { mode: &mode, control: &control, progress: &progress, label: &label };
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
                        let v = call.args.first().ok_or_else(|| OfficeError::InvalidArgument("put needs one argument".into()))?;
                        target.put(&call.member, Arg::Json(v))?;
                        serde_json::Value::Null
                    }
                };
                Ok(OfficeResponse::Invoked(out))
            }
            OfficeRequest::Describe { type_name, .. } => Err(OfficeError::Unsupported(format!("describe {type_name}: type-library reflection lands in M3"))),
            OfficeRequest::Undo { token, snapshot } => {
                a.undo(s, &token, snapshot.as_deref())?;
                Ok(OfficeResponse::Undone)
            }
            OfficeRequest::Select { target, .. } => {
                a.select(s, &target)?;
                Ok(OfficeResponse::Selected)
            }
            OfficeRequest::Save { target, .. } => {
                a.save(s, &target)?;
                Ok(OfficeResponse::Saved)
            }
            OfficeRequest::Attach { .. } | OfficeRequest::Create { .. } | OfficeRequest::Detach { .. } => Err(OfficeError::InvalidArgument("misrouted request".into())),
        }
    }
}
