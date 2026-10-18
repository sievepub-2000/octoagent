//! Platform-independent docking state machine (§7.1 – §7.4).
//!
//! [`DockInner`] holds all logic: it only talks to the OS through
//! [`oa_platform::WindowSystem`], so it is fully testable with an in-memory
//! fake. Event delivery (WinEvent hooks) lives in `win.rs` and feeds
//! [`DockInner::on_window_event`] / [`DockInner::on_own_move`] on the UI thread.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Instant;

use oa_core::bus::{DockSide, DockState};
use oa_core::{PhysRect, WindowId, WindowRef};
use oa_platform::{FrameFlags, PResult, WindowFilter, WindowSystem, WindowTracker};
use oa_platform::{OwnMoveEvent, WindowEvent};

use crate::geometry::{self, MaximizedBehavior, Placement};
use crate::{DockConfig, DockEvent, Latency, Memory};

/// Which kind of drag is in progress (panel dragged by the user).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    None,
    /// Drag started while floating; resolve on drop via magnetic snapping.
    Floating,
    /// Drag started while docked; undock past the threshold, else snap back.
    Docked,
}

/// Everything the engine remembers per successful dock, for restoring the
/// target after Squeeze mode and for undocking.
struct DockedInfo {
    target: WindowRef,
    side: DockSide,
    overlay: bool,
    /// Where the panel currently sits (expected rect).
    panel_rect: PhysRect,
    /// Target rect before we squeezed it (Squeeze mode only).
    squeezed_from: Option<PhysRect>,
    /// The target was maximized when we narrowed it: undocking maximizes it again (narrowing
    /// restores it, so putting the rectangle back alone left a full-size but un-maximized window).
    was_maximized: bool,
    /// Set while the target fills the space beside the panel because it was maximized while
    /// docked: Windows no longer sees it as maximized, so its maximize button reads "maximize"
    /// again, and the next click on it (or a title-bar double-click) means "restore".
    max_pin: Option<MaxPin>,
}

/// What restoring a target that was narrowed from maximized goes back to.
#[derive(Clone, Copy, Debug)]
struct MaxPin {
    /// The window's own restore rectangle from before it was maximized.
    normal: Option<PhysRect>,
    /// `squeezed_from` / `was_maximized` from before the maximize, for undocking afterwards.
    prev_squeezed_from: Option<PhysRect>,
    prev_was_maximized: bool,
}

/// The panel filling the work area after the user asked for it to be maximized.
#[derive(Clone, Copy, Debug)]
struct PanelMax {
    /// Where the panel goes back to when it is restored floating.
    restore: PhysRect,
    /// The window and side it was docked to, if it was: restoring docks it there again.
    redock: Option<(WindowId, DockSide)>,
    /// The rectangle it was given; a move or resize away from it ends the maximized state.
    filled: PhysRect,
}

/// Platform-independent docking engine. One instance per panel.
///
/// Not `Send`/`Sync`: it must live on the thread that owns the panel window
/// and runs the message loop, because WinEvent callbacks are delivered there.
pub(crate) struct DockInner {
    panel: WindowId,
    windows: Rc<dyn WindowSystem>,
    tracker: Rc<dyn WindowTracker>,
    config: DockConfig,
    on_event: Rc<dyn Fn(DockEvent)>,
    state: DockState,
    docked: Option<DockedInfo>,
    /// Target rect remembered while hidden (minimized / fullscreen), used to
    /// tell restore from a fullscreen exit.
    hidden_target_rect: Option<PhysRect>,
    drag: Drag,
    /// Panel rect when the current move/size loop started: a loop that changed the size was a
    /// resize, and a resize must never snap the panel to anything.
    drag_start: Option<PhysRect>,
    /// Extra process names (lowercase) the user allowed as dock targets (`dock.custom_apps`).
    extra_dockable: Vec<String>,
    /// Single windows OctoAgent opened for the user and may dock to although their program is
    /// not a dock target (a PDF shown in the browser, see [`Self::allow_window`]).
    extra_windows: Vec<WindowId>,
    /// Panel width in logical pixels (dip), remembered per process.
    panel_width_dip: i32,
    /// Set while the panel is maximized (title-bar button or double-click).
    panel_max: Option<PanelMax>,
    /// Folded away next to the target: only the collapse grip stays visible (§7.4).
    collapsed: bool,
    memory: Memory,
    latency_samples: Vec<u64>,
    target_watch: Option<oa_platform::WatchHandle>,
    own_watch: Option<oa_platform::WatchHandle>,
    /// This engine's own cell, so every docking path — including the snap that happens inside a
    /// drag-end event — can subscribe to the target's moves itself.
    self_weak: Weak<RefCell<DockInner>>,
}

/// Follow-the-target repositioning: no activate, no z-order churn (§7.3).
const FOLLOW_FLAGS: FrameFlags = FrameFlags {
    no_activate: true,
    keep_z_order: true,
};

/// Raise the panel to the top of the z-order without activating it.
const RAISE_FLAGS: FrameFlags = FrameFlags {
    no_activate: true,
    keep_z_order: false,
};

/// Width of the collapsed panel: the grip drawn by `CollapseRail`, in dip.
const COLLAPSED_WIDTH_DIP: i32 = 14;

/// Narrowest a document window is made when the docked panel is widened into it, in dip.
const MIN_TARGET_DIP: i32 = 320;

impl DockInner {
    /// Create the engine in the `Floating` state. Watch handles are installed
    /// later via [`Self::set_watches`] by the owner (`crate::Dock`).
    pub(crate) fn new(
        panel: WindowId,
        windows: Rc<dyn WindowSystem>,
        tracker: Rc<dyn WindowTracker>,
        config: DockConfig,
        on_event: Rc<dyn Fn(DockEvent)>,
    ) -> Self {
        let panel_width_dip = 360;
        Self {
            panel,
            windows,
            tracker,
            config,
            on_event,
            state: DockState::Floating,
            docked: None,
            hidden_target_rect: None,
            drag: Drag::None,
            drag_start: None,
            extra_dockable: Vec::new(),
            extra_windows: Vec::new(),
            panel_width_dip,
            panel_max: None,
            collapsed: false,
            memory: Memory::default(),
            latency_samples: Vec::new(),
            target_watch: None,
            own_watch: None,
            self_weak: Weak::new(),
        }
    }

