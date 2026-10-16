//! `publisher.edit` (S4): many changes to the active publication in one call and one undo step —
//! page size, pages, backgrounds, shapes with the PowerPoint style vocabulary (two-colour
//! gradients, shadow, glow, soft edges, reflection, 3-D), freeforms, WordArt, pictures cropped to
//! fill a box, text formatted down to a few characters, text flowing through linked frames over
//! as many new pages as it needs, page numbers on the master page, and a whole book.
//!
//! The operations are checked by `oa_office::pubkit` before Publisher is asked. They run in the
//! user's visible Publisher, so the publication grows on screen; if one fails, everything the call
//! did is undone and the error names the operation.
//!
//! Object-model facts used here were read from the installed type library (MSPUB.TLB) and tried
//! in Publisher 2021 (16.0.14334): `PbParagraphAlignmentType` left 0 / center 1 / right 2 /
//! justified 6; `PbVerticalTextAlignmentType` top 0 / center 1 / bottom 2; `PbTextAutoFitType`
//! none 0 / shrink on overflow 1 / grow 3; `PbLineSpacingRule` multiple 5; page backgrounds need
//! `Background.Create()` first; picture crops are in points of the unscaled picture; frames link
//! through `NextLinkedTextFrame` (put by reference) and report `Overflowing`.

use oa_office::Color;
use oa_office::OfficeError;
use oa_office::pptkit::{PathStep, ShapeStyle, parse_path, polygon};
use oa_office::pubkit::{
    Chapter, CoverLook, NumberPlace, PubFrame, PubOp, TextPart, TextStyle, ZOrder, cover_crop, is_cjk,
    number_box, publisher_text, validate_batch,
};
use oa_office::vocab::{AutoFit, PageNumberStyle, VerticalAlign};
use serde::Deserialize;
use serde_json::{Value, json};

use super::publisher::{active, alignment, page, page_after, shape_named};
use super::{Done, args};
use crate::dispatch::{Arg, Dispatch};
use crate::ppt_edit::draw::{Gradients, apply_style_with, known_autoshape, two_color_gradient};

const MSO_TRUE: i32 = -1;
const MSO_FALSE: i32 = 0;
/// `PbTextOrientation.pbTextOrientationHorizontal`
const PB_HORIZONTAL: i32 = 1;
/// `PbPageNumberType.pbPageNumberCurrent`
const PB_PAGE_NUMBER_CURRENT: i32 = 1;
/// `PbLineSpacingRule.pbLineSpacingMultiple`
const PB_LINE_SPACING_MULTIPLE: i32 = 5;
/// `PbTabAlignmentType.pbTabAlignmentTrailing`, `PbTabLeaderType.pbTabLeaderDot`
const PB_TAB_TRAILING: i32 = 2;
const PB_TAB_LEADER_DOT: i32 = 1;
/// The name of the page-number box this tool puts on master pages (found again, never doubled).
const NUMBER_BOX: &str = "OctoAgent Page Number";

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditArgs {
    /// Operations, applied in order; the whole call is one undo step, undone entirely if one fails.
    ops: Vec<PubOp>,
}

/// The check before the approval: the batch parses and every operation is valid.
pub(crate) fn check(v: &Value) -> Result<(), OfficeError> {
    let a: EditArgs = args(v)?;
    validate_batch(&a.ops).map_err(OfficeError::InvalidArgument)
}

pub(crate) fn run(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: EditArgs = args(v)?;
    validate_batch(&a.ops).map_err(OfficeError::InvalidArgument)?;
    let doc = active(app)?;
    let undo_before = doc.int("UndoActionsAvailable").ok();
    let began = doc
        .call("BeginCustomUndoAction", &[Arg::Str("OctoAgent: publisher.edit")])
        .is_ok();
    let mut results = Vec::new();
    let mut failure = None;
    for (i, op) in a.ops.iter().enumerate() {
        if super::cancelled() {
            failure = Some((
                i,
                op.name(),
                OfficeError::InvalidArgument("cancelled by the user".into()),
            ));
            break;
        }
        match apply(&doc, op) {
            Ok(r) => results.push(r),
            Err(e) => {
                failure = Some((i, op.name(), e));
                break;
            }
        }
    }
    if began {
        let _ = doc.call("EndCustomUndoAction", &[]);
    }
    if let Some((i, name, e)) = failure {
        let grew = match (undo_before, doc.int("UndoActionsAvailable").ok()) {
            (Some(b), Some(a)) => a > b,
            _ => false,
        };
        let undone = (began && (grew || !results.is_empty())) && doc.call("Undo", &[Arg::I32(1)]).is_ok();
        let tail = if undone {
            "; everything this call changed was undone"
        } else if results.is_empty() {
            ""
        } else {
            "; the operations before it were applied (Ctrl+Z undoes them as one step)"
        };
        let prefix = format!("ops[{}] ({name})", i + 1);
        return Err(match e {
            OfficeError::InvalidArgument(m) => OfficeError::InvalidArgument(format!("{prefix}: {m}{tail}")),
            OfficeError::Com(m) => OfficeError::Com(format!("{prefix}: {m}{tail}")),
            OfficeError::UnknownMember(m) => OfficeError::UnknownMember(format!("{prefix}: {m}{tail}")),
            OfficeError::Unsupported(m) => OfficeError::Unsupported(format!("{prefix}: {m}{tail}")),
            other => other,
        });
    }
    let pages = doc.obj("Pages")?.int("Count")?;
    let n = results.len();
    Ok(Done::counted(
        json!({ "ok": true, "pages": pages, "results": results }),
        n,
    ))
}

