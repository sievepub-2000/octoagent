//! State-machine tests driving the public `Dock` API with in-memory fakes.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use oa_core::bus::{DockSide, DockState};
use oa_core::{PhysRect, WindowId};
use oa_platform::{OwnMoveEvent, WindowEvent};

use crate::fake::{FakeTracker, FakeWindows};
use crate::geometry::MaximizedBehavior;
use crate::{Dock, DockConfig, DockEvent, Memory};

const PANEL: u64 = 1;
const TARGET: u64 = 2;

fn r(x: i32, y: i32, w: i32, h: i32) -> PhysRect {
    PhysRect { x, y, w, h }
}

/// Panel + Word target + work area, 1.0 scale; panel starts floating at (1500,100,360x600).
fn setup() -> (FakeWindows, FakeTracker, Dock, Rc<RefCell<Vec<DockEvent>>>) {
    let windows = FakeWindows::new();
    windows.set_work(r(0, 0, 1920, 1080));
    windows.set_scale(1.0);
    windows.set_pid(1000);
    windows.add(PANEL, "octopanel.exe", r(1500, 100, 360, 600));
    windows.add(TARGET, "WINWORD.EXE", r(400, 100, 500, 700));
    let tracker = FakeTracker::new();
    let events: Rc<RefCell<Vec<DockEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink_events = Rc::clone(&events);
    let dock = Dock::new(
        WindowId(PANEL),
        Rc::new(windows.clone()),
        Rc::new(tracker.clone()),
        DockConfig::default(),
        Box::new(move |ev| sink_events.borrow_mut().push(ev)),
    )
    .expect("test dock");
    (windows, tracker, dock, events)
}

#[test]
fn dock_right_places_panel_beside_target() {
    let (windows, _t, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    assert_eq!(
        dock.state(),
        DockState::Docked {
            target: windows_wref(&windows, TARGET),
            side: DockSide::Right
        }
    );
    let last = windows.last_frame(PANEL).expect("panel frame");
    assert_eq!(last, r(900, 100, 360, 700));
    // Owner set for z-order following.
    assert_eq!(
        windows.owners().last().copied(),
        Some((WindowId(PANEL), Some(WindowId(TARGET))))
    );
    // Placement uses the follow flags (no activate, keep z-order); then the panel is raised above
    // the document without ever taking the focus.
    let panel_calls: Vec<_> = windows
        .frames()
        .into_iter()
        .filter(|f| f.id == WindowId(PANEL))
        .collect();
    assert!(
        panel_calls
            .iter()
            .any(|c| c.flags.no_activate && c.flags.keep_z_order),
        "placement"
    );
    assert!(panel_calls.iter().all(|c| c.flags.no_activate), "never activates");
}

fn windows_wref(w: &FakeWindows, id: u64) -> oa_core::WindowRef {
    use oa_platform::WindowSystem;
    w.describe(WindowId(id)).expect("wref")
}

#[test]
fn dock_flips_to_left_when_no_room_on_right() {
    let (windows, _t, dock, _e) = setup();
    // Overlay mode leaves the window where it is: the panel takes the other side.
    dock.set_config(DockConfig {
        maximized: MaximizedBehavior::Overlay,
        ..DockConfig::default()
    });
    windows.move_window(TARGET, r(1620, 100, 300, 700)); // hugs the right edge
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    let last = windows.last_frame(PANEL).expect("panel frame");
    assert_eq!(last, r(1260, 100, 360, 700)); // flipped to the left
    assert!(matches!(
        dock.state(),
        DockState::Docked {
            side: DockSide::Left,
            ..
        }
    ));
}

#[test]
fn dock_overlays_when_neither_side_fits() {
    let (windows, _t, dock, _e) = setup();
    // Maximized-like target filling the work area.
    windows.move_window(TARGET, r(0, 0, 1920, 1080));
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    let last = windows.last_frame(PANEL).expect("panel frame");
    assert_eq!(last, r(1560, 0, 360, 1080)); // inside, flush with the right edge
}

#[test]
fn follow_repositions_on_target_move() {
    let (windows, tracker, dock, events) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    windows.move_window(TARGET, r(200, 150, 800, 700));
    tracker.deliver(WindowEvent::Moved(r(200, 150, 800, 700)));
    let last = windows.last_frame(PANEL).expect("panel frame");
    assert_eq!(last, r(1000, 150, 360, 700));
    assert!(
        events
            .borrow()
            .iter()
            .any(|e| matches!(e, DockEvent::Followed { .. }))
    );
    let lat = dock.latency();
    assert_eq!(lat.samples, 1);
}

#[test]
fn minimize_hides_and_restore_redocks() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    tracker.deliver(WindowEvent::Minimized);
    assert!(matches!(dock.state(), DockState::TargetHidden { .. }));
    assert!(!windows.is_visible(PANEL));
    tracker.deliver(WindowEvent::Restored(r(100, 100, 800, 700)));
    assert!(matches!(
        dock.state(),
        DockState::Docked {
            side: DockSide::Right,
            ..
        }
    ));
    assert!(windows.is_visible(PANEL));
    let last = windows.last_frame(PANEL).expect("panel frame");
    assert_eq!(last, r(900, 100, 360, 700));
}

#[test]
fn fullscreen_hides_when_configured() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    // Target enters borderless fullscreen covering the work area.
    windows.move_window(TARGET, r(0, 0, 1920, 1080));
    tracker.deliver(WindowEvent::Moved(r(0, 0, 1920, 1080)));
    assert!(matches!(dock.state(), DockState::TargetHidden { .. }));
    assert!(!windows.is_visible(PANEL));
}

