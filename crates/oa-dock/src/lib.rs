//! OctoAgent docking engine (chapters 5 and 7).
//!
//! Platform-independent state machine + geometry ([`state`], [`geometry`]) plus
//! a Windows WinEvent source ([`win`]). All window manipulation goes through
//! [`oa_platform::WindowSystem`]; only the event hooks are Windows-specific.
//!
//! Coordinates exposed here are physical pixels unless stated otherwise;
//! [`DockConfig`] thresholds are device-independent pixels (96 dpi reference)
//! and are converted per target window via `WindowSystem::scale_factor`.
//!
//! Threading: one [`Dock`] per panel, created and used on the thread that owns
//! the panel window and runs the message loop (WinEvent hooks installed with
//! `WINEVENT_OUTOFCONTEXT` deliver callbacks on the installing thread), hence
//! [`Dock`] is intentionally neither `Send` nor `Sync`.

// SAFETY: the only `unsafe` code lives in `win.rs` (Win32 WinEvent hooks with
// out-of-context delivery); the contract is documented per block there.
#![allow(
    unsafe_code,
    reason = "Win32 WinEvent hooks in win.rs are the only unsafe code"
)]

pub mod geometry;
mod state;
#[cfg(windows)]
pub mod win;

// Unit tests live in `tests_engine.rs` (drives the engine through the public
// `Dock` API with the fakes below).
#[cfg(test)]
pub mod fake;
#[cfg(test)]
mod tests_engine;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use oa_core::WindowId;
use oa_core::bus::{DockSide, DockState};
use oa_platform::{OwnMoveEvent, PResult, PlatformError, WindowSystem, WindowTracker};

use crate::geometry::MaximizedBehavior;
use crate::state::DockInner;

/// Tuning knobs; all values are device-independent pixels (96 dpi reference).
#[derive(Clone, Copy, Debug)]
pub struct DockConfig {
    /// Magnetic snap distance when the user drops the panel (搂7.4).
    pub snap_threshold_dip: i32,
    /// Drag-away distance that undocks (搂7.4). Only used when `undock_by_drag` is on.
    pub undock_threshold_dip: i32,
    /// Whether dragging a docked panel far enough separates it from the target.
    ///
    /// Off by default: a docked panel and its document window move as one unit, and separating
    /// them is an explicit action (the detach button), not a side effect of dragging.
    pub undock_by_drag: bool,
    /// Gap between panel and target edge.
    pub gap_dip: i32,
    /// What to do when the panel does not fit next to the target.
    pub maximized: MaximizedBehavior,
    /// Hide the panel while the target is in fullscreen.
    pub hide_in_fullscreen: bool,
    /// Minimum panel width.
    pub min_width_dip: i32,
    /// Maximum panel width.
    pub max_width_dip: i32,
}

impl Default for DockConfig {
    fn default() -> Self {
        Self {
            snap_threshold_dip: 24,
            undock_threshold_dip: 48,
            undock_by_drag: false,
            gap_dip: 0,
            maximized: MaximizedBehavior::Squeeze,
            hide_in_fullscreen: true,
            min_width_dip: 320,
            max_width_dip: 640,
        }
    }
}

/// Per-application docking memory (`dock.side_by_app` settings persistence).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Memory {
    /// Last used dock side, keyed by lowercased process name.
    pub side_by_app: BTreeMap<String, DockSide>,
    /// Last used panel width in dip, keyed by lowercased process name.
    pub width_by_app: BTreeMap<String, i32>,
}

/// Latency statistics of the follow-the-target repositioning path (搂7.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Latency {
    pub samples: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub max_us: u64,
}

/// Notifications emitted by the engine (same thread as the engine).
#[derive(Clone, Debug, PartialEq)]
pub enum DockEvent {
    /// State change (Docked / TargetHidden / Lost / Floating).
    State(DockState),
    /// One follow reposition completed (diagnostics; no need to render each one).
    Followed { us: u64 },
    /// The panel was maximized (`true`) or restored (`false`), by the user or by moving it.
    Maximized(bool),
}

/// The docking engine; one instance per panel. See the module docs for the
/// threading requirements.
pub struct Dock {
    inner: Rc<RefCell<DockInner>>,
}

impl Dock {
    /// `panel` is the panel window; `on_event` is called on state changes
    /// (same thread). `windows` comes from `oa_platform::Platform::windows`,
    /// `tracker` from this crate's `win::WinTracker` (on Windows).
    pub fn new(
        panel: WindowId,
        windows: Rc<dyn WindowSystem>,
        tracker: Rc<dyn WindowTracker>,
        config: DockConfig,
        on_event: Box<dyn Fn(DockEvent)>,
    ) -> PResult<Dock> {
        let inner = Rc::new(RefCell::new(DockInner::new(
            panel,
            windows,
            Rc::clone(&tracker),
            config,
            Rc::from(on_event),
        )));
        inner.borrow_mut().set_self(Rc::downgrade(&inner));
        // Route the panel's own move/size loop into the engine. The closure
        // holds a Weak so dropping the Dock unhooks cleanly.
        let weak = Rc::downgrade(&inner);
        let sink: Box<dyn Fn(OwnMoveEvent)> = Box::new(move |ev| {
            if let Some(cell) = weak.upgrade() {
                // A WinEvent can arrive while the engine is inside a call of its own (a
                // cross-process SetWindowPos waits and dispatches). Re-entering would panic inside
                // a Windows callback, which aborts the process; the engine re-reads every frame on
                // the next event anyway, so a nested event is simply dropped.
                match cell.try_borrow_mut() {
                    Ok(mut inner) => inner.on_own_move(ev),
                    Err(_) => tracing::trace!("nested panel move event dropped"),
                }
            }
        });
        let own = tracker.watch_own_moves(panel, sink)?;
        inner.borrow_mut().set_own_watch(Some(own));
        Ok(Dock { inner })
    }

