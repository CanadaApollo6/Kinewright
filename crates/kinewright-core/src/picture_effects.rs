//! Blur, glow and drop shadow: the clip effects that read neighbouring pixels.
//!
//! Every length is a share of the picture's height, so a preview, a proof and
//! an export of any size look the same. `docs/BLUR-GLOW-SHADOW.md` has the
//! order they run in.

use crate::{Effect, EffectParameterDescriptor, EffectUniform, TimeCode, effect_descriptor};

pub const GAUSSIAN_BLUR_EFFECT_NAME: &str = "gaussian_blur";
pub const GLOW_EFFECT_NAME: &str = "glow";
pub const DROP_SHADOW_EFFECT_NAME: &str = "drop_shadow";

/// The largest radius or distance, in basis points of the picture's height.
const LONGEST: i64 = 2_500;

const fn row(name: &'static str, min: i64, max: i64, neutral: i64) -> EffectParameterDescriptor {
    EffectParameterDescriptor {
        name,
        min,
        max,
        neutral,
        uniform: EffectUniform::PictureEffect,
    }
}

pub(crate) const GAUSSIAN_BLUR_PARAMETERS: [EffectParameterDescriptor; 4] = [
    row("radius_basis_points", 0, LONGEST, 100),
    row("horizontal_percent", 0, 100, 100),
    row("vertical_percent", 0, 100, 100),
    // 0 repeats the picture's edge, 1 lets the edge fade out.
    row("edge_token", 0, 1, 0),
];

pub(crate) const GLOW_PARAMETERS: [EffectParameterDescriptor; 7] = [
    row("threshold_percent", 0, 100, 50),
    row("radius_basis_points", 0, LONGEST, 300),
    row("strength_percent", 0, 400, 100),
    row("tint_percent", 0, 100, 0),
    row("tint_red", 0, 255, 255),
    row("tint_green", 0, 255, 255),
    row("tint_blue", 0, 255, 255),
];

pub(crate) const DROP_SHADOW_PARAMETERS: [EffectParameterDescriptor; 7] = [
    row("shadow_red", 0, 255, 0),
    row("shadow_green", 0, 255, 0),
    row("shadow_blue", 0, 255, 0),
    row("opacity_percent", 0, 100, 60),
    row("distance_basis_points", 0, LONGEST, 100),
    // Clockwise from straight up: 135 degrees falls to the lower right.
    row("angle_centidegrees", -36_000, 36_000, 13_500),
    row("softness_basis_points", 0, LONGEST, 100),
];

/// One blur, glow or shadow that changes the picture at one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PictureEffect {
    Blur(Blur),
    Glow(Glow),
    Shadow(Shadow),
}

/// Lengths are standard deviations as a share of the picture's height. A
/// radius is two of them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blur {
    pub deviation: [f64; 2],
    /// Whether the picture's edge fades out instead of repeating.
    pub fades: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glow {
    /// How bright a pixel has to be on screen, from 0 to 1, before it glows.
    pub threshold: f64,
    pub deviation: f64,
    pub strength: f64,
    /// Display-coded, from 0 to 1.
    pub tint: [f64; 3],
    pub tint_amount: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    /// Display-coded, from 0 to 1.
    pub color: [f64; 3],
    pub opacity: f64,
    /// Right and down, as a share of the picture's height.
    pub offset: [f64; 2],
    pub deviation: f64,
}

#[must_use]
pub fn is_picture_effect(name: &str) -> bool {
    matches!(
        name,
        GAUSSIAN_BLUR_EFFECT_NAME | GLOW_EFFECT_NAME | DROP_SHADOW_EFFECT_NAME
    )
}

impl PictureEffect {
    /// What `effect` does at a frame of its clip, or, without one, as its
    /// stored values say. `None` for another kind of effect and for one that
    /// is off or changes nothing there.
    #[must_use]
    pub fn of(effect: &Effect, at: Option<TimeCode>) -> Option<Self> {
        at.map_or(effect.enabled, |at| effect.is_enabled_at(at))
            .then(|| Self::while_on(effect, at))
            .flatten()
    }