#[test]
fn destroy_target_yields_lost_and_clears_owner() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    let before = windows.last_frame(PANEL);
    tracker.deliver(WindowEvent::Destroyed);
    assert_eq!(
        dock.state(),
        DockState::Lost {
            reason: "target_closed".into()
        }
    );
    // Panel stays in place, owner cleared.
    assert_eq!(windows.last_frame(PANEL), before);
    assert_eq!(windows.owners().last().copied(), Some((WindowId(PANEL), None)));
    dock.reset_to_floating();
    assert_eq!(dock.state(), DockState::Floating);
}

#[test]
fn dragging_a_docked_panel_takes_the_target_along() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    let target_before = windows.rect_of(TARGET).expect("target rect");
    // The user drags the panel 120 right and 40 down: the target follows by the same offset, so
    // the two keep their relative position and stay docked (§7.4 "drag as one").
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(1020, 140, 360, 700));
    tracker.deliver_own(OwnMoveEvent::Moving(r(1020, 140, 360, 700)));
    assert_eq!(
        windows.rect_of(TARGET),
        Some(r(
            target_before.x + 120,
            target_before.y + 40,
            target_before.w,
            target_before.h
        )),
        "the target moved by the panel's offset"
    );
    tracker.deliver_own(OwnMoveEvent::Ended(r(1020, 140, 360, 700)));
    assert!(
        matches!(dock.state(), DockState::Docked { .. }),
        "dragging never separates the pair"
    );
    assert_eq!(
        windows.last_frame(PANEL),
        Some(r(1020, 140, 360, 700)),
        "the panel stays flush"
    );
}

#[test]
fn resizing_a_docked_panel_leaves_the_target_alone() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    let target_before = windows.last_frame(TARGET);
    tracker.deliver_own(OwnMoveEvent::Started);
    // Dragging the panel's left edge changes x *and* width: a resize, not a move.
    windows.move_window(PANEL, r(860, 100, 400, 700));
    tracker.deliver_own(OwnMoveEvent::Moving(r(860, 100, 400, 700)));
    assert_eq!(
        windows.last_frame(TARGET),
        target_before,
        "a resize must not move the document window"
    );
}

#[test]
fn drag_away_undocks_only_when_that_behaviour_is_enabled() {
    let (windows, tracker, dock, _e) = setup();
    dock.set_config(DockConfig {
        undock_by_drag: true,
        ..DockConfig::default()
    });
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    // Small drag (20px <= 48): snaps back, stays docked.
    windows.move_window(PANEL, r(920, 100, 360, 700));
    tracker.deliver_own(OwnMoveEvent::Started);
    tracker.deliver_own(OwnMoveEvent::Ended(r(920, 100, 360, 700)));
    assert!(matches!(dock.state(), DockState::Docked { .. }));
    assert_eq!(windows.last_frame(PANEL), Some(r(900, 100, 360, 700)));
    // Big drag (200px > 48): undocks.
    windows.move_window(PANEL, r(1100, 100, 360, 700));
    tracker.deliver_own(OwnMoveEvent::Started);
    tracker.deliver_own(OwnMoveEvent::Ended(r(1100, 100, 360, 700)));
    assert_eq!(dock.state(), DockState::Floating);
    assert_eq!(windows.owners().last().copied(), Some((WindowId(PANEL), None)));
}

#[test]
fn magnetic_snap_picks_nearest_edge() {
    let (windows, _t, dock, _e) = setup();
    // Two candidates: panel dropped 10px from A's right edge, far from B.
    windows.add(3, "code.exe", r(0, 0, 800, 600)); // A
    windows.add(4, "other.exe", r(2000, 0, 800, 600)); // B (other monitor)
    // Panel at x=810: 10px from A.right (800) -> snap Right to A.
    windows.move_window(PANEL, r(810, 100, 360, 600));
    assert!(dock.try_snap_after_drag());
    assert!(matches!(
        dock.state(),
        DockState::Docked {
            side: DockSide::Right,
            ..
        }
    ));
    // Top-aligned with the target, height capped to the target's height.
    assert_eq!(windows.last_frame(PANEL), Some(r(800, 0, 360, 600)));
}

#[test]
fn memory_remembers_side_per_process() {
    let (windows, _t, dock, _e) = setup();
    // First dock on the left; the process key is lowercased.
    dock.dock_to(WindowId(TARGET), Some(DockSide::Left))
        .expect("dock");
    let mem = dock.memory();
    assert_eq!(mem.side_by_app.get("winword.exe"), Some(&DockSide::Left));
    assert_eq!(mem.width_by_app.get("winword.exe"), Some(&360));
    // A fresh dock with side=None must reuse the remembered side.
    dock.undock();
    dock.dock_to(WindowId(TARGET), None).expect("re-dock");
    assert!(matches!(
        dock.state(),
        DockState::Docked {
            side: DockSide::Left,
            ..
        }
    ));
    let last = windows.last_frame(PANEL).expect("frame");
    assert_eq!(last, r(40, 100, 360, 700));
}

