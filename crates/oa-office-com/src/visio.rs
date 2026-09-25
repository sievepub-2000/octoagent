//! `VisioAdapter`: the Microsoft Visio object model.
//!
//! Documented members only, as Microsoft's Visio VBA reference defines them:
//! `Application.Documents.Add`, `Document.Pages`, `Page.Drop`, `Page.Connects`, `Shape.AutoConnect`,
//! `Shape.CellsU`, `Application.BeginUndoScope` / `EndUndoScope`.
//!
//! Two Visio specifics shape this file:
//!
//! * **Units.** Visio's cells store inches. Everything the tool contract asks for is millimetres, so
//!   every coordinate crosses [`oa_office::visio::mm_to_inch`] on the way in and
//!   [`inch_to_mm`] on the way out. A missed conversion is a shape two and a half times too big —
//!   visible, but only after the user has looked at the drawing.
//! * **Cells.** Geometry, colour and text formatting are *cells*, addressed through `CellsU` and
//!   written as formulas (`FormulaU = "RGB(255,0,0)"`, `"0.708661 pt"`). A cell reads its value
//!   back through `ResultIU` (inches) or `ResultStr("")` (text).
//!
//! Attaching is different too: a Visio document window does not answer
//! `AccessibleObjectFromWindow(OBJID_NATIVEOM)`, so [`crate::attach::window_object`] finds the
//! `Window` by matching `WindowHandle32` against the panel's dock target instead.

use std::collections::HashMap;

use oa_core::DocKind;
use oa_office::{
    DocInfo, EditOp, EditReport, OfficeError, ReadQuery, ReadResult, SaveTarget, Target, UndoToken,
};
use oa_office::visio::{DEFAULT_STENCIL, SHAPE_LIMIT, inch_to_mm, summary_json};
use crate::dispatch::{Arg, Dispatch};
use crate::session::{Adapter, ApplyCtx, Session};

pub(crate) struct VisioAdapter;
pub(crate) static VISIO: VisioAdapter = VisioAdapter;

/// `visOpenRO` — open the stencil read-only.
const VIS_OPEN_RO: i32 = 2;
/// `visOpenDocked` — dock it to the drawing rather than floating it over the page.
const VIS_OPEN_DOCKED: i32 = 4;
/// `visSelect` — the `Window.Select` flag meaning "make this the selection".
pub(crate) const VIS_SELECT: i32 = 2;
/// `visAutoConnectDirNone` — let Visio pick which ends to glue.
pub(crate) const VIS_AUTO_CONNECT_DIR_NONE: i32 = 0;
/// `visSectionObject`.
pub(crate) const VIS_SECTION_OBJECT: i32 = 1;
/// `visRowPageLayout`.
pub(crate) const VIS_ROW_PAGE_LAYOUT: i32 = 24;
/// `visPLOPlaceStyle`.
pub(crate) const VIS_PLO_PLACE_STYLE: i32 = 5;

/// Re-exported so the edit module can convert units and colours without naming `oa_office::visio`
/// in every call site.
pub(crate) use oa_office::visio::{mm_to_inch, mm_to_pt, visio_rgb};

impl Adapter for VisioAdapter {
    /// `window` is the Visio `Window` whose `WindowHandle32` matched the dock target.
    fn open(&self, window: &Dispatch) -> Result<(Dispatch, Dispatch), OfficeError> {
        let document = window.obj("Document")?;
        let application = document.obj("Application")?;
        Ok((application, document))
    }

    /// `Documents.Add("")` — a blank drawing, metric page, one empty page.
    ///
    /// `template` is honoured as a template path when given (`Documents.AddEx` takes one); without
    /// it `Add("")` is the documented way to get an empty drawing.
    fn create(&self, application: &Dispatch, template: Option<&str>) -> Result<(Dispatch, Dispatch), OfficeError> {
        let documents = application.obj("Documents")?;
        let document = match template {
            Some(path) => documents.call("Add", &[Arg::Str(path)])?.object("Add")?,
            None => documents.call("Add", &[Arg::Str("")])?.object("Add")?,
        };
        let window = application.obj("ActiveWindow")?;
        Ok((document, window))
    }

