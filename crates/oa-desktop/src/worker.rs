//! The UI Automation worker: one thread owns COM (multi-threaded apartment), the automation object
//! and the elements of the current snapshot — COM element pointers never leave it. Callers send a
//! command and wait for the reply, so every call can come from any thread.

#![allow(unsafe_code)] // UI Automation, GDI and SendInput are unsafe FFI; each block says why it is sound.

use std::sync::mpsc::{self, Sender};

use oa_core::{WindowId, WindowRef};
use oa_platform::{Input, WindowFilter, WindowSystem};
use oa_platform_windows::{WinInput, WinWindows};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDC, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
    IUIAutomationValuePattern, ToggleState_On, TreeScope_Descendants, UIA_ExpandCollapsePatternId,
    UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId, UIA_SelectionItemPatternId,
    UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::Controls::{EM_REPLACESEL, EM_SETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindowRect, IsWindow,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SendMessageW, WM_GETTEXT,
    WM_GETTEXTLENGTH, WM_SETTEXT,
};
use windows_core::BSTR;

use crate::model::{self, Action, Element, Snapshot};

/// Elements listed per snapshot, and elements looked at to find them.
const MAX_ELEMENTS: usize = 200;
const MAX_SCANNED: i32 = 4_000;
/// Characters of an input's value shown in a snapshot.
const VALUE_CHARS: usize = 80;

/// How `desktop.type` puts text in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeMode {
    Replace,
    Append,
}

type Reply<T> = Sender<Result<T, String>>;

enum Cmd {
    Windows(Reply<Vec<WindowRef>>),
    Snapshot(u64, Reply<Snapshot>),
    Act(String, Action, Reply<String>),
    Type {
        token: String,
        text: String,
        mode: TypeMode,
        foreground: bool,
        reply: Reply<String>,
    },
    Capture(u64, Reply<(u32, u32, Vec<u8>)>),
}

/// Handle to the UI Automation worker thread; cheap to share.
pub struct Desktop {
    tx: Sender<Cmd>,
}

impl Default for Desktop {
    fn default() -> Self {
        Self::start()
    }
}

impl Desktop {
    /// Starts the worker thread (it ends when the last handle is dropped).
    #[must_use]
    pub fn start() -> Desktop {
        let (tx, rx) = mpsc::channel::<Cmd>();
        let _ = std::thread::Builder::new()
            .name("oa-desktop".into())
            .spawn(move || {
                // SAFETY: this thread's own COM apartment, for its whole life.
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let mut worker = Worker::default();
                while let Ok(cmd) = rx.recv() {
                    worker.handle(cmd);
                }
            });
        Desktop { tx }
    }

    fn ask<T>(&self, make: impl FnOnce(Reply<T>) -> Cmd) -> Result<T, String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(make(reply))
            .map_err(|_| "the desktop worker stopped".to_owned())?;
        rx.recv().map_err(|_| "the desktop worker stopped".to_owned())?
    }

    /// Top-level windows the agent may look at (not OctoAgent's own).
    pub fn windows(&self) -> Result<Vec<WindowRef>, String> {
        self.ask(Cmd::Windows)
    }

    /// Reads a window; its tokens replace the previous snapshot's.
    pub fn snapshot(&self, window: u64) -> Result<Snapshot, String> {
        self.ask(|r| Cmd::Snapshot(window, r))
    }

    /// Does `action` on the element `token` names.
    pub fn act(&self, token: &str, action: Action) -> Result<String, String> {
        self.ask(|r| Cmd::Act(token.to_owned(), action, r))
    }

    /// Puts `text` into the element `token` names; in the background unless `foreground`.
    pub fn type_text(
        &self,
        token: &str,
        text: &str,
        mode: TypeMode,
        foreground: bool,
    ) -> Result<String, String> {
        self.ask(|reply| Cmd::Type {
            token: token.to_owned(),
            text: text.to_owned(),
            mode,
            foreground,
            reply,
        })
    }

    /// The window's pixels (RGBA), drawn by the window itself even when covered.
    pub fn capture(&self, window: u64) -> Result<(u32, u32, Vec<u8>), String> {
        self.ask(|r| Cmd::Capture(window, r))
    }
}

#[derive(Default)]
struct Worker {
    automation: Option<IUIAutomation>,
    generation: u64,
    window: u64,
    elements: Vec<IUIAutomationElement>,
}

fn hwnd(window: u64) -> HWND {
    HWND(window as usize as *mut core::ffi::c_void)
}

fn text(b: windows_core::Result<BSTR>) -> String {
    b.map(|s| s.to_string())
        .unwrap_or_default()
        .replace(['\r', '\n'], " ")
        .trim()
        .to_owned()
}

fn clip(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        out.push('…');
    }
    out
}