    /// Give the engine a handle to its own cell (set once by `crate::Dock::new`).
    pub(crate) fn set_self(&mut self, me: Weak<RefCell<DockInner>>) {
        self.self_weak = me;
    }

    /// Subscribe to `target`'s moves / minimize / close, routing them back into this engine.
    fn watch_target(&self, target: WindowId) -> PResult<oa_platform::WatchHandle> {
        let weak = self.self_weak.clone();
        let sink: Box<dyn Fn(WindowEvent)> = Box::new(move |ev| {
            if let Some(cell) = weak.upgrade() {
                // See `crate::Dock::new`: a nested event is dropped rather than re-entering.
                match cell.try_borrow_mut() {
                    Ok(mut inner) => inner.on_window_event(ev),
                    Err(_) => tracing::trace!("nested target event dropped"),
                }
            }
        });
        self.tracker.watch(target, sink)
    }

    /// The panel window this engine drives.
    pub(crate) fn panel(&self) -> WindowId {
        self.panel
    }

    /// `(target, side)` when docked, for `Dock::swap_side`.
    pub(crate) fn docked_target_side(&self) -> Option<(WindowId, DockSide)> {
        self.docked.as_ref().map(|i| (i.target.id, i.side))
    }

    /// Keep the panel's own move/size watch handle alive inside the engine.
    pub(crate) fn set_own_watch(&mut self, own: Option<oa_platform::WatchHandle>) {
        self.own_watch = own;
    }

    pub(crate) fn state(&self) -> DockState {
        self.state.clone()
    }

    pub(crate) fn set_config(&mut self, c: DockConfig) {
        self.config = c;
    }

    pub(crate) fn memory(&self) -> Memory {
        self.memory.clone()
    }

    pub(crate) fn set_memory(&mut self, m: Memory) {
        self.memory = m;
    }

    pub(crate) fn latency(&self) -> Latency {
        let mut sorted = self.latency_samples.clone();
        sorted.sort_unstable();
        Latency {
            samples: sorted.len() as u64,
            p50_us: geometry::percentile(&sorted, 50.0),
            p95_us: geometry::percentile(&sorted, 95.0),
            max_us: sorted.last().copied().unwrap_or(0),
        }
    }

    /// Extra process names the user allows as dock targets (`dock.custom_apps`).
    pub(crate) fn set_extra_dockable(&mut self, processes: Vec<String>) {
        self.extra_dockable = processes
            .into_iter()
            .map(|p| p.trim().to_lowercase())
            .filter(|p| !p.is_empty())
            .collect();
    }

    /// Let the panel dock to this one window although its program is no dock target. Window ids
    /// die with their window; the list stays short (the oldest go first).
    pub(crate) fn allow_window(&mut self, id: WindowId) {
        if !self.extra_windows.contains(&id) {
            if self.extra_windows.len() >= 16 {
                self.extra_windows.remove(0);
            }
            self.extra_windows.push(id);
        }
    }

    /// Whether the panel may dock to `w`: a document window of a supported app, or one the user
    /// listed. Anything else (browsers, chat apps, IDEs…) is never a target — docking makes the
    /// two windows move as one, so a wrong target drags an unrelated app around.
    pub(crate) fn admissible(&self, w: &WindowRef) -> bool {
        w.id != self.panel
            && (w.app.is_dockable()
                || self.extra_windows.contains(&w.id)
                || self.extra_dockable.iter().any(|p| *p == w.process.to_lowercase()))
    }

    /// Admissible snap targets: supported document windows other than our own panel.
    pub(crate) fn candidates(&self) -> Vec<WindowRef> {
        let filter = WindowFilter {
            exclude_pid: Some(self.windows.current_pid()),
            ..Default::default()
        };
        match self.windows.enumerate(&filter) {
            Ok(list) => list.into_iter().filter(|w| self.admissible(w)).collect(),
            Err(e) => {
                tracing::warn!(error = %e, "candidate enumeration failed");
                Vec::new()
            }
        }
    }

    fn emit(&self, ev: DockEvent) {
        (self.on_event)(ev);
    }

    fn set_state(&mut self, s: DockState) {
        if self.state != s {
            self.state = s.clone();
            self.emit(DockEvent::State(s));
        }
    }

    /// Width the panel should occupy right now: the grip alone while collapsed.
    fn effective_width_dip(&self) -> i32 {
        if self.collapsed {
            COLLAPSED_WIDTH_DIP
        } else {
            self.panel_width_dip
        }
    }

    fn panel_width_phys(&self, target: WindowId) -> i32 {
        let f = self.windows.scale_factor(target).unwrap_or(1.0);
        geometry::scale(self.effective_width_dip(), f).max(1)
    }

    fn gap_phys(&self, target: WindowId) -> i32 {
        let f = self.windows.scale_factor(target).unwrap_or(1.0);
        geometry::scale(self.config.gap_dip, f)
    }

    fn undock_threshold_phys(&self, target: WindowId) -> i32 {
        let f = self.windows.scale_factor(target).unwrap_or(1.0);
        geometry::scale(self.config.undock_threshold_dip, f)
    }

    fn snap_threshold_phys(&self, target: WindowId) -> i32 {
        let f = self.windows.scale_factor(target).unwrap_or(1.0);
        geometry::scale(self.config.snap_threshold_dip, f)
    }

    /// Clamp the remembered panel width to the configured dip bounds.
    fn clamp_width(&self, dip: i32) -> i32 {
        dip.max(self.config.min_width_dip)
            .min(self.config.max_width_dip)
            .max(1)
    }

    fn clear_docked(&mut self) {
        self.docked = None;
        self.hidden_target_rect = None;
        self.target_watch = None;
        let _ = self.windows.set_owner(self.panel, None);
        let _ = self.windows.show(self.panel, true);
    }

