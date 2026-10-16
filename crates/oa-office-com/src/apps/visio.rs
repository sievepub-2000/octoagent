//! `visio.*`: Visio through its object model (`Visio.Application`).
//!
//! Modelled on the Visio MCP servers (msft-nmcgee/Visio-MCP, GongRzhe/Office-Visio-MCP-Server,
//! iakov-gan/mcp-server-visio): new / open a drawing, list shapes, add basic shapes, connect two
//! shapes with a dynamic connector (`Shape.AutoConnect`, Visio 2010+), change text, export a page
//! (PNG / SVG / JPG) or the document (PDF), save. Coordinates are in inches from the bottom-left
//! corner of the page, as Visio measures them. Each change is one Visio undo step.
//!
//! 2026-10-04: pages (list / add), formatting a shape (fill, line, text, position, size), deleting
//! one, and `visio.draw_diagram`, which draws a whole diagram from nodes and edges in one call —
//! laid out in layers by its edges, as flowcharts and org charts are read — instead of the model
//! placing every box by coordinates.

use oa_office::format_caps::{self, VISIO};
use oa_office::{Color, OfficeError, TextFormat};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Done, Spec, args, check_of, check_path, edit, number_in, ok, read, save, schema_of};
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

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AddPageArgs {
    /// Name of the new page (default: Visio's "Page-N").
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormatArgs {
    /// Shape id (from visio.list_shapes, visio.add_shape or visio.draw_diagram).
    id: i64,
    #[serde(default)]
    page: Option<u32>,
    /// Fill colour: #RRGGBB, #RGB or a colour name.
    #[serde(default)]
    fill: Option<Color>,
    /// Line colour: #RRGGBB, #RGB or a colour name.
    #[serde(default)]
    line: Option<Color>,
    /// Line weight in points, 0-72.
    #[serde(default)]
    #[schemars(range(min = 0, max = 72))]
    line_weight: Option<f64>,
    /// Text colour: #RRGGBB, #RGB or a colour name.
    #[serde(default)]
    text_color: Option<Color>,
    /// Font size in points, 1-400.
    #[serde(default)]
    #[schemars(range(min = 1, max = 400))]
    font_size: Option<f64>,
    /// Bold on or off.
    #[serde(default)]
    bold: Option<bool>,
    /// Corner rounding in inches, 0 (square) to 10.
    #[serde(default)]
    #[schemars(range(min = 0, max = 10))]
    rounding: Option<f64>,
    /// New centre and size in inches.
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
    #[serde(default)]
    width: Option<f64>,
    #[serde(default)]
    height: Option<f64>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteArgs {
    id: i64,
    #[serde(default)]
    page: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Node {
    /// The node's key, used by the edges (any text, unique in the diagram).
    key: String,
    /// Text shown in the shape (default: the key).
    #[serde(default)]
    text: Option<String>,
    /// rectangle (default), rounded, ellipse or text.
    #[serde(default)]
    kind: Option<String>,
    /// Fill colour: #RRGGBB, #RGB or a colour name.
    #[serde(default)]
    fill: Option<Color>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Edge {
    /// Key of the node the arrow starts at.
    from: String,
    /// Key of the node the arrow ends at.
    to: String,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DiagramArgs {
    nodes: Vec<Node>,
    #[serde(default)]
    edges: Vec<Edge>,
    /// down (default: layers from top to bottom) or right (from left to right).
    #[serde(default)]
    direction: Option<String>,
    /// Shape width in inches, 0.2-20 (default 1.6).
    #[serde(default)]
    #[schemars(range(min = 0.2, max = 20))]
    width: Option<f64>,
    /// Shape height in inches, 0.2-20 (default 0.7).
    #[serde(default)]
    #[schemars(range(min = 0.2, max = 20))]
    height: Option<f64>,
    #[serde(default)]
    page: Option<u32>,
    /// Fit the page to the drawing afterwards (default true).
    #[serde(default)]
    fit_page: Option<bool>,
}

pub(crate) static SPECS: &[Spec] = &[
    Spec {
        name: "visio.new",
        description: "Create a new blank Visio drawing and show it; the other visio.* tools then work on it. Example: {}",
        schema: schema_of::<NewArgs>,
        check: check_of::<NewArgs>,
        risk: edit,
        title: "Creating a Visio drawing",
        run: new,
        untrusted: false,
    },
    Spec {
        name: "visio.open",
        description: "Open a Visio file (.vsdx / .vsd) and make it the active drawing. Example: {\"path\":\"C:\\\\Diagrams\\\\network.vsdx\"}",
        schema: schema_of::<OpenArgs>,
        check: check_of::<OpenArgs>,
        risk: read,
        title: "Opening a Visio file",
        run: open,
        untrusted: false,
    },
    Spec {
        name: "visio.list_shapes",
        description: "List the shapes on a page of the active Visio drawing: id, name, text, centre (inches), size, and whether it is a connector (with what it connects). Example: {\"page\":1}",
        schema: schema_of::<PageArgs>,
        check: check_of::<PageArgs>,
        risk: read,
        title: "Reading Visio shapes",
        run: list_shapes,
        untrusted: false,
    },
    Spec {
        name: "visio.add_shape",
        description: "Draw a rectangle, ellipse or text box on a page of the active Visio drawing; returns its id for visio.connect. Coordinates in inches from the bottom-left (a Letter page is 8.5 × 11). Example: {\"kind\":\"rectangle\",\"text\":\"Web server\",\"x\":2,\"y\":8}",
        schema: schema_of::<AddShapeArgs>,
        check: check_of::<AddShapeArgs>,
        risk: edit,
        title: "Adding a Visio shape",
        run: add_shape,
        untrusted: false,
    },
    Spec {
        name: "visio.connect",
        description: "Connect two shapes of the active Visio drawing with a dynamic connector (glued, re-routes when shapes move), optionally labelled. Example: {\"from_id\":1,\"to_id\":2,\"label\":\"HTTPS\"}",
        schema: schema_of::<ConnectArgs>,
        check: check_of::<ConnectArgs>,
        risk: edit,
        title: "Connecting Visio shapes",
        run: connect,
        untrusted: false,
    },
    Spec {
        name: "visio.set_text",
        description: "Replace the text of a shape of the active Visio drawing. Example: {\"id\":3,\"text\":\"Database (primary)\"}",
        schema: schema_of::<SetTextArgs>,
        check: check_of::<SetTextArgs>,
        risk: edit,
        title: "Changing Visio text",
        run: set_text,
        untrusted: false,
    },
    Spec {
        name: "visio.list_pages",
        description: "List the pages of the active Visio drawing: number, name, size in inches and shape count. Example: {}",
        schema: schema_of::<NewArgs>,
        check: check_of::<NewArgs>,
        risk: read,
        title: "Reading Visio pages",
        run: list_pages,
        untrusted: false,
    },
    Spec {
        name: "visio.add_page",
        description: "Add a page to the active Visio drawing and show it; returns its number. Example: {\"name\":\"Network\"}",
        schema: schema_of::<AddPageArgs>,
        check: check_of::<AddPageArgs>,
        risk: edit,
        title: "Adding a Visio page",
        run: add_page,
        untrusted: false,
    },
    Spec {
        name: "visio.draw_diagram",
        description: "Draw a whole diagram (flowchart, org chart, process, architecture) on a page of the active Visio drawing in one call: nodes become shapes laid out in layers along the edges, edges become glued arrows; loops back (\"rejected\" back to \"submit\") are fine and do not disturb the layout, and the page grows when the diagram needs it. Returns the shape id of every node key. Example: {\"nodes\":[{\"key\":\"a\",\"text\":\"Start\",\"kind\":\"ellipse\"},{\"key\":\"b\",\"text\":\"Review\"},{\"key\":\"c\",\"text\":\"Done\",\"kind\":\"ellipse\"}],\"edges\":[{\"from\":\"a\",\"to\":\"b\"},{\"from\":\"b\",\"to\":\"c\",\"label\":\"approved\"}]}",
        schema: schema_of::<DiagramArgs>,
        check: check_of::<DiagramArgs>,
        risk: edit,
        title: "Drawing a Visio diagram",
        run: draw_diagram,
        untrusted: false,
    },
    Spec {
        name: "visio.format_shape",
        description: "Change how a shape of the active Visio drawing looks or where it sits: fill / line / text colour (#RRGGBB), line weight and font size (pt), bold, corner rounding, centre and size (inches). Only the given fields change. Example: {\"id\":2,\"fill\":\"#DCE9F7\",\"line\":\"#2F5597\",\"font_size\":12,\"bold\":true}",
        schema: schema_of::<FormatArgs>,
        check: check_of::<FormatArgs>,
        risk: edit,
        title: "Formatting a Visio shape",
        run: format_shape,
        untrusted: false,
    },
    Spec {
        name: "visio.delete_shape",
        description: "Delete a shape (or connector) from the active Visio drawing. Example: {\"id\":5}",
        schema: schema_of::<DeleteArgs>,
        check: check_of::<DeleteArgs>,
        risk: edit,
        title: "Deleting a Visio shape",
        run: delete_shape,
        untrusted: false,
    },
    Spec {
        name: "visio.export",
        description: "Export the active Visio drawing: a page as .png / .svg / .jpg, or the whole drawing as .pdf (by the path's extension). Example: {\"path\":\"C:\\\\Users\\\\me\\\\Pictures\\\\network.png\"}",
        schema: schema_of::<ExportArgs>,
        check: check_of::<ExportArgs>,
        risk: save,
        title: "Exporting from Visio",
        run: export,
        untrusted: false,
    },
    Spec {
        name: "visio.save",
        description: "Save the active Visio drawing, in place or as a new .vsdx file. Example: {\"path\":\"C:\\\\Diagrams\\\\network.vsdx\"}",
        schema: schema_of::<SaveArgs>,
        check: check_of::<SaveArgs>,
        risk: save,
        title: "Saving a Visio drawing",
        run: save_doc,
        untrusted: false,
    },
    Spec {
        name: "visio.format_text",
        description: "Format part of a Visio shape's text — characters by start/length or found text — or all of it: font, East Asian font, size, bold, italic, underline, colour, alignment; the rest keeps its look. Example: {\"id\":3,\"find\":\"审批\",\"bold\":true,\"color\":\"#C00000\"}",
        schema: schema_of::<super::visio_more::FormatTextArgs>,
        check: check_of::<super::visio_more::FormatTextArgs>,
        risk: edit,
        title: "Formatting Visio text",
        run: super::visio_more::format_text,
        untrusted: false,
    },
    Spec {
        name: "visio.read_shape",
        description: "Read one Visio shape back: text with its formatted runs, position and size (inches), angle, fill, line, shape data and what it connects to. Example: {\"id\":3}",
        schema: schema_of::<super::visio_more::ShapeArgs>,
        check: check_of::<super::visio_more::ShapeArgs>,
        risk: read,
        title: "Reading a Visio shape",
        run: super::visio_more::read_shape,
        untrusted: false,
    },
    Spec {
        name: "visio.set_data",
        description: "Write shape data (Visio's custom properties) of a shape: {label: value} rows are added or changed. Example: {\"id\":3,\"data\":{\"负责人\":\"张三\",\"截止\":\"2026-11-30\"}}",
        schema: schema_of::<super::visio_more::DataArgs>,
        check: check_of::<super::visio_more::DataArgs>,
        risk: edit,
        title: "Writing Visio shape data",
        run: super::visio_more::set_data,
        untrusted: false,
    },
    Spec {
        name: "visio.style_shape",
        description: "Finer look of a Visio shape: rotation, dashed line, arrowheads, fill transparency, shadow, font, italic and underline of all its text. Example: {\"id\":5,\"line_dash\":\"dash\",\"arrow_end\":\"triangle\",\"shadow\":true}",
        schema: schema_of::<super::visio_more::StyleArgs>,
        check: check_of::<super::visio_more::StyleArgs>,
        risk: edit,
        title: "Styling a Visio shape",
        run: super::visio_more::style_shape,
        untrusted: false,
    },
];

fn active_doc(app: &Dispatch) -> Result<Dispatch, OfficeError> {
    app.obj("ActiveDocument").map_err(|_| {
        OfficeError::InvalidArgument("no Visio drawing is open; call visio.new or visio.open first".into())
    })
}

pub(super) fn page(app: &Dispatch, n: Option<u32>) -> Result<Dispatch, OfficeError> {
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
pub(super) fn cell_inches(shape: &Dispatch, name: &str) -> Value {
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

pub(super) fn set_formula(shape: &Dispatch, cell: &str, formula: &str) -> Result<(), OfficeError> {
    shape
        .get("CellsU", &[Arg::Str(cell)])?
        .object(cell)?
        .put("FormulaU", Arg::Str(formula))
}

pub(super) fn shape_by_id(page: &Dispatch, id: i64) -> Result<Dispatch, OfficeError> {
    page.obj("Shapes")?
        .call("ItemFromID", &[Arg::I32(i32::try_from(id).unwrap_or(0))])
        .map_err(|_| OfficeError::InvalidArgument(format!("no shape with id {id} on this page")))?
        .object("ItemFromID")
}

/// Runs `f` inside one Visio undo scope, committing it only when `f` succeeds.
pub(super) fn undo_scope<T>(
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

pub(super) fn list_shapes(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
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

pub(super) fn add_shape(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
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

pub(super) fn connect(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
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

pub(super) fn export(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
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

pub(super) fn save_doc(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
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

pub(crate) fn list_pages(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let _: NewArgs = args(v)?;
    let pages = active_doc(app)?.obj("Pages")?;
    let mut rows = Vec::new();
    for i in 1..=pages.int("Count")? {
        let p = pages
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Page")?;
        let sheet = p.obj("PageSheet")?;
        rows.push(json!({
            "page": i,
            "name": p.string("Name").unwrap_or_default(),
            "width": cell_inches(&sheet, "PageWidth"),
            "height": cell_inches(&sheet, "PageHeight"),
            "shapes": p.obj("Shapes").and_then(|s| s.int("Count")).unwrap_or(0),
        }));
    }
    let n = rows.len();
    Ok(Done::counted(json!({ "pages": rows }), n))
}

pub(crate) fn add_page(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: AddPageArgs = args(v)?;
    let pages = active_doc(app)?.obj("Pages")?;
    let page = undo_scope(app, "OctoAgent: add page", || {
        let page = pages.call("Add", &[])?.object("Pages.Add")?;
        if let Some(name) = a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            page.put("Name", Arg::Str(name))?;
        }
        Ok(page)
    })?;
    // Show it, as a person adding a page would see it.
    if let Ok(window) = app.obj("ActiveWindow") {
        let _ = window.put("Page", Arg::Obj(&page));
    }
    Ok(Done::new(ok(&[
        ("page", json!(page.int("Index").unwrap_or(0))),
        ("name", json!(page.string("Name").unwrap_or_default())),
    ])))
}

pub(crate) fn format_shape(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: FormatArgs = args(v)?;
    // Everything is checked before Visio is touched: a bad value changes nothing, and a value out
    // of range is refused with the range (it used to be clamped into it).
    format_caps::check_text(
        &TextFormat {
            size: a.font_size.map(|s| s as f32),
            bold: a.bold,
            color: a.text_color,
            ..TextFormat::default()
        },
        &VISIO,
    )?;
    let mut cells: Vec<(&str, String)> = Vec::new();
    if let Some(c) = a.fill {
        cells.push(("FillForegnd", c.visio_formula()));
        cells.push(("FillPattern", "1".into()));
    }
    if let Some(c) = a.line {
        cells.push(("LineColor", c.visio_formula()));
    }
    if let Some(w) = a.line_weight {
        cells.push((
            "LineWeight",
            format!("{} pt", number_in("line_weight", w, 0.0, 72.0, "pt")?),
        ));
    }
    if let Some(c) = a.text_color {
        cells.push(("Char.Color", c.visio_formula()));
    }
    if let Some(size) = a.font_size {
        cells.push(("Char.Size", format!("{size} pt")));
    }
    if let Some(bold) = a.bold {
        cells.push(("Char.Style", if bold { "1" } else { "0" }.into()));
    }
    if let Some(r) = a.rounding {
        cells.push((
            "Rounding",
            format!("{} in", number_in("rounding", r, 0.0, 10.0, "in")?),
        ));
    }
    for (cell, value) in [
        ("PinX", a.x),
        ("PinY", a.y),
        ("Width", a.width),
        ("Height", a.height),
    ] {
        if let Some(value) = value {
            if (cell == "Width" || cell == "Height") && value <= 0.0 {
                return Err(OfficeError::InvalidArgument(
                    "width and height must be positive".into(),
                ));
            }
            cells.push((cell, format!("{value} in")));
        }
    }
    if cells.is_empty() {
        return Err(OfficeError::InvalidArgument(
            "give at least one field to change".into(),
        ));
    }
    let page = page(app, a.page)?;
    let shape = shape_by_id(&page, a.id)?;
    undo_scope(app, "OctoAgent: format shape", || {
        for (cell, formula) in &cells {
            set_formula(&shape, cell, formula)?;
        }
        Ok(())
    })?;
    let changed: Vec<&str> = cells.iter().map(|(c, _)| *c).collect();
    Ok(Done::new(ok(&[("id", json!(a.id)), ("changed", json!(changed))])))
}

pub(crate) fn delete_shape(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: DeleteArgs = args(v)?;
    let page = page(app, a.page)?;
    let shape = shape_by_id(&page, a.id)?;
    undo_scope(app, "OctoAgent: delete shape", || {
        shape.call("Delete", &[]).map(|_| ())
    })?;
    Ok(Done::new(ok(&[("deleted", json!(a.id))])))
}

/// Edges that lead back to a node already on the path (a "return to submit" loop in a flowchart):
/// found by a depth-first walk that starts at the nodes nothing points to, then at the rest in
/// order. They are drawn like any edge but do not decide the layers.
pub(crate) fn back_edges(n: usize, edges: &[(usize, usize)]) -> Vec<bool> {
    let mut back = vec![false; edges.len()];
    // 0 = not seen, 1 = on the current path, 2 = done.
    let mut state = vec![0u8; n];
    let has_incoming: Vec<bool> = (0..n)
        .map(|v| edges.iter().any(|&(f, t)| t == v && f != v))
        .collect();
    let starts: Vec<usize> = (0..n).filter(|v| !has_incoming[*v]).chain(0..n).collect();
    for start in starts {
        if state[start] != 0 {
            continue;
        }
        // Iterative DFS: (node, index of the next edge to look at).
        let mut stack = vec![(start, 0usize)];
        state[start] = 1;
        while let Some(&mut (v, ref mut next)) = stack.last_mut() {
            if let Some(k) = (*next..edges.len()).find(|&k| edges[k].0 == v) {
                *next = k + 1;
                let t = edges[k].1;
                match state[t] {
                    0 => {
                        state[t] = 1;
                        stack.push((t, 0));
                    }
                    1 => back[k] = true,
                    _ => {}
                }
            } else {
                state[v] = 2;
                stack.pop();
            }
        }
    }
    back
}

/// Layer of every node: 0 for nodes nothing points to, otherwise one more than the deepest node
/// pointing to it, leaving out [`back_edges`] (so a loop does not push nodes down the page).
pub(crate) fn layers(keys: &[&str], edges: &[(&str, &str)]) -> Vec<usize> {
    let index = |k: &str| keys.iter().position(|x| *x == k);
    let n = keys.len();
    let pairs: Vec<(usize, usize)> = edges
        .iter()
        .filter_map(|(f, t)| Some((index(f)?, index(t)?)))
        .filter(|(f, t)| f != t)
        .collect();
    let back = back_edges(n, &pairs);
    let forward: Vec<(usize, usize)> = pairs
        .iter()
        .zip(&back)
        .filter(|(_, b)| !**b)
        .map(|(e, _)| *e)
        .collect();
    let mut layer = vec![0usize; n];
    // Longest path in what is now acyclic: n rounds always suffice.
    for _ in 0..n {
        let mut changed = false;
        for &(f, t) in &forward {
            if layer[t] < layer[f] + 1 {
                layer[t] = layer[f] + 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    layer
}

/// Centre of each node, in inches from the bottom-left of the page, and the page size the drawing
/// needs: at least `page`, larger when the layers or the widest layer do not fit with a margin.
/// Layers run from the top (or from the left with `across`); the nodes of a layer sit side by
/// side, centred.
pub(crate) fn place(
    layer: &[usize],
    across: bool,
    (w, h): (f64, f64),
    (page_w, page_h): (f64, f64),
) -> (Vec<(f64, f64)>, (f64, f64)) {
    const MARGIN: f64 = 0.75;
    let depth = layer.iter().copied().max().unwrap_or(0) + 1;
    let mut per_layer = vec![0usize; depth];
    let mut rank = vec![0usize; layer.len()];
    for (i, l) in layer.iter().enumerate() {
        rank[i] = per_layer[*l];
        per_layer[*l] += 1;
    }
    let widest = per_layer.iter().copied().max().unwrap_or(1).max(1);
    let (step_layer, step_rank) = if across {
        (w + 0.8, h + 0.5)
    } else {
        (h + 0.6, w + 0.5)
    };
    let span = (widest - 1) as f64 * step_rank;
    let length = (depth - 1) as f64 * step_layer;
    // Extent of the drawing along x and y, shapes included, plus the margins.
    let (need_w, need_h) = if across {
        (length + w + 2.0 * MARGIN, span + h + 2.0 * MARGIN)
    } else {
        (span + w + 2.0 * MARGIN, length + h + 2.0 * MARGIN)
    };
    let (pw, ph) = (page_w.max(need_w), page_h.max(need_h));
    let centres = layer
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let row = (per_layer[*l].max(1) - 1) as f64 * step_rank;
            let offset = (span - row) / 2.0 + rank[i] as f64 * step_rank;
            if across {
                (
                    MARGIN + w / 2.0 + *l as f64 * step_layer,
                    (ph + span) / 2.0 - offset,
                )
            } else {
                (
                    (pw - span) / 2.0 + offset,
                    ph - MARGIN - h / 2.0 - *l as f64 * step_layer,
                )
            }
        })
        .collect();
    (centres, (pw, ph))
}

pub(crate) fn draw_diagram(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: DiagramArgs = args(v)?;
    if a.nodes.is_empty() {
        return Err(OfficeError::InvalidArgument("give at least one node".into()));
    }
    if a.nodes.len() > 200 {
        return Err(OfficeError::InvalidArgument(
            "at most 200 nodes in one call".into(),
        ));
    }
    let keys: Vec<&str> = a.nodes.iter().map(|n| n.key.as_str()).collect();
    for (i, k) in keys.iter().enumerate() {
        if k.trim().is_empty() || keys[..i].contains(k) {
            return Err(OfficeError::InvalidArgument(format!(
                "node key '{k}' is empty or used twice"
            )));
        }
    }
    for e in &a.edges {
        for end in [&e.from, &e.to] {
            if !keys.contains(&end.as_str()) {
                return Err(OfficeError::InvalidArgument(format!(
                    "edge refers to unknown node '{end}'"
                )));
            }
        }
    }
    let mut fills = Vec::new();
    for n in &a.nodes {
        let kind = n.kind.as_deref().unwrap_or("rectangle");
        if !matches!(
            kind,
            "rectangle" | "rounded" | "ellipse" | "oval" | "circle" | "text"
        ) {
            return Err(OfficeError::InvalidArgument(format!(
                "node '{}': kind '{kind}' must be rectangle, rounded, ellipse or text",
                n.key
            )));
        }
        fills.push(n.fill.map(Color::visio_formula));
    }
    let across = match a.direction.as_deref().unwrap_or("down") {
        "down" => false,
        "right" => true,
        other => {
            return Err(OfficeError::InvalidArgument(format!(
                "direction '{other}' must be down or right"
            )));
        }
    };
    let size = (
        number_in("width", a.width.unwrap_or(1.6), 0.2, 20.0, "in")?,
        number_in("height", a.height.unwrap_or(0.7), 0.2, 20.0, "in")?,
    );
    let (w, h) = size;
    let edges: Vec<(&str, &str)> = a.edges.iter().map(|e| (e.from.as_str(), e.to.as_str())).collect();
    let layer = layers(&keys, &edges);
    let depth = layer.iter().copied().max().unwrap_or(0) + 1;
    let page = page(app, a.page)?;
    let sheet = page.obj("PageSheet")?;
    let page_size = (
        cell_inches(&sheet, "PageWidth").as_f64().unwrap_or(8.5),
        cell_inches(&sheet, "PageHeight").as_f64().unwrap_or(11.0),
    );
    let (centres, needed) = place(&layer, across, size, page_size);
    let (ids, connectors) = undo_scope(app, "OctoAgent: draw diagram", || {
        // A drawing larger than the page gets a larger page, not shapes off its edge.
        if needed.0 > page_size.0 + 1e-6 {
            set_formula(&sheet, "PageWidth", &format!("{:.3} in", needed.0))?;
        }
        if needed.1 > page_size.1 + 1e-6 {
            set_formula(&sheet, "PageHeight", &format!("{:.3} in", needed.1))?;
        }
        let mut ids = Vec::with_capacity(a.nodes.len());
        for (i, n) in a.nodes.iter().enumerate() {
            let (x, y) = centres[i];
            let kind = n.kind.as_deref().unwrap_or("rectangle");
            let method = if matches!(kind, "ellipse" | "oval" | "circle") {
                "DrawOval"
            } else {
                "DrawRectangle"
            };
            let shape = page
                .call(
                    method,
                    &[
                        Arg::F64(x - w / 2.0),
                        Arg::F64(y - h / 2.0),
                        Arg::F64(x + w / 2.0),
                        Arg::F64(y + h / 2.0),
                    ],
                )?
                .object(method)?;
            match kind {
                "text" => {
                    set_formula(&shape, "LinePattern", "0")?;
                    set_formula(&shape, "FillPattern", "0")?;
                }
                "rounded" => set_formula(&shape, "Rounding", "0.12 in")?,
                _ => {}
            }
            if let Some(fill) = &fills[i] {
                set_formula(&shape, "FillForegnd", fill)?;
                set_formula(&shape, "FillPattern", "1")?;
            }
            shape.put("Text", Arg::Str(n.text.as_deref().unwrap_or(&n.key)))?;
            ids.push((n.key.clone(), shape));
        }
        let mut connectors = 0usize;
        let shapes = page.obj("Shapes")?;
        for e in &a.edges {
            if e.from == e.to {
                continue;
            }
            let find = |key: &str| ids.iter().find(|(k, _)| k == key).map(|(_, s)| s);
            let (Some(from), Some(to)) = (find(&e.from), find(&e.to)) else {
                continue;
            };
            let before = shapes.int("Count")?;
            from.call(
                "AutoConnect",
                &[Arg::Obj(to), Arg::I32(VIS_AUTO_CONNECT_DIR_NONE)],
            )?;
            let after = shapes.int("Count")?;
            if after > before {
                connectors += 1;
                if let Some(label) = e.label.as_deref() {
                    shapes
                        .call("Item", &[Arg::I32(i32::try_from(after).unwrap_or(1))])?
                        .object("Connector")?
                        .put("Text", Arg::Str(label))?;
                }
            }
        }
        Ok((ids, connectors))
    })?;
    if a.fit_page.unwrap_or(true) {
        // Visio 2010+; an older Visio keeps the page as it is.
        let _ = page.call("ResizeToFitContents", &[]);
    }
    let map: serde_json::Map<String, Value> = ids
        .iter()
        .map(|(k, s)| (k.clone(), json!(s.int("ID").unwrap_or(0))))
        .collect();
    Ok(Done::counted(
        json!({ "ok": true, "shapes": map, "connectors": connectors, "layers": depth }),
        ids.len(),
    ))
}

#[cfg(test)]
mod tests {
    use super::{layers, place};

    #[test]
    fn nodes_are_layered_along_their_edges() {
        let keys = ["start", "a", "b", "join", "end"];
        let edges = [
            ("start", "a"),
            ("start", "b"),
            ("a", "join"),
            ("b", "join"),
            ("join", "end"),
        ];
        assert_eq!(layers(&keys, &edges), vec![0, 1, 1, 2, 3]);
    }

    /// The approval flow a real model asked for on 2026-10-04: the "rejected" edge back to
    /// "submit" used to push every node down until a layer was wider than the page.
    #[test]
    fn a_loop_back_does_not_push_the_flow_down() {
        let keys = ["submit", "manager", "finance", "cashier", "done"];
        let edges = [
            ("submit", "manager"),
            ("manager", "finance"),
            ("finance", "cashier"),
            ("cashier", "done"),
            ("manager", "submit"),
        ];
        assert_eq!(layers(&keys, &edges), vec![0, 1, 2, 3, 4]);
        // A cycle without any start still gets one layer per step.
        assert_eq!(
            layers(&["x", "y", "z"], &[("x", "y"), ("y", "z"), ("z", "x")]),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn layers_run_down_the_page_and_rows_are_centred() {
        let (at, page) = place(&[0, 1, 1], false, (1.6, 0.7), (8.5, 11.0));
        assert_eq!(page, (8.5, 11.0));
        // The single top node sits in the middle of the two below it.
        assert!((at[0].0 - (at[1].0 + at[2].0) / 2.0).abs() < 1e-9);
        assert!(at[0].1 > at[1].1 && (at[1].1 - at[2].1).abs() < 1e-9);
        let (right, _) = place(&[0, 1], true, (1.6, 0.7), (11.0, 8.5));
        assert!(right[1].0 > right[0].0 && (right[1].1 - right[0].1).abs() < 1e-9);
    }

    #[test]
    fn a_drawing_too_big_for_the_page_gets_a_bigger_page() {
        // Seven nodes side by side and twenty layers do not fit a Letter page.
        let wide: Vec<usize> = std::iter::repeat_n(1, 7).chain([0]).collect();
        let tall: Vec<usize> = (0..20).collect();
        for layer in [wide, tall] {
            let (w, h) = (1.6, 0.7);
            let (at, (pw, ph)) = place(&layer, false, (w, h), (8.5, 11.0));
            assert!(pw >= 8.5 && ph >= 11.0);
            for (x, y) in at {
                assert!(x - w / 2.0 >= 0.0 && x + w / 2.0 <= pw, "x {x} on a {pw} page");
                assert!(y - h / 2.0 >= 0.0 && y + h / 2.0 <= ph, "y {y} on a {ph} page");
            }
        }
    }
}