#[test]
fn squeeze_narrows_target_and_restore_on_undock() {
    let windows = FakeWindows::new();
    windows.set_work(r(0, 0, 1920, 1080));
    windows.set_scale(1.0);
    windows.set_pid(1000);
    windows.add(PANEL, "octopanel.exe", r(1500, 100, 360, 600));
    // Maximized target: no room on either side.
    windows.add(TARGET, "WINWORD.EXE", r(0, 0, 1920, 1080));
    let tracker = FakeTracker::new();
    let dock = Dock::new(
        WindowId(PANEL),
        Rc::new(windows.clone()),
        Rc::new(tracker),
        DockConfig {
            maximized: MaximizedBehavior::Squeeze,
            ..Default::default()
        },
        Box::new(|_| {}),
    )
    .expect("test dock");
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    // Target squeezed to 1920-360 = 1560 wide; panel flush at its right edge.
    assert_eq!(windows.last_frame(TARGET), Some(r(0, 0, 1560, 1080)));
    assert_eq!(windows.last_frame(PANEL), Some(r(1560, 0, 360, 1080)));
    dock.undock();
    assert_eq!(windows.last_frame(TARGET), Some(r(0, 0, 1920, 1080)));
}

#[test]
fn squeeze_restore_on_target_destroy() {
    let windows = FakeWindows::new();
    windows.set_work(r(0, 0, 1920, 1080));
    windows.set_scale(1.0);
    windows.set_pid(1000);
    windows.add(PANEL, "octopanel.exe", r(1500, 100, 360, 600));
    windows.add(TARGET, "WINWORD.EXE", r(0, 0, 1920, 1080));
    let tracker = FakeTracker::new();
    let dock = Dock::new(
        WindowId(PANEL),
        Rc::new(windows.clone()),
        Rc::new(tracker.clone()),
        DockConfig {
            maximized: MaximizedBehavior::Squeeze,
            ..Default::default()
        },
        Box::new(|_| {}),
    )
    .expect("test dock");
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    tracker.deliver(WindowEvent::Destroyed);
    assert_eq!(
        dock.state(),
        DockState::Lost {
            reason: "target_closed".into()
        }
    );
    assert_eq!(windows.last_frame(TARGET), Some(r(0, 0, 1920, 1080)));
}

#[test]
fn set_panel_width_repositions_and_clamps() {
    let (windows, _t, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    dock.set_panel_width(400).expect("width");
    assert_eq!(windows.last_frame(PANEL), Some(r(900, 100, 400, 700)));
    assert_eq!(dock.memory().width_by_app.get("winword.exe"), Some(&400));
    // Out-of-range widths clamp to [320, 640].
    dock.set_panel_width(100).expect("width");
    assert_eq!(windows.last_frame(PANEL), Some(r(900, 100, 320, 700)));
    dock.set_panel_width(5000).expect("width");
    assert_eq!(windows.last_frame(PANEL), Some(r(900, 100, 640, 700)));
}

#[test]
fn swap_side_flips_and_dock_to_foreground_works() {
    let (windows, _t, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    dock.swap_side().expect("swap");
    assert!(matches!(
        dock.state(),
        DockState::Docked {
            side: DockSide::Left,
            ..
        }
    ));
    assert_eq!(windows.last_frame(PANEL), Some(r(40, 100, 360, 700)));
    // Foreground docking.
    dock.undock();
    windows.set_foreground(Some(TARGET));
    dock.dock_to_foreground().expect("fg dock");
    assert!(matches!(dock.state(), DockState::Docked { target, .. } if target.id == WindowId(TARGET)));
}

#[test]
fn dpi_scaling_converts_thresholds_and_width() {
    let (windows, _t, dock, _e) = setup();
    windows.set_scale(1.5); // 144 dpi
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    // 360 dip -> 540 physical at 1.5x.
    assert_eq!(windows.last_frame(PANEL), Some(r(900, 100, 540, 700)));
}

#[test]
fn candidates_exclude_the_panel_itself() {
    let (_windows, _t, dock, _e) = setup();
    let ids: Vec<u64> = dock.candidates().iter().map(|w| w.id.0).collect();
    assert!(!ids.contains(&PANEL));
    assert!(ids.contains(&TARGET));
}

#[test]
fn memory_serde_roundtrip() {
    let mut m = Memory::default();
    m.side_by_app.insert("winword.exe".into(), DockSide::Left);
    m.width_by_app.insert("winword.exe".into(), 420);
    let json = serde_json::to_string(&m).expect("serialize");
    let back: Memory = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(m, back);
    // DockSide serializes as snake_case strings.
    assert!(json.contains("\"left\""));
    let empty = Memory::default();
    assert_eq!(empty.side_by_app, BTreeMap::new());
}

#[test]
fn dock_config_defaults_match_spec() {
    let c = DockConfig::default();
    assert_eq!(c.snap_threshold_dip, 24);
    assert_eq!(c.undock_threshold_dip, 48);
    assert_eq!(c.gap_dip, 0);
    assert_eq!(c.maximized, MaximizedBehavior::Squeeze);
    assert!(c.hide_in_fullscreen);
    assert_eq!(c.min_width_dip, 320);
    assert_eq!(c.max_width_dip, 640);
}

#[test]
fn latency_percentiles_over_follow_samples() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    for i in 0..20 {
        windows.move_window(TARGET, r(100 + i * 4, 100, 800, 700));
        tracker.deliver(WindowEvent::Moved(r(100 + i * 4, 100, 800, 700)));
    }
    let lat = dock.latency();
    assert_eq!(lat.samples, 20);
    assert!(lat.p95_us >= lat.p50_us);
    assert!(lat.max_us >= lat.p95_us);
}

// ---- admissible targets (2026-09-25: the panel docked to claude.exe and dragged it around) ----

const CHAT: u64 = 7;

#[test]
fn dropping_the_panel_next_to_a_non_document_window_never_docks() {
    let (windows, tracker, dock, _e) = setup();
    // A chat app right where the panel is dropped (10 px from its right edge).
    windows.add_app(CHAT, "claude.exe", oa_core::AppKind::Other, r(0, 0, 800, 900));
    let chat_before = windows.rect_of(CHAT);
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(810, 100, 360, 600));
    tracker.deliver_own(OwnMoveEvent::Moving(r(810, 100, 360, 600)));
    tracker.deliver_own(OwnMoveEvent::Ended(r(810, 100, 360, 600)));
    assert_eq!(
        dock.state(),
        DockState::Floating,
        "a plain drag stays a plain drag"
    );
    assert!(
        windows.owners().is_empty(),
        "no owner relationship with the chat app"
    );
    assert_eq!(windows.rect_of(CHAT), chat_before, "the other app is never moved");
    assert_eq!(
        windows.rect_of(PANEL),
        Some(r(810, 100, 360, 600)),
        "the panel stays where it was dropped"
    );
}

