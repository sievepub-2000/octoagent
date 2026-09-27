//! Windows event source: WinEvent hooks mapped onto `oa_platform` traits (§5.3).
//!
//! Hooks are installed with `WINEVENT_OUTOFCONTEXT` restricted to the target
//! process, so callbacks run on the installing thread's message loop. A
//! thread-local registry maps `hwnd -> callback` so the single static hook
//! procedure can fan events out to the right subscription.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use oa_core::{PhysRect, WindowId};
use oa_platform::{
    OwnMoveEvent, PResult, PlatformError, WatchHandle, WindowEvent, WindowSystem, WindowTracker,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging as wm;

/// One hook procedure serves all subscriptions on this thread; the registry
/// routes events by hwnd. Callbacks are `FnMut` behind a `RefCell` so the hook
/// can call them re-entrantly only insofar as the sink itself does not re-enter
/// the registry (sinks here only call `WindowSystem`, never hook APIs).
type Sink = Rc<dyn Fn(WindowEvent)>;
type OwnSink = Rc<dyn Fn(OwnMoveEvent)>;

thread_local! {
    static TARGET_SINKS: RefCell<HashMap<isize, Sink>> = RefCell::new(HashMap::new());
    static OWN_SINKS: RefCell<HashMap<isize, OwnSink>> = RefCell::new(HashMap::new());
}

/// The static hook procedure: filter to top-level window objects of the
/// watched hwnd and fan out.
unsafe extern "system" fn hook_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Only whole-window notifications, never child/client objects.
    if id_object != wm::OBJID_WINDOW.0 || id_child != 0 {
        return;
    }
    let key = hwnd.0 as isize;
    match event {
        wm::EVENT_OBJECT_LOCATIONCHANGE
        | wm::EVENT_SYSTEM_MINIMIZESTART
        | wm::EVENT_SYSTEM_MINIMIZEEND
        | wm::EVENT_OBJECT_DESTROY
        | wm::EVENT_SYSTEM_FOREGROUND => {
            // Take the sink out of the registry *before* calling it: the sink may undock (the
            // target closed), which drops the watch and removes this very entry. Calling it while
            // the registry was still borrowed panicked inside this callback and aborted the whole
            // process (2026-09-25: closing the docked window killed OctoAgent).
            if let Some(sink) = TARGET_SINKS.with(|map| map.borrow().get(&key).cloned()) {
                let ev = match event {
                    wm::EVENT_OBJECT_LOCATIONCHANGE => WindowEvent::Moved(PhysRect::default()),
                    wm::EVENT_SYSTEM_MINIMIZESTART => WindowEvent::Minimized,
                    wm::EVENT_SYSTEM_MINIMIZEEND => WindowEvent::Restored(PhysRect::default()),
                    wm::EVENT_OBJECT_DESTROY => WindowEvent::Destroyed,
                    _ => WindowEvent::Foreground(true),
                };
                sink(ev);
            }
        }
        wm::EVENT_SYSTEM_MOVESIZESTART | wm::EVENT_SYSTEM_MOVESIZEEND => {
            // Same rule: never call a sink while the registry is borrowed.
            if let Some(sink) = OWN_SINKS.with(|map| map.borrow().get(&key).cloned()) {
                let ev = if event == wm::EVENT_SYSTEM_MOVESIZESTART {
                    OwnMoveEvent::Started
                } else {
                    OwnMoveEvent::Ended(PhysRect::default())
                };
                sink(ev);
            }
        }
        _ => {}
    }
    // The panel's own geometry changes are reported separately from a target's: while the user
    // drags a docked panel, the engine moves the target along with it (§7.4 "drag as one").
    if event == wm::EVENT_OBJECT_LOCATIONCHANGE {
        if let Some(sink) = OWN_SINKS.with(|map| map.borrow().get(&key).cloned()) {
            sink(OwnMoveEvent::Moving(PhysRect::default()));
        }
    }
}

/// Keeps one hook + registry entry alive; dropping unhooks (§ task spec).
struct TargetWatch {
    hwnd: HWND,
    hooks: Vec<HWINEVENTHOOK>,
    /// Kept alive for as long as the registry entry exists.
    _sink: Sink,
}

impl Drop for TargetWatch {
    fn drop(&mut self) {
        // SAFETY: `self.hook` is a live handle returned by SetWinEventHook for
        // this thread; unhooks are thread-safe for out-of-context hooks and we
        // drop on the installing thread (WatchHandle is not Send).
        let ok = self.hooks.iter().all(|h| unsafe { UnhookWinEvent(*h) }.as_bool());
        if !ok {
            tracing::warn!("UnhookWinEvent(target) failed");
        }
        TARGET_SINKS.with(|map| {
            if let Ok(mut m) = map.try_borrow_mut() {
                m.remove(&(self.hwnd.0 as isize));
            }
        });
    }
}

struct OwnWatch {
    hwnd: HWND,
    /// Two hooks: the move/size loop (a tight range) and location changes (a far higher event id),
    /// kept separate so neither hook has to span everything in between.
    hooks: [HWINEVENTHOOK; 2],
    /// Kept alive for as long as the registry entry exists.
    _sink: OwnSink,
}

impl Drop for OwnWatch {
    fn drop(&mut self) {
        // SAFETY: same contract as TargetWatch::drop: live handles, same thread.
        let ok = self.hooks.iter().all(|h| unsafe { UnhookWinEvent(*h) }.as_bool());
        if !ok {
            tracing::warn!("UnhookWinEvent(own) failed");
        }
        OWN_SINKS.with(|map| {
            if let Ok(mut m) = map.try_borrow_mut() {
                m.remove(&(self.hwnd.0 as isize));
            }
        });
    }
}

