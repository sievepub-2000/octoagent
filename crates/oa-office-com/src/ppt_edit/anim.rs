//! PowerPoint animation (S3): every entrance, emphasis, exit and motion-path effect with its
//! direction, amount, colour, text and chart build, trigger, timing, repeat and after-effect;
//! moving and clearing single effects; transitions for one slide or all; Morph steps.
//!
//! `MsoAnimEffect`, `PpEntryEffect`, `MsoAnimDirection`, `MsoAnimateByLevel`,
//! `MsoAnimTextUnitEffect` and `PpAfterEffect` values are read from `MSPPT.OLB` (2026-10-17).

use oa_office::pptkit::{self, MorphChange};
use oa_office::vocab::{AfterEffect, AnimBy, AnimClass, AnimDirection, AnimKind, MorphMode};
use oa_office::{AnimEffect, AnimTrigger, Color, OfficeError, ShapeRef, TransitionEffect};

use super::draw::{self, Finish};
use super::{MSO_FALSE, MSO_TRUE, Outcome, describe, shape_on, slide_at, slide_size};
use crate::dispatch::{Arg, Dispatch};
use crate::session::Session;

/// `MsoAnimEffect` of an effect.
pub(crate) fn effect_id(effect: AnimEffect) -> i32 {
    effect_table(effect)
}

include!("anim_ids.rs");

/// `MsoAnimTriggerType`; the default is on click.
pub(crate) fn trigger_id(trigger: Option<AnimTrigger>) -> i32 {
    match trigger.unwrap_or(AnimTrigger::OnClick) {
        AnimTrigger::OnClick => 1,
        AnimTrigger::WithPrevious => 2,
        AnimTrigger::AfterPrevious => 3,
        AnimTrigger::OnShapeClick => 4,
    }
}

fn direction_id(d: AnimDirection) -> i32 {
    match d {
        AnimDirection::Up => 1,
        AnimDirection::Right => 2,
        AnimDirection::Down => 3,
        AnimDirection::Left => 4,
        AnimDirection::UpLeft => 6,
        AnimDirection::UpRight => 7,
        AnimDirection::DownRight => 8,
        AnimDirection::DownLeft => 9,
        AnimDirection::Top => 10,
        AnimDirection::Bottom => 11,
        AnimDirection::TopLeft => 12,
        AnimDirection::TopRight => 13,
        AnimDirection::BottomRight => 14,
        AnimDirection::BottomLeft => 15,
        AnimDirection::Horizontal => 16,
        AnimDirection::Vertical => 17,
        AnimDirection::Across => 18,
        AnimDirection::In => 19,
        AnimDirection::Out => 20,
        AnimDirection::Clockwise => 21,
        AnimDirection::Counterclockwise => 22,
        AnimDirection::HorizontalIn => 23,
        AnimDirection::HorizontalOut => 24,
        AnimDirection::VerticalIn => 25,
        AnimDirection::VerticalOut => 26,
        AnimDirection::Center => 28,
    }
}

/// Everything `add_animation` takes besides the slide and the shape.
pub(super) struct AnimSpec<'a> {
    pub(super) effect: AnimEffect,
    pub(super) kind: Option<AnimKind>,
    pub(super) direction: Option<AnimDirection>,
    pub(super) trigger: Option<AnimTrigger>,
    pub(super) trigger_shape: Option<&'a ShapeRef>,
    pub(super) delay_s: Option<f32>,
    pub(super) duration_s: Option<f32>,
    pub(super) by: Option<AnimBy>,
    pub(super) repeat: Option<f32>,
    pub(super) until_next_click: bool,
    pub(super) rewind: bool,
    pub(super) amount: Option<f32>,
    pub(super) color: Option<Color>,
    pub(super) path_pt: &'a [[f32; 2]],
    pub(super) after: Option<AfterEffect>,
    pub(super) after_color: Option<Color>,
}

/// `MsoAnimateByLevel` for the shape and its build: text by paragraph, a chart by series or
/// category; the shape whole otherwise.
fn build_level(by: Option<AnimBy>) -> i32 {
    match by {
        Some(AnimBy::Paragraph) => 2,
        Some(AnimBy::Word | AnimBy::Letter) => 1,
        Some(AnimBy::Series) => 10,
        Some(AnimBy::Category) => 8,
        Some(AnimBy::SeriesElement) => 11,
        Some(AnimBy::CategoryElement) => 9,
        Some(AnimBy::Shape) | None => 0,
    }
}

