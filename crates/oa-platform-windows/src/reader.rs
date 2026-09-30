//! Reading text out of a window that has no object model (Notepad, WordPad, editors…).
//!
//! This is Microsoft's own answer to "read the text of an arbitrary application": **UI
//! Automation**. Three documented routes are tried in order, because Windows' own text controls
//! do not all expose the same one:
//!
//! 1. `TextPattern` (`UIA_TextPatternId`) → `DocumentRange().GetText(-1)`. This is what modern
//!    Notepad (the XAML one on Windows 11), WordPad's RichEdit and most editors implement, and it
//!    is the only route that also yields the selection.
//! 2. `ValuePattern` (`UIA_ValuePatternId`) → `CurrentValue`. Classic single-control editors
//!    (the Windows 10 Notepad EDIT control) expose their whole contents this way.
//! 3. `WM_GETTEXT` on the focused child control. The last resort for old dialogs that implement
//!    no pattern at all; it is a plain window message, so it never fails for an EDIT control.
//!
//! Route 1 is attempted on the element under the window *and* on its focused descendant: Notepad's
//! top-level element carries no text pattern, the edit control inside it does.
//!
//! Threading: every call here initialises COM as a multi-threaded apartment, so the reader must be
//! driven from a worker thread, never the UI thread. That is deliberate — a document read can take
//! seconds on a large file and the panel has to stay responsive (and show progress) meanwhile.

use oa_core::WindowId;
use oa_platform::{AccessibilityReader, PResult, PlatformError, TextSnapshot};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern, IUIAutomationValuePattern,
    TreeScope_Descendants, UIA_IsTextPatternAvailablePropertyId, UIA_IsValuePatternAvailablePropertyId,
    UIA_TextPatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETTEXT, WM_GETTEXTLENGTH,
};
use windows::core::Interface;

use crate::windows_sys::hwnd_of;

/// UI Automation text reading.
#[derive(Clone, Copy, Debug, Default)]
pub struct WinReader;

/// Initialises COM for the current thread and uninitialises it on drop.
///
/// `CoInitializeEx` returning `RPC_E_CHANGED_MODE` means the thread already belongs to a different
/// apartment; that is not an error for us (UI Automation works either way), but in that case we
/// must **not** call `CoUninitialize`, or we would unbalance whoever set the apartment up.
struct ComGuard {
    owned: bool,
}

impl ComGuard {
    fn new() -> ComGuard {
        // SAFETY: initialising COM on this thread; the HRESULT tells us whether we own it.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComGuard { owned: hr.is_ok() }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }
}

impl AccessibilityReader for WinReader {
    fn document_text(&self, id: WindowId, limit_chars: usize) -> PResult<Option<TextSnapshot>> {
        let hwnd = hwnd_of(id);
        let _com = ComGuard::new();

        // SAFETY: CoCreateInstance with the documented UI Automation class; failure is reported.
        let automation: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| PlatformError::Os(format!("UI Automation is unavailable: {e}")))?;

        // SAFETY: the handle is validated by UI Automation itself, which returns an error for a
        // window that no longer exists.
        let element =
            unsafe { automation.ElementFromHandle(hwnd) }.map_err(|_| PlatformError::WindowGone(id))?;

        // Route 1 / 2 on the window itself. A top-level window rarely carries the text directly,
        // but Win32 dialogs that are a single control do.
        if let Some(snapshot) = read_element(&element, limit_chars) {
            return Ok(Some(snapshot));
        }
        // The usual case: the text lives on a descendant. Ask UI Automation for the first
        // descendant that actually implements the pattern rather than guessing at the tree shape —
        // that is the one call that works for the Win32 Notepad, WordPad's RichEdit and the XAML
        // Notepad on Windows 11 alike.
        if let Some(snapshot) = descendant_text(&automation, &element, limit_chars) {
            return Ok(Some(snapshot));
        }
        // Route 3, on the edit control — never on the top-level window, whose WM_GETTEXT answers
        // with the title bar instead of the document.
        Ok(edit_child(hwnd).and_then(|child| window_message_text(child, limit_chars)))
    }
}

