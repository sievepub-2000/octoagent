//! Pure logic of `publisher.edit` (S4): the operations of one Publisher batch — page setup, pages,
//! backgrounds, shapes with the PowerPoint style vocabulary, WordArt, pictures cropped to a box,
//! text formatted down to a few characters, text flowing through linked frames over new pages,
//! page numbers on the master page, and a whole book from cover to back cover.
//!
//! Everything here is checked before Publisher is asked ([`PubOp::validate`]), so a malformed batch
//! is refused before the approval card and before anything changes. The driver is
//! `oa-office-com/src/apps/publisher_edit.rs`.

use serde::{Deserialize, Serialize};

use crate::pptkit::{
    GlowSpec, Gradient, ShapeStyle, check_box, check_picture_path, check_shape_name, parse_path, polygon,
};
use crate::values::{Alignment, Color, Position};
use crate::vocab::{AutoFit, PageNumberStyle, VerticalAlign};

/// Most operations in one `publisher.edit` call.
pub const MAX_OPS: usize = 100;
/// Most pages one call may add (a book's flowing text included).
pub const MAX_NEW_PAGES: u32 = 1000;
/// Largest page side Publisher accepts, pt (240 inches).
pub const PAGE_MAX_PT: f32 = 17_280.0;
/// Smallest page side, pt (a quarter inch).
pub const PAGE_MIN_PT: f32 = 18.0;

crate::lenient_enum! {
    /// A paper size of a publication.
    pub enum Paper {
        A1 = "a1",
        A2 = "a2",
        A3 = "a3",
        A4 = "a4",
        A5 = "a5",
        A6 = "a6",
        /// JIS B5 (182 × 257 mm), as Word's B5.
        B5 = "b5",
        /// 16开 (184 × 260 mm).
        K16 = "16k" ["16开"],
        /// 32开 (130 × 184 mm), a common novel size.
        K32 = "32k" ["32开"],
        Letter = "letter",
        Legal = "legal",
        /// 11 × 17 in.
        Tabloid = "tabloid" ["ledger", "11x17"],
        /// 100 × 148 mm.
        Postcard = "postcard" ["明信片"],
        /// 90 × 54 mm.
        BusinessCard = "business_card" ["名片"],
    }
}

impl Paper {
    /// Portrait width and height in points.
    pub fn size_pt(self) -> (f32, f32) {
        const MM: f32 = 72.0 / 25.4;
        let mm = |w: f32, h: f32| (w * MM, h * MM);
        match self {
            Paper::A1 => mm(594.0, 841.0),
            Paper::A2 => mm(420.0, 594.0),
            Paper::A3 => mm(297.0, 420.0),
            Paper::A4 => mm(210.0, 297.0),
            Paper::A5 => mm(148.0, 210.0),
            Paper::A6 => mm(105.0, 148.0),
            Paper::B5 => mm(182.0, 257.0),
            Paper::K16 => mm(184.0, 260.0),
            Paper::K32 => mm(130.0, 184.0),
            Paper::Letter => (612.0, 792.0),
            Paper::Legal => (612.0, 1008.0),
            Paper::Tabloid => (792.0, 1224.0),
            Paper::Postcard => mm(100.0, 148.0),
            Paper::BusinessCard => mm(54.0, 90.0),
        }
    }
}

crate::lenient_enum! {
    /// Where a shape goes in the stacking order.
    pub enum ZOrder {
        /// In front of everything.
        Front = "front" ["bring_to_front", "置于顶层"],
        /// Behind everything.
        Back = "back" ["send_to_back", "置于底层"],
        /// One step forward.
        Forward = "forward" ["bring_forward", "上移一层"],
        /// One step back.
        Backward = "backward" ["send_backward", "下移一层"],
    }
}

crate::lenient_enum! {
    /// Where page numbers sit on the master page.
    pub enum NumberPlace {
        BottomCenter = "bottom_center" ["bottom", "bottom_centre", "页脚居中", "底部居中"],
        BottomRight = "bottom_right" ["页脚右侧"],
        BottomLeft = "bottom_left" ["页脚左侧"],
        TopCenter = "top_center" ["top", "top_centre", "页眉居中"],
        TopRight = "top_right" ["页眉右侧"],
        TopLeft = "top_left" ["页眉左侧"],
    }
}

/// How text looks: only what is given changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextStyle {
    /// Font name (e.g. 微软雅黑, Georgia).
    pub font: Option<String>,
    /// Size, pt (0.5-999.9).
    pub size_pt: Option<f32>,
    /// Bold.
    pub bold: Option<bool>,
    /// Italic.
    pub italic: Option<bool>,
    /// Underline.
    pub underline: Option<bool>,
    /// All capitals.
    pub caps: Option<bool>,
    /// Colour (#RRGGBB or a name).
    pub color: Option<Color>,
    /// left, center, right, justify or distribute.
    pub align: Option<Alignment>,
    /// Line spacing in lines (1 = single, 1.5, 2 …).
    pub line_spacing: Option<f32>,
    /// Space before each paragraph, pt.
    pub space_before_pt: Option<f32>,
    /// Space after each paragraph, pt.
    pub space_after_pt: Option<f32>,
    /// First-line indent, pt (negative: hanging).
    pub first_indent_pt: Option<f32>,
    /// First-line indent in characters (2 for Chinese body text).
    pub first_indent_chars: Option<f32>,
    /// Letter spacing as a factor: 1 normal, 1.2 a fifth wider, 0.9 tighter (0-6).
    pub tracking: Option<f32>,
    /// Glow around the letters. (A shadow goes on the text box: style.shadow on a box without a
    /// fill shadows its letters; Publisher's own letter shadow cannot be set by automation.)
    pub glow: Option<GlowSpec>,
    /// Outline colour of the letters.
    pub outline: Option<Color>,
    /// Outline width, pt.
    pub outline_pt: Option<f32>,
    /// A drop cap over this many lines (first paragraph), 2-10; 0 removes it.
    pub drop_cap_lines: Option<u8>,
}

