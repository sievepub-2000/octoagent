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
use oa_office::{
    DocInfo, EditOp, EditReport, OfficeError, ReadQuery, ReadResult, SaveTarget, Target, UndoToken,
};

use crate::dispatch::{Arg, Dispatch};
use crate::session::{Adapter, ApplyCtx, Session};

pub(crate) struct PptAdapter;
pub(crate) static PPT: PptAdapter = PptAdapter;

fn todo_op(what: &str) -> OfficeError {
    OfficeError::Unsupported(format!("ppt.{what} not implemented yet"))
}

/// Slides rendered as text in one `Summary`.
const SUMMARY_SLIDES: i64 = 60;

/// Default hit budget of a `Find` query when the caller passes 0 ("no preference").
const FIND_HITS_DEFAULT: u32 = 20;
/// Hard ceiling of a `Find` query: a deck-wide search must not flood the answer.
const FIND_HITS_MAX: usize = 200;
/// Characters of context kept on each side of a `Find` hit.
const FIND_EXCERPT_RADIUS: usize = 30;
/// `NotesPage.Shapes.Placeholders.Item(2)` is the notes body placeholder.
const NOTES_BODY_PLACEHOLDER: i32 = 2;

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
    fn create(
        &self,
        application: &Dispatch,
        template: Option<&str>,
        visible: bool,
    ) -> Result<(Dispatch, Dispatch), OfficeError> {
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
        let _ = presentation
            .obj("Slides")
            .and_then(|s| s.call("Add", &[Arg::I32(1), Arg::I32(2)]).map(|_| ()));
        if !visible {
            // Windowless: the presentation is its own placeholder window (see the doc comment).
            return Ok((presentation.clone(), presentation));
        }
        let window = presentation
            .obj("Windows")?
            .call("Item", &[Arg::I32(1)])?
            .object("Item")?;
        Ok((presentation, window))
    }

    /// `Presentations.Open(FileName, ReadOnly, Untitled, WithWindow)`: .pptx, .pptm, .ppt, .potx,
    /// .ppsx and OpenDocument .odp (S3). A deck PowerPoint already has open is used as it is.
    /// Background opens it without a window, like `create`.
    fn open_file(
        &self,
        application: &Dispatch,
        path: &str,
        read_only: bool,
        visible: bool,
    ) -> Result<(Dispatch, Dispatch), OfficeError> {
        let presentations = application.obj("Presentations")?;
        let mut found = None;
        for i in 1..=presentations.int("Count").unwrap_or(0) {
            if let Ok(p) = presentations
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                .and_then(|o| o.object("Item"))
                && p.string("FullName")
                    .is_ok_and(|full| full.eq_ignore_ascii_case(path))
            {
                found = Some(p);
                break;
            }
        }
        let presentation = match found {
            Some(p) => p,
            None => presentations
                .call(
                    "Open",
                    &[
                        Arg::Str(path),
                        Arg::I32(if read_only { -1 } else { 0 }),
                        Arg::I32(0),
                        Arg::I32(if visible { -1 } else { 0 }),
                    ],
                )
                .map_err(|e| e.with_note(&format!("opening {path}")))?
                .object("Open")?,
        };
        match presentation
            .obj("Windows")
            .and_then(|w| w.call("Item", &[Arg::I32(1)]))
            .and_then(|o| o.object("Item"))
        {
            Ok(window) if visible => Ok((presentation, window)),
            // Windowless: the presentation is its own placeholder window (see `create`).
            _ => Ok((presentation.clone(), presentation)),
        }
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
            ReadQuery::Selection => selection(s),
            ReadQuery::Find {
                text,
                match_case,
                max_hits,
            } => find(s, text, *match_case, *max_hits),
            ReadQuery::Format { target } => {
                let (data, truncated) = crate::ppt_edit::text::read_format(s, target)?;
                Ok(ReadResult { data, truncated })
            }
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
            return Err(OfficeError::Unsupported(
                "this presentation has no window to reveal".into(),
            ));
        }
        crate::ppt_edit::select(s, target)
    }
    fn save(&self, s: &Session, target: &SaveTarget) -> Result<oa_office::SaveReport, OfficeError> {
        crate::save::powerpoint(s, target).map(|()| oa_office::SaveReport::default())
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
        let Ok(slide) = slides
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
            .ok()?
            .object("Item")
        else {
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
        let Ok(slide) = slides
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")
        else {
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
    let Ok(shapes) = slide.obj("Shapes") else {
        return Vec::new();
    };
    let Ok(count) = shapes.int("Count") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 1..=count {
        let Ok(Ok(shape)) = shapes
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
            .map(|o| o.object("Item"))
        else {
            continue;
        };
        if let Some(text) = shape_text(&shape) {
            out.push(text);
        }
    }
    out
}

/// `ReadQuery::Selection`: what the user has selected in the active window.
///
/// A background deck was created with `WithWindow := msoFalse` and has no window at all, so a
/// missing `ActiveWindow` is not an error — it is simply "nothing is selected" (`kind: none`).
fn selection(s: &Session) -> Result<ReadResult, OfficeError> {
    // The selection of the agent's own window, never `Application.Selection`: that is the selection of whichever window is active, and the user may be working in another document meanwhile. A background deck has no window: nothing is selected.
    let window = &s.window;
    if window.obj("View").is_err() {
        tracing::debug!("ppt: no document window (a background presentation has no window)");
        return Ok(ReadResult {
            data: serde_json::json!({ "kind": "none" }),
            truncated: false,
        });
    }
    let Ok(sel) = window.obj("Selection") else {
        tracing::debug!("ppt: no Selection on the active window");
        return Ok(ReadResult {
            data: serde_json::json!({ "kind": "none" }),
            truncated: false,
        });
    };
    let kind = selection_kind(sel.int("Type").unwrap_or(0));
    let mut data = serde_json::json!({ "kind": kind });
    // `View.Slide.SlideIndex` is the slide currently shown; omitted when the view refuses.
    if let Ok(index) = window
        .obj("View")
        .and_then(|v| v.obj("Slide"))
        .and_then(|sl| sl.int("SlideIndex"))
    {
        data["slide"] = serde_json::json!(index);
    }
    match kind {
        "text" => {
            let raw = sel
                .obj("TextRange")
                .and_then(|r| r.string("Text"))
                .unwrap_or_default()
                .replace('\r', "\n");
            data["text"] = serde_json::json!(raw);
        }
        "shapes" => {
            data["shapes"] = serde_json::json!(selected_shape_names(&sel));
        }
        _ => {}
    }
    Ok(ReadResult {
        data,
        truncated: false,
    })
}

/// Map `PpSelectionType` to the agent's vocabulary: 0 none, 1 slides, 2 shapes, 3 text.
/// An unknown id (a future enum member) becomes `"other"` rather than a wrong guess.
fn selection_kind(pp_type: i64) -> &'static str {
    match pp_type {
        0 => "none",
        1 => "slides",
        2 => "shapes",
        3 => "text",
        _ => "other",
    }
}

/// Names of every shape inside `Selection.ShapeRange`.
fn selected_shape_names(sel: &Dispatch) -> Vec<String> {
    let Ok(range) = sel.obj("ShapeRange") else {
        return Vec::new();
    };
    let Ok(count) = range.int("Count") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 1..=count {
        let Ok(Ok(shape)) = range
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
            .map(|o| o.object("Item"))
        else {
            continue;
        };
        out.push(shape.string("Name").unwrap_or_default());
    }
    out
}

/// Normalise `max_hits`: 0 → the default, clamped at the ceiling.
fn find_cap(max_hits: u32) -> usize {
    let want = if max_hits == 0 {
        FIND_HITS_DEFAULT
    } else {
        max_hits
    };
    usize::try_from(want).unwrap_or(usize::MAX).min(FIND_HITS_MAX)
}

/// Every start of `needle` inside `haystack`, as a count of *characters* before the match (so the
/// excerpt is cut on a character boundary and CJK text is never split).
fn char_matches(haystack: &str, needle: &str) -> Vec<usize> {
    let mut out = Vec::new();
    if needle.is_empty() {
        return out;
    }
    let mut from = 0usize;
    while let Some(byte) = haystack[from..].find(needle) {
        let at = from + byte;
        out.push(haystack[..at].chars().count());
        from = at + needle.len().max(1);
    }
    out
}

/// A window of `radius` characters on each side of position `at_char` (character index, not byte).
fn excerpt(text: &str, at_char: usize, radius: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = at_char.saturating_sub(radius);
    let end = at_char.saturating_add(radius).min(chars.len());
    chars[start..end].iter().collect()
}

/// `ReadQuery::Find`: every shape (and every notes body) whose text contains `text`, searched in
/// Rust — the deck is already read shape by shape elsewhere, and a Rust-side search keeps the
/// case folding and the character-based excerpts identical for slides and notes alike.
fn find(s: &Session, text: &str, match_case: bool, max_hits: u32) -> Result<ReadResult, OfficeError> {
    if text.is_empty() {
        return Err(OfficeError::InvalidArgument(
            "find: text must not be empty".into(),
        ));
    }
    let cap = find_cap(max_hits);
    let needle = if match_case {
        text.to_owned()
    } else {
        text.to_lowercase()
    };
    let slides = s.document.obj("Slides")?;
    let count = slides.int("Count")?;
    let mut hits: Vec<serde_json::Value> = Vec::new();
    let mut truncated = false;
    for i in 1..=count {
        if hits.len() >= cap {
            truncated = true;
            break;
        }
        let Ok(slide) = slides
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
            .object("Item")
        else {
            continue;
        };
        let Ok(shapes) = slide.obj("Shapes") else { continue };
        let shape_count = shapes.int("Count").unwrap_or(0);
        for j in 1..=shape_count {
            if hits.len() >= cap {
                truncated = true;
                break;
            }
            let Ok(Ok(shape)) = shapes
                .call("Item", &[Arg::I32(i32::try_from(j).unwrap_or(1))])
                .map(|o| o.object("Item"))
            else {
                continue;
            };
            let Some(body) = shape_text(&shape) else { continue };
            let name = shape.string("Name").unwrap_or_default();
            // Belt and braces: the haystack is folded, but a needle that survives folding twice
            // (e.g. Turkish dotted I) is still reported only when it truly matches.
            let haystack = if match_case {
                body.clone()
            } else {
                body.to_lowercase()
            };
            for at in char_matches(&haystack, &needle) {
                hits.push(serde_json::json!({
                    "slide": i,
                    "shape": name,
                    "excerpt": excerpt(&body, at, FIND_EXCERPT_RADIUS),
                }));
                if hits.len() >= cap {
                    truncated = true;
                    break;
                }
            }
        }
        // The notes body (`Placeholders.Item(2)`) is the second place speakers write text; a
        // deck whose notes page refuses the call simply contributes no hits.
        let Ok(notes) = slide
            .obj("NotesPage")
            .and_then(|p| p.obj("Shapes"))
            .and_then(|sh| sh.call("Item", &[Arg::I32(NOTES_BODY_PLACEHOLDER)]))
            .and_then(|o| o.object("Item"))
        else {
            continue;
        };
        let Some(body) = shape_text(&notes) else { continue };
        let haystack = if match_case {
            body.clone()
        } else {
            body.to_lowercase()
        };
        for at in char_matches(&haystack, &needle) {
            hits.push(serde_json::json!({
                "slide": i,
                "shape": "notes",
                "excerpt": excerpt(&body, at, FIND_EXCERPT_RADIUS),
            }));
            if hits.len() >= cap {
                truncated = true;
                break;
            }
        }
    }
    Ok(ReadResult {
        data: serde_json::json!({ "text": text, "hits": hits }),
        truncated,
    })
}

/// One slide by its 1-based index.
fn slide(s: &Session, index: u32) -> Result<ReadResult, OfficeError> {
    let slides = s.document.obj("Slides")?;
    let count = slides.int("Count").unwrap_or(0);
    // Refused, not clamped: slide 0 used to read slide 1, and a number past the end got
    // PowerPoint's bare "invalid request".
    if index < 1 || i64::from(index) > count {
        return Err(OfficeError::InvalidArgument(format!(
            "there is no slide {index}; this presentation has {count} slides (1-{count})"
        )));
    }
    let slide = slides
        .call("Item", &[Arg::I32(i32::try_from(index).unwrap_or(1))])?
        .object("Item")?;
    let texts = slide_texts(&slide);
    let shapes = slide_shapes(&slide);
    let animations = slide_animations(&slide);
    let notes = slide
        .obj("NotesPage")
        .ok()
        .map(|page| slide_texts(&page).join("\n"))
        .unwrap_or_default();
    let transition = slide.obj("SlideShowTransition").ok().map(|t| {
        serde_json::json!({
            "effect_id": t.int("EntryEffect").unwrap_or(0),
            "duration_s": t.val("Duration").ok().and_then(|v| v.as_f64()),
        })
    });
    Ok(ReadResult {
        data: serde_json::json!({
            "index": index, "texts": texts, "shapes": shapes, "animations": animations,
            "transition": transition, "notes": notes
        }),
        truncated: false,
    })
}

/// `MsoShapeType` as a word the agent can read.
fn shape_type_name(code: i64) -> &'static str {
    match code {
        1 => "autoshape",
        2 => "callout",
        3 => "chart",
        5 => "freeform",
        6 => "group",
        9 => "line",
        11 | 13 => "picture",
        14 => "placeholder",
        15 => "word_art",
        16 => "media",
        17 => "text_box",
        19 => "table",
        24 => "smart_art",
        28 | 29 => "graphic",
        _ => "other",
    }
}

