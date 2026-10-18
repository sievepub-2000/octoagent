//! The Win32 side of the guard: the notification-area icon with its menu and notifications,
//! handles of the watched process, memory figures, keeping the computer awake, the Run entry,
//! opening folders, and the job the services run in. Every `unsafe` block of the program is here.
#![allow(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics, HICON, IDI_APPLICATION, IMAGE_ICON,
    LR_DEFAULTCOLOR, LoadIconW, LoadImageW, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON,
    SW_SHOWNORMAL, SetForegroundWindow, SetMenuDefaultItem, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_DESTROY, WM_LBUTTONUP, WM_NULL,
    WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, PCWSTR, w};

/// The icon's mouse and notification events.
const WM_TRAY: u32 = WM_APP + 1;
/// Updates queued by other threads.
const WM_GUARD: u32 = WM_APP + 2;
/// The user clicked a notification.
const NIN_BALLOONUSERCLICK: u32 = 0x0405;
const TRAY_ID: u32 = 1;

// ── processes ──────────────────────────────────────────────────────────────────────────────────

/// A process the guard watches. The handle is closed on drop.
pub(crate) struct Process {
    handle: HANDLE,
    pid: u32,
}

// SAFETY: a process handle may be used from any thread.
unsafe impl Send for Process {}

impl Process {
    /// Open process `pid` for watching, or `None` when it is gone or not ours.
    #[must_use]
    pub(crate) fn open(pid: u32) -> Option<Self> {
        // SAFETY: OpenProcess returns an owned handle, closed in `Drop`.
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
        }
        .ok()?;
        Some(Self { handle, pid })
    }

    #[must_use]
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    /// The exit code once the process has exited.
    #[must_use]
    pub(crate) fn exit_code(&self) -> Option<u32> {
        // SAFETY: a zero-timeout wait on our own handle.
        if unsafe { WaitForSingleObject(self.handle, 0) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: writes one u32 through the pointer.
        unsafe { GetExitCodeProcess(self.handle, &raw mut code) }.ok()?;
        Some(code)
    }

    /// Memory the process has committed for itself (private bytes), in MB.
    #[must_use]
    pub(crate) fn memory_mb(&self) -> Option<u64> {
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).unwrap_or(0),
            ..PROCESS_MEMORY_COUNTERS::default()
        };
        // SAFETY: fills a struct of the size given in `cb`.
        let ok = unsafe { K32GetProcessMemoryInfo(self.handle, &raw mut counters, counters.cb) }.as_bool();
        ok.then_some((counters.PagefileUsage as u64) / (1024 * 1024))
    }

    pub(crate) fn terminate(&self) {
        // SAFETY: ending the process of our own handle; failure (already gone) is fine.
        unsafe {
            let _ = TerminateProcess(self.handle, 1);
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: closing the handle opened in `open`.
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Physical memory in use, in percent.
#[must_use]
pub(crate) fn memory_load() -> Option<u32> {
    let mut status = MEMORYSTATUSEX {
        dwLength: u32::try_from(size_of::<MEMORYSTATUSEX>()).unwrap_or(0),
        ..MEMORYSTATUSEX::default()
    };
    // SAFETY: fills a struct of the size given in `dwLength`.
    unsafe { GlobalMemoryStatusEx(&raw mut status) }.ok()?;
    Some(status.dwMemoryLoad)
}

/// Keep the computer from sleeping (`true`) or let it sleep again. Applies to the calling thread,
/// which must stay alive while it is on.
pub(crate) fn keep_awake(on: bool) {
    let flags = if on {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    // SAFETY: plain call without pointers.
    unsafe {
        SetThreadExecutionState(flags);
    }
}

/// Open a folder or file the way Explorer would.
pub(crate) fn open_path(path: &Path) {
    // SAFETY: the strings outlive the call.
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(path.as_os_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Free space of the drive holding `path`, in MB.
pub(crate) fn free_disk_mb(path: &Path) -> Option<u64> {
    let mut free = 0u64;
    // SAFETY: writes one u64 through the pointer; the path string outlives the call.
    unsafe {
        windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            &HSTRING::from(path.as_os_str()),
            Some(&raw mut free),
            None,
            None,
        )
    }
    .ok()?;
    Some(free / (1024 * 1024))
}

/// Whether process `pid` shows any visible top-level window.
pub(crate) fn has_visible_window(pid: u32) -> bool {
    struct Search {
        pid: u32,
        found: bool,
    }
    extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        // SAFETY: `lparam` is the `Search` below, alive for the whole enumeration.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut owner = 0u32;
        // SAFETY: reads the handle table and writes into our local.
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&raw mut owner));
        }
        // SAFETY: plain query of a window handle.
        let visible = unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) }.as_bool();
        if owner == search.pid && visible {
            search.found = true;
            return windows::core::BOOL(0);
        }
        windows::core::BOOL(1)
    }
    let mut search = Search { pid, found: false };
    // SAFETY: the callback only touches `search` through the pointer passed here.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::EnumWindows(
            Some(visit),
            LPARAM(&raw mut search as isize),
        );
    }
    search.found
}

