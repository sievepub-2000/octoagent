//! The text control of a plain editor in front of the user (Notepad, WordPad, editors built on
//! Edit / RichEdit), changed live through its own window messages.
//!
//! Tested on the Windows 11 Notepad (2026-10-16): its `RichEditD2DPT` control answers
//! `EM_SETSEL` / `EM_GETSEL` / `EM_REPLACESEL` / `EM_UNDO` from another process, so the change
//! appears in the window as it is made, lands in the editor's own undo (Ctrl+Z), and needs no
//! keyboard focus — the user can keep typing elsewhere in the same document.
//!
//! Offsets: callers count characters (Unicode scalar values) of the text with `\n` line breaks.
//! The control counts UTF-16 units, with a line break as one unit (RichEdit, which stores `\r`)
//! or two (the classic Edit control, `\r\n`); the conversion is done here.

use oa_core::WindowId;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, GetWindowRect, IsWindow, IsWindowVisible, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, WM_GETTEXT, WM_GETTEXTLENGTH,
};

use crate::windows_sys::hwnd_of;

const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_SCROLLCARET: u32 = 0x00B7;
const EM_REPLACESEL: u32 = 0x00C2;
/// A window that does not answer within this long is treated as gone.
const TIMEOUT_MS: u32 = 3000;

/// Window classes of editable text controls, best first.
const CLASSES: &[&str] = &[
    "RichEditD2DPT",
    "RICHEDIT50W",
    "RichEdit50W",
    "RichEdit20W",
    "RichEdit20A",
    "Edit",
];

/// The text control of one editor window.
#[derive(Clone, Copy, Debug)]
pub struct EditCtl {
    hwnd: isize,
    /// RichEdit: a line break is one unit.
    rich: bool,
}

struct Found {
    best: Option<(usize, i64, HWND)>,
}

unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    let mut class = [0u16; 64];
    // SAFETY: writing at most `class.len()` characters into our own buffer.
    let n = unsafe { GetClassNameW(hwnd, &mut class) };
    let name = String::from_utf16_lossy(&class[..usize::try_from(n).unwrap_or(0)]);
    if let Some(rank) = CLASSES.iter().position(|c| c.eq_ignore_ascii_case(&name)) {
        let mut r = RECT::default();
        // SAFETY: reading the rectangle of a live child window into our local.
        let visible = unsafe { IsWindowVisible(hwnd).as_bool() && GetWindowRect(hwnd, &raw mut r).is_ok() };
        if visible {
            let area = i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
            // SAFETY: the pointer comes from `EditCtl::find` and points at a live `Found`.
            let found = unsafe { &mut *(lparam.0 as *mut Found) };
            // The best class wins; among equals, the largest control (the document, not a
            // search box).
            let better = match found.best {
                None => true,
                Some((r0, a0, _)) => rank < r0 || (rank == r0 && area > a0),
            };
            if better {
                found.best = Some((rank, area, hwnd));
            }
        }
    }
    true.into()
}

/// Windows 11 Notepad shows a Markdown file either as Markdown (`# Title`) or formatted (the
/// marks hidden, and then also missing from the control's text). Text tools need the Markdown
/// itself, so switch the window to its Markdown view when it shows the formatted one. The toggle
/// is the toolbar button `ContentButton`, named after the view it shows ("Markdown 语法" /
/// "Markdown syntax" versus "已编排格式" / "Formatted"). True when the view was switched.
pub fn notepad_show_markdown(top: WindowId) -> bool {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationInvokePattern, TreeScope_Descendants,
        UIA_AutomationIdPropertyId, UIA_InvokePatternId,
    };
    use windows::core::{BSTR, Interface};
    // SAFETY: COM for this thread (an already initialised apartment is fine), then documented UI
    // Automation calls on a live window; every failure ends the attempt.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(automation) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        else {
            return false;
        };
        let Ok(root) = automation.ElementFromHandle(hwnd_of(top)) else {
            return false;
        };
        let Ok(cond) = automation.CreatePropertyCondition(
            UIA_AutomationIdPropertyId,
            &VARIANT::from(BSTR::from("ContentButton")),
        ) else {
            return false;
        };
        let Ok(button) = root.FindFirst(TreeScope_Descendants, &cond) else {
            return false;
        };
        let name = button.CurrentName().map(|n| n.to_string()).unwrap_or_default();
        if name.is_empty() || name.to_lowercase().contains("markdown") {
            return false;
        }
        let Some(invoke) = button
            .GetCurrentPattern(UIA_InvokePatternId)
            .ok()
            .and_then(|p| p.cast::<IUIAutomationInvokePattern>().ok())
        else {
            return false;
        };
        let switched = invoke.Invoke().is_ok();
        if switched {
            // The view is rebuilt asynchronously.
            std::thread::sleep(std::time::Duration::from_millis(900));
        }
        switched
    }
}

