//! System-wide shortcuts (`RegisterHotKey`) on a thread of their own with a message loop; a
//! press calls back with the shortcut's id. Dropping [`Hotkeys`] unregisters them.

use std::sync::mpsc;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY, WM_QUIT, WM_USER,
};

use crate::shortcut::Shortcut;

/// Registered shortcuts; they stay registered while this lives.
pub struct Hotkeys {
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Hotkeys {
    /// Registers `shortcuts` (id, shortcut) and calls `on_press(id)` from the hotkey thread.
    /// Returns the ids another program already holds.
    pub fn start(
        shortcuts: Vec<(i32, Shortcut)>,
        on_press: impl Fn(i32) + Send + 'static,
    ) -> Result<(Hotkeys, Vec<i32>), String> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("oa-hotkeys".into())
            .spawn(move || {
                // SAFETY: plain query of this thread's id.
                let me = unsafe { GetCurrentThreadId() };
                let mut taken = Vec::new();
                for (id, s) in &shortcuts {
                    let mut mods = MOD_NOREPEAT;
                    for (on, m) in [
                        (s.ctrl, MOD_CONTROL),
                        (s.alt, MOD_ALT),
                        (s.shift, MOD_SHIFT),
                        (s.win, MOD_WIN),
                    ] {
                        if on {
                            mods = HOT_KEY_MODIFIERS(mods.0 | m.0);
                        }
                    }
                    // SAFETY: registers for this thread's message queue (no window).
                    if unsafe { RegisterHotKey(None, *id, mods, s.vk) }.is_err() {
                        taken.push(*id);
                    }
                }
                let mut msg = MSG::default();
                // A thread only has a message queue once it has asked for a message; without one
                // the WM_QUIT posted by a quick `drop` is lost and the join below would wait for
                // ever.
                // SAFETY: peeks this thread's own queue without removing anything.
                let _ = unsafe { PeekMessageW(&raw mut msg, None, WM_USER, WM_USER, PM_NOREMOVE) };
                let _ = ready_tx.send((me, taken));
                // SAFETY: standard message loop on this thread; ends at WM_QUIT (or an error).
                while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.as_bool() {
                    if msg.message == WM_HOTKEY {
                        on_press(i32::try_from(msg.wParam.0).unwrap_or(-1));
                    }
                }
                for (id, _) in &shortcuts {
                    // SAFETY: undoes this thread's own registration.
                    let _ = unsafe { UnregisterHotKey(None, *id) };
                }
            })
            .map_err(|e| format!("hotkey thread: {e}"))?;
        let (thread_id, taken) = ready_rx
            .recv()
            .map_err(|_| "the hotkey thread stopped".to_owned())?;
        Ok((
            Hotkeys {
                thread_id,
                thread: Some(thread),
            },
            taken,
        ))
    }
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        // SAFETY: asks the hotkey thread's message loop to end.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
