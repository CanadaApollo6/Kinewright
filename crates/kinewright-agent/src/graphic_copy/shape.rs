//! The colours of a shape, as fields of a template.

use kinewright_core::{
    Clip, Effect, ParamValue, SHAPE_EFFECT, SHAPE_FILL, SHAPE_OUTLINE, ShapeKind, ShapeLook,
    SolidColor, TimeCode,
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

/// The effects of a shape's copy. A new colour takes the place of the old one
/// and of its keys, and a colour that stays the same keeps them.
pub(super) fn recolored(clip: &Clip, kind: ShapeKind, changes: &Changes<'_>) -> Vec<Effect> {
    let mut effects = clip.effects.clone();
    let Some(look) = (effects.iter_mut()).find(|effect| effect.name == SHAPE_EFFECT) else {
        return effects;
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
            recolor(look, names, *value);
        }
    }
    effects
}

fn recolor(look: &mut Effect, names: [&str; 3], SolidColor { r, g, b }: SolidColor) {
    for (name, channel) in names.into_iter().zip([r, g, b]) {
        look.keyframes.remove(name);
        let value = ParamValue::Integer(i64::from(channel));
        look.parameters.insert(name.to_owned(), value);
    }
}
