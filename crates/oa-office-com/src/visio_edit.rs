//! Visio editing: turn the Visio [`EditOp`]s into Visio object-model calls.
//!
//! A whole batch runs inside one undo scope — `Application.BeginUndoScope(label)` …
//! `Application.EndUndoScope(scope, true)` — so one Ctrl+Z in Visio rolls back everything the step
//! did. If the batch fails part-way the scope is closed with `false`, which rolls the partial work
//! back by itself; the user is never left with half a diagram and no way to undo it.
//!
//! Coordinates are millimetres on the way in and inches on the way to the object model
//! ([`oa_office::visio::mm_to_inch`]); colours are formulas written through `CellsU(...).FormulaU`
//! ([`oa_office::visio::visio_rgb`]). Both translations are pure and tested in `oa-office`.
//!
//! Shapes dropped in a batch are remembered under the `key` the agent chose, so a later
//! `Connect { from: "start" }` in the same batch finds the shape the agent just dropped — Visio
//! assigns ids we cannot predict, so a key is the only handle the agent has on a new shape.

use std::collections::HashMap;

use oa_office::{EditOp, EditReport, OfficeError, Target, UndoToken};

use crate::dispatch::{Arg, Dispatch};
use crate::session::{ApplyCtx, Session};
use crate::visio::{
    idx, mm_to_inch, mm_to_pt, page_at, pages_of, shape_on_page, stencil, visio_rgb,
    VIS_AUTO_CONNECT_DIR_NONE, VIS_PLO_PLACE_STYLE, VIS_ROW_PAGE_LAYOUT, VIS_SECTION_OBJECT,
};

