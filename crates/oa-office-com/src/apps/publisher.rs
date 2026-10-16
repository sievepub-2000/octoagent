//! `publisher.*`: Publisher through its object model (`Publisher.Application`).
//!
//! Microsoft is retiring Publisher: Microsoft 365 stops including it in October 2026 and
//! Publisher 2021 / LTSC support ends the same month. The tool set is therefore deliberately
//! small — create or open a publication, read its text, add text boxes, pictures and pages, export
//! to PDF/XPS (the migration path Microsoft recommends) and save.
//!
//! 2026-10-04: enough to finish a publication without the mouse — list the shapes of a page,
//! replace a text box's text, format it (font, size, bold, italic, colour, alignment), move or
//! resize any shape, delete one. Shapes are named as `publisher.read` / `publisher.list_shapes`
//! report them ("Text Box 2"). Each change is one Publisher undo step.

use oa_office::format_caps::{self, PUBLISHER};
use oa_office::{Alignment, Color, OfficeError, ParagraphFormat, Position, TextFormat};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Done, Spec, args, cap, check_of, check_path, count_in, edit, ok, read, save, schema_of};
use crate::dispatch::{Arg, Dispatch};

/// `PbTextOrientation.pbTextOrientationHorizontal`
const PB_HORIZONTAL: i32 = 1;
/// `PbFixedFormatType`: XPS, PDF.
const PB_FIXED_XPS: i32 = 1;
const PB_FIXED_PDF: i32 = 2;
/// Office tristate true / false.
const MSO_TRUE: i32 = -1;
const MSO_FALSE: i32 = 0;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewArgs {}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenArgs {
    /// Absolute path of a .pub file.
    path: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadArgs {
    /// Most characters of text, 200-100000 (default 20000).
    #[serde(default)]
    #[schemars(range(min = 200, max = 100_000))]
    max_chars: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TextArgs {
    /// Page number, 1 = first (default 1).
    #[serde(default)]
    page: Option<u32>,
    text: String,
    /// Position and size in points (72 pt = 1 inch) from the top-left of the page.
    #[serde(default)]
    left: Option<f64>,
    #[serde(default)]
    top: Option<f64>,
    #[serde(default)]
    width: Option<f64>,
    #[serde(default)]
    height: Option<f64>,
    /// Font size in points, 0.5-999.9.
    #[serde(default)]
    #[schemars(range(min = 0.5, max = 999.9))]
    font_size: Option<f64>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PictureArgs {
    /// Page number, 1 = first (default 1).
    #[serde(default)]
    page: Option<u32>,
    /// Absolute path of the picture file.
    path: String,
    /// Position in points from the top-left of the page; width in points (height keeps the ratio).
    #[serde(default)]
    left: Option<f64>,
    #[serde(default)]
    top: Option<f64>,
    #[serde(default)]
    width: Option<f64>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageArgs {
    /// Insert after this page number (1-based) or "end" (the default).
    #[serde(default)]
    after: Option<Position>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportArgs {
    /// Absolute path ending in .pdf or .xps.
    path: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveArgs {
    /// Absolute .pub path to save as; leave out to save in place.
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShapesArgs {
    /// Page number, 1 = first (default 1).
    #[serde(default)]
    page: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetTextArgs {
    #[serde(default)]
    page: Option<u32>,
    /// Shape name, as publisher.read or publisher.list_shapes report it.
    shape: String,
    text: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormatTextArgs {
    #[serde(default)]
    page: Option<u32>,
    shape: String,
    /// Font name.
    #[serde(default)]
    font: Option<String>,
    /// Font size in points, 0.5-999.9.
    #[serde(default)]
    #[schemars(range(min = 0.5, max = 999.9))]
    size: Option<f64>,
    /// Bold on or off.
    #[serde(default)]
    bold: Option<bool>,
    /// Italic on or off.
    #[serde(default)]
    italic: Option<bool>,
    /// Text colour: #RRGGBB, #RGB or a colour name.
    #[serde(default)]
    color: Option<Color>,
    /// left, center, right or justify.
    #[serde(default)]
    align: Option<Alignment>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArrangeArgs {
    #[serde(default)]
    page: Option<u32>,
    shape: String,
    /// New position and size in points from the top-left of the page.
    #[serde(default)]
    left: Option<f64>,
    #[serde(default)]
    top: Option<f64>,
    #[serde(default)]
    width: Option<f64>,
    #[serde(default)]
    height: Option<f64>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteArgs {
    #[serde(default)]
    page: Option<u32>,
    shape: String,
}

pub(crate) static SPECS: &[Spec] = &[
    Spec {
        name: "publisher.new",
        description: "Create a new blank Publisher publication and show it; the other publisher.* tools then work on it. Example: {}",
        schema: schema_of::<NewArgs>,
        check: check_of::<NewArgs>,
        risk: edit,
        title: "Creating a Publisher publication",
        run: new,
        untrusted: false,
    },
    Spec {
        name: "publisher.open",
        description: "Open a Publisher (.pub) file and make it the active publication. Example: {\"path\":\"C:\\\\Users\\\\me\\\\Documents\\\\flyer.pub\"}",
        schema: schema_of::<OpenArgs>,
        check: check_of::<OpenArgs>,
        risk: read,
        title: "Opening a Publisher file",
        run: open,
        untrusted: false,
    },
    Spec {
        name: "publisher.read",
        description: "Read the active Publisher publication: page count and, per page, the text of each text box with its shape name and position. Example: {}",
        schema: schema_of::<ReadArgs>,
        check: check_of::<ReadArgs>,
        risk: read,
        title: "Reading a Publisher publication",
        run: read_doc,
        untrusted: false,
    },
    Spec {
        name: "publisher.add_text",
        description: "Add a text box to a page of the active Publisher publication (position and size in points from the top-left). Example: {\"page\":1,\"text\":\"Summer Sale\",\"left\":72,\"top\":72,\"width\":400,\"height\":60,\"font_size\":36}",
        schema: schema_of::<TextArgs>,
        check: check_of::<TextArgs>,
        risk: edit,
        title: "Adding text in Publisher",
        run: add_text,
        untrusted: false,
    },
    Spec {
        name: "publisher.add_picture",
        description: "Place a picture file on a page of the active Publisher publication (embedded, not linked). Example: {\"page\":1,\"path\":\"C:\\\\pics\\\\logo.png\",\"left\":72,\"top\":150,\"width\":200}",
        schema: schema_of::<PictureArgs>,
        check: check_of::<PictureArgs>,
        risk: edit,
        title: "Adding a picture in Publisher",
        run: add_picture,
        untrusted: false,
    },
    Spec {
        name: "publisher.add_page",
        description: "Add an empty page to the active Publisher publication. Example: {\"after\":1}",
        schema: schema_of::<PageArgs>,
        check: check_of::<PageArgs>,
        risk: edit,
        title: "Adding a Publisher page",
        run: add_page,
        untrusted: false,
    },
    Spec {
        name: "publisher.edit",
        description: "Many changes to the active Publisher publication in one call and one undo step (all undone if one fails): page_setup, add_pages, delete_pages, background, add_shape, add_text_box, add_freeform, word_art, picture, format_text, set_text, format_shape, flow_text, page_numbers, ignore_master, book (cover to back cover). Pages from 1; pt from the page's top-left. See skills poster-design, book-production. Example: {\"ops\":[{\"op\":\"page_setup\",\"paper\":\"a3\"},{\"op\":\"add_text_box\",\"page\":1,\"text\":\"夜航\",\"left_pt\":60,\"top_pt\":120,\"width_pt\":720,\"height_pt\":160,\"text_style\":{\"size_pt\":120}}]}",
        schema: schema_of::<super::publisher_edit::EditArgs>,
        check: super::publisher_edit::check,
        risk: edit,
        title: "Editing a Publisher publication",
        run: super::publisher_edit::run,
        untrusted: false,
    },
    Spec {
        name: "publisher.list_shapes",
        description: "List every shape on a page of the active Publisher publication — text boxes, pictures, autoshapes: name, kind, position and size in points, and the start of its text. Example: {\"page\":1}",
        schema: schema_of::<ShapesArgs>,
        check: check_of::<ShapesArgs>,
        risk: read,
        title: "Reading Publisher shapes",
        run: list_shapes,
        untrusted: false,
    },
    Spec {
        name: "publisher.set_text",
        description: "Replace the text of a text box of the active Publisher publication (named as publisher.read reports it); its formatting stays. Example: {\"page\":1,\"shape\":\"Text Box 2\",\"text\":\"Autumn Sale\"}",
        schema: schema_of::<SetTextArgs>,
        check: check_of::<SetTextArgs>,
        risk: edit,
        title: "Changing Publisher text",
        run: set_text,
        untrusted: false,
    },
    Spec {
        name: "publisher.format_text",
        description: "Format all text of a text box of the active Publisher publication: font, size (pt), bold, italic, colour (#RRGGBB), alignment (left / center / right / justify). Only the given fields change. Example: {\"page\":1,\"shape\":\"Text Box 2\",\"font\":\"Microsoft YaHei\",\"size\":40,\"bold\":true,\"color\":\"#C00000\",\"align\":\"center\"}",
        schema: schema_of::<FormatTextArgs>,
        check: check_of::<FormatTextArgs>,
        risk: edit,
        title: "Formatting Publisher text",
        run: format_text,
        untrusted: false,
    },
    Spec {
        name: "publisher.arrange_shape",
        description: "Move or resize a shape (text box, picture …) of the active Publisher publication; position and size in points from the top-left of the page. Example: {\"page\":1,\"shape\":\"Picture 3\",\"left\":72,\"top\":200,\"width\":240}",
        schema: schema_of::<ArrangeArgs>,
        check: check_of::<ArrangeArgs>,
        risk: edit,
        title: "Arranging a Publisher shape",
        run: arrange_shape,
        untrusted: false,
    },
    Spec {
        name: "publisher.delete_shape",
        description: "Delete a shape from a page of the active Publisher publication. Example: {\"page\":1,\"shape\":\"Text Box 4\"}",
        schema: schema_of::<DeleteArgs>,
        check: check_of::<DeleteArgs>,
        risk: edit,
        title: "Deleting a Publisher shape",
        run: delete_shape,
        untrusted: false,
    },
    Spec {
        name: "publisher.export",
        description: "Export the active Publisher publication to PDF or XPS (by the path's extension) — also the way to keep publications usable after Publisher's retirement. Example: {\"path\":\"C:\\\\Users\\\\me\\\\Documents\\\\flyer.pdf\"}",
        schema: schema_of::<ExportArgs>,
        check: check_of::<ExportArgs>,
        risk: save,
        title: "Exporting from Publisher",
        run: export,
        untrusted: false,
    },
    Spec {
        name: "publisher.save",
        description: "Save the active Publisher publication, in place or as a new .pub file. Example: {\"path\":\"C:\\\\Users\\\\me\\\\Documents\\\\flyer.pub\"}",
        schema: schema_of::<SaveArgs>,
        check: check_of::<SaveArgs>,
        risk: save,
        title: "Saving a Publisher publication",
        run: save_doc,
        untrusted: false,
    },
];

pub(super) fn active(app: &Dispatch) -> Result<Dispatch, OfficeError> {
    app.obj("ActiveDocument").map_err(|_| {
        OfficeError::InvalidArgument(
            "no Publisher publication is open; call publisher.new or publisher.open first".into(),
        )
    })
}

fn show(doc: &Dispatch) {
    if let Ok(w) = doc.obj("ActiveWindow") {
        let _ = w.put("Visible", Arg::Bool(true));
    }
}

pub(super) fn page(doc: &Dispatch, n: Option<u32>) -> Result<Dispatch, OfficeError> {
    let pages = doc.obj("Pages")?;
    let count = pages.int("Count")?;
    let n = i64::from(n.unwrap_or(1));
    if n < 1 || n > count {
        return Err(OfficeError::InvalidArgument(format!(
            "page {n} does not exist (the publication has {count})"
        )));
    }
    pages
        .call("Item", &[Arg::I32(i32::try_from(n).unwrap_or(1))])?
        .object("Page")
}

fn new(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let _: NewArgs = args(v)?;
    create_blank(app)?;
    let doc = active(app)?;
    Ok(Done::new(ok(&[(
        "pages",
        json!(doc.obj("Pages")?.int("Count")?),
    )])))
}

fn open(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: OpenArgs = args(v)?;
    let path = check_path(&a.path, &["pub"])?;
    // Open(Filename, ReadOnly, AddToRecentFiles, SaveChanges)
    let doc = app
        .call("Open", &[Arg::Str(&path), Arg::Bool(false), Arg::Bool(true)])?
        .object("Open")?;
    show(&doc);
    Ok(Done::new(ok(&[
        ("name", json!(doc.string("Name").unwrap_or_default())),
        ("pages", json!(doc.obj("Pages")?.int("Count")?)),
    ])))
}

pub(super) fn read_doc(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ReadArgs = args(v)?;
    let budget = count_in("max_chars", a.max_chars, 20_000, 200, 100_000)? as usize;
    let doc = active(app)?;
    let pages = doc.obj("Pages")?;
    let mut out = Vec::new();
    let mut used = 0usize;
    let mut truncated = false;
    'pages: for p in 1..=pages.int("Count")? {
        let page = pages
            .call("Item", &[Arg::I32(i32::try_from(p).unwrap_or(1))])?
            .object("Page")?;
        let shapes = page.obj("Shapes")?;
        let mut boxes = Vec::new();
        for s in 1..=shapes.int("Count")? {
            let Some(shape) = super::item(&shapes, Arg::I32(i32::try_from(s).unwrap_or(1)))? else {
                continue;
            };
            if shape.int("HasTextFrame").unwrap_or(0) != i64::from(MSO_TRUE) {
                continue;
            }
            let text = shape
                .obj("TextFrame")
                .and_then(|t| t.obj("TextRange"))
                .and_then(|r| r.string("Text"))
                .unwrap_or_default();
            if text.trim().is_empty() {
                continue;
            }
            let (text, cut) = cap(&text, budget.saturating_sub(used));
            used += text.chars().count();
            boxes.push(json!({
                "shape": shape.string("Name").unwrap_or_default(),
                "left": shape.val("Left").unwrap_or(Value::Null),
                "top": shape.val("Top").unwrap_or(Value::Null),
                "text": text,
            }));
            if cut || used >= budget {
                truncated = true;
                out.push(json!({"page": p, "text_boxes": boxes}));
                break 'pages;
            }
        }
        out.push(json!({"page": p, "text_boxes": boxes}));
    }
    Ok(Done::new(json!({
        "name": doc.string("Name").unwrap_or_default(),
        "pages": out,
        "truncated": truncated,
    })))
}

pub(super) fn add_text(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: TextArgs = args(v)?;
    if let Some(size) = a.font_size {
        // Refused before the box is drawn, not clamped after it exists.
        format_caps::check_size(size as f32, &PUBLISHER)?;
    }
    let doc = active(app)?;
    let page = page(&doc, a.page)?;
    // AddTextbox(Orientation, Left, Top, Width, Height)
    let shape = page
        .obj("Shapes")?
        .call(
            "AddTextbox",
            &[
                Arg::I32(PB_HORIZONTAL),
                Arg::F64(a.left.unwrap_or(72.0)),
                Arg::F64(a.top.unwrap_or(72.0)),
                Arg::F64(a.width.unwrap_or(300.0)),
                Arg::F64(a.height.unwrap_or(50.0)),
            ],
        )?
        .object("AddTextbox")?;
    let range = shape.obj("TextFrame")?.obj("TextRange")?;
    range.put("Text", Arg::Str(&a.text))?;
    if let Some(size) = a.font_size {
        range.obj("Font")?.put("Size", Arg::F64(size))?;
    }
    Ok(Done::new(ok(&[(
        "shape",
        json!(shape.string("Name").unwrap_or_default()),
    )])))
}

fn add_picture(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: PictureArgs = args(v)?;
    let path = check_path(
        &a.path,
        &[
            "png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "emf", "wmf", "svg",
        ],
    )?;
    if !std::path::Path::new(&path).is_file() {
        return Err(OfficeError::InvalidArgument(format!("no picture at {path}")));
    }
    let doc = active(app)?;
    let page = page(&doc, a.page)?;
    let width = a.width.map_or(Arg::Missing, Arg::F64);
    // AddPicture(Filename, LinkToFile, SaveWithDocument, Left, Top, [Width], [Height])
    let shape = page
        .obj("Shapes")?
        .call(
            "AddPicture",
            &[
                Arg::Str(&path),
                Arg::I32(MSO_FALSE),
                Arg::I32(MSO_TRUE),
                Arg::F64(a.left.unwrap_or(72.0)),
                Arg::F64(a.top.unwrap_or(72.0)),
                width,
            ],
        )?
        .object("AddPicture")?;
    Ok(Done::new(ok(&[(
        "shape",
        json!(shape.string("Name").unwrap_or_default()),
    )])))
}

pub(super) fn add_page(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: PageArgs = args(v)?;
    let doc = active(app)?;
    let pages = doc.obj("Pages")?;
    let count = pages.int("Count")?;
    let (after, warning) = page_after(a.after, count)?;
    // Add(Count, After)
    pages.call("Add", &[Arg::I32(1), Arg::I32(i32::try_from(after).unwrap_or(1))])?;
    let mut fields = vec![("pages", json!(count + 1)), ("new_page", json!(after + 1))];
    if let Some(w) = warning {
        fields.push(("warnings", json!([w])));
    }
    Ok(Done::new(ok(&fields)))
}

/// The page a new page goes after: `"end"` (or nothing) is the last page; a number past the end
/// still means the end, as it did before `"end"` existed, with a warning; 0 is refused.
pub(super) fn page_after(after: Option<Position>, count: i64) -> Result<(i64, Option<String>), OfficeError> {
    let last = count.max(1);
    match after {
        None | Some(Position::End) => Ok((last, None)),
        Some(Position::Index(0)) => Err(OfficeError::InvalidArgument(format!(
            "after 0: pages count from 1; give 1-{last} or \"end\""
        ))),
        Some(Position::Index(n)) if i64::from(n) > last => Ok((
            last,
            Some(format!(
                "after {n} is past the last page ({last}); the page was added at the end - write \"after\":\"end\" for that"
            )),
        )),
        Some(Position::Index(n)) => Ok((i64::from(n), None)),
    }
}

pub(super) fn export(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ExportArgs = args(v)?;
    let path = check_path(&a.path, &["pdf", "xps"])?;
    let format = if path.to_ascii_lowercase().ends_with(".xps") {
        PB_FIXED_XPS
    } else {
        PB_FIXED_PDF
    };
    // ExportAsFixedFormat(Format, Filename, …)
    active(app)?.call("ExportAsFixedFormat", &[Arg::I32(format), Arg::Str(&path)])?;
    Ok(Done::new(ok(&[("path", json!(path))])))
}

pub(super) fn save_doc(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: SaveArgs = args(v)?;
    let doc = active(app)?;
    match a.path.as_deref() {
        Some(p) => {
            let path = check_path(p, &["pub"])?;
            doc.call("SaveAs", &[Arg::Str(&path)])?;
        }
        None => {
            if doc.string("FullName").unwrap_or_default().is_empty()
                || doc.string("Path").unwrap_or_default().is_empty()
            {
                return Err(OfficeError::InvalidArgument(
                    "the publication was never saved; give a path".into(),
                ));
            }
            doc.call("Save", &[])?;
        }
    }
    Ok(Done::new(ok(&[(
        "path",
        json!(doc.string("FullName").unwrap_or_default()),
    )])))
}

/// A new blank publication, shown (tile and `publisher.new`).
pub(crate) fn create_blank(app: &Dispatch) -> Result<String, OfficeError> {
    let doc = app.call("NewDocument", &[])?.object("NewDocument")?;
    show(&doc);
    Ok(doc.string("Name").unwrap_or_default())
}

/// `PbParagraphAlignmentType` of an alignment (from MSPUB.TLB: left 0, center 1, right 2,
/// distribute 4, justified 6). Until 2026-10-17 this was off by one — "center" right-aligned.
pub(super) fn alignment(align: Alignment) -> i32 {
    match align {
        Alignment::Left => 0,
        Alignment::Center => 1,
        Alignment::Right => 2,
        Alignment::Distribute => 4,
        Alignment::Justify => 6,
    }
}

/// The shape named `name` on page `n` (1 = first).
pub(super) fn shape_named(doc: &Dispatch, n: Option<u32>, name: &str) -> Result<Dispatch, OfficeError> {
    let page = page(doc, n)?;
    page.obj("Shapes")?
        .call("Item", &[Arg::Str(name)])
        .and_then(|s| s.object("Shape"))
        .map_err(|_| {
            OfficeError::InvalidArgument(format!(
                "no shape named '{name}' on page {}; publisher.list_shapes lists them",
                n.unwrap_or(1)
            ))
        })
}

fn text_range(shape: &Dispatch, name: &str) -> Result<Dispatch, OfficeError> {
    if shape.int("HasTextFrame").unwrap_or(0) != i64::from(MSO_TRUE) {
        return Err(OfficeError::InvalidArgument(format!(
            "shape '{name}' holds no text"
        )));
    }
    shape.obj("TextFrame")?.obj("TextRange")
}

/// Runs `f` as one Publisher undo step (`BeginCustomUndoAction`, Publisher 2007+).
fn undo_step<T>(
    doc: &Dispatch,
    label: &str,
    f: impl FnOnce() -> Result<T, OfficeError>,
) -> Result<T, OfficeError> {
    let began = doc.call("BeginCustomUndoAction", &[Arg::Str(label)]).is_ok();
    let result = f();
    if began {
        let _ = doc.call("EndCustomUndoAction", &[]);
    }
    result
}

pub(super) fn list_shapes(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ShapesArgs = args(v)?;
    let doc = active(app)?;
    let shapes = page(&doc, a.page)?.obj("Shapes")?;
    let mut rows = Vec::new();
    for i in 1..=shapes.int("Count")? {
        let Some(shape) = super::item(&shapes, Arg::I32(i32::try_from(i).unwrap_or(1)))? else {
            continue;
        };
        let has_text = shape.int("HasTextFrame").unwrap_or(0) == i64::from(MSO_TRUE);
        let text = if has_text {
            shape
                .obj("TextFrame")
                .and_then(|t| t.obj("TextRange"))
                .and_then(|r| r.string("Text"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let (text, _) = cap(text.trim(), 120);
        // PbShapeType (MSPUB.TLB): 1 autoshape, 5 freeform, 6 group, 9 line, 13 picture,
        // 15 WordArt, 17 text frame, 18 table.
        let kind = match shape.int("Type").unwrap_or(0) {
            13 | 11 => "picture",
            17 => "text box",
            1 => "autoshape",
            5 => "freeform",
            6 => "group",
            9 => "line",
            15 => "word art",
            18 => "table",
            _ if has_text => "text box",
            _ => "other",
        };
        rows.push(json!({
            "shape": shape.string("Name").unwrap_or_default(),
            "kind": kind,
            "left": shape.val("Left").unwrap_or(Value::Null),
            "top": shape.val("Top").unwrap_or(Value::Null),
            "width": shape.val("Width").unwrap_or(Value::Null),
            "height": shape.val("Height").unwrap_or(Value::Null),
            "text": text,
        }));
    }
    let n = rows.len();
    Ok(Done::counted(
        json!({ "page": a.page.unwrap_or(1), "shapes": rows }),
        n,
    ))
}

pub(super) fn set_text(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: SetTextArgs = args(v)?;
    let doc = active(app)?;
    let shape = shape_named(&doc, a.page, &a.shape)?;
    let range = text_range(&shape, &a.shape)?;
    undo_step(&doc, "OctoAgent: change text", || {
        range.put("Text", Arg::Str(&a.text))
    })?;
    Ok(Done::new(ok(&[("shape", json!(a.shape))])))
}

pub(super) fn format_text(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: FormatTextArgs = args(v)?;
    // Checked before anything changes, against the table every program's formatting uses: a
    // size outside 0.5-999.9 pt is refused (it used to be clamped), distribute is refused.
    let text = TextFormat {
        font: a.font.clone(),
        size: a.size.map(|s| s as f32),
        bold: a.bold,
        italic: a.italic,
        color: a.color,
        ..TextFormat::default()
    };
    let paragraph = ParagraphFormat {
        alignment: a.align,
        ..ParagraphFormat::default()
    };
    format_caps::check(Some(&text), Some(&paragraph), &PUBLISHER)?;
    let color = a.color;
    let align = a.align.map(alignment);
    if a.font.is_none()
        && a.size.is_none()
        && a.bold.is_none()
        && a.italic.is_none()
        && color.is_none()
        && align.is_none()
    {
        return Err(OfficeError::InvalidArgument(
            "give at least one field to change".into(),
        ));
    }
    let doc = active(app)?;
    let shape = shape_named(&doc, a.page, &a.shape)?;
    let range = text_range(&shape, &a.shape)?;
    let tri = |on: bool| if on { MSO_TRUE } else { MSO_FALSE };
    undo_step(&doc, "OctoAgent: format text", || {
        let font = range.obj("Font")?;
        if let Some(name) = a.font.as_deref() {
            font.put("Name", Arg::Str(name))?;
        }
        if let Some(size) = a.size {
            font.put("Size", Arg::F64(size))?;
        }
        if let Some(b) = a.bold {
            font.put("Bold", Arg::I32(tri(b)))?;
        }
        if let Some(i) = a.italic {
            font.put("Italic", Arg::I32(tri(i)))?;
        }
        if let Some(color) = color {
            // ColorFormat.RGB is a Windows COLORREF: red in the low byte.
            font.obj("Color")?.put("RGB", Arg::I32(color.bgr()))?;
        }
        if let Some(al) = align {
            range.obj("ParagraphFormat")?.put("Alignment", Arg::I32(al))?;
        }
        Ok(())
    })?;
    Ok(Done::new(ok(&[("shape", json!(a.shape))])))
}

pub(super) fn arrange_shape(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ArrangeArgs = args(v)?;
    let moves = [
        ("Left", a.left),
        ("Top", a.top),
        ("Width", a.width),
        ("Height", a.height),
    ];
    if moves.iter().all(|(_, v)| v.is_none()) {
        return Err(OfficeError::InvalidArgument(
            "give left, top, width or height".into(),
        ));
    }
    if [a.width, a.height].into_iter().flatten().any(|v| v <= 0.0) {
        return Err(OfficeError::InvalidArgument(
            "width and height must be positive".into(),
        ));
    }
    let doc = active(app)?;
    let shape = shape_named(&doc, a.page, &a.shape)?;
    undo_step(&doc, "OctoAgent: arrange shape", || {
        for (prop, value) in moves {
            if let Some(value) = value {
                shape.put(prop, Arg::F64(value))?;
            }
        }
        Ok(())
    })?;
    Ok(Done::new(ok(&[
        ("shape", json!(a.shape)),
        ("left", shape.val("Left").unwrap_or(Value::Null)),
        ("top", shape.val("Top").unwrap_or(Value::Null)),
        ("width", shape.val("Width").unwrap_or(Value::Null)),
        ("height", shape.val("Height").unwrap_or(Value::Null)),
    ])))
}

pub(super) fn delete_shape(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: DeleteArgs = args(v)?;
    let doc = active(app)?;
    let shape = shape_named(&doc, a.page, &a.shape)?;
    undo_step(&doc, "OctoAgent: delete shape", || {
        shape.call("Delete", &[]).map(|_| ())
    })?;
    Ok(Done::new(ok(&[("deleted", json!(a.shape))])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_go_after_a_page_or_at_the_end_and_zero_is_refused() {
        assert_eq!(page_after(None, 4).ok(), Some((4, None)));
        assert_eq!(page_after(Some(Position::End), 4).ok(), Some((4, None)));
        assert_eq!(page_after(Some(Position::Index(2)), 4).ok(), Some((2, None)));
        let (after, warning) = page_after(Some(Position::Index(9)), 4).expect("deprecated, still works");
        assert_eq!(after, 4);
        assert!(warning.is_some_and(|w| w.contains("\"after\":\"end\"")));
        assert!(page_after(Some(Position::Index(0)), 4).is_err());
    }

    #[test]
    fn format_text_arguments_take_typed_colours_and_alignments() {
        let a: FormatTextArgs = args(&json!({
            "shape": "Text Box 2", "color": "深红", "align": "centre", "size": 40
        }))
        .expect("parse");
        assert_eq!(a.color.map(Color::hex).as_deref(), Some("#C00000"));
        assert_eq!(a.align.map(alignment), Some(1), "pbParagraphAlignmentCenter");
        assert!(args::<FormatTextArgs>(&json!({ "shape": "x", "align": "middle" })).is_err());
        assert!(
            format_caps::check_size(1200.0, &PUBLISHER).is_err(),
            "1200 pt is refused, not clamped"
        );
    }
}