/// Find the first descendant that implements `TextPattern`, then the first with `ValuePattern`.
///
/// Searching by "does this element support the pattern" is what the UI Automation documentation
/// recommends, and it is the only approach that survives the differences between the classic Win32
/// editors and the XAML ones: there is no fixed place in the tree where the text lives.
fn descendant_text(
    automation: &IUIAutomation,
    root: &IUIAutomationElement,
    limit_chars: usize,
) -> Option<TextSnapshot> {
    for property in [
        UIA_IsTextPatternAvailablePropertyId,
        UIA_IsValuePatternAvailablePropertyId,
    ] {
        // SAFETY: building a property condition from a documented property id and a VARIANT of
        // the matching type (VT_BOOL).
        let Ok(condition) = (unsafe { automation.CreatePropertyCondition(property, &VARIANT::from(true)) })
        else {
            continue;
        };
        // SAFETY: searching the live subtree; a missing match returns an error or a null element.
        let Ok(found) = (unsafe { root.FindFirst(TreeScope_Descendants, &condition) }) else {
            continue;
        };
        if let Some(snapshot) = read_element(&found, limit_chars) {
            return Some(snapshot);
        }
    }
    None
}

/// The editable child control of a classic Win32 editor (`Edit`, `RichEdit…`).
///
/// Returns `None` for windows that have no such child — a modern XAML editor, for instance, where
/// the UI Automation routes above are the only ones that work anyway.
fn edit_child(parent: HWND) -> Option<HWND> {
    let mut found: Option<HWND> = None;
    // SAFETY: `found` outlives the enumeration, which is synchronous, and is only touched by the
    // callback below through this pointer.
    unsafe {
        let _ = EnumChildWindows(
            Some(parent),
            Some(collect_edit),
            LPARAM(std::ptr::from_mut(&mut found) as isize),
        );
    }
    found
}

unsafe extern "system" fn collect_edit(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    let mut class = [0u16; 64];
    // SAFETY: writing at most `class.len()` characters into our own buffer.
    let n = unsafe { GetClassNameW(hwnd, &mut class) };
    let name = String::from_utf16_lossy(&class[..usize::try_from(n).unwrap_or(0)]);
    // "Edit" is Notepad; "RichEdit20W" / "RichEdit50W" are WordPad and most rich editors.
    if name == "Edit" || name.starts_with("RichEdit") {
        // SAFETY: the pointer comes from `edit_child` above and points at a live Option<HWND>.
        unsafe { *(lparam.0 as *mut Option<HWND>) = Some(hwnd) };
        return false.into(); // stop at the first one
    }
    true.into()
}

/// Try `TextPattern`, then `ValuePattern`, on one element.
fn read_element(element: &IUIAutomationElement, limit_chars: usize) -> Option<TextSnapshot> {
    if let Some(snapshot) = text_pattern(element, limit_chars) {
        return Some(snapshot);
    }
    value_pattern(element, limit_chars)
}

/// Route 1: `TextPattern.DocumentRange().GetText()` plus the current selection.
fn text_pattern(element: &IUIAutomationElement, limit_chars: usize) -> Option<TextSnapshot> {
    // SAFETY: querying a documented pattern; an element without it returns an error or null.
    let pattern = unsafe { element.GetCurrentPattern(UIA_TextPatternId) }.ok()?;
    let pattern: IUIAutomationTextPattern = pattern.cast().ok()?;
    // SAFETY: the document range of a live text pattern.
    let range = unsafe { pattern.DocumentRange() }.ok()?;
    // `GetText(-1)` means "no limit"; we cap afterwards so `truncated` reflects the real length.
    // SAFETY: reading the range's text into a BSTR owned by the returned value.
    let text = unsafe { range.GetText(-1) }.ok()?.to_string();
    if text.is_empty() {
        // An empty document is a legitimate answer, but so is "this pattern is a dead end" — the
        // caller can still fall through to the other routes, which is the more useful behaviour.
        return None;
    }
    let selection = selection_text(&pattern);
    Some(cap(text, selection, limit_chars))
}

