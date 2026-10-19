//! Keyboard injection and user-activity monitoring (§9.4).
//!
//! Injection is the *fallback* channel: Office documents are normally written through the object
//! model, which does not steal focus. `monitor_user` powers "pause as soon as the user types",
//! so it must ignore our own injected events (`LLKHF_INJECTED` / `LLMHF_INJECTED`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oa_core::WindowId;
use oa_platform::{Input, PResult, PlatformError, UserActivity, WatchHandle, WindowSystem};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, WaitForInputIdle,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput, VIRTUAL_KEY,
    VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
    WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN,
};

use crate::windows_sys::{WinWindows, hwnd_of};

/// Windows implementation of [`Input`].
#[derive(Clone, Copy, Debug, Default)]
pub struct WinInput;

/// True when `target` is the foreground window (so typing already lands in it).
fn is_foreground(target: WindowId) -> bool {
    // SAFETY: GetForegroundWindow takes no arguments and returns a handle we only compare.
    let front = unsafe { GetForegroundWindow() };
    !front.0.is_null() && front == hwnd_of(target)
}

/// How long to wait for a window to actually take the focus after being raised.
///
/// Generous enough for a busy application to process the activation, short enough that a window
/// which refuses the focus (a modal dialog is up, say) is reported rather than hung on.
const FOCUS_HANDOVER_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(400);

/// Block until `target` is the foreground window, or the timeout expires.
///
/// Returns whether the target ended up in front. Polling is the only option: the activation is
/// delivered as a message to the *target's* thread, so there is nothing on this side to wait on.
fn wait_for_foreground(target: WindowId, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if is_foreground(target) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    is_foreground(target)
}

/// Floor on the settle time after an activation, for applications that never report idle.
const ACTIVATION_SETTLE: std::time::Duration = std::time::Duration::from_millis(120);

/// Wait for a freshly activated window to finish processing its activation.
///
/// `WaitForInputIdle` is the documented "the application is ready for input" signal: it returns as
/// soon as the target's input queue is empty. It is unavailable for some processes (it fails for
/// console applications and when the handle cannot be opened), so a short fixed delay backs it up.
fn settle_after_activation(target: WindowId) {
    let mut pid = 0u32;
    // SAFETY: writes the owning process id of a live window into our local.
    unsafe { GetWindowThreadProcessId(hwnd_of(target), Some(&raw mut pid)) };
    if pid != 0 {
        // SAFETY: opening the target process for the two rights WaitForInputIdle needs; a failure
        // just means we fall back to the fixed delay below.
        let opened = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) };
        if let Ok(handle) = opened {
            // SAFETY: `handle` is a live process handle; the call is bounded by the timeout.
            unsafe { WaitForInputIdle(handle, 200) };
            // SAFETY: closing the handle we just opened.
            unsafe {
                let _ = CloseHandle(handle);
            };
        }
    }
    std::thread::sleep(ACTIVATION_SETTLE);
}

/// Build the `INPUT` sequence for one text (UTF-16 units, surrogate pairs split, `\n` → Return).
pub fn unicode_inputs(text: &str) -> Vec<INPUT> {
    let mut out = Vec::with_capacity(text.len() * 2);
    let mut push = |vk: VIRTUAL_KEY, scan: u16, flags: u32| {
        out.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    };
    for ch in text.chars() {
        if ch == '\n' || ch == '\r' {
            if ch == '\r' {
                continue; // CRLF produces a single Return
            }
            push(VK_RETURN, 0, 0);
            push(VK_RETURN, 0, KEYEVENTF_KEYUP.0);
            continue;
        }
        let mut buf = [0u16; 2];
        for unit in ch.encode_utf16(&mut buf) {
            push(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE.0);
            push(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE.0 | KEYEVENTF_KEYUP.0);
        }
    }
    out
}

