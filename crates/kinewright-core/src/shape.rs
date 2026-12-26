//! Shape clips: a rectangle, an ellipse, a line, an arrow or a polygon, drawn
//! from its outline and never from a picture.
//!
//! What a shape *is* sits in the clip ([`ShapeKind`]). How it looks sits in one
//! [`SHAPE_EFFECT`] on the same clip, so its size, colours and outline take
//! keys, trims and splits the way every other effect does. A shape clip has
//! exactly one and no other clip has any, which [`validate`] holds for every
//! operation and every project that is loaded.
//!
//! Lengths are shares of the frame's shorter side, as title sizes are, so a
//! circle stays a circle and a new project size keeps the proportions.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::effect::{EffectParameterDescriptor, EffectUniform};
use crate::{Clip, ClipContent, Effect, EffectId, OpError, ParamValue, SolidColor, TimeCode};

/// The name of the effect that holds a shape's look.
pub const SHAPE_EFFECT: &str = "shape";
pub const SHAPE_WIDTH: &str = "width_basis_points";
pub const SHAPE_HEIGHT: &str = "height_basis_points";
pub const SHAPE_CORNER_RADIUS: &str = "corner_radius_basis_points";
pub const SHAPE_OUTLINE_WIDTH: &str = "outline_width_basis_points";
pub const SHAPE_DRAWN: &str = "drawn_basis_points";
pub const SHAPE_FILL_OPACITY: &str = "fill_opacity_basis_points";
pub const SHAPE_FILL: [&str; 3] = ["fill_red", "fill_green", "fill_blue"];
pub const SHAPE_OUTLINE: [&str; 3] = ["outline_red", "outline_green", "outline_blue"];
/// The sides a polygon can have.
pub const POLYGON_SIDES: std::ops::RangeInclusive<u8> = 3..=12;

/// Ten times the shorter side, past the longest diagonal a frame can have.
const LENGTH_MAX: i64 = 100_000;

const fn parameter(name: &'static str, max: i64, neutral: i64) -> EffectParameterDescriptor {
    EffectParameterDescriptor {
        name,
        min: 0,
        max,
        neutral,
        uniform: EffectUniform::Shape,
    }
}

pub(crate) const SHAPE_PARAMETERS: &[EffectParameterDescriptor] = &[
    parameter(SHAPE_WIDTH, LENGTH_MAX, 4_000),
    parameter(SHAPE_HEIGHT, LENGTH_MAX, 4_000),
    parameter(SHAPE_CORNER_RADIUS, 50_000, 0),
    parameter(SHAPE_OUTLINE_WIDTH, 20_000, 100),
    parameter(SHAPE_DRAWN, 10_000, 10_000),
    parameter(SHAPE_FILL[0], 255, 255),
    parameter(SHAPE_FILL[1], 255, 255),
    parameter(SHAPE_FILL[2], 255, 255),
    parameter(SHAPE_FILL_OPACITY, 10_000, 10_000),
    parameter(SHAPE_OUTLINE[0], 255, 255),
    parameter(SHAPE_OUTLINE[1], 255, 255),
    parameter(SHAPE_OUTLINE[2], 255, 255),
];

/// How a line stops.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LineEnd {
    #[default]
    Flat,
    Round,
    Arrow,
}

impl LineEnd {
    pub const ALL: [Self; 3] = [Self::Flat, Self::Round, Self::Arrow];
}

/// What a shape clip draws.
// Its size, colours and outline are the clip's `shape` effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ShapeKind {
    /// Rounded by its corner radius.
    Rectangle,
    Ellipse,
    /// Runs left to right for its width, as thick as its outline. It has no
    /// height and no fill.
    Line {
        start: LineEnd,
        end: LineEnd,
    },
    /// 3 to 12 equal sides with a corner at the top, stretched to its width
    /// and height.
    Polygon {
        sides: u8,
    },
}

