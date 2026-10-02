//! Native "Open file" dialog (`IFileOpenDialog`), owned by the panel so it stays modal to it.
//! Used by the bottom bar's Import and by Manage → attachments / templates (2026-09-26).

use std::path::PathBuf;

use oa_core::WindowId;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog,
    SIGDN_FILESYSPATH,
};
use windows_core::{HSTRING, PCWSTR};

/// A plain error message box with no owner window (start-up failures, before any window exists).
pub fn error_box(title: &str, text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    // SAFETY: modal message box with owned strings and no owner window.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            &HSTRING::from(title),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// One filter row: a label and `;`-separated patterns, e.g. ("Documents", "*.docx;*.pdf").
pub struct Filter<'a> {
    pub label: &'a str,
    pub patterns: &'a str,
}

/// Ask the user for one or more existing files. Empty when cancelled or on any failure.
pub fn pick_files(
    owner: Option<WindowId>,
    title: &str,
    filters: &[Filter<'_>],
    multiple: bool,
) -> Vec<PathBuf> {
    match pick(owner, title, filters, multiple) {
        Ok(paths) => paths,
        Err(e) => {
            // Cancel arrives as ERROR_CANCELLED (0x800704C7): not worth a warning.
            if e.code().0 as u32 != 0x8007_04C7 {
                tracing::warn!(error = %e, "file dialog failed");
            }
            Vec::new()
        }
    }
}

fn pick(
    owner: Option<WindowId>,
    title: &str,
    filters: &[Filter<'_>],
    multiple: bool,
) -> windows_core::Result<Vec<PathBuf>> {
    // SAFETY: plain COM calls on the calling (UI, STA) thread; every string outlives the call that
    // uses it, and every PWSTR COM hands back is freed with CoTaskMemFree.
    unsafe {
        // The UI thread is already an STA (winit/OLE); this is a no-op then.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let mut options = dialog.GetOptions()? | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM;
        if multiple {
            options |= FOS_ALLOWMULTISELECT;
        }
        dialog.SetOptions(options)?;
        let title_w = HSTRING::from(title);
        dialog.SetTitle(&title_w)?;
        let owned: Vec<(HSTRING, HSTRING)> = filters
            .iter()
            .map(|f| (HSTRING::from(f.label), HSTRING::from(f.patterns)))
            .collect();
        let specs: Vec<COMDLG_FILTERSPEC> = owned
            .iter()
            .map(|(l, p)| COMDLG_FILTERSPEC {
                pszName: PCWSTR(l.as_ptr()),
                pszSpec: PCWSTR(p.as_ptr()),
            })
            .collect();
        if !specs.is_empty() {
            dialog.SetFileTypes(&specs)?;
        }
        let hwnd = owner.map(|w| HWND(w.0 as isize as *mut core::ffi::c_void));
        dialog.Show(hwnd)?;
        let items = dialog.GetResults()?;
        let mut out = Vec::new();
        for i in 0..items.GetCount()? {
            let item = items.GetItemAt(i)?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            if let Ok(s) = name.to_string() {
                out.push(PathBuf::from(s));
            }
            CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
        }
        Ok(out)
    }
}
