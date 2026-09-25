//! Pure helpers for the Visio edit operations.
//!
//! Visio's object model works in **inches** while the tool contract speaks **millimetres**, and a
//! colour is a formula string rather than a number. Those translations are the parts of the Visio
//! channel that can be tested without an application, so they live here (in the cross-platform
//! contract crate) instead of inside `oa-office-com`, where every call needs a running Visio.
//!
//! The functions are deliberately free of COM types: they take and return plain Rust values, so a
//! unit test is a function call.

use oa_core::DocKind;

/// Millimetres per inch — the only unit Visio's cells store.
pub const MM_PER_INCH: f32 = 25.4;

/// Points per millimetre (72 pt = 1 in = 25.4 mm).
pub const PT_PER_MM: f32 = 72.0 / 25.4;

/// Millimetres → inches, the unit `PinX` / `PinY` / `Width` / `Height` are written in.
pub fn mm_to_inch(mm: f32) -> f32 {
    mm / MM_PER_INCH
}

/// Inches → millimetres, for reporting a shape's geometry back to the model.
pub fn inch_to_mm(inch: f32) -> f32 {
    inch * MM_PER_INCH
}

/// Millimetres → points, for `LineWeight`, which is a stroke width rather than a page distance.
pub fn mm_to_pt(mm: f32) -> f32 {
    mm * PT_PER_MM
}

/// `#RRGGBB` → Visio's `RGB(r,g,b)` colour function.
///
/// Visio cells take colour as a formula, so unlike Word/PowerPoint (which want a packed integer)
/// there is no byte order to get wrong — but the hex still has to be valid, and a bad colour must
/// be refused with a message the model can act on rather than written as a broken formula.
pub fn visio_rgb(color: &str) -> Result<String, String> {
    let hex = color.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("“{color}” is not a #RRGGBB colour"));
    }
    // `hex` is exactly six ASCII hex digits, so each slice parses and fits in a u8.
    let r = u8::from_str_radix(&hex[0..2], 16).map_err(|e| e.to_string())?;
    let g = u8::from_str_radix(&hex[2..4], 16).map_err(|e| e.to_string())?;
    let b = u8::from_str_radix(&hex[4..6], 16).map_err(|e| e.to_string())?;
    Ok(format!("RGB({r},{g},{b})"))
}

/// `visPLOPlaceStyle` codes for the layout styles an agent asks for.
///
/// The names are the ones in the `EditOp::LayoutPage` documentation; an unknown name is refused
/// (with the list of what *is* known) rather than guessed, because a silently different layout is
/// harder to notice than a failed call.
pub fn place_style_code(style: &str) -> Result<i32, String> {
    let key: String = style
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let code = match key.as_str() {
        "flowchart" | "toptobottom" | "vertical" => 1,
        "lefttoright" | "horizontal" => 2,
        "radial" => 3,
        "circular" | "ring" => 4,
        "hierarchy" | "tree" => 6,
        _ => {
            return Err(format!(
                "“{style}” is not a layout style; use flowchart (top-to-bottom), left_to_right, \
                 hierarchy, radial or circular"
            ));
        }
    };
    Ok(code)
}

/// Where a new Visio drawing is saved.
pub fn visio_extension() -> &'static str {
    "vsdx"
}

/// The default stencil, metric Basic Shapes — the stencil a "put a rectangle here" means.
pub const DEFAULT_STENCIL: &str = "BASIC_M.VSSX";

/// How many masters are listed when a master name cannot be found.
pub const MASTER_HINT_LIMIT: usize = 30;

/// How many shapes one read returns before it reports `truncated`.
pub const SHAPE_LIMIT: usize = 200;

/// A shape as the Visio object model exposes it, already converted to millimetres.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct ShapeFacts {
    /// `Shape.ID`.
    pub id: i64,
    /// `Shape.NameU`.
    pub name: String,
    /// Master the shape was dropped from, empty for a hand-drawn shape.
    pub master: String,
    /// Shape text, newlines already normalised to `\n`.
    pub text: String,
    /// `PinX` in millimetres from the page's left edge.
    pub x_mm: f32,
    /// `PinY` in millimetres from the page's bottom edge.
    pub y_mm: f32,
    pub w_mm: f32,
    pub h_mm: f32,
}

/// A glued connection between two shapes, read from `page.Connects`.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ConnectionFacts {
    pub from: i64,
    pub to: i64,
    pub text: String,
}