/// Apply a batch inside one undo scope.
pub(crate) fn apply(s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError> {
    let scope = begin_undo_scope(&s.application, ctx.label);

    let mut chars = 0u64;
    let mut affected: Vec<String> = Vec::new();
    let mut cancelled = false;
    // Keys chosen by `DropShape`, so later ops in the same batch can name a shape they created.
    let mut keys: HashMap<String, Dispatch> = HashMap::new();

    let result = run(s, ops, ctx, &mut keys, &mut chars, &mut affected, &mut cancelled);

    if let Err(e) = result {
        if let Some(scope) = scope {
            end_undo_scope(&s.application, scope, false);
        }
        return Err(e);
    }
    if let Some(scope) = scope {
        end_undo_scope(&s.application, scope, true);
    }

    Ok(EditReport {
        undo: UndoToken::UndoGroup { session: s.id, label: ctx.label.to_owned(), count: 1 },
        summary: summarize(ops, chars),
        chars_written: chars,
        cancelled,
        affected,
        snapshot: None,
    })
}

/// Walk the batch, stopping at a cancellation.
fn run(
    s: &Session,
    ops: &[EditOp],
    ctx: &ApplyCtx<'_>,
    keys: &mut HashMap<String, Dispatch>,
    chars: &mut u64,
    affected: &mut Vec<String>,
    cancelled: &mut bool,
) -> Result<(), OfficeError> {
    for op in ops {
        if ctx.control.is_cancelled() {
            *cancelled = true;
            return Ok(());
        }
        let outcome = one(s, op, ctx, keys)?;
        *chars += outcome.chars;
        if let Some(where_) = outcome.affected {
            affected.push(where_);
        }
    }
    Ok(())
}

/// What one operation did.
struct Outcome {
    chars: u64,
    affected: Option<String>,
}

impl Outcome {
    fn at(where_: impl Into<String>) -> Outcome {
        Outcome { chars: 0, affected: Some(where_.into()) }
    }
}

fn one(
    s: &Session,
    op: &EditOp,
    _ctx: &ApplyCtx<'_>,
    keys: &mut HashMap<String, Dispatch>,
) -> Result<Outcome, OfficeError> {
    match op {
        EditOp::DropShape { page, master, stencil: stencil_name, x_mm, y_mm, w_mm, h_mm, text, key } => {
            let page_obj = page_at(s, *page)?;
            let master_obj = stencil(&s.application, stencil_name.as_deref(), master)?;
            let shape = page_obj
                .call("Drop", &[Arg::Obj(&master_obj), Arg::F64(f64::from(mm_to_inch(*x_mm))), Arg::F64(f64::from(mm_to_inch(*y_mm)))])?
                .object("Drop")?;
            if let Some(w) = w_mm {
                shape.put("Width", Arg::F64(f64::from(mm_to_inch(*w))))?;
            }
            if let Some(h) = h_mm {
                shape.put("Height", Arg::F64(f64::from(mm_to_inch(*h))))?;
            }
            let mut chars = 0u64;
            if let Some(text) = text {
                shape.put("Text", Arg::Str(text))?;
                chars = text.chars().count() as u64;
            }
            if let Some(key) = key {
                keys.insert(key.clone(), shape.clone());
            }
            let id = shape.int("ID").unwrap_or(0);
            if let Some(key) = key {
                // The key is what the agent will use later, so the step card names both.
                Ok(Outcome { chars, affected: Some(format!("page {page}: “{key}” ({master}, id {id})")) })
            } else {
                Ok(Outcome { chars, affected: Some(format!("page {page}: {master} (id {id})")) })
            }
        }
        EditOp::Connect { page, from, to, text } => {
            let page_obj = page_at(s, *page)?;
            let from_shape = shape_on_page(&page_obj, from, keys)?;
            let to_shape = shape_on_page(&page_obj, to, keys)?;
            // `AutoConnect(Shape, [AutoPos], [Route])`; `visAutoConnectDirNone` lets Visio glue
            // the ends that make sense, which is what a dynamic connector is for.
            from_shape.call("AutoConnect", &[Arg::Obj(&to_shape), Arg::I32(VIS_AUTO_CONNECT_DIR_NONE)])?;
            // `AutoConnect` returns the connector, but older Visio builds return nothing; the last
            // shape on the page is then the connector that was just added.
            let shapes = page_obj.obj("Shapes")?;
            let count = shapes.int("Count").unwrap_or(0);
            let connector = shapes
                .call("Item", &[Arg::I32(idx(count.max(1)))])?
                .object("Item")?;
            let mut chars = 0u64;
            if let Some(text) = text {
                connector.put("Text", Arg::Str(text))?;
                chars = text.chars().count() as u64;
            }
            Ok(Outcome { chars, affected: Some(format!("page {page}: {from:?} → {to:?}")) })
        }
        EditOp::SetShapeText { page, shape, text } => {
            let page_obj = page_at(s, *page)?;
            shape_on_page(&page_obj, shape, keys)?.put("Text", Arg::Str(text))?;
            Ok(Outcome { chars: text.chars().count() as u64, affected: Some(format!("page {page}: {shape:?}")) })
        }
        EditOp::PlaceShape { page, shape, x_mm, y_mm, w_mm, h_mm } => {
            let page_obj = page_at(s, *page)?;
            let shape_obj = shape_on_page(&page_obj, shape, keys)?;
            if let Some(w) = w_mm {
                shape_obj.put("Width", Arg::F64(f64::from(mm_to_inch(*w))))?;
            }
            if let Some(h) = h_mm {
                shape_obj.put("Height", Arg::F64(f64::from(mm_to_inch(*h))))?;
            }
            if let Some(x) = x_mm {
                cell(&shape_obj, "PinX")?.put("ResultIU", Arg::F64(f64::from(mm_to_inch(*x))))?;
            }
            if let Some(y) = y_mm {
                cell(&shape_obj, "PinY")?.put("ResultIU", Arg::F64(f64::from(mm_to_inch(*y))))?;
            }
            Ok(Outcome::at(format!("page {page}: {shape:?}")))
        }
        EditOp::DeleteShape { page, shape } => {
            let page_obj = page_at(s, *page)?;
            shape_on_page(&page_obj, shape, keys)?.call("Delete", &[])?;
            Ok(Outcome::at(format!("page {page}: deleted {shape:?}")))
        }
        EditOp::StyleShape { page, shape, fill, line, line_mm } => {
            let page_obj = page_at(s, *page)?;
            let shape_obj = shape_on_page(&page_obj, shape, keys)?;
            if let Some(color) = fill {
                formula(&shape_obj, "FillForegnd", &visio_rgb(color).map_err(OfficeError::InvalidArgument)?)?;
            }
            if let Some(color) = line {
                formula(&shape_obj, "LineColor", &visio_rgb(color).map_err(OfficeError::InvalidArgument)?)?;
            }
            if let Some(width) = line_mm {
                // A stroke width is a length too, but Visio wants it in points, not inches.
                formula(&shape_obj, "LineWeight", &format!("{} pt", mm_to_pt(*width)))?;
            }
            Ok(Outcome::at(format!("page {page}: {shape:?}")))
        }
        EditOp::AddPage { name } => {
            let pages = pages_of(s)?;
            let page = pages.call("Add", &[])?.object("Add")?;
            let label = match name {
                Some(name) => {
                    page.put("NameU", Arg::Str(name))?;
                    name.clone()
                }
                None => page.string("Name").unwrap_or_else(|_| "new page".into()),
            };
            Ok(Outcome::at(format!("added page “{label}”")))
        }
        EditOp::LayoutPage { page, style } => {
            let code = oa_office::visio::place_style_code(style).map_err(OfficeError::InvalidArgument)?;
            let page_obj = page_at(s, *page)?;
            page_obj
                .call(
                    "CellsSRC",
                    &[Arg::I32(VIS_SECTION_OBJECT), Arg::I32(VIS_ROW_PAGE_LAYOUT), Arg::I32(VIS_PLO_PLACE_STYLE)],
                )?
                .object("CellsSRC")?
                .put("FormulaU", Arg::Str(&code.to_string()))?;
            page_obj.call("Layout", &[])?;
            Ok(Outcome::at(format!("page {page}: laid out “{style}”")))
        }
        other => Err(OfficeError::Unsupported(format!(
            "Visio has no such operation: {other:?}; use drop_shape, connect, set_shape_text, place_shape, style_shape, delete_shape, add_page or layout_page"
        ))),
    }
}

/// `Shape.CellsU(name)`.
pub(crate) fn cell(shape: &Dispatch, name: &str) -> Result<Dispatch, OfficeError> {
    shape.obj("CellsU")?.obj(name)
}

/// Write a cell formula.
pub(crate) fn formula(shape: &Dispatch, name: &str, value: &str) -> Result<(), OfficeError> {
    cell(shape, name)?.put("FormulaU", Arg::Str(value))
}

/// `Application.BeginUndoScope(Label)` — the scope id, or `None` when Visio refuses (a modal
/// dialog, or a build without undo scopes). Without a scope the batch still applies; it just takes
/// several Ctrl+Z to undo.
fn begin_undo_scope(application: &Dispatch, label: &str) -> Option<i32> {
    application
        .call("BeginUndoScope", &[Arg::Str(label)])
        .ok()?
        .value()
        .as_i64()
        .and_then(|v| i32::try_from(v).ok())
}

/// `Application.EndUndoScope(Scope, [Succeed])`; `false` rolls the scope's work back.
fn end_undo_scope(application: &Dispatch, scope: i32, succeed: bool) {
    let _ = application.call("EndUndoScope", &[Arg::I32(scope), Arg::Bool(succeed)]);
}

/// Undo one batch: `Application.Undo` takes the number of undo *units*, and one batch is one scope.
pub(crate) fn undo(s: &Session, token: &UndoToken) -> Result<(), OfficeError> {
    let count = match token {
        UndoToken::UndoGroup { count, .. } => (*count).max(1),
        _ => 1,
    };
    s.application
        .call("Undo", &[Arg::I32(i32::try_from(count).unwrap_or(1))])
        .map_err(|e| OfficeError::Unsupported(format!("Visio refused to undo this step ({e}); press Ctrl+Z in Visio")))?;
    Ok(())
}

/// Reveal a target in the window (the step card's "locate" button).
///
/// `Window.Select` only works on the page the window is showing, so the page is switched to first.
pub(crate) fn select(s: &Session, target: &Target) -> Result<(), OfficeError> {
    let window = &s.window;
    match target {
        Target::Slide { index } => {
            let page = page_at(s, *index)?;
            window.put("Page", Arg::Obj(&page))?;
        }
        Target::Shape { slide: page, shape } => {
            let page_obj = page_at(s, *page)?;
            window.put("Page", Arg::Obj(&page_obj))?;
            let shape_obj = shape_on_page(&page_obj, shape, &HashMap::new())?;
            window.call("Select", &[Arg::Obj(&shape_obj), Arg::I32(crate::visio::SELECT_FLAG)])?;
        }
        other => return Err(OfficeError::Unsupported(format!("Visio has no such location: {other:?}"))),
    }
    Ok(())
}

/// One-line description of a batch, shown on the step card and fed back to the model.
fn summarize(ops: &[EditOp], chars: u64) -> String {
    if ops.len() == 1 {
        return match &ops[0] {
            EditOp::DropShape { master, page, .. } => format!("dropped a {master} on page {page}"),
            EditOp::Connect { page, .. } => format!("connected two shapes on page {page}"),
            EditOp::SetShapeText { .. } => format!("wrote {chars} characters into a shape"),
            EditOp::PlaceShape { .. } => "moved a shape".to_owned(),
            EditOp::DeleteShape { .. } => "deleted a shape".to_owned(),
            EditOp::StyleShape { .. } => "restyled a shape".to_owned(),
            EditOp::AddPage { name } => match name {
                Some(name) => format!("added page “{name}”"),
                None => "added a page".to_owned(),
            },
            EditOp::LayoutPage { style, .. } => format!("laid the page out ({style})"),
            other => op_name(other).to_owned(),
        };
    }
    format!("{} changes, {chars} characters written", ops.len())
}

/// Operation name without its payload, for summaries.
fn op_name(op: &EditOp) -> &'static str {
    match op {
        EditOp::DropShape { .. } => "dropped a shape",
        EditOp::Connect { .. } => "connected shapes",
        EditOp::SetShapeText { .. } => "wrote shape text",
        EditOp::PlaceShape { .. } => "placed a shape",
        EditOp::DeleteShape { .. } => "deleted a shape",
        EditOp::StyleShape { .. } => "styled a shape",
        EditOp::AddPage { .. } => "added a page",
        EditOp::LayoutPage { .. } => "laid out the page",
        _ => "changed the drawing",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_reference_survives_json_the_way_the_model_writes_it() {
        let by_index: oa_office::ShapeRef = serde_json::from_str("3").expect("an id is a bare number");
        assert_eq!(by_index, oa_office::ShapeRef::Index(3));
        let by_name: oa_office::ShapeRef = serde_json::from_str("\"start\"").expect("a name is a string");
        assert_eq!(by_name, oa_office::ShapeRef::Name("start".into()));
        assert_eq!(serde_json::to_string(&oa_office::ShapeRef::Index(3)).expect("ser"), "3");
    }

    #[test]
    fn a_drop_round_trips_through_json() {
        let raw = serde_json::json!({
            "op": "drop_shape", "page": 1, "master": "Process", "stencil": null,
            "x_mm": 100.0, "y_mm": 200.0, "w_mm": 40.0, "h_mm": 20.0,
            "text": "开始", "key": "p1"
        });
        let op: EditOp = serde_json::from_value(raw.clone()).expect("drop_shape parses");
        assert!(matches!(&op, EditOp::DropShape { page: 1, master, x_mm, y_mm, text: Some(t), key: Some(k), .. }
            if master == "Process" && (*x_mm - 100.0).abs() < 1e-6 && (*y_mm - 200.0).abs() < 1e-6 && t == "开始" && k == "p1"));
        let back = serde_json::to_value(&op).expect("ser");
        assert_eq!(back["op"], "drop_shape", "op names are snake_case");
        assert_eq!(back["key"], "p1");
    }

    #[test]
    fn connect_and_layout_parse_from_model_json() {
        let connect: EditOp = serde_json::from_str(
            r#"{"op":"connect","page":1,"from":"start","to":{"index":7},"text":"yes"}"#,
        )
        .expect("connect parses");
        assert!(matches!(&connect, EditOp::Connect { page: 1, from: oa_office::ShapeRef::Name(f), to: oa_office::ShapeRef::Index(7), text: Some(t) } if f == "start" && t == "yes"));
        let layout: EditOp = serde_json::from_str(r#"{"op":"layout_page","page":2,"style":"flowchart"}"#).expect("layout parses");
        assert!(matches!(&layout, EditOp::LayoutPage { page: 2, style } if style == "flowchart"));
    }

    #[test]
    fn deleting_a_shape_is_destructive() {
        let del = EditOp::DeleteShape { page: 1, shape: oa_office::ShapeRef::Index(4) };
        assert!(del.is_destructive(), "a deleted shape takes its connectors with it");
        assert!(!EditOp::AddPage { name: None }.is_destructive());
        assert!(!EditOp::DropShape {
            page: 1,
            master: "Rectangle".into(),
            stencil: None,
            x_mm: 0.0,
            y_mm: 0.0,
            w_mm: None,
            h_mm: None,
            text: None,
            key: None,
        }
        .is_destructive());
    }

    #[test]
    fn every_new_op_name_is_snake_case_and_round_trips() {
        let ops = vec![
            (
                EditOp::DropShape {
                    page: 1,
                    master: "Decision".into(),
                    stencil: Some("BASFLO_M.VSSX".into()),
                    x_mm: 10.0,
                    y_mm: 20.0,
                    w_mm: Some(30.0),
                    h_mm: Some(15.0),
                    text: Some("ok?".into()),
                    key: Some("d1".into()),
                },
                "drop_shape",
            ),
            (EditOp::Connect { page: 1, from: oa_office::ShapeRef::Index(1), to: oa_office::ShapeRef::Index(2), text: None }, "connect"),
            (EditOp::SetShapeText { page: 1, shape: oa_office::ShapeRef::Name("a".into()), text: "x".into() }, "set_shape_text"),
            (EditOp::PlaceShape { page: 1, shape: oa_office::ShapeRef::Index(2), x_mm: Some(1.0), y_mm: None, w_mm: None, h_mm: Some(2.0) }, "place_shape"),
            (EditOp::DeleteShape { page: 1, shape: oa_office::ShapeRef::Index(2) }, "delete_shape"),
            (EditOp::StyleShape { page: 1, shape: oa_office::ShapeRef::Index(2), fill: Some("#FF0000".into()), line: None, line_mm: Some(0.35) }, "style_shape"),
            (EditOp::AddPage { name: Some("流程".into()) }, "add_page"),
            (EditOp::LayoutPage { page: 1, style: "radial".into() }, "layout_page"),
        ];
        for (op, name) in ops {
            let v = serde_json::to_value(&op).expect("ser");
            assert_eq!(v["op"], name, "{name}");
            let back: EditOp = serde_json::from_value(v).expect("de");
            assert_eq!(back, op, "{name} round trip");
        }
    }

    #[test]
    fn summaries_name_what_the_batch_did() {
        let drop = EditOp::DropShape {
            page: 2,
            master: "Process".into(),
            stencil: None,
            x_mm: 0.0,
            y_mm: 0.0,
            w_mm: None,
            h_mm: None,
            text: None,
            key: None,
        };
        assert_eq!(summarize(std::slice::from_ref(&drop), 0), "dropped a Process on page 2");
        let add = EditOp::AddPage { name: Some("流程".into()) };
        assert_eq!(summarize(&[add], 0), "added page “流程”");
        let layout = EditOp::LayoutPage { page: 1, style: "hierarchy".into() };
        assert_eq!(summarize(&[layout], 0), "laid the page out (hierarchy)");
        assert_eq!(summarize(&[drop.clone(), drop], 7), "2 changes, 7 characters written");
        assert_eq!(op_name(&EditOp::DeleteShape { page: 1, shape: oa_office::ShapeRef::Index(1) }), "deleted a shape");
        assert_eq!(op_name(&EditOp::WriteText { target: Target::Selection, at: oa_office::InsertAt::End, text: String::new(), style: None, format: None }), "changed the drawing", "a non-Visio op falls back");
    }

    #[test]
    fn indices_reach_com_as_one_based_i32() {
        assert_eq!(idx(0), 1, "Visio collections reject 0");
        assert_eq!(idx(1), 1);
        assert_eq!(idx(42), 42);
        assert_eq!(idx(-3), 1, "a negative index falls back to the first item");
        assert_eq!(idx(i64::from(u32::MAX)), 1, "an index COM cannot express falls back to the first item");
    }

    #[test]
    fn undo_counts_never_ask_for_zero_undos() {
        // `undo` itself needs a running Visio; what can be checked offline is the count it derives.
        let session = oa_office::DocSession(1);
        let token = UndoToken::UndoGroup { session, label: "x".into(), count: 0 };
        let count = match token {
            UndoToken::UndoGroup { count, .. } => count.max(1),
            _ => 1,
        };
        assert_eq!(count, 1);
    }

    #[test]
    fn visio_constants_match_the_object_model() {
        assert_eq!(crate::visio::VIS_AUTO_CONNECT_DIR_NONE, 0, "visAutoConnectDirNone");
        assert_eq!(crate::visio::VIS_SECTION_OBJECT, 1, "visSectionObject");
        assert_eq!(crate::visio::VIS_ROW_PAGE_LAYOUT, 24, "visRowPageLayout");
        assert_eq!(crate::visio::VIS_PLO_PLACE_STYLE, 5, "visPLOPlaceStyle");
        assert_eq!(crate::visio::VIS_SELECT, 2, "visSelect");
    }

    #[test]
    fn colours_and_units_used_by_the_adapter_are_the_pure_helpers() {
        // The adapter writes exactly what `oa-office` produces; this pins the wiring.
        assert_eq!(visio_rgb("#0000FF").expect("ok"), "RGB(0,0,255)");
        assert!((mm_to_inch(254.0) - 10.0).abs() < 1e-4);
        assert!((mm_to_pt(25.4) - 72.0).abs() < 1e-3);
        assert!(visio_rgb("blue").is_err());
    }
}