fn apply(doc: &Dispatch, op: &PubOp) -> Result<Value, OfficeError> {
    match op {
        PubOp::PageSetup {
            paper,
            width_pt,
            height_pt,
            landscape,
        } => {
            let setup = doc.obj("PageSetup")?;
            let (mut w, mut h) = match (paper, width_pt, height_pt) {
                (Some(p), ..) => p.size_pt(),
                (None, Some(w), Some(h)) => (*w, *h),
                _ => (
                    setup.val("PageWidth")?.as_f64().unwrap_or(612.0) as f32,
                    setup.val("PageHeight")?.as_f64().unwrap_or(792.0) as f32,
                ),
            };
            if let Some(l) = landscape
                && *l != (w > h)
            {
                std::mem::swap(&mut w, &mut h);
            }
            setup.put("PageWidth", pt(w))?;
            setup.put("PageHeight", pt(h))?;
            Ok(json!({ "width_pt": w, "height_pt": h }))
        }
        PubOp::AddPages { count, after } => {
            let pages = doc.obj("Pages")?;
            let total = pages.int("Count")?;
            let (after, _) = page_after(*after, total)?;
            pages.call(
                "Add",
                &[Arg::I32(to_i32(i64::from(*count))), Arg::I32(to_i32(after))],
            )?;
            Ok(json!({ "first_new_page": after + 1, "pages": total + i64::from(*count) }))
        }
        PubOp::DeletePages { pages } => {
            let total = doc.obj("Pages")?.int("Count")?;
            let mut list: Vec<u32> = pages.clone();
            list.sort_unstable();
            list.dedup();
            if list.len() as i64 >= total {
                return Err(OfficeError::InvalidArgument(
                    "a publication keeps at least one page".into(),
                ));
            }
            for p in list.iter().rev() {
                page(doc, Some(*p))?.call("Delete", &[])?;
            }
            Ok(json!({ "deleted": list }))
        }
        PubOp::Background {
            pages,
            all,
            color,
            gradient,
            picture,
        } => {
            let mut targets = Vec::new();
            if *all {
                let masters = doc.obj("MasterPages")?;
                for i in 1..=masters.int("Count")? {
                    targets.push(
                        masters
                            .call("Item", &[Arg::I32(to_i32(i))])?
                            .object("MasterPage")?,
                    );
                }
            } else {
                for p in pages {
                    targets.push(page(doc, Some(*p))?);
                }
            }
            let look = CoverLook {
                color: *color,
                gradient: gradient.clone(),
                picture: picture.clone(),
                text_color: None,
            };
            for t in &targets {
                set_background(t, &look)?;
            }
            Ok(json!({ "backgrounds": targets.len() }))
        }
        PubOp::AddShape {
            page: p,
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
            let kind = known_autoshape(shape)?;
            let s = page(doc, Some(*p))?
                .obj("Shapes")?
                .call(
                    "AddShape",
                    &[
                        Arg::I32(kind),
                        pt(*left_pt),
                        pt(*top_pt),
                        pt(*width_pt),
                        pt(*height_pt),
                    ],
                )?
                .object("AddShape")?;
            finish(&s, name.as_deref(), style.as_ref(), *rotation_deg)?;
            if let Some(t) = text {
                set_text(&s, t, false)?;
            }
            if let Some(f) = frame {
                apply_frame(&s, f)?;
            }
            if let Some(ts) = text_style {
                apply_text_style(&text_range(&s)?, ts)?;
            }
            set_adjustments(&s, adjustments)?;
            Ok(json!({ "shape": s.string("Name").unwrap_or_default(), "page": p }))
        }
        PubOp::AddTextBox {
            page: p,
            text,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            name,
            style,
            text_style,
            frame,
            rotation_deg,
        } => {
            let s = text_box(&page(doc, Some(*p))?, [*left_pt, *top_pt, *width_pt, *height_pt])?;
            finish(&s, name.as_deref(), style.as_ref(), *rotation_deg)?;
            if let Some(f) = frame {
                apply_frame(&s, f)?;
            }
            set_text(&s, text, false)?;
            if let Some(ts) = text_style {
                apply_text_style(&text_range(&s)?, ts)?;
            }
            Ok(json!({
                "shape": s.string("Name").unwrap_or_default(),
                "page": p,
                "overflowing": s.obj("TextFrame")?.int("Overflowing").unwrap_or(0) == i64::from(MSO_TRUE),
            }))
        }
        PubOp::AddFreeform {
            page: p,
            path,
            points_pt,
            name,
            style,
        } => {
            let steps = match path {
                Some(path) => parse_path(path),
                None => polygon(points_pt, true),
            }
            .map_err(OfficeError::InvalidArgument)?;
            let s = freeform(&page(doc, Some(*p))?.obj("Shapes")?, &steps)?;
            finish(&s, name.as_deref(), style.as_ref(), None)?;
            Ok(json!({ "shape": s.string("Name").unwrap_or_default(), "page": p }))
        }
        PubOp::WordArt {
            page: p,
            text,
            preset,
            font,
            size_pt,
            bold,
            italic,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            name,
            style,
            rotation_deg,
        } => {
            let font = font.clone().unwrap_or_else(|| {
                if is_cjk(text) {
                    "微软雅黑"
                } else {
                    "Arial Black"
                }
                .to_owned()
            });
            // AddTextEffect(PresetTextEffect, Text, FontName, FontSize, FontBold, FontItalic, Left, Top)
            let s = page(doc, Some(*p))?
                .obj("Shapes")?
                .call(
                    "AddTextEffect",
                    &[
                        Arg::I32(i32::from(*preset)),
                        Arg::Str(text),
                        Arg::Str(&font),
                        pt(size_pt.unwrap_or(36.0)),
                        Arg::I32(mso(*bold)),
                        Arg::I32(mso(*italic)),
                        pt(*left_pt),
                        pt(*top_pt),
                    ],
                )?
                .object("AddTextEffect")?;
            if let Some(w) = width_pt {
                s.put("Width", pt(*w))?;
            }
            if let Some(h) = height_pt {
                s.put("Height", pt(*h))?;
            }
            finish(&s, name.as_deref(), style.as_ref(), *rotation_deg)?;
            Ok(json!({ "shape": s.string("Name").unwrap_or_default(), "page": p }))
        }
        PubOp::Picture {
            page: p,
            path,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            crop_pt,
            name,
            style,
        } => {
            if !std::path::Path::new(path.trim()).is_file() {
                return Err(OfficeError::InvalidArgument(format!("no picture at {path}")));
            }
            // AddPicture(Filename, LinkToFile, SaveWithDocument, Left, Top): natural size first.
            let s = page(doc, Some(*p))?
                .obj("Shapes")?
                .call(
                    "AddPicture",
                    &[
                        Arg::Str(path.trim()),
                        Arg::I32(MSO_FALSE),
                        Arg::I32(MSO_TRUE),
                        pt(*left_pt),
                        pt(*top_pt),
                    ],
                )?
                .object("AddPicture")?;
            let w0 = s.val("Width")?.as_f64().unwrap_or(0.0) as f32;
            let h0 = s.val("Height")?.as_f64().unwrap_or(0.0) as f32;
            let picture = s.obj("PictureFormat")?;
            match (width_pt, height_pt) {
                (Some(w), Some(h)) => {
                    let ((sw, sh), crop) = cover_crop(w0, h0, *w, *h)
                        .ok_or_else(|| OfficeError::InvalidArgument("the picture has no size".into()))?;
                    let _ = s.put("LockAspectRatio", Arg::I32(MSO_FALSE));
                    s.put("Width", pt(sw))?;
                    s.put("Height", pt(sh))?;
                    crop_picture(&picture, crop)?;
                }
                (Some(w), None) => {
                    s.put("Width", pt(*w))?;
                    s.put("Height", pt(h0 * w / w0.max(0.01)))?;
                }
                (None, Some(h)) => {
                    s.put("Height", pt(*h))?;
                    s.put("Width", pt(w0 * h / h0.max(0.01)))?;
                }
                (None, None) => {}
            }
            if let Some(c) = crop_pt {
                crop_picture(&picture, *c)?;
            }
            // Cropping moves the picture's edges; put its top-left back where it was asked.
            s.put("Left", pt(*left_pt))?;
            s.put("Top", pt(*top_pt))?;
            finish(&s, name.as_deref(), style.as_ref(), None)?;
            Ok(json!({
                "shape": s.string("Name").unwrap_or_default(),
                "page": p,
                "width_pt": s.val("Width").unwrap_or(Value::Null),
                "height_pt": s.val("Height").unwrap_or(Value::Null),
            }))
        }
        PubOp::FormatText {
            page: p,
            shape,
            part,
            text_style,
        } => {
            let s = shape_named(doc, Some(*p), shape)?;
            let range = text_range(&s)?;
            let parts = text_parts(&range, part.as_ref())?;
            for r in &parts {
                apply_text_style(r, text_style)?;
            }
            Ok(json!({ "shape": shape, "ranges": parts.len() }))
        }
        PubOp::SetText {
            page: p,
            shape,
            text,
            append,
        } => {
            let s = shape_named(doc, Some(*p), shape)?;
            set_text(&s, text, *append)?;
            Ok(json!({ "shape": shape }))
        }
        PubOp::FormatShape {
            page: p,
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
            let s = shape_named(doc, Some(*p), shape)?;
            if *delete {
                s.call("Delete", &[])?;
                return Ok(json!({ "deleted": shape }));
            }
            for (prop, v) in [
                ("Left", left_pt),
                ("Top", top_pt),
                ("Width", width_pt),
                ("Height", height_pt),
            ] {
                if let Some(v) = v {
                    s.put(prop, pt(*v))?;
                }
            }
            finish(&s, name.as_deref(), style.as_ref(), *rotation_deg)?;
            if let Some(f) = frame {
                apply_frame(&s, f)?;
            }
            if let Some(z) = z_order {
                // `MsoZOrderCmd`: bring to front 0, send to back 1, forward 2, backward 3.
                let cmd = match z {
                    ZOrder::Front => 0,
                    ZOrder::Back => 1,
                    ZOrder::Forward => 2,
                    ZOrder::Backward => 3,
                };
                s.call("ZOrder", &[Arg::I32(cmd)])?;
            }
            Ok(json!({ "shape": s.string("Name").unwrap_or_default() }))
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
            let flow = flow(
                doc,
                *start_page,
                &publisher_text(text),
                first_frame_pt.unwrap_or(*frame_pt),
                *frame_pt,
                *columns,
                text_style.as_ref(),
                name.as_deref(),
            )?;
            Ok(json!({
                "first_page": start_page,
                "last_page": flow.last_page,
                "pages_added": flow.pages_added,
                "first_frame": flow.first_frame,
            }))
        }
        PubOp::PageNumbers {
            place,
            style,
            start_at,
            text_style,
        } => {
            page_numbers(doc, *place, *style, *start_at, text_style.as_ref())?;
            Ok(json!({ "place": place.as_str() }))
        }
        PubOp::IgnoreMaster { pages, ignore } => {
            for p in pages {
                page(doc, Some(*p))?.put("IgnoreMaster", Arg::Bool(*ignore))?;
            }
            Ok(json!({ "pages": pages, "ignore_master": ignore }))
        }
        PubOp::Book { .. } => book(doc, op),
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn pt(v: f32) -> Arg<'static> {
    Arg::F64(f64::from(v))
}

fn mso(on: bool) -> i32 {
    if on { MSO_TRUE } else { MSO_FALSE }
}

fn to_i32(n: i64) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

fn page_size(doc: &Dispatch) -> Result<(f32, f32), OfficeError> {
    let setup = doc.obj("PageSetup")?;
    Ok((
        setup.val("PageWidth")?.as_f64().unwrap_or(612.0) as f32,
        setup.val("PageHeight")?.as_f64().unwrap_or(792.0) as f32,
    ))
}

fn page_count(doc: &Dispatch) -> Result<i64, OfficeError> {
    doc.obj("Pages")?.int("Count")
}

/// Add one page after `after` (1-based) and return the new page's number.
fn add_page_after(doc: &Dispatch, after: i64) -> Result<i64, OfficeError> {
    doc.obj("Pages")?
        .call("Add", &[Arg::I32(1), Arg::I32(to_i32(after))])?;
    Ok(after + 1)
}

fn text_box(page: &Dispatch, b: [f32; 4]) -> Result<Dispatch, OfficeError> {
    // AddTextbox(Orientation, Left, Top, Width, Height)
    page.obj("Shapes")?
        .call(
            "AddTextbox",
            &[Arg::I32(PB_HORIZONTAL), pt(b[0]), pt(b[1]), pt(b[2]), pt(b[3])],
        )?
        .object("AddTextbox")
}

fn finish(
    s: &Dispatch,
    name: Option<&str>,
    style: Option<&ShapeStyle>,
    rotation: Option<f32>,
) -> Result<(), OfficeError> {
    if let Some(n) = name {
        s.put("Name", Arg::Str(n))?;
    }
    if let Some(st) = style {
        apply_style_with(s, st, Gradients::TwoColors)?;
    }
    if let Some(r) = rotation {
        s.put("Rotation", Arg::F64(f64::from(r).rem_euclid(360.0)))?;
    }
    Ok(())
}

fn set_adjustments(s: &Dispatch, values: &[f32]) -> Result<(), OfficeError> {
    if values.is_empty() {
        return Ok(());
    }
    let adj = s.obj("Adjustments")?;
    let count = adj.int("Count").unwrap_or(0);
    if values.len() as i64 > count {
        return Err(OfficeError::InvalidArgument(format!(
            "this shape has {count} adjustment handles; {} values were given",
            values.len()
        )));
    }
    for (i, v) in values.iter().enumerate() {
        adj.put_with("Item", &[Arg::I32(to_i32(i as i64 + 1)), pt(*v)])?;
    }
    Ok(())
}

fn text_range(s: &Dispatch) -> Result<Dispatch, OfficeError> {
    if s.int("HasTextFrame").unwrap_or(0) != i64::from(MSO_TRUE) {
        return Err(OfficeError::InvalidArgument(format!(
            "shape '{}' holds no text",
            s.string("Name").unwrap_or_default()
        )));
    }
    s.obj("TextFrame")?.obj("TextRange")
}

fn set_text(s: &Dispatch, text: &str, append: bool) -> Result<(), OfficeError> {
    let range = text_range(s)?;
    let text = publisher_text(text);
    if append {
        let current = range.string("Text").unwrap_or_default();
        let joined = if current.trim_end_matches('\r').is_empty() {
            text
        } else {
            format!("\r{text}")
        };
        range.call("InsertAfter", &[Arg::Str(&joined)])?;
    } else {
        range.put("Text", Arg::Str(&text))?;
    }
    Ok(())
}

/// The ranges of a text box that `part` names (the whole text without one).
fn text_parts(range: &Dispatch, part: Option<&TextPart>) -> Result<Vec<Dispatch>, OfficeError> {
    let Some(p) = part else {
        return Ok(vec![range.clone()]);
    };
    if let Some([first, last]) = p.paragraphs {
        let r = range
            .get(
                "Paragraphs",
                &[
                    Arg::I32(to_i32(i64::from(first))),
                    Arg::I32(to_i32(i64::from(last - first + 1))),
                ],
            )?
            .object("Paragraphs")
            .map_err(|_| {
                OfficeError::InvalidArgument(format!("the text has no paragraphs {first}-{last}"))
            })?;
        return Ok(vec![r]);
    }
    if let Some([start, count]) = p.chars {
        let len = range.int("Length").unwrap_or(0);
        if i64::from(start) + i64::from(count) - 1 > len {
            return Err(OfficeError::InvalidArgument(format!(
                "chars [{start}, {count}] runs past the end of the text ({len} characters)"
            )));
        }
        return Ok(vec![
            range
                .get(
                    "Characters",
                    &[
                        Arg::I32(to_i32(i64::from(start))),
                        Arg::I32(to_i32(i64::from(count))),
                    ],
                )?
                .object("Characters")?,
        ]);
    }
    if let Some(find) = &p.find {
        let text = range.string("Text").unwrap_or_default();
        let hay: Vec<u16> = text.encode_utf16().collect();
        let needle: Vec<u16> = find.encode_utf16().collect();
        let mut out = Vec::new();
        let mut i = 0usize;
        while i + needle.len() <= hay.len() {
            if hay[i..i + needle.len()] == needle[..] {
                out.push(
                    range
                        .get(
                            "Characters",
                            &[
                                Arg::I32(to_i32(i as i64 + 1)),
                                Arg::I32(to_i32(needle.len() as i64)),
                            ],
                        )?
                        .object("Characters")?,
                );
                if !p.all {
                    break;
                }
                i += needle.len();
            } else {
                i += 1;
            }
        }
        if out.is_empty() {
            return Err(OfficeError::InvalidArgument(format!(
                "“{find}” is not in the text"
            )));
        }
        return Ok(out);
    }
    Ok(vec![range.clone()])
}

fn apply_text_style(range: &Dispatch, t: &TextStyle) -> Result<(), OfficeError> {
    let font = range.obj("Font")?;
    if let Some(f) = &t.font {
        font.put("Name", Arg::Str(f))?;
    }
    if let Some(s) = t.size_pt {
        font.put("Size", pt(s))?;
    }
    if let Some(b) = t.bold {
        font.put("Bold", Arg::I32(mso(b)))?;
    }
    if let Some(i) = t.italic {
        font.put("Italic", Arg::I32(mso(i)))?;
    }
    if let Some(u) = t.underline {
        // `PbUnderlineType`: none 0, single 1.
        font.put("Underline", Arg::I32(i32::from(u)))?;
    }
    if let Some(c) = t.caps {
        font.put("AllCaps", Arg::I32(mso(c)))?;
    }
    if let Some(c) = t.color {
        font.obj("Color")?.put("RGB", rgb(c))?;
    }
    if let Some(tr) = t.tracking {
        // Publisher's tracking is a percentage (100 = normal); the vocabulary's is a factor.
        font.put("Tracking", pt(tr * 100.0))?;
    }
    if let Some(g) = &t.glow {
        let glow = font.obj("Glow")?;
        glow.put("Radius", pt(g.radius_pt))?;
        if g.radius_pt > 0.0 {
            if let Some(c) = g.color {
                glow.obj("Color")?.put("RGB", rgb(c))?;
            }
            if let Some(tp) = g.transparency_pct {
                glow.put("Transparency", Arg::F64(f64::from(tp) / 100.0))?;
            }
        }
    }
    if t.outline.is_some() || t.outline_pt.is_some() {
        let line = font.obj("Line")?;
        line.put("Visible", Arg::I32(MSO_TRUE))?;
        if let Some(c) = t.outline {
            line.obj("ForeColor")?.put("RGB", rgb(c))?;
        }
        if let Some(w) = t.outline_pt {
            line.put("Weight", pt(w))?;
        }
    }
    let para = t.align.is_some()
        || t.line_spacing.is_some()
        || t.space_before_pt.is_some()
        || t.space_after_pt.is_some()
        || t.first_indent_pt.is_some()
        || t.first_indent_chars.is_some();
    if para {
        let pf = range.obj("ParagraphFormat")?;
        if let Some(a) = t.align {
            pf.put("Alignment", Arg::I32(alignment(a)))?;
        }
        if let Some(l) = t.line_spacing {
            pf.put("LineSpacingRule", Arg::I32(PB_LINE_SPACING_MULTIPLE))?;
            pf.put("LineSpacing", pt(l))?;
        }
        if let Some(b) = t.space_before_pt {
            pf.put("SpaceBefore", pt(b))?;
        }
        if let Some(a) = t.space_after_pt {
            pf.put("SpaceAfter", pt(a))?;
        }
        if let Some(i) = t.first_indent_pt {
            let _ = pf.put("UseCharBasedFirstLineIndent", Arg::I32(MSO_FALSE));
            pf.put("FirstLineIndent", pt(i))?;
        }
        if let Some(c) = t.first_indent_chars {
            pf.put("UseCharBasedFirstLineIndent", Arg::I32(MSO_TRUE))?;
            pf.put("CharBasedFirstLineIndent", pt(c))?;
        }
    }
    if let Some(lines) = t.drop_cap_lines {
        let drop = range.obj("DropCap")?;
        if lines == 0 {
            drop.call("Clear", &[])?;
        } else {
            // ApplyCustomDropCap(LinesUp, Size): the letter `lines` lines tall, none above.
            drop.call("ApplyCustomDropCap", &[Arg::I32(0), Arg::I32(i32::from(lines))])?;
        }
    }
    Ok(())
}

fn rgb(c: Color) -> Arg<'static> {
    Arg::I32(c.bgr())
}

