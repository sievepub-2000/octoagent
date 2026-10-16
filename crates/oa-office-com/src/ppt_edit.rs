//! PowerPoint editing (§8.2): turn [`EditOp`]s into PowerPoint object-model calls.
//!
//! Every batch is preceded by `Application.StartNewUndoEntry`, so the whole step collapses into one
//! entry in PowerPoint's undo stack — one Ctrl+Z for the user. That is why the batch is applied
//! here rather than one operation at a time from the agent: the grouping only holds for calls that
//! follow the same `StartNewUndoEntry`.
//!
//! Only documented members are used (Microsoft's PowerPoint VBA reference): `Slides.Add`,
//! `Slide.MoveTo`, `Slide.Duplicate`, `Shapes.AddTextbox`, `Shapes.AddShape`, `Shapes.AddLine`,
//! `Shapes.AddPicture`, `Shapes.AddTable`, `Shapes.Placeholders`, `Slide.NotesPage`,
//! `TextRange.InsertAfter` / `InsertBefore` / `Replace`, `Presentation.ApplyTheme`,
//! `Presentation.PageSetup`, `SlideMaster.HeadersFooters`, `DocumentWindow.View.GotoSlide`.
//!
//! PowerPoint's booleans are `msoTriState` integers where true is **-1**, so every boolean written
//! back into the object model goes through [`mso`]; tri-states read back go through
//! [`crate::ppt::tri_state`].
//!
//! Text can be written either instantly or at a human rhythm; the pacing lives in
//! [`crate::typing`], and the closure passed to it is the one object-model call that appends to a
//! text range. That keeps "how fast" and "where" separate.

use std::cell::RefCell;
use std::collections::HashSet;

use oa_office::format_caps::{self, POWERPOINT};
use oa_office::{
    Alignment, AnimEffect, Color, EditOp, EditReport, InsertAt, OfficeError, Orientation, ParagraphFormat,
    Position, ShapeRef, Target, TextFormat, UnderlineStyle, UndoToken, textspan,
};

use crate::dispatch::{Arg, Dispatch};
use crate::ppt::tri_state;
use crate::ppt_batch::{self, Revert};
use crate::session::{ApplyCtx, Session};

mod anim;
pub(crate) mod draw;
pub(crate) mod text;

pub(crate) use anim::effect_id;

/// `MsoTriState`: PowerPoint's true is -1, not 1.
const MSO_TRUE: i32 = -1;
const MSO_FALSE: i32 = 0;
/// `MsoTextOrientation.msoTextOrientationHorizontal`.
const MSO_TEXT_HORIZONTAL: i32 = 1;
/// `MsoOrientation`.
const MSO_ORIENT_HORIZONTAL: i32 = 1;
const MSO_ORIENT_VERTICAL: i32 = 2;
/// `PpSlideLayout.ppLayoutText` — the title-and-content layout every template defines.
const PP_LAYOUT_TEXT: i32 = 2;
/// `PpTextStyleType`.
const PP_DEFAULT_STYLE: i32 = 1;
const PP_TITLE_STYLE: i32 = 2;
const PP_BODY_STYLE: i32 = 3;
/// `PpBulletType`.
const PP_BULLET_UNNUMBERED: i32 = 1;
const PP_BULLET_NUMBERED: i32 = 2;
/// The notes body is `NotesPage.Shapes.Placeholders(2)`; placeholder 1 is the slide thumbnail.
const NOTES_BODY_PLACEHOLDER: i32 = 2;
/// Slide size in points when `PageSetup` cannot be read: PowerPoint's own 4:3 default.
const DEFAULT_SLIDE_WIDTH: f64 = 720.0;
const DEFAULT_SLIDE_HEIGHT: f64 = 540.0;
/// Upper bound on replacements inside one shape. `TextRange.Replace` is driven by a cursor we
/// advance ourselves, and a replacement that contains the search text would otherwise loop for
/// ever; stopping is better than hanging the Office process.
const MAX_REPLACEMENTS_PER_SHAPE: usize = 500;

/// Convert a Rust boolean into the `msoTriState` PowerPoint expects.
fn mso(on: bool) -> i32 {
    if on { MSO_TRUE } else { MSO_FALSE }
}

/// A 1-based index as the `i32` COM wants.
fn idx(n: u32) -> i32 {
    i32::try_from(n.max(1)).unwrap_or(1)
}

