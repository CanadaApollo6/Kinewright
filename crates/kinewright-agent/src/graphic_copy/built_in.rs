//! Placing one of the graphics that come with the editor.
//!
//! The graphic is laid out for the project around the words it is given, and
//! from there it is placed like a copy of any other shot.

use std::collections::BTreeMap;

use kinewright_core::{
    BuiltGraphic, BuiltInGraphic, CompositeShot, Document, GraphicField, GraphicValue,
    MAIN_TIMELINE, Rational, TimeCode, TrackId,
};

use super::{Field, Hold, HoldError, Plan, changes_by_layer, hold, plan_shot};

/// The graphic as it starts out in this project, with every field in it. Its
/// field layers are what the changes of [`plan_built_in`] name.
///
/// # Errors
///
/// Returns why this project cannot have the graphic.
pub fn built_in_template(
    document: &Document,
    graphic: BuiltInGraphic,
) -> Result<CompositeShot, String> {
    graphic
        .build(document.resolution, document.fps, &graphic.fields())
        .map(|built| built.shot)
}

/// A shot name for the graphic that nothing in the project uses yet.
///
/// # Panics
///
/// Never. One more name than there are shots leaves one free.
#[must_use]
pub fn built_in_name(document: &Document, graphic: BuiltInGraphic) -> String {
    (1..=document.composites.len() + 1)
        .map(|number| match number {
            1 => graphic.name().to_owned(),
            _ => format!("{} {number}", graphic.name()),
        })
        .find(|name| {
            !document
                .composites
                .iter()
                .any(|shot| shot.name.trim() == name)
        })
        .expect("one more name than there are shots leaves one free")
}

/// Plan a built-in graphic called `name`, starting at frame `at` of the main
/// timeline, with `changes` to the fields of [`built_in_template`].
///
/// The placement, the length and the undo step work as they do for
/// [`plan`](super::plan). The words set the size of the panels and the text, so
/// the shot is laid out again for each request.
///
/// # Errors
///
/// Returns which name, change, position or length was refused.
pub fn plan_built_in(
    document: &Document,
    graphic: BuiltInGraphic,
    name: &str,
    at: TimeCode,
    track: Option<TrackId>,
    changes: &[Field],
    duration: Option<TimeCode>,
) -> Result<Plan, String> {
    if document.timeline_id() != MAIN_TIMELINE {
        return Err("Go back to the main timeline to add a graphic.".into());
    }
    let built = filled(document.resolution, document.fps, graphic, changes)?;
    let mut plan = plan_shot(
        document,
        &built.shot,
        name,
        at,
        track,
        &BTreeMap::new(),
        duration,
    )?;
    plan.tight_text = built.tight_text;
    Ok(plan)
}

/// The still part of the graphic with `changes` to its fields. Leaving out the
/// last words to arrive makes the shortest graphic shorter.
///
/// # Errors
///
/// Returns why the changes were refused or why the length is fixed.
pub fn built_in_hold(
    template: &CompositeShot,
    graphic: BuiltInGraphic,
    changes: &[Field],
) -> Result<Hold, HoldError> {
    let built = filled(template.resolution, template.fps, graphic, changes)
        .map_err(HoldError::InvalidFields)?;
    hold(&built.shot).map_err(HoldError::FixedLength)
}

fn filled(
    size: (u32, u32),
    fps: Rational,
    graphic: BuiltInGraphic,
    changes: &[Field],
) -> Result<BuiltGraphic, String> {
    let template = graphic.build(size, fps, &graphic.fields())?.shot;
    let changes = changes_by_layer(&template, changes)?;
    let mut fields = graphic.fields();
    for (part, change) in changes {
        // Field `n` is layer `n + 1` of a graphic with every field in it.
        let field = usize::try_from(part.clip.0 - 1)
            .ok()
            .and_then(|index| fields.get_mut(index))
            .ok_or("This field is not in the graphic.")?;
        field.value = match change {
            Field::Text { value, .. } => GraphicValue::Text(value.clone()),
            Field::Color { value, .. } | Field::Outline { value, .. } => {
                GraphicValue::Color(*value)
            }
        };
    }
    if !fields.iter().any(has_words) {
        return Err("Fill in at least one text field.".into());
    }
    graphic.build(size, fps, &fields)
}

fn has_words(field: &GraphicField) -> bool {
    matches!(&field.value, GraphicValue::Text(text) if !text.trim().is_empty())
}