fn apply_frame(s: &Dispatch, f: &PubFrame) -> Result<(), OfficeError> {
    if s.int("HasTextFrame").unwrap_or(0) != i64::from(MSO_TRUE) {
        return Err(OfficeError::InvalidArgument(
            "this shape has no text frame".into(),
        ));
    }
    let frame = s.obj("TextFrame")?;
    if let Some([l, t, r, b]) = f.margins_pt {
        frame.put("MarginLeft", pt(l))?;
        frame.put("MarginTop", pt(t))?;
        frame.put("MarginRight", pt(r))?;
        frame.put("MarginBottom", pt(b))?;
    }
    if let Some(a) = f.anchor {
        let code = match a {
            VerticalAlign::Top | VerticalAlign::Justify => 0,
            VerticalAlign::Center => 1,
            VerticalAlign::Bottom => 2,
        };
        frame.put("VerticalTextAlignment", Arg::I32(code))?;
    }
    if let Some(a) = f.autofit {
        let code = match a {
            AutoFit::None => 0,
            AutoFit::ShrinkText => 1,
            AutoFit::ShapeToFitText => 3,
        };
        frame.put("AutoFitText", Arg::I32(code))?;
    }
    if let Some(c) = f.columns {
        frame.put("Columns", Arg::I32(i32::from(c)))?;
    }
    if let Some(g) = f.column_gap_pt {
        frame.put("ColumnSpacing", pt(g))?;
    }
    Ok(())
}