impl Input for WinInput {
    fn type_text(&self, target: WindowId, text: &str) -> PResult<()> {
        if text.is_empty() {
            return Ok(());
        }
        // Typing goes to whatever has focus, so the target must be in front — but only claim the
        // foreground when it is not already there: live writing calls this many times per second,
        // and repeatedly forcing the foreground would fight the user for focus.
        if !is_foreground(target) {
            WinWindows.bring_to_front(target)?;
            // `SetForegroundWindow` only *posts* the activation: it returns before the target owns
            // the focus. Typing immediately would send the first characters to whoever still has
            // it — the panel — and they would be lost. Wait for the switch to actually happen.
            if !wait_for_foreground(target, FOCUS_HANDOVER_TIMEOUT) {
                return Err(PlatformError::Os(
                    "the document window did not take the keyboard focus".into(),
                ));
            }
            // Owning the focus is not the same as being ready for it. An editor restores its
            // caret and selection while activating, and characters typed during that window end
            // up scrambled — the ones that arrive before the restore sit at the old caret, the
            // rest at the restored one. Let the target finish processing its activation first.
            settle_after_activation(target);
        }
        let inputs = unicode_inputs(text);
        // SAFETY: `inputs` is a live slice of correctly initialized INPUT structs and the size
        // argument matches the struct the API expects.
        let sent = unsafe { SendInput(&inputs, i32::try_from(size_of::<INPUT>()).unwrap_or(40)) };
        if sent as usize == inputs.len() {
            Ok(())
        } else {
            Err(PlatformError::Os(format!(
                "SendInput sent {sent}/{} events",
                inputs.len()
            )))
        }
    }

    fn monitor_user(
        &self,
        target_pid: u32,
        sink: Box<dyn Fn(UserActivity) + Send + Sync>,
    ) -> PResult<WatchHandle> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<u32>();
        let sink: Arc<dyn Fn(UserActivity) + Send + Sync> = Arc::from(sink);
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("oa-input-watch".into())
            .spawn(move || hook_thread(target_pid, sink, &thread_stop, &tx))
            .map_err(|e| PlatformError::Os(format!("spawn hook thread: {e}")))?;
        let thread_id = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or(0);
        Ok(WatchHandle(Box::new(HookGuard {
            stop,
            thread_id,
            thread: Some(thread),
        })))
    }

    fn ime_composing(&self) -> bool {
        use windows::Win32::UI::Input::Ime::{
            GCS_COMPSTR, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext,
        };
        // SAFETY: the IMM context is released right after the query; a null context is handled.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return false;
            }
            let ctx = ImmGetContext(hwnd);
            if ctx.0.is_null() {
                return false;
            }
            let len = ImmGetCompositionStringW(ctx, GCS_COMPSTR, None, 0);
            let _ = ImmReleaseContext(hwnd, ctx);
            len > 0
        }
    }
}

/// State shared with the low-level hook callbacks (they are plain `extern "system"` functions).
struct HookState {
    pid: u32,
    sink: Arc<dyn Fn(UserActivity) + Send + Sync>,
}

thread_local! {
    static HOOK_STATE: std::cell::RefCell<Option<HookState>> = const { std::cell::RefCell::new(None) };
}

/// Report an activity when the foreground window belongs to the watched process.
fn report(kind: UserActivity) {
    HOOK_STATE.with(|s| {
        if let Some(state) = s.borrow().as_ref() {
            // SAFETY: reads the foreground window handle.
            let hwnd = unsafe { GetForegroundWindow() };
            if hwnd.0.is_null() {
                return;
            }
            let mut pid = 0u32;
            // SAFETY: writes one u32 into our local.
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&raw mut pid))
            };
            if pid == state.pid {
                (state.sink)(kind);
            }
        }
    });
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && (wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN) {
        // SAFETY: for `code >= 0` the OS guarantees `lparam` points at a KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if info.flags & LLKHF_INJECTED == windows::Win32::UI::WindowsAndMessaging::KBDLLHOOKSTRUCT_FLAGS(0) {
            report(UserActivity::Key);
        }
    }
    // SAFETY: passing the event on is required by the hook contract.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        if matches!(
            msg,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_MOUSEWHEEL
        ) {
            // SAFETY: for `code >= 0` the OS guarantees `lparam` points at a MSLLHOOKSTRUCT.
            let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            if info.flags & LLMHF_INJECTED == 0 {
                report(UserActivity::Mouse);
            }
        }
    }
    // SAFETY: hook contract, as above.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Owns the two hooks and pumps messages until the guard is dropped.