    /// Current state machine state (搂7.1).
    pub fn state(&self) -> DockState {
        self.inner.borrow().state()
    }

    /// Dock to `target`; `side == None` uses the per-process memory.
    ///
    /// While docked, the engine subscribes to the target's events; the handle
    /// lives as long as the returned guard-like subscription (until the next
    /// dock/undock or drop of `Dock`).
    pub fn dock_to(&self, target: WindowId, side: Option<DockSide>) -> PResult<()> {
        // The engine subscribes to the target itself (for every docking path).
        self.inner.borrow_mut().dock_to(target, side)
    }

    /// Allow docking to this one window although its program is no dock target: a window
    /// OctoAgent opened for the user itself, such as a PDF shown in the browser.
    pub fn allow_window(&self, id: WindowId) {
        self.inner.borrow_mut().allow_window(id);
    }

    /// Process names (any case) the user allows as dock targets besides the supported document
    /// apps (`dock.custom_apps`).
    pub fn set_extra_dockable(&self, processes: Vec<String>) {
        self.inner.borrow_mut().set_extra_dockable(processes);
    }

    /// Dock to the current foreground window (the app layer runs the picking
    /// countdown, 搂7.1).
    pub fn dock_to_foreground(&self) -> PResult<()> {
        self.inner.borrow_mut().dock_to_foreground().map(|_| ())
    }

    /// Undock: clear the owner relationship, keep the panel in place.
    pub fn undock(&self) {
        self.inner.borrow_mut().undock();
    }

    /// Flip the panel to the other side of the target.
    pub fn swap_side(&self) -> PResult<()> {
        let Some((target, cur)) = self.inner.borrow().docked_target_side() else {
            return Err(PlatformError::Unsupported("not docked"));
        };
        let side = match cur {
            DockSide::Left => DockSide::Right,
            DockSide::Right => DockSide::Left,
        };
        // dock_to re-installs the watch and re-places on the other side.
        self.dock_to(target, Some(side))
    }

    /// The panel window this engine drives.
    pub fn panel(&self) -> WindowId {
        self.inner.borrow().panel()
    }

    /// Current panel width in logical pixels (what gets remembered per app).
    pub fn panel_width_dip(&self) -> i32 {
        self.inner.borrow().panel_width_dip()
    }

    /// Re-place the panel after the user changed its width (dip); remembers
    /// the width per process.
    pub fn set_panel_width(&self, dip: i32) -> PResult<()> {
        self.inner.borrow_mut().set_panel_width(dip)
    }

    /// Maximize the panel (a docked one is detached first), or restore it: docked again to the
    /// same window and side when that window is still there, else floating at its old rectangle.
    /// Returns whether it is maximized now.
    pub fn toggle_maximized(&self) -> PResult<bool> {
        self.inner.borrow_mut().toggle_panel_maximized()
    }

    /// True while the panel is maximized.
    pub fn maximized(&self) -> bool {
        self.inner.borrow().panel_maximized()
    }

    /// Fold the panel away beside the target so only its grip shows, or bring it back (搂7.4).
    /// The panel stays docked either way.
    pub fn set_collapsed(&self, on: bool) -> PResult<()> {
        self.inner.borrow_mut().set_collapsed(on)
    }

    /// True while the panel is folded away.
    pub fn collapsed(&self) -> bool {
        self.inner.borrow().collapsed()
    }

    /// Snap-admissible windows (excludes this panel and other panels).
    pub fn candidates(&self) -> Vec<oa_core::WindowRef> {
        self.inner.borrow().candidates()
    }

    /// Called when the user finished dragging the panel: snap to the nearest
    /// admissible edge if within threshold (搂7.4). True if docked.
    pub fn try_snap_after_drag(&self) -> bool {
        self.inner.borrow_mut().try_snap_after_drag()
    }

    /// While docked and dragged by the user: undock past the threshold, else
    /// snap back (搂7.4). True if undocked.
    pub fn check_drag_away(&self) -> bool {
        self.inner.borrow_mut().check_drag_away()
    }

    /// Follow-latency statistics.
    pub fn latency(&self) -> Latency {
        self.inner.borrow().latency()
    }

    /// Per-app side/width memory for settings persistence.
    pub fn memory(&self) -> Memory {
        self.inner.borrow().memory()
    }

    /// Load persisted memory (call once at startup).
    pub fn set_memory(&self, m: Memory) {
        self.inner.borrow_mut().set_memory(m);
    }

    /// Update the tuning knobs at runtime.
    pub fn set_config(&self, c: DockConfig) {
        self.inner.borrow_mut().set_config(c);
    }

    /// Move from `Lost` back to `Floating` after the notice was shown.
    pub fn reset_to_floating(&self) {
        self.inner.borrow_mut().reset_to_floating();
    }
}
