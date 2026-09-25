//! `PptAdapter`: the PowerPoint object model (§8.3).
//!
//! Documented members only, as Microsoft's PowerPoint VBA reference defines them:
//! `Application.Presentations.Add`, `DocumentWindow.Presentation`, `Slide.Shapes`,
//! `Shape.TextFrame.TextRange.Text`.
//!
//! Two PowerPoint specifics: `Presentations.Add` needs the application to be visible (the caller
//! sets that), and the tri-state properties (`Saved`, `ReadOnly`, `HasTextFrame`) are `msoTriState`
//! integers — `msoTrue` is **-1**, not 1 — so they are read as integers and compared to zero.

use oa_core::DocKind;
use oa_office::{DocInfo, EditOp, EditReport, OfficeError, ReadQuery, ReadResult, SaveTarget, Target, UndoToken};

use crate::dispatch::{Arg, Dispatch};
use crate::session::{Adapter, ApplyCtx, Session};

pub(crate) struct PptAdapter;
pub(crate) static PPT: PptAdapter = PptAdapter;

fn todo_op(what: &str) -> OfficeError {
    OfficeError::Unsupported(format!("ppt.{what} not implemented yet"))
}

/// Slides rendered as text in one `Summary`.
const SUMMARY_SLIDES: i64 = 60;

/// Read an `msoTriState` property as a boolean (`msoTrue` is -1, `msoFalse` is 0).
pub(crate) fn tri_state(d: &Dispatch, name: &str) -> bool {
    d.int(name).unwrap_or(0) != 0
}

impl Adapter for PptAdapter {
    fn open(&self, window: &Dispatch) -> Result<(Dispatch, Dispatch), OfficeError> {
        // `DocumentWindow.Presentation` is the documented way from a window to its presentation.
        let presentation = window.obj("Presentation")?;
        let application = presentation.obj("Application")?;
        Ok((application, presentation))
    }

    /// `Presentations.Add([WithWindow])`.
    ///
    /// Foreground uses PowerPoint's default (a visible `DocumentWindow`). Background passes
    /// `WithWindow := msoFalse` (0): the deck exists with no window at all, which is the only
    /// way to keep a single-instance program like PowerPoint out of the user's face. With no
    /// window there is no `DocumentWindow` to return, so the presentation itself stands in as
    /// the session's window placeholder — `crate::ppt::window_hwnd` reports `None` for it and
    /// `select` refuses, since there is nothing to reveal.
    fn create(&self, application: &Dispatch, template: Option<&str>, visible: bool) -> Result<(Dispatch, Dispatch), OfficeError> {
        let presentations = application.obj("Presentations")?;
        let mut args: Vec<Arg<'_>> = Vec::new();
        if let Some(without) = crate::background::ppt_with_window_arg(visible) {
            args.push(Arg::I32(without));
        }
        let presentation = presentations.call("Add", &args)?.object("Add")?;
        // A template is applied after the fact: `Presentations.Add` takes no template argument.
        if let Some(path) = template {
            let _ = presentation.call("ApplyTemplate", &[Arg::Str(path)]);
        }
        // A new presentation has no slides, and a deck with no slides is awkward to write into.
        // `ppLayoutText` (2) is the title-and-content layout every template defines.
        let _ = presentation.obj("Slides").and_then(|s| s.call("Add", &[Arg::I32(1), Arg::I32(2)]).map(|_| ()));
        if !visible {
            // Windowless: the presentation is its own placeholder window (see the doc comment).
            return Ok((presentation.clone(), presentation));
        }
        let window = presentation.obj("Windows")?.call("Item", &[Arg::I32(1)])?.object("Item")?;
        Ok((presentation, window))
    }

    fn info(&self, s: &Session) -> Result<DocInfo, OfficeError> {
        let show = &s.document;
        let path = show.string("Path").unwrap_or_default();
        Ok(DocInfo {
            app: s.app,
            kind: DocKind::PowerPoint,
            app_version: s.application.string("Version").unwrap_or_default(),
            name: show.string("Name").unwrap_or_default(),
            path: (!path.is_empty()).then(|| path.clone()),
            saved: tri_state(show, "Saved"),
            read_only: tri_state(show, "ReadOnly"),
            protected_view: false,
            units: u32::try_from(show.obj("Slides").and_then(|s| s.int("Count")).unwrap_or(0)).unwrap_or(0),
            size_hint: u64::try_from(shape_count(show).unwrap_or(0)).unwrap_or(0),
        })
    }

    fn read(&self, s: &Session, q: &ReadQuery) -> Result<ReadResult, OfficeError> {
        match q {
            ReadQuery::Summary => summary(s),
            ReadQuery::Slide { index } => slide(s, *index),
            _ => Err(todo_op("read of this query")),
        }
    }