    /// Dock to `target`; `side == None` uses the per-process memory, defaulting
    /// to the side with more free space (§7.2 step 2).
    pub(crate) fn dock_to(&mut self, target: WindowId, side: Option<DockSide>) -> PResult<()> {
        let wref = self.windows.describe(target)?;
        if !self.admissible(&wref) {
            return Err(oa_platform::PlatformError::Unsupported(
                "not a document window the panel can dock to (Office, WPS, PDF, text editors, or dock.custom_apps)",
            ));
        }
        let mut side = side;
        if side.is_none() {
            let key = wref.process.to_lowercase();
            side = self.memory.side_by_app.get(&key).copied();
        }
        // Docking again (swap side, or another window): first give the window narrowed for the
        // current dock its size back, so it is measured afresh — swapping sides narrowed it by the
        // panel's width each time, and a window left for another one stayed narrowed.
        if self.docked.as_ref().is_some_and(|i| i.squeezed_from.is_some()) {
            self.restore_target();
            if let Some(info) = self.docked.as_mut() {
                info.squeezed_from = None;
                info.was_maximized = false;
                info.max_pin = None;
            }
        }
        // Subscribe before moving anything, so no move of the target is missed. Every docking
        // path comes through here (menu, pick, swap, and the snap at the end of a drag — which
        // used to dock without subscribing, so the panel never followed the document window).
        let watch = self.watch_target(target)?;
        let panel_w = self.panel_width_phys(target);
        let gap = self.gap_phys(target);
        let work = self.windows.work_area(target)?;
        let mut target_rect = self.windows.frame(target)?;

        // Squeeze mode: narrow the target to make room, remember its rect.
        let mut squeezed_from = None;
        let mut was_maximized = false;
        let mut max_pin = None;
        if self.config.maximized == MaximizedBehavior::Squeeze {
            let needed = match side.unwrap_or(DockSide::Right) {
                DockSide::Right => target_rect.right() + gap + panel_w,
                DockSide::Left => target_rect.x - gap - panel_w,
            };
            let fits = match side.unwrap_or(DockSide::Right) {
                DockSide::Right => needed <= work.right(),
                DockSide::Left => needed >= work.x,
            };
            if !fits {
                let before = target_rect;
                // A maximized frame reaches past the work area: squeeze within the work area.
                was_maximized = matches!(
                    self.windows.state(target),
                    Ok(oa_platform::WindowState::Maximized)
                );
                if was_maximized {
                    max_pin = Some(MaxPin {
                        normal: self.windows.normal_frame(target).ok().flatten(),
                        prev_squeezed_from: None,
                        prev_was_maximized: false,
                    });
                }
                let squeezed = if was_maximized {
                    let new_w = (work.w - panel_w - gap).max(1);
                    PhysRect {
                        x: match side.unwrap_or(DockSide::Right) {
                            DockSide::Right => work.x,
                            DockSide::Left => work.right() - new_w,
                        },
                        y: work.y,
                        w: new_w,
                        h: work.h,
                    }
                } else {
                    // A window that is not maximized moves aside first and is narrowed only by
                    // what moving cannot free (0.1.25: Chrome near the right edge was narrowed to
                    // 332 px where moving it left would have left it its width).
                    geometry::fit_beside(before, work, panel_w + gap, side.unwrap_or(DockSide::Right))
                };
                tracing::info!(
                    target = target.0,
                    process = %wref.process,
                    side = ?side.unwrap_or(DockSide::Right),
                    ?before,
                    ?work,
                    ?squeezed,
                    was_maximized,
                    "squeeze: the panel does not fit beside the window, narrowing it"
                );
                self.windows.set_frame(target, squeezed, FrameFlags::default())?;
                squeezed_from = Some(before);
                target_rect = squeezed;
            }
        }

        let Placement {
            rect,
            side: used_side,
            overlay,
        } = geometry::placement(target_rect, work, panel_w, side, gap);
        tracing::info!(
            target = target.0,
            process = %wref.process,
            requested = ?side,
            side = ?used_side,
            overlay,
            window = ?target_rect,
            panel = ?rect,
            ?work,
            "dock: panel placed beside the window"
        );

        // Z-order follows the target through the owner mechanism (§7.3).
        self.windows.set_owner(self.panel, Some(target))?;
        self.windows.set_frame(self.panel, rect, FOLLOW_FLAGS)?;
        self.windows.show(self.panel, true)?;
        // Docking brings the pair to the front: the document window is activated and the panel,
        // owned by it, sits right above it — until the user clicks some other window.
        if let Err(e) = self.windows.bring_to_front(target) {
            tracing::debug!(error = %e, "could not bring the docked window to the front");
        }
        self.target_watch = Some(watch);

        // Remember side + width per process (lowercased) (§7.2 step 2/5).
        let key = wref.process.to_lowercase();
        self.memory.side_by_app.insert(key.clone(), used_side);
        self.memory.width_by_app.insert(key, self.panel_width_dip);

        self.docked = Some(DockedInfo {
            target: wref.clone(),
            side: used_side,
            overlay,
            panel_rect: rect,
            squeezed_from,
            was_maximized,
            max_pin,
        });
        // Above the document window just brought to the front (see `raise_over_target`).
        self.raise_over_target();
        self.hidden_target_rect = None;
        self.drag = Drag::None;
        self.set_state(DockState::Docked {
            target: wref,
            side: used_side,
        });
        Ok(())
    }

    /// Dock to the current foreground window (the app layer runs the picking
    /// countdown; the engine just performs the dock).
    pub(crate) fn dock_to_foreground(&mut self) -> PResult<()> {
        let fg = self
            .windows
            .foreground()?
            .filter(|w| w.id != self.panel)
            .ok_or(oa_platform::PlatformError::WindowGone(self.panel))?;
        self.dock_to(fg.id, None)
    }

    /// Restore the target rect if we squeezed it, then clear docking.
    fn restore_target(&mut self) {
        if let Some(info) = self.docked.as_ref()
            && let Some(before) = info.squeezed_from
        {
            let target = info.target.id;
            let _ = self.windows.set_frame(target, before, FrameFlags::default());
            if info.was_maximized
                && let Err(e) = self.windows.maximize(target)
            {
                tracing::debug!(error = %e, "could not maximize the undocked window again");
            }
        }
    }