/// A Yes / No question in a message box (the guard has no window of its own to show it in).
pub(crate) fn confirm(title: &str, text: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNO, MessageBoxW,
    };
    // SAFETY: the strings outlive the call; no owner window.
    let answer = unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            &HSTRING::from(title),
            MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND,
        )
    };
    answer == IDYES
}

// ── the Run entry ──────────────────────────────────────────────────────────────────────────────

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn run_key(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
    let mut key = HKEY::default();
    // SAFETY: writes one HKEY into our local, closed by the caller.
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(RUN_KEY),
            Some(0),
            access,
            &raw mut key,
        )
    }
    .ok()
    .ok()?;
    Some(key)
}

/// The command of Run value `name`, if there is one.
#[must_use]
pub(crate) fn run_entry(name: &str) -> Option<String> {
    let key = run_key(KEY_QUERY_VALUE)?;
    let mut buf = vec![0u16; 1024];
    let mut size = u32::try_from(buf.len() * 2).unwrap_or(0);
    // SAFETY: reads at most `size` bytes into `buf`.
    let status = unsafe {
        RegQueryValueExW(
            key,
            &HSTRING::from(name),
            None,
            None,
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&raw mut size),
        )
    };
    // SAFETY: closing the key opened above.
    unsafe {
        let _ = RegCloseKey(key);
    }
    status.ok().ok()?;
    let len = (size as usize / 2).min(buf.len());
    let text = String::from_utf16_lossy(&buf[..len]);
    Some(text.trim_end_matches('\0').to_owned())
}

/// Set (`Some(command)`) or remove the Run value `name` of the current user.
pub(crate) fn set_run_entry(name: &str, command: Option<&str>) -> Result<(), String> {
    let key = run_key(KEY_SET_VALUE).ok_or("cannot open the Run key")?;
    let status = match command {
        Some(command) => {
            let wide: Vec<u16> = command.encode_utf16().chain([0]).collect();
            // SAFETY: a byte view of `wide`, alive for the call.
            let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2) };
            // SAFETY: writes a REG_SZ value into the key opened above.
            unsafe { RegSetValueExW(key, &HSTRING::from(name), Some(0), REG_SZ, Some(bytes)) }
        }
        // SAFETY: deleting a value of the key opened above.
        None => unsafe { RegDeleteValueW(key, &HSTRING::from(name)) },
    };
    // SAFETY: closing the key opened above.
    unsafe {
        let _ = RegCloseKey(key);
    }
    match status.ok() {
        Ok(()) => Ok(()),
        // Removing a value that is not there.
        Err(_) if command.is_none() => Ok(()),
        Err(e) => Err(format!("Run key: {e}")),
    }
}

// ── the notification-area icon ─────────────────────────────────────────────────────────────────

/// One line of the icon's menu; an empty text is a separator.
#[derive(Clone, Debug, Default)]
pub(crate) struct MenuItem {
    pub(crate) id: u32,
    pub(crate) text: String,
    pub(crate) enabled: bool,
    pub(crate) checked: bool,
}

impl MenuItem {
    #[must_use]
    pub(crate) fn new(id: u32, text: String) -> Self {
        Self {
            id,
            text,
            enabled: true,
            checked: false,
        }
    }

    #[must_use]
    pub(crate) fn separator() -> Self {
        Self::default()
    }
}

enum Update {
    Tip(String),
    Balloon {
        title: String,
        text: String,
        warning: bool,
    },
    Quit,
}

/// Sends updates to the icon from any thread.
#[derive(Clone)]
pub(crate) struct TrayHandle {
    hwnd: isize,
    queue: Arc<Mutex<VecDeque<Update>>>,
}

