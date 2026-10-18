//! Pure geometry helpers for the docking engine (§7.2, §7.4).
//!
//! No `unsafe`, no platform calls: everything here is plain integer math over
//! physical-pixel rectangles, so it is fully unit-testable on any platform.
//! Ported verbatim from the M0 spike (`spikes/slint-glass/dock/src/geometry.rs`),
//! with `Rect` replaced by [`oa_core::PhysRect`] and `Side` by
//! [`oa_core::bus::DockSide`].

use oa_core::PhysRect;
use oa_core::bus::DockSide;

/// Convert device-independent pixels (96 dpi reference) to physical pixels for
/// the given DPI scale factor, rounding half away from zero so magnitudes never
/// shrink below intent.
pub fn scale(dip: i32, factor: f64) -> i32 {
    let f = if factor.is_finite() { factor.max(0.0) } else { 0.0 };
    let v = dip as f64 * f;
    let q = if v >= 0.0 {
        (v + 48.0 / 96.0).floor()
    } else {
        -(((-v) + 48.0 / 96.0).floor())
    };
    q as i32
}

/// What to do when the panel does not fit next to the target (e.g. maximized).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaximizedBehavior {
    /// Cover a strip of the target, flush with the chosen edge (default).
    Overlay,
    /// Squeeze the target narrower to make room for the panel.
    Squeeze,
}

/// Where the panel goes when docked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    /// Panel rectangle in physical pixels.
    pub rect: PhysRect,
    /// The side actually used (may differ from the requested one).
    pub side: DockSide,
    /// True when the panel covers part of the target (neither side fits).
    pub overlay: bool,
}

/// Compute the panel rectangle when docked to `target` on `side`.
///
/// Rules (all values in physical pixels):
///
/// - `Right` -> `x = target.right + gap`; `Left` -> `x = target.left - panel_w - gap`
/// - `y = target.top`, `h = target.height`
///
/// If the chosen side does not fit inside `work`, the other side is tried; if
/// neither fits, the panel is placed *inside* the target, flush with the chosen
/// edge (`overlay = true`). With `side == None` the side with more free space
/// inside `work` wins (ties go to `Right`). The height never exceeds the work
/// area and `y` is clamped into `work`.
pub fn placement(
    target: PhysRect,
    work: PhysRect,
    panel_w: i32,
    side: Option<DockSide>,
    gap: i32,
) -> Placement {
    let side = side.unwrap_or_else(|| {
        let left_space = target.x - work.x;
        let right_space = work.right() - target.right();
        if right_space >= left_space {
            DockSide::Right
        } else {
            DockSide::Left
        }
    });

    let other = match side {
        DockSide::Left => DockSide::Right,
        DockSide::Right => DockSide::Left,
    };
    let fits = |s: DockSide| match s {
        DockSide::Right => target.right() + gap + panel_w <= work.right(),
        DockSide::Left => target.x - gap - panel_w >= work.x,
    };

    let used = if fits(side) {
        side
    } else if fits(other) {
        other
    } else {
        // Neither side fits: hug the target edge from the inside.
        side
    };

    let overlay = !fits(used);
    let x = match used {
        DockSide::Right => {
            if fits(used) {
                target.right() + gap
            } else {
                (target.right() - panel_w).max(target.x)
            }
        }
        DockSide::Left => {
            if fits(used) {
                target.x - panel_w - gap
            } else {
                target.x.min(target.right() - panel_w)
            }
        }
    };

    let mut y = target.y;
    let mut h = target.h;
    if h > work.h {
        h = work.h;
    }
    if y + h > work.bottom() {
        y = work.bottom() - h;
    }
    if y < work.y {
        y = work.y;
    }
    // Never past the edge of the screen: a maximized window's frame reaches 8 px beyond the work
    // area (its invisible resize border), and a panel hugging that edge lost its last 8 px — the
    // rail looked off-centre (2026-09-26).
    let x = if panel_w <= work.w {
        x.clamp(work.x, work.right() - panel_w)
    } else {
        work.x
    };

    Placement {
        rect: PhysRect { x, y, w: panel_w, h },
        side: used,
        overlay,
    }
}