/// Selected text, when the control reports a selection at all.
fn selection_text(pattern: &IUIAutomationTextPattern) -> Option<String> {
    // SAFETY: GetSelection is documented to fail on controls that do not support selection.
    let ranges = unsafe { pattern.GetSelection() }.ok()?;
    // SAFETY: Length / GetElement on the returned array.
    let count = unsafe { ranges.Length() }.ok()?;
    if count == 0 {
        return None;
    }
    // SAFETY: index 0 is in range because count > 0.
    let first = unsafe { ranges.GetElement(0) }.ok()?;
    // SAFETY: reading the selected range's text.
    let text = unsafe { first.GetText(-1) }.ok()?.to_string();
    (!text.is_empty()).then_some(text)
}

/// Route 2: `ValuePattern.CurrentValue` — the whole contents of a single-control editor.
fn value_pattern(element: &IUIAutomationElement, limit_chars: usize) -> Option<TextSnapshot> {
    // SAFETY: querying a documented pattern.
    let pattern = unsafe { element.GetCurrentPattern(UIA_ValuePatternId) }.ok()?;
    let pattern: IUIAutomationValuePattern = pattern.cast().ok()?;
    // SAFETY: reading the pattern's current value.
    let text = unsafe { pattern.CurrentValue() }.ok()?.to_string();
    (!text.is_empty()).then(|| cap(text, None, limit_chars))
}

/// Route 3: ask the window for its text with `WM_GETTEXT`.
///
/// Returns `None` rather than an empty snapshot when the window reports no text, so the caller can
/// tell "nothing readable here" from "an empty document".
fn window_message_text(hwnd: HWND, limit_chars: usize) -> Option<TextSnapshot> {
    // A window that has stopped answering must not hang the reading thread (and with it the
    // panel's locked composer): the message is sent with a time limit.
    let ask = |msg: u32, wparam: Option<WPARAM>, lparam: Option<LPARAM>| -> Option<isize> {
        let mut result = 0usize;
        // SAFETY: `lparam`, when given, points at a buffer that outlives this synchronous call;
        // `result` is our own local.
        let sent = unsafe {
            SendMessageTimeoutW(
                hwnd,
                msg,
                wparam.unwrap_or_default(),
                lparam.unwrap_or_default(),
                SMTO_ABORTIFHUNG,
                2000,
                Some(&raw mut result),
            )
        };
        (sent.0 != 0).then_some(result as isize)
    };
    let len = usize::try_from(ask(WM_GETTEXTLENGTH, None, None)?).ok()?;
    if len == 0 {
        return None;
    }
    // +1 for the terminating NUL the message always writes.
    let mut buf = vec![0u16; len + 1];
    let wparam = WPARAM(buf.len());
    let lparam = LPARAM(buf.as_mut_ptr() as isize);
    // `wparam` is the buffer size in characters and `lparam` points at a buffer of exactly that
    // size, which is what WM_GETTEXT requires.
    let written = ask(WM_GETTEXT, Some(wparam), Some(lparam))?;
    let written = usize::try_from(written).unwrap_or(0).min(len);
    if written == 0 {
        return None;
    }
    let text = String::from_utf16_lossy(&buf[..written]);
    Some(cap(text, None, limit_chars))
}

/// Cap a snapshot at `limit_chars` characters, marking it truncated when it was cut.
///
/// The cut is on a character boundary, never inside a code point.
fn cap(text: String, selection: Option<String>, limit_chars: usize) -> TextSnapshot {
    if limit_chars == 0 || text.chars().count() <= limit_chars {
        return TextSnapshot {
            text,
            selection,
            truncated: false,
        };
    }
    let cut: String = text.chars().take(limit_chars).collect();
    TextSnapshot {
        text: cut,
        selection,
        truncated: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capping_cuts_on_a_character_boundary_and_flags_it() {
        let snap = cap("一二三四五".into(), None, 3);
        assert_eq!(snap.text, "一二三");
        assert!(snap.truncated);
        let whole = cap("abc".into(), Some("b".into()), 10);
        assert_eq!((whole.text.as_str(), whole.truncated), ("abc", false));
        assert_eq!(whole.selection.as_deref(), Some("b"));
        // A limit of 0 means "no limit", matching the rest of the platform layer.
        assert!(!cap("abc".into(), None, 0).truncated);
    }

    #[test]
    fn reading_a_dead_window_reports_it_rather_than_panicking() {
        let err = WinReader.document_text(WindowId(0), 100);
        assert!(err.is_err(), "a window that does not exist cannot be read");
    }
}