    /// User-requested undock: clear owner, keep the panel where it is.
    pub(crate) fn undock(&mut self) {
        self.restore_target();
        self.clear_docked();
        self.raise_panel();
        self.set_state(DockState::Floating);
    }

    /// Keep the panel in front after it stops being owned by the document window: without the
    /// owner it drops below the (still active) document, and a panel pulled off a maximized Word
    /// vanished behind it (2026-09-25).
    fn raise_panel(&self) {
        if let Err(e) = self.windows.bring_to_front(self.panel) {
            tracing::debug!(error = %e, "could not raise the panel after undocking");
        }
    }

    /// Fold the panel away next to the target (or bring it back), keeping it docked (§7.4).
    pub(crate) fn set_collapsed(&mut self, on: bool) -> PResult<()> {
        if self.collapsed == on {
            return Ok(());
        }
        self.collapsed = on;
        self.reposition()
    }

    pub(crate) fn collapsed(&self) -> bool {
        self.collapsed
    }

    /// Remember a new expanded panel width and re-place the panel.
    ///
    /// During the user's own move/size loop only the width is stored: re-placing the panel then
    /// would pull its inner edge back under the pointer. The loop's end re-places it
    /// ([`Self::finish_docked_resize`]).
    pub(crate) fn set_panel_width(&mut self, dip: i32) -> PResult<()> {
        let dip = self.clamp_width(dip);
        // 1 dip either way is the DPI rounding of a width the engine itself just applied.
        if self.drag != Drag::None || (self.docked.is_some() && (dip - self.panel_width_dip).abs() <= 1) {
            self.panel_width_dip = dip;
            return Ok(());
        }
        self.panel_width_dip = dip;
        self.reposition()
    }

    /// True while the panel fills the work area at the user's request.
    pub(crate) fn panel_maximized(&self) -> bool {
        self.panel_max.is_some()
    }

    /// Maximize the panel, or restore it when it is maximized. Returns the new state.
    pub(crate) fn toggle_panel_maximized(&mut self) -> PResult<bool> {
        if self.panel_max.is_some() {
            self.restore_panel()?;
            Ok(false)
        } else {
            self.maximize_panel()?;
            Ok(true)
        }
    }

    /// Fill the work area of the panel's monitor. A docked panel is detached first (the document
    /// gets its own size back) and docked again on restore.
    fn maximize_panel(&mut self) -> PResult<()> {
        if self.panel_max.is_some() {
            return Ok(());
        }
        let redock = self.docked_target_side();
        if redock.is_some() {
            self.collapsed = false;
            self.undock();
        }
        // Taken after the undock, which gives the panel its own floating size back (the docked
        // rectangle has the document's height).
        let restore = self.windows.frame(self.panel)?;
        let filled = self.windows.work_area(self.panel)?;
        self.panel_max = Some(PanelMax {
            restore,
            redock,
            filled,
        });
        // Announced before the resize, so the size it causes is not remembered as the user's.
        self.emit(DockEvent::Maximized(true));
        tracing::info!(?restore, ?filled, redock = ?redock.map(|(t, s)| (t.0, s)), "panel maximized");
        if let Err(e) = self.windows.set_frame(self.panel, filled, FrameFlags::default()) {
            self.panel_max = None;
            self.emit(DockEvent::Maximized(false));
            return Err(e);
        }
        Ok(())
    }

    /// Back from maximized: docked again to the window it came from when that window is still
    /// there, otherwise floating at the rectangle it had.
    fn restore_panel(&mut self) -> PResult<()> {
        let Some(max) = self.panel_max.take() else {
            return Ok(());
        };
        if let Some((target, side)) = max.redock {
            match self.dock_to(target, Some(side)) {
                Ok(()) => {
                    tracing::info!(target = target.0, ?side, "panel restored: docked again");
                    self.emit(DockEvent::Maximized(false));
                    return Ok(());
                }
                Err(e) => {
                    tracing::info!(error = %e, "panel restored: the window it was docked to is gone, floating")
                }
            }
        }
        // Never back to a rectangle the user cannot see or grab (a monitor unplugged meanwhile).
        let rect = match self.windows.work_area(self.panel) {
            Ok(work) => {
                let f = self.windows.scale_factor(self.panel).unwrap_or(1.0);
                let min = geometry::scale(self.config.min_width_dip, f);
                geometry::on_screen(max.restore, (min, min), work, geometry::scale(48, f))
            }
            Err(_) => max.restore,
        };
        let r = self.windows.set_frame(self.panel, rect, FrameFlags::default());
        self.emit(DockEvent::Maximized(false));
        tracing::info!(?rect, "panel restored");
        r
    }

