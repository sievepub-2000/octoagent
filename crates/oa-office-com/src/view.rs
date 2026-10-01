//! Keep the line the agent is editing in the vertical middle of the visible Office window.
//!
//! The user watches the agent write in the real window (decision 2026-09-25 #8); a line written
//! below the visible area is invisible to them. After every edit of a visible (foreground) Word
//! document the end of the edited range is scrolled to the middle of the document pane.
//!
//! Word has no "scroll this range to the middle" call. `Window.GetPoint` reports where a range is
//! on screen (pixels, through by-reference out-parameters), the pane's screen rectangle comes from
//! its `_WwG` child window, and `Pane.SmallScroll` moves the view by lines; one probe line
//! measures how many pixels a line is at the current zoom, then at most three corrections follow.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetClassNameW, GetWindowRect};
use windows_core::BOOL;

use crate::dispatch::{Arg, Dispatch};
use crate::session::Session;

/// Word's document pane window class.
const PANE_CLASS: &str = "_WwG";

/// Scroll a visible Word document so the end of `range` sits in the middle of its pane.
/// Best effort: any failure leaves the view as it is (the edit itself already succeeded).
pub(crate) fn center_word(s: &Session, range: &Dispatch) {
    // Hidden (background) documents have nobody watching.
    if !s.application.boolean("Visible").unwrap_or(false) {
        return;
    }
    // The caret follows the agent: it goes to the end of what was just edited, so the user sees
    // where the agent is working and the window and the insertion point move together (user
    // request 2026-10-01; before, only the view scrolled and the caret stayed behind).
    if let Ok(end) = range.call("Duplicate", &[]).and_then(|d| d.object("Duplicate")) {
        let _ = end.call("Collapse", &[Arg::I32(0)]); // wdCollapseEnd
        let _ = end.call("Select", &[]);
    }
    scroll_to_middle(s, range);
    refresh_word(s);
}

/// Repaint Word's document canvas. While Word is not the active window (the user is in the
/// panel, or in another program), text inserted and scrolled through COM is not always redrawn:
/// on 2026-09-26 the pane showed half-blank, stale pages for minutes during a long paper.
pub(crate) fn refresh_word(s: &Session) {
    let _ = s.application.call("ScreenRefresh", &[]);
}

fn scroll_to_middle(s: &Session, range: &Dispatch) {
    let Some(hwnd) = crate::word::window_hwnd(&s.window) else {
        return;
    };
    let Some(pane_rect) = pane_rect(hwnd) else { return };
    let Ok(point) = range.call("Duplicate", &[]).and_then(|d| d.object("Duplicate")) else {
        return;
    };
    let _ = point.call("Collapse", &[Arg::I32(0)]); // wdCollapseEnd
    // First make sure it is on screen at all, then fine-tune to the middle.
    let _ = s
        .window
        .call("ScrollIntoView", &[Arg::Obj(&point), Arg::Bool(true)]);
    let Ok(pane) = s.window.obj("ActivePane") else {
        return;
    };
    let center = (pane_rect.top + pane_rect.bottom) / 2;
    let tolerance = ((pane_rect.bottom - pane_rect.top) / 8).max(12);

    let mut px_per_line: Option<i32> = None;
    for _ in 0..4 {
        let Some(y) = line_y(&s.window, &point) else {
            return;
        };
        let delta = y - center;
        if delta.abs() <= tolerance {
            return;
        }
        let step = match px_per_line {
            // Probe one line to learn the line height at the current zoom.
            None => 1,
            Some(p) if p > 0 => (delta.abs() / p).clamp(1, 200),
            Some(_) => return,
        };
        let dir = if delta > 0 { "Down" } else { "Up" };
        if pane.call("SmallScroll", &small_scroll_args(dir, step)).is_err() {
            return;
        }
        if px_per_line.is_none() {
            let Some(y2) = line_y(&s.window, &point) else {
                return;
            };
            px_per_line = Some((y - y2).abs().max(1));
        }
    }
}

/// Scroll a visible Excel window so the last row of `range` sits in the middle of the view —
/// only when the range is on the sheet being shown and outside the middle half already.
pub(crate) fn center_excel(s: &Session, range: &Dispatch) {
    if !s.application.boolean("Visible").unwrap_or(false) {
        return;
    }
    let (Ok(view), Ok(range_sheet)) = (s.window.obj("VisibleRange"), range.obj("Worksheet")) else {
        return;
    };
    let same_sheet = view
        .obj("Worksheet")
        .and_then(|v| v.string("Name"))
        .ok()
        .zip(range_sheet.string("Name").ok())
        .is_some_and(|(a, b)| a == b);
    if !same_sheet {
        return; // never switch the sheet the user is looking at
    }
    // The selection follows the agent to the cells it just wrote (same sheet only, see above).
    let _ = range.call("Select", &[]);
    let (Ok(first), Ok(rows)) = (range.int("Row"), range.obj("Rows").and_then(|r| r.int("Count"))) else {
        return;
    };
    let (Ok(view_top), Ok(view_rows)) = (view.int("Row"), view.obj("Rows").and_then(|r| r.int("Count")))
    else {
        return;
    };
    if let Some(scroll_row) = excel_scroll_row(first + rows - 1, view_top, view_rows) {
        let _ = s
            .window
            .put("ScrollRow", Arg::I32(i32::try_from(scroll_row).unwrap_or(1)));
    }
}