impl EditCtl {
    /// The document control of the top-level window `top`, if it has one.
    pub fn find(top: WindowId) -> Option<EditCtl> {
        let parent = hwnd_of(top);
        let mut found = Found { best: None };
        // SAFETY: `found` outlives the synchronous enumeration and is only touched through this
        // pointer by the callback above.
        unsafe {
            let _ = EnumChildWindows(
                Some(parent),
                Some(visit),
                LPARAM(std::ptr::from_mut(&mut found) as isize),
            );
        }
        let (rank, _, hwnd) = found.best?;
        Some(EditCtl {
            hwnd: hwnd.0 as isize,
            rich: CLASSES[rank] != "Edit",
        })
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut core::ffi::c_void)
    }

    fn send(&self, msg: u32, wparam: usize, lparam: isize) -> Result<isize, String> {
        let hwnd = self.hwnd();
        // SAFETY: IsWindow only reads the handle table.
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return Err("the editor window was closed".into());
        }
        let mut result = 0usize;
        // SAFETY: a synchronous message with a time limit; `lparam`, when it is a pointer, points
        // at a buffer the caller keeps alive for the call. The system marshals the text of
        // WM_GETTEXT and EM_REPLACESEL across processes.
        let sent = unsafe {
            SendMessageTimeoutW(
                hwnd,
                msg,
                WPARAM(wparam),
                LPARAM(lparam),
                SMTO_ABORTIFHUNG,
                TIMEOUT_MS,
                Some(&raw mut result),
            )
        };
        if sent.0 == 0 {
            return Err("the editor is not responding".into());
        }
        Ok(result as isize)
    }

    /// The text as the control holds it (line breaks `\r\n`).
    fn raw_text(&self) -> Result<Vec<u16>, String> {
        let len = usize::try_from(self.send(WM_GETTEXTLENGTH, 0, 0)?).unwrap_or(0);
        let mut buf = vec![0u16; len + 1];
        let written = self.send(WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize)?;
        buf.truncate(usize::try_from(written).unwrap_or(0).min(len));
        Ok(buf)
    }

    /// The whole text, with `\n` line breaks.
    pub fn text(&self) -> Result<String, String> {
        let raw = String::from_utf16_lossy(&self.raw_text()?);
        Ok(raw.replace("\r\n", "\n").replace('\r', "\n"))
    }

    /// Control offset of character `at` of `text` (`\n` breaks).
    fn unit_of(&self, text: &str, at: usize) -> usize {
        text.chars()
            .take(at)
            .map(|c| match c {
                '\n' if !self.rich => 2,
                c => c.len_utf16(),
            })
            .sum()
    }

    /// Character offset in `text` of control offset `unit`.
    fn char_of(&self, text: &str, unit: usize) -> usize {
        let mut u = 0;
        for (i, c) in text.chars().enumerate() {
            if u >= unit {
                return i;
            }
            u += match c {
                '\n' if !self.rich => 2,
                c => c.len_utf16(),
            };
        }
        text.chars().count()
    }

    /// The selection as character offsets into [`EditCtl::text`]; `None` past 65535 units, where
    /// the packed answer of `EM_GETSEL` no longer fits.
    pub fn selection(&self, text: &str) -> Option<(usize, usize)> {
        let packed = self.send(EM_GETSEL, 0, 0).ok()? as u32;
        let (lo, hi) = ((packed & 0xFFFF) as usize, (packed >> 16) as usize);
        if self.unit_of(text, text.chars().count()) > 0xFFFF {
            return None;
        }
        Some((self.char_of(text, lo), self.char_of(text, hi)))
    }

    /// Select characters `start..end` of `text`.
    pub fn select(&self, text: &str, start: usize, end: usize) -> Result<(), String> {
        let (a, b) = (self.unit_of(text, start), self.unit_of(text, end));
        self.send(EM_SETSEL, a, b as isize).map(drop)
    }

    /// Replace the selection with `text` as one step of the editor's own undo.
    pub fn replace_selection(&self, text: &str) -> Result<(), String> {
        let native = if self.rich {
            text.replace("\r\n", "\n").replace('\n', "\r")
        } else {
            text.replace("\r\n", "\n").replace('\n', "\r\n")
        };
        let wide: Vec<u16> = native.encode_utf16().chain(std::iter::once(0)).collect();
        self.send(EM_REPLACESEL, 1, wide.as_ptr() as isize).map(drop)
    }

    /// Scroll the caret into view.
    pub fn scroll_to_caret(&self) {
        let _ = self.send(EM_SCROLLCARET, 0, 0);
    }
}