pub(super) fn add_animation(
    s: &Session,
    slide: u32,
    shape: &ShapeRef,
    a: &AnimSpec<'_>,
) -> Result<Outcome, OfficeError> {
    let slide_obj = slide_at(s, slide)?;
    let shape_obj = shape_on(&slide_obj, shape)?;
    let timeline = slide_obj.obj("TimeLine")?;
    let custom = a.effect == AnimEffect::CustomPath;
    // A custom path starts as "down" and gets its own path below (`MotionEffect.Path`).
    let id = if custom {
        effect_id(AnimEffect::PathDown)
    } else {
        effect_id(a.effect)
    };
    let level = build_level(a.by);
    // A chart built up by series or category: PowerPoint's object model refuses every way to ask
    // for it with a chart made by `AddChart2` (`AddEffect` with a chart level, and
    // `ConvertToBuildLevel` afterwards, both answer "Invalid request", measured 2026-10-17).
    if matches!(
        a.by,
        Some(AnimBy::Series | AnimBy::Category | AnimBy::SeriesElement | AnimBy::CategoryElement)
    ) {
        return Err(OfficeError::Unsupported(
            "PowerPoint does not let a program build a chart up by series or category; animate the chart as a whole, or give each series its own chart and animate those one after the other".into(),
        ));
    }
    let effect = match (a.trigger, a.trigger_shape) {
        (Some(AnimTrigger::OnShapeClick), Some(trigger)) => {
            let clicked = shape_on(&slide_obj, trigger)?;
            timeline
                .obj("InteractiveSequences")?
                .call("Add", &[])?
                .object("Add")?
                .call(
                    "AddTriggerEffect",
                    &[
                        Arg::Obj(&shape_obj),
                        Arg::I32(id),
                        Arg::I32(4),
                        Arg::Obj(&clicked),
                    ],
                )?
                .object("AddTriggerEffect")?
        }
        _ => timeline
            .obj("MainSequence")?
            .call(
                "AddEffect",
                &[
                    Arg::Obj(&shape_obj),
                    Arg::I32(id),
                    Arg::I32(level),
                    Arg::I32(trigger_id(a.trigger)),
                ],
            )?
            .object("AddEffect")?,
    };
    let sequence = effect.obj("Parent").ok();
    let effect = match (a.by, &sequence) {
        // By word or letter: the text unit of the build.
        (Some(AnimBy::Word | AnimBy::Letter), Some(seq)) => {
            let unit = if a.by == Some(AnimBy::Word) { 2 } else { 1 };
            seq.call("ConvertToTextUnitEffect", &[Arg::Obj(&effect), Arg::I32(unit)])?
                .object("ConvertToTextUnitEffect")?
        }
        _ => effect,
    };
    if a.kind == Some(AnimKind::Exit) {
        effect.put("Exit", Arg::I32(MSO_TRUE))?;
    }
    if let Some(d) = a.direction {
        effect
            .obj("EffectParameters")?
            .put("Direction", Arg::I32(direction_id(d)))?;
    }
    if let Some(x) = a.amount {
        let params = effect.obj("EffectParameters")?;
        match a.effect {
            AnimEffect::Spin => params.put("Amount", Arg::F64(f64::from(x)))?,
            AnimEffect::Transparency => params.put("Amount", Arg::F64(f64::from(x) / 100.0))?,
            _ => params.put("Size", Arg::F64(f64::from(x)))?,
        }
    }
    if let Some(c) = a.color {
        effect
            .obj("EffectParameters")?
            .obj("Color2")?
            .put("RGB", Arg::I32(c.bgr()))?;
    }
    if custom {
        let (w, h) = slide_size(s);
        let vml =
            pptkit::motion_path_vml(a.path_pt, w as f32, h as f32).map_err(OfficeError::InvalidArgument)?;
        let behaviors = effect.obj("Behaviors")?;
        let motion = behaviors
            .call("Item", &[Arg::I32(1)])?
            .object("Item")?
            .obj("MotionEffect")?;
        motion.put("Path", Arg::Str(&vml))?;
    }
    let timing = effect.obj("Timing")?;
    if let Some(d) = a.delay_s {
        timing.put("TriggerDelayTime", Arg::F64(f64::from(d)))?;
    }
    if let Some(d) = a.duration_s {
        timing.put("Duration", Arg::F64(f64::from(d)))?;
    }
    if let Some(r) = a.repeat {
        timing.put("RepeatCount", Arg::F64(f64::from(r)))?;
    }
    if a.until_next_click {
        // PowerPoint's own "until next click" repeats without end; the next click moves on.
        timing.put("RepeatCount", Arg::F64(9999.0))?;
    }
    if a.rewind {
        timing.put("RewindAtEnd", Arg::I32(MSO_TRUE))?;
    }
    if let Some(after) = a.after {
        // `PpAfterEffect` on the shape's animation settings: hide 1, dim 2, hide on click 3.
        let settings = shape_obj.obj("AnimationSettings")?;
        let code = match after {
            AfterEffect::Hide => 1,
            AfterEffect::Dim => 2,
            AfterEffect::HideOnClick => 3,
        };
        settings.put("AfterEffect", Arg::I32(code))?;
        if let Some(c) = a.after_color {
            settings.obj("DimColor")?.put("RGB", Arg::I32(c.bgr()))?;
        }
    }
    let class = match a.effect.class() {
        AnimClass::Path => "motion path",
        AnimClass::Emphasis => "emphasis",
        AnimClass::EntranceExit if a.kind == Some(AnimKind::Exit) => "exit",
        AnimClass::EntranceExit => "entrance",
    };
    Ok(Outcome::at(format!(
        "{} {class} on {}",
        a.effect,
        describe(&oa_office::Target::Shape {
            slide,
            shape: shape.clone()
        })
    )))
}