/// The text frame of a text box or shape.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PubFrame {
    /// Inner margins [left, top, right, bottom], pt.
    pub margins_pt: Option<[f32; 4]>,
    /// top, center or bottom.
    pub anchor: Option<VerticalAlign>,
    /// none, shrink_text (on overflow) or shape_to_fit_text (grow).
    pub autofit: Option<AutoFit>,
    /// Text columns, 1-63.
    pub columns: Option<u8>,
    /// Gap between columns, pt.
    pub column_gap_pt: Option<f32>,
}

/// Which part of a text box `format_text` changes (all of it when nothing is given).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextPart {
    /// Paragraphs [first, last], 1-based.
    pub paragraphs: Option<[u32; 2]>,
    /// Characters [start, count], start 1-based.
    pub chars: Option<[u32; 2]>,
    /// This text (the first occurrence, or every one with all true).
    pub find: Option<String>,
    /// true: every master page (all pages that follow the master).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

/// One chapter of a book.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Chapter {
    /// Title.
    pub title: String,
    /// Body text; paragraphs separated by line breaks.
    pub text: String,
}

/// The look of a cover (or back cover): one of color, gradient, picture; text colour.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoverLook {
    /// Colour (#RRGGBB or a name).
    pub color: Option<Color>,
    /// Two-colour gradient.
    pub gradient: Option<Gradient>,
    /// Absolute path of a picture filling the page.
    pub picture: Option<String>,
    /// Colour of the cover's text (default white).
    pub text_color: Option<Color>,
}