impl ShapeKind {
    pub const ARROW: Self = Self::Line {
        start: LineEnd::Flat,
        end: LineEnd::Arrow,
    };

    /// Whether the shape is a stroke, with no inside to fill.
    #[must_use]
    pub const fn is_line(self) -> bool {
        matches!(self, Self::Line { .. })
    }

    /// Whether a corner radius does anything to it.
    #[must_use]
    pub const fn has_corners(self) -> bool {
        matches!(self, Self::Rectangle | Self::Polygon { .. })
    }

    /// What a person calls it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rectangle => "Rectangle",
            Self::Ellipse => "Ellipse",
            Self::Line {
                start: LineEnd::Arrow,
                ..
            }
            | Self::Line {
                end: LineEnd::Arrow,
                ..
            } => "Arrow",
            Self::Line { .. } => "Line",
            Self::Polygon { .. } => "Polygon",
        }
    }
}

/// How a shape looks at one frame, in the units of its effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapeLook {
    /// Shares of the frame's shorter side, in basis points.
    pub width: i64,
    pub height: i64,
    pub corner_radius: i64,
    /// Drawn inside the edge, or the whole thickness of a line.
    pub outline_width: i64,
    /// How much of the outline is there, in basis points of its length.
    pub drawn: i64,
    pub fill: SolidColor,
    pub fill_opacity: i64,
    pub outline: SolidColor,
}

impl ShapeLook {
    /// The look stored in these effects, once their keys are resolved.
    #[must_use]
    pub fn of(effects: &[Effect]) -> Self {
        let effect = effects.iter().find(|effect| effect.name == SHAPE_EFFECT);
        Self::read(|name| effect?.static_integer_parameter(name))
    }

    /// The look of a clip at one of its own frames.
    #[must_use]
    pub fn at(clip: &Clip, local: TimeCode) -> Self {
        let effect = shape_effect(clip);
        Self::read(|name| effect?.integer_parameter_at(name, local))
    }

    fn read(stored: impl Fn(&str) -> Option<i64>) -> Self {
        let value = |name: &str| {
            let descriptor = SHAPE_PARAMETERS
                .iter()
                .find(|parameter| parameter.name == name)
                .expect("a shape parameter");
            stored(name)
                .unwrap_or(descriptor.neutral)
                .clamp(descriptor.min, descriptor.max)
        };
        let color = |names: [&str; 3]| {
            let [r, g, b] = names.map(|name| u8::try_from(value(name)).unwrap_or(u8::MAX));
            SolidColor { r, g, b }
        };
        Self {
            width: value(SHAPE_WIDTH),
            height: value(SHAPE_HEIGHT),
            corner_radius: value(SHAPE_CORNER_RADIUS),
            outline_width: value(SHAPE_OUTLINE_WIDTH),
            drawn: value(SHAPE_DRAWN),
            fill: color(SHAPE_FILL),
            fill_opacity: value(SHAPE_FILL_OPACITY),
            outline: color(SHAPE_OUTLINE),
        }
    }

    /// The parameters that store this look.
    #[must_use]
    pub fn parameters(&self) -> std::collections::BTreeMap<String, ParamValue> {
        let color = |names: [&'static str; 3], color: SolidColor| {
            [color.r, color.g, color.b]
                .into_iter()
                .zip(names)
                .map(|(channel, name)| (name, i64::from(channel)))
        };
        [
            (SHAPE_WIDTH, self.width),
            (SHAPE_HEIGHT, self.height),
            (SHAPE_CORNER_RADIUS, self.corner_radius),
            (SHAPE_OUTLINE_WIDTH, self.outline_width),
            (SHAPE_DRAWN, self.drawn),
            (SHAPE_FILL_OPACITY, self.fill_opacity),
        ]
        .into_iter()
        .chain(color(SHAPE_FILL, self.fill))
        .chain(color(SHAPE_OUTLINE, self.outline))
        .map(|(name, value)| (name.to_owned(), ParamValue::Integer(value)))
        .collect()
    }

