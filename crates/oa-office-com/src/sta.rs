//! Single-threaded-apartment worker (§4.4): one per Office process. COM objects are created,
//! used and released only on this thread; other threads send it jobs.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

use crate::session::StaState;

/// A unit of work run on the STA thread with access to its session table.
pub(crate) type Job = Box<dyn FnOnce(&mut StaState) + Send>;

pub(crate) struct StaWorker {
    tx: Sender<Job>,
    handle: Option<JoinHandle<()>>,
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
            loop {
                pump_messages();
                match rx.recv_timeout(Duration::from_millis(15)) {
                    // A panic in one request must not end the worker: every later request of
                    // this Office session would then fail as "driver gone". The job's reply
                    // channel closes, which its caller reports.
                    Ok(job) => {
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut state))).is_err()
                        {
                            tracing::error!(thread = %name, "an Office request panicked; the worker continues");
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            drop(state); // release every COM object before leaving the apartment
            // SAFETY: balances the successful CoInitializeEx above on this thread.
            unsafe { CoUninitialize() };
            tracing::debug!(thread = %name, "STA worker stopped");
        })?;
        Ok(Self {
            tx,
            handle: Some(handle),
        })
    }

    /// Queue a job. Returns false when the worker has stopped.
    pub(crate) fn run(&self, job: Job) -> bool {
        self.tx.send(job).is_ok()
    }
}

impl Drop for StaWorker {
    fn drop(&mut self) {
        // Closing the channel ends the loop; join so COM objects are released before process exit.
        let (dead_tx, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.tx, dead_tx));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