/// Install one hook covering the given event ids, scoped to `pid`.
fn install_hook(hwnd: HWND, pid: u32, events: &[(u32, u32)], skip_own: bool) -> PResult<HWINEVENTHOOK> {
    let (emin, emax) = events
        .iter()
        .fold((u32::MAX, 0u32), |(a, b), (a2, b2)| (a.min(*a2), b.max(*b2)));
    if events.is_empty() {
        return Err(PlatformError::Unsupported("empty event range"));
    }
    let mut flags = wm::WINEVENT_OUTOFCONTEXT;
    if skip_own {
        flags |= wm::WINEVENT_SKIPOWNPROCESS;
    }
    let _hwnd = hwnd; // documented: filtering happens in the registry, not the hook
    // SAFETY: out-of-context hook with a valid static callback; the registry
    // entry is inserted by the caller before the hook can fire meaningfully,
    // and the hook is unhooked in the watch's Drop on this same thread.
    let hook = unsafe { SetWinEventHook(emin, emax, None, Some(hook_proc), pid, 0, flags) };
    if hook.is_invalid() {
        return Err(PlatformError::Os("SetWinEventHook failed".into()));
    }
    Ok(hook)
}

/// Target lifecycle/geometry events, one hook per range.
///
/// They used to share one hook spanning 0x0003..0x800B, which subscribes to nearly every
/// accessibility event the target raises (caret, focus, selection, show/hide of every child
/// object) — Word produces thousands while the user types, each marshalled to our UI thread only
/// to be dropped by the filter, which made following the target lag.
fn target_events() -> [(u32, u32); 4] {
    [
        (wm::EVENT_SYSTEM_FOREGROUND, wm::EVENT_SYSTEM_FOREGROUND),
        (wm::EVENT_SYSTEM_MINIMIZESTART, wm::EVENT_SYSTEM_MINIMIZEEND),
        (wm::EVENT_OBJECT_DESTROY, wm::EVENT_OBJECT_DESTROY),
        (wm::EVENT_OBJECT_LOCATIONCHANGE, wm::EVENT_OBJECT_LOCATIONCHANGE),
    ]
}

/// `oa_platform::WindowTracker` backed by `SetWinEventHook`.
///
/// Construct on the UI thread; the returned `WatchHandle`s must also be dropped
/// there.
pub struct WinTracker {
    windows: std::sync::Arc<dyn WindowSystem>,
}

impl WinTracker {
    /// `windows` is used to resolve the target's process id so the hook is
    /// scoped to that process only.
    pub fn new(windows: std::sync::Arc<dyn WindowSystem>) -> Self {
        Self { windows }
    }

    /// The `Arc`-based tracker to pass into `Dock::new`.
    pub fn as_tracker(self: Rc<Self>) -> Rc<dyn WindowTracker> {
        self
    }

    fn pid_of(&self, id: WindowId) -> PResult<u32> {
        self.windows.describe(id).map(|w| w.pid)
    }
}

impl WindowTracker for WinTracker {
    fn watch(&self, id: WindowId, sink: Box<dyn Fn(WindowEvent)>) -> PResult<WatchHandle> {
        let pid = self.pid_of(id)?;
        let hwnd = HWND(id.0 as *mut core::ffi::c_void);
        let sink: Sink = Rc::from(sink);
        let mut hooks = Vec::with_capacity(4);
        for range in target_events() {
            match install_hook(hwnd, pid, &[range], true) {
                Ok(h) => hooks.push(h),
                Err(e) => {
                    for h in hooks {
                        // SAFETY: unhook the ones already installed before giving up.
                        unsafe {
                            let _ = UnhookWinEvent(h);
                        }
                    }
                    return Err(e);
                }
            }
        }
        // The hook may already have fired for unrelated events; registering
        // slightly late only means a few missed LOCATIONCHANGEs, and the
        // engine re-reads the frame on every event anyway.
        TARGET_SINKS.with(|map| {
            map.borrow_mut().insert(hwnd.0 as isize, Rc::clone(&sink));
        });
        Ok(WatchHandle(Box::new(TargetWatch {
            hwnd,
            hooks,
            _sink: sink,
        })))
    }

    fn watch_own_moves(&self, panel: WindowId, sink: Box<dyn Fn(OwnMoveEvent)>) -> PResult<WatchHandle> {
        let pid = self.pid_of(panel)?;
        let hwnd = HWND(panel.0 as *mut core::ffi::c_void);
        let sink: OwnSink = Rc::from(sink);
        // The panel lives in *our* process, so do not skip it.
        let move_size = install_hook(
            hwnd,
            pid,
            &[(wm::EVENT_SYSTEM_MOVESIZESTART, wm::EVENT_SYSTEM_MOVESIZEEND)],
            false,
        )?;
        let location = match install_hook(
            hwnd,
            pid,
            &[(wm::EVENT_OBJECT_LOCATIONCHANGE, wm::EVENT_OBJECT_LOCATIONCHANGE)],
            false,
        ) {
            Ok(h) => h,
            Err(e) => {
                // SAFETY: unhook the one we already installed before giving up.
                unsafe {
                    let _ = UnhookWinEvent(move_size);
                }
                return Err(e);
            }
        };
        OWN_SINKS.with(|map| {
            map.borrow_mut().insert(hwnd.0 as isize, Rc::clone(&sink));
        });
        Ok(WatchHandle(Box::new(OwnWatch {
            hwnd,
            hooks: [move_size, location],
            _sink: sink,
        })))
    }
}
