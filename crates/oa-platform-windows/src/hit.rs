//! Which part of the frameless panel a point is on: the answer `frame.rs` gives Windows for
//! `WM_NCHITTEST`. Free of Win32 so it is tested on every platform.

/// Which edges of the panel start a resize.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResizeEdges {
    /// Floating: every edge and corner.
    #[default]
    All,
    /// Docked: only the edge facing the document (`left` when the document is to the panel's
    /// left), and only its outermost half band, so the collapse grip drawn there still takes
    /// clicks. The height follows the document, so top and bottom never resize.
    Inner { left: bool },
    /// Collapsed (the window is all grip) or maximized: nothing resizes.
    None,
}

/// Where a point is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Client,
    /// The title bar's draggable strip.
    Caption,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// A rectangle as `(left, top, right, bottom)`, right and bottom exclusive.
pub type Edges4 = (i32, i32, i32, i32);

/// The hit for screen point `pt` on a window at `window` (screen pixels). `border` is the resize
/// band's width, `band` the caption strip in client pixels (relative to the window's top-left).
#[must_use]
pub fn hit_test(
    window: Edges4,
    pt: (i32, i32),
    border: i32,
    edges: ResizeEdges,
    band: Option<Edges4>,
) -> Hit {
    let (l, t, r, b) = window;
    let (x, y) = pt;
    let (left, right, top, bottom) = match edges {
        ResizeEdges::All => (x < l + border, x >= r - border, y < t + border, y >= b - border),
        ResizeEdges::Inner { left: true } => (x < l + (border / 2).max(1), false, false, false),
        ResizeEdges::Inner { left: false } => (false, x >= r - (border / 2).max(1), false, false),
        ResizeEdges::None => (false, false, false, false),
    };
    match (top, bottom, left, right) {
        (true, _, true, _) => Hit::TopLeft,
        (true, _, _, true) => Hit::TopRight,
        (_, true, true, _) => Hit::BottomLeft,
        (_, true, _, true) => Hit::BottomRight,
        (true, ..) => Hit::Top,
        (_, true, ..) => Hit::Bottom,
        (_, _, true, _) => Hit::Left,
        (_, _, _, true) => Hit::Right,
        _ if band.is_some_and(|(bl, bt, br, bb)| {
            let (cx, cy) = (x - l, y - t);
            cx >= bl && cx < br && cy >= bt && cy < bb
        }) =>
        {
            Hit::Caption
        }
        _ => Hit::Client,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: Edges4 = (100, 50, 500, 650);
    const BAND: Option<Edges4> = Some((40, 0, 300, 40));

    fn at(x: i32, y: i32, edges: ResizeEdges) -> Hit {
        hit_test(WIN, (x, y), 8, edges, BAND)
    }

    #[test]
    fn a_floating_panel_resizes_on_every_edge_and_corner() {
        let all = ResizeEdges::All;
        assert_eq!(at(100, 50, all), Hit::TopLeft);
        assert_eq!(at(499, 50, all), Hit::TopRight);
        assert_eq!(at(100, 649, all), Hit::BottomLeft);
        assert_eq!(at(499, 649, all), Hit::BottomRight);
        assert_eq!(at(107, 300, all), Hit::Left, "8 px band");
        assert_eq!(at(108, 300, all), Hit::Client);
        assert_eq!(at(492, 300, all), Hit::Right);
        assert_eq!(at(300, 57, all), Hit::Top);
        assert_eq!(at(300, 642, all), Hit::Bottom);
        // Inside: the title strip drags, the rest is content.
        assert_eq!(at(200, 70, all), Hit::Caption);
        assert_eq!(at(450, 70, all), Hit::Client, "the window buttons stay clickable");
        assert_eq!(at(300, 300, all), Hit::Client);
    }

    #[test]
    fn a_docked_panel_resizes_only_on_the_edge_facing_the_document() {
        // Document on the left.
        let inner = ResizeEdges::Inner { left: true };
        assert_eq!(at(100, 300, inner), Hit::Left);
        assert_eq!(at(103, 300, inner), Hit::Left);
        assert_eq!(
            at(104, 300, inner),
            Hit::Client,
            "the rest of the grip folds the panel"
        );
        assert_eq!(at(499, 300, inner), Hit::Client, "outer edge");
        assert_eq!(
            at(300, 50, inner),
            Hit::Caption,
            "top edge: the height follows the document"
        );
        assert_eq!(at(300, 649, inner), Hit::Client);
        assert_eq!(at(100, 50, inner), Hit::Left, "no corner");
        // Document on the right.
        let inner = ResizeEdges::Inner { left: false };
        assert_eq!(at(499, 300, inner), Hit::Right);
        assert_eq!(at(100, 300, inner), Hit::Client);
    }

    #[test]
    fn collapsed_or_maximized_nothing_resizes() {
        for (x, y) in [(100, 50), (100, 300), (499, 649), (300, 649)] {
            assert!(
                matches!(at(x, y, ResizeEdges::None), Hit::Client | Hit::Caption),
                "({x},{y})"
            );
        }
        assert_eq!(
            at(200, 70, ResizeEdges::None),
            Hit::Caption,
            "still moves by its title bar"
        );
    }
}