#[test]
fn docking_to_an_unsupported_window_is_refused() {
    let (windows, _t, dock, _e) = setup();
    windows.add_app(CHAT, "chrome.exe", oa_core::AppKind::Browser, r(0, 0, 800, 900));
    assert!(dock.dock_to(WindowId(CHAT), Some(DockSide::Right)).is_err());
    assert_eq!(dock.state(), DockState::Floating);
    assert!(windows.panel_frames(PANEL).is_empty(), "the panel was not moved");
}

#[test]
fn a_process_the_user_listed_may_be_docked_to() {
    let (windows, _t, dock, _e) = setup();
    windows.add_app(CHAT, "MyEditor.exe", oa_core::AppKind::Other, r(0, 0, 800, 900));
    dock.set_extra_dockable(vec!["myeditor.EXE".into()]);
    windows.move_window(PANEL, r(810, 100, 360, 600));
    assert!(dock.try_snap_after_drag());
    assert!(matches!(dock.state(), DockState::Docked { .. }));
}

#[test]
fn resizing_a_floating_panel_next_to_a_document_never_snaps() {
    let (windows, tracker, dock, _e) = setup();
    // Word's right edge is at 900; the user drags the panel's left edge to 905 (a resize).
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(905, 100, 955, 600));
    tracker.deliver_own(OwnMoveEvent::Ended(r(905, 100, 955, 600)));
    assert_eq!(dock.state(), DockState::Floating);
}

#[test]
fn moving_a_floating_panel_next_to_a_document_snaps() {
    let (windows, tracker, dock, _e) = setup();
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(910, 120, 360, 600));
    tracker.deliver_own(OwnMoveEvent::Ended(r(910, 120, 360, 600)));
    assert!(matches!(
        dock.state(),
        DockState::Docked {
            side: DockSide::Right,
            ..
        }
    ));
    assert_eq!(
        windows.last_frame(PANEL),
        Some(r(900, 100, 360, 700)),
        "flush and as tall as Word"
    );
}

#[test]
fn a_panel_snapped_by_dragging_follows_the_document_window() {
    // 2026-09-25: after a drag-snap the panel never followed — the snap docked without
    // subscribing to the target's moves.
    let (windows, tracker, dock, _e) = setup();
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(910, 120, 360, 600));
    tracker.deliver_own(OwnMoveEvent::Ended(r(910, 120, 360, 600)));
    assert!(matches!(
        dock.state(),
        DockState::Docked {
            side: DockSide::Right,
            ..
        }
    ));
    // The user drags Word 150 right, 80 down.
    windows.move_window(TARGET, r(550, 180, 500, 700));
    tracker.deliver(WindowEvent::Moved(r(550, 180, 500, 700)));
    assert_eq!(
        windows.last_frame(PANEL),
        Some(r(1050, 180, 360, 700)),
        "the panel followed"
    );
}

// ---- maximized documents (2026-09-25) ----

#[test]
fn maximizing_the_document_keeps_the_panel_visible() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    // Maximized: exactly the work area — not full screen.
    windows.set_window_state(TARGET, oa_platform::WindowState::Maximized);
    windows.move_window(TARGET, r(0, 0, 1920, 1080));
    tracker.deliver(WindowEvent::Moved(r(0, 0, 1920, 1080)));
    assert!(
        matches!(dock.state(), DockState::Docked { .. }),
        "{:?}",
        dock.state()
    );
    assert!(windows.is_visible(PANEL));
    assert_eq!(
        windows.last_frame(PANEL),
        Some(r(1560, 0, 360, 1080)),
        "overlaid inside the right edge"
    );
}

#[test]
fn a_real_full_screen_still_hides_the_panel() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    windows.set_window_state(TARGET, oa_platform::WindowState::FullScreen);
    tracker.deliver(WindowEvent::Moved(r(0, 0, 1920, 1080)));
    assert!(matches!(dock.state(), DockState::TargetHidden { .. }));
}

