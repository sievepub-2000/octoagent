//! Pure geometry helpers for the docking engine.
//!
//! No `unsafe`, no Win32 calls: everything here is plain integer math over
//! physical-pixel rectangles, so it is fully unit-testable on any platform.

use crate::{Rect, Side};

/// Convert device-independent pixels (96 dpi reference) to physical pixels
/// for the given dpi, rounding to nearest.
pub fn scale(dip: i32, dpi: u32) -> i32 {
    let dpi = dpi.max(1) as i64;
    let v = dip as i64 * dpi;
    // Round half away from zero so that magnitudes never shrink below intent.
    let q = if v >= 0 {
        (v + 48) / 96
    } else {
        -((-v + 48) / 96)
    };
    q as i32
}

/// Compute the panel rectangle when docked to `target` on the requested side.
///
/// Rules (all values in physical pixels):
///
/// - `Side::Right` -> `x = target.right + gap`
/// - `Side::Left`  -> `x = target.left - panel_w - gap`
/// - `y = target.top`, `h = target.height()`
///
/// If the chosen side does not fit inside `work`, the other side is tried;
/// if neither fits, the panel is placed *inside* the target, flush with the
/// chosen edge. The actually used side is returned.
/// With `side == None` the side with more free space inside `work` wins
/// (ties go to `Side::Right`).
/// The height never exceeds the work-area height and `y` is clamped into `work`.
pub fn placement(target: Rect, panel_w: i32, side: Option<Side>, work: Rect, gap: i32) -> (Rect, Side) {
    let side = side.unwrap_or_else(|| {
        let left_space = target.left - work.left;
        let right_space = work.right - target.right;
        if right_space >= left_space { Side::Right } else { Side::Left }
    });

    let other = match side { Side::Left => Side::Right, Side::Right => Side::Left };
    let fits = |s: Side| match s {
        Side::Right => target.right + gap + panel_w <= work.right,
        Side::Left => target.left - gap - panel_w >= work.left,
    };

    let used = if fits(side) {
        side
    } else if fits(other) {
        other
    } else {
        // Neither side fits: hug the target edge from the inside.
        side
    };

    let x = match used {
        Side::Right => {
            let x = target.right + gap;
            if fits(used) { x } else { (target.right - panel_w).max(target.left) }
        }
        Side::Left => {
            let x = target.left - panel_w - gap;
            if fits(used) { x } else { target.left.min(target.right - panel_w) }
        }
    };

    let mut y = target.top;
    let mut h = target.height();
    let work_h = work.height();
    if h > work_h {
        h = work_h;
    }
    if y + h > work.bottom {
        y = work.bottom - h;
    }
    if y < work.top {
        y = work.top;
    }

    (Rect { left: x, top: y, right: x + panel_w, bottom: y + h }, used)
}

/// Magnetic snap test while the panel is being dragged freely.
///
/// Returns `Some(Side)` when the panel vertically overlaps the candidate by at
/// least 50% of the panel height and is within `threshold` pixels of one of
/// the candidate's outer edges:
///
/// - `|panel.left - cand.right| <= threshold` -> `Some(Side::Right)` (the panel
///   snaps to the candidate's right edge)
/// - `|panel.right - cand.left| <= threshold` -> `Some(Side::Left)`
///
/// When both match, the closer one wins.
pub fn snap_side(panel: Rect, cand: Rect, threshold: i32) -> Option<Side> {
    let overlap = panel.bottom.min(cand.bottom) - panel.top.max(cand.top);
    if overlap * 2 < panel.height() {
        return None;
    }
    let right_dist = (panel.left - cand.right).abs();
    let left_dist = (panel.right - cand.left).abs();
    let right_ok = right_dist <= threshold;
    let left_ok = left_dist <= threshold;
    match (right_ok, left_ok) {
        (true, true) => {
            if right_dist <= left_dist { Some(Side::Right) } else { Some(Side::Left) }
        }
        (true, false) => Some(Side::Right),
        (false, true) => Some(Side::Left),
        (false, false) => None,
    }
}

