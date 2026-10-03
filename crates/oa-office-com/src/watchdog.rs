//! Background watchdog (§11.3): a hidden Office instance that stops answering is ended.
//!
//! A hidden instance cannot show anything to anyone, yet Office still opens modal dialogs in it
//! for some calls (measured 2026-09-25: a "Save As – Web Page (*.mht)" dialog in a hidden Word
//! blocked the STA worker, and with it `Quit` and shutdown, for over an hour). `DisplayAlerts`
//! does not cover dialogs a command opens by itself, so the only reliable remedy is a deadline
//! per call: when it passes, the instance *we started* is terminated, the blocked COM call
//! returns with a disconnection error and the worker is free again.
//!
//! Only our own processes are ever ended: the PID is taken from the instance itself right after
//! we created it (Excel `Application.Hwnd`; Word through a unique `Application.Caption`), and
//! the executable name is checked again before `TerminateProcess`. PowerPoint is never ended —
//! it is a single process that may also hold the user's presentations.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use oa_core::DocKind;
use parking_lot::Mutex;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId,
};
use windows_core::{BOOL, PWSTR};

use crate::dispatch::{Arg, Dispatch};

/// PIDs of the hidden instances a background driver started, by worker key. Shared with the
/// watchdog threads, which must reach it while the STA worker itself is blocked.
pub(crate) type PidTable = Arc<Mutex<HashMap<u32, u32>>>;

/// The executable a hidden instance of `kind` runs as, when we may end it; `None` = never end.
pub(crate) fn killable_exe(kind: DocKind) -> Option<&'static str> {
    match kind {
        DocKind::Word => Some("WINWORD.EXE"),
        DocKind::Excel => Some("EXCEL.EXE"),
        DocKind::PowerPoint => None,
    }
}

/// How long one call into a hidden instance may take before the instance is ended. Generous:
/// a cold start plus a large save can take tens of seconds; a dialog never finishes.
pub(crate) fn deadline(com_timeout_ms: u32) -> Duration {
    Duration::from_millis(u64::from(com_timeout_ms).saturating_mul(2)).max(Duration::from_secs(90))
}

/// Process id of a hidden instance we just started, or `None` when it cannot be established
/// with certainty (then the watchdog can only report, not end it).
pub(crate) fn server_pid(kind: DocKind, app: &Dispatch) -> Option<u32> {
    let pid = match kind {
        // `Application.Hwnd` (Excel 2010+): the main window of this very instance.
        DocKind::Excel => {
            let v = app.val("Hwnd").ok()?;
            let hwnd = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))?;
            pid_of_window(hwnd)?
        }
        // Word has no `Application.Hwnd`. A caption only this instance carries identifies its
        // (hidden) main window among every Word window on the machine.
        DocKind::Word => {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let token = format!(
                "OctoAgent-bg-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            app.put("Caption", Arg::Str(&token)).ok()?;
            let mut found = None;
            for _ in 0..20 {
                crate::sta::pump_messages();
                found = find_window_pid("OpusApp", &token);
                if found.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            found?
        }
        DocKind::PowerPoint => return None,
    };
    let exe = killable_exe(kind)?;
    image_matches(pid, exe).then_some(pid)
}

/// End `pid` if it still runs `exe`. Returns true when it was terminated.
pub(crate) fn terminate(pid: u32, exe: &str) -> bool {
    if !image_matches(pid, exe) {
        tracing::warn!(
            pid,
            exe,
            "not ending the process: it no longer runs the expected program"
        );
        return false;
    }
    // SAFETY: plain handle-based process calls; the handle is closed on every path below.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let ok = TerminateProcess(h, 1).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

/// A call being watched. Dropping it (the call answered) stops the watch.
pub(crate) struct Watch {
    _done: mpsc::Sender<()>,
    fired: Arc<AtomicBool>,
}

impl Watch {
    /// True when the deadline passed and the instance was ended during this call.
    pub(crate) fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }
}