#[test]
fn dropping_the_panel_at_a_maximized_windows_edge_docks_it() {
    let (windows, tracker, dock, _e) = setup();
    windows.set_window_state(TARGET, oa_platform::WindowState::Maximized);
    windows.move_window(TARGET, r(0, 0, 1920, 1080));
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(1550, 100, 360, 600)); // right edge 10 px inside the screen edge
    tracker.deliver_own(OwnMoveEvent::Ended(r(1550, 100, 360, 600)));
    assert!(
        matches!(
            dock.state(),
            DockState::Docked {
                side: DockSide::Right,
                ..
            }
        ),
        "{:?}",
        dock.state()
    );
    assert_eq!(windows.last_frame(PANEL), Some(r(1560, 0, 360, 1080)));
}

#[test]
fn a_small_nudge_off_a_maximized_window_snaps_back() {
    let (windows, tracker, dock, _e) = setup();
    windows.set_window_state(TARGET, oa_platform::WindowState::Maximized);
    windows.move_window(TARGET, r(0, 0, 1920, 1080));
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(1545, 10, 360, 1080));
    tracker.deliver_own(OwnMoveEvent::Ended(r(1545, 10, 360, 1080)));
    assert!(matches!(dock.state(), DockState::Docked { .. }));
    assert_eq!(windows.last_frame(PANEL), Some(r(1560, 0, 360, 1080)));
}

#[test]
fn inner_edge_snap_never_fires_far_from_the_edges() {
    use crate::geometry::snap_side;
    // Panel in the middle of a big window: no snap.
    assert_eq!(snap_side(r(700, 100, 360, 600), r(0, 0, 1920, 1080), 24), None);
    // Outer edge still wins where both apply.
    assert_eq!(
        snap_side(r(810, 100, 360, 600), r(0, 0, 800, 900), 24),
        Some(DockSide::Right)
    );
}

#[test]
fn activating_the_document_raises_the_panel_without_taking_focus() {
    // 2026-09-26: the owner link did not keep the panel above a maximized Excel.
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    let before = windows.frames().len();
    tracker.deliver(WindowEvent::Foreground(true));
    let raise = windows
        .frames()
        .into_iter()
        .skip(before)
        .find(|f| f.id == WindowId(PANEL))
        .expect("a raise");
    assert!(raise.flags.no_activate, "the document keeps the focus");
    assert!(!raise.flags.keep_z_order, "the panel is re-stacked on top");
    assert_eq!(raise.rect, r(900, 100, 360, 700), "and stays where it is");
}

#[test]
fn undocking_maximizes_a_window_that_was_maximized_again() {
    let (windows, _tracker, dock, _e) = setup();
    windows.set_window_state(TARGET, oa_platform::WindowState::Maximized);
    windows.move_window(TARGET, r(0, 0, 1920, 1080));
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    // The platform restores a window it narrows.
    windows.set_window_state(TARGET, oa_platform::WindowState::Normal);
    assert_eq!(windows.rect_of(TARGET), Some(r(0, 0, 1560, 1080)));
    dock.undock();
    assert_eq!(
        oa_platform::WindowSystem::state(&windows, WindowId(TARGET)).ok(),
        Some(oa_platform::WindowState::Maximized)
    );
    assert_eq!(windows.rect_of(TARGET), Some(r(0, 0, 1920, 1080)));
}

#[test]
fn swapping_sides_never_narrows_the_window_twice() {
    let (windows, _tracker, dock, _e) = setup();
    windows.set_window_state(TARGET, oa_platform::WindowState::Maximized);
    windows.move_window(TARGET, r(0, 0, 1920, 1080));
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    assert_eq!(windows.rect_of(TARGET), Some(r(0, 0, 1560, 1080)));
    dock.swap_side().expect("swap");
    assert_eq!(windows.rect_of(TARGET), Some(r(360, 0, 1560, 1080)));
    dock.swap_side().expect("swap back");
    assert_eq!(windows.rect_of(TARGET), Some(r(0, 0, 1560, 1080)));
    dock.undock();
    assert_eq!(windows.rect_of(TARGET), Some(r(0, 0, 1920, 1080)));
}

#[test]
fn a_pair_dragged_toward_the_edge_makes_room_instead_of_covering_the_window() {
    let (windows, tracker, dock, _e) = setup();
    // A wide window: docked on the right, the panel just fits.
    windows.move_window(TARGET, r(200, 100, 1300, 700));
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    assert_eq!(windows.last_frame(PANEL), Some(r(1500, 100, 360, 700)));
    // Dragged 200 to the right: the panel would leave the screen and the window with it.
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(1700, 100, 360, 700));
    tracker.deliver_own(OwnMoveEvent::Moving(r(1700, 100, 360, 700)));
    tracker.deliver_own(OwnMoveEvent::Ended(r(1700, 100, 360, 700)));
    let t = windows.rect_of(TARGET).expect("target");
    let p = windows.last_frame(PANEL).expect("panel");
    assert!(
        matches!(
            dock.state(),
            DockState::Docked {
                side: DockSide::Right,
                ..
            }
        ),
        "still docked on the right, not flipped to the left"
    );
    assert_eq!(p.x, t.right(), "the panel sits beside the window, not over it");
    assert!(p.right() <= 1920, "on screen: {p:?}");
    assert_eq!(t.w, 1300, "it fits without narrowing");
}

