//! A particle clip keeps the preset in its content and the emitter controls
//! in a single effect so keys follow the ordinary clip-local clock.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    BlendMode, Clip, ClipContent, Effect, EffectId, EffectParameterDescriptor, EffectUniform,
    OpError, ParamValue, TimeCode,
};

pub const PARTICLE_EFFECT: &str = "particles";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParticlePreset {
    Dust,
    Sparks,
    Snow,
    Confetti,
    Embers,
}

impl ParticlePreset {
    pub const ALL: [Self; 5] = [
        Self::Dust,
        Self::Sparks,
        Self::Snow,
        Self::Confetti,
        Self::Embers,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dust => "Dust",
            Self::Sparks => "Sparks",
            Self::Snow => "Snow",
            Self::Confetti => "Confetti",
            Self::Embers => "Embers",
        }
    }

    pub(crate) const fn blend_mode(self) -> BlendMode {
        match self {
            Self::Sparks | Self::Embers => BlendMode::Add,
            Self::Dust | Self::Snow | Self::Confetti => BlendMode::Normal,
        }
    }

    pub(crate) fn emitter(self, id: EffectId) -> Effect {
        Effect {
            id,
            name: PARTICLE_EFFECT.to_owned(),
            parameters: self.look().parameters(),
            keyframes: BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        }
    }

    #[must_use]
    pub const fn look(self) -> ParticleLook {
        match self {
            Self::Dust => ParticleLook {
                x_basis_points: 5_000,
                y_basis_points: 9_700,
                amount: 400,
                size_basis_points: 65,
                speed_basis_points: 1_200,
                direction_tenths: -900,
                spread_tenths: 500,
                gravity_basis_points: 0,
                lifetime_ms: 11_500,
                seed: 1,
                red: 255,
                green: 240,
                blue: 211,
                line_basis_points: 11_500,
                shutter_degrees: 0,
            },
            Self::Sparks => ParticleLook {
                x_basis_points: 5_000,
                y_basis_points: 7_800,
                amount: 160,
                size_basis_points: 30,
                speed_basis_points: 9_900,
                direction_tenths: -900,
                spread_tenths: 1_200,
                gravity_basis_points: 10_500,
                lifetime_ms: 1_500,
                seed: 1,
                red: 255,
                green: 185,
                blue: 89,
                line_basis_points: 0,
                shutter_degrees: 180,
            },
            Self::Snow => ParticleLook {
                x_basis_points: 5_000,
                y_basis_points: 250,
                amount: 500,
                size_basis_points: 55,
                speed_basis_points: 1_850,
                direction_tenths: 850,
                spread_tenths: 240,
                gravity_basis_points: 0,
                lifetime_ms: 7_400,
                seed: 1,
                red: 245,
                green: 251,
                blue: 255,
                line_basis_points: 12_000,
                shutter_degrees: 0,
            },
            Self::Confetti => ParticleLook {
                x_basis_points: 5_000,
                y_basis_points: 300,
                amount: 280,
                size_basis_points: 125,
                speed_basis_points: 2_950,
                direction_tenths: 900,
                spread_tenths: 460,
                gravity_basis_points: 500,
                lifetime_ms: 3_900,
                seed: 1,
                red: 255,
                green: 255,
                blue: 255,
                line_basis_points: 11_500,
                shutter_degrees: 0,
            },
            Self::Embers => ParticleLook {
                x_basis_points: 5_000,
                y_basis_points: 9_750,
                amount: 220,
                size_basis_points: 62,
                speed_basis_points: 1_950,
                direction_tenths: -900,
                spread_tenths: 480,
                gravity_basis_points: -350,
                lifetime_ms: 4_500,
                seed: 1,
                red: 255,
                green: 131,
                blue: 54,
                line_basis_points: 9_500,
                shutter_degrees: 0,
            },
        }
    }
}