/// Start watching one call on worker `key`: after `limit`, end the instance recorded for `key`.
pub(crate) fn watch(pids: &PidTable, key: u32, kind: DocKind, limit: Duration) -> Watch {
    let (tx, rx) = mpsc::channel::<()>();
    let fired = Arc::new(AtomicBool::new(false));
    let (pids, flag) = (Arc::clone(pids), Arc::clone(&fired));
    let spawned = std::thread::Builder::new()
        .name("oa-office-watchdog".into())
        .spawn(move || {
            // A message is never sent: the sender is dropped when the call returns (Disconnected).
            if !matches!(rx.recv_timeout(limit), Err(mpsc::RecvTimeoutError::Timeout)) {
                return;
            }
            let Some(exe) = killable_exe(kind) else {
                tracing::error!(
                    ?kind,
                    secs = limit.as_secs(),
                    "hidden Office instance stopped answering; it cannot be ended safely"
                );
                return;
            };
            let Some(pid) = pids.lock().remove(&key) else {
                tracing::error!(
                    ?kind,
                    secs = limit.as_secs(),
                    "hidden Office instance stopped answering and its process is unknown"
                );
                return;
            };
            flag.store(true, Ordering::SeqCst);
            let ended = terminate(pid, exe);
            tracing::warn!(
                ?kind,
                pid,
                ended,
                secs = limit.as_secs(),
                "hidden Office instance stopped answering (probably a dialog); ended it"
            );
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "watchdog thread not started");
    }
    Watch { _done: tx, fired }
}

pub(crate) fn pid_of_window(hwnd: i64) -> Option<u32> {
    if hwnd == 0 {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: querying the owner of a window handle; `pid` is a valid out-parameter.
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut core::ffi::c_void), Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

struct Find<'a> {
    class: &'a str,
    token: &'a str,
    pid: Option<u32>,
}

unsafe extern "system" fn find_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the `Find` that lives on `find_window_pid`'s stack during EnumWindows.
    let find = unsafe { &mut *(lparam.0 as *mut Find<'_>) };
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is a valid writable buffer for both calls.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 || String::from_utf16_lossy(&buf[..n as usize]) != find.class {
        return BOOL(1);
    }
    // SAFETY: as above.
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if n > 0 && String::from_utf16_lossy(&buf[..n as usize]).contains(find.token) {
        let mut pid = 0u32;
        // SAFETY: `pid` is a valid out-parameter.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        find.pid = (pid != 0).then_some(pid);
        return BOOL(0);
    }
    BOOL(1)
}

fn find_window_pid(class: &str, token: &str) -> Option<u32> {
    let mut find = Find {
        class,
        token,
        pid: None,
    };
    // SAFETY: the callback only uses `find` for the duration of this call. EnumWindows reports
    // an "error" when the callback stops early, which is exactly the found case.
    let _ = unsafe { EnumWindows(Some(find_proc), LPARAM(&mut find as *mut Find<'_> as isize)) };
    find.pid
}

fn image_matches(pid: u32, exe: &str) -> bool {
    // SAFETY: handle-based query into a local buffer; the handle is closed below.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok && String::from_utf16_lossy(&buf[..len as usize])
            .rsplit('\\')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case(exe))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powerpoint_is_never_ended() {
        assert_eq!(killable_exe(DocKind::PowerPoint), None);
        assert_eq!(killable_exe(DocKind::Word), Some("WINWORD.EXE"));
        assert_eq!(killable_exe(DocKind::Excel), Some("EXCEL.EXE"));
    }

    #[test]
    fn the_deadline_is_never_short() {
        assert_eq!(deadline(1_000), Duration::from_secs(90));
        assert_eq!(deadline(120_000), Duration::from_secs(240));
    }

    #[test]
    fn a_process_that_is_not_office_is_never_ended() {
        // Our own test process is not WINWORD.EXE, so `terminate` must refuse it.
        assert!(!terminate(std::process::id(), "WINWORD.EXE"));
        assert!(image_matches(std::process::id(), &current_exe_name()));
    }

    #[test]
    fn an_answered_call_does_not_fire() {
        let pids: PidTable = Arc::default();
        pids.lock().insert(7, std::process::id());
        let w = watch(&pids, 7, DocKind::Word, Duration::from_millis(200));
        drop(w);
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(
            pids.lock().get(&7),
            Some(&std::process::id()),
            "untouched after an answered call"
        );
    }

    #[test]
    fn a_hung_call_fires_but_never_ends_a_foreign_process() {
        let pids: PidTable = Arc::default();
        // Our own PID stands in for the instance: the image check must keep us alive.
        pids.lock().insert(9, std::process::id());
        let w = watch(&pids, 9, DocKind::Word, Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(500));
        assert!(w.fired());
        assert!(pids.lock().get(&9).is_none());
    }

    fn current_exe_name() -> String {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default()
    }
}