    /// A move/size loop of a docked panel changed its size: the user dragged the edge that faces
    /// the document (the only one that resizes while docked). The panel keeps its outer edge, the
    /// document yields the space on its near side — or gets back what an earlier narrowing took —
    /// and the panel is placed flush again.
    fn finish_docked_resize(&mut self) {
        let Some(info) = self.docked.as_ref() else { return };
        let (target, side, squeezed_from) = (info.target.id, info.side, info.squeezed_from);
        let (Ok(actual), Ok(t), Ok(work)) = (
            self.windows.frame(self.panel),
            self.windows.frame(target),
            self.windows.work_area(target),
        ) else {
            return;
        };
        let f = self.windows.scale_factor(target).unwrap_or(1.0);
        #[allow(clippy::cast_possible_truncation)] // window widths
        let dip = self.clamp_width((f64::from(actual.w) / f).round() as i32);
        self.panel_width_dip = dip;
        let panel_w = self.panel_width_phys(target);
        let gap = self.gap_phys(target);
        // Where the document's near edge goes: beside the panel's new inner edge.
        let (outer, wanted_w) = match side {
            DockSide::Right => {
                let outer = actual.right().min(work.right());
                (outer, outer - panel_w - gap - t.x)
            }
            DockSide::Left => {
                let outer = actual.x.max(work.x);
                (outer, t.right() - (outer + panel_w + gap))
            }
        };
        // Wider than before only up to what the window had before it was narrowed for the panel.
        let widest = squeezed_from.map_or(t.w, |b| b.w.min(work.w)).max(t.w);
        let narrowest = geometry::scale(MIN_TARGET_DIP, f).min(t.w);
        let new_w = wanted_w.min(widest);
        tracing::info!(
            target = target.0,
            ?side,
            panel = ?actual,
            window = ?t,
            dip,
            outer,
            new_w,
            "docked panel resized on its inner edge"
        );
        if new_w >= narrowest && new_w != t.w {
            let fitted = PhysRect {
                x: match side {
                    DockSide::Right => t.x,
                    DockSide::Left => t.right() - new_w,
                },
                w: new_w,
                ..t
            };
            if self.windows.set_frame(target, fitted, FOLLOW_FLAGS).is_ok()
                && let Some(info) = self.docked.as_mut()
                && new_w < t.w
                && info.squeezed_from.is_none()
            {
                info.squeezed_from = Some(t);
            }
        }
        // Too narrow for the document to give way (or nothing left to give): move it instead.
        self.make_room();
        self.snap_back();
        if let Ok(w) = self.windows.describe(target) {
            self.memory
                .width_by_app
                .insert(w.process.to_lowercase(), self.panel_width_dip);
        }
    }

    /// Re-place the panel for the current width / collapsed state.
    fn reposition(&mut self) -> PResult<()> {
        if let Some(info) = self.docked.as_ref() {
            let target = info.target.id;
            let panel_w = self.panel_width_phys(target);
            let gap = self.gap_phys(target);
            let work = self.windows.work_area(target)?;
            let mut target_rect = self.windows.frame(target)?;
            let side = info.side;
            if self.config.maximized == MaximizedBehavior::Squeeze && info.squeezed_from.is_some() {
                // Re-squeeze from the original rect with the new width.
                let Some(before) = info.squeezed_from else {
                    unreachable!("checked above")
                };
                // A window that was maximized reaches past the work area: stay within it.
                let squeezed = if before.x <= work.x && before.right() >= work.right() {
                    let new_w = (work.w - panel_w - gap).max(1);
                    PhysRect {
                        x: match side {
                            DockSide::Right => work.x,
                            DockSide::Left => work.right() - new_w,
                        },
                        y: work.y,
                        w: new_w,
                        h: work.h,
                    }
                } else {
                    // Moved aside first, narrowed only by what moving cannot free (as on docking).
                    geometry::fit_beside(before, work, panel_w + gap, side)
                };
                tracing::info!(
                    target = target.0,
                    ?side,
                    ?before,
                    ?squeezed,
                    "squeeze: panel width changed, narrowing the window again"
                );
                self.windows.set_frame(target, squeezed, FrameFlags::default())?;
                target_rect = squeezed;
                if let Some(info) = self.docked.as_mut() {
                    info.squeezed_from = Some(before);
                }
            }
            let place = geometry::placement(target_rect, work, panel_w, Some(side), gap);
            self.windows.set_frame(self.panel, place.rect, FOLLOW_FLAGS)?;
            if let Some(info) = self.docked.as_mut() {
                info.panel_rect = place.rect;
                info.overlay = place.overlay;
            }
            if let Ok(w) = self.windows.describe(target) {
                let key = w.process.to_lowercase();
                self.memory.width_by_app.insert(key, self.panel_width_dip);
            }
        }
        Ok(())
    }

    /// Panel width in dip currently in effect.
    pub(crate) fn panel_width_dip(&self) -> i32 {
        self.panel_width_dip
    }

    /// Apply a follow reposition and record latency (§7.3: no queue, no debounce).
    fn relocate(&mut self, target: WindowId) -> Option<u64> {
        let info = self.docked.as_ref()?;
        let panel_w = self.panel_width_phys(target);
        let gap = self.gap_phys(target);
        let work = self.windows.work_area(target).ok()?;
        let target_rect = self.windows.frame(target).ok()?;
        let place = geometry::placement(target_rect, work, panel_w, Some(info.side), gap);
        let t0 = Instant::now();
        if self
            .windows
            .set_frame(self.panel, place.rect, FOLLOW_FLAGS)
            .is_err()
        {
            return None;
        }
        if let Some(info) = self.docked.as_mut() {
            info.panel_rect = place.rect;
            info.overlay = place.overlay;
        }
        let us = t0.elapsed().as_micros() as u64;
        self.latency_samples.push(us);
        Some(us)
    }

    /// Entry point for target window events (fed by `win.rs` or tests).
    pub(crate) fn on_window_event(&mut self, ev: WindowEvent) {
        match ev {
            WindowEvent::Moved(_) => {
                let target = match self.docked.as_ref() {
                    Some(i) => i.target.id,
                    None => return,
                };
                if self.drag == Drag::Docked {
                    // We are moving the target ourselves to follow the panel; following it back
                    // would fight the drag.
                    return;
                }
                // Fullscreen detection: the target covers its whole monitor
                // work area (plus tolerance for borderless windows).
                if self.config.hide_in_fullscreen && self.target_fullscreen(target) {
                    self.enter_hidden(target);
                    return;
                }
                match self.state.clone() {
                    DockState::Docked { .. } => {
                        // Maximized while docked: make room again instead of covering its edge. Once
                        // narrowed, Windows shows the window as not maximized, so the user's next
                        // maximize click means "restore": without that the window could never get
                        // its own size back (2026-10-18).
                        if self.config.maximized == MaximizedBehavior::Squeeze {
                            if !self.target_maximized() {
                                self.drop_pin_if_resized();
                            } else if self.docked.as_ref().is_some_and(|i| i.max_pin.is_some()) {
                                self.unpin_maximized(target);
                            } else {
                                self.squeeze_maximized(target);
                            }
                        }
                        if let Some(us) = self.relocate(target) {
                            self.emit(DockEvent::Followed { us });
                        }
                    }
                    DockState::TargetHidden { .. } => {
                        // Still hidden; remember the newest rect for restore.
                        if let Ok(rect) = self.windows.frame(target) {
                            self.hidden_target_rect = Some(rect);
                        }
                    }
                    _ => {}
                }
            }
            WindowEvent::Minimized => {
                if matches!(
                    self.state,
                    DockState::Docked { .. } | DockState::TargetHidden { .. }
                ) && let Some(i) = self.docked.as_ref()
                {
                    let t = i.target.id;
                    self.enter_hidden(t);
                }
            }
            WindowEvent::Restored(rect) => {
                let target = match self.docked.as_ref() {
                    Some(i) => i.target.id,
                    None => return,
                };
                if matches!(self.state, DockState::TargetHidden { .. }) {
                    self.hidden_target_rect = Some(rect);
                    self.exit_hidden(target);
                }
            }
            WindowEvent::Destroyed => {
                if matches!(
                    self.state,
                    DockState::Docked { .. } | DockState::TargetHidden { .. }
                ) {
                    // Keep the panel where it is; just detach (§7.1 Lost).
                    self.restore_target();
                    self.clear_docked();
                    self.set_state(DockState::Lost {
                        reason: "target_closed".into(),
                    });
                }
            }
            WindowEvent::Foreground(_) => {
                // The document window was activated: keep the panel right above it. The owner link
                // alone does not re-stack a window owned across processes — a docked panel stayed
                // behind a maximized Excel (2026-09-26).
                if matches!(self.state, DockState::Docked { .. }) {
                    self.raise_over_target();
                }
            }
        }
    }

