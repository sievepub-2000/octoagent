//! `visio.*`: Visio through its object model (`Visio.Application`).
//!
//! Modelled on the Visio MCP servers (msft-nmcgee/Visio-MCP, GongRzhe/Office-Visio-MCP-Server,
//! iakov-gan/mcp-server-visio): new / open a drawing, list shapes, add basic shapes, connect two
//! shapes with a dynamic connector (`Shape.AutoConnect`, Visio 2010+), change text, export a page
//! (PNG / SVG / JPG) or the document (PDF), save. Coordinates are in inches from the bottom-left
//! corner of the page, as Visio measures them. Each change is one Visio undo step.

use oa_office::OfficeError;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Done, Spec, args, check_path, edit, ok, read, save, schema_of};
use crate::dispatch::{Arg, Dispatch};

/// `VisAutoConnectDir.visAutoConnectDirNone`: glue without moving the target.
const VIS_AUTO_CONNECT_DIR_NONE: i32 = 0;
/// `VisFixedFormatTypes.visFixedFormatPDF`
const VIS_FIXED_FORMAT_PDF: i32 = 1;
/// `VisDocExIntent.visDocExIntentPrint`
const VIS_INTENT_PRINT: i32 = 1;
/// `VisPrintOutRange.visPrintAll`
const VIS_PRINT_ALL: i32 = 0;
/// Most shapes one listing returns.
const MAX_SHAPES: i64 = 500;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewArgs {}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenArgs {
    /// Absolute path of a .vsdx / .vsd file.
    path: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageArgs {
    /// Page number, 1 = first (default: the page shown).
    #[serde(default)]
    page: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AddShapeArgs {
    /// rectangle (default), ellipse or text (a box without line and fill).
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
    /// Centre of the shape in inches from the bottom-left of the page.
    x: f64,
    y: f64,
    /// Size in inches (default 1.5 × 0.75).
    #[serde(default)]
    width: Option<f64>,
    #[serde(default)]
    height: Option<f64>,
    /// Page number, 1 = first (default: the page shown).
    #[serde(default)]
    page: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectArgs {
    /// Shape id the connector starts at (from visio.list_shapes or visio.add_shape).
    from_id: i64,
    /// Shape id the connector ends at.
    to_id: i64,
    /// Text on the connector.
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    page: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetTextArgs {
    id: i64,
    text: String,
    #[serde(default)]
    page: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportArgs {
    /// Absolute path: .png, .svg or .jpg exports one page; .pdf exports the whole drawing.
    path: String,
    #[serde(default)]
    page: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveArgs {
    /// Absolute .vsdx path to save as; leave out to save in place.
    #[serde(default)]
    path: Option<String>,
}

pub(crate) static SPECS: &[Spec] = &[
    Spec {
        name: "visio.new",
        description: "Create a new blank Visio drawing and show it; the other visio.* tools then work on it. Example: {}",
        schema: schema_of::<NewArgs>,
        risk: edit,
        title: "Creating a Visio drawing",
        run: new,
        untrusted: false,
    },
    Spec {
        name: "visio.open",
        description: "Open a Visio file (.vsdx / .vsd) and make it the active drawing. Example: {\"path\":\"C:\\\\Diagrams\\\\network.vsdx\"}",
        schema: schema_of::<OpenArgs>,
        risk: read,
        title: "Opening a Visio file",
        run: open,
        untrusted: false,
    },
    Spec {
        name: "visio.list_shapes",
        description: "List the shapes on a page of the active Visio drawing: id, name, text, centre (inches), size, and whether it is a connector (with what it connects). Example: {\"page\":1}",
        schema: schema_of::<PageArgs>,
        risk: read,
        title: "Reading Visio shapes",
        run: list_shapes,
        untrusted: false,
    },
    Spec {
        name: "visio.add_shape",
        description: "Draw a rectangle, ellipse or text box on a page of the active Visio drawing; returns its id for visio.connect. Coordinates in inches from the bottom-left (a Letter page is 8.5 × 11). Example: {\"kind\":\"rectangle\",\"text\":\"Web server\",\"x\":2,\"y\":8}",
        schema: schema_of::<AddShapeArgs>,
        risk: edit,
        title: "Adding a Visio shape",
        run: add_shape,
        untrusted: false,
    },
    Spec {
        name: "visio.connect",
        description: "Connect two shapes of the active Visio drawing with a dynamic connector (glued, re-routes when shapes move), optionally labelled. Example: {\"from_id\":1,\"to_id\":2,\"label\":\"HTTPS\"}",
        schema: schema_of::<ConnectArgs>,
        risk: edit,
        title: "Connecting Visio shapes",
        run: connect,
        untrusted: false,
    },
    Spec {
        name: "visio.set_text",
        description: "Replace the text of a shape of the active Visio drawing. Example: {\"id\":3,\"text\":\"Database (primary)\"}",
        schema: schema_of::<SetTextArgs>,
        risk: edit,
        title: "Changing Visio text",
        run: set_text,
        untrusted: false,
    },
    Spec {
        name: "visio.export",
        description: "Export the active Visio drawing: a page as .png / .svg / .jpg, or the whole drawing as .pdf (by the path's extension). Example: {\"path\":\"C:\\\\Users\\\\me\\\\Pictures\\\\network.png\"}",
        schema: schema_of::<ExportArgs>,
        risk: save,
        title: "Exporting from Visio",
        run: export,
        untrusted: false,
    },
    Spec {
        name: "visio.save",
        description: "Save the active Visio drawing, in place or as a new .vsdx file. Example: {\"path\":\"C:\\\\Diagrams\\\\network.vsdx\"}",
        schema: schema_of::<SaveArgs>,
        risk: save,
        title: "Saving a Visio drawing",
        run: save_doc,
        untrusted: false,
    },
];

fn active_doc(app: &Dispatch) -> Result<Dispatch, OfficeError> {
    app.obj("ActiveDocument").map_err(|_| {
        OfficeError::InvalidArgument("no Visio drawing is open; call visio.new or visio.open first".into())
    })
}

fn page(app: &Dispatch, n: Option<u32>) -> Result<Dispatch, OfficeError> {
    match n {
        None => app.obj("ActivePage").or_else(|_| {
            let doc = active_doc(app)?;
            doc.obj("Pages")?.call("Item", &[Arg::I32(1)])?.object("Page")
        }),
        Some(n) => {
            let pages = active_doc(app)?.obj("Pages")?;
            let count = pages.int("Count")?;
            if n == 0 || i64::from(n) > count {
                return Err(OfficeError::InvalidArgument(format!(
                    "page {n} does not exist (the drawing has {count})"
                )));
            }
            pages
                .call("Item", &[Arg::I32(i32::try_from(n).unwrap_or(1))])?
                .object("Page")
        }
    }
}

/// `Shape.CellsU(name).ResultIU` (inches).
fn cell_inches(shape: &Dispatch, name: &str) -> Value {
    shape
        .get("CellsU", &[Arg::Str(name)])
        .and_then(|c| c.object(name))
        .and_then(|c| c.val("ResultIU"))
        .map(|v| {
            v.as_f64()
                .map_or(v.clone(), |f| json!((f * 1000.0).round() / 1000.0))
        })
        .unwrap_or(Value::Null)
}

fn set_formula(shape: &Dispatch, cell: &str, formula: &str) -> Result<(), OfficeError> {
    shape
        .get("CellsU", &[Arg::Str(cell)])?
        .object(cell)?
        .put("FormulaU", Arg::Str(formula))
}

fn shape_by_id(page: &Dispatch, id: i64) -> Result<Dispatch, OfficeError> {
    page.obj("Shapes")?
        .call("ItemFromID", &[Arg::I32(i32::try_from(id).unwrap_or(0))])
        .map_err(|_| OfficeError::InvalidArgument(format!("no shape with id {id} on this page")))?
        .object("ItemFromID")
}

/// Runs `f` inside one Visio undo scope, committing it only when `f` succeeds.
fn undo_scope<T>(
    app: &Dispatch,
    label: &str,
    f: impl FnOnce() -> Result<T, OfficeError>,
) -> Result<T, OfficeError> {
    let scope = app
        .call("BeginUndoScope", &[Arg::Str(label)])
        .ok()
        .and_then(|v| v.value().as_i64());
    let result = f();
    if let Some(scope) = scope {
        let _ = app.call(
            "EndUndoScope",
            &[
                Arg::I32(i32::try_from(scope).unwrap_or(0)),
                Arg::Bool(result.is_ok()),
            ],
        );
    }
    result
}

fn new(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let _: NewArgs = args(v)?;
    let name = create_blank(app)?;
    Ok(Done::new(ok(&[("name", json!(name))])))
}

fn open(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: OpenArgs = args(v)?;
    let path = check_path(&a.path, &["vsdx", "vsd", "vsdm", "vdx"])?;
    let doc = app
        .obj("Documents")?
        .call("Open", &[Arg::Str(&path)])?
        .object("Documents.Open")?;
    Ok(Done::new(ok(&[
        ("name", json!(doc.string("Name").unwrap_or_default())),
        ("pages", json!(doc.obj("Pages")?.int("Count")?)),
    ])))
}

fn list_shapes(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: PageArgs = args(v)?;
    let page = page(app, a.page)?;
    let shapes = page.obj("Shapes")?;
    let count = shapes.int("Count")?;
    let mut rows = Vec::new();
    for i in 1..=count.min(MAX_SHAPES) {
        let Some(s) = super::item(&shapes, Arg::I32(i32::try_from(i).unwrap_or(1)))? else {
            continue;
        };
        let connector = s.int("OneD").unwrap_or(0) != 0;
        let mut row = json!({
            "id": s.int("ID").unwrap_or(0),
            "name": s.string("Name").unwrap_or_default(),
            "text": s.string("Text").unwrap_or_default(),
            "x": cell_inches(&s, "PinX"),
            "y": cell_inches(&s, "PinY"),
            "width": cell_inches(&s, "Width"),
            "height": cell_inches(&s, "Height"),
            "connector": connector,
        });
        if connector {
            // Connects(i).ToSheet: the shapes the connector's ends are glued to.
            if let Ok(connects) = s.obj("Connects") {
                let ends: Vec<i64> = (1..=connects.int("Count").unwrap_or(0))
                    .filter_map(|k| {
                        super::item(&connects, Arg::I32(i32::try_from(k).unwrap_or(1)))
                            .ok()
                            .flatten()
                    })
                    .filter_map(|c| c.obj("ToSheet").ok())
                    .filter_map(|sheet| sheet.int("ID").ok())
                    .collect();
                row["connects"] = json!(ends);
            }
        }
        rows.push(row);
    }
    let n = rows.len();
    Ok(Done::counted(
        json!({
            "page": page.string("Name").unwrap_or_default(),
            "page_width": cell_inches(&page.obj("PageSheet")?, "PageWidth"),
            "page_height": cell_inches(&page.obj("PageSheet")?, "PageHeight"),
            "shapes": rows,
            "truncated": count > MAX_SHAPES,
        }),
        n,
    ))
}

fn add_shape(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: AddShapeArgs = args(v)?;
    let (w, h) = (a.width.unwrap_or(1.5), a.height.unwrap_or(0.75));
    if w <= 0.0 || h <= 0.0 {
        return Err(OfficeError::InvalidArgument(
            "width and height must be positive".into(),
        ));
    }
    let kind = a.kind.as_deref().unwrap_or("rectangle");
    let method = match kind {
        "rectangle" | "text" => "DrawRectangle",
        "ellipse" | "oval" | "circle" => "DrawOval",
        other => {
            return Err(OfficeError::InvalidArgument(format!(
                "kind '{other}' must be rectangle, ellipse or text"
            )));
        }
    };
    let page = page(app, a.page)?;
    let shape = undo_scope(app, "OctoAgent: add shape", || {
        // DrawRectangle / DrawOval(x1, y1, x2, y2): opposite corners.
        let shape = page
            .call(
                method,
                &[
                    Arg::F64(a.x - w / 2.0),
                    Arg::F64(a.y - h / 2.0),
                    Arg::F64(a.x + w / 2.0),
                    Arg::F64(a.y + h / 2.0),
                ],
            )?
            .object(method)?;
        if kind == "text" {
            set_formula(&shape, "LinePattern", "0")?;
            set_formula(&shape, "FillPattern", "0")?;
        }
        if let Some(text) = a.text.as_deref() {
            shape.put("Text", Arg::Str(text))?;
        }
        Ok(shape)
    })?;
    Ok(Done::new(ok(&[
        ("id", json!(shape.int("ID").unwrap_or(0))),
        ("name", json!(shape.string("Name").unwrap_or_default())),
    ])))
}

fn connect(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ConnectArgs = args(v)?;
    if a.from_id == a.to_id {
        return Err(OfficeError::InvalidArgument(
            "from_id and to_id must differ".into(),
        ));
    }
    let page = page(app, a.page)?;
    let from = shape_by_id(&page, a.from_id)?;
    let to = shape_by_id(&page, a.to_id)?;
    let id = undo_scope(app, "OctoAgent: connect", || {
        let shapes = page.obj("Shapes")?;
        let before = shapes.int("Count")?;
        // AutoConnect(ToShape, PlacementDir, [Connector]) adds a dynamic connector glued to both.
        from.call(
            "AutoConnect",
            &[Arg::Obj(&to), Arg::I32(VIS_AUTO_CONNECT_DIR_NONE)],
        )?;
        let after = shapes.int("Count")?;
        if after <= before {
            return Err(OfficeError::Com("Visio did not add a connector".into()));
        }
        // The connector is the newest shape on the page.
        let connector = shapes
            .call("Item", &[Arg::I32(i32::try_from(after).unwrap_or(1))])?
            .object("Connector")?;
        if let Some(label) = a.label.as_deref() {
            connector.put("Text", Arg::Str(label))?;
        }
        Ok(connector.int("ID").unwrap_or(0))
    })?;
    Ok(Done::new(ok(&[("connector_id", json!(id))])))
}

fn set_text(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: SetTextArgs = args(v)?;
    let page = page(app, a.page)?;
    let shape = shape_by_id(&page, a.id)?;
    undo_scope(app, "OctoAgent: change text", || {
        shape.put("Text", Arg::Str(&a.text))
    })?;
    Ok(Done::new(ok(&[("id", json!(a.id))])))
}

fn export(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ExportArgs = args(v)?;
    let path = check_path(&a.path, &["png", "svg", "jpg", "jpeg", "pdf"])?;
    if path.to_ascii_lowercase().ends_with(".pdf") {
        // ExportAsFixedFormat(FixedFormat, OutputFileName, Intent, PrintRange)
        active_doc(app)?.call(
            "ExportAsFixedFormat",
            &[
                Arg::I32(VIS_FIXED_FORMAT_PDF),
                Arg::Str(&path),
                Arg::I32(VIS_INTENT_PRINT),
                Arg::I32(VIS_PRINT_ALL),
            ],
        )?;
    } else {
        // Page.Export picks the format from the extension.
        page(app, a.page)?.call("Export", &[Arg::Str(&path)])?;
    }
    Ok(Done::new(ok(&[("path", json!(path))])))
}

fn save_doc(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: SaveArgs = args(v)?;
    let doc = active_doc(app)?;
    match a.path.as_deref() {
        Some(p) => {
            let path = check_path(p, &["vsdx", "vsd", "vsdm"])?;
            doc.call("SaveAs", &[Arg::Str(&path)])?;
        }
        None => {
            if doc.string("Path").unwrap_or_default().is_empty() {
                return Err(OfficeError::InvalidArgument(
                    "the drawing was never saved; give a path".into(),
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

/// A new blank drawing, shown (tile and `visio.new`).
pub(crate) fn create_blank(app: &Dispatch) -> Result<String, OfficeError> {
    app.put("Visible", Arg::Bool(true))?;
    // Documents.Add("") = a drawing based on no template.
    let doc = app
        .obj("Documents")?
        .call("Add", &[Arg::Str("")])?
        .object("Documents.Add")?;
    Ok(doc.string("Name").unwrap_or_default())
}
