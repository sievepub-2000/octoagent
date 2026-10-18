//! Platform abstraction (§5). Business crates depend only on these traits;
//! `oa-platform-windows` (and later `oa-platform-macos`) implement them.
//!
//! Coordinates are physical pixels. Traits marked "UI thread" must be called on
//! the thread that runs the UI event loop, because their callbacks are delivered
//! there (WinEvent out-of-context hooks / AXObserver run loops).

use oa_core::{AppIdentity, PhysRect, WindowId, WindowRef};

/// Errors raised by platform implementations.
#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[error("window {0:?} not found or no longer valid")]
    WindowGone(WindowId),
    #[error("operation not supported on this platform: {0}")]
    Unsupported(&'static str),
    #[error("permission required: {0}")]
    PermissionDenied(&'static str),
    #[error("os error: {0}")]
    Os(String),
}

impl oa_core::error::HasErrorCode for PlatformError {
    fn code(&self) -> oa_core::ErrorCode {
        use oa_core::error::ErrorDomain::Plat;
        let n = match self {
            Self::WindowGone(_) => 1,
            Self::Unsupported(_) => 2,
            Self::PermissionDenied(_) => 3,
            Self::Os(_) => 4,
        };
        oa_core::ErrorCode::new(Plat, n)
    }
}

/// Result alias for platform calls.
pub type PResult<T> = Result<T, PlatformError>;

/// Window visibility state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowState {
    Normal,
    Minimized,
    Maximized,
    FullScreen,
    Hidden,
}

/// Which windows `enumerate` returns.
#[derive(Clone, Debug, Default)]
pub struct WindowFilter {
    /// Exclude windows of this process id (the panel itself).
    pub exclude_pid: Option<u32>,
    /// Minimum visible width/height in physical pixels.
    pub min_size: i32,
    /// Only windows whose app classification has an object model.
    pub office_only: bool,
}

/// Flags for `set_frame`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameFlags {
    pub no_activate: bool,
    pub keep_z_order: bool,
}

/// Top-level window queries and manipulation.
pub trait WindowSystem: Send + Sync {
    fn enumerate(&self, filter: &WindowFilter) -> PResult<Vec<WindowRef>>;
    fn describe(&self, id: WindowId) -> PResult<WindowRef>;
    /// Visible frame (Windows: DWM extended frame bounds, excludes invisible resize borders).
    fn frame(&self, id: WindowId) -> PResult<PhysRect>;
    /// Work area of the monitor the window is on.
    fn work_area(&self, id: WindowId) -> PResult<PhysRect>;
    /// DPI scale factor (1.0 = 96 dpi).
    fn scale_factor(&self, id: WindowId) -> PResult<f64>;
    fn foreground(&self) -> PResult<Option<WindowRef>>;
    fn state(&self, id: WindowId) -> PResult<WindowState>;
    fn set_frame(&self, id: WindowId, rect: PhysRect, flags: FrameFlags) -> PResult<()>;
    /// Maximize a window again (undocking puts back a window that was maximized before the panel
    /// narrowed it). A minimized window stays minimized and comes back maximized when restored.
    fn maximize(&self, id: WindowId) -> PResult<()> {
        let _ = id;
        Err(PlatformError::Unsupported("maximize"))
    }
    /// The visible frame a maximized (or minimized) window goes back to when the user restores it
    /// (Windows: the placement's normal position). `None` when the platform cannot tell.
    fn normal_frame(&self, id: WindowId) -> PResult<Option<PhysRect>> {
        let _ = id;
        Ok(None)
    }
    /// Keep `panel` above `owner` without being globally topmost (Windows: GWLP_HWNDPARENT). `None` clears.
    fn set_owner(&self, panel: WindowId, owner: Option<WindowId>) -> PResult<()>;
    fn show(&self, id: WindowId, visible: bool) -> PResult<()>;
    fn set_topmost(&self, id: WindowId, topmost: bool) -> PResult<()>;
    fn bring_to_front(&self, id: WindowId) -> PResult<()>;
    fn current_pid(&self) -> u32;
    /// Identify the program behind a window (executable version, Office product, bitness).
    ///
    /// Runs at the moment of docking and must stay fast (< 50 ms): the Windows
    /// implementation reads the file-version resource plus the Click-to-run registry
    /// keys and nothing else (§11.7). Windows 10+ only.
    fn identify(&self, window: &WindowRef) -> PResult<AppIdentity>;
}