impl TrayHandle {
    fn push(&self, u: Update) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(u);
        // SAFETY: posting to our own window; the handle value stays valid until it is destroyed,
        // after which the post simply fails.
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_GUARD, WPARAM(0), LPARAM(0));
        }
    }

    /// The text shown when the pointer rests on the icon.
    pub(crate) fn tip(&self, text: &str) {
        self.push(Update::Tip(text.to_owned()));
    }

    /// A Windows notification from the icon.
    pub(crate) fn notify(&self, title: &str, text: &str, warning: bool) {
        self.push(Update::Balloon {
            title: title.to_owned(),
            text: text.to_owned(),
            warning,
        });
    }

    /// Remove the icon and end [`run_tray`].
    pub(crate) fn quit(&self) {
        self.push(Update::Quit);
    }
}

type MenuFn = Box<dyn Fn() -> Vec<MenuItem>>;
type CommandFn = Box<dyn Fn(u32)>;

struct TrayState {
    icon: HICON,
    tip: String,
    taskbar_created: u32,
    queue: Arc<Mutex<VecDeque<Update>>>,
    menu: MenuFn,
    on_command: CommandFn,
    default_command: u32,
}

thread_local! {
    static TRAY: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

fn fill(dst: &mut [u16], text: &str) {
    let mut n = 0;
    for unit in text.encode_utf16() {
        if n + 1 >= dst.len() {
            break;
        }
        dst[n] = unit;
        n += 1;
    }
    for d in &mut dst[n..] {
        *d = 0;
    }
}

fn icon_data(hwnd: HWND, state: &TrayState) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: u32::try_from(size_of::<NOTIFYICONDATAW>()).unwrap_or(0),
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: state.icon,
        ..NOTIFYICONDATAW::default()
    };
    fill(&mut data.szTip, &state.tip);
    data
}

fn add_icon(hwnd: HWND, state: &TrayState) {
    let data = icon_data(hwnd, state);
    // SAFETY: `data` is a fully initialised NOTIFYICONDATAW for our window.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &raw const data);
    }
}