fn crop_picture(picture: &Dispatch, [l, t, r, b]: [f32; 4]) -> Result<(), OfficeError> {
    picture.put("CropLeft", pt(l))?;
    picture.put("CropTop", pt(t))?;
    picture.put("CropRight", pt(r))?;
    picture.put("CropBottom", pt(b))?;
    Ok(())
}

/// A page's (or master page's) background: a colour, a two-colour gradient or a picture.
fn set_background(target: &Dispatch, look: &CoverLook) -> Result<(), OfficeError> {
    let bg = target.obj("Background")?;
    if bg.int("Exists").unwrap_or(0) == 0 {
        bg.call("Create", &[])?;
    }
    let fill = bg.obj("Fill")?;
    if let Some(c) = look.color {
        fill.call("Solid", &[])?;
        fill.obj("ForeColor")?.put("RGB", rgb(c))?;
    }
    if let Some(g) = &look.gradient {
        two_color_gradient(&fill, g)?;
    }
    if let Some(p) = &look.picture {
        if !std::path::Path::new(p.trim()).is_file() {
            return Err(OfficeError::InvalidArgument(format!("no picture at {p}")));
        }
        fill.call("UserPicture", &[Arg::Str(p.trim())])?;
    }
    Ok(())
}

/// A freeform from path steps (`BuildFreeform` → `AddNodes` → `ConvertToShape`).
fn freeform(shapes: &Dispatch, steps: &[PathStep]) -> Result<Dispatch, OfficeError> {
    // `MsoEditingType` auto 0, corner 1; `MsoSegmentType` line 0, curve 1. Publisher takes a line
    // node as (line, auto, x, y) and a curve node as (curve, corner, three points).
    let Some(PathStep::Move(x0, y0)) = steps.first() else {
        return Err(OfficeError::InvalidArgument("path: start with M x y".into()));
    };
    let builder = shapes
        .call("BuildFreeform", &[Arg::I32(0), pt(*x0), pt(*y0)])?
        .object("BuildFreeform")?;
    for step in &steps[1..] {
        match step {
            PathStep::Line(x, y) => {
                builder.call("AddNodes", &[Arg::I32(0), Arg::I32(0), pt(*x), pt(*y)])?;
            }
            PathStep::Curve([x1, y1], [x2, y2], [x, y]) => {
                builder.call(
                    "AddNodes",
                    &[
                        Arg::I32(1),
                        Arg::I32(1),
                        pt(*x1),
                        pt(*y1),
                        pt(*x2),
                        pt(*y2),
                        pt(*x),
                        pt(*y),
                    ],
                )?;
            }
            PathStep::Close => {
                builder.call("AddNodes", &[Arg::I32(0), Arg::I32(0), pt(*x0), pt(*y0)])?;
            }
            PathStep::Move(..) => {}
        }
    }
    builder.call("ConvertToShape", &[])?.object("ConvertToShape")
}