/// Show slide `index` (1-based) whole in a visible PowerPoint window: go to it and zoom to fit.
/// After a batch of edits the slide pane was left scrolled so only half the title showed
/// (2026-09-26).
pub(crate) fn center_ppt(s: &Session, index: i64) {
    if index < 1 || !s.application.boolean("Visible").unwrap_or(false) {
        return;
    }
    let Ok(view) = s.window.obj("View") else { return };
    let _ = view.call("GotoSlide", &[Arg::I32(i32::try_from(index).unwrap_or(1))]);
    // In Normal view "zoom to fit" applies to the active pane: make it the slide pane (2) first.
    if let Ok(pane) = s
        .window
        .call("Panes", &[Arg::I32(2)])
        .and_then(|o| o.object("Panes"))
    {
        let _ = pane.call("Activate", &[]);
    }
    let _ = view.put("ZoomToFit", Arg::I32(-1)); // msoTrue
}

/// New `Window.ScrollRow` putting `row` mid-view, or `None` when it is already in the middle half.
fn excel_scroll_row(row: i64, view_top: i64, view_rows: i64) -> Option<i64> {
    let quarter = (view_rows / 4).max(1);
    let inside = row >= view_top + quarter && row <= view_top + view_rows - quarter;
    (!inside).then(|| (row - view_rows / 2).max(1))
}

/// `Pane.SmallScroll(Down, Up, ToRight, ToLeft)`: only one of Down / Up is passed.
fn small_scroll_args(dir: &str, lines: i32) -> Vec<Arg<'static>> {
    if dir == "Down" {
        vec![Arg::I32(lines)]
    } else {
        vec![Arg::Missing, Arg::I32(lines)]
    }
}

/// Screen y (pixels) of the top of a collapsed range, via `Window.GetPoint`.
fn line_y(window: &Dispatch, point: &Dispatch) -> Option<i32> {
    let (left, top, width, height) = (Cell::new(0), Cell::new(0), Cell::new(0), Cell::new(0));
    window
        .call(
            "GetPoint",
            &[
                Arg::OutI32(&left),
                Arg::OutI32(&top),
                Arg::OutI32(&width),
                Arg::OutI32(&height),
                Arg::Obj(point),
            ],
        )
        .ok()?;
    // A range scrolled out of view reports 0 x 0 at the origin.
    (height.get() > 0 || top.get() > 0).then(|| top.get() + height.get() / 2)
}

struct Find {
    found: Option<HWND>,
}

unsafe extern "system" fn find_pane(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the `Find` living on `pane_rect`'s stack during EnumChildWindows.
    let find = unsafe { &mut *(lparam.0 as *mut Find) };
    let mut buf = [0u16; 32];
    // SAFETY: `buf` is a valid writable buffer.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n > 0 && String::from_utf16_lossy(&buf[..n as usize]) == PANE_CLASS {
        find.found = Some(hwnd);
        return BOOL(0);
    }
    BOOL(1)
}

/// Screen rectangle of the document pane of the Word window `top`.
fn pane_rect(top: i64) -> Option<RECT> {
    let top = HWND(top as *mut core::ffi::c_void);
    let mut find = Find { found: None };
    // SAFETY: the callback only uses `find` during this call; stopping early is not an error here.
    let _ = unsafe {
        EnumChildWindows(
            Some(top),
            Some(find_pane),
            LPARAM(&mut find as *mut Find as isize),
        )
    };
    let pane = find.found?;
    let mut r = RECT::default();
    // SAFETY: reads the rectangle of a live child window into our local.
    unsafe { GetWindowRect(pane, &raw mut r) }.ok()?;
    (r.bottom > r.top).then_some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excel_rows_already_mid_view_stay_put() {
        assert_eq!(
            excel_scroll_row(20, 1, 40),
            None,
            "row 20 of rows 1..40 is in the middle half"
        );
        assert_eq!(
            excel_scroll_row(60, 1, 40),
            Some(40),
            "below the view: brought to the middle"
        );
        assert_eq!(
            excel_scroll_row(3, 50, 40),
            Some(1),
            "above: never scrolls past row 1"
        );
    }

    #[test]
    fn small_scroll_passes_only_the_direction_asked_for() {
        assert!(matches!(small_scroll_args("Down", 3).as_slice(), [Arg::I32(3)]));
        assert!(matches!(
            small_scroll_args("Up", 2).as_slice(),
            [Arg::Missing, Arg::I32(2)]
        ));
    }
}
