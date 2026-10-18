//! The installer's window (2026-10-18): where to install, with "Browse…", "Install" and
//! "Cancel", as standard installers have it. Windows Installer then shows its progress.

#![allow(unsafe_code)] // Window, GDI and registry calls are FFI; each block says why it is sound.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{COLORREF, ERROR_SUCCESS, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, CreateFontIndirectW, DeleteObject, FW_SEMIBOLD, GetSysColorBrush, HDC, HFONT, HGDIOBJ,
    SetBkColor, SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RegCloseKey, RegEnumKeyExW,
    RegOpenKeyExW,
};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL, GetMessageW, GetSystemMetrics, GetWindowTextLengthW,
    GetWindowTextW, HMENU, IDCANCEL, IDOK, IsDialogMessageW, MSG, NONCLIENTMETRICSW, PostQuitMessage,
    RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SPI_GETNONCLIENTMETRICS, SW_SHOW, SWP_NOSIZE, SWP_NOZORDER,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetWindowPos, SetWindowTextW, ShowWindow,
    SystemParametersInfoW, TranslateMessage, WA_ACTIVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY, WM_SETFONT, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE,
    WS_EX_DLGMODALFRAME, WS_MINIMIZEBOX, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows_core::{HSTRING, PCWSTR, PWSTR, w};

const ID_EDIT: i32 = 100;
const ID_BROWSE: i32 = 101;

/// What the window hands back, and the edit box it reads.
#[derive(Default)]
struct Page {
    edit: HWND,
    chosen: Option<PathBuf>,
    /// Enter does not install before this: the window may have come up while the user was
    /// typing elsewhere, and their next Enter was meant for that program (2026-10-18).
    enter_from: Option<std::time::Instant>,
}

/// How long after the window becomes active Enter is ignored.
const ENTER_DELAY: std::time::Duration = std::time::Duration::from_millis(1500);

thread_local! {
    static PAGE: RefCell<Page> = RefCell::new(Page::default());
}