    /// Put the panel at the top of the z-order (above the just-activated document window) without
    /// taking the focus away from the document.
    fn raise_over_target(&self) {
        let Some(info) = self.docked.as_ref() else { return };
        if let Err(e) = self.windows.set_frame(self.panel, info.panel_rect, RAISE_FLAGS) {
            tracing::debug!(error = %e, "could not raise the panel over the document window");
        }
    }

    fn enter_hidden(&mut self, target: WindowId) {
        if !matches!(
            self.state,
            DockState::Docked { .. } | DockState::TargetHidden { .. }
        ) {
            return;
        }
        let Some(info) = self.docked.as_ref() else { return };
        let wref = info.target.clone();
        if let Ok(rect) = self.windows.frame(target) {
            self.hidden_target_rect = Some(rect);
        }
        let _ = self.windows.show(self.panel, false);
        self.set_state(DockState::TargetHidden { target: wref });
    }

    fn exit_hidden(&mut self, target: WindowId) {
        if !matches!(self.state, DockState::TargetHidden { .. }) {
            return;
        }
        // Re-check: still fullscreen? stay hidden.
        if self.config.hide_in_fullscreen && self.target_fullscreen(target) {
            return;
        }
        if self.relocate(target).is_some() {
            let _ = self.windows.show(self.panel, true);
        }
        if let Some(info) = self.docked.as_ref() {
            let wref = info.target.clone();
            let side = info.side;
            self.hidden_target_rect = None;
            self.set_state(DockState::Docked { target: wref, side });
        }
    }

    /// True while the target covers its whole monitor (slide show, F11 full screen).
    ///
    /// The platform's own state comes first: a *maximized* window exactly covers the work area,
    /// which the rectangle heuristic took for full screen — maximizing Word hid the panel
    /// (2026-09-25). Only when the platform cannot tell does the heuristic decide.
    fn target_fullscreen(&self, target: WindowId) -> bool {
        match self.windows.state(target) {
            Ok(oa_platform::WindowState::FullScreen) => true,
            Ok(oa_platform::WindowState::Maximized | oa_platform::WindowState::Minimized) => false,
            _ => self
                .windows
                .frame(target)
                .is_ok_and(|rect| is_fullscreen(&rect, self.windows.work_area(target).ok().as_ref())),
        }
    }

    /// Narrow a maximized target to the work area beside the panel, remembering its full-size
    /// rectangle for when the panel leaves.
    fn squeeze_maximized(&mut self, target: WindowId) {
        let Some(side) = self.docked.as_ref().map(|i| i.side) else {
            return;
        };
        let (Ok(before), Ok(work)) = (self.windows.frame(target), self.windows.work_area(target)) else {
            return;
        };
        // Read before narrowing: narrowing restores the window and overwrites it.
        let normal = self.windows.normal_frame(target).ok().flatten();
        let panel_w = self.panel_width_phys(target);
        let gap = self.gap_phys(target);
        let new_w = (work.w - panel_w - gap).max(1);
        let squeezed = PhysRect {
            x: match side {
                DockSide::Right => work.x,
                DockSide::Left => work.right() - new_w,
            },
            y: work.y,
            w: new_w,
            h: work.h,
        };
        tracing::info!(
            target = target.0,
            ?side,
            ?before,
            ?work,
            ?squeezed,
            "squeeze: window maximized while docked, narrowing it beside the panel"
        );
        if self
            .windows
            .set_frame(target, squeezed, FrameFlags::default())
            .is_ok()
            && let Some(info) = self.docked.as_mut()
        {
            if info.max_pin.is_none() {
                info.max_pin = Some(MaxPin {
                    normal,
                    prev_squeezed_from: info.squeezed_from,
                    prev_was_maximized: info.was_maximized,
                });
            }
            info.was_maximized = true;
            if info.squeezed_from.is_none() {
                info.squeezed_from = Some(before);
            }
        }
    }

    /// The user maximized a target that already fills the space beside the panel: restore it to
    /// its own size from before it was maximized, kept clear of the panel.
    fn unpin_maximized(&mut self, target: WindowId) {
        let Some(info) = self.docked.as_mut() else { return };
        let Some(pin) = info.max_pin.take() else { return };
        info.squeezed_from = pin.prev_squeezed_from;
        info.was_maximized = pin.prev_was_maximized;
        let side = info.side;
        let Ok(work) = self.windows.work_area(target) else {
            return;
        };
        let room = self.panel_width_phys(target) + self.gap_phys(target);
        let rect = geometry::restored_beside(pin.normal, work, room, side);
        tracing::info!(
            target = target.0,
            ?side,
            normal = ?pin.normal,
            restored = ?rect,
            "squeeze: maximize clicked on a narrowed window, restoring its own size"
        );
        if let Err(e) = self.windows.set_frame(target, rect, FrameFlags::default()) {
            tracing::debug!(error = %e, "could not restore the document window");
        }
    }

