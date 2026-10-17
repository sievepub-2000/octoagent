//! Desktop control for the agent (E3): other programs driven through UI Automation, the way the
//! Cua Driver evaluation recommended (docs/实测-CuaDriver-Windows-2026-09-25.md) but without its
//! binary. A snapshot lists a window's usable elements with tokens; actions go through UI
//! Automation patterns or window messages in the background first, and are read back where
//! possible. Only when that cannot work does the agent take the foreground (a real click, real
//! typing), and every such call needs the user's approval. Office windows are refused: Office is
//! driven through its object model (`oa-office-com`).
//!
//! Windows only; elsewhere only the platform-independent [`model`] is built.

pub mod model;

/// Notepad / WordPad as a live text window for `editor.read` / `editor.edit`.
#[cfg(windows)]
pub mod editor;

#[cfg(windows)]
mod tools;
#[cfg(windows)]
pub use tools::VISION;
#[cfg(windows)]
mod worker;

#[cfg(windows)]
pub use tools::{DesktopPlugin, desktop_tools};
#[cfg(windows)]
pub use worker::Desktop;
