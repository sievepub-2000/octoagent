//! In-memory fakes for `WindowSystem` / `WindowTracker`, used by the state
//! machine tests to drive every scenario without a real OS.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use oa_core::{AppKind, PhysRect, WindowId, WindowRef};
use oa_platform::{
    FrameFlags, PResult, PlatformError, WatchHandle, WindowFilter, WindowState, WindowSystem, WindowTracker,
};
use oa_platform::{OwnMoveEvent, WindowEvent};

/// A simulated window.
#[derive(Clone, Debug)]
pub struct FakeWindow {
    pub wref: WindowRef,
    pub rect: PhysRect,
    pub state: WindowState,
    pub visible: bool,
    /// Where a maximized window goes back to when restored (unknown if maximized via
    /// `set_window_state`).
    pub normal: Option<PhysRect>,
}

/// Recorded `set_frame` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameCall {
    pub id: WindowId,
    pub rect: PhysRect,
    pub flags: FrameFlags,
}

#[derive(Default)]
struct Inner {
    windows: HashMap<WindowId, FakeWindow>,
    work: PhysRect,
    scale: f64,
    foreground: Option<WindowId>,
    pid: u32,
    frames: Vec<FrameCall>,
    owners: Vec<(WindowId, Option<WindowId>)>,
    shown: Vec<(WindowId, bool)>,
}

/// Fake window manager: every mutation is recorded for assertions.
#[derive(Clone, Default)]
pub struct FakeWindows {
    inner: Arc<Mutex<Inner>>,
}

impl FakeWindows {
    /// Poisoning cannot lose data here: the fake only holds plain values.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl FakeWindows {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&self, id: u64, process: &str, rect: PhysRect) {
        self.add_app(id, process, AppKind::Word, rect);
    }

    /// A window of any application kind (e.g. a browser, which must never be a dock target).
    pub fn add_app(&self, id: u64, process: &str, app: AppKind, rect: PhysRect) {
        let mut inner = self.lock();
        inner.windows.insert(
            WindowId(id),
            FakeWindow {
                wref: WindowRef {
                    id: WindowId(id),
                    pid: 42,
                    app,
                    title: format!("{process} window"),
                    process: process.to_string(),
                    class: "FakeClass".into(),
                },
                rect,
                state: WindowState::Normal,
                visible: true,
                normal: None,
            },
        );
    }

    pub fn set_work(&self, work: PhysRect) {
        self.lock().work = work;
    }

    pub fn set_scale(&self, scale: f64) {
        self.lock().scale = scale;
    }

    pub fn set_foreground(&self, id: Option<u64>) {
        self.lock().foreground = id.map(WindowId);
    }

    pub fn set_pid(&self, pid: u32) {
        self.lock().pid = pid;
    }

    /// Move a window (as the OS would), bypassing the recorded-frames path for
    /// the target while still recording (tests filter by window id).
    pub fn move_window(&self, id: u64, rect: PhysRect) {
        if let Some(w) = self.lock().windows.get_mut(&WindowId(id)) {
            w.rect = rect;
        }
    }

    pub fn set_window_state(&self, id: u64, state: WindowState) {
        if let Some(w) = self.lock().windows.get_mut(&WindowId(id)) {
            w.state = state;
        }
    }

    /// The user clicks the maximize button: the window fills the work area and remembers where
    /// it was, as Windows does.
    pub fn user_maximize(&self, id: u64) {
        let mut inner = self.lock();
        let work = inner.work;
        if let Some(w) = inner.windows.get_mut(&WindowId(id)) {
            w.normal = Some(w.rect);
            w.state = WindowState::Maximized;
            w.rect = work;
        }
    }

    pub fn remove(&self, id: u64) {
        self.lock().windows.remove(&WindowId(id));
    }

    pub fn frames(&self) -> Vec<FrameCall> {
        self.lock().frames.clone()
    }

    pub fn panel_frames(&self, panel: u64) -> Vec<PhysRect> {
        self.lock()
            .frames
            .iter()
            .filter(|f| f.id == WindowId(panel))
            .map(|f| f.rect)
            .collect()
    }

    pub fn last_frame(&self, id: u64) -> Option<PhysRect> {
        self.frames()
            .into_iter()
            .rev()
            .find(|f| f.id == WindowId(id))
            .map(|f| f.rect)
    }

    pub fn owners(&self) -> Vec<(WindowId, Option<WindowId>)> {
        self.lock().owners.clone()
    }

    pub fn shown(&self) -> Vec<(WindowId, bool)> {
        self.lock().shown.clone()
    }

    pub fn is_visible(&self, id: u64) -> bool {
        self.lock().windows.get(&WindowId(id)).is_some_and(|w| w.visible)
    }

    /// Where a window actually is now (unlike `last_frame`, which only sees `set_frame` calls).
    pub fn rect_of(&self, id: u64) -> Option<PhysRect> {
        self.lock().windows.get(&WindowId(id)).map(|w| w.rect)
    }
}