/// One operation of a `publisher.edit` batch. Pages count from 1; positions and sizes are points
/// from the page's top-left (72 pt = 1 inch).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum PubOp {
    /// Page size: a paper name or width/height; landscape turns it.
    PageSetup {
        /// Paper name (a4, a3, 32k, letter …).
        paper: Option<Paper>,
        /// Width, pt.
        width_pt: Option<f32>,
        /// Height, pt.
        height_pt: Option<f32>,
        /// true: wider than tall; false: taller than wide.
        landscape: Option<bool>,
    },
    /// Add empty pages.
    AddPages {
        /// How many pages (1-1000).
        #[serde(default = "one")]
        count: u32,
        /// After this page or "end" (default).
        after: Option<Position>,
    },
    /// Delete pages.
    DeletePages {
        /// Page numbers, from 1.
        pages: Vec<u32>,
    },
    /// Page background: one of color, gradient (two stops), picture; all true sets the master page's.
    Background {
        /// Page numbers, from 1.
        #[serde(default)]
        pages: Vec<u32>,
        /// true: every master page (all pages that follow the master).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        all: bool,
        /// Colour (#RRGGBB or a name).
        color: Option<Color>,
        /// Two-colour gradient.
        gradient: Option<Gradient>,
        /// Absolute path of a picture.
        picture: Option<String>,
    },
    /// An autoshape (rectangle, oval, triangle, star_5_point, wave …), with text if given.
    AddShape {
        /// Page number, from 1 (default 1).
        #[serde(default = "one")]
        page: u32,
        /// Shape name (as publisher.list_shapes reports it); for add_shape the autoshape kind.
        shape: String,
        /// Distance from the left edge, pt.
        left_pt: f32,
        /// Distance from the top edge, pt.
        top_pt: f32,
        /// Width, pt.
        width_pt: f32,
        /// Height, pt.
        height_pt: f32,
        /// Name for the shape, to refer to it later.
        name: Option<String>,
        /// Text; line breaks start new paragraphs.
        text: Option<String>,
        /// Look of the shape: fill, line, shadow, glow, 3-D.
        style: Option<ShapeStyle>,
        /// Look of the text.
        text_style: Option<TextStyle>,
        /// Text frame: margins, anchor, autofit, columns.
        frame: Option<PubFrame>,
        /// Rotation, degrees clockwise.
        rotation_deg: Option<f32>,
        /// Adjustment handles (fractions of the size).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        adjustments: Vec<f32>,
    },
    /// A text box.
    AddTextBox {
        /// Page number, from 1 (default 1).
        #[serde(default = "one")]
        page: u32,
        /// Text; line breaks start new paragraphs.
        text: String,
        /// Distance from the left edge, pt.
        left_pt: f32,
        /// Distance from the top edge, pt.
        top_pt: f32,
        /// Width, pt.
        width_pt: f32,
        /// Height, pt.
        height_pt: f32,
        /// Name for the shape, to refer to it later.
        name: Option<String>,
        /// Look of the shape: fill, line, shadow, glow, 3-D.
        style: Option<ShapeStyle>,
        /// Look of the text.
        text_style: Option<TextStyle>,
        /// Text frame: margins, anchor, autofit, columns.
        frame: Option<PubFrame>,
        /// Rotation, degrees clockwise.
        rotation_deg: Option<f32>,
    },
    /// A freeform: an SVG-like path (M, L, C, Z) or a polygon's points, in pt from the page's top-left.
    AddFreeform {
        /// Page number, from 1 (default 1).
        #[serde(default = "one")]
        page: u32,
        /// SVG-like path: M x y, L x y, C x1 y1 x2 y2 x y, Z.
        path: Option<String>,
        /// Polygon corners [[x, y], …], pt.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        points_pt: Vec<[f32; 2]>,
        /// Name for the shape, to refer to it later.
        name: Option<String>,
        /// Look of the shape: fill, line, shadow, glow, 3-D.
        style: Option<ShapeStyle>,
    },
    /// WordArt: preset 0-29 is Publisher's gallery (0 plain … 29).
    WordArt {
        /// Page number, from 1 (default 1).
        #[serde(default = "one")]
        page: u32,
        /// Text; line breaks start new paragraphs.
        text: String,
        /// WordArt style 0-29 (Publisher's gallery).
        #[serde(default)]
        preset: u8,
        /// Font name.
        font: Option<String>,
        /// Size, pt.
        size_pt: Option<f32>,
        /// Bold.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        bold: bool,
        /// Italic.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        italic: bool,
        /// Distance from the left edge, pt.
        left_pt: f32,
        /// Distance from the top edge, pt.
        top_pt: f32,
        /// Width, pt.
        width_pt: Option<f32>,
        /// Height, pt.
        height_pt: Option<f32>,
        /// Name for the shape, to refer to it later.
        name: Option<String>,
        /// Look of the shape: fill, line, shadow, glow, 3-D.
        style: Option<ShapeStyle>,
        /// Rotation, degrees clockwise.
        rotation_deg: Option<f32>,
    },
    /// A picture file; with width and height it is scaled and cropped to fill that box (cover).
    Picture {
        /// Page number, from 1 (default 1).
        #[serde(default = "one")]
        page: u32,
        /// SVG-like path: M x y, L x y, C x1 y1 x2 y2 x y, Z.
        path: String,
        /// Distance from the left edge, pt.
        left_pt: f32,
        /// Distance from the top edge, pt.
        top_pt: f32,
        /// Width, pt.
        width_pt: Option<f32>,
        /// Height, pt.
        height_pt: Option<f32>,
        /// Crop [left, top, right, bottom], pt of the original picture.
        crop_pt: Option<[f32; 4]>,
        /// Name for the shape, to refer to it later.
        name: Option<String>,
        /// Look of the shape: fill, line, shadow, glow, 3-D.
        style: Option<ShapeStyle>,
    },
    /// Format the text of a shape (all of it, or a part).
    FormatText {
        /// Page number, from 1 (default 1).
        #[serde(default = "one")]
        page: u32,
        /// Shape name (as publisher.list_shapes reports it); for add_shape the autoshape kind.
        shape: String,
        /// Which text: paragraphs, chars or find (all of it when left out).
        part: Option<TextPart>,
        /// Look of the text.
        text_style: TextStyle,
    },
    /// Replace (or append to) the text of a shape.
    SetText {
        /// Page number, from 1 (default 1).
        #[serde(default = "one")]
        page: u32,
        /// Shape name (as publisher.list_shapes reports it); for add_shape the autoshape kind.
        shape: String,
        /// Text; line breaks start new paragraphs.
        text: String,
        /// Add after the current text instead of replacing it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        append: bool,
    },
    /// Move, resize, restyle, rename, restack or delete a shape.
    FormatShape {
        /// Page number, from 1 (default 1).
        #[serde(default = "one")]
        page: u32,
        /// Shape name (as publisher.list_shapes reports it); for add_shape the autoshape kind.
        shape: String,
        /// Distance from the left edge, pt.
        left_pt: Option<f32>,
        /// Distance from the top edge, pt.
        top_pt: Option<f32>,
        /// Width, pt.
        width_pt: Option<f32>,
        /// Height, pt.
        height_pt: Option<f32>,
        /// Rotation, degrees clockwise.
        rotation_deg: Option<f32>,
        /// Name for the shape, to refer to it later.
        name: Option<String>,
        /// Look of the shape: fill, line, shadow, glow, 3-D.
        style: Option<ShapeStyle>,
        /// Text frame: margins, anchor, autofit, columns.
        frame: Option<PubFrame>,
        /// front, back, forward or backward.
        z_order: Option<ZOrder>,
        /// Delete the shape.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        delete: bool,
    },
    /// Long text through linked frames: a frame on start_page, then the same frame on new pages
    /// added after it until all the text fits.
    FlowText {
        /// Page the text starts on.
        #[serde(default = "one")]
        start_page: u32,
        /// Text; line breaks start new paragraphs.
        text: String,
        /// [left, top, width, height] of the frame on every page, pt.
        frame_pt: [f32; 4],
        /// [left, top, width, height] on the first page only (below a heading).
        first_frame_pt: Option<[f32; 4]>,
        /// Text columns, 1-63.
        columns: Option<u8>,
        /// Look of the text.
        text_style: Option<TextStyle>,
        /// Name for the shape, to refer to it later.
        name: Option<String>,
    },
    /// Page numbers on the master page; pages that ignore the master (covers) show none.
    PageNumbers {
        /// Where the numbers sit (default bottom_center).
        #[serde(default = "bottom_center")]
        place: NumberPlace,
        /// Look of the shape: fill, line, shadow, glow, 3-D.
        style: Option<PageNumberStyle>,
        /// Number shown on the first page of the publication (default 1).
        start_at: Option<u32>,
        /// Look of the text.
        text_style: Option<TextStyle>,
    },
    /// Pages that ignore (or follow again) the master page: no page number, master background.
    IgnoreMaster {
        /// Page numbers, from 1.
        pages: Vec<u32>,
        /// true ignores the master page, false follows it again (default true).
        #[serde(default = "yes")]
        ignore: bool,
    },
    /// A whole book on new pages at the end: cover, contents, chapters each from a new page with
    /// flowing text and page numbers, back cover.
    Book {
        /// Title.
        title: String,
        /// Subtitle on the cover.
        subtitle: Option<String>,
        /// Author on the cover.
        author: Option<String>,
        /// Chapters in order: {title, text}.
        chapters: Vec<Chapter>,
        /// Contents page (default true).
        #[serde(default = "yes")]
        contents: bool,
        /// Cover look (default a deep gradient).
        cover: Option<CoverLook>,
        /// Text on the back cover (a blurb).
        back_cover: Option<String>,
        /// Back cover look (default: as the cover).
        back_look: Option<CoverLook>,
        /// Page size (default: the publication's).
        paper: Option<Paper>,
        /// Margins [left, top, right, bottom], pt (default 54).
        margins_pt: Option<[f32; 4]>,
        /// Body text font.
        body_font: Option<String>,
        /// Title and heading font.
        heading_font: Option<String>,
        /// Body text size, pt (default 11).
        body_size_pt: Option<f32>,
        /// Page numbers on the chapters (default true).
        #[serde(default = "yes")]
        page_numbers: bool,
    },
}