// ---------------------------------------------------------------------------
// Flowing text, page numbers
// ---------------------------------------------------------------------------

struct Flow {
    last_page: i64,
    pages_added: i64,
    first_frame: String,
}

/// Put `text` (already in Publisher's paragraph form) into a frame on `start` and, while it
/// overflows, add a page after the last one used with a linked frame of `frame` on it.
#[allow(clippy::too_many_arguments)]
fn flow(
    doc: &Dispatch,
    start: u32,
    text: &str,
    first: [f32; 4],
    frame: [f32; 4],
    columns: Option<u8>,
    style: Option<&TextStyle>,
    name: Option<&str>,
) -> Result<Flow, OfficeError> {
    let first_box = text_box(&page(doc, Some(start))?, first)?;
    if let Some(n) = name {
        first_box.put("Name", Arg::Str(n))?;
    }
    let set_columns = |s: &Dispatch| -> Result<(), OfficeError> {
        if let Some(c) = columns {
            s.obj("TextFrame")?.put("Columns", Arg::I32(i32::from(c)))?;
        }
        Ok(())
    };
    set_columns(&first_box)?;
    let first_frame = first_box.obj("TextFrame")?;
    first_frame.obj("TextRange")?.put("Text", Arg::Str(text))?;
    if let Some(st) = style {
        apply_text_style(&first_frame.obj("Story")?.obj("TextRange")?, st)?;
    }
    let mut current = first_box;
    let mut page_no = i64::from(start);
    let mut added = 0i64;
    while current.obj("TextFrame")?.int("Overflowing").unwrap_or(0) == i64::from(MSO_TRUE) {
        if super::cancelled() {
            return Err(OfficeError::InvalidArgument("cancelled by the user".into()));
        }
        if added >= i64::from(oa_office::pubkit::MAX_NEW_PAGES) {
            return Err(OfficeError::InvalidArgument(format!(
                "the text still overflows after {added} new pages; make the frame larger or the text shorter"
            )));
        }
        page_no = add_page_after(doc, page_no)?;
        added += 1;
        let next = text_box(
            &page(doc, Some(u32::try_from(page_no).unwrap_or(u32::MAX)))?,
            frame,
        )?;
        set_columns(&next)?;
        link(&current.obj("TextFrame")?, &next.obj("TextFrame")?)?;
        current = next;
    }
    Ok(Flow {
        last_page: page_no,
        pages_added: added,
        first_frame: first_frame
            .obj("Parent")
            .and_then(|p| p.string("Name"))
            .unwrap_or_default(),
    })
}