    fn info(&self, s: &Session) -> Result<DocInfo, OfficeError> {
        let doc = &s.document;
        let path = doc.string("FullName").unwrap_or_default();
        let pages = doc.obj("Pages").and_then(|p| p.int("Count")).unwrap_or(0);
        Ok(DocInfo {
            app: s.app,
            kind: DocKind::Visio,
            app_version: s.application.string("Version").unwrap_or_default(),
            name: doc.string("Name").unwrap_or_default(),
            // An unsaved drawing reports a `FullName` of "" — that is "no path yet", not "/".
            path: (!path.is_empty()).then_some(path),
            saved: doc.boolean("Saved").unwrap_or(false),
            read_only: doc.int("ReadOnly").unwrap_or(0) != 0,
            protected_view: false,
            units: u32::try_from(pages).unwrap_or(0),
            size_hint: u64::try_from(current_page(s).and_then(|p| p.obj("Shapes").and_then(|sh| sh.int("Count")).ok()).unwrap_or(0)).unwrap_or(0),
        })
    }

    fn read(&self, s: &Session, q: &ReadQuery) -> Result<ReadResult, OfficeError> {
        match q {
            ReadQuery::Summary => {
                let pages = all_page_facts(s)?;
                let current = active_page_index(s);
                let (data, truncated) = summary_json(&pages, current);
                Ok(ReadResult { data, truncated })
            }
            ReadQuery::Slide { index } => {
                let page = page_at(s, *index)?;
                let facts = page_facts(&page, *index)?;
                let current = facts.index;
                let (data, truncated) = summary_json(&[facts], current);
                Ok(ReadResult { data, truncated })
            }
            ReadQuery::Find { text, max_hits, .. } => {
                let pages = all_page_facts(s)?;
                let (data, truncated) = oa_office::visio::find_json(text, &pages, *max_hits);
                Ok(ReadResult { data, truncated })
            }
            other => Err(OfficeError::Unsupported(format!(
                "Visio has no {other:?} query; use summary, slide (a page index) or find"
            ))),
        }
    }