const fn one() -> u32 {
    1
}

const fn yes() -> bool {
    true
}

const fn bottom_center() -> NumberPlace {
    NumberPlace::BottomCenter
}

impl PubOp {
    /// The `op` name.
    pub fn name(&self) -> &'static str {
        match self {
            PubOp::PageSetup { .. } => "page_setup",
            PubOp::AddPages { .. } => "add_pages",
            PubOp::DeletePages { .. } => "delete_pages",
            PubOp::Background { .. } => "background",
            PubOp::AddShape { .. } => "add_shape",
            PubOp::AddTextBox { .. } => "add_text_box",
            PubOp::AddFreeform { .. } => "add_freeform",
            PubOp::WordArt { .. } => "word_art",
            PubOp::Picture { .. } => "picture",
            PubOp::FormatText { .. } => "format_text",
            PubOp::SetText { .. } => "set_text",
            PubOp::FormatShape { .. } => "format_shape",
            PubOp::FlowText { .. } => "flow_text",
            PubOp::PageNumbers { .. } => "page_numbers",
            PubOp::IgnoreMaster { .. } => "ignore_master",
            PubOp::Book { .. } => "book",
        }
    }

    /// Check the operation as far as it can be checked without the publication.
    #[allow(clippy::too_many_lines)] // one arm per operation
    pub fn validate(&self) -> Result<(), String> {
        let n = self.name();
        match self {
            PubOp::PageSetup {
                paper,
                width_pt,
                height_pt,
                landscape,
            } => {
                if width_pt.is_some() != height_pt.is_some() {
                    return Err("page_setup: give width_pt and height_pt together".into());
                }
                if paper.is_some() && width_pt.is_some() {
                    return Err("page_setup: give paper or width_pt/height_pt, not both".into());
                }
                if paper.is_none() && width_pt.is_none() && landscape.is_none() {
                    return Err(
                        "page_setup changes nothing; give paper, width_pt/height_pt or landscape".into(),
                    );
                }
                for (f, v) in [("width_pt", width_pt), ("height_pt", height_pt)] {
                    range(&format!("page_setup {f}"), *v, PAGE_MIN_PT, PAGE_MAX_PT, "pt")?;
                }
                Ok(())
            }
            PubOp::AddPages { count, after } => {
                if *count == 0 || *count > MAX_NEW_PAGES {
                    return Err(format!(
                        "add_pages count {count} is out of range: 1-{MAX_NEW_PAGES}"
                    ));
                }
                if *after == Some(Position::Index(0)) {
                    return Err("add_pages after 0: pages count from 1; give a page or \"end\"".into());
                }
                Ok(())
            }
            PubOp::DeletePages { pages } => {
                if pages.is_empty() {
                    return Err("delete_pages: give the pages to delete".into());
                }
                pages_from_one(n, pages)
            }
            PubOp::Background {
                pages,
                all,
                color,
                gradient,
                picture,
            } => {
                if pages.is_empty() != *all {
                    return Err("background: give pages or all true (one of them)".into());
                }
                pages_from_one(n, pages)?;
                one_look(n, *color, gradient.as_ref(), picture.as_deref())
            }
            PubOp::AddShape {
                page,
                shape,
                left_pt,
                top_pt,
                width_pt,
                height_pt,
                name,
                text,
                style,
                text_style,
                frame,
                rotation_deg,
                adjustments,
            } => {
                page_from_one(n, *page)?;
                if shape.trim().is_empty() {
                    return Err("add_shape shape is empty; give a shape name such as rectangle".into());
                }
                check_box(Some(*left_pt), Some(*top_pt), Some(*width_pt), Some(*height_pt))?;
                check_shape_name("add_shape name", name.as_deref())?;
                check_style(style.as_ref())?;
                if text.is_none() && (text_style.is_some() || frame.is_some()) {
                    return Err("add_shape: text_style and frame go with text".into());
                }
                check_text_style(text_style.as_ref())?;
                check_frame(frame.as_ref())?;
                finite("rotation_deg", *rotation_deg)?;
                if adjustments.len() > 8 || adjustments.iter().any(|v| !v.is_finite()) {
                    return Err("adjustments: at most 8 numbers".into());
                }
                Ok(())
            }
            PubOp::AddTextBox {
                page,
                left_pt,
                top_pt,
                width_pt,
                height_pt,
                name,
                style,
                text_style,
                frame,
                rotation_deg,
                ..
            } => {
                page_from_one(n, *page)?;
                check_box(Some(*left_pt), Some(*top_pt), Some(*width_pt), Some(*height_pt))?;
                check_shape_name("add_text_box name", name.as_deref())?;
                check_style(style.as_ref())?;
                check_text_style(text_style.as_ref())?;
                check_frame(frame.as_ref())?;
                finite("rotation_deg", *rotation_deg)
            }
            PubOp::AddFreeform {
                page,
                path,
                points_pt,
                name,
                style,
            } => {
                page_from_one(n, *page)?;
                match (path, points_pt.is_empty()) {
                    (Some(p), true) => parse_path(p).map(|_| ())?,
                    (None, false) => polygon(points_pt, true).map(|_| ())?,
                    _ => return Err("add_freeform: give path or points_pt (one of them)".into()),
                }
                check_shape_name("add_freeform name", name.as_deref())?;
                check_style(style.as_ref())
            }
            PubOp::WordArt {
                page,
                text,
                preset,
                font,
                size_pt,
                left_pt,
                top_pt,
                width_pt,
                height_pt,
                name,
                style,
                rotation_deg,
                ..
            } => {
                page_from_one(n, *page)?;
                if text.trim().is_empty() {
                    return Err("word_art text is empty".into());
                }
                if *preset > 29 {
                    return Err(format!("word_art preset {preset} is out of range: 0-29"));
                }
                non_empty("word_art font", font.as_deref())?;
                range("word_art size_pt", *size_pt, 1.0, 999.9, "pt")?;
                check_box(Some(*left_pt), Some(*top_pt), *width_pt, *height_pt)?;
                check_shape_name("word_art name", name.as_deref())?;
                check_style(style.as_ref())?;
                finite("rotation_deg", *rotation_deg)
            }
            PubOp::Picture {
                page,
                path,
                left_pt,
                top_pt,
                width_pt,
                height_pt,
                crop_pt,
                name,
                style,
            } => {
                page_from_one(n, *page)?;
                check_picture_path("picture path", path)?;
                check_box(Some(*left_pt), Some(*top_pt), *width_pt, *height_pt)?;
                if crop_pt.is_some() && width_pt.is_some() && height_pt.is_some() {
                    return Err("picture: with width_pt and height_pt the picture is cropped to fill the box; leave crop_pt out (or give one of the sizes)".into());
                }
                if let Some(c) = crop_pt
                    && c.iter().any(|x| !x.is_finite() || *x < 0.0)
                {
                    return Err(
                        "picture crop_pt: four numbers of 0 or more [left, top, right, bottom]".into(),
                    );
                }
                check_shape_name("picture name", name.as_deref())?;
                check_style(style.as_ref())
            }
            PubOp::FormatText {
                page,
                shape,
                part,
                text_style,
            } => {
                page_from_one(n, *page)?;
                non_empty("format_text shape", Some(shape))?;
                if text_style == &TextStyle::default() {
                    return Err("format_text changes nothing; give text_style fields".into());
                }
                check_text_style(Some(text_style))?;
                if let Some(p) = part {
                    let given = [p.paragraphs.is_some(), p.chars.is_some(), p.find.is_some()]
                        .iter()
                        .filter(|x| **x)
                        .count();
                    if given > 1 {
                        return Err("format_text part: give paragraphs, chars or find (one of them)".into());
                    }
                    if let Some([a, b]) = p.paragraphs
                        && (a == 0 || b < a)
                    {
                        return Err(format!(
                            "format_text part paragraphs [{a}, {b}]: [first, last], counting from 1"
                        ));
                    }
                    if let Some([s, c]) = p.chars
                        && (s == 0 || c == 0)
                    {
                        return Err(format!(
                            "format_text part chars [{s}, {c}]: [start from 1, count of 1 or more]"
                        ));
                    }
                    non_empty("format_text part find", p.find.as_deref())?;
                    if p.all && p.find.is_none() {
                        return Err("format_text part all goes with find".into());
                    }
                }
                Ok(())
            }
            PubOp::SetText { page, shape, .. } => {
                page_from_one(n, *page)?;
                non_empty("set_text shape", Some(shape))
            }
            PubOp::FormatShape {
                page,
                shape,
                left_pt,
                top_pt,
                width_pt,
                height_pt,
                rotation_deg,
                name,
                style,
                frame,
                z_order,
                delete,
            } => {
                page_from_one(n, *page)?;
                non_empty("format_shape shape", Some(shape))?;
                check_box(*left_pt, *top_pt, *width_pt, *height_pt)?;
                finite("rotation_deg", *rotation_deg)?;
                check_shape_name("format_shape name", name.as_deref())?;
                check_style(style.as_ref())?;
                check_frame(frame.as_ref())?;
                let changes = left_pt.is_some()
                    || top_pt.is_some()
                    || width_pt.is_some()
                    || height_pt.is_some()
                    || rotation_deg.is_some()
                    || name.is_some()
                    || style.as_ref().is_some_and(|s| !s.is_empty())
                    || frame.is_some()
                    || z_order.is_some();
                if *delete && changes {
                    return Err("format_shape: a shape that is deleted takes no other change".into());
                }
                if !*delete && !changes {
                    return Err("format_shape changes nothing; give at least one field".into());
                }
                Ok(())
            }
            PubOp::FlowText {
                start_page,
                text,
                frame_pt,
                first_frame_pt,
                columns,
                text_style,
                name,
            } => {
                page_from_one(n, *start_page)?;
                if text.trim().is_empty() {
                    return Err("flow_text text is empty".into());
                }
                check_frame_box("flow_text frame_pt", frame_pt)?;
                if let Some(f) = first_frame_pt {
                    check_frame_box("flow_text first_frame_pt", f)?;
                }
                columns_in(*columns)?;
                check_text_style(text_style.as_ref())?;
                check_shape_name("flow_text name", name.as_deref())
            }
            PubOp::PageNumbers {
                start_at, text_style, ..
            } => {
                if *start_at == Some(0) {
                    return Err("page_numbers start_at: 1 or more".into());
                }
                check_text_style(text_style.as_ref())
            }
            PubOp::IgnoreMaster { pages, .. } => {
                if pages.is_empty() {
                    return Err("ignore_master: give the pages".into());
                }
                pages_from_one(n, pages)
            }
            PubOp::Book {
                title,
                chapters,
                cover,
                back_look,
                margins_pt,
                body_font,
                heading_font,
                body_size_pt,
                ..
            } => {
                if title.trim().is_empty() {
                    return Err("book title is empty".into());
                }
                if chapters.is_empty() {
                    return Err("book: give at least one chapter {title, text}".into());
                }
                if chapters.len() > 200 {
                    return Err("book: at most 200 chapters in one call".into());
                }
                for (i, c) in chapters.iter().enumerate() {
                    if c.title.trim().is_empty() || c.text.trim().is_empty() {
                        return Err(format!("book chapter {}: give a title and text", i + 1));
                    }
                }
                for look in [cover, back_look].into_iter().flatten() {
                    if look.color.is_some() || look.gradient.is_some() || look.picture.is_some() {
                        one_look(
                            "book cover",
                            look.color,
                            look.gradient.as_ref(),
                            look.picture.as_deref(),
                        )?;
                    }
                }
                if let Some(m) = margins_pt
                    && m.iter().any(|x| !x.is_finite() || !(0.0..=500.0).contains(x))
                {
                    return Err("book margins_pt: four numbers 0-500 pt [left, top, right, bottom]".into());
                }
                non_empty("book body_font", body_font.as_deref())?;
                non_empty("book heading_font", heading_font.as_deref())?;
                range("book body_size_pt", *body_size_pt, 4.0, 72.0, "pt")
            }
        }
    }
}