/// Office goes through its object model, never through the screen.
fn refuse_office(w: &WindowRef) -> Result<(), String> {
    if w.app.has_object_model() {
        Err(format!(
            "“{}” is an Office window: use the document tools (document.read / document.edit) instead",
            w.title
        ))
    } else {
        Ok(())
    }
}

impl Worker {
    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Windows(r) => {
                let _ = r.send(Self::windows());
            }
            Cmd::Snapshot(w, r) => {
                let _ = r.send(self.snapshot(w));
            }
            Cmd::Act(t, a, r) => {
                let _ = r.send(self.act(&t, a));
            }
            Cmd::Type {
                token,
                text,
                mode,
                foreground,
                reply,
            } => {
                let _ = reply.send(self.type_text(&token, &text, mode, foreground));
            }
            Cmd::Capture(w, r) => {
                let _ = r.send(Self::capture(w));
            }
        }
    }

    fn automation(&mut self) -> Result<IUIAutomation, String> {
        if let Some(a) = &self.automation {
            return Ok(a.clone());
        }
        // SAFETY: documented UI Automation class on this MTA thread.
        let a: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("UI Automation is unavailable: {e}"))?;
        self.automation = Some(a.clone());
        Ok(a)
    }

    fn windows() -> Result<Vec<WindowRef>, String> {
        WinWindows
            .enumerate(&WindowFilter {
                exclude_pid: Some(std::process::id()),
                min_size: 80,
                office_only: false,
            })
            .map_err(|e| e.to_string())
    }

    fn describe(window: u64) -> Result<WindowRef, String> {
        // SAFETY: IsWindow only checks the handle.
        if !unsafe { IsWindow(Some(hwnd(window))) }.as_bool() {
            return Err(format!(
                "window {window} no longer exists; list windows with desktop.snapshot"
            ));
        }
        WinWindows.describe(WindowId(window)).map_err(|e| e.to_string())
    }

    fn snapshot(&mut self, window: u64) -> Result<Snapshot, String> {
        let info = Self::describe(window)?;
        refuse_office(&info)?;
        let automation = self.automation()?;
        // SAFETY: UI Automation validates the handle and reports a dead window as an error.
        let root = unsafe { automation.ElementFromHandle(hwnd(window)) }
            .map_err(|e| format!("reading the window: {e}"))?;
        // SAFETY: plain condition construction on a live automation object.
        let condition = unsafe {
            let on_screen =
                automation.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false));
            let enabled = automation.CreatePropertyCondition(UIA_IsEnabledPropertyId, &VARIANT::from(true));
            match (on_screen, enabled) {
                (Ok(a), Ok(b)) => automation.CreateAndCondition(&a, &b),
                _ => automation.CreateTrueCondition(),
            }
        }
        .map_err(|e| e.to_string())?;
        // SAFETY: a subtree search on a live element.
        let found = unsafe { root.FindAll(TreeScope_Descendants, &condition) }.map_err(|e| e.to_string())?;
        // SAFETY: reading the array's length.
        let count = unsafe { found.Length() }.unwrap_or(0).min(MAX_SCANNED);
        let mut elements = Vec::new();
        let mut kept = Vec::new();
        for i in 0..count {
            // SAFETY: index within Length.
            let Ok(el) = (unsafe { found.GetElement(i) }) else {
                continue;
            };
            // SAFETY: property reads on a live element; failures skip the element.
            let Some(role) = (unsafe { el.CurrentControlType() })
                .ok()
                .and_then(|t| model::role(t.0))
            else {
                continue;
            };
            // SAFETY: as above.
            let rect = unsafe { el.CurrentBoundingRectangle() }.unwrap_or_default();
            if rect.right <= rect.left || rect.bottom <= rect.top {
                continue;
            }
            // SAFETY: as above.
            let name = clip(&text(unsafe { el.CurrentName() }), VALUE_CHARS);
            let mut actions = Vec::new();
            // SAFETY: pattern queries; an unsupported pattern is an error and simply absent.
            unsafe {
                if el
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .is_ok()
                {
                    actions.push("invoke".to_owned());
                }
                if el
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .is_ok()
                {
                    actions.push("toggle".to_owned());
                }
                if el
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .is_ok()
                {
                    actions.push("expand".to_owned());
                    actions.push("collapse".to_owned());
                }
                if el
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .is_ok()
                {
                    actions.push("select".to_owned());
                }
            }
            let mut value = None;
            // SAFETY: as above.
            if let Ok(v) = unsafe { el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
            {
                // SAFETY: as above.
                let password = unsafe { el.CurrentIsPassword() }.is_ok_and(|p| p.as_bool());
                // SAFETY: as above.
                let read_only = unsafe { v.CurrentIsReadOnly() }.is_ok_and(|r| r.as_bool());
                if !read_only {
                    actions.push("set_value".to_owned());
                }
                if !password {
                    // SAFETY: as above.
                    value = Some(clip(&text(unsafe { v.CurrentValue() }), VALUE_CHARS));
                }
            }
            kept.push(el);
            elements.push(Element {
                index: u32::try_from(kept.len()).unwrap_or(u32::MAX),
                role: role.to_owned(),
                name,
                value,
                actions,
                rect: [
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                ],
            });
            if kept.len() >= MAX_ELEMENTS {
                break;
            }
        }
        self.generation += 1;
        self.window = window;
        self.elements = kept;
        Ok(Snapshot {
            generation: self.generation,
            window,
            title: info.title,
            elements,
        })
    }

    fn element(&self, token: &str) -> Result<IUIAutomationElement, String> {
        let current = (self.generation > 0).then_some((self.generation, self.elements.len()));
        if let Some(why) = model::stale(token, current) {
            return Err(why);
        }
        Self::describe(self.window)?;
        let (_, index) = model::parse_token(token).ok_or("bad token")?;
        self.elements
            .get(index as usize - 1)
            .cloned()
            .ok_or_else(|| format!("there is no element {token}"))
    }

    fn act(&mut self, token: &str, action: Action) -> Result<String, String> {
        let el = self.element(token)?;
        let fail = |e: windows_core::Error| format!("{} failed on {token}: {e}", action.name());
        // SAFETY: pattern calls on a live element owned by this thread.
        unsafe {
            match action {
                Action::Invoke => el
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .and_then(|p| p.Invoke())
                    .map_err(fail)?,
                Action::Toggle => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                        .map_err(fail)?;
                    p.Toggle().map_err(fail)?;
                    let on = p.CurrentToggleState().is_ok_and(|s| s == ToggleState_On);
                    return Ok(format!("{token} is now {}", if on { "on" } else { "off" }));
                }
                Action::Expand => el
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .and_then(|p| p.Expand())
                    .map_err(fail)?,
                Action::Collapse => el
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .and_then(|p| p.Collapse())
                    .map_err(fail)?,
                Action::Select => el
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .and_then(|p| p.Select())
                    .map_err(fail)?,
                Action::Click => {
                    let rect = el.CurrentBoundingRectangle().map_err(fail)?;
                    self.click((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2)?;
                }
            }
        }
        Ok(format!(
            "{} done on {token}; take a new snapshot to see the result",
            action.name()
        ))
    }

    /// A real left click at a screen point, after bringing the snapshot's window to the front.
    fn click(&self, x: i32, y: i32) -> Result<(), String> {
        let target = hwnd(self.window);
        WinWindows
            .bring_to_front(WindowId(self.window))
            .map_err(|e| e.to_string())?;
        std::thread::sleep(std::time::Duration::from_millis(150));
        // SAFETY: plain queries of the foreground window and its root.
        let front = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
        if front != target {
            return Err("the window could not be brought to the front, so nothing was clicked".into());
        }
        // SAFETY: plain metric queries.
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        };
        let nx = ((x - vx) * 65_535) / vw;
        let ny = ((y - vy) * 65_535) / vh;
        let mouse = |flags| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: nx,
                    dy: ny,
                    mouseData: 0,
                    dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let inputs = [
            mouse(MOUSEEVENTF_MOVE),
            mouse(MOUSEEVENTF_LEFTDOWN),
            mouse(MOUSEEVENTF_LEFTUP),
        ];
        // SAFETY: a well-formed INPUT array of the documented size.
        let sent = unsafe { SendInput(&inputs, i32::try_from(size_of::<INPUT>()).unwrap_or(40)) };
        if sent as usize == inputs.len() {
            Ok(())
        } else {
            Err("Windows blocked the click (another program may be elevated)".into())
        }
    }

    fn type_text(
        &mut self,
        token: &str,
        text: &str,
        mode: TypeMode,
        foreground: bool,
    ) -> Result<String, String> {
        let el = self.element(token)?;
        if foreground {
            // SAFETY: focusing a live element owned by this thread.
            let _ = unsafe { el.SetFocus() };
            if mode == TypeMode::Replace {
                if let Some(result) = set_value(&el, "") {
                    result?;
                }
            }
            WinInput
                .type_text(WindowId(self.window), text)
                .map_err(|e| e.to_string())?;
            return Ok(format!(
                "typed {} characters into {token} in the foreground",
                text.chars().count()
            ));
        }
        // 1. ValuePattern: most modern inputs.
        let wanted = |current: &str| match mode {
            TypeMode::Replace => text.to_owned(),
            TypeMode::Append => format!("{current}{text}"),
        };
        // SAFETY: pattern query on a live element.
        if let Ok(v) = unsafe { el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) } {
            // SAFETY: as above.
            let read_only = unsafe { v.CurrentIsReadOnly() }.is_ok_and(|r| r.as_bool());
            if !read_only {
                // SAFETY: as above.
                let current = unsafe { v.CurrentValue() }
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let target = wanted(&current);
                // SAFETY: as above.
                unsafe { v.SetValue(&BSTR::from(target.as_str())) }
                    .map_err(|e| format!("setting the value: {e}"))?;
                // SAFETY: as above.
                let now = unsafe { v.CurrentValue() }
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                if now.contains(text) {
                    return Ok(format!(
                        "wrote {} characters into {token} (checked)",
                        text.chars().count()
                    ));
                }
            }
        }
        // 2. A classic Edit / RichEdit control: window messages, then read back.
        // SAFETY: property read on a live element.
        let native = unsafe { el.CurrentNativeWindowHandle() }.unwrap_or_default();
        if !native.0.is_null() && is_edit_class(native) {
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: messages to an edit control; the buffer outlives the synchronous SendMessage.
            unsafe {
                match mode {
                    TypeMode::Replace => {
                        SendMessageW(
                            native,
                            WM_SETTEXT,
                            Some(WPARAM(0)),
                            Some(LPARAM(wide.as_ptr() as isize)),
                        );
                    }
                    TypeMode::Append => {
                        SendMessageW(native, EM_SETSEL, Some(WPARAM(usize::MAX)), Some(LPARAM(-1)));
                        SendMessageW(
                            native,
                            EM_REPLACESEL,
                            Some(WPARAM(1)),
                            Some(LPARAM(wide.as_ptr() as isize)),
                        );
                    }
                }
            }
            if window_text(native).contains(text) {
                return Ok(format!(
                    "wrote {} characters into {token} (checked)",
                    text.chars().count()
                ));
            }
        }
        Err(format!(
            "{token} does not take text in the background; call desktop.type again with foreground:true \
             (it brings the window to the front and needs the user's approval)"
        ))
    }

    /// The window's own drawing of itself (PrintWindow), as RGBA.
    fn capture(window: u64) -> Result<(u32, u32, Vec<u8>), String> {
        let info = Self::describe(window)?;
        refuse_office(&info)?;
        let target = hwnd(window);
        let mut rect = RECT::default();
        // SAFETY: reads the window rectangle into our RECT.
        unsafe { GetWindowRect(target, &raw mut rect) }.map_err(|e| e.to_string())?;
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        if w <= 0 || h <= 0 {
            return Err("the window has no size (is it minimised?)".into());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: GDI objects created here are all released below; `bits` is owned by the DIB.
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let dib = CreateDIBSection(Some(dc), &raw const info, DIB_RGB_COLORS, &raw mut bits, None, 0)
                .map_err(|e| e.to_string());
            let result = dib.and_then(|dib| {
                let old = SelectObject(dc, dib.into());
                // PW_RENDERFULLCONTENT (2): also DirectComposition / GPU-drawn content.
                let ok = PrintWindow(target, dc, PRINT_WINDOW_FLAGS(2)).as_bool();
                let pixels = if ok && !bits.is_null() {
                    let len = (w as usize) * (h as usize) * 4;
                    let mut rgba = std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec();
                    for px in rgba.chunks_exact_mut(4) {
                        px.swap(0, 2);
                        px[3] = 255;
                    }
                    Ok(rgba)
                } else {
                    Err("the window could not be drawn".to_owned())
                };
                SelectObject(dc, old);
                let _ = DeleteObject(dib.into());
                pixels
            });
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            result.map(|rgba| (w as u32, h as u32, rgba))
        }
    }
}