/// Magnetic snap test while the panel is being dragged freely (§7.4).
///
/// Returns `Some(side)` when the panel vertically overlaps the candidate by at
/// least 50% of the panel height and is within `threshold` pixels of one of the
/// candidate's outer edges:
///
/// - `|panel.left - cand.right| <= threshold` -> `Some(Right)` (snap to the
///   candidate's right edge)
/// - `|panel.right - cand.left| <= threshold` -> `Some(Left)`
///
/// When both match, the closer one wins.
pub fn snap_side(panel: PhysRect, candidate: PhysRect, threshold: i32) -> Option<DockSide> {
    let overlap = panel.bottom().min(candidate.bottom()) - panel.y.max(candidate.y);
    if overlap * 2 < panel.h {
        return None;
    }
    let right_dist = (panel.x - candidate.right()).abs();
    let left_dist = (panel.right() - candidate.x).abs();
    let right_ok = right_dist <= threshold;
    let left_ok = left_dist <= threshold;
    if !right_ok && !left_ok {
        // Inner edges: a maximized (or screen-wide) window has no room outside, so its edges
        // coincide with the screen's. Dropping the panel with its edge against the window's own
        // right / left edge from the inside docks there too (the placement then overlays).
        let inner_right = (panel.right() - candidate.right()).abs() <= threshold && panel.x > candidate.x;
        let inner_left = (panel.x - candidate.x).abs() <= threshold && panel.right() < candidate.right();
        return match (inner_right, inner_left) {
            (true, _) => Some(DockSide::Right),
            (false, true) => Some(DockSide::Left),
            (false, false) => None,
        };
    }
    match (right_ok, left_ok) {
        (true, true) => {
            if right_dist <= left_dist {
                Some(DockSide::Right)
            } else {
                Some(DockSide::Left)
            }
        }
        (true, false) => Some(DockSide::Right),
        (false, true) => Some(DockSide::Left),
        (false, false) => None,
    }
}

/// True when the panel has been dragged more than `threshold` pixels away
/// (on any edge) from where docking would place it -> undock (§7.4).
pub fn dragged_away(actual: PhysRect, expected: PhysRect, threshold: i32) -> bool {
    (actual.x - expected.x).abs() > threshold
        || (actual.y - expected.y).abs() > threshold
        || (actual.right() - expected.right()).abs() > threshold
        || (actual.bottom() - expected.bottom()).abs() > threshold
}

/// Fit `t` into the part of `work` beside a docked panel taking `room` pixels on `side`: moved,
/// and narrowed only if it must, so the panel never covers it.
pub fn fit_beside(t: PhysRect, work: PhysRect, room: i32, side: DockSide) -> PhysRect {
    let w = t.w.min(work.w - room).max(1);
    let (lo, hi) = match side {
        DockSide::Right => (work.x, work.right() - room - w),
        DockSide::Left => (work.x + room, work.right() - w),
    };
    let h = t.h.min(work.h).max(1);
    PhysRect {
        x: t.x.clamp(lo, hi.max(lo)),
        y: t.y.clamp(work.y, (work.bottom() - h).max(work.y)),
        w,
        h,
    }
}

/// Where a window the user "restores" goes after it was maximized beside a docked panel.
///
/// `normal` is the window's own restore rectangle from before the maximize. It is fitted beside
/// the panel; when it is unknown, or would fill the space beside the panel anyway (the restore
/// would then look like nothing happened), a window three quarters that size, centred, is used.
pub fn restored_beside(normal: Option<PhysRect>, work: PhysRect, room: i32, side: DockSide) -> PhysRect {
    const TOL: i32 = 16;
    let avail = PhysRect {
        x: match side {
            DockSide::Right => work.x,
            DockSide::Left => work.x + room,
        },
        y: work.y,
        w: (work.w - room).max(1),
        h: work.h.max(1),
    };
    let fills = |r: &PhysRect| r.w >= avail.w - TOL && r.h >= avail.h - TOL;
    if let Some(fitted) = normal
        .filter(|n| n.w > 0 && n.h > 0)
        .map(|n| fit_beside(n, work, room, side))
        .filter(|f| !fills(f))
    {
        return fitted;
    }
    let (w, h) = ((avail.w * 3 / 4).max(1), (avail.h * 3 / 4).max(1));
    PhysRect {
        x: avail.x + (avail.w - w) / 2,
        y: avail.y + (avail.h - h) / 2,
        w,
        h,
    }
}

/// Nearest-rank percentile over an ascending-sorted slice; empty -> 0.
pub fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let p = p.clamp(0.0, 100.0);
    let n = sorted.len();
    let rank = (p / 100.0 * n as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(n - 1);
    sorted[idx]
}

