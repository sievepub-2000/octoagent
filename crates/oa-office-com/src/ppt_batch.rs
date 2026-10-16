//! Planning a PowerPoint batch (D1): which slides each operation names, whether the numbers are
//! valid, where a moved slide lands, and what has to be remembered to take each operation back.
//!
//! PowerPoint renumbers the deck after every added, deleted or moved slide, and its object model
//! has no `Undo`. So [`crate::ppt_edit`] pins every slide number of a batch to the slide's
//! `SlideID` before the first operation (numbers keep naming the deck the model last read, as in
//! Word since `0b337df`), defers deletions to the end of the batch, checks the whole batch before
//! touching anything, and takes back what it did when an operation fails part-way. The decisions
//! that need no PowerPoint live here, so they are tested on every platform.

use std::collections::HashSet;

use oa_office::{EditOp, Position, Target};

/// The slide a target lives on, if it names one.
pub(crate) fn target_slide(target: &Target) -> Option<u32> {
    match target {
        Target::Slide { index } | Target::Shape { slide: index, .. } => Some(*index),
        Target::Text { within, .. } => target_slide(within),
        _ => None,
    }
}

/// Slide numbers an operation names, as numbers of the deck before the batch.
pub(crate) fn slide_refs(op: &EditOp) -> Vec<u32> {
    match op {
        // "After slide 0" is the start of the deck, not a slide; "end" names no slide either.
        EditOp::AddSlide {
            after: Some(Position::Index(n)),
            ..
        } if *n > 0 => vec![*n],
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
        | EditOp::MorphTo { slide, .. }
        | EditOp::MoveAnimation { slide, .. } => vec![*slide],
        EditOp::SetTransition { slide, .. } => slide.iter().copied().collect(),
        EditOp::SetBackground { slides, .. } => slides.clone(),
        EditOp::DeleteSlide { index } | EditOp::DuplicateSlide { index } => vec![*index],
        EditOp::MoveSlide { from, .. } => vec![*from],
        EditOp::WriteText { target, .. }
        | EditOp::Delete { target }
        | EditOp::FormatText { target, .. }
        | EditOp::FormatParagraph { target, .. }
        | EditOp::ApplyStyle { target, .. }
        | EditOp::ListFormat { target, .. }
        | EditOp::InsertTable { target, .. }
        | EditOp::InsertImage { target, .. }
        | EditOp::Comment { target, .. } => target_slide(target).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Whether the operation adds slides to the deck.
pub(crate) fn adds_slides(op: &EditOp) -> bool {
    matches!(
        op,
        EditOp::AddSlide { .. } | EditOp::DuplicateSlide { .. } | EditOp::MorphTo { .. }
    )
}

/// The slide an operation adds shapes to (`None` when it adds none or works on the selection).
pub(crate) fn adds_shapes_to(op: &EditOp) -> Option<u32> {
    match op {
        EditOp::AddTextBox { slide, .. }
        | EditOp::AddShape { slide, .. }
        | EditOp::AddConnector { slide, .. }
        | EditOp::DrawDiagram { slide, .. }
        | EditOp::AddFreeform { slide, .. }
        | EditOp::AddSmartArt { slide, .. }
        | EditOp::AddChart { slide, .. }
        | EditOp::ArrangeShapes { slide, .. } => Some(*slide),
        EditOp::InsertTable { target, .. } | EditOp::InsertImage { target, .. } => target_slide(target),
        _ => None,
    }
}

/// Why PowerPoint cannot do an operation at all, so the batch is refused before it starts.
pub(crate) fn unsupported(op: &EditOp) -> Option<String> {
    Some(match op {
        EditOp::InsertBreak { .. } => {
            "slides have no page, section or column breaks — add a slide instead".into()
        }
        EditOp::InsertToc { .. } => {
            "PowerPoint has no table-of-contents field — build an agenda slide from the slide titles instead"
                .into()
        }
        EditOp::TrackChanges { .. } => {
            "PowerPoint does not track revisions; use comments to mark up a deck".into()
        }
        EditOp::HeaderFooter {
            section,
            which,
            link_to_previous,
            header,
            footer,
            ..
        } => {
            if section.is_some() || which.is_some() || link_to_previous.is_some() {
                "PowerPoint has no sections with headers of their own; header_footer sets the footer and slide numbers of every slide (leave out section, which and link_to_previous)".into()
            } else if [header, footer].into_iter().flatten().any(|t| {
                oa_office::wordkit::parse_lenient(t)
                    .0
                    .iter()
                    .any(|x| matches!(x, oa_office::wordkit::Piece::Field(_)))
            }) {
                "PowerPoint footers take no {page} … tokens; use page_numbers for slide numbers".into()
            } else {
                return None;
            }
        }
        EditOp::DefineStyle { .. }
        | EditOp::HeadingNumbering { .. }
        | EditOp::SectionSetup { .. }
        | EditOp::InsertCaption { .. }
        | EditOp::InsertCrossReference { .. }
        | EditOp::Bookmark { .. }
        | EditOp::Hyperlink { .. }
        | EditOp::InsertNote { .. }
        | EditOp::UpdateFields {} => {
            format!("PowerPoint cannot do {}: it is a Word operation", op.tag())
        }
        EditOp::WriteRange { .. }
        | EditOp::SetFormula { .. }
        | EditOp::FormatCells { .. }
        | EditOp::Sort { .. }
        | EditOp::AutoFilter { .. }
        | EditOp::ConditionalFormat { .. }
        | EditOp::CreateTable { .. }
        | EditOp::CreateChart { .. }
        | EditOp::FormatChart { .. }
        | EditOp::CreatePivot { .. }
        | EditOp::FormatSeries { .. }
        | EditOp::Statistics { .. }
        | EditOp::DataValidation { .. }
        | EditOp::DefineName { .. }
        | EditOp::DeleteName { .. }
        | EditOp::AddSheet { .. }
        | EditOp::RenameSheet { .. }
        | EditOp::DeleteSheet { .. }
        | EditOp::FreezePanes { .. } => {
            format!("PowerPoint cannot do {}: it is an Excel operation", op.tag())
        }
        _ => return None,
    })
}

/// Checks every slide number against a deck of `count` slides. A number past the end is accepted
/// only once an earlier operation of the batch has added slides: it then names a slide the batch
/// made, by its position at that moment. Returns the message for the first bad number.
pub(crate) fn check_slides(ops: &[EditOp], count: i64) -> Result<(), String> {
    let mut added = false;
    for (i, op) in ops.iter().enumerate() {
        for n in slide_refs(op) {
            let exists = n >= 1 && i64::from(n) <= count;
            if !exists && !(added && n >= 1) {
                return Err(format!(
                    "operation {} names slide {n}, but the presentation has {count} slides (numbers refer to the deck before this edit); nothing was changed",
                    i + 1
                ));
            }
        }
        added |= adds_slides(op);
    }
    Ok(())
}

/// Where `move_slide` puts a slide, and the warning a deprecated destination earns: `"end"` is
/// the back; a number past the end still means the back (the only way to say so before
/// `"end"`), with a warning that names `"end"`.
pub(crate) fn move_target(
    order: &[i64],
    doomed: &HashSet<i64>,
    moving: i64,
    to: Position,
) -> (i32, Option<String>) {
    match to {
        Position::End => (move_position(order, doomed, moving, u32::MAX), None),
        Position::Index(n) => {
            // Positions the slide can take: the slides that remain, plus itself.
            let slots = order
                .iter()
                .filter(|id| **id != moving && !doomed.contains(id))
                .count()
                + 1;
            let warning = (usize::try_from(n).unwrap_or(usize::MAX) > slots).then(|| {
                format!(
                    "to {n} is past the end ({slots} positions); the slide was moved to the end — write \"to\":\"end\" for that"
                )
            });
            (move_position(order, doomed, moving, n), warning)
        }
    }
}

/// The `Slide.MoveTo` position (1-based) that puts `moving` at position `to` among the slides
/// that will remain: `order` is the deck now (slide ids), `doomed` the slides this batch deletes
/// at its end. A `to` past the end is the last position ([`move_target`] warns about it).
pub(crate) fn move_position(order: &[i64], doomed: &HashSet<i64>, moving: i64, to: u32) -> i32 {
    let rest: Vec<i64> = order.iter().copied().filter(|id| *id != moving).collect();
    let kept = rest.iter().filter(|id| !doomed.contains(id)).count();
    let before = (to.max(1) as usize - 1).min(kept);
    // Insert right after the `before`-th remaining slide (doomed slides in between do not count).
    let mut seen = 0;
    let mut insert_at = 0;
    if before > 0 {
        for (i, id) in rest.iter().enumerate() {
            if !doomed.contains(id) {
                seen += 1;
                if seen == before {
                    insert_at = i + 1;
                    break;
                }
            }
        }
    }
    i32::try_from(insert_at + 1).unwrap_or(1)
}

/// What has to be read before an operation so that it can be taken back.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Revert {
    /// Delete the slides that appeared.
    NewSlides,
    /// Move the slide back where it was.
    SlidePosition(u32),
    /// Nothing: deletions only happen once the whole batch succeeded.
    Deferred,
    /// Delete the shapes that appeared on this slide.
    NewShapes(Target),
    /// Put the shape's text back.
    ShapeText(Target),
    /// Put back the text of every shape containing this text.
    DeckText(String),
    /// Put the slide's speaker notes back.
    Notes(u32),
    /// Remove the animation effects that appeared on this slide.
    NewEffects(u32),
    /// Put the slide's transition back.
    Transition(u32),
    /// Put the slide size back.
    SlideSize,
    /// Remove the comments that appeared on this slide.
    NewComments(Target),
    /// Cannot be taken back (formatting, designs, macros, cleared animations …).
    Kept,
}

pub(crate) fn revert_kind(op: &EditOp) -> Revert {
    match op {
        EditOp::AddSlide { .. } | EditOp::DuplicateSlide { .. } | EditOp::MorphTo { .. } => Revert::NewSlides,
        EditOp::MoveSlide { from, .. } => Revert::SlidePosition(*from),
        EditOp::DeleteSlide { .. } | EditOp::Delete { .. } => Revert::Deferred,
        EditOp::AddTextBox { slide, .. }
        | EditOp::AddShape { slide, .. }
        | EditOp::AddConnector { slide, .. }
        | EditOp::DrawDiagram { slide, .. }
        | EditOp::AddFreeform { slide, .. }
        | EditOp::AddSmartArt { slide, .. }
        | EditOp::AddChart { slide, .. } => Revert::NewShapes(Target::Slide { index: *slide }),
        EditOp::InsertTable { target, .. } | EditOp::InsertImage { target, .. } => {
            Revert::NewShapes(target.clone())
        }
        EditOp::WriteText { target, .. } => Revert::ShapeText(target.clone()),
        EditOp::FindReplace { find, .. } => Revert::DeckText(find.clone()),
        EditOp::SetNotes { slide, .. } => Revert::Notes(*slide),
        EditOp::AddAnimation { slide, .. } => Revert::NewEffects(*slide),
        EditOp::SetTransition {
            slide: Some(slide), ..
        } => Revert::Transition(*slide),
        EditOp::PageSetup { .. } => Revert::SlideSize,
        EditOp::Comment { target, .. } => Revert::NewComments(target.clone()),
        _ => Revert::Kept,
    }
}

/// Whether the first bytes of a file are those of a picture PowerPoint inserts: PNG, JPEG, GIF,
/// BMP, TIFF, EMF, WMF or SVG. `Shapes.AddPicture` also takes other files without complaint
/// (a renamed text file, found by local 2026-09-27), so the batch checks first.
pub(crate) fn looks_like_image(head: &[u8]) -> bool {
    let starts = |magic: &[u8]| head.starts_with(magic);
    if starts(b"\x89PNG\r\n\x1a\n")
        || starts(&[0xFF, 0xD8, 0xFF])
        || starts(b"GIF87a")
        || starts(b"GIF89a")
        || starts(b"BM")
        || starts(b"II*\0")
        || starts(b"MM\0*")
        || starts(&[0xD7, 0xCD, 0xC6, 0x9A])
    {
        return true;
    }
    // EMF: record type 1, " EMF" signature at byte 40.
    if head.len() >= 44 && head[..4] == [1, 0, 0, 0] && &head[40..44] == b" EMF" {
        return true;
    }
    // SVG: XML text whose first element is <svg (after an optional BOM, declaration, comments).
    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    (text.starts_with("<?xml")
        || text.starts_with("<svg")
        || text.starts_with("<!--")
        || text.starts_with("<!DOCTYPE svg"))
        && text.contains("<svg")
}

/// The note added to the error of a batch that failed part-way.
pub(crate) fn failure_note(kept: &[String]) -> String {
    if kept.is_empty() {
        "the whole edit was undone; the presentation is unchanged".to_owned()
    } else {
        format!(
            "the rest of the edit was undone, but these changes could not be taken back and are still in the presentation: {}",
            kept.join("; ")
        )
    }
}

#[cfg(test)]
mod tests {
    use oa_office::{InsertAt, ShapeRef};

    use super::*;

    fn delete_slide(index: u32) -> EditOp {
        EditOp::DeleteSlide { index }
    }

    fn add_slide(after: Option<u32>) -> EditOp {
        EditOp::AddSlide {
            after: after.map(Position::Index),
            layout: "text".into(),
            title: None,
            body: Vec::new(),
            notes: None,
        }
    }

    fn write(slide: u32) -> EditOp {
        EditOp::WriteText {
            target: Target::Shape {
                slide,
                shape: ShapeRef::Index(1),
            },
            at: InsertAt::End,
            text: "x".into(),
            style: None,
            format: None,
        }
    }

    #[test]
    fn slide_numbers_are_collected_from_every_operation_that_names_one() {
        assert_eq!(slide_refs(&add_slide(Some(0))), Vec::<u32>::new());
        assert_eq!(slide_refs(&add_slide(Some(3))), vec![3]);
        assert_eq!(
            slide_refs(&EditOp::MoveSlide {
                from: 4,
                to: Position::Index(1)
            }),
            vec![4]
        );
        let at_end = EditOp::AddSlide {
            after: Some(Position::End),
            layout: "text".into(),
            title: None,
            body: Vec::new(),
            notes: None,
        };
        assert!(slide_refs(&at_end).is_empty(), "\"end\" names no slide");
        assert_eq!(slide_refs(&write(2)), vec![2]);
        let selection = EditOp::Delete {
            target: Target::Selection,
        };
        assert!(slide_refs(&selection).is_empty());
    }

    #[test]
    fn numbers_past_the_end_are_refused_unless_the_batch_added_slides_first() {
        assert!(check_slides(&[delete_slide(4), delete_slide(8)], 10).is_ok());
        let err = check_slides(&[delete_slide(2), write(11)], 10).unwrap_err();
        assert!(err.starts_with("operation 2 names slide 11"), "{err}");
        assert!(check_slides(&[delete_slide(0)], 10).is_err());
        assert!(
            check_slides(&[add_slide(None), write(11)], 10).is_ok(),
            "the slide just added"
        );
        assert!(
            check_slides(&[write(11), add_slide(None)], 10).is_err(),
            "not yet added"
        );
    }

    #[test]
    fn moves_count_only_the_slides_that_remain() {
        let order = [10, 20, 30, 40, 50];
        let none = HashSet::new();
        assert_eq!(move_position(&order, &none, 50, 1), 1);
        assert_eq!(move_position(&order, &none, 10, 3), 3);
        assert_eq!(move_position(&order, &none, 10, 99), 5, "clamped to the end");
        assert_eq!(move_position(&order, &none, 30, 0), 1, "0 means the front");
        // Slide 20 is deleted at the end of the batch: "position 2" is after 10 and before 30.
        let doomed: HashSet<i64> = [20].into_iter().collect();
        assert_eq!(
            move_position(&order, &doomed, 50, 2),
            2,
            "right after 10, before the doomed 20"
        );
        assert_eq!(
            move_position(&order, &doomed, 50, 3),
            4,
            "after 30 (20 does not count)"
        );
        assert_eq!(move_position(&order, &doomed, 10, 99), 5);
    }

    #[test]
    fn every_powerpoint_operation_knows_how_it_is_taken_back() {
        assert_eq!(revert_kind(&add_slide(None)), Revert::NewSlides);
        assert_eq!(revert_kind(&delete_slide(3)), Revert::Deferred);
        assert_eq!(
            revert_kind(&EditOp::MoveSlide {
                from: 2,
                to: Position::Index(5)
            }),
            Revert::SlidePosition(2)
        );
        assert!(matches!(revert_kind(&write(2)), Revert::ShapeText(_)));
        let design: EditOp =
            serde_json::from_value(serde_json::json!({"op": "apply_design", "font": "微软雅黑"})).unwrap();
        assert_eq!(revert_kind(&design), Revert::Kept);
        assert!(unsupported(&EditOp::TrackChanges { on: true }).is_some());
        assert!(unsupported(&design).is_none());
        let sheet = unsupported(&EditOp::AddSheet { name: "x".into() }).unwrap();
        assert_eq!(sheet, "PowerPoint cannot do add_sheet: it is an Excel operation");
    }

    #[test]
    fn moving_to_the_end_is_explicit_and_past_the_end_warns() {
        let order = [10, 20, 30, 40, 50];
        let none = HashSet::new();
        assert_eq!(move_target(&order, &none, 10, Position::End), (5, None));
        assert_eq!(move_target(&order, &none, 10, Position::Index(5)), (5, None));
        let (position, warning) = move_target(&order, &none, 10, Position::Index(99));
        assert_eq!(position, 5, "still the back, as before");
        let warning = warning.expect("a deprecated destination is reported");
        assert!(warning.contains("\"to\":\"end\""), "{warning}");
        let doomed: HashSet<i64> = [20].into_iter().collect();
        assert!(
            move_target(&order, &doomed, 10, Position::Index(5)).1.is_some(),
            "a deleted slide frees no position"
        );
    }

    #[test]
    fn only_pictures_pass_the_image_check() {
        assert!(looks_like_image(b"\x89PNG\r\n\x1a\n...."));
        assert!(looks_like_image(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10]));
        assert!(looks_like_image(b"GIF89a\x01\x00"));
        assert!(looks_like_image(
            b"<?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\"/>"
        ));
        let mut emf = vec![1u8, 0, 0, 0];
        emf.resize(40, 0);
        emf.extend_from_slice(b" EMF");
        assert!(looks_like_image(&emf));
        assert!(!looks_like_image(b"just some text renamed to .png"));
        assert!(!looks_like_image(b"<?xml version=\"1.0\"?><note/>"));
        assert!(!looks_like_image(b""));
    }

    #[test]
    fn the_failure_note_says_what_stayed() {
        assert!(failure_note(&[]).contains("unchanged"));
        let note = failure_note(&["applied a design".into()]);
        assert!(
            note.contains("still in the presentation: applied a design"),
            "{note}"
        );
    }
}
