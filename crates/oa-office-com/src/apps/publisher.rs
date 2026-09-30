//! `publisher.*`: Publisher through its object model (`Publisher.Application`).
//!
//! Microsoft is retiring Publisher: Microsoft 365 stops including it in October 2026 and
//! Publisher 2021 / LTSC support ends the same month. The tool set is therefore deliberately
//! small — create or open a publication, read its text, add text boxes, pictures and pages, export
//! to PDF/XPS (the migration path Microsoft recommends) and save.

use oa_office::OfficeError;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Done, Spec, args, cap, check_path, edit, ok, read, save, schema_of};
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
    /// Most characters of text (default 20000).
    #[serde(default)]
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
    /// Font size in points.
    #[serde(default)]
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
    /// Insert after this page number (default: at the end).
    #[serde(default)]
    after: Option<u32>,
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

pub(crate) static SPECS: &[Spec] = &[
    Spec {
        name: "publisher.new",
        description: "Create a new blank Publisher publication and show it; the other publisher.* tools then work on it. Example: {}",
        schema: schema_of::<NewArgs>,
        risk: edit,
        title: "Creating a Publisher publication",
        run: new,
        untrusted: false,
    },
    Spec {
        name: "publisher.open",
        description: "Open a Publisher (.pub) file and make it the active publication. Example: {\"path\":\"C:\\\\Users\\\\me\\\\Documents\\\\flyer.pub\"}",
        schema: schema_of::<OpenArgs>,
        risk: read,
        title: "Opening a Publisher file",
        run: open,
        untrusted: false,
    },
    Spec {
        name: "publisher.read",
        description: "Read the active Publisher publication: page count and, per page, the text of each text box with its shape name and position. Example: {}",
        schema: schema_of::<ReadArgs>,
        risk: read,
        title: "Reading a Publisher publication",
        run: read_doc,
        untrusted: false,
    },
    Spec {
        name: "publisher.add_text",
        description: "Add a text box to a page of the active Publisher publication (position and size in points from the top-left). Example: {\"page\":1,\"text\":\"Summer Sale\",\"left\":72,\"top\":72,\"width\":400,\"height\":60,\"font_size\":36}",
        schema: schema_of::<TextArgs>,
        risk: edit,
        title: "Adding text in Publisher",
        run: add_text,
        untrusted: false,
    },
    Spec {
        name: "publisher.add_picture",
        description: "Place a picture file on a page of the active Publisher publication (embedded, not linked). Example: {\"page\":1,\"path\":\"C:\\\\pics\\\\logo.png\",\"left\":72,\"top\":150,\"width\":200}",
        schema: schema_of::<PictureArgs>,
        risk: edit,
        title: "Adding a picture in Publisher",
        run: add_picture,
        untrusted: false,
    },
    Spec {
        name: "publisher.add_page",
        description: "Add an empty page to the active Publisher publication. Example: {\"after\":1}",
        schema: schema_of::<PageArgs>,
        risk: edit,
        title: "Adding a Publisher page",
        run: add_page,
        untrusted: false,
    },
    Spec {
        name: "publisher.export",
        description: "Export the active Publisher publication to PDF or XPS (by the path's extension) — also the way to keep publications usable after Publisher's retirement. Example: {\"path\":\"C:\\\\Users\\\\me\\\\Documents\\\\flyer.pdf\"}",
        schema: schema_of::<ExportArgs>,
        risk: save,
        title: "Exporting from Publisher",
        run: export,
        untrusted: false,
    },
    Spec {
        name: "publisher.save",
        description: "Save the active Publisher publication, in place or as a new .pub file. Example: {\"path\":\"C:\\\\Users\\\\me\\\\Documents\\\\flyer.pub\"}",
        schema: schema_of::<SaveArgs>,
        risk: save,
        title: "Saving a Publisher publication",
        run: save_doc,
        untrusted: false,
    },
];

fn active(app: &Dispatch) -> Result<Dispatch, OfficeError> {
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

fn page(doc: &Dispatch, n: Option<u32>) -> Result<Dispatch, OfficeError> {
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
    let budget = a.max_chars.unwrap_or(20_000).clamp(200, 100_000) as usize;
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
    let after = i64::from(a.after.unwrap_or(u32::try_from(count).unwrap_or(1))).clamp(1, count.max(1));
    // Add(Count, After)
    pages.call("Add", &[Arg::I32(1), Arg::I32(i32::try_from(after).unwrap_or(1))])?;
    Ok(Done::new(ok(&[
        ("pages", json!(count + 1)),
        ("new_page", json!(after + 1)),
    ])))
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