/// Apply a batch of operations as one undo entry.
///
/// Slide numbers name the deck as it was before the batch (the deck the model last read): every
/// number is pinned to its slide's `SlideID` first, and deletions wait until the end, so "delete 4,
/// delete 8" deletes the old 4 and the old 8. The whole batch is checked before anything changes;
/// if an operation still fails, what the batch did is taken back (PowerPoint has no `Undo` in its
/// object model) and the error says what could not be.
pub(crate) fn apply(s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError> {
    let _batch = Batch::begin(s)?;
    preflight(s, ops)?;
    // `Application.StartNewUndoEntry` closes whatever entry was open and starts a fresh one; every
    // automation call after it accumulates into that entry until the next call. Unlike Word's
    // `UndoRecord` there is nothing to close afterwards, so an early exit cannot leave a group open.
    let _ = s.application.call("StartNewUndoEntry", &[]);

    let mut chars = 0u64;
    let mut affected = Vec::new();
    let mut warnings = Vec::new();
    let mut cancelled = false;
    let mut journal: Vec<(usize, Undo)> = Vec::new();

    for (i, op) in ops.iter().enumerate() {
        if ctx.control.is_cancelled() {
            cancelled = true;
            break;
        }
        journal.push((i, remember(s, op)));
        let outcome = match one(s, op, ctx) {
            Ok(outcome) => outcome,
            // A half-applied batch invites the model to retry all of it, doing the first half twice.
            Err(e) if e.is_rejection() => {
                let kept = roll_back(s, ops, journal, i);
                return Err(e.with_note(&format!(
                    "operation {} of {} failed; {}",
                    i + 1,
                    ops.len(),
                    ppt_batch::failure_note(&kept)
                )));
            }
            Err(e) => return Err(e),
        };
        // Show the slide the agent just worked on, whole, in the window the user is watching.
        if outcome.affected.is_some() {
            let now = ppt_op_slide(s, op).and_then(|n| current_index(s, u32::try_from(n).unwrap_or(0)));
            if let Some(index) = now {
                crate::view::center_ppt(s, index);
            }
        }
        chars += outcome.chars;
        cancelled |= outcome.cancelled;
        if let Some(where_) = outcome.affected {
            affected.push(where_);
        }
        if let Some(warning) = outcome.warning {
            warnings.push(format!("operation {}: {warning}", i + 1));
        }
        if cancelled {
            break;
        }
    }
    // Deletions the batch reached happen now, also when it was stopped: they were reported done.
    finish_deletions(s)?;

    Ok(EditReport {
        undo: UndoToken::UndoGroup {
            session: s.id,
            label: ctx.label.to_owned(),
            count: 1,
        },
        summary: summarize(ops, chars),
        chars_written: chars,
        cancelled,
        affected,
        snapshot: None,
        changes: Vec::new(),
        warnings,
    })
}

// ---------------------------------------------------------------------------
// The batch: pinned slide numbers, deferred deletions, preflight, taking back
// ---------------------------------------------------------------------------

thread_local! {
    /// The batch being applied on this STA thread (one at a time per worker), see [`apply`].
    static BATCH: RefCell<Option<BatchState>> = const { RefCell::new(None) };
}

struct BatchState {
    /// `SlideID` of slide n of the deck before the batch, at index n - 1.
    ids: Vec<i64>,
    /// Slides the batch deletes, by id, removed by [`finish_deletions`].
    doomed_slides: Vec<i64>,
    /// Shapes the batch deletes, as (slide id, shape id).
    doomed_shapes: Vec<(i64, i64)>,
}

/// Holds the batch state; dropping it forgets the pins and any deletions not carried out.
struct Batch;

impl Batch {
    fn begin(s: &Session) -> Result<Batch, OfficeError> {
        let ids = slide_ids(s)?;
        BATCH.with(|b| {
            *b.borrow_mut() = Some(BatchState {
                ids,
                doomed_slides: Vec::new(),
                doomed_shapes: Vec::new(),
            });
        });
        Ok(Batch)
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        BATCH.with(|b| *b.borrow_mut() = None);
    }
}

fn with_batch<T>(f: impl FnOnce(&mut BatchState) -> T) -> Option<T> {
    BATCH.with(|b| b.borrow_mut().as_mut().map(f))
}

/// `SlideID` of every slide, in deck order.
fn slide_ids(s: &Session) -> Result<Vec<i64>, OfficeError> {
    let slides = s.document.obj("Slides")?;
    let count = slides.int("Count").unwrap_or(0);
    (1..=count)
        .map(|i| {
            slides
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
                .object("Item")?
                .int("SlideID")
        })
        .collect()
}

/// The slide with this id. `FindBySlideID2` is the current member; `FindBySlideID` the older one.
fn slide_by_id(s: &Session, id: i64) -> Result<Dispatch, OfficeError> {
    let slides = s.document.obj("Slides")?;
    let id = i32::try_from(id).unwrap_or(0);
    slides
        .call("FindBySlideID2", &[Arg::I32(id)])
        .or_else(|_| slides.call("FindBySlideID", &[Arg::I32(id)]))?
        .object("FindBySlideID")
}

fn pinned_id(index: u32) -> Option<i64> {
    with_batch(|b| {
        let i = usize::try_from(index).ok()?.checked_sub(1)?;
        b.ids.get(i).copied()
    })
    .flatten()
}

fn is_doomed_slide(id: i64) -> bool {
    with_batch(|b| b.doomed_slides.contains(&id)).unwrap_or(false)
}

/// Where slide `index` (of the deck before the batch) is now, 1-based.
fn current_index(s: &Session, index: u32) -> Option<i64> {
    match pinned_id(index) {
        Some(id) => slide_by_id(s, id).and_then(|sl| sl.int("SlideIndex")).ok(),
        None => Some(i64::from(index)),
    }
}

/// A shape by its id (shape ids are unique within a slide).
fn shape_by_id(slide: &Dispatch, id: i64) -> Result<Dispatch, OfficeError> {
    let shapes = slide.obj("Shapes")?;
    let count = shapes.int("Count").unwrap_or(0);
    for i in 1..=count {
        let shape = shapes
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")?;
        if shape.int("Id")? == id {
            return Ok(shape);
        }
    }
    Err(OfficeError::InvalidArgument(format!("shape {id} is gone")))
}

fn shape_ids(slide: &Dispatch) -> Result<HashSet<i64>, OfficeError> {
    let shapes = slide.obj("Shapes")?;
    let count = shapes.int("Count").unwrap_or(0);
    (1..=count)
        .map(|i| {
            shapes
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
                .object("Item")?
                .int("Id")
        })
        .collect()
}

/// Carry out the deletions the batch asked for: shapes first, then slides.
fn finish_deletions(s: &Session) -> Result<(), OfficeError> {
    let (shapes, slides) = with_batch(|b| {
        (
            std::mem::take(&mut b.doomed_shapes),
            std::mem::take(&mut b.doomed_slides),
        )
    })
    .unwrap_or_default();
    let mut failed = Vec::new();
    for (slide, shape) in shapes {
        if let Err(e) = slide_by_id(s, slide)
            .and_then(|sl| shape_by_id(&sl, shape))
            .and_then(|sh| sh.call("Delete", &[]))
        {
            failed.push(format!("a shape ({e})"));
        }
    }
    for id in slides {
        if let Err(e) = slide_by_id(s, id).and_then(|sl| sl.call("Delete", &[])) {
            failed.push(format!("a slide ({e})"));
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(OfficeError::Com(format!(
            "every other change was made, but deleting {} failed",
            failed.join(", ")
        )))
    }
}

/// Check the whole batch before changing anything: slide numbers, shapes, text targets, effect
/// and shape names, files. Shapes on a slide the batch adds shapes to, and slides it adds, are
/// looked up only when their operation runs.
fn preflight(s: &Session, ops: &[EditOp]) -> Result<(), OfficeError> {
    let at = |i: usize, e: OfficeError| e.with_note(&format!("operation {}; nothing was changed", i + 1));
    for (i, op) in ops.iter().enumerate() {
        if let Some(why) = ppt_batch::unsupported(op) {
            return Err(at(i, OfficeError::Unsupported(why)));
        }
    }
    // Format fields PowerPoint's driver does not set (highlight, indents …), text targets and
    // out-of-range numbers are refused here, before the first change.
    format_caps::preflight(ops, &POWERPOINT)?;
    let count = slide_count(s)?;
    ppt_batch::check_slides(ops, count).map_err(OfficeError::InvalidArgument)?;
    let mut shaped: HashSet<u32> = HashSet::new();
    for (i, op) in ops.iter().enumerate() {
        let settled = |slide: u32| !shaped.contains(&slide) && i64::from(slide) <= count;
        let check = || -> Result<(), OfficeError> {
            match op {
                EditOp::AddAnimation { slide, shape, .. } => {
                    if settled(*slide) {
                        shape_on(&slide_at(s, *slide)?, shape)?;
                    }
                }
                EditOp::ClearAnimations {
                    slide,
                    shape: Some(shape),
                    ..
                } if settled(*slide) => {
                    shape_on(&slide_at(s, *slide)?, shape)?;
                }
                EditOp::AddSlide { layout, .. } => {
                    layout_code(layout)?;
                }
                EditOp::PageSetup {
                    paper: Some(paper), ..
                } => {
                    known_slide_size(paper)?;
                }
                EditOp::AddShape { shape, .. } => {
                    known_shape(shape)?;
                }
                EditOp::InsertImage { path, .. }
                | EditOp::ApplyDesign {
                    theme_path: Some(path),
                    ..
                } if !std::path::Path::new(path).is_file() => {
                    return Err(OfficeError::InvalidArgument(format!("there is no file {path}")));
                }
                EditOp::InsertImage { path, .. } => {
                    let mut head = [0u8; 512];
                    let n = std::fs::File::open(path)
                        .and_then(|mut f| std::io::Read::read(&mut f, &mut head))
                        .map_err(|e| OfficeError::InvalidArgument(format!("{path}: {e}")))?;
                    if !ppt_batch::looks_like_image(&head[..n]) {
                        return Err(OfficeError::InvalidArgument(format!(
                            "{path} is not a picture (PNG, JPEG, GIF, BMP, TIFF, EMF, WMF or SVG)"
                        )));
                    }
                }
                EditOp::WriteText { target, .. }
                | EditOp::FormatText { target, .. }
                | EditOp::FormatParagraph { target, .. }
                | EditOp::ApplyStyle { target, .. }
                | EditOp::ListFormat { target, .. }
                    if ppt_batch::target_slide(target).is_none_or(settled) =>
                {
                    text::ranges(s, target)?;
                }
                EditOp::Delete { target } if ppt_batch::target_slide(target).is_none_or(settled) => {
                    match target {
                        Target::Slide { index } => slide_at(s, *index).map(|_| ())?,
                        other => shape_of(s, other).map(|_| ())?,
                    }
                }
                _ => {}
            }
            Ok(())
        };
        check().map_err(|e| at(i, e))?;
        if let Some(slide) = ppt_batch::adds_shapes_to(op) {
            shaped.insert(slide);
        }
    }
    Ok(())
}

/// What is needed to take one operation back, read just before it runs.
enum Undo {
    DeleteNewSlides(HashSet<i64>),
    MoveBack {
        id: i64,
        index: i64,
    },
    DeleteNewShapes {
        slide: i64,
        before: HashSet<i64>,
    },
    Texts(Vec<(i64, i64, String)>),
    Notes {
        slide: i64,
        text: String,
    },
    DeleteNewEffects {
        slide: i64,
        keep: i64,
    },
    Transition {
        slide: i64,
        effect: i64,
        duration: f64,
        on_time: i64,
        time: f64,
    },
    SlideSize {
        width: f64,
        height: f64,
    },
    DeleteNewComments {
        slide: i64,
        keep: i64,
    },
    Nothing,
    Kept,
}

fn float(d: &Dispatch, name: &str) -> Result<f64, OfficeError> {
    Ok(d.val(name)?.as_f64().unwrap_or(0.0))
}

/// The text of a shape, keyed by slide and shape id.
fn shape_text(shape: &Dispatch) -> Result<(i64, i64, String), OfficeError> {
    let slide = shape.obj("Parent")?.int("SlideID")?;
    let text = shape.obj("TextFrame")?.obj("TextRange")?.string("Text")?;
    Ok((slide, shape.int("Id")?, text))
}

fn notes_range(slide: &Dispatch) -> Result<Dispatch, OfficeError> {
    slide
        .obj("NotesPage")?
        .obj("Shapes")?
        .obj("Placeholders")?
        .call("Item", &[Arg::I32(NOTES_BODY_PLACEHOLDER)])?
        .object("Item")?
        .obj("TextFrame")?
        .obj("TextRange")
}

/// Read what [`take_back`] will need for `op`. A state that cannot be read makes the operation
/// one that cannot be taken back; it does not stop the batch.
fn remember(s: &Session, op: &EditOp) -> Undo {
    let read = || -> Result<Undo, OfficeError> {
        Ok(match ppt_batch::revert_kind(op) {
            Revert::NewSlides => Undo::DeleteNewSlides(slide_ids(s)?.into_iter().collect()),
            Revert::SlidePosition(from) => {
                let slide = slide_at(s, from)?;
                Undo::MoveBack {
                    id: slide.int("SlideID")?,
                    index: slide.int("SlideIndex")?,
                }
            }
            Revert::Deferred => Undo::Nothing,
            Revert::NewShapes(target) => {
                let slide = slide_of(s, &target)?;
                Undo::DeleteNewShapes {
                    slide: slide.int("SlideID")?,
                    before: shape_ids(&slide)?,
                }
            }
            Revert::ShapeText(target) => {
                // A text target lives in its container's shape: that whole text is put back.
                let container = target.text_span().map_or(&target, |(c, _)| c);
                let shape = shape_of(s, container)?;
                Undo::Texts(vec![shape_text(&shape)?])
            }
            Revert::DeckText(find) => {
                let needle = find.to_lowercase();
                let mut texts = Vec::new();
                for id in slide_ids(s)? {
                    let slide = slide_by_id(s, id)?;
                    let shapes = slide.obj("Shapes")?;
                    for j in 1..=shapes.int("Count").unwrap_or(0) {
                        let shape = shapes
                            .call("Item", &[Arg::I32(i32::try_from(j).unwrap_or(1))])?
                            .object("Item")?;
                        if !tri_state(&shape, "HasTextFrame") {
                            continue;
                        }
                        let entry = shape_text(&shape)?;
                        if entry.2.to_lowercase().contains(&needle) {
                            texts.push(entry);
                        }
                    }
                }
                Undo::Texts(texts)
            }
            Revert::Notes(slide) => {
                let slide = slide_at(s, slide)?;
                Undo::Notes {
                    slide: slide.int("SlideID")?,
                    text: notes_range(&slide)?.string("Text")?,
                }
            }
            Revert::NewEffects(slide) => {
                let slide = slide_at(s, slide)?;
                Undo::DeleteNewEffects {
                    slide: slide.int("SlideID")?,
                    keep: slide.obj("TimeLine")?.obj("MainSequence")?.int("Count")?,
                }
            }
            Revert::Transition(slide) => {
                let slide = slide_at(s, slide)?;
                let t = slide.obj("SlideShowTransition")?;
                Undo::Transition {
                    slide: slide.int("SlideID")?,
                    effect: t.int("EntryEffect")?,
                    duration: float(&t, "Duration")?,
                    on_time: t.int("AdvanceOnTime")?,
                    time: float(&t, "AdvanceTime")?,
                }
            }
            Revert::SlideSize => {
                let setup = s.document.obj("PageSetup")?;
                Undo::SlideSize {
                    width: float(&setup, "SlideWidth")?,
                    height: float(&setup, "SlideHeight")?,
                }
            }
            Revert::NewComments(target) => {
                let slide = slide_of(s, &target)?;
                Undo::DeleteNewComments {
                    slide: slide.int("SlideID")?,
                    keep: slide.obj("Comments")?.int("Count")?,
                }
            }
            Revert::Kept => Undo::Kept,
        })
    };
    read().unwrap_or(Undo::Kept)
}

/// Delete items `keep + 1 ..` of a collection, from the end.
fn delete_beyond(collection: &Dispatch, keep: i64) -> Result<(), OfficeError> {
    for i in (keep + 1..=collection.int("Count")?).rev() {
        collection
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")?
            .call("Delete", &[])?;
    }
    Ok(())
}

fn take_back(s: &Session, undo: Undo) -> Result<bool, OfficeError> {
    match undo {
        Undo::DeleteNewSlides(before) => {
            for id in slide_ids(s)?.into_iter().filter(|id| !before.contains(id)) {
                slide_by_id(s, id)?.call("Delete", &[])?;
            }
        }
        Undo::MoveBack { id, index } => {
            slide_by_id(s, id)?.call("MoveTo", &[Arg::I32(i32::try_from(index).unwrap_or(1))])?;
        }
        Undo::DeleteNewShapes { slide, before } => {
            let slide = slide_by_id(s, slide)?;
            for id in shape_ids(&slide)?.into_iter().filter(|id| !before.contains(id)) {
                shape_by_id(&slide, id)?.call("Delete", &[])?;
            }
        }
        Undo::Texts(texts) => {
            for (slide, shape, text) in texts {
                shape_by_id(&slide_by_id(s, slide)?, shape)?
                    .obj("TextFrame")?
                    .obj("TextRange")?
                    .put("Text", Arg::Str(&text))?;
            }
        }
        Undo::Notes { slide, text } => notes_range(&slide_by_id(s, slide)?)?.put("Text", Arg::Str(&text))?,
        Undo::DeleteNewEffects { slide, keep } => {
            delete_beyond(
                &slide_by_id(s, slide)?.obj("TimeLine")?.obj("MainSequence")?,
                keep,
            )?;
        }
        Undo::Transition {
            slide,
            effect,
            duration,
            on_time,
            time,
        } => {
            let t = slide_by_id(s, slide)?.obj("SlideShowTransition")?;
            t.put("EntryEffect", Arg::I32(i32::try_from(effect).unwrap_or(0)))?;
            if duration > 0.0 {
                t.put("Duration", Arg::F64(duration))?;
            }
            t.put(
                "AdvanceOnTime",
                Arg::I32(i32::try_from(on_time).unwrap_or(MSO_FALSE)),
            )?;
            t.put("AdvanceTime", Arg::F64(time))?;
        }
        Undo::SlideSize { width, height } => {
            let setup = s.document.obj("PageSetup")?;
            setup.put("SlideWidth", Arg::F64(width))?;
            setup.put("SlideHeight", Arg::F64(height))?;
        }
        Undo::DeleteNewComments { slide, keep } => {
            delete_beyond(&slide_by_id(s, slide)?.obj("Comments")?, keep)?
        }
        Undo::Nothing => {}
        Undo::Kept => return Ok(false),
    }
    Ok(true)
}

/// Take back every operation of the batch that ran (the failed one included: it may have done
/// part of its work), newest first. Deferred deletions are simply never carried out. Returns what
/// stayed in the presentation.
fn roll_back(s: &Session, ops: &[EditOp], journal: Vec<(usize, Undo)>, failed: usize) -> Vec<String> {
    with_batch(|b| {
        b.doomed_slides.clear();
        b.doomed_shapes.clear();
    });
    let mut kept = Vec::new();
    for (i, undo) in journal.into_iter().rev() {
        match take_back(s, undo) {
            Ok(true) => {}
            // What the failed operation itself did is unknown; only report the ones that ran.
            Ok(false) if i == failed => {}
            Ok(false) => kept.push(op_label(&ops[i])),
            Err(e) => kept.push(format!("{} (taking it back failed: {e})", op_label(&ops[i]))),
        }
    }
    kept.reverse();
    kept
}

/// "applied a design", "formatted text (shape 2 on slide 3)" — for the failure note.
fn op_label(op: &EditOp) -> String {
    let target = match op {
        EditOp::FormatText { target, .. }
        | EditOp::FormatParagraph { target, .. }
        | EditOp::ApplyStyle { target, .. }
        | EditOp::ListFormat { target, .. } => Some(describe(target)),
        EditOp::ClearAnimations { slide, .. } => Some(format!("slide {slide}")),
        _ => None,
    };
    match target {
        Some(t) => format!("{} ({t})", op_name(op)),
        None => op_name(op).to_owned(),
    }
}

/// Undo a batch.
///
/// PowerPoint's object model has **no** `Presentation.Undo` — Word's `Document.Undo` has no
/// counterpart here. The only undo member PowerPoint exposes is the grouping call
/// `Application.StartNewUndoEntry`, which [`apply`] makes before the batch so that everything the
/// batch did is a single entry. Rolling that entry back is therefore a UI command, not an
/// object-model operation, and the documented way to raise a UI command is Office's
/// `CommandBars.ExecuteMso("Undo")` (Office 2010 and later), with the older
/// `CommandBars.FindControl(Id:=128).Execute` as the fallback for earlier builds.
///
/// Both fail when the Undo command is disabled — nothing left to undo, a dialog is open, a slide is
/// in edit mode — and neither reports *what* it undid. A failure is therefore surfaced as
/// `Unsupported` with the reason instead of returning `Ok` and letting the caller believe the
/// document was restored.
pub(crate) fn undo(s: &Session, token: &UndoToken) -> Result<(), OfficeError> {
    let count = match token {
        UndoToken::UndoGroup { count, .. } => (*count).max(1),
        _ => 1,
    };
    let bars = s.application.obj("CommandBars").map_err(|e| {
        OfficeError::Unsupported(format!(
            "PowerPoint has no programmatic undo and its command bars are unavailable, so this step cannot be rolled back automatically — press Ctrl+Z in PowerPoint ({e})"
        ))
    })?;
    for _ in 0..count {
        // `ExecuteMso` takes the control's idMso; "Undo" is the ribbon's undo command.
        if bars.call("ExecuteMso", &[Arg::Str("Undo")]).is_ok() {
            continue;
        }
        // Pre-2010 fallback: command bar control 128 is Undo on the Standard toolbar.
        let legacy = bars
            .call("FindControl", &[Arg::Missing, Arg::I32(128)])
            .and_then(|o| o.object("FindControl"))
            .and_then(|c| c.call("Execute", &[]).map(|_| ()));
        if legacy.is_err() {
            return Err(OfficeError::Unsupported(
                "PowerPoint refused the undo command (there may be nothing left to undo, or a dialog is open); press Ctrl+Z in PowerPoint to roll this step back".into(),
            ));
        }
    }
    Ok(())
}

/// What one operation did.
struct Outcome {
    chars: u64,
    cancelled: bool,
    /// Human-readable location, for the step card's "locate" button.
    affected: Option<String>,
    /// Something the model should know although the operation succeeded.
    warning: Option<String>,
}

impl Outcome {
    fn at(where_: impl Into<String>) -> Outcome {
        Outcome {
            chars: 0,
            cancelled: false,
            affected: Some(where_.into()),
            warning: None,
        }
    }

    fn written(chars: u64, cancelled: bool, where_: impl Into<String>) -> Outcome {
        Outcome {
            chars,
            cancelled,
            affected: Some(where_.into()),
            warning: None,
        }
    }
}

fn one(s: &Session, op: &EditOp, ctx: &ApplyCtx<'_>) -> Result<Outcome, OfficeError> {
    match op {
        // ---- slides ----
        EditOp::AddSlide {
            after,
            layout,
            title,
            body,
            notes,
        } => add_slide(s, *after, layout, title.as_deref(), body, notes.as_deref(), ctx),
        EditOp::DeleteSlide { index } => {
            delete(s, &Target::Slide { index: *index })?;
            Ok(Outcome::at(format!("slide {index}")))
        }
        EditOp::MoveSlide { from, to } => {
            // `to` counts the slides that remain after this batch's deletions; "end" is the back.
            // A number past the end still means the back (deprecated: it used to be the only way to
            // say so) and the result carries a warning naming "end".
            let slide = slide_at(s, *from)?;
            let doomed: HashSet<i64> =
                with_batch(|b| b.doomed_slides.iter().copied().collect()).unwrap_or_default();
            let order = slide_ids(s)?;
            let id = slide.int("SlideID")?;
            let (position, warning) = ppt_batch::move_target(&order, &doomed, id, *to);
            // `Slide.MoveTo(toPos)` renumbers the deck around the moved slide.
            slide.call("MoveTo", &[Arg::I32(position)])?;
            let mut outcome = Outcome::at(format!(
                "slide {}",
                slide.int("SlideIndex").unwrap_or(i64::from(position))
            ));
            outcome.warning = warning;
            Ok(outcome)
        }
        EditOp::DuplicateSlide { index } => {
            // `Slide.Duplicate` returns a SlideRange holding the copy, which lands right after the
            // original — that position is what the step card should point at.
            slide_at(s, *index)?.call("Duplicate", &[])?;
            Ok(Outcome::at(format!("slide {}", index.saturating_add(1))))
        }
        EditOp::SetNotes { slide, notes } => {
            set_notes(&slide_at(s, *slide)?, notes)?;
            Ok(Outcome::written(
                notes.chars().count() as u64,
                false,
                format!("notes of slide {slide}"),
            ))
        }
        EditOp::ApplyDesign {
            theme_path,
            font,
            theme_colors,
            heading_font,
            body_font,
        } => {
            apply_design(s, theme_path.as_deref(), font.as_deref())?;
            draw::theme(
                s,
                theme_colors.as_ref(),
                heading_font.as_deref(),
                body_font.as_deref(),
            )?;
            Ok(Outcome::at("the whole deck"))
        }
        EditOp::SetBackground {
            slides,
            all,
            color,
            gradient,
            picture,
            transparency_pct,
            follow_master,
        } => draw::set_background(
            s,
            &draw::BackgroundSpec {
                slides,
                all: *all,
                color: *color,
                gradient: gradient.as_ref(),
                picture: picture.as_deref(),
                transparency_pct: *transparency_pct,
                follow_master: *follow_master,
            },
        ),
        EditOp::MorphTo {
            slide,
            changes,
            mode,
            duration_s,
        } => anim::morph_to(s, *slide, changes, *mode, *duration_s),

        // ---- shapes ----
        EditOp::AddTextBox {
            slide,
            text,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            format,
            name,
            style,
            text_frame,
        } => add_text_box(
            s,
            *slide,
            text,
            [*left_pt, *top_pt, *width_pt, *height_pt],
            format.as_ref(),
            &draw::Finish {
                name: name.as_deref(),
                style: style.as_ref(),
                text_frame: text_frame.as_ref(),
                rotation_deg: None,
                adjustments: &[],
            },
            ctx,
        ),
        EditOp::AddShape {
            slide,
            shape,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            fill,
            text,
            name,
            style,
            text_frame,
            rotation_deg,
            adjustments,
        } => add_shape(
            s,
            *slide,
            shape,
            [*left_pt, *top_pt, *width_pt, *height_pt],
            *fill,
            text.as_deref(),
            &draw::Finish {
                name: name.as_deref(),
                style: style.as_ref(),
                text_frame: text_frame.as_ref(),
                rotation_deg: *rotation_deg,
                adjustments,
            },
        ),
        EditOp::FormatShape {
            slide,
            shape,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            rotation_deg,
            flip,
            lock_aspect,
            name,
            visible,
            text,
            shape_type,
            style,
            text_frame,
            adjustments,
        } => draw::format_shape(
            s,
            *slide,
            shape,
            &draw::ShapeChange {
                left_pt: *left_pt,
                top_pt: *top_pt,
                width_pt: *width_pt,
                height_pt: *height_pt,
                rotation_deg: *rotation_deg,
                flip: *flip,
                lock_aspect: *lock_aspect,
                name: name.as_deref(),
                visible: *visible,
                text: text.as_deref(),
                shape_type: shape_type.as_deref(),
                style: style.as_ref(),
                text_frame: text_frame.as_ref(),
                adjustments,
            },
        ),
        EditOp::AddConnector {
            slide,
            from,
            to,
            kind,
            label,
            style,
            name,
        } => draw::add_connector(
            s,
            *slide,
            &draw::ConnectorSpec {
                from,
                to,
                kind: *kind,
                label: label.as_deref(),
                style: style.as_ref(),
                name: name.as_deref(),
            },
        ),
        EditOp::DrawDiagram {
            slide,
            nodes,
            edges,
            direction,
            area,
            node_width_pt,
            node_height_pt,
            style,
            name,
        } => draw::draw_diagram(
            s,
            *slide,
            &draw::DiagramSpec {
                nodes,
                edges,
                direction: *direction,
                area: *area,
                node_width_pt: *node_width_pt,
                node_height_pt: *node_height_pt,
                style: style.as_ref(),
                name: name.as_deref(),
            },
        ),
        EditOp::ArrangeShapes {
            slide,
            shapes,
            action,
            align,
            direction,
            merge,
            name,
        } => draw::arrange(
            s,
            *slide,
            &draw::ArrangeSpec {
                shapes,
                action: *action,
                align: *align,
                direction: *direction,
                merge: *merge,
                name: name.as_deref(),
            },
        ),
        EditOp::AddFreeform {
            slide,
            path,
            points_pt,
            style,
            name,
        } => draw::add_freeform(
            s,
            *slide,
            path.as_deref(),
            points_pt,
            style.as_ref(),
            name.as_deref(),
        ),
        EditOp::AddSmartArt {
            slide,
            layout,
            items,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            name,
        } => draw::add_smart_art(
            s,
            *slide,
            &draw::SmartArtSpec {
                layout,
                items,
                left_pt: *left_pt,
                top_pt: *top_pt,
                width_pt: *width_pt,
                height_pt: *height_pt,
                name: name.as_deref(),
            },
        ),
        EditOp::AddChart {
            slide,
            chart_type,
            data,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            title,
            name,
        } => draw::add_chart(
            s,
            *slide,
            &draw::ChartSpec {
                chart_type: *chart_type,
                data,
                left_pt: *left_pt,
                top_pt: *top_pt,
                width_pt: *width_pt,
                height_pt: *height_pt,
                title: title.as_deref(),
                name: name.as_deref(),
            },
        ),

        // ---- animation & transition ----
        EditOp::AddAnimation {
            slide,
            shape,
            effect,
            kind,
            direction,
            trigger,
            trigger_shape,
            delay_s,
            duration_s,
            by,
            repeat,
            until_next_click,
            rewind,
            amount,
            color,
            path_pt,
            after,
            after_color,
        } => anim::add_animation(
            s,
            *slide,
            shape,
            &anim::AnimSpec {
                effect: *effect,
                kind: *kind,
                direction: *direction,
                trigger: *trigger,
                trigger_shape: trigger_shape.as_ref(),
                delay_s: *delay_s,
                duration_s: *duration_s,
                by: *by,
                repeat: *repeat,
                until_next_click: *until_next_click,
                rewind: *rewind,
                amount: *amount,
                color: *color,
                path_pt,
                after: *after,
                after_color: *after_color,
            },
        ),
        EditOp::ClearAnimations {
            slide,
            index: Some(index),
            ..
        } => anim::clear_one(s, *slide, *index),
        EditOp::ClearAnimations { slide, shape, .. } => clear_animations(s, *slide, shape.as_ref()),
        EditOp::MoveAnimation { slide, from, to } => anim::move_animation(s, *slide, *from, *to),
        EditOp::SetTransition {
            slide,
            effect,
            duration_s,
            advance_after_s,
            ..
        } => anim::set_transition(s, *slide, *effect, *duration_s, *advance_after_s),

        // ---- text ----
        EditOp::WriteText {
            target,
            at,
            text,
            style,
            format,
        } => write_text(s, target, *at, text, style.as_deref(), format.as_ref(), ctx),
        EditOp::Delete { target } => {
            delete(s, target)?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::FormatText { target, format } => {
            format_caps::check_text(format, &POWERPOINT)?;
            let ranges = text::ranges(s, target)?;
            for r in &ranges {
                text::format(r, format)?;
            }
            Ok(Outcome::at(spans(target, ranges.len())))
        }
        EditOp::FormatParagraph { target, format } => {
            for r in &text::ranges(s, target)? {
                format_paragraph(r, format)?;
            }
            Ok(Outcome::at(describe(target)))
        }
        EditOp::ApplyStyle { target, style } => {
            for r in &text::ranges(s, target)? {
                apply_style(s, r, style)?;
            }
            Ok(Outcome::at(describe(target)))
        }
        EditOp::ListFormat { target, numbered } => {
            for r in &text::ranges(s, target)? {
                list_format(r, *numbered)?;
            }
            Ok(Outcome::at(describe(target)))
        }
        EditOp::FindReplace {
            find,
            replace,
            match_case,
            whole_word,
            all,
        } => {
            let hits = find_replace(s, find, replace, *match_case, *whole_word, *all)?;
            Ok(Outcome::written(
                hits * replace.chars().count() as u64,
                false,
                format!("“{find}” ({hits} replaced)"),
            ))
        }

        // ---- slide furniture ----
        EditOp::InsertTable {
            target,
            rows,
            header,
            style,
            left_pt,
            top_pt,
            width_pt,
            height_pt,
            col_widths_pt,
            merges,
            cell_fills,
            name,
            ..
        } => {
            let shape = insert_table(s, target, rows, *header, style.as_deref())?;
            draw::table_layout(
                &shape,
                &draw::TableLayout {
                    left_pt: *left_pt,
                    top_pt: *top_pt,
                    width_pt: *width_pt,
                    height_pt: *height_pt,
                    col_widths_pt,
                    merges,
                    cell_fills,
                    name: name.as_deref(),
                },
            )?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::InsertImage {
            target,
            path,
            width_pt,
            height_pt,
            left_pt,
            top_pt,
            crop_pt,
            name,
            ..
        } => {
            let picture = insert_image(s, target, path, *width_pt)?;
            draw::picture_layout(
                &picture,
                &draw::PictureLayout {
                    left_pt: *left_pt,
                    top_pt: *top_pt,
                    width_pt: height_pt.and(*width_pt),
                    height_pt: *height_pt,
                    crop_pt: *crop_pt,
                },
                name.as_deref(),
            )?;
            Ok(Outcome::at(describe(target)))
        }
        EditOp::HeaderFooter {
            header,
            footer,
            page_numbers,
            ..
        } => {
            header_footer(s, header.as_deref(), footer.as_deref(), *page_numbers)?;
            Ok(Outcome::at("footer / slide numbers"))
        }
        EditOp::PageSetup {
            orientation,
            paper,
            width_pt,
            height_pt,
            ..
        } => {
            page_setup(s, *orientation, paper.as_deref())?;
            if let (Some(w), Some(h)) = (width_pt, height_pt) {
                draw::slide_size_pt(s, *w, *h)?;
            }
            Ok(Outcome::at("slide size"))
        }
        EditOp::Comment { target, text } => {
            comment(s, target, text)?;
            Ok(Outcome::at(describe(target)))
        }

        // ---- not a PowerPoint concept ----
        EditOp::InsertBreak { .. } => Err(OfficeError::Unsupported(
            "slides have no page, section or column breaks — add a slide instead".into(),
        )),
        EditOp::InsertToc { .. } => Err(OfficeError::Unsupported(
            "PowerPoint has no table-of-contents field — build an agenda slide from the slide titles instead"
                .into(),
        )),
        EditOp::TrackChanges { .. } => Err(OfficeError::Unsupported(
            "PowerPoint does not track revisions; use comments to mark up a deck".into(),
        )),
        EditOp::RunMacro { name, args } => Ok(Outcome::at(crate::macro_ops::run(s, name, args)?)),
        EditOp::AddMacroModule {
            module,
            code,
            replace,
        } => Ok(Outcome::at(crate::macro_ops::add_module(
            &s.document,
            s.kind,
            module,
            code,
            *replace,
        )?)),
        other => Err(OfficeError::Unsupported(format!(
            "PowerPoint cannot do {}: it is not a PowerPoint operation",
            other.tag()
        ))),
    }
}

// ---------------------------------------------------------------------------
// Slides and shapes
// ---------------------------------------------------------------------------

fn slide_count(s: &Session) -> Result<i64, OfficeError> {
    s.document.obj("Slides")?.int("Count")
}

/// One slide by its 1-based index, refusing an index the deck does not have.
///
/// PowerPoint answers an out-of-range `Slides.Item` with a bare "invalid request" HRESULT, which
/// tells the agent nothing; the bound is checked here so the message can name what was asked for.
fn slide_at(s: &Session, index: u32) -> Result<Dispatch, OfficeError> {
    // Inside a batch, a number names the slide it had before the batch (see [`apply`]).
    if let Some(id) = pinned_id(index) {
        if is_doomed_slide(id) {
            return Err(OfficeError::InvalidArgument(format!(
                "slide {index} is deleted by an earlier operation in this edit"
            )));
        }
        return slide_by_id(s, id)
            .map_err(|_| OfficeError::InvalidArgument(format!("slide {index} no longer exists")));
    }
    let slides = s.document.obj("Slides")?;
    let count = slides.int("Count").unwrap_or(0);
    if index < 1 || i64::from(index) > count {
        return Err(OfficeError::InvalidArgument(format!(
            "there is no slide {index}; this presentation has {count} slides"
        )));
    }
    slides.call("Item", &[Arg::I32(idx(index))])?.object("Item")
}

/// One shape of a slide, by 1-based index or by name.
///
/// `Shapes.Item` accepts either, which is why the agent may name a shape it read back from
/// `document.read` without knowing its position.
fn shape_on(slide: &Dispatch, shape: &ShapeRef) -> Result<Dispatch, OfficeError> {
    let shapes = slide.obj("Shapes")?;
    match shape {
        ShapeRef::Index(n) => {
            let count = shapes.int("Count").unwrap_or(0);
            if *n < 1 || i64::from(*n) > count {
                return Err(OfficeError::InvalidArgument(format!(
                    "there is no shape {n} on this slide; it has {count} shapes"
                )));
            }
            shapes.call("Item", &[Arg::I32(idx(*n))])?.object("Item")
        }
        ShapeRef::Name(name) => shapes
            .call("Item", &[Arg::Str(name)])
            .and_then(|o| o.object("Item"))
            .map_err(|_| OfficeError::InvalidArgument(format!("no shape called “{name}” on this slide"))),
        ShapeRef::Id { id } => shape_by_id(slide, i64::from(*id))
            .map_err(|_| OfficeError::InvalidArgument(format!("no shape with id {id} on this slide"))),
    }
}

/// The shape a target denotes, refusing one an earlier operation of the batch deletes.
fn shape_of(s: &Session, target: &Target) -> Result<Dispatch, OfficeError> {
    let shape = locate_shape(s, target)?;
    let doomed = with_batch(|b| b.doomed_shapes.clone()).unwrap_or_default();
    if !doomed.is_empty() {
        let key = (shape.obj("Parent")?.int("SlideID")?, shape.int("Id")?);
        if doomed.contains(&key) {
            return Err(OfficeError::InvalidArgument(format!(
                "{} is deleted by an earlier operation in this edit",
                describe(target)
            )));
        }
    }
    Ok(shape)
}

fn locate_shape(s: &Session, target: &Target) -> Result<Dispatch, OfficeError> {
    match target {
        Target::Shape { slide, shape } => shape_on(&slide_at(s, *slide)?, shape),
        Target::Slide { index } => main_text_shape(&slide_at(s, *index)?),
        // `DocumentWindow.Selection.ShapeRange` is the documented way from a selection to shapes;
        // a text selection reports the shape it lives in, so one path covers both.
        Target::Selection => s
            .window
            .obj("Selection")?
            .obj("ShapeRange")?
            .call("Item", &[Arg::I32(1)])?
            .object("Item")
            .map_err(|_| OfficeError::InvalidArgument("nothing is selected in PowerPoint".into())),
        other => Err(no_such_target(other)),
    }
}

/// The error for a target PowerPoint has no counterpart for (or, for text targets, not yet).
fn no_such_target(target: &Target) -> OfficeError {
    match target {
        Target::Text { .. } => textspan::not_yet("PowerPoint"),
        other => OfficeError::Unsupported(format!(
            "PowerPoint has no {} target; use shape, slide or selection",
            other.kind()
        )),
    }
}

/// The shape "write into this slide" means.
///
/// Placeholder 2 is the body/content on every built-in layout that has one and placeholder 1 is the
/// title, so the body is the natural target; a blank layout has no placeholders at all and the
/// first shape that can hold text is then the only sensible guess.
fn main_text_shape(slide: &Dispatch) -> Result<Dispatch, OfficeError> {
    let shapes = slide.obj("Shapes")?;
    if let Ok(placeholders) = shapes.obj("Placeholders") {
        let count = placeholders.int("Count").unwrap_or(0);
        for i in [2, 1] {
            if count < i64::from(i) {
                continue;
            }
            if let Ok(p) = placeholders
                .call("Item", &[Arg::I32(i)])
                .and_then(|o| o.object("Item"))
            {
                return Ok(p);
            }
        }
    }
    let count = shapes.int("Count").unwrap_or(0);
    for i in 1..=count {
        let Ok(shape) = shapes
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
            .and_then(|o| o.object("Item"))
        else {
            continue;
        };
        if tri_state(&shape, "HasTextFrame") {
            return Ok(shape);
        }
    }
    Err(OfficeError::InvalidArgument(
        "this slide has no placeholder or text box to write into — add a text box first".into(),
    ))
}

/// The `TextRange` a target denotes.
fn text_range_of(s: &Session, target: &Target) -> Result<Dispatch, OfficeError> {
    let shape = shape_of(s, target)?;
    // Asking a picture or a line for its TextFrame raises; `HasTextFrame` is the documented guard.
    if !tri_state(&shape, "HasTextFrame") {
        return Err(OfficeError::InvalidArgument(format!(
            "{} cannot hold text",
            describe(target)
        )));
    }
    shape.obj("TextFrame")?.obj("TextRange")
}

/// Where a text change landed: the target, and how many places a search changed.
fn spans(target: &Target, n: usize) -> String {
    if n > 1 {
        format!("{} ({n} places)", describe(target))
    } else {
        describe(target)
    }
}

/// Slide width and height in points, used to place shapes an operation did not position itself.
fn slide_size(s: &Session) -> (f64, f64) {
    let Ok(setup) = s.document.obj("PageSetup") else {
        return (DEFAULT_SLIDE_WIDTH, DEFAULT_SLIDE_HEIGHT);
    };
    let width = setup.int("SlideWidth").unwrap_or(0);
    let height = setup.int("SlideHeight").unwrap_or(0);
    (
        if width > 0 {
            width as f64
        } else {
            DEFAULT_SLIDE_WIDTH
        },
        if height > 0 {
            height as f64
        } else {
            DEFAULT_SLIDE_HEIGHT
        },
    )
}

/// Short description of a target, for the step card.
fn describe(target: &Target) -> String {
    match target {
        Target::Selection => "the selection".into(),
        Target::Slide { index } => format!("slide {index}"),
        Target::Shape {
            slide,
            shape: ShapeRef::Index(n),
        } => format!("shape {n} on slide {slide}"),
        Target::Shape {
            slide,
            shape: ShapeRef::Name(name),
        } => format!("“{name}” on slide {slide}"),
        Target::Text { within, .. } => format!("text in {}", describe(within)),
        other => other.kind().to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Writing text
// ---------------------------------------------------------------------------

/// PowerPoint ends a paragraph with `\r`; a bare `\n` shows up as a stray glyph.
fn ppt_text(text: &str) -> String {
    text.replace("\r\n", "\r").replace('\n', "\r")
}

/// Write `text` into a `TextRange` at the requested rhythm and position.
///
/// Each chunk is inserted after the range the previous chunk returned rather than after the
/// original range: `TextRange.InsertAfter` hands back the range of what it just inserted, so
/// chaining on that is what keeps successive chunks in order instead of re-inserting at one spot.
/// An insertion *before* the range can only anchor once — the first chunk goes in with
/// `InsertBefore` and the rest chain after it, otherwise the text would come out reversed.
fn type_into(
    range: &Dispatch,
    text: &str,
    at: InsertAt,
    ctx: &ApplyCtx<'_>,
) -> Result<crate::typing::Typed, OfficeError> {
    let text = ppt_text(text);
    if at == InsertAt::Replace {
        // Setting Text to "" is the documented way to empty a range; Delete would remove the
        // paragraph mark with it and merge the placeholder into the next one.
        range.put("Text", Arg::Str(""))?;
    }
    let cursor = RefCell::new(range.clone());
    let mut anchor_before = matches!(at, InsertAt::Before | InsertAt::Start);
    crate::typing::run(
        &text,
        ctx.mode,
        ctx.control,
        ctx.progress,
        oa_office::pace::WORD_PAGE_CHARS_PER_SEC,
        |chunk| {
            let member = if anchor_before {
                "InsertBefore"
            } else {
                "InsertAfter"
            };
            let inserted = cursor.borrow().call(member, &[Arg::Str(chunk)])?.object(member)?;
            *cursor.borrow_mut() = inserted;
            anchor_before = false;
            Ok(())
        },
    )
}

/// Write text into the shape a target denotes, optionally styled and formatted.
fn write_text(
    s: &Session,
    target: &Target,
    at: InsertAt,
    text: &str,
    style: Option<&str>,
    format: Option<&TextFormat>,
    ctx: &ApplyCtx<'_>,
) -> Result<Outcome, OfficeError> {
    let mut found = text::ranges(s, target)?;
    if found.len() != 1 {
        return Err(OfficeError::InvalidArgument(format!(
            "write_text writes into one place; the target selects {} (drop find.all)",
            found.len()
        )));
    }
    let range = found.remove(0);
    let typed = type_into(&range, text, at, ctx)?;
    // Style and format apply to the shape's whole text: PowerPoint ranges are addressed by
    // character offset, and re-deriving the offsets of what was just typed would break the moment
    // the user edits the slide mid-batch. A shape is the unit a deck is formatted in anyway.
    if let Some(style) = style {
        apply_style(s, &range, style)?;
    }
    if let Some(format) = format {
        format_text(&range, format)?;
    }
    Ok(Outcome::written(typed.chars, typed.cancelled, describe(target)))
}

/// Delete what a target denotes: a whole slide, or one shape. Inside a batch the deletion waits
/// for the end of the batch, so later operations still find the slides and shapes they name.
fn delete(s: &Session, target: &Target) -> Result<(), OfficeError> {
    match target {
        Target::Slide { index } => {
            let slide = slide_at(s, *index)?;
            let id = slide.int("SlideID")?;
            if with_batch(|b| b.doomed_slides.push(id)).is_none() {
                slide.call("Delete", &[])?;
            }
        }
        other => {
            let shape = shape_of(s, other)?;
            let key = (shape.obj("Parent")?.int("SlideID")?, shape.int("Id")?);
            if with_batch(|b| b.doomed_shapes.push(key)).is_none() {
                shape.call("Delete", &[])?;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------

/// Character formatting. Fields PowerPoint's driver does not set (highlight, which PowerPoint
/// only has on TextRange2 in Microsoft 365 builds; the new v2 fields) were refused by the batch's
/// preflight, so nothing is dropped here.
fn format_text(range: &Dispatch, format: &TextFormat) -> Result<(), OfficeError> {
    format_caps::check_text(format, &POWERPOINT)?;
    let font = range.obj("Font")?;
    if let Some(name) = &format.font {
        font.put("Name", Arg::Str(name))?;
        // `Name` only covers the Latin run; CJK characters keep the theme's East Asian face until
        // `NameFarEast` is set too, which is why "use this font" otherwise appears to do nothing on
        // a Chinese deck. Older builds lack the property, so a failure is not fatal.
        let _ = font.put("NameFarEast", Arg::Str(name));
    }
    if let Some(size) = format.size {
        font.put("Size", Arg::F64(f64::from(size)))?;
    }
    if let Some(bold) = format.bold {
        font.put("Bold", Arg::I32(mso(bold)))?;
    }
    if let Some(italic) = format.italic {
        font.put("Italic", Arg::I32(mso(italic)))?;
    }
    if let Some(underline) = format.underline {
        let on = match underline.style() {
            UnderlineStyle::Single => true,
            UnderlineStyle::None => false,
            other => {
                return Err(OfficeError::Unsupported(format!(
                    "PowerPoint cannot set underline \"{other}\" yet; use true or false"
                )));
            }
        };
        font.put("Underline", Arg::I32(mso(on)))?;
    }
    if let Some(color) = format.color {
        // `Font.Color` is a ColorFormat; the number lives on its `RGB` property and is a
        // COLORREF (blue-green-red), the same reversed order Word uses.
        font.obj("Color")?.put("RGB", Arg::I32(color.bgr()))?;
    }
    Ok(())
}

fn format_paragraph(range: &Dispatch, format: &ParagraphFormat) -> Result<(), OfficeError> {
    format_caps::check_paragraph(format, &POWERPOINT)?;
    let paragraphs = range.obj("ParagraphFormat")?;
    if let Some(alignment) = format.alignment {
        paragraphs.put("Alignment", Arg::I32(alignment_code(alignment)))?;
    }
    if let Some(line) = format.line_spacing {
        // `LineRuleWithin = msoTrue` makes SpaceWithin a multiple of single spacing; msoFalse would
        // make the same number mean points, which is not what the field promises.
        paragraphs.put("LineRuleWithin", Arg::I32(MSO_TRUE))?;
        paragraphs.put("SpaceWithin", Arg::F64(f64::from(line)))?;
    }
    if let Some(before) = format.space_before_pt {
        paragraphs.put("LineRuleBefore", Arg::I32(MSO_FALSE))?;
        paragraphs.put("SpaceBefore", Arg::F64(f64::from(before)))?;
    }
    if let Some(after) = format.space_after_pt {
        paragraphs.put("LineRuleAfter", Arg::I32(MSO_FALSE))?;
        paragraphs.put("SpaceAfter", Arg::F64(f64::from(after)))?;
    }
    // Indents (`first_line_indent_chars`, `left_indent_pt` …) are Word's ruler indents. A
    // PowerPoint paragraph is indented by its outline level, and the ruler margins live on
    // TextRange2's ParagraphFormat; until that is mapped they are refused by the preflight
    // (`format_caps::POWERPOINT`), never silently ignored.
    Ok(())
}

/// `PpParagraphAlignment` of an alignment.
fn alignment_code(alignment: Alignment) -> i32 {
    match alignment {
        Alignment::Left => 1,
        Alignment::Center => 2,
        Alignment::Right => 3,
        Alignment::Justify => 4,
        Alignment::Distribute => 5,
    }
}

/// Bulleted / numbered list, or plain text when `numbered` is `None`.
fn list_format(range: &Dispatch, numbered: Option<bool>) -> Result<(), OfficeError> {
    let bullet = range.obj("ParagraphFormat")?.obj("Bullet")?;
    match numbered {
        // `Bullet.Type = ppBulletNone` is rejected on some builds; hiding the bullet is the
        // documented way to turn a list back into plain paragraphs.
        None => bullet.put("Visible", Arg::I32(MSO_FALSE))?,
        Some(false) => {
            bullet.put("Type", Arg::I32(PP_BULLET_UNNUMBERED))?;
            bullet.put("Visible", Arg::I32(MSO_TRUE))?;
        }
        Some(true) => {
            bullet.put("Type", Arg::I32(PP_BULLET_NUMBERED))?;
            bullet.put("Visible", Arg::I32(MSO_TRUE))?;
        }
    }
    Ok(())
}

/// Apply a "style" by name.
///
/// PowerPoint has no named text styles — there is no `TextRange.Style`. What it does have is the
/// slide master's text styles, which is where a deck's real title/body typography is defined, so a
/// style name is resolved to one of those and its level-1 font is copied onto the range. That makes
/// "apply the title style" mean the deck's own title look rather than a font this code invented.
fn apply_style(s: &Session, range: &Dispatch, style: &str) -> Result<(), OfficeError> {
    let Some(kind) = text_style_id(style) else {
        return Err(OfficeError::InvalidArgument(format!(
            "PowerPoint has no style called “{style}”; it only knows the slide master's title, body and default text styles"
        )));
    };
    let source = s
        .document
        .obj("SlideMaster")?
        .call("TextStyles", &[Arg::I32(kind)])?
        .object("TextStyles")?
        .obj("Levels")?
        .call("Item", &[Arg::I32(1)])?
        .object("Item")?
        .obj("Font")?;
    let font = range.obj("Font")?;
    if let Ok(name) = source.string("Name") {
        if !name.is_empty() {
            font.put("Name", Arg::Str(&name))?;
        }
    }
    if let Ok(size) = source.int("Size") {
        if size > 0 {
            font.put("Size", Arg::F64(size as f64))?;
        }
    }
    if let Ok(bold) = source.int("Bold") {
        font.put("Bold", Arg::I32(i32::try_from(bold).unwrap_or(MSO_FALSE)))?;
    }
    Ok(())
}

/// `PpTextStyleType` for the style names an agent uses.
fn text_style_id(style: &str) -> Option<i32> {
    let id = match style.trim().to_ascii_lowercase().as_str() {
        "title" | "heading" | "heading 1" | "h1" => PP_TITLE_STYLE,
        "body" | "content" | "text" | "normal" | "bullet" => PP_BODY_STYLE,
        "default" => PP_DEFAULT_STYLE,
        _ => return None,
    };
    Some(id)
}

// ---------------------------------------------------------------------------
// Slide operations
// ---------------------------------------------------------------------------

/// `Slides.Add(Index, Layout)`, then fill the title, body and notes.
///
/// `after` is a position, not an identity: the new slide is inserted *at* `after + 1`, and a
/// missing `after` appends. Title and body go through the typing executor so a new slide can be
/// built at a human rhythm like any other text.
fn add_slide(
    s: &Session,
    after: Option<Position>,
    layout: &str,
    title: Option<&str>,
    body: &[String],
    notes: Option<&str>,
    ctx: &ApplyCtx<'_>,
) -> Result<Outcome, OfficeError> {
    let layout = layout_code(layout)?;
    pace_new_slide();
    let slides = s.document.obj("Slides")?;
    let count = slides.int("Count").unwrap_or(0);
    let mut warning = None;
    let position = match after {
        // After a slide the batch pinned: wherever that slide is now.
        Some(Position::Index(n)) if n >= 1 && pinned_id(n).is_some() => {
            slide_at(s, n)?.int("SlideIndex")? + 1
        }
        // A number past the end can only name a slide this batch added (`check_slides` refuses
        // the rest); one that is still past the deck lands at the end, with a warning.
        Some(Position::Index(n)) if i64::from(n) > count => {
            warning = Some(format!(
                "after {n} is past the end of the {count}-slide deck; the slide was added at the end (write \"after\":\"end\" for that)"
            ));
            count + 1
        }
        Some(Position::Index(n)) => i64::from(n) + 1,
        Some(Position::End) | None => count + 1,
    };
    let position = i32::try_from(position).unwrap_or(1);
    let slide = slides
        .call("Add", &[Arg::I32(position), Arg::I32(layout)])?
        .object("Add")?;

    let mut chars = 0u64;
    let mut cancelled = false;

    if let Some(title) = title {
        // `Shapes.HasTitle` / `Shapes.Title` is the documented route to the title placeholder and
        // works on layouts whose title is not placeholder 1.
        let shapes = slide.obj("Shapes")?;
        let holder = if tri_state(&shapes, "HasTitle") {
            shapes.obj("Title").ok()
        } else {
            None
        };
        if let Some(range) = holder
            .and_then(|h| h.obj("TextFrame").ok())
            .and_then(|f| f.obj("TextRange").ok())
        {
            let typed = type_into(&range, title, InsertAt::Replace, ctx)?;
            chars += typed.chars;
            cancelled |= typed.cancelled;
        }
    }

    if !body.is_empty() && !cancelled {
        // One bullet per entry: PowerPoint splits a placeholder into paragraphs on `\r`.
        let text = body.join("\r");
        let range = body_range(s, &slide)?;
        let typed = type_into(&range, &text, InsertAt::Replace, ctx)?;
        chars += typed.chars;
        cancelled |= typed.cancelled;
    }

    if let Some(notes) = notes {
        set_notes(&slide, notes)?;
        chars += notes.chars().count() as u64;
    }

    let mut outcome = Outcome::written(chars, cancelled, format!("slide {position}"));
    outcome.warning = warning;
    Ok(outcome)
}

thread_local! {
    /// When the last slide was added on this STA thread (slide pacing).
    static LAST_SLIDE: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

/// At most one new slide per second (`oa_office::pace::SLIDE_INTERVAL_MS`).
fn pace_new_slide() {
    let interval = std::time::Duration::from_millis(oa_office::pace::SLIDE_INTERVAL_MS);
    if let Some(last) = LAST_SLIDE.with(std::cell::Cell::get) {
        let elapsed = last.elapsed();
        if elapsed < interval {
            crate::sta::pumped_sleep(u64::try_from((interval - elapsed).as_millis()).unwrap_or(0));
        }
    }
    LAST_SLIDE.with(|l| l.set(Some(std::time::Instant::now())));
}

/// The range body text goes into: the content placeholder, or a text box standing in for it.
///
/// "Blank" and "title only" layouts have no body placeholder, and an agent that asks for body text
/// on one of them means it — silently dropping the text would be the worst answer, so a text box
/// covering the usual content area is created instead.
fn body_range(s: &Session, slide: &Dispatch) -> Result<Dispatch, OfficeError> {
    let shapes = slide.obj("Shapes")?;
    if let Some(range) = placeholder_body_range(&shapes) {
        return Ok(range);
    }
    let (width, height) = slide_size(s);
    let box_ = shapes
        .call(
            "AddTextbox",
            &[
                Arg::I32(MSO_TEXT_HORIZONTAL),
                Arg::F64(width * 0.10),
                Arg::F64(height * 0.28),
                Arg::F64(width * 0.80),
                Arg::F64(height * 0.60),
            ],
        )?
        .object("AddTextbox")?;
    box_.obj("TextFrame")?.obj("TextRange")
}

/// The content placeholder's text range, when the layout has one. Every step is fallible on a
/// layout without a body, which is why the whole lookup answers with `None` rather than an error.
fn placeholder_body_range(shapes: &Dispatch) -> Option<Dispatch> {
    let placeholders = shapes.obj("Placeholders").ok()?;
    if placeholders.int("Count").unwrap_or(0) < 2 {
        return None;
    }
    let body = placeholders
        .call("Item", &[Arg::I32(2)])
        .ok()?
        .object("Item")
        .ok()?;
    if !tri_state(&body, "HasTextFrame") {
        return None;
    }
    body.obj("TextFrame").ok()?.obj("TextRange").ok()
}

/// `PpSlideLayout` for the layout names an agent uses (spaces, hyphens and underscores alike,
/// any case, a few Chinese names).
///
/// An unknown name is refused with the list, before anything changes (the batch's preflight
/// checks it): it used to become the text layout without a word, so a "title_only" slide got a
/// body placeholder nobody asked for.
fn layout_code(layout: &str) -> Result<i32, OfficeError> {
    Ok(match oa_office::values::normalize_name(layout).as_str() {
        "title" | "title_slide" | "cover" | "标题幻灯片" | "标题页" | "封面" | "封面页" => 1,
        "text" | "title_and_content" | "title_and_text" | "content" | "bullets" | "标题和内容" => {
            PP_LAYOUT_TEXT
        }
        "two_content" | "two_column_text" | "comparison" | "two_column" | "两栏内容" | "比较" => 3,
        "table" => 4,
        "title_only" | "仅标题" => 11,
        "section_header" | "section" | "节标题" | "章节" | "章节页" | "过渡页" => 33,
        "blank" | "empty" | "空白" => 12,
        "large_object" | "picture" | "full_image" | "图片" => 15,
        "object" | "content_only" => 16,
        "vertical_text" | "竖排文字" => 25,
        _ => {
            return Err(OfficeError::InvalidArgument(format!(
                "“{layout}” is not a slide layout; use {}",
                oa_office::vocab::SLIDE_LAYOUTS
            )));
        }
    })
}

/// `Slide.NotesPage.Shapes.Placeholders(2).TextFrame.TextRange.Text`.
///
/// Notes are set in one go rather than typed: they are not visible during a presentation-building
/// session, so pacing them would only cost the user time.
fn set_notes(slide: &Dispatch, notes: &str) -> Result<(), OfficeError> {
    let placeholder = slide
        .obj("NotesPage")?
        .obj("Shapes")?
        .obj("Placeholders")?
        .call("Item", &[Arg::I32(NOTES_BODY_PLACEHOLDER)])?
        .object("Item")
        .map_err(|_| {
            OfficeError::InvalidArgument("this slide's notes page has no notes placeholder".into())
        })?;
    placeholder
        .obj("TextFrame")?
        .obj("TextRange")?
        .put("Text", Arg::Str(&ppt_text(notes)))?;
    Ok(())
}

/// Theme and/or deck-wide font.
fn apply_design(s: &Session, theme_path: Option<&str>, font: Option<&str>) -> Result<(), OfficeError> {
    if let Some(path) = theme_path {
        // `Presentation.ApplyTheme` takes a .thmx; `ApplyTemplate` takes a .potx/.pot. Both are
        // documented and an agent handed "a theme file" cannot be expected to know which it has,
        // so the second is tried when the first refuses the file.
        if s.document.call("ApplyTheme", &[Arg::Str(path)]).is_err() {
            s.document.call("ApplyTemplate", &[Arg::Str(path)]).map_err(|e| {
                OfficeError::InvalidArgument(format!(
                    "PowerPoint could not apply “{path}” as a theme or a template: {e}"
                ))
            })?;
        }
    }
    if let Some(font) = font {
        // The master's text styles decide the typography of everything that is still on-theme, and
        // the shapes already on the slides carry their own font, so both have to be set for "use
        // this font" to be true of the deck a user looks at.
        if let Ok(master) = s.document.obj("SlideMaster") {
            for kind in [PP_TITLE_STYLE, PP_BODY_STYLE, PP_DEFAULT_STYLE] {
                let _ = set_style_font(&master, kind, font);
            }
        }
        let slides = s.document.obj("Slides")?;
        let count = slides.int("Count").unwrap_or(0);
        for i in 1..=count {
            let Ok(slide) = slides
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                .and_then(|o| o.object("Item"))
            else {
                continue;
            };
            set_slide_font(&slide, font);
        }
    }
    Ok(())
}

/// Font of every outline level of one slide-master text style.
fn set_style_font(master: &Dispatch, kind: i32, font: &str) -> Result<(), OfficeError> {
    let levels = master
        .call("TextStyles", &[Arg::I32(kind)])?
        .object("TextStyles")?
        .obj("Levels")?;
    let count = levels.int("Count").unwrap_or(0);
    for level in 1..=count {
        let Ok(f) = levels
            .call("Item", &[Arg::I32(i32::try_from(level).unwrap_or(1))])
            .and_then(|o| o.object("Item"))
            .and_then(|l| l.obj("Font"))
        else {
            continue;
        };
        let _ = f.put("Name", Arg::Str(font));
        let _ = f.put("NameFarEast", Arg::Str(font));
    }
    Ok(())
}

/// Font of every text-bearing shape on one slide. Failures are skipped: a deck usually holds a few
/// shapes (pictures, groups) that have no font, and one of them must not abort the whole design.
fn set_slide_font(slide: &Dispatch, font: &str) {
    let Ok(shapes) = slide.obj("Shapes") else { return };
    let count = shapes.int("Count").unwrap_or(0);
    for i in 1..=count {
        let Ok(shape) = shapes
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
            .and_then(|o| o.object("Item"))
        else {
            continue;
        };
        if !tri_state(&shape, "HasTextFrame") {
            continue;
        }
        let Ok(f) = shape
            .obj("TextFrame")
            .and_then(|t| t.obj("TextRange"))
            .and_then(|r| r.obj("Font"))
        else {
            continue;
        };
        let _ = f.put("Name", Arg::Str(font));
        let _ = f.put("NameFarEast", Arg::Str(font));
    }
}

// ---------------------------------------------------------------------------
// Shape operations
// ---------------------------------------------------------------------------

/// `Shapes.AddTextbox(msoTextOrientationHorizontal, Left, Top, Width, Height)`, then the text.
fn add_text_box(
    s: &Session,
    slide: u32,
    text: &str,
    geometry: [f32; 4],
    format: Option<&TextFormat>,
    extra: &draw::Finish<'_>,
    ctx: &ApplyCtx<'_>,
) -> Result<Outcome, OfficeError> {
    let [left, top, width, height] = geometry;
    let shape = slide_at(s, slide)?
        .obj("Shapes")?
        .call(
            "AddTextbox",
            &[
                Arg::I32(MSO_TEXT_HORIZONTAL),
                Arg::F64(f64::from(left)),
                Arg::F64(f64::from(top)),
                Arg::F64(f64::from(width)),
                Arg::F64(f64::from(height)),
            ],
        )?
        .object("AddTextbox")?;
    let range = shape.obj("TextFrame")?.obj("TextRange")?;
    // The box starts empty, so Replace and End are the same thing here; Replace keeps the call
    // honest if PowerPoint ever hands back a box with placeholder text.
    let typed = type_into(&range, text, InsertAt::Replace, ctx)?;
    if let Some(format) = format {
        format_text(&range, format)?;
    }
    draw::finish(&shape, extra)?;
    Ok(Outcome::written(
        typed.chars,
        typed.cancelled,
        format!("slide {slide}"),
    ))
}

/// `Shapes.AddShape(Type, Left, Top, Width, Height)` — or `Shapes.AddLine` for a line, which
/// `AddShape` cannot make (there is no `MsoAutoShapeType` for one).
fn add_shape(
    s: &Session,
    slide: u32,
    shape: &str,
    geometry: [f32; 4],
    fill: Option<Color>,
    text: Option<&str>,
    extra: &draw::Finish<'_>,
) -> Result<Outcome, OfficeError> {
    let [left, top, width, height] = geometry;
    let kind = known_shape(shape)?;
    let shapes = slide_at(s, slide)?.obj("Shapes")?;
    let drawn = match kind {
        ShapeKind::Auto(code) => shapes
            .call(
                "AddShape",
                &[
                    Arg::I32(code),
                    Arg::F64(f64::from(left)),
                    Arg::F64(f64::from(top)),
                    Arg::F64(f64::from(width)),
                    Arg::F64(f64::from(height)),
                ],
            )?
            .object("AddShape")?,
        // `AddLine(BeginX, BeginY, EndX, EndY)`: the box the caller described becomes the line's
        // diagonal, which is the only reading of width/height a line has.
        ShapeKind::Line => shapes
            .call(
                "AddLine",
                &[
                    Arg::F64(f64::from(left)),
                    Arg::F64(f64::from(top)),
                    Arg::F64(f64::from(left + width)),
                    Arg::F64(f64::from(top + height)),
                ],
            )?
            .object("AddLine")?,
    };
    if let Some(color) = fill {
        // A colour that is not one was refused when the call was read (`oa_office::Color`).
        let bgr = color.bgr();
        match kind {
            // A line has no interior; its colour lives on `Line.ForeColor`.
            ShapeKind::Line => drawn.obj("Line")?.obj("ForeColor")?.put("RGB", Arg::I32(bgr))?,
            ShapeKind::Auto(_) => {
                let fill_format = drawn.obj("Fill")?;
                fill_format.obj("ForeColor")?.put("RGB", Arg::I32(bgr))?;
                // A shape whose fill was turned off keeps the new colour invisible.
                fill_format.put("Visible", Arg::I32(MSO_TRUE))?;
            }
        }
    }
    if let Some(t) = text {
        if !tri_state(&drawn, "HasTextFrame") {
            return Err(OfficeError::InvalidArgument(format!(
                "a {shape} cannot hold text"
            )));
        }
        drawn
            .obj("TextFrame")?
            .obj("TextRange")?
            .put("Text", Arg::Str(&ppt_text(t)))?;
    }
    draw::finish(&drawn, extra)?;
    Ok(Outcome::at(format!("slide {slide}")))
}

/// The drawing a shape name stands for, or why there is none.
fn known_shape(shape: &str) -> Result<ShapeKind, OfficeError> {
    shape_kind(shape).ok_or_else(|| {
        OfficeError::InvalidArgument(format!(
            "“{shape}” is not a shape PowerPoint knows by that name; use {}",
            oa_office::vocab::SHAPE_NAMES
        ))
    })
}

/// How a named shape is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShapeKind {
    /// `MsoAutoShapeType` for `Shapes.AddShape`.
    Auto(i32),
    /// `Shapes.AddLine` — a straight connector, which is not an auto shape.
    Line,
}

/// Shape names an agent uses → how to draw them.
///
/// Deliberately a small, documented set: an `MsoAutoShapeType` guessed wrong draws a silently wrong
/// picture, so an unknown name is refused (see [`add_shape`]) rather than approximated.
fn shape_kind(shape: &str) -> Option<ShapeKind> {
    match oa_office::values::normalize_name(shape).as_str() {
        "line" | "straight_line" => Some(ShapeKind::Line),
        _ => draw::autoshape(shape).map(ShapeKind::Auto),
    }
}

/// `Shapes.AddTable(NumRows, NumColumns, Left, Top, Width, Height)`, then fill the cells.
fn insert_table(
    s: &Session,
    target: &Target,
    rows: &[Vec<String>],
    header: bool,
    style: Option<&str>,
) -> Result<Dispatch, OfficeError> {
    if rows.is_empty() {
        return Err(OfficeError::InvalidArgument(
            "a table needs at least one row".into(),
        ));
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let slide = slide_of(s, target)?;
    let (width, height) = slide_size(s);
    let shape = slide
        .obj("Shapes")?
        .call(
            "AddTable",
            &[
                Arg::I32(i32::try_from(rows.len()).unwrap_or(1)),
                Arg::I32(i32::try_from(columns).unwrap_or(1)),
                Arg::F64(width * 0.10),
                Arg::F64(height * 0.28),
                Arg::F64(width * 0.80),
                // PowerPoint grows a table to fit its text, so the height asked for is only a
                // starting point; asking for less than the content needs is the safer direction.
                Arg::F64(height * 0.10),
            ],
        )?
        .object("AddTable")?;
    let table = shape.obj("Table")?;
    for (r, row) in rows.iter().enumerate() {
        for (c, value) in row.iter().enumerate() {
            if value.is_empty() {
                continue;
            }
            let cell = table
                .call(
                    "Cell",
                    &[
                        Arg::I32(i32::try_from(r + 1).unwrap_or(1)),
                        Arg::I32(i32::try_from(c + 1).unwrap_or(1)),
                    ],
                )?
                .object("Cell")?;
            cell.obj("Shape")?
                .obj("TextFrame")?
                .obj("TextRange")?
                .put("Text", Arg::Str(&ppt_text(value)))?;
        }
    }
    // `Table.FirstRow` is the header-row switch of the table style, which is how PowerPoint (unlike
    // Word) expresses "the first row is a header".
    let _ = table.put("FirstRow", Arg::I32(mso(header)));
    if let Some(style) = style {
        // `Table.ApplyStyle` identifies a style by its GUID, not by the human name a model would
        // produce, so a name simply does not match anything and is left to fail quietly.
        let _ = table.call("ApplyStyle", &[Arg::Str(style)]);
    }
    Ok(shape)
}

/// `Shapes.AddPicture(FileName, LinkToFile, SaveWithDocument, Left, Top)`.
fn insert_image(
    s: &Session,
    target: &Target,
    path: &str,
    width_pt: Option<f32>,
) -> Result<Dispatch, OfficeError> {
    let slide = slide_of(s, target)?;
    let (slide_width, slide_height) = slide_size(s);
    let picture = slide
        .obj("Shapes")?
        .call(
            "AddPicture",
            &[
                Arg::Str(path),
                // Not linked and saved with the document: a deck that is mailed around must not
                // break because the image lives on this machine.
                Arg::I32(MSO_FALSE),
                Arg::I32(MSO_TRUE),
                Arg::F64(slide_width * 0.15),
                Arg::F64(slide_height * 0.25),
            ],
        )?
        .object("AddPicture")?;
    if let Some(width) = width_pt {
        // Lock the aspect ratio first, so setting the width scales the height with it.
        let _ = picture.put("LockAspectRatio", Arg::I32(MSO_TRUE));
        picture.put("Width", Arg::F64(f64::from(width)))?;
        // Re-centre: the placement above assumed a full-width picture.
        let _ = picture.put("Left", Arg::F64((slide_width - f64::from(width)) / 2.0));
    }
    Ok(picture)
}

/// The slide a target names, for operations that live on a slide rather than a shape.
fn slide_of(s: &Session, target: &Target) -> Result<Dispatch, OfficeError> {
    match target {
        Target::Slide { index } | Target::Shape { slide: index, .. } => slide_at(s, *index),
        // `DocumentWindow.View.Slide` is the slide the user is looking at, which is what "here"
        // means when no slide was named.
        Target::Selection => s.window.obj("View")?.obj("Slide"),
        other => Err(no_such_target(other)),
    }
}

/// Replace text across every shape of every slide.
///
/// PowerPoint has no presentation-wide Find: `TextRange.Replace(FindWhat, ReplaceWhat, After,
/// MatchCase, WholeWords)` works on one range, so the deck is walked shape by shape. Returns how
/// many replacements were made.
fn find_replace(
    s: &Session,
    find: &str,
    replace: &str,
    match_case: bool,
    whole_word: bool,
    all: bool,
) -> Result<u64, OfficeError> {
    if find.is_empty() {
        return Err(OfficeError::InvalidArgument("nothing to find".into()));
    }
    let slides = s.document.obj("Slides")?;
    let slide_count = slides.int("Count").unwrap_or(0);
    let mut hits = 0u64;
    for i in 1..=slide_count {
        let Ok(slide) = slides
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
            .and_then(|o| o.object("Item"))
        else {
            continue;
        };
        let Ok(shapes) = slide.obj("Shapes") else { continue };
        let shape_count = shapes.int("Count").unwrap_or(0);
        for j in 1..=shape_count {
            let Ok(shape) = shapes
                .call("Item", &[Arg::I32(i32::try_from(j).unwrap_or(1))])
                .and_then(|o| o.object("Item"))
            else {
                continue;
            };
            if !tri_state(&shape, "HasTextFrame") {
                continue;
            }
            let Ok(range) = shape.obj("TextFrame").and_then(|f| f.obj("TextRange")) else {
                continue;
            };
            hits += replace_in(&range, find, replace, match_case, whole_word, all)?;
            if hits > 0 && !all {
                return Ok(hits);
            }
        }
    }
    Ok(hits)
}

/// Replacements inside one text range.
fn replace_in(
    range: &Dispatch,
    find: &str,
    replace: &str,
    match_case: bool,
    whole_word: bool,
    all: bool,
) -> Result<u64, OfficeError> {
    let mut after = 0i32;
    let mut hits = 0u64;
    for _ in 0..MAX_REPLACEMENTS_PER_SHAPE {
        // `Replace` answers with the replaced text, or Nothing when there is no match left — which
        // arrives here as a value rather than an object.
        let Ok(found) = range
            .call(
                "Replace",
                &[
                    Arg::Str(find),
                    Arg::Str(replace),
                    Arg::I32(after),
                    Arg::I32(mso(match_case)),
                    Arg::I32(mso(whole_word)),
                ],
            )
            .and_then(|o| o.object("Replace"))
        else {
            break;
        };
        hits += 1;
        if !all {
            break;
        }
        // Resume past what was just written, so a replacement containing the search text is not
        // found again. `TextRange.Start` is 1-based and `After` is "search after this position".
        let start = found.int("Start").unwrap_or(0);
        let length = found.int("Length").unwrap_or(0);
        let next = i32::try_from(start + length - 1).unwrap_or(after + 1);
        after = if next > after { next } else { after + 1 };
    }
    Ok(hits)
}

/// Footer text and slide numbers, via `HeadersFooters`.
///
/// A slide has no header — only notes pages and handouts do — so `header` is applied to the notes
/// master instead of being dropped, and `page_numbers` means the slide number placeholder.
fn header_footer(
    s: &Session,
    header: Option<&str>,
    footer: Option<&str>,
    page_numbers: bool,
) -> Result<(), OfficeError> {
    if footer.is_some() || page_numbers {
        let hf = s.document.obj("SlideMaster")?.obj("HeadersFooters")?;
        if let Some(text) = footer {
            let f = hf.obj("Footer")?;
            f.put("Text", Arg::Str(text))?;
            f.put("Visible", Arg::I32(mso(!text.is_empty())))?;
        }
        if page_numbers {
            hf.obj("SlideNumber")?.put("Visible", Arg::I32(MSO_TRUE))?;
        }
    }
    if let Some(text) = header {
        let h = s
            .document
            .obj("NotesMaster")?
            .obj("HeadersFooters")?
            .obj("Header")?;
        h.put("Text", Arg::Str(text))?;
        h.put("Visible", Arg::I32(mso(!text.is_empty())))?;
    }
    Ok(())
}

/// Slide size and orientation. Slides have no margins, so `margins_cm` has nothing to map to.
fn page_setup(s: &Session, orientation: Option<Orientation>, paper: Option<&str>) -> Result<(), OfficeError> {
    let size = paper.map(known_slide_size).transpose()?;
    let setup = s.document.obj("PageSetup")?;
    if let Some(code) = size {
        setup.put("SlideSize", Arg::I32(code))?;
    }
    if let Some(orientation) = orientation {
        let code = match orientation {
            Orientation::Portrait => MSO_ORIENT_VERTICAL,
            Orientation::Landscape => MSO_ORIENT_HORIZONTAL,
        };
        setup.put("SlideOrientation", Arg::I32(code))?;
    }
    Ok(())
}

/// The `PpSlideSizeType` of a size name, or the error listing the names.
fn known_slide_size(paper: &str) -> Result<i32, OfficeError> {
    slide_size_code(paper).ok_or_else(|| {
        OfficeError::InvalidArgument(format!(
            "“{paper}” is not a slide size; use 16:9, 16:10, 4:3, a3, a4, b4, b5, letter, ledger, banner or overhead"
        ))
    })
}

/// `PpSlideSizeType` for the sizes an agent asks for.
///
/// Word's paper names and PowerPoint's slide sizes overlap only partly, and the two that matter
/// most for a deck — 16:9 and 4:3 — are not paper at all.
fn slide_size_code(paper: &str) -> Option<i32> {
    let code = match paper.trim().to_ascii_lowercase().as_str() {
        "4:3" | "on screen" | "on-screen" | "standard" => 1,
        "letter" => 2,
        "a4" => 3,
        "overhead" => 5,
        "banner" => 6,
        "ledger" => 8,
        "a3" => 9,
        "b4" => 12,
        "b5" => 13,
        "16:9" | "widescreen" | "wide" => 15,
        "16:10" => 16,
        _ => return None,
    };
    Some(code)
}

/// `Slide.Comments.Add(Left, Top, Author, AuthorInitials, Text)` — PowerPoint 2010 and later.
fn comment(s: &Session, target: &Target, text: &str) -> Result<(), OfficeError> {
    let slide = slide_of(s, target)?;
    let (width, _) = slide_size(s);
    slide.obj("Comments")?.call(
        "Add",
        &[
            // Top-right of the slide: a comment marker parked over the content hides it.
            Arg::F64(width * 0.85),
            Arg::F64(20.0),
            Arg::Str("OctoAgent"),
            Arg::Str("OA"),
            Arg::Str(text),
        ],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Animation & transition
// ---------------------------------------------------------------------------

/// The effect name behind a `MsoAnimEffect` id (the inverse of [`effect_id`]), as the reader
/// shows it and the writer accepts it.
pub(crate) fn effect_name(id: i64) -> Option<&'static str> {
    AnimEffect::ALL
        .iter()
        .find(|e| i64::from(effect_id(**e)) == id)
        .map(|e| e.as_str())
}

/// The human-readable trigger name behind a `MsoAnimTriggerType` id.
pub(crate) fn trigger_name(id: i64) -> &'static str {
    match id {
        2 => "with_previous",
        3 => "after_previous",
        _ => "on_click",
    }
}

/// Remove animations: every effect of the slide's main sequence, or only those of one shape.
///
/// The sequence is walked backwards because `Item(i).Delete()` renumbers the remaining items; a
/// forward walk would skip every second effect.
fn clear_animations(s: &Session, slide: u32, shape: Option<&ShapeRef>) -> Result<Outcome, OfficeError> {
    let slide_obj = slide_at(s, slide)?;
    let sequence = slide_obj.obj("TimeLine")?.obj("MainSequence")?;
    let count = sequence.int("Count").unwrap_or(0);
    let wanted = shape.map(|sh| shape_on(&slide_obj, sh)).transpose()?;
    let mut removed = 0i64;
    for i in (1..=count).rev() {
        let Ok(effect) = sequence
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
            .and_then(|o| o.object("Item"))
        else {
            continue;
        };
        if let Some(target) = wanted.as_ref() {
            // `Effect.Shape.Name` is the only stable identity a late-bound effect exposes; a shape
            // whose name cannot be read is left alone rather than deleted on a guess.
            let name = effect
                .obj("Shape")
                .and_then(|sh| sh.string("Name"))
                .unwrap_or_default();
            let matches = target.string("Name").map(|t| t == name).unwrap_or(false);
            if !matches {
                continue;
            }
        }
        effect.call("Delete", &[])?;
        removed += 1;
    }
    Ok(Outcome::at(match shape {
        Some(sh) => format!(
            "animations of {} ({removed} removed)",
            describe(&Target::Shape {
                slide,
                shape: sh.clone()
            })
        ),
        None => format!("animations of slide {slide} ({removed} removed)"),
    }))
}

/// Reveal a target in the window (the step card's "locate" button).
///
/// The slide an operation worked on (1-based); a new slide is the one just added.
fn ppt_op_slide(s: &Session, op: &EditOp) -> Option<i64> {
    match op {
        EditOp::AddSlide {
            after: Some(Position::Index(after)),
            ..
        } => Some(i64::from(*after) + 1),
        EditOp::AddSlide {
            after: None | Some(Position::End),
            ..
        } => s.document.obj("Slides").and_then(|sl| sl.int("Count")).ok(),
        EditOp::AddTextBox { slide, .. }
        | EditOp::AddShape { slide, .. }
        | EditOp::SetNotes { slide, .. }
        | EditOp::AddAnimation { slide, .. }
        | EditOp::ClearAnimations { slide, .. }
        | EditOp::FormatShape { slide, .. }
        | EditOp::AddConnector { slide, .. }
        | EditOp::DrawDiagram { slide, .. }
        | EditOp::ArrangeShapes { slide, .. }
        | EditOp::AddFreeform { slide, .. }
        | EditOp::AddSmartArt { slide, .. }
        | EditOp::AddChart { slide, .. }
        | EditOp::MoveAnimation { slide, .. }
        | EditOp::SetTransition {
            slide: Some(slide), ..
        } => Some(i64::from(*slide)),
        EditOp::MorphTo { slide, .. } => Some(i64::from(*slide) + 1),
        EditOp::DuplicateSlide { index } => Some(i64::from(*index) + 1),
        EditOp::WriteText {
            target: Target::Shape { slide, .. },
            ..
        } => Some(i64::from(*slide)),
        EditOp::WriteText {
            target: Target::Slide { index },
            ..
        } => Some(i64::from(*index)),
        _ => None,
    }
}

/// `DocumentWindow.View.GotoSlide` has to come first: `Shape.Select` only works on the slide the
/// window is actually showing.
pub(crate) fn select(s: &Session, target: &Target) -> Result<(), OfficeError> {
    match target {
        Target::Slide { index } => {
            slide_at(s, *index)?;
            s.window
                .obj("View")?
                .call("GotoSlide", &[Arg::I32(idx(*index))])?;
        }
        Target::Shape { slide, shape } => {
            let slide_obj = slide_at(s, *slide)?;
            let shape_obj = shape_on(&slide_obj, shape)?;
            s.window
                .obj("View")?
                .call("GotoSlide", &[Arg::I32(idx(*slide))])?;
            shape_obj.call("Select", &[])?;
        }
        // The selection is already where the user is looking; there is nothing to reveal.
        Target::Selection => {}
        other => return Err(no_such_target(other)),
    }
    Ok(())
}

/// One-line description of a batch, shown on the step card and fed back to the model.
fn summarize(ops: &[EditOp], chars: u64) -> String {
    if ops.len() == 1 {
        return match &ops[0] {
            EditOp::WriteText { .. } => format!("wrote {chars} characters"),
            EditOp::AddSlide { layout, .. } => format!("added a “{layout}” slide"),
            EditOp::AddTextBox { slide, .. } => format!("added a text box to slide {slide}"),
            EditOp::AddShape { shape, slide, .. } => format!("drew a {shape} on slide {slide}"),
            EditOp::SetNotes { slide, .. } => format!("wrote the notes of slide {slide}"),
            EditOp::DeleteSlide { index } => format!("deleted slide {index}"),
            EditOp::MoveSlide {
                from,
                to: Position::Index(to),
            } => format!("moved slide {from} to position {to}"),
            EditOp::MoveSlide {
                from,
                to: Position::End,
            } => format!("moved slide {from} to the end"),
            EditOp::DuplicateSlide { index } => format!("duplicated slide {index}"),
            EditOp::FindReplace { find, .. } => format!("replaced “{find}”"),
            EditOp::ApplyStyle { style, .. } => format!("applied the style “{style}”"),
            EditOp::InsertTable { rows, .. } => format!("inserted a {}-row table", rows.len()),
            other => op_name(other).to_owned(),
        };
    }
    format!("{} changes, {chars} characters written", ops.len())
}

/// Operation name without its payload, for summaries.
fn op_name(op: &EditOp) -> &'static str {
    match op {
        EditOp::WriteText { .. } => "wrote text",
        EditOp::Delete { .. } => "deleted a shape",
        EditOp::FormatText { .. } => "formatted text",
        EditOp::FormatParagraph { .. } => "formatted paragraphs",
        EditOp::ApplyStyle { .. } => "applied a style",
        EditOp::ListFormat { .. } => "changed list formatting",
        EditOp::FindReplace { .. } => "replaced text",
        EditOp::InsertTable { .. } => "inserted a table",
        EditOp::InsertImage { .. } => "inserted an image",
        EditOp::HeaderFooter { .. } => "set the footer",
        EditOp::PageSetup { .. } => "changed the slide size",
        EditOp::Comment { .. } => "added a comment",
        EditOp::AddSlide { .. } => "added a slide",
        EditOp::AddTextBox { .. } => "added a text box",
        EditOp::AddShape { .. } => "drew a shape",
        EditOp::SetNotes { .. } => "wrote speaker notes",
        EditOp::DeleteSlide { .. } => "deleted a slide",
        EditOp::MoveSlide { .. } => "moved a slide",
        EditOp::DuplicateSlide { .. } => "duplicated a slide",
        EditOp::ApplyDesign { .. } => "applied a design",
        EditOp::AddAnimation { .. } => "added an animation",
        EditOp::ClearAnimations { .. } => "cleared animations",
        EditOp::SetTransition { .. } => "set the slide transition",
        EditOp::RunMacro { .. } => "ran a macro",
        EditOp::AddMacroModule { .. } => "added a VBA module",
        _ => "changed the presentation",
    }
}

#[cfg(test)]
mod tests {
    use super::anim::{entry_effect_id, trigger_id};
    use super::*;
    use oa_office::{AnimTrigger, TransitionEffect};

    #[test]
    fn layout_names_map_to_powerpoint_constants() {
        let code = |name: &str| layout_code(name).ok();
        assert_eq!(code("title"), Some(1), "ppLayoutTitle");
        assert_eq!(code("Title Slide"), Some(1));
        assert_eq!(code("text"), Some(2), "ppLayoutText");
        assert_eq!(code("title and content"), Some(2));
        assert_eq!(code("two content"), Some(3), "ppLayoutTwoColumnText");
        assert_eq!(
            code("  BLANK  "),
            Some(12),
            "ppLayoutBlank, trimmed and case-insensitive"
        );
        assert_eq!(code("title only"), Some(11), "ppLayoutTitleOnly");
        assert_eq!(
            code("title_only"),
            Some(11),
            "underscores are spaces (it used to fall back to text)"
        );
        assert_eq!(code("section header"), Some(33), "ppLayoutSectionHeader");
        assert_eq!(code("仅标题"), Some(11));
        assert_eq!(code("标题页"), Some(1), "the name the ppt-design skill uses");
        assert_eq!(code("章节"), Some(33));
        let e = layout_code("something nobody defined").unwrap_err().to_string();
        assert!(
            e.contains("something nobody defined") && e.contains("title_only"),
            "an unknown layout is refused with the list, not turned into the text layout: {e}"
        );
    }

    #[test]
    fn every_layout_the_ppt_design_skill_names_is_a_layout() {
        // The built-in skill steers the model's add_slide calls; an unknown name is refused, so
        // the skill must not name one (it said "标题页" while the driver did not know it).
        let skill = include_str!("../../../apps/octoagent/skills/ppt-design/SKILL.md");
        let table = skill
            .split("常用版式")
            .nth(1)
            .expect("the skill has a layout table");
        let mut names = Vec::new();
        for row in table.lines().skip_while(|l| !l.starts_with('|')) {
            if !row.starts_with('|') {
                break;
            }
            let Some(cell) = row.split('|').nth(2) else {
                continue;
            };
            if cell.trim() == "版式" || cell.trim_start().starts_with("---") {
                continue;
            }
            let head = cell.split(['（', '+']).next().unwrap_or_default();
            names.extend(head.split_whitespace().map(|n| n.trim_matches('`').to_owned()));
        }
        assert!(
            names.iter().any(|n| n == "标题页") && names.iter().any(|n| n == "title"),
            "{names:?}"
        );
        for name in &names {
            assert!(
                layout_code(name).is_ok(),
                "the ppt-design skill names “{name}”, which add_slide refuses"
            );
        }
    }

    #[test]
    fn shape_names_map_to_auto_shape_types() {
        assert_eq!(
            shape_kind("rectangle"),
            Some(ShapeKind::Auto(1)),
            "msoShapeRectangle"
        );
        assert_eq!(
            shape_kind("Rounded Rectangle"),
            Some(ShapeKind::Auto(5)),
            "msoShapeRoundedRectangle"
        );
        assert_eq!(shape_kind("rounded_rectangle"), Some(ShapeKind::Auto(5)));
        assert_eq!(shape_kind("oval"), Some(ShapeKind::Auto(9)), "msoShapeOval");
        assert_eq!(
            shape_kind("circle"),
            Some(ShapeKind::Auto(9)),
            "a circle is an oval to PowerPoint"
        );
        assert_eq!(
            shape_kind("arrow"),
            Some(ShapeKind::Auto(33)),
            "msoShapeRightArrow"
        );
        assert_eq!(shape_kind("right arrow"), Some(ShapeKind::Auto(33)));
        assert_eq!(
            shape_kind(" LINE "),
            Some(ShapeKind::Line),
            "a line is drawn by AddLine, not AddShape"
        );
        assert_eq!(
            shape_kind("dodecahedron"),
            None,
            "an unknown name must be refused, not guessed"
        );
        let e = known_shape("dodecahedron").unwrap_err().to_string();
        assert!(e.contains("flowchart_decision"), "the names are listed: {e}");
    }

    #[test]
    fn tri_states_are_minus_one_for_true() {
        // The whole point of `mso`: PowerPoint reads 1 as "mixed", not as "true".
        assert_eq!(mso(true), -1);
        assert_eq!(mso(false), 0);
    }

    #[test]
    fn alignments_map_to_paragraph_alignments() {
        let code = |name: &str| Alignment::parse(name).map(alignment_code);
        assert_eq!(code("center"), Ok(2), "ppAlignCenter");
        assert_eq!(code("Centre"), Ok(2), "the British spelling is the same request");
        assert_eq!(code("right"), Ok(3), "ppAlignRight");
        assert_eq!(code("justify"), Ok(4), "ppAlignJustify");
        assert_eq!(code("distribute"), Ok(5), "ppAlignDistribute");
        assert_eq!(code("left"), Ok(1));
        assert!(code("anything else").is_err(), "no silent fallback to left");
    }

    #[test]
    fn style_names_map_to_slide_master_text_styles() {
        assert_eq!(text_style_id("title"), Some(PP_TITLE_STYLE));
        assert_eq!(text_style_id("Heading 1"), Some(PP_TITLE_STYLE));
        assert_eq!(text_style_id("body"), Some(PP_BODY_STYLE));
        assert_eq!(text_style_id("default"), Some(PP_DEFAULT_STYLE));
        assert_eq!(
            text_style_id("Heading 7"),
            None,
            "PowerPoint has no outline styles beyond title and body"
        );
    }

    #[test]
    fn slide_sizes_cover_both_paper_and_screen_ratios() {
        assert_eq!(slide_size_code("16:9"), Some(15), "ppSlideSizeOnScreen16x9");
        assert_eq!(slide_size_code("Widescreen"), Some(15));
        assert_eq!(slide_size_code("4:3"), Some(1), "ppSlideSizeOnScreen");
        assert_eq!(slide_size_code("a4"), Some(3), "ppSlideSizeA4Paper");
        assert_eq!(slide_size_code("a3"), Some(9), "ppSlideSizeA3Paper");
        assert_eq!(slide_size_code("foolscap"), None);
        assert!(
            known_slide_size("foolscap")
                .unwrap_err()
                .to_string()
                .contains("16:9")
        );
    }

    #[test]
    fn newlines_become_powerpoint_paragraph_marks() {
        // A bare \n shows up as a stray glyph inside a text range.
        assert_eq!(ppt_text("a\r\nb\nc"), "a\rb\rc");
        assert_eq!(ppt_text("no breaks"), "no breaks");
    }

    #[test]
    fn targets_describe_themselves_for_the_step_card() {
        assert_eq!(describe(&Target::Slide { index: 3 }), "slide 3");
        assert_eq!(
            describe(&Target::Shape {
                slide: 2,
                shape: ShapeRef::Index(4)
            }),
            "shape 4 on slide 2"
        );
        assert_eq!(
            describe(&Target::Shape {
                slide: 1,
                shape: ShapeRef::Name("Title 1".into())
            }),
            "“Title 1” on slide 1"
        );
        assert_eq!(describe(&Target::Selection), "the selection");
        assert_eq!(describe(&Target::Document), "document", "no Rust debug output");
    }

    #[test]
    fn targets_powerpoint_lacks_are_refused_by_name_and_text_targets_wait() {
        let e = no_such_target(&Target::Paragraphs { from: 1, to: 2 }).to_string();
        assert!(e.contains("no paragraphs target"), "{e}");
        let text: Target = serde_json::from_value(serde_json::json!({
            "target": "text", "in": { "target": "slide", "index": 1 }, "word": 2
        }))
        .unwrap();
        assert!(no_such_target(&text).to_string().contains("later version"));
    }

    #[test]
    fn a_batch_summary_says_what_happened() {
        let write = EditOp::WriteText {
            target: Target::Slide { index: 1 },
            at: InsertAt::End,
            text: "x".into(),
            style: None,
            format: None,
        };
        assert_eq!(summarize(std::slice::from_ref(&write), 12), "wrote 12 characters");
        let add = EditOp::AddSlide {
            after: None,
            layout: "blank".into(),
            title: None,
            body: Vec::new(),
            notes: None,
        };
        assert_eq!(summarize(&[add], 0), "added a “blank” slide");
        let mv = EditOp::MoveSlide {
            from: 4,
            to: Position::Index(1),
        };
        assert_eq!(summarize(&[mv], 0), "moved slide 4 to position 1");
        let to_end = EditOp::MoveSlide {
            from: 2,
            to: Position::End,
        };
        assert_eq!(summarize(&[to_end], 0), "moved slide 2 to the end");
        let design: EditOp =
            serde_json::from_value(serde_json::json!({"op": "apply_design", "font": "Noto Sans"})).unwrap();
        assert_eq!(
            summarize(&[design], 0),
            "applied a design",
            "an op without its own phrasing falls back to its name"
        );
        assert_eq!(
            summarize(&[write.clone(), write], 5),
            "2 changes, 5 characters written"
        );
    }

    #[test]
    fn one_based_indices_never_reach_com_as_zero() {
        let _ = ShapeRef::Index(1);
        // PowerPoint collections are 1-based; a 0 would be an error rather than "the first one".
        assert_eq!(idx(0), 1);
        assert_eq!(idx(1), 1);
        assert_eq!(idx(7), 7);
        assert_eq!(
            idx(u32::MAX),
            1,
            "an index COM cannot express falls back to the first item"
        );
    }

    #[test]
    fn animation_effects_map_to_mso_anim_effect_ids() {
        // ids verified against the Microsoft MsoAnimEffect enumeration table
        let id = |name: &str| AnimEffect::parse(name).map(effect_id);
        assert_eq!(id("appear"), Ok(1));
        assert_eq!(id("fly_in"), Ok(2));
        assert_eq!(id("fade"), Ok(10));
        assert_eq!(id("split"), Ok(16));
        assert_eq!(id("wheel"), Ok(21));
        assert_eq!(id("wipe"), Ok(22));
        assert_eq!(id("zoom"), Ok(23));
        assert_eq!(id("bounce"), Ok(26));
        assert_eq!(id("float_in"), Ok(30));
        assert_eq!(id("grow_turn"), Ok(31));
        assert_eq!(
            id("  Fade  "),
            Ok(10),
            "case and surrounding spaces are tolerated"
        );
        let e = id("teleport").unwrap_err();
        assert!(e.contains("teleport"), "{e}");
        for want in AnimEffect::ALL {
            assert!(e.contains(want.as_str()), "{e} should list {want}");
        }
    }

    #[test]
    fn animation_triggers_map_and_default_to_on_click() {
        assert_eq!(trigger_id(None), 1);
        assert_eq!(trigger_id(Some(AnimTrigger::OnClick)), 1);
        assert_eq!(trigger_id(Some(AnimTrigger::WithPrevious)), 2);
        assert_eq!(trigger_id(Some(AnimTrigger::AfterPrevious)), 3);
        let e = AnimTrigger::parse("whenever").unwrap_err();
        assert!(
            e.contains("on_click") && e.contains("with_previous") && e.contains("after_previous"),
            "{e}"
        );
    }

    #[test]
    fn transitions_map_to_pp_entry_effect_ids() {
        // ids verified against the Microsoft PpEntryEffect enumeration table
        let id = |name: &str| TransitionEffect::parse(name).map(entry_effect_id);
        assert_eq!(id("none"), Ok(0));
        assert_eq!(id("cut"), Ok(257));
        assert_eq!(id("fade"), Ok(1793));
        assert_eq!(id("fade_smoothly"), Ok(3849));
        assert_eq!(id("push"), Ok(3853));
        assert_eq!(id("wipe"), Ok(2817));
        assert_eq!(id("split"), Ok(3585));
        assert_eq!(id("reveal"), Ok(3894));
        assert_eq!(id("cover"), Ok(1281));
        assert_eq!(id("morph"), Ok(3954));
        let e = id("wobble").unwrap_err();
        assert!(e.contains("wobble"), "{e}");
        for want in TransitionEffect::ALL {
            assert!(e.contains(want.as_str()), "{e} should list {want}");
        }
    }

    #[test]
    fn effect_and_trigger_names_round_trip_through_ids() {
        // what the reader shows must be what the writer accepted
        for effect in AnimEffect::ALL {
            let id = effect_id(*effect);
            assert_eq!(
                effect_name(i64::from(id)),
                Some(effect.as_str()),
                "{effect} <-> {id}"
            );
        }
        assert_eq!(
            effect_name(999),
            None,
            "an id outside the supported set reads back as no name"
        );
        assert_eq!(trigger_name(1), "on_click");
        assert_eq!(trigger_name(2), "with_previous");
        assert_eq!(trigger_name(3), "after_previous");
    }

    #[test]
    fn animation_ops_round_trip_through_serde() {
        let add: EditOp = serde_json::from_value(serde_json::json!({
            "op": "add_animation", "slide": 2, "shape": "标题 1", "effect": "fly_in",
            "trigger": "after_previous", "delay_s": 0.5, "duration_s": 1.5
        }))
        .unwrap();
        let json = serde_json::to_string(&add).unwrap();
        assert!(json.contains("\"op\":\"add_animation\""), "{json}");
        assert!(json.contains("\"effect\":\"fly_in\""), "{json}");
        assert_eq!(serde_json::from_str::<EditOp>(&json).unwrap(), add);

        let clear: EditOp =
            serde_json::from_value(serde_json::json!({"op": "clear_animations", "slide": 3, "shape": 1}))
                .unwrap();
        let json = serde_json::to_string(&clear).unwrap();
        assert!(json.contains("\"op\":\"clear_animations\""), "{json}");
        assert_eq!(serde_json::from_str::<EditOp>(&json).unwrap(), clear);

        let transition: EditOp = serde_json::from_value(serde_json::json!({
            "op": "set_transition", "slide": 1, "effect": "fade", "advance_after_s": 5.0
        }))
        .unwrap();
        let json = serde_json::to_string(&transition).unwrap();
        assert!(json.contains("\"op\":\"set_transition\""), "{json}");
        assert_eq!(serde_json::from_str::<EditOp>(&json).unwrap(), transition);
    }

    #[test]
    fn animation_serde_rejects_missing_fields() {
        assert!(serde_json::from_str::<EditOp>("{\"op\":\"add_animation\",\"slide\":1}").is_err());
        assert!(serde_json::from_str::<EditOp>("{\"op\":\"clear_animations\"}").is_err());
        assert!(serde_json::from_str::<EditOp>("{\"op\":\"set_transition\",\"slide\":1}").is_err());
    }

    #[test]
    fn clear_animations_may_omit_the_shape() {
        let clear: EditOp = serde_json::from_str("{\"op\":\"clear_animations\",\"slide\":2}").unwrap();
        assert_eq!(
            clear,
            EditOp::ClearAnimations {
                slide: 2,
                shape: None,
                index: None
            }
        );
    }

    /// The `{"op":…}` objects a text spells out (a skill), each as written.
    fn op_objects(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = text;
        while let Some(at) = rest.find("{\"op\":") {
            let tail = &rest[at..];
            let (mut depth, mut in_str, mut escaped, mut end) = (0i32, false, false, None);
            for (i, c) in tail.char_indices() {
                if in_str {
                    match (escaped, c) {
                        (true, _) => escaped = false,
                        (false, '\\') => escaped = true,
                        (false, '"') => in_str = false,
                        _ => {}
                    }
                    continue;
                }
                match c {
                    '"' => in_str = true,
                    '{' | '[' => depth += 1,
                    '}' | ']' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(i + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(end) = end else { break };
            out.push(tail[..end].to_owned());
            rest = &tail[end..];
        }
        out
    }

    #[test]
    fn every_call_the_ppt_animation_skill_spells_out_is_one_powerpoint_carries_out() {
        // The built-in skill steers the model's calls: each one parses, passes the checks made
        // before any change, and is a PowerPoint operation.
        let skill = include_str!("../../../apps/octoagent/skills/ppt-animation/SKILL.md");
        // `document.capabilities {"op":"…"}` is a call of another tool: an object with the tag alone.
        let calls: Vec<String> = op_objects(skill)
            .into_iter()
            .filter(|c| {
                serde_json::from_str::<serde_json::Value>(c)
                    .is_ok_and(|v| v.as_object().is_some_and(|o| o.len() > 1))
            })
            .collect();
        assert!(calls.len() >= 25, "{} calls found", calls.len());
        let mut tags = Vec::new();
        for call in &calls {
            let op: EditOp = serde_json::from_str(call).unwrap_or_else(|e| panic!("{call}: {e}"));
            assert_eq!(op.validate(), Ok(()), "{call}");
            assert_eq!(ppt_batch::unsupported(&op), None, "{call}");
            assert!(
                format_caps::preflight(std::slice::from_ref(&op), &POWERPOINT).is_ok(),
                "{call}"
            );
            if let EditOp::AddShape { shape, .. }
            | EditOp::FormatShape {
                shape_type: Some(shape),
                ..
            } = &op
            {
                assert!(draw::autoshape(shape).is_some(), "{call}");
            }
            tags.push(op.tag());
        }
        for tag in [
            "add_shape",
            "format_shape",
            "add_freeform",
            "add_connector",
            "draw_diagram",
            "arrange_shapes",
            "add_chart",
            "add_smart_art",
            "set_background",
            "apply_design",
            "add_animation",
            "move_animation",
            "clear_animations",
            "morph_to",
            "set_transition",
        ] {
            assert!(tags.contains(&tag), "the skill shows no {tag} call");
        }
    }
}