/// Check a whole batch: 1-[`MAX_OPS`] operations, each valid; the failing one is named.
pub fn validate_batch(ops: &[PubOp]) -> Result<(), String> {
    if ops.is_empty() {
        return Err("publisher.edit: give at least one operation in ops".into());
    }
    if ops.len() > MAX_OPS {
        return Err(format!(
            "publisher.edit: {} operations; at most {MAX_OPS} in one call",
            ops.len()
        ));
    }
    for (i, op) in ops.iter().enumerate() {
        op.validate()
            .map_err(|e| format!("ops[{}] ({}): {e}", i + 1, op.name()))?;
    }
    Ok(())
}

fn non_empty(field: &str, v: Option<&str>) -> Result<(), String> {
    if v.is_some_and(|s| s.trim().is_empty()) {
        return Err(format!("{field} is empty; leave it out or give a value"));
    }
    Ok(())
}

fn finite(field: &str, v: Option<f32>) -> Result<(), String> {
    match v {
        Some(x) if !x.is_finite() => Err(format!("{field} must be a number")),
        _ => Ok(()),
    }
}

fn range(field: &str, v: Option<f32>, lo: f32, hi: f32, unit: &str) -> Result<(), String> {
    match v {
        Some(x) if !x.is_finite() || !(lo..=hi).contains(&x) => {
            Err(format!("{field} {x} is out of range: {lo}-{hi} {unit}"))
        }
        _ => Ok(()),
    }
}

