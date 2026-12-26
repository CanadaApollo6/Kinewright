//! The colours of a shape, as fields of a template.

use std::borrow::Cow;

use kinewright_core::{
    Clip, ClipContent, CompositeShot, Effect, ParamValue, SHAPE_EFFECT, SHAPE_FILL, SHAPE_OUTLINE,
    ShapeKind, ShapeLook, SolidColor, TimeCode,
};

use super::{Changes, Field};

/// The shape's own colour, and the one of its outline when that is another.
/// A line is all outline. A colour with keys is the one it starts with.
pub(super) fn fields(layer: &Clip, kind: ShapeKind) -> [Option<Field>; 2] {
    let (clip, look) = (layer.id, ShapeLook::at(layer, TimeCode::ZERO));
    if kind.is_line() {
        let value = look.outline;
        return [Some(Field::Color { clip, value }), None];
    }
    let (fill, outline) = (look.fill, look.outline);
    [
        Some(Field::Color { clip, value: fill }),
        Some(Field::Outline {
            clip,
            value: outline,
        }),
    ]
}

/// Replace colours before measuring the hold. A colour that stays the same
/// keeps its keys, even when the draft includes every field.
pub(super) fn recolored<'a>(
    shot: &'a CompositeShot,
    changes: &Changes<'_>,
) -> Cow<'a, CompositeShot> {
    let mut draft = Cow::Borrowed(shot);
    if changes.is_empty() {
        return draft;
    }
    for (track_index, track) in shot.tracks.iter().enumerate() {
        for (clip_index, clip) in track.clips.iter().enumerate() {
            let ClipContent::Shape(kind) = clip.content else {
                continue;
            };
            for field in fields(clip, kind).into_iter().flatten() {
                let part = field.part();
                if let Some(changed) = changes.get(&part)
                    && **changed != field
                    && let Field::Color { value, .. } | Field::Outline { value, .. } = changed
                {
                    let names = if part.outline || kind.is_line() {
                        SHAPE_OUTLINE
                    } else {
                        SHAPE_FILL
                    };
                    let copy = &mut draft.to_mut().tracks[track_index].clips[clip_index];
                    recolor(&mut copy.effects, names, *value);
                }
            }
        }
    }
    draft
}

fn recolor(effects: &mut [Effect], names: [&str; 3], SolidColor { r, g, b }: SolidColor) {
    let Some(look) = effects
        .iter_mut()
        .find(|effect| effect.name == SHAPE_EFFECT)
    else {
        return;
    };
    for (name, channel) in names.into_iter().zip([r, g, b]) {
        look.keyframes.remove(name);
        let value = ParamValue::Integer(i64::from(channel));
        look.parameters.insert(name.to_owned(), value);
    }
}