    /// The user resized a target narrowed from maximized by hand: it is an ordinary window again,
    /// so the next maximize narrows it afresh and undocking leaves it as it is.
    fn drop_pin_if_resized(&mut self) {
        if self.docked.as_ref().is_none_or(|i| i.max_pin.is_none()) || self.target_pinned() {
            return;
        }
        if let Some(info) = self.docked.as_mut()
            && let Some(pin) = info.max_pin.take()
        {
            tracing::info!(
                target = info.target.id.0,
                "squeeze: narrowed window resized by hand, now an ordinary window"
            );
            info.squeezed_from = pin.prev_squeezed_from;
            info.was_maximized = pin.prev_was_maximized;
        }
    }

    /// True when the target is maximized: it cannot be moved along with the panel.
    fn target_maximized(&self) -> bool {
        self.docked.as_ref().is_some_and(|i| {
            matches!(
                self.windows.state(i.target.id),
                Ok(oa_platform::WindowState::Maximized)
            )
        })
    }

    /// Panel's own drag loop events (§7.4).
    pub(crate) fn on_own_move(&mut self, ev: OwnMoveEvent) {
        match ev {
            OwnMoveEvent::Started => {
                self.drag = if self.docked.is_some() {
                    Drag::Docked
                } else {
                    Drag::Floating
                };
                self.drag_start = self.windows.frame(self.panel).ok();
            }
            OwnMoveEvent::Moving(_) => {
                // A maximized document cannot travel with the panel: the panel moves alone.
                if self.drag == Drag::Docked && !self.target_maximized() && !self.target_pinned() {
                    self.drag_pair();
                }
            }
            OwnMoveEvent::Ended(_) => {
                let kind = std::mem::replace(&mut self.drag, Drag::None);
                let start = self.drag_start.take();
                // The same start/end events frame a resize loop: only a real move may snap.
                let resized = match (start, self.windows.frame(self.panel).ok()) {
                    (Some(a), Some(b)) => a.w != b.w || a.h != b.h,
                    _ => false,
                };
                tracing::info!(
                    kind = match kind {
                        Drag::Docked => "docked",
                        Drag::Floating => "floating",
                        Drag::None => "none",
                    },
                    resized,
                    "panel move ended"
                );
                // A maximized panel moved or sized by hand is no longer maximized, and is not
                // snapped anywhere: the user put it where it is.
                if let Some(max) = self.panel_max
                    && !self
                        .windows
                        .frame(self.panel)
                        .is_ok_and(|f| same_rect(f, max.filled))
                {
                    tracing::info!("panel move: the maximized panel was moved, no longer maximized");
                    self.panel_max = None;
                    self.emit(DockEvent::Maximized(false));
                    return;
                }
                if self.panel_max.is_some() {
                    return;
                }
                match kind {
                    // The user dragged the edge facing the document: the width changes, the pair
                    // does not move.
                    Drag::Docked if resized => self.finish_docked_resize(),
                    // A window narrowed from maximized fills the screen beside the panel: there is
                    // nowhere to take it, and pulling the panel off would cover it. Back in place.
                    Drag::Docked if self.target_pinned() => {
                        tracing::info!("panel move: window fills the space beside the panel, snapping back");
                        self.snap_back();
                    }
                    Drag::Docked => {
                        // Dragging a docked panel moves the pair; it separates them only when the
                        // user asked for that behaviour (otherwise: the detach button, §7.4).
                        // Docked to a maximized window, the pair cannot move: pulling the panel
                        // clearly away detaches it, a small nudge snaps it back.
                        if self.config.undock_by_drag || self.target_maximized() {
                            tracing::info!(
                                undock_by_drag = self.config.undock_by_drag,
                                "panel move: checking whether the panel was pulled away"
                            );
                            self.check_drag_away();
                        } else {
                            tracing::info!("panel move: pair moved, making room and snapping the panel back");
                            self.drag_pair();
                            self.make_room();
                            self.snap_back();
                        }
                    }
                    // `None`: an end without a start (the hook was installed mid-loop) —
                    // nothing is known about that loop, so it snaps nothing.
                    Drag::Floating if !resized => {
                        self.try_snap_after_drag();
                    }
                    Drag::Floating | Drag::None => {}
                }
            }
        }
    }

    /// The user is dragging the docked panel: move the target by the same offset so the two behave
    /// like one window (§7.4).
    ///
    /// A size change is *not* a pair move — resizing the panel while docked only changes the panel
    /// width, which `set_panel_width` handles.
    fn drag_pair(&mut self) {
        let Some(info) = self.docked.as_ref() else { return };
        let (target, expected) = (info.target.id, info.panel_rect);
        let Ok(actual) = self.windows.frame(self.panel) else {
            return;
        };
        if actual.w != expected.w || actual.h != expected.h {
            return; // a resize, not a move
        }
        let (dx, dy) = (actual.x - expected.x, actual.y - expected.y);
        if dx == 0 && dy == 0 {
            return;
        }
        let Ok(t) = self.windows.frame(target) else { return };
        let moved = PhysRect {
            x: t.x + dx,
            y: t.y + dy,
            w: t.w,
            h: t.h,
        };
        if self.windows.set_frame(target, moved, FOLLOW_FLAGS).is_err() {
            return;
        }
        if let Some(info) = self.docked.as_mut() {
            info.panel_rect = actual;
        }
    }

    /// True when the target was narrowed from maximized and still fills the work area's width
    /// beside the panel: no longer maximized to Windows, but it cannot move with the panel.
    fn target_pinned(&self) -> bool {
        let Some(info) = self.docked.as_ref() else {
            return false;
        };
        if !info.was_maximized {
            return false;
        }
        let target = info.target.id;
        let (Ok(t), Ok(work)) = (self.windows.frame(target), self.windows.work_area(target)) else {
            return false;
        };
        t.w + self.gap_phys(target) + self.panel_width_phys(target) >= work.w
    }