/// The effect at a 1-based position of the slide's main sequence.
fn effect_at(slide: &Dispatch, index: u32) -> Result<(Dispatch, Dispatch), OfficeError> {
    let seq = slide.obj("TimeLine")?.obj("MainSequence")?;
    let count = seq.int("Count").unwrap_or(0);
    if index < 1 || i64::from(index) > count {
        return Err(OfficeError::InvalidArgument(format!(
            "there is no animation {index} on this slide; it has {count} (as the slide read lists them)"
        )));
    }
    let e = seq
        .call("Item", &[Arg::I32(i32::try_from(index).unwrap_or(1))])?
        .object("Item")?;
    Ok((seq, e))
}

pub(super) fn clear_one(s: &Session, slide: u32, index: u32) -> Result<Outcome, OfficeError> {
    let (_, e) = effect_at(&slide_at(s, slide)?, index)?;
    e.call("Delete", &[])?;
    Ok(Outcome::at(format!("animation {index} of slide {slide}")))
}

pub(super) fn move_animation(s: &Session, slide: u32, from: u32, to: u32) -> Result<Outcome, OfficeError> {
    let sl = slide_at(s, slide)?;
    let (seq, e) = effect_at(&sl, from)?;
    let count = seq.int("Count").unwrap_or(0);
    if i64::from(to) > count {
        return Err(OfficeError::InvalidArgument(format!(
            "to {to}: the slide has {count} animations"
        )));
    }
    e.call("MoveTo", &[Arg::I32(i32::try_from(to).unwrap_or(1))])?;
    Ok(Outcome::at(format!("animation {from} → {to} on slide {slide}")))
}

/// `Slide.SlideShowTransition`: entry effect, duration and auto-advance, of one slide.
pub(super) fn transition_of(
    slide: &Dispatch,
    effect: TransitionEffect,
    duration_s: Option<f32>,
    advance_after_s: Option<f32>,
) -> Result<(), OfficeError> {
    let t = slide.obj("SlideShowTransition")?;
    t.put("EntryEffect", Arg::I32(entry_effect_id(effect)))?;
    if let Some(d) = duration_s {
        t.put("Duration", Arg::F64(f64::from(d)))?;
    }
    match advance_after_s {
        Some(after) => {
            t.put("AdvanceOnTime", Arg::I32(MSO_TRUE))?;
            t.put("AdvanceTime", Arg::F64(f64::from(after)))?;
        }
        None => t.put("AdvanceOnTime", Arg::I32(MSO_FALSE))?,
    }
    Ok(())
}

