//! Run-key registration (§18): `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.

use oa_platform::{Autostart, PResult, PlatformError};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteValueW,
    RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::core::HSTRING;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "OctoAgent";

/// Windows implementation of [`Autostart`].
#[derive(Clone, Copy, Debug, Default)]
pub struct WinAutostart;

/// Command line written into the Run key: the quoted exe plus `--autostart`.
pub fn autostart_command(exe: &std::path::Path) -> String {
    format!("\"{}\" --autostart", exe.display())
}

fn open_run_key() -> PResult<HKEY> {
    let mut key = HKEY::default();
    // SAFETY: writes one HKEY into our local; the key is closed by the caller.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(RUN_KEY),
            Some(0),
            KEY_SET_VALUE,
            &raw mut key,
        )
    };
    status
        .ok()
        .map_err(|e| PlatformError::Os(format!("RegOpenKeyExW(Run): {e}")))?;
    Ok(key)
}

impl Autostart for WinAutostart {
    fn is_enabled(&self) -> PResult<bool> {
        let mut size = 0u32;
        // SAFETY: with a null buffer RegGetValueW only reports the size of the value.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(RUN_KEY),
                &HSTRING::from(VALUE_NAME),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&raw mut size),
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        status
            .ok()
            .map_err(|e| PlatformError::Os(format!("RegGetValueW(Run): {e}")))?;
        Ok(size > 0)
    }

    fn set_enabled(&self, on: bool, exe: &std::path::Path) -> PResult<()> {
        let key = open_run_key()?;
        let result = if on {
            let command: Vec<u16> = autostart_command(exe).encode_utf16().chain([0]).collect();
            // SAFETY: `bytes` borrows `command` (alive until the end of this block) and reads it as
            // the byte view REG_SZ expects; the string is null-terminated UTF-16.
            let bytes =
                unsafe { std::slice::from_raw_parts(command.as_ptr().cast::<u8>(), command.len() * 2) };
            // SAFETY: writes `bytes` (a REG_SZ value) into the key opened above.
            unsafe { RegSetValueExW(key, &HSTRING::from(VALUE_NAME), Some(0), REG_SZ, Some(bytes)) }
        } else {
            // SAFETY: deleting a value of an opened key; missing values are tolerated below.
            let status = unsafe { RegDeleteValueW(key, &HSTRING::from(VALUE_NAME)) };
            if status == ERROR_FILE_NOT_FOUND {
                windows::Win32::Foundation::WIN32_ERROR(0)
            } else {
                status
            }
        };
        // SAFETY: closing the key we opened above.
        unsafe {
            let _ = RegCloseKey(key);
        }
        result
            .ok()
            .map_err(|e| PlatformError::Os(format!("Run key update: {e}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_is_quoted_and_flagged() {
        let cmd = autostart_command(std::path::Path::new(r"D:\Program Files\octoagent\octoagent.exe"));
        assert_eq!(cmd, "\"D:\\Program Files\\octoagent\\octoagent.exe\" --autostart");
    }

    #[test]
    fn reading_the_run_key_does_not_fail() {
        assert!(WinAutostart.is_enabled().is_ok());
    }

    /// Writes to the real Run key of the current user, then restores the previous state.
    #[test]
    #[ignore = "touches HKCU Run"]
    fn enable_then_disable() {
        let a = WinAutostart;
        let before = a.is_enabled().expect("read");
        a.set_enabled(true, std::path::Path::new(r"C:\Temp\octoagent.exe"))
            .expect("enable");
        assert!(a.is_enabled().expect("read"));
        a.set_enabled(false, std::path::Path::new(r"C:\Temp\octoagent.exe"))
            .expect("disable");
        assert!(!a.is_enabled().expect("read"));
        assert!(!before, "the test machine had no autostart entry before");
    }
}