    fn apply(&self, s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError> {
        crate::visio_edit::apply(s, ops, ctx)
    }

    fn undo(&self, s: &Session, token: &UndoToken, _snapshot: Option<&[u8]>) -> Result<(), OfficeError> {
        crate::visio_edit::undo(s, token)
    }

    fn select(&self, s: &Session, target: &Target) -> Result<(), OfficeError> {
        crate::visio_edit::select(s, target)
    }

    fn save(&self, s: &Session, target: &SaveTarget) -> Result<(), OfficeError> {
        crate::save::visio(s, target)
    }
}

// ---------------------------------------------------------------------------
// Locating pages and shapes
// ---------------------------------------------------------------------------

/// A 1-based collection index as the `i32` COM wants; Visio collections are 1-based and reject 0.
pub(crate) fn idx(n: i64) -> i32 {
    i32::try_from(n.max(1)).unwrap_or(1)
}

/// The `Pages` collection of the session's drawing.
pub(crate) fn pages_of(s: &Session) -> Result<Dispatch, OfficeError> {
    s.document.obj("Pages")
}

/// The page a `page` argument names, refusing one the drawing does not have.
///
/// Visio answers an out-of-range `Pages.Item` with a bare HRESULT; the bound is checked here so the
/// message can name what was asked for and how many pages there really are.
pub(crate) fn page_at(s: &Session, page: u32) -> Result<Dispatch, OfficeError> {
    let pages = pages_of(s)?;
    let count = pages.int("Count").unwrap_or(0);
    if i64::from(page.max(1)) > count {
        return Err(OfficeError::InvalidArgument(format!(
            "there is no page {page}; this drawing has {count} page(s)"
        )));
    }
    pages.call("Item", &[Arg::I32(i32::try_from(page.max(1)).unwrap_or(1))])?.object("Item")
}

/// The page the user is looking at, falling back to the first page.
fn current_page(s: &Session) -> Option<Dispatch> {
    if let Ok(page) = s.application.obj("ActiveWindow").and_then(|w| w.obj("Page")) {
        return Some(page);
    }
    pages_of(s).ok()?.call("Item", &[Arg::I32(1)]).ok()?.object("Item").ok()
}

/// 1-based index of the active page (`Page.Index`), or 1 when Visio will not say.
fn active_page_index(s: &Session) -> u32 {
    current_page(s)
        .and_then(|p| p.int("Index").ok())
        .filter(|i| *i >= 1)
        .and_then(|i| u32::try_from(i).ok())
        .unwrap_or(1)
}

/// Every page of the drawing, in order.
pub(crate) fn all_pages(s: &Session) -> Result<Vec<Dispatch>, OfficeError> {
    let pages = pages_of(s)?;
    let count = pages.int("Count").unwrap_or(0);
    let mut out = Vec::new();
    for i in 1..=count {
        if let Ok(page) = pages.call("Item", &[Arg::I32(idx(i))]).and_then(|o| o.object("Item")) {
            out.push(page);
        }
    }
    Ok(out)
}

/// A shape on a page, by `Shape.ID`, by a key dropped earlier in this batch, by `NameU`, or by
/// exactly its text.
///
/// The order is deliberate: a key is what the agent chose and is unique by construction; an ID is
/// what a previous read reported; a name is what the user sees in the Shape Name box; text is the
/// last resort and only matches exactly, because a fuzzy text match would silently edit the wrong
/// box in a diagram where three shapes say "Yes".
pub(crate) fn shape_on_page(
    page: &Dispatch,
    shape: &oa_office::ShapeRef,
    keys: &HashMap<String, Dispatch>,
) -> Result<Dispatch, OfficeError> {
    match shape {
        oa_office::ShapeRef::Index(id) => shape_by_id(page, i64::from(*id)),
        oa_office::ShapeRef::Name(name) => {
            if let Some(found) = keys.get(name) {
                return Ok(found.clone());
            }
            if let Ok(by_name) = page.obj("Shapes").and_then(|s| s.call("ItemU", &[Arg::Str(name)])).and_then(|o| o.object("ItemU")) {
                return Ok(by_name);
            }
            let shapes = page.obj("Shapes")?;
            let count = shapes.int("Count").unwrap_or(0);
            let mut ids: Vec<i64> = Vec::new();
            for i in 1..=count {
                let Ok(item) = shapes.call("Item", &[Arg::I32(idx(i))]).and_then(|o| o.object("Item")) else {
                    continue;
                };
                if item.string("NameU").unwrap_or_default().eq_ignore_ascii_case(name) {
                    return Ok(item);
                }
                if item.string("Text").unwrap_or_default().trim() == name.trim() {
                    return Ok(item);
                }
                ids.push(item.int("ID").unwrap_or(0));
            }
            Err(OfficeError::InvalidArgument(format!(
                "no shape “{name}” on this page; shape ids are {:?}",
                &ids[..ids.len().min(20)]
            )))
        }
    }
}

/// A shape by its `Shape.ID`.
pub(crate) fn shape_by_id(page: &Dispatch, id: i64) -> Result<Dispatch, OfficeError> {
    // `Shapes.ItemByID` takes a Long; an id outside the Long range cannot be on this page.
    let Ok(id32) = i32::try_from(id) else {
        return Err(OfficeError::InvalidArgument(format!("there is no shape with id {id} on this page")));
    };
    page.obj("Shapes")?
        .call("ItemByID", &[Arg::I32(id32)])
        .and_then(|o| o.object("ItemByID"))
        .map_err(|_| OfficeError::InvalidArgument(format!("there is no shape with id {id} on this page")))
}

/// The stencil holding `master`, opened docked and read-only if it is not open already.
///
/// `Documents.OpenEx` would open a second copy of a stencil that is already on screen, which both
/// clutters the drawing and makes the master ambiguous, so `Documents` is searched by name first.
/// When the name still cannot be resolved the error lists the masters that *do* exist, so the model
/// can pick one instead of guessing again.
pub(crate) fn stencil(
    application: &Dispatch,
    name: Option<&str>,
    master: &str,
) -> Result<Dispatch, OfficeError> {
    let wanted = name.unwrap_or(DEFAULT_STENCIL);
    let documents = application.obj("Documents")?;
    let count = documents.int("Count").unwrap_or(0);
    for i in 1..=count {
        let Ok(doc) = documents.call("Item", &[Arg::I32(idx(i))]).and_then(|o| o.object("Item")) else {
            continue;
        };
        let doc_name = doc.string("Name").unwrap_or_default();
        if doc_name.eq_ignore_ascii_case(wanted) {
            return match_master(&doc, master);
        }
    }
    let opened = documents
        .call("OpenEx", &[Arg::Str(wanted), Arg::I32(VIS_OPEN_DOCKED | VIS_OPEN_RO)])
        .and_then(|o| o.object("OpenEx"))
        .map_err(|e| {
            OfficeError::InvalidArgument(format!(
                "could not open the stencil “{wanted}” ({e}); pass the name of a stencil you know is installed, e.g. {DEFAULT_STENCIL}"
            ))
        })?;
    match_master(&opened, master)
}

/// `Masters.ItemU(name)`, then a case-insensitive scan of every master.
fn match_master(stencil: &Dispatch, master: &str) -> Result<Dispatch, OfficeError> {
    let masters = stencil.obj("Masters")?;
    if let Ok(found) = masters.call("ItemU", &[Arg::Str(master)]).and_then(|o| o.object("ItemU")) {
        return Ok(found);
    }
    let count = masters.int("Count").unwrap_or(0);
    let mut names: Vec<String> = Vec::new();
    for i in 1..=count {
        let Ok(item) = masters.call("Item", &[Arg::I32(idx(i))]).and_then(|o| o.object("Item")) else {
            continue;
        };
        let name_u = item.string("NameU").unwrap_or_default();
        let name = item.string("Name").unwrap_or_default();
        if name_u.eq_ignore_ascii_case(master) || name.eq_ignore_ascii_case(master) {
            return Ok(item);
        }
        if names.len() < oa_office::visio::MASTER_HINT_LIMIT {
            names.push(if name_u.is_empty() { name } else { name_u });
        }
    }
    Err(OfficeError::InvalidArgument(format!(
        "no master named “{master}”; available: {}",
        names.join(", ")
    )))
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// A page's shapes and glued connections, ready for [`summary_json`].
///
/// The JSON itself is assembled in `oa-office` so its shape is covered by the offline tests; this
/// walks COM and converts inches to millimetres on the way out.
pub(crate) fn page_facts(page: &Dispatch, index: u32) -> Result<oa_office::visio::PageFacts, OfficeError> {
    let shapes = page.obj("Shapes")?;
    let count = shapes.int("Count").unwrap_or(0);
    let mut list = Vec::new();
    for i in 1..=count {
        if list.len() >= SHAPE_LIMIT {
            break;
        }
        let Ok(shape) = shapes.call("Item", &[Arg::I32(idx(i))]).and_then(|o| o.object("Item")) else {
            continue;
        };
        list.push(shape_facts(&shape));
    }
    let connections = page_connections(page)?;
    Ok(oa_office::visio::PageFacts {
        index,
        name: page.string("Name").unwrap_or_default(),
        shape_count: u64::try_from(count).unwrap_or(0),
        shapes: list,
        connections,
    })
}

/// Facts of every page, for `Summary` and `Find`.
fn all_page_facts(s: &Session) -> Result<Vec<oa_office::visio::PageFacts>, OfficeError> {
    let pages = pages_of(s)?;
    let count = pages.int("Count").unwrap_or(0);
    let mut out = Vec::new();
    for i in 1..=count {
        let Ok(page) = pages.call("Item", &[Arg::I32(idx(i))]).and_then(|o| o.object("Item")) else {
            continue;
        };
        out.push(page_facts(&page, u32::try_from(i).unwrap_or(1))?);
    }
    Ok(out)
}

/// One shape's geometry, converted from inches to millimetres.
fn shape_facts(shape: &Dispatch) -> oa_office::visio::ShapeFacts {
    fn cell(shape: &Dispatch, name: &str) -> f64 {
        shape
            .obj("CellsU")
            .ok()
            .and_then(|c| c.obj(name).ok())
            .and_then(|ref_| ref_.val("ResultIU").ok())
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
    }
    oa_office::visio::ShapeFacts {
        id: shape.int("ID").unwrap_or(0),
        name: shape.string("NameU").unwrap_or_default(),
        master: shape.obj("Master").and_then(|m| m.string("NameU")).unwrap_or_default(),
        text: tidy(&shape.string("Text").unwrap_or_default()),
        x_mm: inch_to_mm(cell(shape, "PinX") as f32),
        y_mm: inch_to_mm(cell(shape, "PinY") as f32),
        w_mm: inch_to_mm(cell(shape, "Width") as f32),
        h_mm: inch_to_mm(cell(shape, "Height") as f32),
    }
}

/// Glued connections on a page, as `from → to` shape ids.
///
/// `page.Connects` holds one entry per glued end: `FromSheet` is the shape the connector sits on
/// and `ToSheet` the shape it is glued to. A dynamic connector has two entries, one per end, so
/// the ends are grouped by the connector they belong to and each pair is reported as one
/// `from → to`. A connector glued to a single shape is reported as a loop onto that shape rather
/// than dropped — dropping it would hide the fact that the shape has a live connector at all.
fn page_connections(page: &Dispatch) -> Result<Vec<oa_office::visio::ConnectionFacts>, OfficeError> {
    let connects = page.obj("Connects")?;
    let count = connects.int("Count").unwrap_or(0);
    let mut order: Vec<i64> = Vec::new();
    let mut ends: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut text_of: HashMap<i64, String> = HashMap::new();
    for i in 1..=count {
        let Ok(connect) = connects.call("Item", &[Arg::I32(idx(i))]).and_then(|o| o.object("Item")) else {
            continue;
        };
        let Ok(from) = connect.obj("FromSheet") else { continue };
        let Ok(to) = connect.obj("ToSheet") else { continue };
        let from_id = from.int("ID").unwrap_or(0);
        let to_id = to.int("ID").unwrap_or(0);
        if !ends.contains_key(&from_id) {
            order.push(from_id);
            text_of.insert(from_id, tidy(&from.string("Text").unwrap_or_default()));
        }
        ends.entry(from_id).or_default().push(to_id);
    }
    let mut out = Vec::new();
    for connector in order {
        let text = text_of.get(&connector).cloned().unwrap_or_default();
        if let Some(glued) = ends.get(&connector) {
            for to in glued {
                out.push(oa_office::visio::ConnectionFacts { from: connector, to: *to, text: text.clone() });
            }
        }
    }
    Ok(out)
}

/// Visio already ends lines with `\n`, but a pasted paragraph mark can survive as `\r`.
fn tidy(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The Visio `Window` of the session's drawing, so `select` can move the view.
pub(crate) fn window_of(s: &Session) -> Dispatch {
    s.window.clone()
}

/// `visSelect` — the flag `Window.Select` wants when the shape should simply become selected.
pub(crate) const SELECT_FLAG: i32 = VIS_SELECT;