/// A page and the shapes on it — the input of [`summary_json`], gathered from COM elsewhere.
#[derive(Clone, Debug, Default)]
pub struct PageFacts {
    /// 1-based page index.
    pub index: u32,
    pub name: String,
    /// Shape count of the whole page, which may exceed `shapes.len()` when the page was cut.
    pub shape_count: u64,
    pub shapes: Vec<ShapeFacts>,
    pub connections: Vec<ConnectionFacts>,
}

/// The `Summary` / `Slide` payload of a Visio drawing.
///
/// `pages` lists every page with its shape count; `page` is the page whose shapes and connections
/// follow, so a model can read one page at a time instead of the whole drawing.
pub fn summary_json(pages: &[PageFacts], current: u32) -> (serde_json::Value, bool) {
    let mut truncated = false;
    let page_list: Vec<serde_json::Value> = pages
        .iter()
        .map(|p| {
            serde_json::json!({
                "index": p.index,
                "name": p.name,
                "shapes": p.shape_count,
            })
        })
        .collect();
    let body = pages.iter().find(|p| p.index == current).or_else(|| pages.first());
    let (page_index, page_name, shapes, connections) = match body {
        Some(p) => (p.index, p.name.clone(), p.shapes.as_slice(), p.connections.as_slice()),
        None => (current, String::new(), &[][..], &[][..]),
    };
    if shapes.len() >= SHAPE_LIMIT {
        truncated = true;
    }
    let shape_list: Vec<serde_json::Value> = shapes
        .iter()
        .take(SHAPE_LIMIT)
        .map(|s| {
            serde_json::json!({
                "id": s.id,
                "name": s.name,
                "master": s.master,
                "text": s.text,
                "x_mm": round1(s.x_mm),
                "y_mm": round1(s.y_mm),
                "w_mm": round1(s.w_mm),
                "h_mm": round1(s.h_mm),
            })
        })
        .collect();
    let connections: Vec<serde_json::Value> = connections
        .iter()
        .take(SHAPE_LIMIT)
        .map(|c| serde_json::json!({ "from": c.from, "to": c.to, "text": c.text }))
        .collect();
    if connections.len() >= SHAPE_LIMIT {
        truncated = true;
    }
    (
        serde_json::json!({
            "kind": DocKind::Visio,
            "pages": page_list,
            "page": page_index,
            "page_name": page_name,
            "shapes": shape_list,
            "connections": connections,
        }),
        truncated,
    )
}

/// One hit of a text search across the drawing's pages.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct FindHit {
    pub page: u32,
    pub id: i64,
    pub text: String,
}

/// Keep the excerpt short: the model only needs to recognise the shape, not reread it.
fn excerpt(text: &str) -> String {
    let flat = text.replace('\n', " ").trim().to_owned();
    flat.chars().take(120).collect()
}

/// Shapes whose text contains `needle`, across every page.
///
/// Matching is case-insensitive, which is what a user means by "find the box that says start".
pub fn find_json(needle: &str, pages: &[PageFacts], max_hits: u32) -> (serde_json::Value, bool) {
    let needle = needle.trim().to_lowercase();
    let mut hits: Vec<FindHit> = Vec::new();
    let mut truncated = false;
    if !needle.is_empty() {
        'pages: for page in pages {
            for shape in &page.shapes {
                if shape.text.to_lowercase().contains(&needle) {
                    if hits.len() >= usize::try_from(max_hits.max(1)).unwrap_or(usize::MAX) {
                        truncated = true;
                        break 'pages;
                    }
                    hits.push(FindHit { page: page.index, id: shape.id, text: excerpt(&shape.text) });
                }
            }
        }
    }
    (serde_json::json!({ "find": needle, "hits": hits }), truncated)
}