/// Geometry / lifecycle events of a watched window.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowEvent {
    Moved(PhysRect),
    Minimized,
    Restored(PhysRect),
    Destroyed,
    Foreground(bool),
}

/// The panel's own move/size loop, used for magnetic snapping and for dragging a docked pair.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OwnMoveEvent {
    Started,
    /// The panel's rectangle changed (fires continuously during a drag, and also whenever the
    /// panel is moved programmatically — consumers must know which case they are in).
    Moving(PhysRect),
    Ended(PhysRect),
}

/// Keeps a subscription alive; dropping it unhooks.
pub struct WatchHandle(pub Box<dyn std::any::Any>);

/// Event subscriptions. UI thread only; callbacks run on the UI thread.
pub trait WindowTracker {
    fn watch(&self, id: WindowId, sink: Box<dyn Fn(WindowEvent)>) -> PResult<WatchHandle>;
    fn watch_own_moves(&self, panel: WindowId, sink: Box<dyn Fn(OwnMoveEvent)>) -> PResult<WatchHandle>;
}

/// Background effect behind the (transparent) panel window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BackdropEffect {
    None,
    Blur { tint: [u8; 4] },
    Acrylic { tint: [u8; 4] },
    Mica { dark: bool },
    Vibrancy,
}

/// Applies system backdrop effects to a raw window handle.
pub trait Backdrop {
    /// Returns the effect actually applied (falls back when unsupported, e.g. Mica on Windows 10).
    fn apply(&self, window: WindowId, effect: BackdropEffect) -> PResult<BackdropEffect>;
    /// True while the OS reports "transparency effects" disabled, a remote session, or battery saver.
    fn prefers_opaque(&self) -> bool;
}

/// User activity observed while the agent is typing (§9.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserActivity {
    Key,
    Mouse,
}

/// Keyboard injection and user-activity monitoring.
pub trait Input: Send + Sync {
    /// Unicode text injection into the focused control of `target` (bypasses IME). Brings `target` to the foreground.
    fn type_text(&self, target: WindowId, text: &str) -> PResult<()>;
    /// Starts monitoring real (non-injected) keyboard/mouse input in `target_pid`'s windows.
    fn monitor_user(
        &self,
        target_pid: u32,
        sink: Box<dyn Fn(UserActivity) + Send + Sync>,
    ) -> PResult<WatchHandle>;
    /// True while an IME composition is in progress in the foreground window.
    fn ime_composing(&self) -> bool;
}

/// Text snapshot read through accessibility APIs (non-Office windows).
#[derive(Clone, Debug, PartialEq)]
pub struct TextSnapshot {
    pub text: String,
    pub selection: Option<String>,
    pub truncated: bool,
}

/// UI Automation / AX text reading.
pub trait AccessibilityReader: Send + Sync {
    fn document_text(&self, id: WindowId, limit_chars: usize) -> PResult<Option<TextSnapshot>>;
}

/// OCR result line with its bounding box (physical pixels relative to the image).
#[derive(Clone, Debug, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub rect: PhysRect,
}

/// Offline OCR (Windows.Media.Ocr / Vision).
pub trait Ocr: Send + Sync {
    /// `rgba` is tightly packed 8-bit RGBA. `langs` are BCP-47 tags; empty = user profile languages.
    fn recognize(&self, width: u32, height: u32, rgba: &[u8], langs: &[String]) -> PResult<Vec<OcrLine>>;
    fn languages(&self) -> Vec<String>;
}

/// Screen capture of a region (physical pixels, virtual-screen coordinates).
pub trait ScreenCapture: Send + Sync {
    fn capture(&self, rect: PhysRect) -> PResult<(u32, u32, Vec<u8>)>;
    fn capture_window(&self, id: WindowId) -> PResult<(u32, u32, Vec<u8>)>;
}

/// Login-item / Run-key registration.
pub trait Autostart: Send + Sync {
    fn is_enabled(&self) -> PResult<bool>;
    fn set_enabled(&self, on: bool, exe: &std::path::Path) -> PResult<()>;
}

/// Everything the app needs from the OS, bundled for dependency injection.
pub struct Platform {
    pub windows: std::sync::Arc<dyn WindowSystem>,
    pub input: std::sync::Arc<dyn Input>,
    pub reader: std::sync::Arc<dyn AccessibilityReader>,
    pub ocr: std::sync::Arc<dyn Ocr>,
    pub capture: std::sync::Arc<dyn ScreenCapture>,
    pub autostart: std::sync::Arc<dyn Autostart>,
}
