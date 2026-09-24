//! OctoAgent spike: magnetic docking of a panel window beside a target
//! top-level window (Office apps, browsers, ...).
//!
//! Public API surface only; the actual implementation lives in
//! [`win`] (Windows) and everything else bails out at runtime.
//!
//! All coordinates exposed here are physical pixels unless stated otherwise.
//! `Docker` must be created and used on the UI thread that owns the panel
//! window and runs a message loop (WinEvent hooks are installed with
//! `WINEVENT_OUTOFCONTEXT`, whose callbacks run on the installing thread),
//! hence `Docker` is intentionally neither `Send` nor `Sync`.

pub mod geometry;

#[cfg(windows)]
mod win;

/// Raw HWND value (`hwnd.0 as isize`). Keeps the `windows` crate types out
/// of the public API.
pub type RawHwnd = isize;

/// Which side of the target window the panel docks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// Current docking state reported back through the `on_status` callback.
#[derive(Clone, Debug, PartialEq)]
pub enum DockStatus {
    Idle,
    Docked { target_title: String, process: String, side: Side },
    TargetMinimized,
    Lost { reason: String },
}

/// Latency statistics of the follow-the-target repositioning path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatencyStats {
    pub samples: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub max_us: u64,
    pub max_event_age_ms: u64,
}

/// Tuning knobs, all in device-independent pixels (96 dpi reference).
#[derive(Clone, Copy, Debug)]
pub struct DockConfig {
    pub snap_threshold_dip: i32,
    pub undock_threshold_dip: i32,
    pub gap_dip: i32,
}

impl Default for DockConfig {
    fn default() -> Self {
        Self { snap_threshold_dip: 24, undock_threshold_dip: 48, gap_dip: 0 }
    }
}

/// A top-level application window that the panel can snap to.
#[derive(Clone, Debug)]
pub struct WindowInfo {
    pub hwnd: RawHwnd,
    pub title: String,
    pub class: String,
    pub process: String,
    pub rect: Rect,
}

/// Rectangle in physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// The docking controller. See the module docs for threading requirements.
pub struct Docker {
    #[cfg(windows)]
    inner: win::DockerInner,
    #[cfg(not(windows))]
    _marker: std::marker::PhantomData<()>,
}

impl Docker {
    #[cfg(windows)]
    pub fn new(panel: RawHwnd, config: DockConfig, on_status: impl Fn(DockStatus) + 'static) -> anyhow::Result<Docker> {
        Ok(Docker { inner: win::DockerInner::new(panel, config, on_status)? })
    }

    #[cfg(not(windows))]
    pub fn new(_panel: RawHwnd, _config: DockConfig, _on_status: impl Fn(DockStatus) + 'static) -> anyhow::Result<Docker> {
        anyhow::bail!("docking is only implemented on Windows");
    }

    #[cfg(windows)]
    pub fn dock_to(&self, target: RawHwnd, side: Option<Side>) -> anyhow::Result<()> {
        self.inner.dock_to(target, side)
    }

    #[cfg(not(windows))]
    pub fn dock_to(&self, _target: RawHwnd, _side: Option<Side>) -> anyhow::Result<()> {
        anyhow::bail!("docking is only implemented on Windows");
    }

    #[cfg(windows)]
    pub fn dock_to_foreground(&self) -> anyhow::Result<()> {
        self.inner.dock_to_foreground()
    }

    #[cfg(not(windows))]
    pub fn dock_to_foreground(&self) -> anyhow::Result<()> {
        anyhow::bail!("docking is only implemented on Windows");
    }

    #[cfg(windows)]
    pub fn undock(&self) {
        self.inner.undock();
    }

    #[cfg(not(windows))]
    pub fn undock(&self) {}

    #[cfg(windows)]
    pub fn is_docked(&self) -> bool {
        self.inner.is_docked()
    }

    #[cfg(not(windows))]
    pub fn is_docked(&self) -> bool {
        false
    }

    #[cfg(windows)]
    pub fn latency(&self) -> LatencyStats {
        self.inner.latency()
    }

    #[cfg(not(windows))]
    pub fn latency(&self) -> LatencyStats {
        LatencyStats::default()
    }

    #[cfg(windows)]
    pub fn candidates(&self) -> Vec<WindowInfo> {
        self.inner.candidates()
    }

    #[cfg(not(windows))]
    pub fn candidates(&self) -> Vec<WindowInfo> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_config_defaults() {
        let c = DockConfig::default();
        assert_eq!(c.snap_threshold_dip, 24);
        assert_eq!(c.undock_threshold_dip, 48);
        assert_eq!(c.gap_dip, 0);
    }

    #[test]
    fn rect_width_height() {
        let r = Rect { left: 5, top: 7, right: 105, bottom: 207 };
        assert_eq!(r.width(), 100);
        assert_eq!(r.height(), 200);
    }

    #[test]
    fn default_rect_is_zero() {
        let r = Rect::default();
        assert_eq!(r.width(), 0);
        assert_eq!(r.height(), 0);
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_stubs_bail() {
        assert!(Docker::new(0, DockConfig::default(), |_| {}).is_err());
    }
}