fn page_from_one(op: &str, page: u32) -> Result<(), String> {
    if page == 0 {
        return Err(format!("{op} page 0: pages count from 1"));
    }
    Ok(())
}

fn pages_from_one(op: &str, pages: &[u32]) -> Result<(), String> {
    if pages.contains(&0) {
        return Err(format!("{op} pages: pages count from 1"));
    }
    Ok(())
}

fn columns_in(columns: Option<u8>) -> Result<(), String> {
    match columns {
        Some(c) if !(1..=63).contains(&c) => Err(format!("columns {c} is out of range: 1-63")),
        _ => Ok(()),
    }
}

fn check_frame_box(field: &str, b: &[f32; 4]) -> Result<(), String> {
    check_box(Some(b[0]), Some(b[1]), Some(b[2]), Some(b[3]))?;
    if b[2] < 18.0 || b[3] < 18.0 {
        return Err(format!(
            "{field}: [left, top, width, height] with width and height of at least 18 pt"
        ));
    }
    Ok(())
}

/// One background or cover look: colour, two-colour gradient or picture.
fn one_look(
    op: &str,
    color: Option<Color>,
    gradient: Option<&Gradient>,
    picture: Option<&str>,
) -> Result<(), String> {
    let given = [color.is_some(), gradient.is_some(), picture.is_some()]
        .iter()
        .filter(|x| **x)
        .count();
    if given != 1 {
        return Err(format!("{op}: give one of color, gradient or picture"));
    }
    if let Some(g) = gradient {
        two_stops(g)?;
    }
    if let Some(p) = picture {
        check_picture_path(&format!("{op} picture"), p)?;
    }
    Ok(())
}

/// Publisher's gradients: two colours, no transparency per stop.
fn two_stops(g: &Gradient) -> Result<(), String> {
    g.validate()?;
    if g.stops.len() != 2 || g.stops.iter().any(|s| s.transparency_pct.is_some()) {
        return Err(
            "Publisher's gradients have exactly two colours and no transparency per stop; give two stops"
                .into(),
        );
    }
    Ok(())
}

