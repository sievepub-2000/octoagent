//! Windows parts of the installer: dialogs, the folder picker, elevation, the Start-menu shortcut,
//! the "Apps & features" entry and removing the uninstaller after it ran.

#![allow(unsafe_code)] // Shell, COM and registry calls are FFI; each block says why it is sound.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    IPersistFile,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Programs, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog,
    IFileOpenDialog, IShellLinkW, IsUserAnAdmin, KF_FLAG_DEFAULT, SHGetKnownFolderPath, SIGDN_FILESYSPATH,
    ShellExecuteW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IDCANCEL, IDNO, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_YESNO, MB_YESNOCANCEL,
    MESSAGEBOX_STYLE, MessageBoxW, SW_SHOWNORMAL,
};
use windows_core::{HSTRING, Interface, PCWSTR};

const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\OctoAgent";
const TITLE: &str = "OctoAgent 安装程序";

/// Initialises COM (single-threaded apartment: the shell's dialogs want it) for this thread.
pub fn init_com() {
    // SAFETY: once, on the installer's only UI thread.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
}

fn message(text: &str, style: MESSAGEBOX_STYLE) -> i32 {
    // SAFETY: modal message box with owned strings.
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(TITLE), style) }.0
}

/// Answer of a three-way question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    Cancel,
}

pub fn ask3(text: &str) -> Answer {
    match message(text, MB_YESNOCANCEL | MB_ICONQUESTION) {
        x if x == IDYES.0 => Answer::Yes,
        x if x == IDNO.0 => Answer::No,
        x if x == IDCANCEL.0 => Answer::Cancel,
        _ => Answer::Cancel,
    }
}

pub fn ask(text: &str) -> bool {
    message(text, MB_YESNO | MB_ICONQUESTION) == IDYES.0
}

pub fn info(text: &str) {
    message(text, MB_ICONINFORMATION);
}

pub fn error(text: &str) {
    message(text, MB_ICONERROR);
}