/// Where a floating panel at `rect` must go so the user can see and reach it: at least `min`
/// big (but never bigger than `work`), and inside `work`, the work area of its monitor. A panel
/// with less than `reach` pixels of its top edge on screen (where the title bar is) is centred.
/// Unchanged when it is already fine.
///
/// A silent upgrade once relaunched the panel as a 16×16 window that looked like a tray icon
/// only (2026-10-18): a window the user cannot see or grab is put back like this.
pub fn on_screen(rect: PhysRect, min: (i32, i32), work: PhysRect, reach: i32) -> PhysRect {
    let w = rect.w.max(min.0).min(work.w).max(1);
    let h = rect.h.max(min.1).min(work.h).max(1);
    let visible_top = (rect.x + w).min(work.right()) - rect.x.max(work.x);
    let top_inside = rect.y >= work.y - reach && rect.y < work.bottom() - reach;
    if visible_top < reach || !top_inside {
        return PhysRect {
            x: work.x + (work.w - w) / 2,
            y: work.y + (work.h - h) / 2,
            w,
            h,
        };
    }
    PhysRect {
        x: rect.x.clamp(work.x, work.right() - w),
        y: rect.y.clamp(work.y, work.bottom() - h),
        w,
        h,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_panel_inside_a_maximized_window_stays_on_screen() {
        // Maximized on a 1920x1040 work area: the frame runs from -8 to 1928.
        let work = PhysRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let target = PhysRect {
            x: -8,
            y: -8,
            w: 1936,
            h: 1056,
        };
        let p = placement(target, work, 414, Some(DockSide::Right), 0);
        assert!(p.overlay);
        assert_eq!(
            p.rect.x + p.rect.w,
            1920,
            "right edge on the screen edge, not 8 px past it"
        );
        let p = placement(target, work, 414, Some(DockSide::Left), 0);
        assert_eq!(p.rect.x, 0);
    }

    use super::*;

    fn r(l: i32, t: i32, w: i32, h: i32) -> PhysRect {
        PhysRect { x: l, y: t, w, h }
    }

    #[test]
    fn scale_rounds_to_nearest() {
        assert_eq!(scale(24, 1.0), 24);
        assert_eq!(scale(24, 1.5), 36);
        assert_eq!(scale(1, 1.0), 1);
        assert_eq!(scale(1, 1.25), 1); // 1.25/96*96 -> rounds down
        assert_eq!(scale(5, 1.25), 6); // 6.25 -> 6
        assert_eq!(scale(4, 1.25), 5); // 5 exactly
        assert_eq!(scale(0, 1.5), 0);
    }

    #[test]
    fn scale_handles_negative_values_and_bad_factor() {
        assert_eq!(scale(-24, 1.0), -24);
        assert_eq!(scale(-24, 1.5), -36);
        // A bogus factor of 0.0 keeps the result at zero.
        assert_eq!(scale(24, 0.0), 0);
        assert_eq!(scale(24, f64::NAN), 0);
    }

    #[test]
    fn rect_right_bottom() {
        let x = r(10, 20, 100, 200);
        assert_eq!(x.right(), 110);
        assert_eq!(x.bottom(), 220);
    }

    #[test]
    fn placement_right_side() {
        let work = r(0, 0, 1920, 1080);
        let target = r(100, 100, 800, 700);
        let p = placement(target, work, 300, Some(DockSide::Right), 0);
        assert_eq!(p.side, DockSide::Right);
        assert_eq!(p.rect, r(900, 100, 300, 700));
        assert!(!p.overlay);
    }

    #[test]
    fn placement_left_side_with_gap() {
        let work = r(0, 0, 1920, 1080);
        let target = r(500, 100, 800, 700);
        let p = placement(target, work, 300, Some(DockSide::Left), 8);
        assert_eq!(p.side, DockSide::Left);
        assert_eq!(p.rect, r(192, 100, 300, 700));
        assert!(!p.overlay);
    }

    #[test]
    fn placement_flips_to_other_side_when_no_room() {
        // Target hugs the right edge: no room on the right, must flip left.
        let work = r(0, 0, 1920, 1080);
        let target = r(1620, 100, 300, 700);
        let p = placement(target, work, 300, Some(DockSide::Right), 0);
        assert_eq!(p.side, DockSide::Left);
        assert_eq!(p.rect, r(1320, 100, 300, 700));
        assert!(!p.overlay);
    }

    #[test]
    fn placement_inside_when_neither_side_fits() {
        // Work area barely larger than the target: cover the target's right edge.
        let work = r(0, 0, 1000, 1080);
        let target = r(0, 100, 1000, 700);
        let p = placement(target, work, 300, Some(DockSide::Right), 0);
        assert_eq!(p.side, DockSide::Right);
        assert_eq!(p.rect, r(700, 100, 300, 700));
        assert!(p.overlay);
    }

    #[test]
    fn placement_auto_picks_side_with_more_space() {
        let work = r(0, 0, 1920, 1080);
        // Target hugs the right edge: 600px free on the left vs 0 on the right.
        let target = r(600, 0, 1320, 500);
        let p = placement(target, work, 200, None, 0);
        assert_eq!(p.side, DockSide::Left);
        assert_eq!(p.rect, r(400, 0, 200, 500));
        // Target hugs the left edge: 1420px free on the right vs 0 on the left.
        let target2 = r(0, 0, 500, 500);
        let p2 = placement(target2, work, 200, None, 0);
        assert_eq!(p2.side, DockSide::Right);
        assert_eq!(p2.rect, r(500, 0, 200, 500));
        // Perfectly centered -> tie, which deterministically prefers Right.
        let target3 = r(860, 0, 200, 500);
        let p3 = placement(target3, work, 200, None, 0);
        assert_eq!(p3.side, DockSide::Right);
    }

    #[test]
    fn placement_clamps_height_to_work() {
        let work = r(0, 0, 1920, 1000);
        let target = r(100, 50, 800, 1950); // taller than the work area
        let p = placement(target, work, 300, Some(DockSide::Right), 0);
        assert_eq!(p.side, DockSide::Right);
        assert_eq!(p.rect.h, 1000);
        assert_eq!(p.rect.y, 0);
        assert_eq!(p.rect.bottom(), 1000);
    }

    #[test]
    fn placement_clamps_y_into_work() {
        // Work area offset (secondary monitor to the right of the primary).
        let work = r(1920, 0, 1920, 1080);
        let target = r(2000, -50, 800, 2050);
        let p = placement(target, work, 300, Some(DockSide::Right), 0);
        assert_eq!(p.rect.y, 0);
        assert_eq!(p.rect.bottom(), 1080);
    }

    #[test]
    fn snap_right_when_close() {
        let cand = r(0, 0, 800, 600);
        let panel = r(810, 100, 300, 600); // 10px from cand.right, big overlap
        assert_eq!(snap_side(panel, cand, 24), Some(DockSide::Right));
    }

    #[test]
    fn snap_left_when_close() {
        let cand = r(500, 0, 800, 600);
        // Panel sits to the *left* of the candidate: its right edge is 10px
        // short of cand.left, so it snaps to the candidate's left side.
        let panel = r(190, 50, 300, 600);
        assert_eq!(snap_side(panel, cand, 24), Some(DockSide::Left));
    }

    #[test]
    fn no_snap_beyond_threshold() {
        let cand = r(0, 0, 800, 600);
        let panel = r(850, 100, 300, 600); // 50px away
        assert_eq!(snap_side(panel, cand, 24), None);
    }

    #[test]
    fn no_snap_without_vertical_overlap() {
        let cand = r(0, 0, 800, 200);
        let panel = r(810, 400, 300, 500); // close horizontally, no vertical overlap
        assert_eq!(snap_side(panel, cand, 24), None);
    }

    #[test]
    fn snap_requires_half_overlap() {
        let cand = r(0, 0, 800, 600);
        // Panel height 400, overlap = 600-200 = 400 >= 50% -> snaps.
        let panel = r(805, 200, 300, 400);
        assert_eq!(snap_side(panel, cand, 24), Some(DockSide::Right));
        // Overlap = exactly 50% of panel height -> still snaps.
        let panel_edge = r(805, 400, 300, 400);
        assert_eq!(snap_side(panel_edge, cand, 24), Some(DockSide::Right));
        // Same panel shifted 1px down: overlap 199 < 50% of 400 -> no snap.
        let panel2 = r(805, 401, 300, 400);
        assert_eq!(snap_side(panel2, cand, 24), None);
        // A panel taller than twice the candidate can never overlap enough:
        // height 1300, overlap = 600 < 650 -> no snap.
        let tall = r(805, 0, 500, 1300);
        assert_eq!(snap_side(tall, cand, 24), None);
    }

    #[test]
    fn snap_picks_closer_side_when_both_match() {
        let cand = r(500, 0, 400, 600);
        // Panel width 300: its left edge is 20px past cand.right (Right match),
        // its right edge is 25px short of cand.left (Left match) -> Right wins.
        let panel = r(920, 100, 300, 600);
        assert_eq!(snap_side(panel, cand, 30), Some(DockSide::Right));
        // Mirror it: now the Left match (20px) is closer than the Right (25px).
        let mirrored = r(180, 100, 300, 600);
        assert_eq!(snap_side(mirrored, cand, 30), Some(DockSide::Left));
    }

    #[test]
    fn dragged_away_detects_offsets() {
        let expected = r(900, 100, 300, 700);
        assert!(!dragged_away(expected, expected, 48));
        assert!(!dragged_away(r(940, 100, 300, 700), expected, 48)); // 40 <= 48 -> not away
        assert!(dragged_away(r(960, 100, 300, 700), expected, 48)); // 60 > 48
        assert!(dragged_away(r(900, 200, 300, 700), expected, 48)); // moved down
    }

    #[test]
    fn percentile_nearest_rank() {
        let empty: [u64; 0] = [];
        assert_eq!(percentile(&empty, 50.0), 0);
        let one = [100u64];
        assert_eq!(percentile(&one, 0.0), 100);
        assert_eq!(percentile(&one, 95.0), 100);
        let data = [1u64, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        assert_eq!(percentile(&data, 50.0), 5);
        assert_eq!(percentile(&data, 95.0), 10);
        assert_eq!(percentile(&data, 100.0), 10);
    }

    #[test]
    fn a_restored_window_goes_back_to_its_own_size_beside_the_panel() {
        let work = PhysRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        // Its own size fits: kept as it was.
        let normal = PhysRect {
            x: 200,
            y: 100,
            w: 1000,
            h: 700,
        };
        assert_eq!(restored_beside(Some(normal), work, 360, DockSide::Right), normal);
        // Reaching under the panel: moved left, not narrowed.
        let wide = PhysRect {
            x: 900,
            y: 100,
            w: 1000,
            h: 700,
        };
        assert_eq!(
            restored_beside(Some(wide), work, 360, DockSide::Right),
            PhysRect {
                x: 560,
                y: 100,
                w: 1000,
                h: 700
            }
        );
        // Panel on the left: kept clear of it.
        assert_eq!(
            restored_beside(Some(normal), work, 360, DockSide::Left),
            PhysRect {
                x: 360,
                y: 100,
                w: 1000,
                h: 700
            }
        );
    }

    #[test]
    fn a_restore_that_would_change_nothing_shrinks_the_window() {
        let work = PhysRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let full = PhysRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let expect = PhysRect {
            x: 195,
            y: 130,
            w: 1170,
            h: 780,
        };
        assert_eq!(restored_beside(Some(full), work, 360, DockSide::Right), expect);
        assert_eq!(restored_beside(None, work, 360, DockSide::Right), expect);
        let left = restored_beside(None, work, 360, DockSide::Left);
        assert_eq!(left.x, 360 + 195);
    }

    #[test]
    fn a_panel_too_small_or_off_screen_is_put_back_where_it_can_be_seen() {
        let work = PhysRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let r = |x, y, w, h| PhysRect { x, y, w, h };
        let fine = r(1500, 100, 400, 720);
        assert_eq!(on_screen(fine, (400, 540), work, 48), fine, "left alone");
        // The 16×16 window after the silent upgrade: back to the minimum size, where it was.
        assert_eq!(
            on_screen(r(300, 200, 16, 16), (400, 540), work, 48),
            r(300, 200, 400, 540)
        );
        // Grown past the right edge: pulled in.
        assert_eq!(
            on_screen(r(1800, 100, 400, 720), (400, 540), work, 48),
            r(1520, 100, 400, 720)
        );
        // On a monitor that is gone, or minimized to -32000: centred.
        assert_eq!(
            on_screen(r(-32000, -32000, 160, 28), (400, 540), work, 48),
            r(760, 250, 400, 540)
        );
        assert_eq!(
            on_screen(r(2500, 100, 400, 720), (400, 540), work, 48),
            r(760, 160, 400, 720)
        );
        // Title bar above the screen: centred.
        assert_eq!(
            on_screen(r(500, -700, 400, 720), (400, 540), work, 48),
            r(760, 160, 400, 720)
        );
        // Taller than the screen: as tall as it is.
        assert_eq!(
            on_screen(r(100, 0, 400, 1400), (400, 540), work, 48),
            r(100, 0, 400, 1040)
        );
    }
}
