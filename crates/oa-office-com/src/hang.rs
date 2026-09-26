//! A foreground Office window that stops responding (2026-09-26: Word "(未响应)" for over 15
//! minutes inside one edit, busy with its own pagination, the user unable to click into it).
//!
//! The user's own Office is never ended — it may hold their documents. What we can do is stop
//! adding to it: a request is refused at once while the window is hung, and a request already
//! pending gives up once the window has been hung for [`HUNG_FOR`], so the agent stops and
//! tells the user instead of waiting forever (the call itself stays queued in Office and its
//! late answer is dropped).

use std::time::{Duration, Instant};

use oa_office::{OfficeError, OfficeResponse};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsHungAppWindow, IsWindow};

/// How long a window must be hung before a pending request gives up.
const HUNG_FOR: Duration = Duration::from_secs(8);
const POLL: Duration = Duration::from_millis(200);

type Answer = Result<OfficeResponse, OfficeError>;

/// Whether Windows considers `hwnd` hung (it has not read its input for 5 s).
pub(crate) fn is_hung(hwnd: isize) -> bool {
    let h = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: plain window queries; a stale handle just reports false.
    unsafe { IsWindow(Some(h)).as_bool() && IsHungAppWindow(h).as_bool() }
}

/// Forward the answer from `from` to `to`, or `NotResponding` once `hwnd` has been hung for
/// [`HUNG_FOR`] while waiting.
pub(crate) fn relay(
    hwnd: isize,
    mut from: tokio::sync::oneshot::Receiver<Answer>,
    to: tokio::sync::oneshot::Sender<Answer>,
) {
    std::thread::spawn(move || {
        let mut hung_since: Option<Instant> = None;
        loop {
            match from.try_recv() {
                Ok(answer) => {
                    let _ = to.send(answer);
                    return;
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => return, // `to` drops: caller sees the driver gone
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            }
            if to.is_closed() {
                return;
            }
            if is_hung(hwnd) {
                let since = *hung_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= HUNG_FOR {
                    tracing::warn!(hwnd, "office window not responding; giving up on the pending request");
                    let _ = to.send(Err(OfficeError::NotResponding));
                    return;
                }
            } else {
                hung_since = None;
            }
            std::thread::sleep(POLL);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_window_is_not_hung() {
        assert!(!is_hung(0));
        assert!(!is_hung(0x7fff_fff0));
    }

    #[test]
    fn answers_are_relayed() {
        let (itx, irx) = tokio::sync::oneshot::channel();
        let (otx, orx) = tokio::sync::oneshot::channel();
        relay(0, irx, otx);
        let _ = itx.send(Err(OfficeError::Disconnected));
        assert!(matches!(orx.blocking_recv(), Ok(Err(OfficeError::Disconnected))));
    }
}