/// Round to one decimal place: a diagram position is never finer than that in millimetres.
fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn millimetres_and_inches_round_trip() {
        assert!((mm_to_inch(25.4) - 1.0).abs() < 1e-6);
        assert!((mm_to_inch(0.0)).abs() < 1e-6);
        assert!((inch_to_mm(1.0) - 25.4).abs() < 1e-4);
        for mm in [1.0f32, 42.0, 210.0, 297.0, 0.5] {
            let back = inch_to_mm(mm_to_inch(mm));
            assert!((back - mm).abs() < 1e-3, "{mm} mm came back as {back}");
        }
    }

    #[test]
    fn line_weights_are_points_not_inches() {
        assert!((mm_to_pt(25.4) - 72.0).abs() < 1e-3, "one inch of stroke is 72 points");
        assert!((mm_to_pt(0.25) - 0.708_661_4).abs() < 1e-3);
        assert!((mm_to_pt(0.0)).abs() < 1e-6);
    }

    #[test]
    fn colours_become_visio_rgb_formulas() {
        assert_eq!(visio_rgb("#FF0000").expect("ok"), "RGB(255,0,0)");
        assert_eq!(visio_rgb("#00ff00").expect("ok"), "RGB(0,255,0)", "lowercase hex is fine");
        assert_eq!(visio_rgb("  1A2B3C  ").expect("ok"), "RGB(26,43,60)", "the # is optional");
        assert_eq!(visio_rgb("#FFFFFF").expect("ok"), "RGB(255,255,255)");
        assert_eq!(visio_rgb("#000000").expect("ok"), "RGB(0,0,0)");
    }

    #[test]
    fn bad_colours_are_refused_with_the_offending_value() {
        for bad in ["#FF00", "nonsense", "#GGGGGG", "#12345", "", "red"] {
            let e = visio_rgb(bad).expect_err("must fail");
            assert!(e.contains(bad) || bad.is_empty(), "{bad} → {e}");
        }
    }

    #[test]
    fn layout_styles_map_to_place_style_codes() {
        assert_eq!(place_style_code("flowchart"), Ok(1), "visPLOPlaceTopToBottom");
        assert_eq!(place_style_code("Flowchart"), Ok(1), "case does not matter");
        assert_eq!(place_style_code("left_to_right"), Ok(2), "visPLOPlaceLeftToRight");
        assert_eq!(place_style_code("lefttoright"), Ok(2), "underscores are punctuation");
        assert_eq!(place_style_code("radial"), Ok(3));
        assert_eq!(place_style_code("circular"), Ok(4));
        assert_eq!(place_style_code("hierarchy"), Ok(6), "visPLOPlaceHierarchyTopToBottomLeft");
    }

    #[test]
    fn an_unknown_layout_style_lists_the_ones_that_exist() {
        let e = place_style_code("spiral").expect_err("must fail");
        assert!(e.contains("spiral"), "{e}");
        assert!(e.contains("flowchart") && e.contains("radial") && e.contains("circular"), "{e}");
    }

    #[test]
    fn a_summary_lists_pages_and_the_shapes_of_one_page() {
        let pages = vec![
            PageFacts {
                index: 1,
                name: "Page-1".into(),
                shape_count: 2,
                shapes: vec![
                    ShapeFacts {
                        id: 3,
                        name: "Rectangle.3".into(),
                        master: "Rectangle".into(),
                        text: "开始".into(),
                        x_mm: 21.000002,
                        y_mm: 280.9,
                        w_mm: 40.0,
                        h_mm: 20.0,
                    },
                    ShapeFacts { id: 7, name: "Process.7".into(), ..Default::default() },
                ],
                connections: vec![ConnectionFacts { from: 3, to: 7, text: "yes".into() }],
            },
            PageFacts { index: 2, name: "Page-2".into(), shape_count: 0, shapes: Vec::new(), connections: Vec::new() },
        ];
        let (v, truncated) = summary_json(&pages, 1);
        assert!(!truncated);
        assert_eq!(v["pages"].as_array().expect("pages").len(), 2);
        assert_eq!(v["pages"][0]["name"], "Page-1");
        assert_eq!(v["pages"][0]["shapes"], 2);
        assert_eq!(v["page"], 1);
        assert_eq!(v["shapes"][0]["id"], 3);
        assert_eq!(v["shapes"][0]["text"], "开始");
        assert_eq!(v["shapes"][0]["x_mm"], 21.0, "positions are rounded to a tenth of a millimetre");
        assert_eq!(v["shapes"][0]["w_mm"], 40.0);
        assert_eq!(v["connections"][0]["from"], 3);
        assert_eq!(v["connections"][0]["to"], 7);
        assert_eq!(v["connections"][0]["text"], "yes");
    }

    #[test]
    fn a_summary_of_an_empty_drawing_is_still_valid_json() {
        let (v, truncated) = summary_json(&[], 1);
        assert!(!truncated);
        assert_eq!(v["pages"].as_array().expect("pages").len(), 0);
        assert_eq!(v["page"], 1);
        assert_eq!(v["shapes"].as_array().expect("shapes").len(), 0);
    }

    #[test]
    fn a_full_page_reports_truncated() {
        let shapes: Vec<ShapeFacts> =
            (0..(SHAPE_LIMIT + 5)).map(|i| ShapeFacts { id: i as i64, ..Default::default() }).collect();
        let pages = vec![PageFacts { index: 1, name: "Page-1".into(), shape_count: 999, shapes, connections: Vec::new() }];
        let (v, truncated) = summary_json(&pages, 1);
        assert!(truncated, "the cap must be reported, not hidden");
        assert_eq!(v["shapes"].as_array().expect("shapes").len(), SHAPE_LIMIT);
        assert_eq!(v["pages"][0]["shapes"], 999, "the real count survives the cut");
    }

    #[test]
    fn connections_are_capped_too() {
        let connections: Vec<ConnectionFacts> =
            (0..(SHAPE_LIMIT + 1)).map(|i| ConnectionFacts { from: i as i64, to: i as i64 + 1, text: String::new() }).collect();
        let pages = vec![PageFacts { index: 1, name: "Page-1".into(), shape_count: 0, shapes: Vec::new(), connections }];
        let (v, truncated) = summary_json(&pages, 1);
        assert!(truncated);
        assert_eq!(v["connections"].as_array().expect("connections").len(), SHAPE_LIMIT);
    }

    #[test]
    fn a_page_read_falls_back_to_the_first_page() {
        let pages = vec![PageFacts { index: 1, name: "Page-1".into(), shape_count: 1, shapes: vec![ShapeFacts { id: 1, ..Default::default() }], connections: Vec::new() }];
        let (v, _) = summary_json(&pages, 9);
        assert_eq!(v["page"], 1, "a page that does not exist reads the first one rather than nothing");
        assert_eq!(v["shapes"].as_array().expect("shapes").len(), 1);
    }

    #[test]
    fn find_matches_text_case_insensitively_across_pages() {
        let pages = vec![
            PageFacts {
                index: 1,
                name: "Page-1".into(),
                shape_count: 2,
                shapes: vec![
                    ShapeFacts { id: 1, text: "Start".into(), ..Default::default() },
                    ShapeFacts { id: 2, text: "Decision\nnext step".into(), ..Default::default() },
                ],
                connections: Vec::new(),
            },
            PageFacts {
                index: 2,
                name: "Page-2".into(),
                shape_count: 1,
                shapes: vec![ShapeFacts { id: 8, text: "start again".into(), ..Default::default() }],
                connections: Vec::new(),
            },
        ];
        let (v, truncated) = find_json("START", &pages, 10);
        assert!(!truncated);
        let hits = v["hits"].as_array().expect("hits");
        assert_eq!(hits.len(), 2, "both pages are searched");
        assert_eq!(hits[0]["page"], 1);
        assert_eq!(hits[0]["id"], 1);
        assert_eq!(hits[0]["text"], "Start", "the excerpt is the matched shape's own text");
        assert_eq!(hits[1]["page"], 2);
        assert_eq!(hits[1]["text"], "start again");
    }

    #[test]
    fn find_respects_the_hit_cap() {
        let shapes: Vec<ShapeFacts> = (0..10).map(|i| ShapeFacts { id: i, text: "loop".into(), ..Default::default() }).collect();
        let pages = vec![PageFacts { index: 1, name: "Page-1".into(), shape_count: 10, shapes, connections: Vec::new() }];
        let (v, truncated) = find_json("loop", &pages, 3);
        assert!(truncated);
        assert_eq!(v["hits"].as_array().expect("hits").len(), 3);
    }

    #[test]
    fn an_empty_search_finds_nothing() {
        let pages = vec![PageFacts { index: 1, name: "Page-1".into(), shape_count: 1, shapes: vec![ShapeFacts { id: 1, text: "x".into(), ..Default::default() }], connections: Vec::new() }];
        let (v, truncated) = find_json("   ", &pages, 10);
        assert_eq!(v["hits"].as_array().expect("hits").len(), 0);
        assert!(!truncated);
    }

    #[test]
    fn visio_documents_are_vsdx() {
        assert_eq!(visio_extension(), "vsdx");
        assert_eq!(DEFAULT_STENCIL, "BASIC_M.VSSX");
    }
}