pub(super) fn set_transition(
    s: &Session,
    slide: Option<u32>,
    effect: TransitionEffect,
    duration_s: Option<f32>,
    advance_after_s: Option<f32>,
) -> Result<Outcome, OfficeError> {
    match slide {
        Some(n) => {
            transition_of(&slide_at(s, n)?, effect, duration_s, advance_after_s)?;
            Ok(Outcome::at(format!("transition of slide {n}")))
        }
        None => {
            let count = super::slide_count(s)?;
            for n in 1..=u32::try_from(count).unwrap_or(0) {
                transition_of(&slide_at(s, n)?, effect, duration_s, advance_after_s)?;
            }
            Ok(Outcome::at("the transition of every slide"))
        }
    }
}

/// A Morph step: the slide is copied, the changes are made on the copy (shapes keep their
/// names, which is how Morph pairs them), and the copy glides in with Morph.
pub(super) fn morph_to(
    s: &Session,
    slide: u32,
    changes: &[MorphChange],
    mode: Option<MorphMode>,
    duration_s: Option<f32>,
) -> Result<Outcome, OfficeError> {
    let original = slide_at(s, slide)?;
    // Resolve every shape on the original first, so a bad reference changes nothing.
    let names: Vec<String> = changes
        .iter()
        .map(|c| shape_on(&original, &c.shape).and_then(|sh| sh.string("Name")))
        .collect::<Result<_, _>>()?;
    let copy = original
        .call("Duplicate", &[])?
        .object("Duplicate")?
        .call("Item", &[Arg::I32(1)])?
        .object("Item")?;
    for (c, name) in changes.iter().zip(&names) {
        let sh = shape_on(&copy, &ShapeRef::Name(name.clone()))?;
        if c.delete {
            sh.call("Delete", &[])?;
            continue;
        }
        for (prop, v) in [
            ("Left", c.left_pt),
            ("Top", c.top_pt),
            ("Width", c.width_pt),
            ("Height", c.height_pt),
        ] {
            if let Some(v) = v {
                sh.put(prop, Arg::F64(f64::from(v)))?;
            }
        }
        if let Some(t) = &c.text {
            sh.obj("TextFrame")?
                .obj("TextRange")?
                .put("Text", Arg::Str(&super::ppt_text(t)))?;
        }
        draw::finish(
            &sh,
            &Finish {
                name: None,
                style: c.style.as_ref(),
                text_frame: None,
                rotation_deg: c.rotation_deg,
                adjustments: &[],
            },
        )?;
    }
    let effect = match mode.unwrap_or(MorphMode::Objects) {
        MorphMode::Objects => TransitionEffect::Morph,
        MorphMode::Words => TransitionEffect::MorphByWord,
        MorphMode::Characters => TransitionEffect::MorphByChar,
    };
    transition_of(&copy, effect, duration_s, None)?;
    Ok(Outcome::at(format!(
        "slide {} (a copy of slide {slide} that Morph glides to)",
        copy.int("SlideIndex").unwrap_or(i64::from(slide) + 1)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_and_transition_ids_are_powerpoints_own() {
        assert_eq!(effect_id(AnimEffect::Appear), 1);
        assert_eq!(effect_id(AnimEffect::FlyIn), 2);
        assert_eq!(effect_id(AnimEffect::Fade), 10);
        assert_eq!(effect_id(AnimEffect::Spin), 61);
        assert_eq!(
            effect_id(AnimEffect::Pulse),
            75,
            "Pulse was Flash Bulb before PowerPoint 2010"
        );
        assert_eq!(effect_id(AnimEffect::PathCircle), 86);
        assert_eq!(entry_effect_id(TransitionEffect::Morph), 3954);
        assert_eq!(entry_effect_id(TransitionEffect::Push), 3853);
        assert_eq!(entry_effect_id(TransitionEffect::Cut), 257);
        // Every effect has an id, and no two effects share one (except none).
        let mut ids: Vec<i32> = AnimEffect::ALL.iter().map(|e| effect_id(*e)).collect();
        ids.sort_unstable();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n, "two animation names map to one effect");
    }

    #[test]
    fn builds_and_directions_use_the_documented_levels() {
        assert_eq!(build_level(Some(AnimBy::Paragraph)), 2);
        assert_eq!(build_level(Some(AnimBy::Series)), 10);
        assert_eq!(build_level(None), 0);
        assert_eq!(direction_id(AnimDirection::Left), 4);
        assert_eq!(trigger_id(Some(AnimTrigger::OnShapeClick)), 4);
    }
}