// The field names are also the wire keys. Keep their limits and both
// directions of conversion together.
macro_rules! particle_controls {
    ($($field:ident: ($min:expr, $max:expr)),+ $(,)?) => {
        /// One frame's emitter in the units of the particles effect.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct ParticleLook {
            $(pub $field: i64,)+
        }

        pub(crate) const PARTICLE_PARAMETERS: &[EffectParameterDescriptor] = &[
            $(EffectParameterDescriptor {
                name: stringify!($field),
                min: $min,
                max: $max,
                neutral: ParticlePreset::Dust.look().$field,
                uniform: EffectUniform::Particles,
            },)+
        ];

        impl ParticleLook {
            fn read(stored: impl Fn(&str) -> Option<i64>) -> Self {
                let defaults = ParticlePreset::Dust.look();
                Self {
                    $($field: stored(stringify!($field))
                        .unwrap_or(defaults.$field)
                        .clamp($min, $max),)+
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

particle_controls! {
    x_basis_points: (-20_000, 30_000),
    y_basis_points: (-20_000, 30_000),
    amount: (0, 4_096),
    size_basis_points: (1, 2_000),
    speed_basis_points: (0, 40_000),
    direction_tenths: (-3_600, 3_600),
    spread_tenths: (0, 3_600),
    gravity_basis_points: (-40_000, 40_000),
    lifetime_ms: (50, 30_000),
    seed: (0, 2_147_483_647),
    red: (0, 255),
    green: (0, 255),
    blue: (0, 255),
    line_basis_points: (0, 40_000),
    shutter_degrees: (0, 360),
}

impl ParticleLook {
    /// The emitter after effect keys have been evaluated.
    #[must_use]
    pub fn of(effects: &[Effect]) -> Self {
        let effect = effects.iter().find(|effect| effect.name == PARTICLE_EFFECT);
        Self::read(|name| effect?.static_integer_parameter(name))
    }

    #[must_use]
    pub fn at(clip: &Clip, local: TimeCode) -> Self {
        let effect = particle_effect(clip);
        Self::read(|name| effect?.integer_parameter_at(name, local))
    }
}

#[must_use]
pub fn particle_effect(clip: &Clip) -> Option<&Effect> {
    clip.effects
        .iter()
        .find(|effect| effect.name == PARTICLE_EFFECT)
}

pub(crate) fn starting_effects(
    preset: ParticlePreset,
    mut effects: Vec<Effect>,
) -> Result<Vec<Effect>, OpError> {
    if let Some(effect) = effects
        .iter_mut()
        .find(|effect| effect.name == PARTICLE_EFFECT)
    {
        for (name, value) in preset.look().parameters() {
            effect.parameters.entry(name).or_insert(value);
        }
    } else {
        let last = effects.iter().map(|effect| effect.id.0).max().unwrap_or(0);
        let id = last.checked_add(1).ok_or(OpError::TimeOverflow)?;
        effects.insert(0, preset.emitter(EffectId(id)));
    }
    Ok(effects)
}

pub(crate) fn validate(clip: &Clip) -> Result<(), OpError> {
    let refuse = |reason| {
        Err(OpError::InvalidParticle {
            clip: clip.id,
            reason,
        })
    };
    let mut emitters = clip
        .effects
        .iter()
        .filter(|effect| effect.name == PARTICLE_EFFECT);
    let emitter = emitters.next();
    if !matches!(clip.content, ClipContent::Particles(_)) {
        return match emitter {
            Some(_) => refuse("only a particle clip can have a particles effect"),
            None => Ok(()),
        };
    }
    let Some(emitter) = emitter else {
        return refuse("its particles effect cannot be removed");
    };
    if emitters.next().is_some() {
        return refuse("it already has a particles effect");
    }
    if !emitter.enabled || emitter.enabled_curve.is_some() {
        return refuse("turn off the clip to hide its particles");
    }
    if PARTICLE_PARAMETERS
        .iter()
        .any(|control| !emitter.parameters.contains_key(control.name))
    {
        return refuse("its particles effect needs every preset control");
    }
    Ok(())
}