/// Clears a ValuePattern input (for replacing in the foreground); `None` without one.
fn set_value(el: &IUIAutomationElement, value: &str) -> Option<Result<(), String>> {
    // SAFETY: pattern query and call on a live element.
    let v = unsafe { el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }.ok()?;
    // SAFETY: as above.
    Some(unsafe { v.SetValue(&BSTR::from(value)) }.map_err(|e| e.to_string()))
}

fn is_edit_class(h: HWND) -> bool {
    let mut buf = [0u16; 64];
    // SAFETY: writes at most buf.len() characters into our buffer.
    let n = unsafe { GetClassNameW(h, &mut buf) };
    let class = String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0)]).to_ascii_lowercase();
    class == "edit" || class.starts_with("richedit")
}

fn window_text(h: HWND) -> String {
    // SAFETY: standard text-length / text messages with a buffer we own.
    unsafe {
        let len = SendMessageW(h, WM_GETTEXTLENGTH, None, None).0.max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let got = SendMessageW(
            h,
            WM_GETTEXT,
            Some(WPARAM(buf.len())),
            Some(LPARAM(buf.as_mut_ptr() as isize)),
        )
        .0;
        String::from_utf16_lossy(&buf[..usize::try_from(got).unwrap_or(0).min(len)])
    }
}