fn show_menu(hwnd: HWND, items: &[MenuItem], default_command: u32) -> u32 {
    // SAFETY: the menu is created, used and destroyed within this function.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        for item in items {
            if item.text.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                continue;
            }
            let mut flags = MF_STRING;
            if !item.enabled {
                flags |= MF_GRAYED;
            }
            if item.checked {
                flags |= MF_CHECKED;
            }
            let _ = AppendMenuW(menu, flags, item.id as usize, &HSTRING::from(item.text.as_str()));
        }
        let _ = SetMenuDefaultItem(menu, default_command, 0);
        let mut at = POINT::default();
        let _ = GetCursorPos(&raw mut at);
        // The menu closes when it loses focus only if our window is in front first.
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            at.x,
            at.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        u32::try_from(chosen.0).unwrap_or(0)
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = TRAY.with(|cell| {
        let Ok(state_ref) = cell.try_borrow() else {
            return false;
        };
        let Some(state) = state_ref.as_ref() else {
            return false;
        };
        match msg {
            WM_TRAY => {
                let event = u32::try_from(lparam.0 & 0xFFFF).unwrap_or(0);
                match event {
                    WM_LBUTTONUP | NIN_BALLOONUSERCLICK => {
                        let cmd = state.default_command;
                        drop(state_ref);
                        TRAY.with(|c| {
                            if let Some(s) = c.borrow().as_ref() {
                                (s.on_command)(cmd);
                            }
                        });
                    }
                    WM_RBUTTONUP => {
                        let items = (state.menu)();
                        let default_command = state.default_command;
                        drop(state_ref);
                        let chosen = show_menu(hwnd, &items, default_command);
                        if chosen != 0 {
                            TRAY.with(|c| {
                                if let Some(s) = c.borrow().as_ref() {
                                    (s.on_command)(chosen);
                                }
                            });
                        }
                    }
                    _ => {}
                }
                true
            }
            WM_GUARD => {
                let updates: Vec<Update> = state
                    .queue
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .drain(..)
                    .collect();
                drop(state_ref);
                for u in updates {
                    apply(hwnd, u);
                }
                true
            }
            m if m == state.taskbar_created && m != 0 => {
                // Explorer restarted: the icon must be added again.
                add_icon(hwnd, state);
                true
            }
            WM_DESTROY => {
                let data = icon_data(hwnd, state);
                // SAFETY: removing our icon; then ending the message loop.
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &raw const data);
                    PostQuitMessage(0);
                }
                true
            }
            _ => false,
        }
    });
    if handled {
        LRESULT(0)
    } else {
        // SAFETY: default handling of a message of our window.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

fn apply(hwnd: HWND, update: Update) {
    match update {
        Update::Tip(text) => {
            let data = TRAY.with(|c| {
                let mut c = c.borrow_mut();
                let state = c.as_mut()?;
                state.tip = text;
                Some(icon_data(hwnd, state))
            });
            if let Some(data) = data {
                // SAFETY: a fully initialised NOTIFYICONDATAW for our icon.
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &raw const data);
                }
            }
        }
        Update::Balloon { title, text, warning } => {
            let data = TRAY.with(|c| c.borrow().as_ref().map(|s| icon_data(hwnd, s)));
            if let Some(mut data) = data {
                data.uFlags |= NIF_INFO;
                data.dwInfoFlags = if warning { NIIF_WARNING } else { NIIF_INFO };
                fill(&mut data.szInfoTitle, &title);
                fill(&mut data.szInfo, &text);
                // SAFETY: a fully initialised NOTIFYICONDATAW for our icon.
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &raw const data);
                }
            }
        }
        Update::Quit => {
            // SAFETY: destroying our own window (WM_DESTROY removes the icon).
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

/// Show the icon and run the message loop until [`TrayHandle::quit`]. `ready` gets the handle
/// once the icon is there (start the other threads in it). A click on the icon or on a
/// notification runs `default_command`; the right button shows `menu()`.
pub(crate) fn run_tray(
    tip: &str,
    default_command: u32,
    menu: impl Fn() -> Vec<MenuItem> + 'static,
    on_command: impl Fn(u32) + 'static,
    ready: impl FnOnce(TrayHandle),
) -> Result<(), String> {
    // SAFETY: plain Win32 set-up of a hidden window owned by this thread; every pointer passed
    // points to data that outlives the call.
    unsafe {
        let module = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let instance = windows::Win32::Foundation::HINSTANCE(module.0);
        let class = w!("OctoAgentGuardTray");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: class,
            ..WNDCLASSW::default()
        };
        if RegisterClassW(&raw const wc) == 0 {
            return Err("RegisterClassW failed".into());
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("OctoAgent Guard"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))?;
        // The program icon (resource 1, embedded by build.rs) at the small-icon size.
        let icon = LoadImageW(
            Some(instance),
            // MAKEINTRESOURCE(1)
            PCWSTR(std::ptr::without_provenance::<u16>(1)),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        )
        .map(|h| HICON(h.0))
        .or_else(|_| LoadIconW(None, IDI_APPLICATION))
        .unwrap_or_default();
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let state = TrayState {
            icon,
            tip: tip.to_owned(),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            queue: Arc::clone(&queue),
            menu: Box::new(menu),
            on_command: Box::new(on_command),
            default_command,
        };
        add_icon(hwnd, &state);
        TRAY.with(|c| *c.borrow_mut() = Some(state));
        ready(TrayHandle {
            hwnd: hwnd.0 as isize,
            queue,
        });
        let mut msg = MSG::default();
        while GetMessageW(&raw mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
        TRAY.with(|c| *c.borrow_mut() = None);
    }
    Ok(())
}

/// Processes whose program file is `program` (compared ignoring case), this one excluded.
pub(crate) fn pids_running(program: &Path) -> Vec<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::ProcessStatus::EnumProcesses;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    let want = program.to_string_lossy().to_lowercase();
    let mut pids = vec![0u32; 4096];
    let mut bytes = 0u32;
    // SAFETY: the buffer and its size in bytes describe `pids`; `bytes` receives the bytes used.
    let listed = unsafe {
        EnumProcesses(
            pids.as_mut_ptr(),
            u32::try_from(pids.len() * 4).unwrap_or(u32::MAX),
            &raw mut bytes,
        )
    };
    if listed.is_err() {
        return Vec::new();
    }
    pids.truncate(bytes as usize / 4);
    let me = std::process::id();
    pids.into_iter()
        .filter(|&pid| pid != 0 && pid != me)
        .filter(|&pid| {
            // SAFETY: the handle is closed below; the call writes at most `len` characters into
            // `buf` and sets `len` to the number written.
            unsafe {
                let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                    return false;
                };
                let mut buf = [0u16; 1024];
                let mut len = buf.len() as u32;
                let ok = QueryFullProcessImageNameW(
                    handle,
                    PROCESS_NAME_FORMAT(0),
                    windows_core::PWSTR(buf.as_mut_ptr()),
                    &raw mut len,
                )
                .is_ok();
                let _ = CloseHandle(handle);
                ok && String::from_utf16_lossy(&buf[..len as usize]).to_lowercase() == want
            }
        })
        .collect()
}