#[test]
fn a_window_narrowed_from_maximized_stays_beside_the_dragged_panel() {
    let (windows, tracker, dock, _e) = setup();
    windows.set_window_state(TARGET, oa_platform::WindowState::Maximized);
    windows.move_window(TARGET, r(0, 0, 1920, 1080));
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    assert_eq!(windows.rect_of(TARGET), Some(r(0, 0, 1560, 1080)));
    // Narrowing restored it, as on Windows: the panel is dragged left and dropped over it.
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(1100, 60, 360, 1080));
    tracker.deliver_own(OwnMoveEvent::Moving(r(1100, 60, 360, 1080)));
    assert_eq!(
        windows.rect_of(TARGET),
        Some(r(0, 0, 1560, 1080)),
        "the window stays put"
    );
    tracker.deliver_own(OwnMoveEvent::Ended(r(1100, 60, 360, 1080)));
    assert!(matches!(
        dock.state(),
        DockState::Docked {
            side: DockSide::Right,
            ..
        }
    ));
    assert_eq!(
        windows.last_frame(PANEL),
        Some(r(1560, 0, 360, 1080)),
        "back beside it"
    );
}

// ---- maximize / restore by the user while docked (2026-10-18) ----

/// The user clicks Word's maximize button; the window event follows.
fn click_maximize(windows: &FakeWindows, tracker: &FakeTracker) {
    windows.user_maximize(TARGET);
    tracker.deliver(WindowEvent::Moved(windows.rect_of(TARGET).expect("target")));
}

fn target_state(windows: &FakeWindows) -> Option<oa_platform::WindowState> {
    oa_platform::WindowSystem::state(windows, WindowId(TARGET)).ok()
}

#[test]
fn maximize_then_maximize_again_gives_the_window_its_own_size_back() {
    // Word narrowed beside the panel after a maximize looks restored to Windows, so its next
    // maximize click must restore it: before, it was narrowed to the same size again and the user
    // could never change the window size from its buttons.
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    let own = r(400, 100, 500, 700);
    click_maximize(&windows, &tracker);
    assert_eq!(
        windows.rect_of(TARGET),
        Some(r(0, 0, 1560, 1080)),
        "fills beside the panel"
    );
    assert_eq!(windows.last_frame(PANEL), Some(r(1560, 0, 360, 1080)));
    // A late event from the same maximize changes nothing.
    tracker.deliver(WindowEvent::Moved(r(0, 0, 1560, 1080)));
    assert_eq!(windows.rect_of(TARGET), Some(r(0, 0, 1560, 1080)));

    click_maximize(&windows, &tracker);
    assert_eq!(windows.rect_of(TARGET), Some(own), "back to its own size");
    assert_eq!(target_state(&windows), Some(oa_platform::WindowState::Normal));
    assert_eq!(
        windows.last_frame(PANEL),
        Some(r(900, 100, 360, 700)),
        "panel beside it"
    );
    tracker.deliver(WindowEvent::Moved(own));
    assert_eq!(windows.rect_of(TARGET), Some(own), "and it stays there");

    // And again, as often as the user likes.
    click_maximize(&windows, &tracker);
    assert_eq!(windows.rect_of(TARGET), Some(r(0, 0, 1560, 1080)));
    click_maximize(&windows, &tracker);
    assert_eq!(windows.rect_of(TARGET), Some(own));
    assert!(matches!(
        dock.state(),
        DockState::Docked {
            side: DockSide::Right,
            ..
        }
    ));

    // Restored, it is an ordinary window: undocking leaves it as it is.
    dock.undock();
    assert_eq!(windows.rect_of(TARGET), Some(own));
    assert_eq!(target_state(&windows), Some(oa_platform::WindowState::Normal));
}

#[test]
fn undocking_while_maximized_beside_the_panel_maximizes_again() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    click_maximize(&windows, &tracker);
    dock.undock();
    assert_eq!(target_state(&windows), Some(oa_platform::WindowState::Maximized));
    assert_eq!(windows.rect_of(TARGET), Some(r(0, 0, 1920, 1080)));
}

#[test]
fn a_window_that_was_maximized_when_docked_restores_to_its_own_size() {
    let (windows, tracker, dock, _e) = setup();
    windows.user_maximize(TARGET); // e.g. a new document opened maximized
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    assert_eq!(windows.rect_of(TARGET), Some(r(0, 0, 1560, 1080)));
    click_maximize(&windows, &tracker);
    assert_eq!(windows.rect_of(TARGET), Some(r(400, 100, 500, 700)));
    dock.undock();
    assert_eq!(target_state(&windows), Some(oa_platform::WindowState::Normal));
    assert_eq!(windows.rect_of(TARGET), Some(r(400, 100, 500, 700)));
}

#[test]
fn restoring_never_puts_the_window_under_the_panel() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Left))
        .expect("dock");
    // Its own rectangle reaches where the panel sits on the left: moved clear of it.
    windows.move_window(TARGET, r(100, 100, 500, 700));
    click_maximize(&windows, &tracker);
    assert_eq!(windows.rect_of(TARGET), Some(r(360, 0, 1560, 1080)));
    click_maximize(&windows, &tracker);
    let t = windows.rect_of(TARGET).expect("target");
    let p = windows.last_frame(PANEL).expect("panel");
    assert_eq!(t, r(360, 100, 500, 700));
    assert!(p.right() <= t.x, "panel {p:?} beside window {t:?}");
}

