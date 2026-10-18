//! Single-threaded-apartment worker (§4.4): one per Office process. COM objects are created,
//! used and released only on this thread; other threads send it jobs.

use std::sync::Arc;
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW,
    QS_ALLINPUT, TranslateMessage,
};

use crate::session::StaState;

/// A unit of work run on the STA thread with access to its session table.
pub(crate) type Job = Box<dyn FnOnce(&mut StaState) + Send>;

pub(crate) struct StaWorker {
    tx: Sender<Job>,
    /// Set after each job is queued, so the idle worker sleeps until there is work or a message.
    wake: Option<Arc<Wake>>,
    handle: Option<JoinHandle<()>>,
}

/// An auto-reset event the worker waits on together with its message queue.
struct Wake(HANDLE);

// SAFETY: an event handle may be signalled and waited on from any thread.
unsafe impl Send for Wake {}
// SAFETY: as above; `SetEvent` and the wait need no exclusive access.
unsafe impl Sync for Wake {}

impl Wake {
    fn new() -> Option<Arc<Self>> {
        // SAFETY: an unnamed auto-reset event, initially unsignalled; closed in `Drop`.
        match unsafe { CreateEventW(None, false, false, windows_core::PCWSTR::null()) } {
            Ok(h) => Some(Arc::new(Self(h))),
            Err(e) => {
                tracing::warn!(error = %e, "no wake event; the Office worker polls instead");
                None
            }
        }
    }

    fn set(&self) {
        // SAFETY: a live event handle owned by `self`.
        let _ = unsafe { SetEvent(self.0) };
    }
}

impl Drop for Wake {
    fn drop(&mut self) {
        // SAFETY: the handle was created by `CreateEventW` and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Sleep until `wake` is set or a window message arrives. Without an event, poll every 15 ms; with
/// one, still look every second (the COM message filter's retries need no more).
fn wait_for_work(wake: Option<&Wake>) {
    let handles = wake.map(|w| [w.0]);
    let timeout = if handles.is_some() { 1_000 } else { 15 };
    // SAFETY: the handle array lives across the call; the wait reads it only.
    unsafe {
        let _ = MsgWaitForMultipleObjectsEx(
            handles.as_ref().map(<[HANDLE; 1]>::as_slice),
            timeout,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        );
    }
}

/// Pumps pending window messages so COM calls and callbacks into this apartment keep flowing.
pub(crate) fn pump_messages() {
    let mut msg = MSG::default();
    // SAFETY: standard message loop on the current thread; `msg` is a local out-parameter.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Sleeps `ms` while keeping the message queue serviced (used between typed chunks).
pub(crate) fn pumped_sleep(ms: u64) {
    let deadline = std::time::Instant::now() + Duration::from_millis(ms);
    loop {
        pump_messages();
        let now = std::time::Instant::now();
        if now >= deadline {
            return;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(5)));
    }
}

impl StaWorker {
    pub(crate) fn spawn(name: String, com_timeout_ms: u32) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let wake = Wake::new();
        let thread_wake = wake.clone();
        let handle = std::thread::Builder::new().name(name.clone()).spawn(move || {
            // SAFETY: first COM call on this new thread; balanced by CoUninitialize below.
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            if hr.is_err() {
                tracing::error!(thread = %name, hr = hr.0, "CoInitializeEx failed");
                return;
            }
            if let Err(e) = crate::filter::install(com_timeout_ms) {
                tracing::warn!(thread = %name, error = %e, "message filter not installed");
            }
            let mut state = StaState::default();
            // Idle, the worker sleeps until a job is queued or a window message arrives; it used to
            // wake every 15 ms for each Office session (2026-10-17).
            loop {
                pump_messages();
                match rx.try_recv() {
                    // A panic in one request must not end the worker: every later request of
                    // this Office session would then fail as "driver gone". The job's reply
                    // channel closes, which its caller reports.
                    Ok(job) => {
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut state))).is_err()
                        {
                            tracing::error!(thread = %name, "an Office request panicked; the worker continues");
                        }
                    }
                    Err(TryRecvError::Empty) => wait_for_work(thread_wake.as_deref()),
                    Err(TryRecvError::Disconnected) => break,
                }
            }
            drop(state); // release every COM object before leaving the apartment
            // SAFETY: balances the successful CoInitializeEx above on this thread.
            unsafe { CoUninitialize() };
            tracing::debug!(thread = %name, "STA worker stopped");
        })?;
        Ok(Self {
            tx,
            wake,
            handle: Some(handle),
        })
    }

    /// Queue a job. Returns false when the worker has stopped.
    pub(crate) fn run(&self, job: Job) -> bool {
        let sent = self.tx.send(job).is_ok();
        if let Some(w) = &self.wake {
            w.set();
        }
        sent
    }
}

impl Drop for StaWorker {
    fn drop(&mut self) {
        // Closing the channel ends the loop; join so COM objects are released before process exit.
        let (dead_tx, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.tx, dead_tx));
        if let Some(w) = &self.wake {
            w.set();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