fn check_style(style: Option<&ShapeStyle>) -> Result<(), String> {
    let Some(s) = style else { return Ok(()) };
    s.validate()?;
    if let Some(g) = &s.gradient {
        two_stops(g)?;
    }
    if s.shadow.as_ref().is_some_and(|sh| sh.inner) {
        return Err("style shadow: Publisher has outer shadows only; leave inner out".into());
    }
    Ok(())
}

fn check_frame(frame: Option<&PubFrame>) -> Result<(), String> {
    let Some(f) = frame else { return Ok(()) };
    if let Some(m) = f.margins_pt
        && m.iter().any(|x| !x.is_finite() || !(0.0..=1000.0).contains(x))
    {
        return Err("frame margins_pt: four numbers 0-1000 pt [left, top, right, bottom]".into());
    }
    if f.anchor == Some(VerticalAlign::Justify) {
        return Err("frame anchor: top, center or bottom".into());
    }
    columns_in(f.columns)?;
    range("frame column_gap_pt", f.column_gap_pt, 0.0, 1000.0, "pt")
}

fn check_text_style(style: Option<&TextStyle>) -> Result<(), String> {
    let Some(t) = style else { return Ok(()) };
    non_empty("text_style font", t.font.as_deref())?;
    range("text_style size_pt", t.size_pt, 0.5, 999.9, "pt")?;
    range("text_style line_spacing", t.line_spacing, 0.25, 10.0, "lines")?;
    range("text_style space_before_pt", t.space_before_pt, 0.0, 1584.0, "pt")?;
    range("text_style space_after_pt", t.space_after_pt, 0.0, 1584.0, "pt")?;
    range(
        "text_style first_indent_pt",
        t.first_indent_pt,
        -1584.0,
        1584.0,
        "pt",
    )?;
    range(
        "text_style first_indent_chars",
        t.first_indent_chars,
        -20.0,
        20.0,
        "characters",
    )?;
    if t.first_indent_pt.is_some() && t.first_indent_chars.is_some() {
        return Err("text_style: give first_indent_pt or first_indent_chars, not both".into());
    }
    range("text_style tracking", t.tracking, 0.0, 6.0, "")?;
    range("text_style outline_pt", t.outline_pt, 0.0, 100.0, "pt")?;
    if let Some(g) = &t.glow {
        range("text_style glow radius_pt", Some(g.radius_pt), 0.0, 150.0, "pt")?;
        range(
            "text_style glow transparency_pct",
            g.transparency_pct,
            0.0,
            100.0,
            "%",
        )?;
    }
    if let Some(d) = t.drop_cap_lines
        && (d == 1 || d > 10)
    {
        return Err(format!(
            "text_style drop_cap_lines {d}: 2-10 lines, or 0 to remove it"
        ));
    }
    Ok(())
}

/// Whether text is mostly Chinese, Japanese or Korean (a book's labels follow it).
pub fn is_cjk(text: &str) -> bool {
    let (mut cjk, mut latin) = (0usize, 0usize);
    for c in text.chars() {
        if matches!(c as u32, 0x3040..=0x30FF | 0x3400..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF) {
            cjk += 1;
        } else if c.is_ascii_alphabetic() {
            latin += 1;
        }
    }
    cjk * 2 >= latin && cjk > 0
}

/// Text as Publisher stores it: paragraphs end in `\r`, blank lines between paragraphs dropped
/// when every paragraph is separated by one (the spacing comes from the style instead).
pub fn publisher_text(text: &str) -> String {
    let unix = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = unix.trim_matches('\n');
    let blank_separated = trimmed.contains("\n\n") && !trimmed.contains("\n\n\n");
    let paragraphs: Vec<&str> = if blank_separated {
        trimmed.split("\n\n").map(|p| p.trim_matches('\n')).collect()
    } else {
        trimmed.split('\n').collect()
    };
    paragraphs
        .iter()
        .map(|p| p.replace('\n', "\u{b}"))
        .collect::<Vec<_>>()
        .join("\r")
}

/// Where the page-number box sits: [left, top, width, height] in pt on a page of `w` × `h`.
pub fn number_box(place: NumberPlace, w: f32, h: f32) -> [f32; 4] {
    let (bw, bh) = (72.0f32.min(w / 3.0), 20.0f32.min(h / 10.0));
    let margin = (h * 0.04).clamp(10.0, 36.0);
    let side = (w * 0.08).clamp(10.0, 54.0);
    let top = match place {
        NumberPlace::TopCenter | NumberPlace::TopLeft | NumberPlace::TopRight => margin,
        _ => h - margin - bh,
    };
    let left = match place {
        NumberPlace::BottomLeft | NumberPlace::TopLeft => side,
        NumberPlace::BottomRight | NumberPlace::TopRight => w - side - bw,
        _ => (w - bw) / 2.0,
    };
    [left, top, bw, bh]
}