fn hook_thread(
    pid: u32,
    sink: Arc<dyn Fn(UserActivity) + Send + Sync>,
    stop: &AtomicBool,
    tx: &std::sync::mpsc::Sender<u32>,
) {
    HOOK_STATE.with(|s| *s.borrow_mut() = Some(HookState { pid, sink }));
    // SAFETY: installing WH_*_LL hooks requires a null module handle and thread id 0
    // (system-wide, delivered to this thread because it owns a message loop).
    let hooks = unsafe {
        (
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), None, 0),
            SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0),
        )
    };
    let mut msg = MSG::default();
    // A thread only has a message queue once it has asked for a message. Without one, the WM_QUIT
    // a quickly dropped guard posts is lost and its join would wait for ever.
    // SAFETY: peeks this thread's own queue without removing anything.
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::PeekMessageW(
            &raw mut msg,
            None,
            windows::Win32::UI::WindowsAndMessaging::WM_USER,
            windows::Win32::UI::WindowsAndMessaging::WM_USER,
            windows::Win32::UI::WindowsAndMessaging::PM_NOREMOVE,
        )
    };
    // SAFETY: no arguments.
    let _ = tx.send(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() });

    // SAFETY: GetMessageW writes into our MSG; it returns 0 on WM_QUIT and -1 on error.
    while !stop.load(Ordering::Relaxed) && unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 > 0 {}

    for h in [hooks.0, hooks.1].into_iter().flatten() {
        // SAFETY: unhooking a hook this thread installed.
        let _ = unsafe { UnhookWindowsHookEx(h) };
    }
    HOOK_STATE.with(|s| *s.borrow_mut() = None);
    let _: Result<HHOOK, _> = hooks.0;
}

/// Dropping this stops the hook thread (`WM_QUIT` wakes `GetMessageW`).
struct HookGuard {
    stop: Arc<AtomicBool>,
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if self.thread_id != 0 {
            // SAFETY: posts a quit message to the hook thread's queue.
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Paste the clipboard into `target` with Ctrl+V: the window is brought to the front first (a
/// picture into Paint, `paint.draw`).
pub fn paste_into(target: WindowId) -> Result<(), String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;
    if !is_foreground(target) {
        WinWindows.bring_to_front(target).map_err(|e| e.to_string())?;
        if !wait_for_foreground(target, FOCUS_HANDOVER_TIMEOUT) {
            return Err("the window did not come to the front".into());
        }
        settle_after_activation(target);
    }
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let v = VIRTUAL_KEY(u16::from(b'V'));
    let inputs = [
        key(VK_CONTROL, false),
        key(v, false),
        key(v, true),
        key(VK_CONTROL, true),
    ];
    // SAFETY: `inputs` is a live array of initialized keyboard INPUTs; the size matches.
    let sent = unsafe { SendInput(&inputs, i32::try_from(size_of::<INPUT>()).unwrap_or(40)) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        Err(format!("SendInput sent {sent}/{} events", inputs.len()))
    }
}

/// Set the keyboard focus to `target` without changing the foreground window (used before
/// object-model writes that need a caret, e.g. `Selection.TypeText` in Word).
pub fn focus_window(target: WindowId) {
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    let hwnd: HWND = hwnd_of(target);
    // SAFETY: SetFocus on a live handle owned by another thread simply fails and returns null.
    unsafe {
        let _ = SetFocus(Some(hwnd));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_produces_two_events_per_character() {
        let inputs = unicode_inputs("ab");
        assert_eq!(inputs.len(), 4);
        // SAFETY: the union always holds `ki` for INPUT_KEYBOARD, which is what we built.
        let first = unsafe { inputs[0].Anonymous.ki };
        assert_eq!(first.wScan, u16::from(b'a'));
        assert_eq!(first.dwFlags.0 & KEYEVENTF_UNICODE.0, KEYEVENTF_UNICODE.0);
    }

    #[test]
    fn surrogate_pairs_are_split_and_newlines_use_return() {
        assert_eq!(unicode_inputs("😀").len(), 4, "two UTF-16 units, down+up each");
        let nl = unicode_inputs("\r\n");
        assert_eq!(nl.len(), 2, "CRLF collapses into one Return down+up");
        // SAFETY: see above.
        assert_eq!(unsafe { nl[0].Anonymous.ki.wVk }, VK_RETURN);
    }

    #[test]
    fn chinese_text_keeps_one_unit_per_character() {
        assert_eq!(unicode_inputs("你好").len(), 4);
    }

    #[test]
    fn empty_text_produces_nothing() {
        assert!(unicode_inputs("").is_empty());
    }

    /// Installs the real hooks for a moment; only checks that setup and teardown are clean.
    #[test]
    #[ignore = "installs system-wide hooks"]
    fn monitor_starts_and_stops() {
        let handle = WinInput
            .monitor_user(std::process::id(), Box::new(|_| {}))
            .expect("monitor");
        std::thread::sleep(std::time::Duration::from_millis(200));
        drop(handle);
    }
}