/// True when the panel has been dragged more than `threshold` pixels away
/// (on any edge) from where docking would place it -> undock.
pub fn dragged_away(actual: Rect, expected: Rect, threshold: i32) -> bool {
    (actual.left - expected.left).abs() > threshold
        || (actual.top - expected.top).abs() > threshold
        || (actual.right - expected.right).abs() > threshold
        || (actual.bottom - expected.bottom).abs() > threshold
}

/// Nearest-rank percentile over an ascending-sorted slice; empty -> 0.
pub fn percentile(sorted_us: &[u64], p: f64) -> u64 {
    if sorted_us.is_empty() {
        return 0;
    }
    let p = p.clamp(0.0, 100.0);
    let n = sorted_us.len();
    let rank = (p / 100.0 * n as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(n - 1);
    sorted_us[idx]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(l: i32, t: i32, rgt: i32, b: i32) -> Rect {
        Rect { left: l, top: t, right: rgt, bottom: b }
    }

    #[test]
    fn scale_rounds_to_nearest() {
        assert_eq!(scale(24, 96), 24);
        assert_eq!(scale(24, 144), 36);
        assert_eq!(scale(1, 96), 1); // (96+48)/96 = 1
        assert_eq!(scale(1, 120), 1); // 120/96 = 1.25 -> 1
        assert_eq!(scale(5, 120), 6); // 600/96 = 6.25 -> 6
        assert_eq!(scale(4, 120), 5); // 480/96 = 5 exactly
        assert_eq!(scale(0, 144), 0);
    }

    #[test]
    fn scale_handles_negative_values_and_bad_dpi() {
        assert_eq!(scale(-24, 96), -24);
        assert_eq!(scale(-24, 144), -36);
        // A bogus dpi of 0 is guarded to 1, so the result stays tiny but sane.
        assert_eq!(scale(24, 0), 0);
    }

    #[test]
    fn rect_width_height() {
        let x = r(10, 20, 110, 220);
        assert_eq!(x.width(), 100);
        assert_eq!(x.height(), 200);
    }

    #[test]
    fn placement_right_side() {
        let work = r(0, 0, 1920, 1080);
        let target = r(100, 100, 900, 800);
        let (rect, side) = placement(target, 300, Some(Side::Right), work, 0);
        assert_eq!(side, Side::Right);
        assert_eq!(rect, r(900, 100, 1200, 800));
    }

    #[test]
    fn placement_left_side_with_gap() {
        let work = r(0, 0, 1920, 1080);
        let target = r(500, 100, 1300, 800);
        let (rect, side) = placement(target, 300, Some(Side::Left), work, 8);
        assert_eq!(side, Side::Left);
        assert_eq!(rect, r(192, 100, 492, 800));
    }

    #[test]
    fn placement_flips_to_other_side_when_no_room() {
        // Target hugs the right edge: no room on the right, must flip left.
        let work = r(0, 0, 1920, 1080);
        let target = r(1620, 100, 1920, 800);
        let (rect, side) = placement(target, 300, Some(Side::Right), work, 0);
        assert_eq!(side, Side::Left);
        assert_eq!(rect, r(1320, 100, 1620, 800));
    }

    #[test]
    fn placement_inside_when_neither_side_fits() {
        // Work area barely larger than the target: cover the target's right edge.
        let work = r(0, 0, 1000, 1080);
        let target = r(0, 100, 1000, 800);
        let (rect, side) = placement(target, 300, Some(Side::Right), work, 0);
        assert_eq!(side, Side::Right);
        assert_eq!(rect, r(700, 100, 1000, 800));
    }

    #[test]
    fn placement_auto_picks_side_with_more_space() {
        let work = r(0, 0, 1920, 1080);
        // Target hugs the right edge: 600px free on the left vs 0 on the right.
        let target = r(600, 0, 1920, 500);
        let (rect, side) = placement(target, 200, None, work, 0);
        assert_eq!(side, Side::Left);
        assert_eq!(rect, r(400, 0, 600, 500));
        // Target hugs the left edge: 1420px free on the right vs 0 on the left.
        let target2 = r(0, 0, 500, 500);
        let (rect2, side2) = placement(target2, 200, None, work, 0);
        assert_eq!(side2, Side::Right);
        assert_eq!(rect2, r(500, 0, 700, 500));
        // Perfectly centered -> tie, which deterministically prefers Right.
        let target3 = r(860, 0, 1060, 500);
        let (_, side3) = placement(target3, 200, None, work, 0);
        assert_eq!(side3, Side::Right);
    }

    #[test]
    fn placement_clamps_height_to_work() {
        let work = r(0, 0, 1920, 1000);
        let target = r(100, 50, 900, 2000); // taller than the work area
        let (rect, side) = placement(target, 300, Some(Side::Right), work, 0);
        assert_eq!(side, Side::Right);
        assert_eq!(rect.height(), 1000);
        assert_eq!(rect.top, 0);
        assert_eq!(rect.bottom, 1000);
    }

    #[test]
    fn placement_clamps_y_into_work() {
        // Work area offset (secondary monitor to the right of the primary).
        let work = r(1920, 0, 3840, 1080);
        let target = r(2000, -50, 2800, 2000);
        let (rect, _) = placement(target, 300, Some(Side::Right), work, 0);
        assert_eq!(rect.top, 0);
        assert_eq!(rect.bottom, 1080);
    }

    #[test]
    fn snap_right_when_close() {
        let cand = r(0, 0, 800, 600);
        let panel = r(810, 100, 1110, 700); // 10px from cand.right, big overlap
        assert_eq!(snap_side(panel, cand, 24), Some(Side::Right));
    }

    #[test]
    fn snap_left_when_close() {
        let cand = r(500, 0, 1300, 600);
        // Panel sits to the *left* of the candidate: its right edge is 10px
        // short of cand.left, so it snaps to the candidate's left side.
        let panel = r(190, 50, 490, 650);
        assert_eq!(snap_side(panel, cand, 24), Some(Side::Left));
    }

    #[test]
    fn no_snap_beyond_threshold() {
        let cand = r(0, 0, 800, 600);
        let panel = r(850, 100, 1150, 700); // 50px away
        assert_eq!(snap_side(panel, cand, 24), None);
    }

    #[test]
    fn no_snap_without_vertical_overlap() {
        let cand = r(0, 0, 800, 200);
        let panel = r(810, 400, 1110, 900); // close horizontally, no vertical overlap
        assert_eq!(snap_side(panel, cand, 24), None);
    }

    #[test]
    fn snap_requires_half_overlap() {
        let cand = r(0, 0, 800, 600);
        // Panel height 400, overlap = 600-200 = 400 >= 50% -> snaps.
        let panel = r(805, 200, 1105, 600);
        assert_eq!(snap_side(panel, cand, 24), Some(Side::Right));
        // Panel height 400, overlap = 600-400 = 200 = exactly 50% -> still snaps.
        let panel_edge = r(805, 400, 1105, 800);
        assert_eq!(snap_side(panel_edge, cand, 24), Some(Side::Right));
        // Same panel shifted 1px down: overlap 199 < 50% of 400 -> no snap.
        let panel2 = r(805, 401, 1105, 801);
        assert_eq!(snap_side(panel2, cand, 24), None);
        // A panel taller than twice the candidate can never overlap enough:
        // height 1300, overlap = 600 < 650 -> no snap.
        let tall = r(805, 0, 1305, 1300);
        assert_eq!(snap_side(tall, cand, 24), None);
    }

    #[test]
    fn snap_picks_closer_side_when_both_match() {
        let cand = r(500, 0, 900, 600);
        // Panel width 300: its left edge is 20px past cand.right (Right match),
        // its right edge is 25px short of cand.left (Left match) -> Right wins.
        let panel = r(920, 100, 1220, 700);
        assert_eq!(snap_side(panel, cand, 30), Some(Side::Right));
        // Mirror it: now the Left match (20px) is closer than the Right (25px).
        let mirrored = r(180, 100, 480, 700);
        assert_eq!(snap_side(mirrored, cand, 30), Some(Side::Left));
    }

    #[test]
    fn dragged_away_detects_offsets() {
        let expected = r(900, 100, 1200, 800);
        assert!(!dragged_away(expected, expected, 48));
        assert!(!dragged_away(r(940, 100, 1240, 800), expected, 48)); // 40 <= 48 -> not away
        assert!(dragged_away(r(960, 100, 1260, 800), expected, 48)); // 60 > 48
        assert!(dragged_away(r(900, 200, 1200, 900), expected, 48)); // moved down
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
}