/// Shows the installer's window with `initial` as the folder; the folder the user confirmed, or
/// `None` when they cancelled or closed it.
pub fn choose_install_dir(version: &str, initial: &Path) -> Option<PathBuf> {
    // SAFETY: a window owned by this thread; every string passed is an HSTRING alive for the call,
    // the fonts are deleted after the window is gone, and the message loop ends with it.
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let instance = windows::Win32::Foundation::HINSTANCE(module.0);
        let class = w!("OctoAgentSetupPage");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: class,
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                None,
                windows::Win32::UI::WindowsAndMessaging::IDC_ARROW,
            )
            .unwrap_or_default(),
            ..WNDCLASSW::default()
        };
        RegisterClassW(&raw const wc);

        let dpi = GetDpiForSystem().max(96);
        let px = |v: i32| v * i32::try_from(dpi).unwrap_or(96) / 96;
        let (font, title_font) = fonts();

        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let ex = WS_EX_DLGMODALFRAME;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: px(520),
            bottom: px(272),
        };
        let _ = AdjustWindowRectEx(&raw mut rect, style, false, ex);
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        let title = HSTRING::from(format!("OctoAgent {version} 安装程序"));
        let hwnd = CreateWindowExW(
            ex,
            class,
            &title,
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            w,
            h,
            None,
            None,
            Some(instance),
            None,
        )
        .ok()?;
        let x = (GetSystemMetrics(SM_CXSCREEN) - w) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - h) / 3;
        let _ = SetWindowPos(hwnd, None, x.max(0), y.max(0), 0, 0, SWP_NOSIZE | SWP_NOZORDER);

        let child =
            |class: PCWSTR, text: &str, style: u32, ex: WINDOW_EX_STYLE, id: i32, r: (i32, i32, i32, i32)| {
                let text = HSTRING::from(text);
                let control = CreateWindowExW(
                    ex,
                    class,
                    &text,
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                    px(r.0),
                    px(r.1),
                    px(r.2),
                    px(r.3),
                    Some(hwnd),
                    Some(HMENU(id as isize as *mut core::ffi::c_void)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default();
                SendMessageW(
                    control,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                );
                control
            };
        let heading = child(
            w!("STATIC"),
            &format!("安装 OctoAgent {version}"),
            0,
            WINDOW_EX_STYLE(0),
            -1,
            (24, 20, 472, 28),
        );
        SendMessageW(
            heading,
            WM_SETFONT,
            Some(WPARAM(title_font.0 as usize)),
            Some(LPARAM(1)),
        );
        child(
            w!("STATIC"),
            "OctoAgent 将安装到下面的文件夹。要安装到其他位置，请点“浏览”选择。",
            0,
            WINDOW_EX_STYLE(0),
            -1,
            (24, 58, 472, 36),
        );
        child(
            w!("STATIC"),
            "安装位置：",
            0,
            WINDOW_EX_STYLE(0),
            -1,
            (24, 100, 472, 20),
        );
        let edit = child(
            w!("EDIT"),
            &initial.display().to_string(),
            WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
            WS_EX_CLIENTEDGE,
            ID_EDIT,
            (24, 122, 380, 26),
        );
        crate::a11y::expose_button(child(
            w!("BUTTON"),
            "浏览(&B)…",
            WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
            WINDOW_EX_STYLE(0),
            ID_BROWSE,
            (412, 121, 84, 28),
        ));
        child(
            w!("STATIC"),
            &crate::layout::data_note(
                std::env::var_os("OA_DATA_DIR").map(PathBuf::from).as_deref(),
                installed_dir().as_deref(),
            ),
            0,
            WINDOW_EX_STYLE(0),
            -1,
            (24, 162, 472, 54),
        );
        crate::a11y::expose_button(child(
            w!("BUTTON"),
            "安装(&I)",
            WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
            WINDOW_EX_STYLE(0),
            IDOK.0,
            (316, 224, 84, 30),
        ));
        crate::a11y::expose_button(child(
            w!("BUTTON"),
            "取消",
            WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
            WINDOW_EX_STYLE(0),
            IDCANCEL.0,
            (412, 224, 84, 30),
        ));
        PAGE.with(|p| {
            *p.borrow_mut() = Page {
                edit,
                chosen: None,
                enter_from: None,
            }
        });

        // Not pulled to the front: Windows activates it when the user started the setup, and
        // otherwise it waits on the taskbar instead of taking the keyboard from another program.
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(edit));
        let mut msg = MSG::default();
        while GetMessageW(&raw mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(hwnd, &raw const msg).as_bool() {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteObject(HGDIOBJ(title_font.0));
        PAGE.with(|p| p.borrow_mut().chosen.take())
    }
}

/// The dialog font of this Windows (Microsoft YaHei UI on Chinese systems), and a larger,
/// semibold one for the heading.
fn fonts() -> (HFONT, HFONT) {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: u32::try_from(std::mem::size_of::<NONCLIENTMETRICSW>()).unwrap_or(0),
        ..NONCLIENTMETRICSW::default()
    };
    // SAFETY: `metrics` is the structure SPI_GETNONCLIENTMETRICS fills, with its size set; the
    // fonts created are owned by the caller.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            metrics.cbSize,
            Some((&raw mut metrics).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        // Already sized for the system DPI, the one the window is laid out for.
        let face = metrics.lfMessageFont;
        let font = CreateFontIndirectW(&raw const face);
        let mut big = face;
        big.lfHeight = face.lfHeight * 3 / 2;
        big.lfWeight = i32::try_from(FW_SEMIBOLD.0).unwrap_or(600);
        (font, CreateFontIndirectW(&raw const big))
    }
}

