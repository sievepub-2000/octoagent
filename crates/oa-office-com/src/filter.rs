//! `IMessageFilter` for Office automation (§8.4): when Office rejects a call because it is busy
//! (modal dialog, cell in edit mode, long recalculation) COM asks this filter whether to retry.

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Media::Audio::{CoRegisterMessageFilter, IMessageFilter, IMessageFilter_Impl};
use windows::Win32::Media::HTASK;
use windows::Win32::System::Com::INTERFACEINFO;

/// Give up after this long; the caller then reports `OfficeError::Busy`.
static TIMEOUT_MS: AtomicU32 = AtomicU32::new(15_000);

const SERVERCALL_ISHANDLED: u32 = 0;
const PENDINGMSG_WAITDEFPROCESS: u32 = 2;
/// Returned from RetryRejectedCall to cancel the call.
const CANCEL_CALL: u32 = u32::MAX;

#[windows_core::implement(IMessageFilter)]
struct RetryFilter;

impl IMessageFilter_Impl for RetryFilter_Impl {
    fn HandleInComingCall(&self, _calltype: u32, _caller: HTASK, _tick: u32, _info: *const INTERFACEINFO) -> u32 {
        SERVERCALL_ISHANDLED
    }

    fn RetryRejectedCall(&self, _callee: HTASK, elapsed_ms: u32, _reject_type: u32) -> u32 {
        // Both SERVERCALL_REJECTED and SERVERCALL_RETRYLATER are retried: Office uses either while busy.
        if elapsed_ms >= TIMEOUT_MS.load(Ordering::Relaxed) {
            return CANCEL_CALL;
        }
        // back-off: 100 ms for the first 2 s, then 500 ms
        if elapsed_ms < 2_000 { 100 } else { 500 }
    }

    fn MessagePending(&self, _callee: HTASK, _tick: u32, _pending_type: u32) -> u32 {
        PENDINGMSG_WAITDEFPROCESS
    }
}

/// How long a busy Office is waited for before giving up (shared with `Dispatch::invoke`).
pub(crate) fn timeout_ms() -> u32 {
    TIMEOUT_MS.load(Ordering::Relaxed)
}

/// Installs the filter on the current (STA) thread.
pub(crate) fn install(timeout_ms: u32) -> windows_core::Result<()> {
    TIMEOUT_MS.store(timeout_ms.max(1_000), Ordering::Relaxed);
    let filter: IMessageFilter = RetryFilter.into();
    // SAFETY: called on an STA thread after CoInitializeEx; COM keeps its own reference to the filter.
    unsafe { CoRegisterMessageFilter(&filter, None) }
}