    /// The width and height of the drawn shape, in pixels of a frame this size.
    #[must_use]
    pub fn size_in(&self, kind: ShapeKind, frame: (u32, u32)) -> [f64; 2] {
        let height = if kind.is_line() {
            // An arrow's head is wider than its line.
            self.outline_width * line_width_factor(kind)
        } else {
            self.height
        };
        [self.width, height].map(|side| length_in(side, frame))
    }
}

/// How many times its thickness a line is wide, at its widest.
const fn line_width_factor(kind: ShapeKind) -> i64 {
    match kind {
        ShapeKind::Line {
            start: LineEnd::Arrow,
            ..
        }
        | ShapeKind::Line {
            end: LineEnd::Arrow,
            ..
        } => ARROW_HEAD_WIDTH,
        _ => 1,
    }
}

/// An arrow's head, in times the thickness of its line.
pub const ARROW_HEAD_WIDTH: i64 = 4;
pub const ARROW_HEAD_LENGTH: i64 = 4;

/// A stored length in pixels of a frame this size.
#[must_use]
pub fn length_in(basis_points: i64, frame: (u32, u32)) -> f64 {
    let stored = f64::from(i32::try_from(basis_points).unwrap_or(i32::MAX));
    stored * f64::from(frame.0.min(frame.1)) / 10_000.0
}

/// The effect that holds a shape clip's look.
#[must_use]
pub fn shape_effect(clip: &Clip) -> Option<&Effect> {
    (clip.effects.iter()).find(|effect| effect.name == SHAPE_EFFECT)
}

/// The effects a new shape clip starts with: the ones asked for, and a plain
/// look when they leave it out.
pub(crate) fn starting_effects(mut effects: Vec<Effect>) -> Result<Vec<Effect>, OpError> {
    if effects.iter().any(|effect| effect.name == SHAPE_EFFECT) {
        return Ok(effects);
    }
    let last = effects.iter().map(|effect| effect.id.0).max().unwrap_or(0);
    let id = last.checked_add(1).ok_or(OpError::TimeOverflow)?;
    effects.insert(0, look_effect(EffectId(id)));
    Ok(effects)
}

fn look_effect(id: EffectId) -> Effect {
    Effect {
        id,
        name: SHAPE_EFFECT.to_owned(),
        parameters: std::collections::BTreeMap::new(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

/// Change what a shape clip draws. Its look stays.
pub(crate) fn set_kind(clip: &mut Clip, kind: ShapeKind) -> Result<(), OpError> {
    let ClipContent::Shape(existing) = &mut clip.content else {
        return Err(OpError::NotShapeClip(clip.id));
    };
    *existing = kind;
    Ok(())
}

/// A shape clip has one look that is always on, and no other clip has any.
pub(crate) fn validate(clip: &Clip) -> Result<(), OpError> {
    let refuse = |reason| {
        Err(OpError::InvalidShape {
            clip: clip.id,
            reason,
        })
    };
    let mut looks = (clip.effects.iter()).filter(|effect| effect.name == SHAPE_EFFECT);
    let look = looks.next();
    let ClipContent::Shape(kind) = clip.content else {
        return match look {
            Some(_) => refuse("only a shape clip can have a shape effect"),
            None => Ok(()),
        };
    };
    if let ShapeKind::Polygon { sides } = kind
        && !POLYGON_SIDES.contains(&sides)
    {
        return refuse("a polygon has 3 to 12 sides");
    }
    let Some(look) = look else {
        return refuse("its shape effect cannot be removed");
    };
    if looks.next().is_some() {
        return refuse("it already has a shape effect");
    }
    if !look.enabled || look.enabled_curve.is_some() {
        return refuse("its shape effect cannot be turned off; turn the clip off instead");
    }
    Ok(())
}

mod corners;
#[cfg(test)]
mod tests;