/// The text of the edit box.
fn edit_text(edit: HWND) -> String {
    // SAFETY: the buffer holds the text length plus the terminating zero.
    unsafe {
        let len = usize::try_from(GetWindowTextLengthW(edit)).unwrap_or(0);
        let mut buf = vec![0u16; len + 1];
        let n = usize::try_from(GetWindowTextW(edit, &mut buf)).unwrap_or(0);
        String::from_utf16_lossy(&buf[..n.min(len)])
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: called by Windows on this thread for the window created above; the handles used
    // are that window's own controls.
    unsafe {
        match msg {
            // Activated by the keyboard or by Windows (not by a click): Enter waits a moment.
            WM_ACTIVATE => {
                if wparam.0 & 0xFFFF == WA_ACTIVE as usize {
                    PAGE.with(|p| {
                        p.borrow_mut().enter_from = Some(std::time::Instant::now() + ENTER_DELAY);
                    });
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_COMMAND => {
                let id = i32::try_from(wparam.0 & 0xFFFF).unwrap_or(0);
                // The Enter key (not a click on 安装) right after the window became active.
                if id == IDOK.0
                    && GetKeyState(i32::from(VK_RETURN.0)) < 0
                    && PAGE
                        .with(|p| p.borrow().enter_from)
                        .is_some_and(|t| std::time::Instant::now() < t)
                {
                    return LRESULT(0);
                }
                let edit = PAGE.with(|p| p.borrow().edit);
                if id == ID_BROWSE {
                    if let Some(picked) = crate::win::pick_folder() {
                        let non_empty = std::fs::read_dir(&picked).is_ok_and(|mut d| d.next().is_some());
                        let dir = crate::layout::chosen_dir(&picked, non_empty);
                        let _ = SetWindowTextW(edit, &HSTRING::from(dir.display().to_string()));
                    }
                } else if id == IDOK.0 {
                    let text = edit_text(edit);
                    let dir = PathBuf::from(text.trim().trim_matches('"'));
                    if !dir.is_absolute() {
                        crate::win::error("请填写完整的安装位置，例如 D:\\Program Files\\OctoAgent。");
                        let _ = SetFocus(Some(edit));
                    } else {
                        PAGE.with(|p| p.borrow_mut().chosen = Some(dir));
                        let _ = DestroyWindow(hwnd);
                    }
                } else if id == IDCANCEL.0 {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            // Labels on the window's own background, not the grey of dialogs.
            WM_CTLCOLORSTATIC => {
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                let _ = SetBkColor(dc, COLORREF(0x00FF_FFFF));
                let _ = SetTextColor(dc, COLORREF(0x0000_0000));
                LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Where OctoAgent is installed now (Windows Installer's "Apps & features" entry), if it is.
pub fn installed_dir() -> Option<PathBuf> {
    let base = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for key in subkeys(root, base) {
            let name = crate::win::uninstall_value(&key, "DisplayName").unwrap_or_default();
            if !name.starts_with(crate::APP_NAME) {
                continue;
            }
            if let Some(dir) = crate::win::uninstall_value(&key, "InstallLocation")
                .map(|d| PathBuf::from(d.trim_end_matches('\\')))
                .filter(|d| d.join(crate::MAIN_EXE).is_file())
            {
                return Some(dir);
            }
        }
    }
    None
}

/// Names of the keys under `root\path`.
fn subkeys(root: HKEY, path: &str) -> Vec<String> {
    let mut out = Vec::new();
    // SAFETY: the key opened here is closed below; each name buffer holds `len` characters.
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(
            root,
            &HSTRING::from(path),
            Some(0),
            KEY_READ | KEY_WOW64_64KEY,
            &raw mut key,
        ) != ERROR_SUCCESS
        {
            return out;
        }
        for index in 0.. {
            let mut buf = [0u16; 256];
            let mut len = u32::try_from(buf.len()).unwrap_or(0);
            let status = RegEnumKeyExW(
                key,
                index,
                Some(PWSTR(buf.as_mut_ptr())),
                &raw mut len,
                None,
                None,
                None,
                None,
            );
            if status != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        let _ = RegCloseKey(key);
    }
    out
}