    /// Squeeze mode, after the pair was dragged: move (and if it must, narrow) the target so it and
    /// the panel both fit in the work area on the docked side. Without this, a pair dragged toward
    /// the edge left no room for the panel, which then covered the window or jumped to its other
    /// side (2026-10-17).
    fn make_room(&mut self) {
        if self.config.maximized != MaximizedBehavior::Squeeze {
            return;
        }
        let Some(info) = self.docked.as_ref() else { return };
        let (target, side) = (info.target.id, info.side);
        let (Ok(t), Ok(work)) = (self.windows.frame(target), self.windows.work_area(target)) else {
            return;
        };
        let room = self.panel_width_phys(target) + self.gap_phys(target);
        let fitted = geometry::fit_beside(t, work, room, side);
        let w = fitted.w;
        if fitted == t {
            tracing::info!(target = target.0, ?side, window = ?t, ?work, room, "make_room: window and panel already fit");
            return;
        }
        tracing::info!(
            target = target.0,
            ?side,
            window = ?t,
            ?fitted,
            ?work,
            room,
            narrowed = w < t.w,
            "make_room: moving the window so it and the panel both fit"
        );
        if self.windows.set_frame(target, fitted, FOLLOW_FLAGS).is_err() {
            return;
        }
        if let Some(info) = self.docked.as_mut()
            && w < t.w
            && info.squeezed_from.is_none()
        {
            info.squeezed_from = Some(t);
        }
    }

    /// Put the panel back to the placement the current target rect implies.
    fn snap_back(&mut self) {
        let Some(info) = self.docked.as_ref() else { return };
        let target = info.target.id;
        let placed = self.relocate(target).is_some();
        tracing::info!(target = target.0, panel = ?self.docked.as_ref().map(|i| i.panel_rect), placed, "snap_back: panel back beside the window");
    }

    /// User finished dragging the floating panel: find the nearest admissible
    /// edge and dock if within the snap threshold (§7.4). Returns true if docked.
    pub(crate) fn try_snap_after_drag(&mut self) -> bool {
        if self.docked.is_some() {
            return false;
        }
        let Ok(panel) = self.windows.frame(self.panel) else {
            return false;
        };
        let threshold = self.snap_threshold_phys(self.panel);
        let mut best: Option<(i32, WindowId, DockSide)> = None;
        let candidates = self.candidates();
        for cand in &candidates {
            let Ok(rect) = self.windows.frame(cand.id) else {
                continue;
            };
            let Some(side) = geometry::snap_side(panel, rect, threshold) else {
                tracing::debug!(target = cand.id.0, process = %cand.process, window = ?rect, "snap: window not within reach");
                continue;
            };
            let dist = match side {
                DockSide::Right => (panel.x - rect.right()).abs(),
                DockSide::Left => (panel.right() - rect.x).abs(),
            };
            if best.as_ref().is_none_or(|(d, _, _)| dist < *d) {
                best = Some((dist, cand.id, side));
            }
        }
        tracing::info!(
            ?panel,
            threshold,
            candidates = candidates.len(),
            chosen = ?best.map(|(dist, id, side)| (id.0, side, dist)),
            "snap after drag"
        );
        match best {
            Some((_, id, side)) => match self.dock_to(id, Some(side)) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(error = %e, "snap-after-drag dock failed");
                    false
                }
            },
            None => false,
        }
    }

    /// User dragged the docked panel: undock past the threshold, else snap back
    /// to the docked position (§7.4). Returns true if undocked.
    pub(crate) fn check_drag_away(&mut self) -> bool {
        let Some(info) = self.docked.as_ref() else {
            return false;
        };
        let target = info.target.id;
        let expected = info.panel_rect;
        let threshold = self.undock_threshold_phys(target);
        let actual = match self.windows.frame(self.panel) {
            Ok(r) => r,
            Err(_) => return false,
        };
        let away = geometry::dragged_away(actual, expected, threshold);
        tracing::info!(
            target = target.0,
            panel = ?actual,
            docked_at = ?expected,
            threshold,
            undock = away,
            "drag away: panel pulled past the threshold undocks, otherwise it snaps back"
        );
        if away {
            self.restore_target();
            self.clear_docked();
            self.raise_panel();
            self.set_state(DockState::Floating);
            true
        } else {
            // Snap back to the docked position.
            let _ = self.windows.set_frame(self.panel, expected, FOLLOW_FLAGS);
            false
        }
    }

    /// Move from `Lost` back to `Floating` (the app layer shows the notice
    /// first, then calls this).
    pub(crate) fn reset_to_floating(&mut self) {
        if matches!(self.state, DockState::Lost { .. }) {
            self.set_state(DockState::Floating);
        }
    }
}

/// Equal up to the pixel of rounding a frame can come back with.
fn same_rect(a: PhysRect, b: PhysRect) -> bool {
    (a.x - b.x).abs() <= 2 && (a.y - b.y).abs() <= 2 && (a.w - b.w).abs() <= 2 && (a.h - b.h).abs() <= 2
}

/// Heuristic fullscreen test: the window covers (at least) its monitor's work
/// area. Borderless fullscreen windows match; maximized windows (which stop at
/// the taskbar) do not.
fn is_fullscreen(rect: &PhysRect, work: Option<&PhysRect>) -> bool {
    let Some(w) = work else { return false };
    if w.w <= 0 || w.h <= 0 {
        return false;
    }
    // Allow a small tolerance for windows that extend a few px past the screen.
    let tol = 4;
    rect.x <= w.x + tol
        && rect.y <= w.y + tol
        && rect.right() >= w.right() - tol
        && rect.bottom() >= w.bottom() - tol
        && rect.w >= w.w
        && rect.h >= w.h
}

impl Drop for DockInner {
    fn drop(&mut self) {
        // Best-effort cleanup: restore a squeezed target and detach the owner.
        self.restore_target();
        let _ = self.windows.set_owner(self.panel, None);
    }
}