/// A folder chosen in the system folder picker.
pub fn pick_folder() -> Option<PathBuf> {
    // SAFETY: standard IFileOpenDialog use on an STA thread; the returned string is freed.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        dialog.SetTitle(&HSTRING::from("选择安装位置")).ok()?;
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// Whether this process can write into `dir` (creating it if needed).
pub fn can_write(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".oa-setup-probe");
    let ok = std::fs::write(&probe, b"x").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

pub fn is_admin() -> bool {
    // SAFETY: plain query.
    unsafe { IsUserAnAdmin() }.as_bool()
}

/// Starts `exe` with `args` as administrator (the UAC prompt); false when refused.
pub fn run_elevated(exe: &Path, args: &str) -> bool {
    // SAFETY: shell execute with owned strings.
    let r = unsafe {
        ShellExecuteW(
            None,
            &HSTRING::from("runas"),
            &HSTRING::from(exe.as_os_str()),
            &HSTRING::from(args),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    r.0 as isize > 32
}

/// Runs `exe` with `args` as administrator (the UAC prompt) and waits for it: its exit code, or
/// `None` when the prompt was refused or the program could not start.
pub fn run_elevated_wait(exe: &Path, args: &str) -> Option<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    let verb = HSTRING::from("runas");
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(std::mem::size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points to live until the call returns; the process
    // handle it gives back is waited on, read and closed here.
    unsafe {
        ShellExecuteExW(&mut info).ok()?;
        if info.hProcess.is_invalid() {
            return None;
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 0u32;
        let read = GetExitCodeProcess(info.hProcess, &mut code).is_ok();
        let _ = CloseHandle(info.hProcess);
        read.then_some(code)
    }
}

/// Starts a program normally (the installed OctoAgent at the end).
/// Starts `exe` as the signed-in user: from an elevated setup through Explorer, so the program
/// does not inherit administrator rights.
pub fn run(exe: &Path) {
    if is_admin() {
        let windir =
            std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        if std::process::Command::new(windir.join("explorer.exe"))
            .arg(exe)
            .spawn()
            .is_ok()
        {
            return;
        }
    }
    let _ = std::process::Command::new(exe).spawn();
}

fn known_folder(id: &windows_core::GUID) -> Option<PathBuf> {
    // SAFETY: the returned string is freed after copying.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Start-menu "Programs" folder: everyone's when installing as administrator, else the user's.
pub fn start_menu(all_users: bool) -> Option<PathBuf> {
    known_folder(if all_users {
        &FOLDERID_CommonPrograms
    } else {
        &FOLDERID_Programs
    })
}

/// Writes `lnk` pointing at `target`.
pub fn create_shortcut(lnk: &Path, target: &Path, description: &str) -> Result<(), String> {
    let workdir = target.parent().unwrap_or(target);
    // SAFETY: documented ShellLink / IPersistFile use; all strings are owned.
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        link.SetPath(&HSTRING::from(target.as_os_str()))
            .map_err(|e| e.to_string())?;
        link.SetWorkingDirectory(&HSTRING::from(workdir.as_os_str()))
            .map_err(|e| e.to_string())?;
        link.SetDescription(&HSTRING::from(description))
            .map_err(|e| e.to_string())?;
        link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)
            .map_err(|e| e.to_string())?;
        let file: IPersistFile = link.cast().map_err(|e| e.to_string())?;
        file.Save(&HSTRING::from(lnk.as_os_str()), true)
            .map_err(|e| e.to_string())
    }
}

fn root(all_users: bool) -> HKEY {
    if all_users {
        HKEY_LOCAL_MACHINE
    } else {
        HKEY_CURRENT_USER
    }
}

/// The "Apps & features" entry.
pub struct UninstallEntry<'a> {
    pub version: &'a str,
    pub dir: &'a Path,
    pub uninstaller: &'a Path,
    pub main_exe: &'a Path,
    pub size_kb: u32,
}

pub fn write_uninstall_entry(all_users: bool, e: &UninstallEntry<'_>) -> Result<(), String> {
    let mut key = HKEY::default();
    // SAFETY: creates/opens our own key; closed below.
    let status = unsafe {
        RegCreateKeyExW(
            root(all_users),
            &HSTRING::from(UNINSTALL_KEY),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &raw mut key,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(format!("registry: error {}", status.0));
    }
    let set_str = |name: &str, value: &str| {
        let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: REG_SZ data is the NUL-terminated UTF-16 string, as bytes.
        let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2) };
        // SAFETY: writes a value of our open key.
        unsafe { RegSetValueExW(key, &HSTRING::from(name), None, REG_SZ, Some(bytes)) }
    };
    let set_dword = |name: &str, value: u32| {
        // SAFETY: writes a DWORD value of our open key.
        unsafe {
            RegSetValueExW(
                key,
                &HSTRING::from(name),
                None,
                REG_DWORD,
                Some(&value.to_le_bytes()),
            )
        }
    };
    let uninstall = format!("\"{}\"", e.uninstaller.display());
    let results = [
        set_str("DisplayName", "OctoAgent"),
        set_str("DisplayVersion", e.version),
        set_str("Publisher", "OctoAgent Team"),
        set_str("InstallLocation", &e.dir.display().to_string()),
        set_str("DisplayIcon", &e.main_exe.display().to_string()),
        set_str("UninstallString", &uninstall),
        set_str("QuietUninstallString", &format!("{uninstall} /S")),
        set_dword("EstimatedSize", e.size_kb),
        set_dword("NoModify", 1),
        set_dword("NoRepair", 1),
    ];
    // SAFETY: closes the key opened above.
    unsafe {
        let _ = RegCloseKey(key);
    }
    if results.iter().all(|r| *r == ERROR_SUCCESS) {
        Ok(())
    } else {
        Err("some registry values could not be written".into())
    }
}

/// A string value of an "Apps & features" entry (`key` under `...\Uninstall`), everyone's first.
pub fn uninstall_value(key: &str, value: &str) -> Option<String> {
    use windows::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};
    let subkey = HSTRING::from(format!(
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{key}"
    ));
    let name = HSTRING::from(value);
    for all_users in [true, false] {
        let mut buf = vec![0u16; 1024];
        let mut bytes = u32::try_from(buf.len() * 2).unwrap_or(0);
        // SAFETY: `buf` holds `bytes` writable bytes and outlives the call.
        let status = unsafe {
            RegGetValueW(
                root(all_users),
                &subkey,
                &name,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&raw mut bytes),
            )
        };
        if status == ERROR_SUCCESS {
            let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            let text = String::from_utf16_lossy(&buf[..len]);
            if !text.trim().is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// The folder of an OctoAgent installed by the old setup program (before 0.1.8: its own
/// "Apps & features" entry named `OctoAgent` and an `uninstall.exe`), if there is one.
pub fn legacy_install_dir() -> Option<PathBuf> {
    let uninstall = uninstall_value("OctoAgent", "UninstallString")?;
    if !uninstall.to_ascii_lowercase().contains("uninstall.exe") {
        return None;
    }
    uninstall_value("OctoAgent", "InstallLocation").map(PathBuf::from)
}

pub fn delete_uninstall_entry() {
    for all_users in [true, false] {
        // SAFETY: deletes our own key; a missing key is fine.
        let _ = unsafe { RegDeleteTreeW(root(all_users), &HSTRING::from(UNINSTALL_KEY)) };
    }
}

/// Deletes `path` when Windows next starts (the running uninstaller cannot delete itself).
pub fn delete_at_reboot(path: &Path) {
    // SAFETY: schedules deletion of a file we own; needs administrator rights, else it fails quietly.
    let _ = unsafe {
        MoveFileExW(
            &HSTRING::from(path.as_os_str()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    };
}