    fn while_on(effect: &Effect, at: Option<TimeCode>) -> Option<Self> {
        if !is_picture_effect(&effect.name) {
            return None;
        }
        let descriptor = effect_descriptor(&effect.name)?;
        #[allow(clippy::cast_precision_loss, reason = "every range is below 2^53")]
        let value = |name: &str| {
            let stored = match at {
                Some(at) => effect.integer_parameter_at(name, at),
                None => effect.static_integer_parameter(name),
            };
            descriptor
                .parameter(name)
                .map_or(0.0, |row| stored.unwrap_or(row.neutral) as f64)
        };
        let percent = |name: &str| value(name) / 100.0;
        let length = |name: &str| value(name) / 10_000.0;
        let color = |names: [&str; 3]| names.map(|name| value(name) / 255.0);
        match effect.name.as_str() {
            GAUSSIAN_BLUR_EFFECT_NAME => {
                let deviation = length("radius_basis_points") / 2.0;
                let blur = Blur {
                    deviation: ["horizontal_percent", "vertical_percent"]
                        .map(|name| deviation * percent(name)),
                    fades: value("edge_token") > 0.5,
                };
                (blur.deviation.iter().any(|axis| *axis > 0.0)).then_some(Self::Blur(blur))
            }
            GLOW_EFFECT_NAME => {
                let glow = Glow {
                    threshold: percent("threshold_percent"),
                    deviation: length("radius_basis_points") / 2.0,
                    strength: percent("strength_percent"),
                    tint: color(["tint_red", "tint_green", "tint_blue"]),
                    tint_amount: percent("tint_percent"),
                };
                (glow.strength > 0.0).then_some(Self::Glow(glow))
            }
            _ => {
                let angle = (value("angle_centidegrees") / 100.0).to_radians();
                let distance = length("distance_basis_points");
                let shadow = Shadow {
                    color: color(["shadow_red", "shadow_green", "shadow_blue"]),
                    opacity: percent("opacity_percent"),
                    offset: [distance * angle.sin(), -distance * angle.cos()],
                    deviation: length("softness_basis_points") / 2.0,
                };
                (shadow.opacity > 0.0).then_some(Self::Shadow(shadow))
            }
        }
    }

    /// Whether an effect may change the picture at any frame of its clip.
    #[must_use]
    pub fn may_apply(effect: &Effect) -> bool {
        (effect.enabled || effect.enabled_curve.is_some())
            && is_picture_effect(&effect.name)
            && (!effect.keyframes.is_empty() || Self::while_on(effect, None).is_some())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{AutomationCurve, EffectId, Keyframe, KeyframeInterpolation, ParamValue};

    fn effect(name: &str, values: &[(&str, i64)]) -> Effect {
        Effect {
            id: EffectId(1),
            name: name.to_owned(),
            parameters: (values.iter())
                .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
                .collect(),
            keyframes: BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        }
    }

    #[test]
    fn a_new_effect_can_be_seen_and_a_zero_one_is_not_there() {
        for (name, off) in [
            (GAUSSIAN_BLUR_EFFECT_NAME, "radius_basis_points"),
            (GLOW_EFFECT_NAME, "strength_percent"),
            (DROP_SHADOW_EFFECT_NAME, "opacity_percent"),
        ] {
            assert!(PictureEffect::of(&effect(name, &[]), None).is_some());
            assert_eq!(PictureEffect::of(&effect(name, &[(off, 0)]), None), None);
            let mut disabled = effect(name, &[]);
            disabled.enabled = false;
            assert_eq!(PictureEffect::of(&disabled, None), None);
            assert!(!PictureEffect::may_apply(&disabled));
        }
        assert_eq!(PictureEffect::of(&effect("mask", &[]), None), None);
    }

    #[test]
    fn a_radius_is_two_deviations_and_an_angle_turns_clockwise_from_up() {
        let blur = effect(
            GAUSSIAN_BLUR_EFFECT_NAME,
            &[("radius_basis_points", 1_000), ("vertical_percent", 50)],
        );
        let Some(PictureEffect::Blur(blur)) = PictureEffect::of(&blur, None) else {
            panic!("a blur");
        };
        assert!((blur.deviation[0] - 0.05).abs() < 1e-12);
        assert!((blur.deviation[1] - 0.025).abs() < 1e-12);
        for (angle, expected) in [(0, [0.0, -0.1]), (9_000, [0.1, 0.0]), (18_000, [0.0, 0.1])] {
            let shadow = effect(
                DROP_SHADOW_EFFECT_NAME,
                &[
                    ("angle_centidegrees", angle),
                    ("distance_basis_points", 1_000),
                ],
            );
            let Some(PictureEffect::Shadow(shadow)) = PictureEffect::of(&shadow, None) else {
                panic!("a shadow");
            };
            for (offset, expected) in shadow.offset.iter().zip(expected) {
                assert!((offset - expected).abs() < 1e-12);
            }
        }
    }

    #[test]
    fn keys_decide_what_an_effect_does_at_a_frame() {
        let mut blur = effect(GAUSSIAN_BLUR_EFFECT_NAME, &[("radius_basis_points", 0)]);
        assert!(!PictureEffect::may_apply(&blur));
        let key = |at, value| Keyframe {
            at: TimeCode(at),
            value,
            interpolation: KeyframeInterpolation::Linear,
            tangent_in: 0,
            tangent_out: 0,
        };
        blur.keyframes.insert(
            "radius_basis_points".to_owned(),
            AutomationCurve {
                keyframes: vec![key(0, 0), key(10, 1_000)],
                motion: None,
            },
        );
        assert!(PictureEffect::may_apply(&blur));
        assert_eq!(PictureEffect::of(&blur, Some(TimeCode(0))), None);
        assert!(PictureEffect::of(&blur, Some(TimeCode(5))).is_some());
    }
}
