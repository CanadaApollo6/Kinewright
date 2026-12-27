//! Placement, lens, lighting, floor and shutter for one model clip.

use std::collections::BTreeMap;

use crate::{
    Clip, ClipContent, Effect, EffectId, EffectParameterDescriptor, EffectUniform, OpError,
    ParamValue, TimeCode,
};

pub const MODEL_EFFECT: &str = "model";
pub const MODEL_FLOOR_EFFECT: &str = "model_floor";
pub const MODEL_SHUTTER_EFFECT: &str = "model_shutter";

macro_rules! model_controls {
    ($look:ident, $parameters:ident, $($field:ident: ($default:expr, $min:expr, $max:expr)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub struct $look {
            $(pub $field: i64,)+
        }

        pub(crate) const $parameters: &[EffectParameterDescriptor] = &[
            $(EffectParameterDescriptor {
                name: stringify!($field),
                min: $min,
                max: $max,
                neutral: $default,
                uniform: EffectUniform::Model,
            },)+
        ];

        impl Default for $look {
            fn default() -> Self {
                Self { $($field: $default,)+ }
            }
        }

        impl $look {
            fn read(stored: impl Fn(&str) -> Option<i64>) -> Self {
                Self {
                    $($field: stored(stringify!($field)).unwrap_or($default).clamp($min, $max),)+
                }
            }

            #[must_use]
            pub fn parameters(&self) -> BTreeMap<String, ParamValue> {
                BTreeMap::from([
                    $((stringify!($field).to_owned(), ParamValue::Integer(self.$field)),)+
                ])
            }
        }
    };
}

model_controls! {
    ModelLook, MODEL_PARAMETERS,
    x_basis_points: (5_000, -20_000, 30_000),
    y_basis_points: (5_000, -20_000, 30_000),
    rotation_x_tenths: (0, -36_000, 36_000),
    rotation_y_tenths: (0, -36_000, 36_000),
    rotation_z_tenths: (0, -36_000, 36_000),
    scale_basis_points: (10_000, 1, 100_000),
    lens_mm: (50, 10, 300),
    light_azimuth_tenths: (-350, -3_600, 3_600),
    light_elevation_tenths: (450, -900, 900),
    light_basis_points: (10_000, 0, 100_000),
    surround_basis_points: (10_000, 0, 100_000),
}

model_controls! {
    ModelFloorLook, MODEL_FLOOR_PARAMETERS,
    height_basis_points: (0, -30_000, 30_000),
    tilt_tenths: (0, -800, 800),
    opacity_basis_points: (4_500, 0, 10_000),
    softness_basis_points: (600, 0, 5_000),
}

model_controls! {
    ModelShutterLook, MODEL_SHUTTER_PARAMETERS,
    shutter_degrees: (0, 0, 360),
}

impl ModelShutterLook {
    /// Read the shutter after the angle and visibility have been evaluated.
    #[must_use]
    pub fn of(effects: &[Effect]) -> Option<Self> {
        let shutter = effects
            .iter()
            .find(|effect| effect.name == MODEL_SHUTTER_EFFECT && effect.enabled)?;
        Some(Self::read(|name| shutter.static_integer_parameter(name)))
    }
}

impl ModelFloorLook {
    /// Read the floor after the controls and visibility have been evaluated.
    #[must_use]
    pub fn of(effects: &[Effect]) -> Option<Self> {
        let floor = effects
            .iter()
            .find(|effect| effect.name == MODEL_FLOOR_EFFECT && effect.enabled)?;
        Some(Self::read(|name| floor.static_integer_parameter(name)))
    }
}

impl ModelLook {
    /// Read the controls after effect keys have been evaluated.
    #[must_use]
    pub fn of(effects: &[Effect]) -> Self {
        let effect = effects.iter().find(|effect| effect.name == MODEL_EFFECT);
        Self::read(|name| effect?.static_integer_parameter(name))
    }

    #[must_use]
    pub fn at(clip: &Clip, local: TimeCode) -> Self {
        let effect = model_effect(clip);
        Self::read(|name| effect?.integer_parameter_at(name, local))
    }
}

#[must_use]
pub fn model_effect(clip: &Clip) -> Option<&Effect> {
    clip.effects
        .iter()
        .find(|effect| effect.name == MODEL_EFFECT)
}

pub(crate) fn default_effect(id: EffectId) -> Effect {
    Effect {
        id,
        name: MODEL_EFFECT.to_owned(),
        parameters: ModelLook::default().parameters(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

pub(crate) fn starting_effects(mut effects: Vec<Effect>) -> Result<Vec<Effect>, OpError> {
    if let Some(effect) = effects
        .iter_mut()
        .find(|effect| effect.name == MODEL_EFFECT)
    {
        for (name, value) in ModelLook::default().parameters() {
            effect.parameters.entry(name).or_insert(value);
        }
    } else {
        let last = effects.iter().map(|effect| effect.id.0).max().unwrap_or(0);
        let id = last.checked_add(1).ok_or(OpError::TimeOverflow)?;
        effects.insert(0, default_effect(EffectId(id)));
    }
    Ok(effects)
}

pub(crate) fn validate(clip: &Clip) -> Result<(), OpError> {
    let refuse = |reason| {
        Err(OpError::InvalidModel {
            clip: clip.id,
            reason,
        })
    };
    let mut effects = clip
        .effects
        .iter()
        .filter(|effect| effect.name == MODEL_EFFECT);
    let model = effects.next();
    let count = |name: &str| {
        clip.effects
            .iter()
            .filter(|effect| effect.name == name)
            .count()
    };
    let floors = count(MODEL_FLOOR_EFFECT);
    let shutters = count(MODEL_SHUTTER_EFFECT);
    if !matches!(clip.content, ClipContent::Model(_)) {
        return match model {
            Some(_) => refuse("only a model clip can have a model effect"),
            None if floors > 0 => refuse("only a model clip can have a floor"),
            None if shutters > 0 => refuse("only a model clip can have a shutter"),
            None => Ok(()),
        };
    }
    if floors > 1 {
        return refuse("it already has a floor");
    }
    if shutters > 1 {
        return refuse("it already has a shutter");
    }
    let Some(model) = model else {
        return refuse("its model effect cannot be removed");
    };
    if effects.next().is_some() {
        return refuse("it already has a model effect");
    }
    if !model.enabled || model.enabled_curve.is_some() {
        return refuse("turn off the clip to hide its model");
    }
    if MODEL_PARAMETERS
        .iter()
        .any(|control| !model.parameters.contains_key(control.name))
    {
        return refuse("its model effect needs every control");
    }
    Ok(())
}