#[test]
fn a_window_resized_by_hand_is_narrowed_again_on_the_next_maximize() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    click_maximize(&windows, &tracker);
    // The user drags the window's edge: an ordinary window again.
    windows.move_window(TARGET, r(0, 0, 1200, 1080));
    tracker.deliver(WindowEvent::Moved(r(0, 0, 1200, 1080)));
    assert_eq!(
        windows.rect_of(TARGET),
        Some(r(0, 0, 1200, 1080)),
        "the user's size is kept"
    );
    click_maximize(&windows, &tracker);
    assert_eq!(
        windows.rect_of(TARGET),
        Some(r(0, 0, 1560, 1080)),
        "maximize, not restore"
    );
    click_maximize(&windows, &tracker);
    assert_eq!(
        windows.rect_of(TARGET),
        Some(r(0, 0, 1200, 1080)),
        "back to the user's size"
    );
}

#[test]
fn every_dockable_app_can_maximize_and_restore_beside_the_panel() {
    use oa_core::AppKind;
    let apps = [
        ("EXCEL.EXE", AppKind::Excel),
        ("POWERPNT.EXE", AppKind::PowerPoint),
        ("OUTLOOK.EXE", AppKind::Outlook),
        ("wps.exe", AppKind::WpsWriter),
        ("et.exe", AppKind::WpsSheets),
        ("wpp.exe", AppKind::WpsPresentation),
        ("VISIO.EXE", AppKind::Visio),
        ("ONENOTE.EXE", AppKind::OneNote),
        ("MSPUB.EXE", AppKind::Publisher),
        ("MSACCESS.EXE", AppKind::Access),
        ("WINPROJ.EXE", AppKind::Project),
        ("SumatraPDF.exe", AppKind::PdfViewer),
        ("notepad.exe", AppKind::TextEditor),
        ("mspaint.exe", AppKind::ImageEditor),
        // An app the user added under dock.custom_apps.
        ("myapp.exe", AppKind::Other),
    ];
    for (process, app) in apps {
        for side in [DockSide::Right, DockSide::Left] {
            let (windows, tracker, dock, _e) = setup();
            windows.add_app(TARGET, process, app, r(500, 120, 600, 650));
            dock.set_extra_dockable(vec!["myapp.exe".into()]);
            dock.dock_to(WindowId(TARGET), Some(side))
                .unwrap_or_else(|e| panic!("{process}: dock: {e}"));
            let own = windows.rect_of(TARGET).expect("target");
            let filled = match side {
                DockSide::Right => r(0, 0, 1560, 1080),
                DockSide::Left => r(360, 0, 1560, 1080),
            };
            for round in 0..2 {
                click_maximize(&windows, &tracker);
                assert_eq!(
                    windows.rect_of(TARGET),
                    Some(filled),
                    "{process} {side:?} round {round}: maximize"
                );
                click_maximize(&windows, &tracker);
                assert_eq!(
                    windows.rect_of(TARGET),
                    Some(own),
                    "{process} {side:?} round {round}: restore"
                );
                let p = windows.last_frame(PANEL).expect("panel");
                assert!(
                    p.right() <= own.x || p.x >= own.right(),
                    "{process} {side:?}: panel {p:?} covers window {own:?}"
                );
            }
            // Resized by hand: the user's size sticks.
            let mine = PhysRect {
                w: own.w - 100,
                ..own
            };
            windows.move_window(TARGET, mine);
            tracker.deliver(WindowEvent::Moved(mine));
            assert_eq!(
                windows.rect_of(TARGET),
                Some(mine),
                "{process} {side:?}: hand resize kept"
            );
        }
    }
}

fn maximized_events(events: &Rc<RefCell<Vec<DockEvent>>>) -> Vec<bool> {
    events
        .borrow()
        .iter()
        .filter_map(|e| match e {
            DockEvent::Maximized(on) => Some(*on),
            _ => None,
        })
        .collect()
}

#[test]
fn a_floating_panel_maximizes_to_the_work_area_and_restores_its_rectangle() {
    let (windows, _t, dock, events) = setup();
    assert!(dock.toggle_maximized().expect("maximize"));
    assert!(dock.maximized());
    assert_eq!(windows.rect_of(PANEL), Some(r(0, 0, 1920, 1080)));
    assert!(!dock.toggle_maximized().expect("restore"));
    assert!(!dock.maximized());
    assert_eq!(windows.rect_of(PANEL), Some(r(1500, 100, 360, 600)));
    assert_eq!(maximized_events(&events), [true, false]);
    assert_eq!(dock.state(), DockState::Floating);
}

#[test]
fn a_docked_panel_maximizes_detached_and_docks_again_on_restore() {
    let (windows, _t, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Left))
        .expect("dock");
    assert!(dock.toggle_maximized().expect("maximize"));
    assert_eq!(dock.state(), DockState::Floating, "detached while maximized");
    assert_eq!(windows.rect_of(PANEL), Some(r(0, 0, 1920, 1080)));
    assert!(!dock.toggle_maximized().expect("restore"));
    assert_eq!(
        dock.state(),
        DockState::Docked {
            target: windows_wref(&windows, TARGET),
            side: DockSide::Left
        },
        "same window, same side"
    );
    assert_eq!(windows.rect_of(PANEL), Some(r(40, 100, 360, 700)));
}

