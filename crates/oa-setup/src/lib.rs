//! OctoAgent's installer (E4): one executable with a zip appended to it.
//!
//! From 0.1.8 the zip carries a Windows Installer package (`OctoAgent-<version>.msi`, written by
//! `cargo xtask dist` in pure Rust) and this program is only its bootstrapper: it unpacks the
//! package, removes an OctoAgent the old setup program installed, and runs `msiexec` with a log.
//! Installing, repairing, upgrading and uninstalling are then Windows Installer's own ("Apps &
//! features", `msiexec /x`); the default folder is `D:\Program Files\OctoAgent`, else
//! `%ProgramFiles%\OctoAgent`. User data lives apart in `%APPDATA%` / `%LOCALAPPDATA%\OctoAgent`
//! and survives upgrades.
//!
//! A zip without a package is the old format — the program files themselves, installed by this
//! program with its own Start-menu shortcut, "Apps & features" entry and `uninstall.exe`; that
//! path stays so old installations can still be uninstalled. No WiX, no Inno Setup.
//!
//! The layout, payload and uninstall logic are platform-independent and tested everywhere; the
//! Windows parts (shortcuts, registry, dialogs, elevation) are in `win`.

pub mod layout;
pub mod options;
pub mod payload;

#[cfg(windows)]
pub mod a11y;
#[cfg(windows)]
pub mod folder_page;
#[cfg(windows)]
pub mod win;

/// Registry key name and Start-menu shortcut name.
pub const APP_NAME: &str = "OctoAgent";
/// The program inside the payload.
pub const MAIN_EXE: &str = "octoagent.exe";
/// The uninstaller written next to it.
pub const UNINSTALL_EXE: &str = "uninstall.exe";