/// Every shape of a slide, in z-order: its position (what shape numbers mean), id, name, kind,
/// geometry in points, rotation and text — what format_shape, add_connector and morph_to refer to.
fn slide_shapes(slide: &Dispatch) -> Vec<serde_json::Value> {
    let Ok(shapes) = slide.obj("Shapes") else {
        return Vec::new();
    };
    let count = shapes.int("Count").unwrap_or(0);
    let num = |sh: &Dispatch, p: &str| {
        sh.val(p)
            .ok()
            .and_then(|v| v.as_f64())
            .map(|x| (x * 10.0).round() / 10.0)
    };
    (1..=count)
        .filter_map(|i| {
            let sh = shapes
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
                .and_then(|o| o.object("Item"))
                .ok()?;
            let text = tri_state(&sh, "HasTextFrame")
                .then(|| {
                    sh.obj("TextFrame")
                        .and_then(|t| t.obj("TextRange"))
                        .and_then(|r| r.string("Text"))
                        .ok()
                })
                .flatten()
                .map(|t| t.chars().take(200).collect::<String>().replace('\r', "\n"));
            let mut row = serde_json::json!({
                "shape": i,
                "id": sh.int("Id").unwrap_or(0),
                "name": sh.string("Name").unwrap_or_default(),
                "type": shape_type_name(sh.int("Type").unwrap_or(0)),
                "left_pt": num(&sh, "Left"),
                "top_pt": num(&sh, "Top"),
                "width_pt": num(&sh, "Width"),
                "height_pt": num(&sh, "Height"),
            });
            if let Some(r) = num(&sh, "Rotation").filter(|r| *r != 0.0) {
                row["rotation_deg"] = r.into();
            }
            if let Some(t) = text.filter(|t| !t.is_empty()) {
                row["text"] = t.into();
            }
            if !tri_state(&sh, "Visible") {
                row["visible"] = false.into();
            }
            Some(row)
        })
        .collect()
}