/// Link `from` to `to` so text overflowing `from` continues in `to`. Publisher takes the frame
/// as a plain property put (as VBA's `Set` would by reference on other builds): both are tried.
fn link(from: &Dispatch, to: &Dispatch) -> Result<(), OfficeError> {
    from.put("NextLinkedTextFrame", Arg::Obj(to))
        .or_else(|_| from.put_ref("NextLinkedTextFrame", to))
}

/// `PbPageNumberFormat` of a page-number style.
fn number_format(style: PageNumberStyle) -> i32 {
    match style {
        PageNumberStyle::Arabic | PageNumberStyle::Dash => 0,
        PageNumberStyle::UpperRoman => 1,
        PageNumberStyle::Roman => 2,
        PageNumberStyle::UpperLetter => 3,
        PageNumberStyle::Letter => 4,
        // pbPageNumberFormatDbNum1: 一, 二, 三 on a Chinese system.
        PageNumberStyle::Chinese => 10,
    }
}

/// A page-number box on every master page (replacing one this tool put there before).
fn page_numbers(
    doc: &Dispatch,
    place: NumberPlace,
    style: Option<PageNumberStyle>,
    start_at: Option<u32>,
    text_style: Option<&TextStyle>,
) -> Result<(), OfficeError> {
    let (w, h) = page_size(doc)?;
    let b = number_box(place, w, h);
    let align = match place {
        NumberPlace::BottomLeft | NumberPlace::TopLeft => 0,
        NumberPlace::BottomRight | NumberPlace::TopRight => 2,
        _ => 1,
    };
    let masters = doc.obj("MasterPages")?;
    for i in 1..=masters.int("Count")? {
        let master = masters
            .call("Item", &[Arg::I32(to_i32(i))])?
            .object("MasterPage")?;
        let shapes = master.obj("Shapes")?;
        if let Ok(old) = shapes
            .call("Item", &[Arg::Str(NUMBER_BOX)])
            .and_then(|o| o.object("Shape"))
        {
            old.call("Delete", &[])?;
        }
        let s = text_box(&master, b)?;
        s.put("Name", Arg::Str(NUMBER_BOX))?;
        let frame = s.obj("TextFrame")?;
        for m in ["MarginLeft", "MarginTop", "MarginRight", "MarginBottom"] {
            frame.put(m, pt(0.0))?;
        }
        let range = frame.obj("TextRange")?;
        range.call("InsertPageNumber", &[Arg::I32(PB_PAGE_NUMBER_CURRENT)])?;
        if style == Some(PageNumberStyle::Dash) {
            frame.obj("TextRange")?.call("InsertBefore", &[Arg::Str("- ")])?;
            frame.obj("TextRange")?.call("InsertAfter", &[Arg::Str(" -")])?;
        }
        let range = frame.obj("TextRange")?;
        range.obj("ParagraphFormat")?.put("Alignment", Arg::I32(align))?;
        range.obj("Font")?.put("Size", pt(10.0))?;
        if let Some(ts) = text_style {
            apply_text_style(&range, ts)?;
        }
    }
    let section = doc
        .obj("Sections")?
        .call("Item", &[Arg::I32(1)])?
        .object("Section")?;
    if let Some(s) = style {
        section.put("PageNumberFormat", Arg::I32(number_format(s)))?;
    }
    if let Some(n) = start_at {
        section.put("PageNumberStart", Arg::I32(to_i32(i64::from(n))))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// A whole book
// ---------------------------------------------------------------------------

/// The default cover: a deep two-colour gradient.
fn default_cover() -> CoverLook {
    serde_json::from_value(json!({
        "gradient": {"stops": [{"color": "#24344D", "position_pct": 0}, {"color": "#0B111C", "position_pct": 100}], "angle_deg": 90}
    }))
    .unwrap_or_default()
}

#[allow(clippy::too_many_lines)] // one book, cover to back cover
fn book(doc: &Dispatch, op: &PubOp) -> Result<Value, OfficeError> {
    let PubOp::Book {
        title,
        subtitle,
        author,
        chapters,
        contents,
        cover,
        back_cover,
        back_look,
        paper,
        margins_pt,
        body_font,
        heading_font,
        body_size_pt,
        page_numbers: numbered,
    } = op
    else {
        return Err(OfficeError::InvalidArgument("not a book".into()));
    };
    if let Some(p) = paper {
        let (w, h) = p.size_pt();
        let setup = doc.obj("PageSetup")?;
        setup.put("PageWidth", pt(w))?;
        setup.put("PageHeight", pt(h))?;
    }
    let (w, h) = page_size(doc)?;
    let cjk = is_cjk(title)
        || chapters
            .iter()
            .take(3)
            .any(|c| is_cjk(&c.title) || is_cjk(&c.text));
    let margin = (w * 0.11).clamp(24.0, 72.0);
    let [ml, mt, mr, mb] = margins_pt.unwrap_or([margin, margin, margin, margin * 1.1]);
    let body_size = body_size_pt.unwrap_or(if cjk { 10.5 } else { 11.0 });
    let body_font = body_font
        .clone()
        .unwrap_or_else(|| if cjk { "宋体" } else { "Georgia" }.to_owned());
    let heading_font = heading_font
        .clone()
        .unwrap_or_else(|| if cjk { "黑体" } else { "Georgia" }.to_owned());
    let cover_look = cover.clone().unwrap_or_else(default_cover);
    let cover_text = cover_look.text_color.unwrap_or(Color::from_rgb(255, 255, 255));
    let text_w = w - ml - mr;

    // The cover: page 1 of an empty new publication, otherwise a new page at the end.
    let pages = doc.obj("Pages")?;
    let empty_start = pages.int("Count")? == 1 && page(doc, Some(1))?.obj("Shapes")?.int("Count")? == 0;
    let cover_page = if empty_start {
        1
    } else {
        add_page_after(doc, page_count(doc)?)?
    };
    let p = page(doc, Some(u32::try_from(cover_page).unwrap_or(1)))?;
    p.put("IgnoreMaster", Arg::Bool(true))?;
    set_background(&p, &cover_look)?;
    let title_size = (w / if cjk { 9.0 } else { 10.0 }).clamp(22.0, 80.0);
    let cover_style = |size: f32, bold: bool| TextStyle {
        font: Some(heading_font.clone()),
        size_pt: Some(size),
        bold: Some(bold),
        color: Some(cover_text),
        align: Some(oa_office::Alignment::Center),
        ..TextStyle::default()
    };
    let t = text_box(&p, [ml, h * 0.26, text_w, title_size * 2.8])?;
    t.put("Name", Arg::Str("Book Title"))?;
    apply_frame(
        &t,
        &PubFrame {
            anchor: Some(VerticalAlign::Bottom),
            ..PubFrame::default()
        },
    )?;
    set_text(&t, title, false)?;
    apply_text_style(&text_range(&t)?, &cover_style(title_size, true))?;
    let rule_y = h * 0.26 + title_size * 2.8 + 10.0;
    let rule = p
        .obj("Shapes")?
        .call(
            "AddShape",
            &[
                Arg::I32(1),
                pt((w - w * 0.25) / 2.0),
                pt(rule_y),
                pt(w * 0.25),
                pt(1.5),
            ],
        )?
        .object("AddShape")?;
    rule.put("Name", Arg::Str("Book Title Rule"))?;
    apply_style_with(
        &rule,
        &ShapeStyle {
            fill: Some(cover_text),
            no_line: true,
            ..ShapeStyle::default()
        },
        Gradients::TwoColors,
    )?;
    if let Some(sub) = subtitle {
        let s = text_box(&p, [ml, rule_y + 14.0, text_w, title_size * 1.4])?;
        s.put("Name", Arg::Str("Book Subtitle"))?;
        set_text(&s, sub, false)?;
        apply_text_style(
            &text_range(&s)?,
            &cover_style((title_size * 0.42).max(11.0), false),
        )?;
    }
    if let Some(a) = author {
        let s = text_box(&p, [ml, h * 0.82, text_w, 40.0])?;
        s.put("Name", Arg::Str("Book Author"))?;
        set_text(&s, a, false)?;
        apply_text_style(
            &text_range(&s)?,
            &cover_style((title_size * 0.32).max(11.0), false),
        )?;
    }
    let mut last = cover_page;

    // Contents: pages reserved now (filled once the chapters' pages are known).
    let mut toc_frames = Vec::new();
    let toc_line = body_size * 2.0;
    if *contents {
        let usable = h - mt - mb - 70.0;
        let per_page = ((usable / toc_line).floor() as usize).max(1);
        let toc_pages = chapters.len().div_ceil(per_page);
        for i in 0..toc_pages {
            last = add_page_after(doc, last)?;
            let tp = page(doc, Some(u32::try_from(last).unwrap_or(1)))?;
            tp.put("IgnoreMaster", Arg::Bool(true))?;
            let top = if i == 0 {
                let head = text_box(&tp, [ml, mt, text_w, 50.0])?;
                head.put("Name", Arg::Str("Contents Heading"))?;
                set_text(&head, if cjk { "目  录" } else { "Contents" }, false)?;
                apply_text_style(
                    &text_range(&head)?,
                    &TextStyle {
                        font: Some(heading_font.clone()),
                        size_pt: Some(body_size * 2.0),
                        bold: Some(true),
                        align: Some(oa_office::Alignment::Center),
                        ..TextStyle::default()
                    },
                )?;
                mt + 70.0
            } else {
                mt
            };
            let f = text_box(&tp, [ml, top, text_w, h - top - mb])?;
            let frame = f.obj("TextFrame")?;
            for m in ["MarginLeft", "MarginTop", "MarginRight", "MarginBottom"] {
                frame.put(m, pt(0.0))?;
            }
            if let Some(prev) = toc_frames.last() {
                let prev: &Dispatch = prev;
                link(&prev.obj("TextFrame")?, &frame)?;
            }
            toc_frames.push(f);
        }
    }

    // Chapters, each from a new page.
    let head_h = (body_size * 2.2 * 2.0).max(48.0);
    let head_top = mt + h * 0.06;
    let body_style = TextStyle {
        font: Some(body_font.clone()),
        size_pt: Some(body_size),
        align: Some(oa_office::Alignment::Justify),
        line_spacing: Some(if cjk { 1.5 } else { 1.25 }),
        space_after_pt: Some(if cjk { 0.0 } else { 4.0 }),
        first_indent_chars: cjk.then_some(2.0),
        first_indent_pt: (!cjk).then_some(body_size * 1.5),
        ..TextStyle::default()
    };
    let mut first_chapter_page = None;
    let mut placed = Vec::new();
    for (i, Chapter { title: ct, text }) in chapters.iter().enumerate() {
        last = add_page_after(doc, last)?;
        first_chapter_page.get_or_insert(last);
        let cp = page(doc, Some(u32::try_from(last).unwrap_or(1)))?;
        let head = text_box(&cp, [ml, head_top, text_w, head_h])?;
        head.put("Name", Arg::Str(&format!("Chapter {} Title", i + 1)))?;
        apply_frame(
            &head,
            &PubFrame {
                anchor: Some(VerticalAlign::Bottom),
                ..PubFrame::default()
            },
        )?;
        set_text(&head, ct, false)?;
        apply_text_style(
            &text_range(&head)?,
            &TextStyle {
                font: Some(heading_font.clone()),
                size_pt: Some(body_size * 2.0),
                bold: Some(true),
                align: Some(oa_office::Alignment::Center),
                ..TextStyle::default()
            },
        )?;
        let body_top = head_top + head_h + body_size * 2.0;
        let flowed = flow(
            doc,
            u32::try_from(last).unwrap_or(1),
            &publisher_text(text),
            [ml, body_top, text_w, h - body_top - mb],
            [ml, mt, text_w, h - mt - mb],
            None,
            Some(&body_style),
            Some(&format!("Chapter {} Text", i + 1)),
        )?;
        placed.push((ct.clone(), last));
        last = flowed.last_page;
    }
    let first_chapter = first_chapter_page.unwrap_or(last);

    // Back cover on an even page counted from the cover (a blank page before it if needed).
    if (last + 1 - cover_page + 1) % 2 == 1 {
        last = add_page_after(doc, last)?;
        page(doc, Some(u32::try_from(last).unwrap_or(1)))?.put("IgnoreMaster", Arg::Bool(true))?;
    }
    last = add_page_after(doc, last)?;
    let back_page = last;
    let bp = page(doc, Some(u32::try_from(back_page).unwrap_or(1)))?;
    bp.put("IgnoreMaster", Arg::Bool(true))?;
    let back = back_look.clone().unwrap_or_else(|| cover_look.clone());
    set_background(&bp, &back)?;
    let back_text = back.text_color.unwrap_or(cover_text);
    if let Some(blurb) = back_cover {
        let s = text_box(&bp, [ml * 1.4, h * 0.28, w - ml * 2.8, h * 0.4])?;
        s.put("Name", Arg::Str("Back Cover Text"))?;
        apply_frame(
            &s,
            &PubFrame {
                anchor: Some(VerticalAlign::Center),
                ..PubFrame::default()
            },
        )?;
        set_text(&s, blurb, false)?;
        apply_text_style(
            &text_range(&s)?,
            &TextStyle {
                font: Some(body_font.clone()),
                size_pt: Some(body_size * 1.1),
                color: Some(back_text),
                align: Some(oa_office::Alignment::Center),
                line_spacing: Some(1.4),
                ..TextStyle::default()
            },
        )?;
    }
    let s = text_box(&bp, [ml, h * 0.86, text_w, 30.0])?;
    s.put("Name", Arg::Str("Back Cover Title"))?;
    set_text(&s, title, false)?;
    apply_text_style(
        &text_range(&s)?,
        &TextStyle {
            font: Some(heading_font.clone()),
            size_pt: Some(body_size),
            color: Some(back_text),
            align: Some(oa_office::Alignment::Center),
            ..TextStyle::default()
        },
    )?;

    // Page numbers: 1 on the first chapter page (its own section), shown on chapter pages only.
    if *numbered {
        page_numbers(doc, NumberPlace::BottomCenter, None, None, None)?;
        if first_chapter > 1 {
            let sections = doc.obj("Sections")?;
            let section = sections
                .call("Add", &[Arg::I32(to_i32(first_chapter))])?
                .object("Section")?;
            section.put("ContinueNumbersFromPreviousSection", Arg::I32(MSO_FALSE))?;
            section.put("PageNumberStart", Arg::I32(1))?;
        }
    }
    let shown = |physical: i64| physical - first_chapter + 1;

    // Contents, now that the chapters' pages are known.
    if let Some(first) = toc_frames.first() {
        let lines: Vec<String> = placed
            .iter()
            .map(|(t, p)| format!("{}\t{}", t.replace(['\r', '\n'], " "), shown(*p)))
            .collect();
        let range = first.obj("TextFrame")?.obj("TextRange")?;
        range.put("Text", Arg::Str(&lines.join("\r")))?;
        let story = first.obj("TextFrame")?.obj("Story")?.obj("TextRange")?;
        apply_text_style(
            &story,
            &TextStyle {
                font: Some(body_font.clone()),
                size_pt: Some(body_size * 1.1),
                space_after_pt: Some(toc_line - body_size * 1.35),
                ..TextStyle::default()
            },
        )?;
        story.obj("ParagraphFormat")?.obj("Tabs")?.call(
            "Add",
            // A stop exactly at the right edge is ignored; a hair inside it holds.
            &[
                pt(text_w - 2.0),
                Arg::I32(PB_TAB_TRAILING),
                Arg::I32(PB_TAB_LEADER_DOT),
            ],
        )?;
    }

    Ok(json!({
        "cover_page": cover_page,
        "contents_pages": toc_frames.len(),
        "chapters": placed.iter().map(|(t, p)| json!({"title": t, "page": p, "shown_as": shown(*p)})).collect::<Vec<_>>(),
        "back_cover_page": back_page,
        "pages": page_count(doc)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_number_styles_map_to_publisher_formats() {
        assert_eq!(number_format(PageNumberStyle::Arabic), 0);
        assert_eq!(number_format(PageNumberStyle::Roman), 2);
        assert_eq!(number_format(PageNumberStyle::UpperRoman), 1);
    }

    #[test]
    fn malformed_batches_are_refused_before_publisher_is_asked() {
        let e = check(&json!({"ops": [{"op": "add_pages", "count": 0}]}))
            .unwrap_err()
            .to_string();
        assert!(e.contains("ops[1] (add_pages)"), "{e}");
        assert!(
            check(&json!({"ops": [{"op": "add_pages", "count": 2}, {"op": "ignore_master", "pages": [1]}]}))
                .is_ok()
        );
        assert!(check(&json!({"ops": [{"op": "bogus"}]})).is_err());
    }

    /// Every call the poster-design and book-production skills teach parses and passes the
    /// checks (the live tests draw the same designs in Publisher).
    #[test]
    fn every_call_in_the_publisher_skills_is_valid() {
        let skills = [
            include_str!("../../../../apps/octoagent/skills/poster-design/SKILL.md"),
            include_str!("../../../../apps/octoagent/skills/book-production/SKILL.md"),
        ];
        let mut n = 0;
        // Whole lines, and calls quoted inline between backticks.
        let calls = skills.iter().flat_map(|s| s.lines()).flat_map(|l| {
            let l = l.trim();
            if l.starts_with('{') {
                vec![l]
            } else {
                l.split('`')
                    .skip(1)
                    .step_by(2)
                    .filter(|s| s.starts_with("{\"op"))
                    .collect()
            }
        });
        for line in calls {
            let call = if line.starts_with("{\"ops\"") {
                serde_json::from_str::<Value>(line).ok()
            } else if line.starts_with("{\"op\"") {
                serde_json::from_str::<Value>(line)
                    .ok()
                    .map(|op| json!({ "ops": [op] }))
            } else {
                continue;
            };
            let call = call.unwrap_or_else(|| panic!("not JSON: {line}"));
            if let Err(e) = check(&call) {
                panic!("{line}\n{e}");
            }
            n += 1;
        }
        assert!(n >= 14, "{n} calls");
    }

    #[test]
    fn the_default_cover_is_a_two_colour_gradient() {
        let c = default_cover();
        assert_eq!(c.gradient.map(|g| g.stops.len()), Some(2));
    }
}