    fn apply(&self, s: &Session, ops: &[EditOp], ctx: &ApplyCtx<'_>) -> Result<EditReport, OfficeError> {
        crate::ppt_edit::apply(s, ops, ctx)
    }
    fn undo(&self, s: &Session, token: &UndoToken, _snapshot: Option<&[u8]>) -> Result<(), OfficeError> {
        crate::ppt_edit::undo(s, token)
    }
    fn select(&self, s: &Session, target: &Target) -> Result<(), OfficeError> {
        // A background deck was created with `WithWindow := msoFalse`, so its session "window" is
        // the presentation itself and there is nothing to reveal on screen.
        if s.window.obj("View").is_err() {
            return Err(OfficeError::Unsupported("this presentation has no window to reveal".into()));
        }
        crate::ppt_edit::select(s, target)
    }
    fn save(&self, s: &Session, target: &SaveTarget) -> Result<(), OfficeError> {
        crate::save::powerpoint(s, target)
    }
    fn close(&self, s: &Session, save: bool) -> Result<(), OfficeError> {
        // `Presentation.Close` has no save flag: save first when the caller asked to keep edits.
        if save {
            s.document.call("Save", &[])?;
        }
        s.document.call("Close", &[]).map(|_| ())
    }
}

/// Total shapes across every slide.
fn shape_count(show: &Dispatch) -> Option<i64> {
    let slides = show.obj("Slides").ok()?;
    let count = slides.int("Count").ok()?;
    let mut total = 0;
    for i in 1..=count {
        let Ok(slide) = slides.call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))]).ok()?.object("Item") else {
            continue;
        };
        total += slide.obj("Shapes").and_then(|s| s.int("Count")).unwrap_or(0);
    }
    Some(total)
}

/// Text of one shape, or `None` when the shape holds no text.
fn shape_text(shape: &Dispatch) -> Option<String> {
    // Asking a picture for its TextFrame raises; `HasTextFrame` is the documented guard.
    if !tri_state(shape, "HasTextFrame") {
        return None;
    }
    let frame = shape.obj("TextFrame").ok()?;
    if !tri_state(&frame, "HasText") {
        return None;
    }
    let text = frame.obj("TextRange").ok()?.string("Text").ok()?;
    // PowerPoint uses \r for line breaks inside a text range.
    let text = text.replace('\r', "\n");
    (!text.trim().is_empty()).then_some(text)
}

/// Every slide's text, in order.
fn summary(s: &Session) -> Result<ReadResult, OfficeError> {
    let show = &s.document;
    let slides = show.obj("Slides")?;
    let count = slides.int("Count")?;
    let mut list = Vec::new();
    let mut text = String::new();
    let truncated = count > SUMMARY_SLIDES;
    for i in 1..=count.min(SUMMARY_SLIDES) {
        let Ok(slide) = slides.call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?.object("Item") else {
            continue;
        };
        let texts = slide_texts(&slide);
        text.push_str(&format!("# {i}\n"));
        for t in &texts {
            text.push_str(t);
            text.push('\n');
        }
        list.push(serde_json::json!({ "index": i, "texts": texts }));
    }
    Ok(ReadResult {
        data: serde_json::json!({
            "name": show.string("Name").unwrap_or_default(),
            "slides": list,
            "text": text,
        }),
        truncated,
    })
}

/// Shape texts of one slide.
fn slide_texts(slide: &Dispatch) -> Vec<String> {
    let Ok(shapes) = slide.obj("Shapes") else { return Vec::new() };
    let Ok(count) = shapes.int("Count") else { return Vec::new() };
    let mut out = Vec::new();
    for i in 1..=count {
        let Ok(Ok(shape)) = shapes.call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))]).map(|o| o.object("Item")) else {
            continue;
        };
        if let Some(text) = shape_text(&shape) {
            out.push(text);
        }
    }
    out
}

/// One slide by its 1-based index.
fn slide(s: &Session, index: u32) -> Result<ReadResult, OfficeError> {
    let slides = s.document.obj("Slides")?;
    let slide = slides.call("Item", &[Arg::I32(i32::try_from(index.max(1)).unwrap_or(1))])?.object("Item")?;
    let texts = slide_texts(&slide);
    let animations = slide_animations(&slide);
    let notes = slide
        .obj("NotesPage")
        .ok()
        .map(|page| slide_texts(&page).join("\n"))
        .unwrap_or_default();
    Ok(ReadResult {
        data: serde_json::json!({ "index": index, "texts": texts, "animations": animations, "notes": notes }),
        truncated: false,
    })
}

/// Every animation of a slide, in sequence order: `{ shape, effect, trigger }`.
///
/// A deck without a timeline (or an older PowerPoint that refuses the call) simply has no
/// animations as far as the agent is concerned; failing the whole read would be worse.
fn slide_animations(slide: &Dispatch) -> Vec<serde_json::Value> {
    let Ok(sequence) = slide.obj("TimeLine").and_then(|t| t.obj("MainSequence")) else {
        return Vec::new();
    };
    let Ok(count) = sequence.int("Count") else { return Vec::new() };
    let mut out = Vec::new();
    for i in 1..=count {
        let Ok(effect) = sequence.call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))]).and_then(|o| o.object("Item")) else {
            continue;
        };
        // `Effect.Type` is the MsoAnimEffect id; effect_name maps it back to the agent's vocabulary.
        let effect_id = effect.int("Type").unwrap_or(-1);
        let trigger = effect.int("TriggerType").unwrap_or(1);
        let shape = effect.obj("Shape").and_then(|sh| sh.string("Name")).unwrap_or_default();
        out.push(serde_json::json!({
            "shape": shape,
            "effect": crate::ppt_edit::effect_name(effect_id),
            "effect_id": effect_id,
            "trigger": crate::ppt_edit::trigger_name(trigger),
        }));
    }
    out
}
