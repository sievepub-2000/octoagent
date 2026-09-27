//! OctoAgent's installer (E4): one executable that carries the program as a zip appended to it,
//! installs it (default `D:\Program Files\octoagent`, else `%ProgramFiles%\OctoAgent`), adds a
//! Start-menu shortcut and an "Apps & features" entry, and uninstalls again — optionally with the
//! user's data, which lives apart in `%APPDATA%` / `%LOCALAPPDATA%\OctoAgent` and survives
//! upgrades. No WiX, no Inno Setup, no other tool: `cargo xtask dist` builds it.
//!
//! The layout, payload and uninstall logic are platform-independent and tested everywhere; the
//! Windows parts (shortcuts, registry, dialogs, elevation) are in `win`.

pub mod layout;
pub mod payload;

#[cfg(windows)]
pub mod win;

/// Registry key name and Start-menu shortcut name.
pub const APP_NAME: &str = "OctoAgent";
/// The program inside the payload.
pub const MAIN_EXE: &str = "octoagent.exe";
/// The uninstaller written next to it.
pub const UNINSTALL_EXE: &str = "uninstall.exe";