impl WindowSystem for FakeWindows {
    fn enumerate(&self, filter: &WindowFilter) -> PResult<Vec<WindowRef>> {
        Ok(self
            .lock()
            .windows
            .values()
            .filter(|w| match filter.exclude_pid {
                Some(pid) => w.wref.pid != pid,
                None => true,
            })
            .map(|w| w.wref.clone())
            .collect())
    }

    fn describe(&self, id: WindowId) -> PResult<WindowRef> {
        self.lock()
            .windows
            .get(&id)
            .map(|w| w.wref.clone())
            .ok_or(PlatformError::WindowGone(id))
    }

    fn frame(&self, id: WindowId) -> PResult<PhysRect> {
        self.lock()
            .windows
            .get(&id)
            .map(|w| w.rect)
            .ok_or(PlatformError::WindowGone(id))
    }

    fn work_area(&self, _id: WindowId) -> PResult<PhysRect> {
        Ok(self.lock().work)
    }

    fn scale_factor(&self, _id: WindowId) -> PResult<f64> {
        Ok(self.lock().scale)
    }

    fn foreground(&self) -> PResult<Option<WindowRef>> {
        let inner = self.lock();
        Ok(inner
            .foreground
            .and_then(|f| inner.windows.get(&f))
            .map(|w| w.wref.clone()))
    }

    fn state(&self, id: WindowId) -> PResult<WindowState> {
        self.lock()
            .windows
            .get(&id)
            .map(|w| w.state)
            .ok_or(PlatformError::WindowGone(id))
    }

    fn set_frame(&self, id: WindowId, rect: PhysRect, flags: FrameFlags) -> PResult<()> {
        let mut inner = self.lock();
        let w = inner.windows.get_mut(&id).ok_or(PlatformError::WindowGone(id))?;
        // As on Windows: a maximized window is restored first, so the new rectangle sticks.
        if w.state == WindowState::Maximized {
            w.state = WindowState::Normal;
        }
        w.rect = rect;
        w.normal = None;
        inner.frames.push(FrameCall { id, rect, flags });
        Ok(())
    }

    fn normal_frame(&self, id: WindowId) -> PResult<Option<PhysRect>> {
        let inner = self.lock();
        let w = inner.windows.get(&id).ok_or(PlatformError::WindowGone(id))?;
        Ok(if w.state == WindowState::Maximized {
            w.normal
        } else {
            Some(w.rect)
        })
    }

    fn maximize(&self, id: WindowId) -> PResult<()> {
        let mut inner = self.lock();
        let work = inner.work;
        let w = inner.windows.get_mut(&id).ok_or(PlatformError::WindowGone(id))?;
        w.normal = Some(w.rect);
        w.state = WindowState::Maximized;
        w.rect = work;
        Ok(())
    }

    fn set_owner(&self, panel: WindowId, owner: Option<WindowId>) -> PResult<()> {
        self.lock().owners.push((panel, owner));
        Ok(())
    }

    fn show(&self, id: WindowId, visible: bool) -> PResult<()> {
        let mut inner = self.lock();
        let w = inner.windows.get_mut(&id).ok_or(PlatformError::WindowGone(id))?;
        w.visible = visible;
        inner.shown.push((id, visible));
        Ok(())
    }

    fn set_topmost(&self, _id: WindowId, _topmost: bool) -> PResult<()> {
        Ok(())
    }

    fn bring_to_front(&self, _id: WindowId) -> PResult<()> {
        Ok(())
    }

    fn current_pid(&self) -> u32 {
        self.lock().pid
    }

    fn identify(&self, _window: &WindowRef) -> PResult<oa_core::AppIdentity> {
        // Fake windows belong to no installed program; docking must not depend on this.
        Err(PlatformError::Unsupported(
            "the fake window system has no program identity",
        ))
    }
}

type SharedSink<T> = std::rc::Rc<std::cell::RefCell<Option<Box<dyn Fn(T)>>>>;

/// Fake tracker: stores the sinks so tests can deliver events synchronously.
#[derive(Clone, Default)]
pub struct FakeTracker {
    target_sink: SharedSink<WindowEvent>,
    own_sink: SharedSink<OwnMoveEvent>,
}

impl FakeTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Deliver a target-window event as the OS hook would.
    pub fn deliver(&self, ev: WindowEvent) {
        if let Some(sink) = &*self.target_sink.borrow() {
            sink(ev);
        }
    }

    /// Deliver a panel-own move event.
    pub fn deliver_own(&self, ev: OwnMoveEvent) {
        if let Some(sink) = &*self.own_sink.borrow() {
            sink(ev);
        }
    }
}

impl WindowTracker for FakeTracker {
    fn watch(&self, _id: WindowId, sink: Box<dyn Fn(WindowEvent)>) -> PResult<WatchHandle> {
        *self.target_sink.borrow_mut() = Some(sink);
        Ok(WatchHandle(Box::new(())))
    }

    fn watch_own_moves(&self, _panel: WindowId, sink: Box<dyn Fn(OwnMoveEvent)>) -> PResult<WatchHandle> {
        *self.own_sink.borrow_mut() = Some(sink);
        Ok(WatchHandle(Box::new(())))
    }
}