/// How a picture of `w0` × `h0` pt fills a box of `w` × `h`: its scaled size and the crop
/// [left, top, right, bottom] in pt of the original, centred.
pub fn cover_crop(w0: f32, h0: f32, w: f32, h: f32) -> Option<((f32, f32), [f32; 4])> {
    if !(w0 > 0.0 && h0 > 0.0 && w > 0.0 && h > 0.0) {
        return None;
    }
    let s = (w / w0).max(h / h0);
    let extra_w = (w0 * s - w) / s;
    let extra_h = (h0 * s - h) / s;
    Some((
        (w0 * s, h0 * s),
        [extra_w / 2.0, extra_h / 2.0, extra_w / 2.0, extra_h / 2.0],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn op(v: serde_json::Value) -> PubOp {
        serde_json::from_value(v).unwrap_or_else(|e| panic!("parse: {e}"))
    }

    #[test]
    fn papers_have_their_sizes_and_names() {
        let (w, h) = Paper::A4.size_pt();
        assert!((w - 595.3).abs() < 0.1 && (h - 841.9).abs() < 0.1, "{w} {h}");
        let p: Paper = serde_json::from_value(json!("32开")).expect("alias");
        assert_eq!(p, Paper::K32);
        assert!(serde_json::from_value::<Paper>(json!("a0")).is_err());
    }

    #[test]
    fn operations_parse_and_check() {
        let shape = op(
            json!({"op":"add_shape","page":1,"shape":"triangle","left_pt":10,"top_pt":10,"width_pt":100,"height_pt":80,
            "style":{"gradient":{"stops":[{"color":"#F4B183","position_pct":0},{"color":"#C55A11","position_pct":100}],"angle_deg":45},"shadow":{"blur_pt":6,"offset_y_pt":3}}}),
        );
        assert_eq!(shape.validate(), Ok(()));
        let three = op(
            json!({"op":"add_shape","shape":"oval","left_pt":0,"top_pt":0,"width_pt":10,"height_pt":10,
            "style":{"gradient":{"stops":[{"color":"red","position_pct":0},{"color":"blue","position_pct":50},{"color":"green","position_pct":100}]}}}),
        );
        assert!(three.validate().unwrap_err().contains("two colours"));
        let inner = op(
            json!({"op":"add_shape","shape":"oval","left_pt":0,"top_pt":0,"width_pt":10,"height_pt":10,"style":{"shadow":{"inner":true}}}),
        );
        assert!(inner.validate().unwrap_err().contains("outer"));
        assert!(serde_json::from_value::<PubOp>(json!({"op":"add_shape","shape":"oval","left_pt":0,"top_pt":0,"width_pt":10,"height_pt":10,"colour":"red"})).is_err());
        let bg = op(json!({"op":"background","all":true,"color":"#102030"}));
        assert_eq!(bg.validate(), Ok(()));
        let both = op(json!({"op":"background","pages":[1],"all":true,"color":"#102030"}));
        assert!(both.validate().is_err());
        let fmt = op(
            json!({"op":"format_text","shape":"标题","part":{"chars":[1,2]},"text_style":{"size_pt":60,"color":"#D4AF37"}}),
        );
        assert_eq!(fmt.validate(), Ok(()));
        let nothing = op(json!({"op":"format_text","shape":"标题","text_style":{}}));
        assert!(nothing.validate().is_err());
        let two_parts = op(
            json!({"op":"format_text","shape":"x","part":{"chars":[1,2],"find":"a"},"text_style":{"bold":true}}),
        );
        assert!(two_parts.validate().is_err());
        let art = op(json!({"op":"word_art","text":"ORIGAMI","preset":30,"left_pt":0,"top_pt":0}));
        assert!(art.validate().unwrap_err().contains("0-29"));
        let pic = op(
            json!({"op":"picture","path":"C:\\a\\b.png","left_pt":0,"top_pt":0,"width_pt":100,"height_pt":100,"crop_pt":[1,1,1,1]}),
        );
        assert!(pic.validate().is_err());
        let del = op(json!({"op":"format_shape","shape":"x","delete":true,"left_pt":3}));
        assert!(del.validate().is_err());
        let flow = op(json!({"op":"flow_text","text":"long","frame_pt":[54,54,300,500],"columns":2}));
        assert_eq!(flow.validate(), Ok(()));
        let book = op(
            json!({"op":"book","title":"雨巷","chapters":[{"title":"第一章","text":"……"}],"paper":"32开"}),
        );
        assert_eq!(book.validate(), Ok(()));
        let no_text = op(json!({"op":"book","title":"雨巷","chapters":[{"title":"第一章","text":" "}]}));
        assert!(no_text.validate().is_err());
    }

    #[test]
    fn a_batch_names_the_operation_that_fails() {
        let ops: Vec<PubOp> = serde_json::from_value(json!([
            {"op":"add_pages","count":2},
            {"op":"ignore_master","pages":[0]}
        ]))
        .expect("parse");
        let e = validate_batch(&ops).unwrap_err();
        assert!(e.starts_with("ops[2] (ignore_master)"), "{e}");
        assert!(validate_batch(&[]).is_err());
    }

    #[test]
    fn text_becomes_publisher_paragraphs() {
        assert_eq!(publisher_text("a\nb\n"), "a\rb");
        assert_eq!(publisher_text("one\n\ntwo\r\n\r\nthree"), "one\rtwo\rthree");
        assert_eq!(publisher_text("x\n\n\ny"), "x\r\r\ry");
        assert!(is_cjk("第一章 雨夜"));
        assert!(!is_cjk("Chapter One"));
    }

    #[test]
    fn page_numbers_and_cover_crops_land_inside_the_page() {
        let [l, t, w, h] = number_box(NumberPlace::BottomCenter, 420.0, 595.0);
        assert!((l + w / 2.0 - 210.0).abs() < 0.01 && t + h < 595.0 && t > 500.0);
        let [l, ..] = number_box(NumberPlace::TopRight, 420.0, 595.0);
        assert!(l > 300.0);
        let ((w, h), crop) = cover_crop(300.0, 150.0, 200.0, 200.0).expect("crop");
        assert!((h - 200.0).abs() < 0.01 && (w - 400.0).abs() < 0.01);
        assert!((crop[0] - 75.0).abs() < 0.01 && crop[1].abs() < 0.01, "{crop:?}");
        assert!(cover_crop(0.0, 1.0, 1.0, 1.0).is_none());
    }
}