/// A Job Object whose processes end when its handle closes (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`).
/// The handle is not inherited, so only the guard holds it.
pub(crate) struct Job(windows::Win32::Foundation::HANDLE);

impl Job {
    pub(crate) fn new() -> Result<Job, String> {
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        // SAFETY: an unnamed job with default security; the handle is owned by the result.
        let job = Job(unsafe { CreateJobObjectW(None, windows_core::PCWSTR::null()) }
            .map_err(|e| format!("CreateJobObject: {e}"))?);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is the structure this information class takes, alive for the call.
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).unwrap_or(0),
            )
        }
        .map_err(|e| format!("SetInformationJobObject: {e}"))?;
        Ok(job)
    }

    /// Put `child` (and what it starts from now on) into the job.
    pub(crate) fn assign(&self, child: &std::process::Child) -> Result<(), String> {
        use std::os::windows::io::AsRawHandle as _;
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        let process = windows::Win32::Foundation::HANDLE(child.as_raw_handle());
        // SAFETY: both handles are valid for the call; `child` keeps its own handle open.
        unsafe { AssignProcessToJobObject(self.0, process) }.map_err(|e| e.to_string())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle created in `new`; closing it ends the job's processes.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// Reports changes under `dir` (and its subfolders with `recursive`) as they happen, each as the
/// path relative to `dir`, or `None` when Windows dropped some (too many at once). Blocks the
/// calling thread; returns only when `dir` cannot be watched (any longer).
pub(crate) fn watch_dir(
    dir: &Path,
    recursive: bool,
    mut on_change: impl FnMut(Option<PathBuf>),
) -> Result<(), String> {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME,
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
    };
    let path = HSTRING::from(dir.as_os_str());
    // SAFETY: opens the folder itself for listing (FILE_FLAG_BACKUP_SEMANTICS); closed below.
    let handle = unsafe {
        CreateFileW(
            &path,
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(|e| format!("{}: {e}", dir.display()))?;
    // u32 elements: the records Windows writes are DWORD-aligned.
    let mut buf = vec![0u32; 16 * 1024];
    let result = loop {
        let mut bytes = 0u32;
        // SAFETY: a synchronous call writing at most the buffer's length in bytes into it.
        let read = unsafe {
            ReadDirectoryChangesW(
                handle,
                buf.as_mut_ptr().cast(),
                u32::try_from(buf.len() * 4).unwrap_or(u32::MAX),
                recursive,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_SIZE,
                Some(&raw mut bytes),
                None,
                None,
            )
        };
        if let Err(e) = read {
            break Err(format!("{}: {e}", dir.display()));
        }
        if bytes == 0 {
            on_change(None);
            continue;
        }
        let words = &buf[..(bytes as usize).div_ceil(4).min(buf.len())];
        for name in notify_names(words) {
            on_change(Some(PathBuf::from(name)));
        }
    };
    // SAFETY: the handle opened above.
    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

/// The file names in a buffer of FILE_NOTIFY_INFORMATION records (offset, action, name length in
/// bytes, then the UTF-16 name), as `u32` words.
fn notify_names(words: &[u32]) -> Vec<String> {
    let mut names = Vec::new();
    let mut at = 0usize;
    while at + 3 <= words.len() {
        let next = words[at] as usize / 4;
        let len = words[at + 2] as usize / 2;
        let units: Vec<u16> = words[at + 3..]
            .iter()
            .flat_map(|w| [(*w & 0xFFFF) as u16, (*w >> 16) as u16])
            .take(len)
            .collect();
        names.push(String::from_utf16_lossy(&units));
        if next == 0 {
            break;
        }
        at += next;
    }
    names
}