#[test]
fn restoring_after_the_document_closed_floats_the_panel() {
    let (windows, _t, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    let before = windows.rect_of(PANEL).expect("panel");
    dock.toggle_maximized().expect("maximize");
    windows.remove(TARGET);
    dock.toggle_maximized().expect("restore");
    assert_eq!(dock.state(), DockState::Floating);
    assert_eq!(windows.rect_of(PANEL), Some(before));
}

#[test]
fn moving_a_maximized_panel_ends_the_maximize_without_snapping() {
    let (windows, tracker, dock, events) = setup();
    dock.toggle_maximized().expect("maximize");
    tracker.deliver_own(OwnMoveEvent::Started);
    // Dropped right beside Word's edge: would snap if it were an ordinary move.
    windows.move_window(PANEL, r(905, 100, 360, 600));
    tracker.deliver_own(OwnMoveEvent::Ended(r(905, 100, 360, 600)));
    assert!(!dock.maximized());
    assert_eq!(dock.state(), DockState::Floating);
    assert_eq!(maximized_events(&events), [true, false]);
}

#[test]
fn widening_a_docked_panel_on_its_inner_edge_narrows_the_document() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    assert_eq!(windows.rect_of(PANEL), Some(r(900, 100, 360, 700)));
    // The user drags the panel's left edge (facing Word) 100 px to the left.
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(800, 100, 460, 700));
    tracker.deliver_own(OwnMoveEvent::Moving(r(800, 100, 460, 700)));
    // The app reports the new width while the loop runs: it must not pull the edge back.
    let calls = windows.frames().len();
    dock.set_panel_width(460).expect("width");
    assert_eq!(windows.frames().len(), calls, "nothing re-placed mid-drag");
    tracker.deliver_own(OwnMoveEvent::Ended(r(800, 100, 460, 700)));
    assert_eq!(dock.panel_width_dip(), 460);
    assert_eq!(
        windows.rect_of(TARGET),
        Some(r(400, 100, 400, 700)),
        "Word gives way"
    );
    assert_eq!(
        windows.rect_of(PANEL),
        Some(r(800, 100, 460, 700)),
        "outer edge stays"
    );
    assert!(matches!(dock.state(), DockState::Docked { .. }));

    // Narrowing it again gives Word its width back, but never more than it had.
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(950, 100, 310, 700));
    tracker.deliver_own(OwnMoveEvent::Ended(r(950, 100, 310, 700)));
    assert_eq!(windows.rect_of(TARGET), Some(r(400, 100, 500, 700)));
    assert_eq!(
        windows.rect_of(PANEL),
        Some(r(900, 100, 320, 700)),
        "flush, at the minimum width"
    );

    dock.undock();
    assert_eq!(windows.rect_of(TARGET), Some(r(400, 100, 500, 700)));
}

#[test]
fn widening_a_panel_docked_on_the_left_narrows_the_document_from_its_left() {
    let (windows, tracker, dock, _e) = setup();
    dock.dock_to(WindowId(TARGET), Some(DockSide::Left))
        .expect("dock");
    assert_eq!(windows.rect_of(PANEL), Some(r(40, 100, 360, 700)));
    tracker.deliver_own(OwnMoveEvent::Started);
    windows.move_window(PANEL, r(40, 100, 420, 700));
    tracker.deliver_own(OwnMoveEvent::Ended(r(40, 100, 420, 700)));
    assert_eq!(windows.rect_of(TARGET), Some(r(460, 100, 440, 700)));
    assert_eq!(windows.rect_of(PANEL), Some(r(40, 100, 420, 700)));
}

#[test]
fn restoring_never_goes_back_to_a_rectangle_off_the_screen() {
    let (windows, _t, dock, _e) = setup();
    // The panel sat on a second monitor that has since been unplugged.
    windows.move_window(PANEL, r(2500, 100, 360, 600));
    dock.toggle_maximized().expect("maximize");
    dock.toggle_maximized().expect("restore");
    assert_eq!(windows.rect_of(PANEL), Some(r(780, 240, 360, 600)));
}

#[test]
fn a_browser_window_opened_for_a_pdf_is_dockable_only_once_allowed() {
    let (windows, _t, dock, _e) = setup();
    const EDGE: u64 = 7;
    windows.add_app(
        EDGE,
        "msedge.exe",
        oa_core::AppKind::Browser,
        r(300, 100, 800, 800),
    );
    assert!(
        dock.dock_to(WindowId(EDGE), None).is_err(),
        "browsers are no dock target"
    );
    assert!(!dock.candidates().iter().any(|w| w.id == WindowId(EDGE)));
    dock.allow_window(WindowId(EDGE));
    assert!(dock.candidates().iter().any(|w| w.id == WindowId(EDGE)));
    dock.dock_to(WindowId(EDGE), Some(DockSide::Right)).expect("dock");
    assert!(matches!(dock.state(), DockState::Docked { .. }));
}

#[test]
fn a_window_without_room_beside_it_moves_aside_before_it_is_narrowed() {
    let (windows, _t, dock, _e) = setup();
    // Chrome near the right edge (0.1.25: it was narrowed to 332 px instead of moved).
    windows.move_window(TARGET, r(1100, 100, 700, 800));
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    assert_eq!(
        windows.rect_of(TARGET),
        Some(r(860, 100, 700, 800)),
        "moved left, same width"
    );
    assert_eq!(windows.rect_of(PANEL), Some(r(1560, 100, 360, 800)));
    dock.undock();
    assert_eq!(
        windows.rect_of(TARGET),
        Some(r(1100, 100, 700, 800)),
        "put back on undock"
    );
    // Wider than the space beside the panel: moved to the edge and narrowed by the rest only.
    windows.move_window(TARGET, r(300, 100, 1700, 800));
    dock.dock_to(WindowId(TARGET), Some(DockSide::Right))
        .expect("dock");
    assert_eq!(windows.rect_of(TARGET), Some(r(0, 100, 1560, 800)));
}