/// Every animation of a slide, in sequence order: `{ shape, effect, trigger }`.
///
/// A deck without a timeline (or an older PowerPoint that refuses the call) simply has no
/// animations as far as the agent is concerned; failing the whole read would be worse.
fn slide_animations(slide: &Dispatch) -> Vec<serde_json::Value> {
    let Ok(sequence) = slide.obj("TimeLine").and_then(|t| t.obj("MainSequence")) else {
        return Vec::new();
    };
    let Ok(count) = sequence.int("Count") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 1..=count {
        let Ok(effect) = sequence
            .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])
            .and_then(|o| o.object("Item"))
        else {
            continue;
        };
        // `Effect.EffectType` is the MsoAnimEffect id; effect_name maps it back to the agent's
        // vocabulary. (`Effect.Type` does not exist: it read every effect as unknown until S3.)
        let effect_id = effect.int("EffectType").unwrap_or(-1);
        let trigger = effect.int("TriggerType").unwrap_or(1);
        let shape = effect
            .obj("Shape")
            .and_then(|sh| sh.string("Name"))
            .unwrap_or_default();
        out.push(serde_json::json!({
            "index": i,
            "shape": shape,
            "effect": crate::ppt_edit::effect_name(effect_id),
            "effect_id": effect_id,
            "trigger": crate::ppt_edit::trigger_name(trigger),
            "exit": effect.int("Exit").map(|x| x != 0).unwrap_or(false),
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_kind_maps_the_four_documented_types() {
        assert_eq!(selection_kind(0), "none");
        assert_eq!(selection_kind(1), "slides");
        assert_eq!(selection_kind(2), "shapes");
        assert_eq!(selection_kind(3), "text");
    }

    #[test]
    fn selection_kind_reports_unknown_types_as_other() {
        assert_eq!(
            selection_kind(4),
            "other",
            "a future enum member must not masquerade"
        );
        assert_eq!(selection_kind(-1), "other");
        assert_eq!(selection_kind(i64::MAX), "other");
    }

    #[test]
    fn excerpt_cuts_on_characters_not_bytes() {
        let text = "修订记录非常重要，其中第一条说明了背景与结论。";
        // Needle sits at character 10; a radius of 4 reaches 4 chars on each side of the hit.
        let got = excerpt(text, 10, 4);
        let chars: Vec<char> = text.chars().collect();
        assert_eq!(got.chars().count(), 8, "4 before + 4 after the hit position");
        assert_eq!(
            got.chars().next(),
            Some(chars[6]),
            "starts radius chars before the hit"
        );
        assert!(text.contains(&got), "an excerpt is always a contiguous slice");
    }

    #[test]
    fn excerpt_clamps_at_the_edges() {
        let text = "abcdefg";
        assert_eq!(
            excerpt(text, 0, 2),
            "ab",
            "a hit at the start yields only what follows"
        );
        assert_eq!(
            excerpt(text, 6, 2),
            "efg",
            "a hit at the end yields only what precedes"
        );
        assert_eq!(
            excerpt(text, 3, 100),
            text,
            "a radius longer than the text returns it whole"
        );
    }

    #[test]
    fn case_insensitive_matching_finds_cjk_and_latin() {
        assert_eq!(
            char_matches("Hello World hello", "hello"),
            vec![12],
            "the folded haystack holds the lowercase needle once"
        );
        assert_eq!(
            char_matches("Hello World Hello", "hello"),
            Vec::<usize>::new(),
            "a case-mixed haystack holds no lowercase needle"
        );
        assert_eq!(char_matches("修订记录修订", "修订").len(), 2);
        assert!(
            char_matches("nothing", "").is_empty(),
            "an empty needle matches nothing"
        );
        assert_eq!(
            char_matches("一二三", "二三"),
            vec![1],
            "positions count characters, not bytes"
        );
    }

    #[test]
    fn find_cap_normalises_hits_like_the_other_adapters() {
        assert_eq!(find_cap(0), 20, "0 means the default");
        assert_eq!(find_cap(5), 5);
        assert_eq!(find_cap(200), 200, "the ceiling itself is reachable");
        assert_eq!(find_cap(500), 200, "clamped at the ceiling");
        assert_eq!(find_cap(u32::MAX), 200, "no overflow at the top of u32");
    }
}
