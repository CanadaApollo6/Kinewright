use kinewright_core::{
    AutomationCurve, Clip, ClipContent, Document, Effect, EffectUniform, Keyframe,
    KeyframeInterpolation, MASK_WINDOW_COUNT_PARAMETER, MotionSample, TimeCode, TransitionShading,
    effect_descriptor, mask_window_parameter_names, mask_window_reach,
    matte_window_parameter_names, transition_descriptor, window_count_parameter,
};

pub(super) fn names(effect: &str, window: Option<u8>) -> Result<[&'static str; 2], String> {
    if let Some(window) = window {
        let index = usize::from(window);
        let parameters = if effect == "mask" {
            mask_window_parameter_names(index)
        } else {
            matte_window_parameter_names(index)
        }
        .ok_or("A window index must be between 0 and 3.")?;
        let find = |suffix: &str| {
            parameters
                .iter()
                .copied()
                .find(|name| name.ends_with(suffix))
                .ok_or_else(|| "Missing matte window centre parameter.".to_owned())
        };
        Ok([
            find("_center_x_basis_points")?,
            find("_center_y_basis_points")?,
        ])
    } else {
        let descriptor = effect_descriptor("mask").ok_or("Missing mask descriptor.")?;
        let find = |uniform| {
            descriptor
                .parameters
                .iter()
                .find(|parameter| parameter.uniform == uniform)
                .map(|parameter| parameter.name)
                .ok_or_else(|| "Missing mask centre parameter.".to_owned())
        };
        Ok([
            find(EffectUniform::MaskCenterX)?,
            find(EffectUniform::MaskCenterY)?,
        ])
    }
}

pub(super) fn targets(clip: &Clip, local: TimeCode) -> Vec<super::Target> {
    if local < TimeCode::ZERO
        || !clip.is_enabled_at(local)
        || matches!(clip.content, ClipContent::Adjustment)
    {
        return Vec::new();
    }
    let last_mask = clip
        .effects
        .iter()
        .rfind(|effect| effect.name == "mask" && effect.is_enabled_at(local))
        .map(|effect| effect.id);
    let mut targets = Vec::new();
    for effect in &clip.effects {
        if Some(effect.id) == last_mask {
            if mask_window_reach(effect) == 0 {
                targets.push(super::Target::Mask { effect: effect.id });
            }
            for window in 0..4 {
                if window_active(effect, window, local, local) {
                    targets.push(super::Target::MaskWindow {
                        effect: effect.id,
                        window,
                    });
                }
            }
        } else if effect.is_enabled_at(local) {
            for window in 0..4 {
                if effect.name != "mask" && window_active(effect, window, local, local) {
                    targets.push(super::Target::MatteWindow {
                        effect: effect.id,
                        window,
                    });
                }
            }
        }
    }
    targets
}

pub(super) fn curves(
    document: &Document,
    clip: &Clip,
    effect: &Effect,
    window: Option<u8>,
    samples: &[MotionSample],
) -> Result<Vec<(&'static str, AutomationCurve)>, String> {
    let names = names(&effect.name, window)?;
    let first = local_frame(clip, samples[0].frame)?;
    let last = local_frame(clip, samples[samples.len() - 1].frame)?;
    check_target(clip, effect, window, first, last)?;
    check_geometry(clip, first, last)?;
    if clip.parent_clip().is_some() {
        return Err("This layer follows another clip. Clear its parent before tracking.".into());
    }
    let mapping = kinewright_media::layer_coordinates_at(
        document,
        clip,
        samples[0].frame,
        document.resolution,
    )
    .ok_or("The layer transform needs a nonzero picture size and positive scale.")?;
    let descriptor = effect_descriptor(&effect.name).ok_or("Unknown follower effect.")?;
    let mut curves: Vec<_> = names
        .into_iter()
        .map(|name| {
            (
                name,
                AutomationCurve {
                    keyframes: Vec::with_capacity(samples.len()),
                    motion: None,
                },
            )
        })
        .collect();
    let units = if window.is_some() { 10_000.0 } else { 100.0 };
    for sample in samples {
        let centre = mapping(sample.center.map(|v| f64::from(v) / 10_000.0));
        for (axis, (name, curve)) in curves.iter_mut().enumerate() {
            let parameter = descriptor
                .parameter(name)
                .ok_or("The follower has no centre parameter of this kind.")?;
            let value = centre[axis] * units;
            let bound = |v| {
                i32::try_from(v)
                    .map(f64::from)
                    .map_err(|_| "Unsupported centre range.")
            };
            if !value.is_finite()
                || value < bound(parameter.min)? - 0.001
                || value > bound(parameter.max)? + 0.001
            {
                return Err(format!(
                    "The subject exceeds {name} on this layer at frame {}. Adjust the layer transform or use a shorter range.",
                    sample.frame
                ));
            }
            let value = i64::from(super::super::similarity::rounded(value));
            curve.keyframes.push(Keyframe {
                at: local_frame(clip, sample.frame)?,
                value,
                interpolation: if sample.held {
                    KeyframeInterpolation::Hold
                } else {
                    KeyframeInterpolation::Linear
                },
                tangent_in: 0,
                tangent_out: 0,
            });
        }
    }
    Ok(curves)
}

fn local_frame(clip: &Clip, project: TimeCode) -> Result<TimeCode, String> {
    project
        .checked_sub(clip.timeline_start)
        .filter(|local| *local >= TimeCode::ZERO)
        .ok_or_else(|| "The subject sample is outside the follower clip.".to_owned())
}

fn switch_stays(
    enabled: bool,
    curve: Option<&AutomationCurve>,
    first: TimeCode,
    last: TimeCode,
    required: bool,
) -> bool {
    curve.map_or(enabled == required, |curve| {
        if required {
            curve.values_stay_in(first, last, 1..)
        } else {
            curve.values_stay_in(first, last, ..1)
        }
    })
}

fn parameter_stays(
    effect: &Effect,
    name: &str,
    first: TimeCode,
    last: TimeCode,
    allowed: impl std::ops::RangeBounds<i64>,
) -> bool {
    if let Some(curve) = effect.keyframes.get(name) {
        return curve.values_stay_in(first, last, allowed);
    }
    let neutral = effect_descriptor(&effect.name)
        .and_then(|descriptor| descriptor.parameter(name))
        .map_or(0, |parameter| parameter.neutral);
    allowed.contains(&effect.static_integer_parameter(name).unwrap_or(neutral))
}

/// Whether a window of a mask or a colour node shapes the picture throughout.
fn window_active(effect: &Effect, window: u8, first: TimeCode, last: TimeCode) -> bool {
    let counted = parameter_stays(
        effect,
        window_count_parameter(&effect.name),
        first,
        last,
        i64::from(window) + 1..,
    );
    if effect.name == "mask" {
        return counted && effect.has_stored_mask_window(window);
    }
    counted
        && effect.has_stored_matte_window(window)
        && parameter_stays(effect, "bypass", first, last, 0..=0)
        && parameter_stays(effect, "matte_enabled", first, last, 1..)
        && parameter_stays(effect, "matte_mix_basis_points", first, last, 1..)
}

pub(super) fn check_target(
    clip: &Clip,
    effect: &Effect,
    window: Option<u8>,
    first: TimeCode,
    last: TimeCode,
) -> Result<(), String> {
    if matches!(clip.content, ClipContent::Adjustment)
        || !switch_stays(
            clip.enabled,
            clip.enabled_curve.as_deref(),
            first,
            last,
            true,
        )
        || !switch_stays(
            effect.enabled,
            effect.enabled_curve.as_ref(),
            first,
            last,
            true,
        )
    {
        return Err("The follower clip and effect must stay enabled throughout the range; adjustment clips cannot follow a centre.".into());
    }
    let index = clip
        .effects
        .iter()
        .position(|candidate| candidate.id == effect.id)
        .ok_or("The follower effect is not on this clip.")?;
    let mask = effect.name == "mask";
    if let Some(window) = window {
        if !window_active(effect, window, first, last) {
            return Err(if mask {
                "Add the window to the mask and keep it active throughout the range."
            } else {
                "Add the window in the Inspector and keep the matte and window active on an enabled colour node with bypass off throughout the range."
            }
            .into());
        }
    } else if !mask {
        return Err("A mask follower requires a mask effect.".into());
    } else if !parameter_stays(effect, MASK_WINDOW_COUNT_PARAMETER, first, last, ..1) {
        return Err("This mask holds windows. Follow one of them with mask_window.".into());
    }
    if mask
        && clip.effects[index + 1..].iter().any(|later| {
            later.name == "mask"
                && !switch_stays(
                    later.enabled,
                    later.enabled_curve.as_ref(),
                    first,
                    last,
                    false,
                )
        })
    {
        return Err("A later enabled mask shadows this mask during the range. Choose the last enabled mask or disable the later mask.".into());
    }
    Ok(())
}

pub(super) fn spatial_transition(clip: &Clip) -> Option<&kinewright_core::Transition> {
    clip.transition_in.as_ref().filter(|transition| {
        transition.duration.0 > 1
            && transition_descriptor(&transition.name).is_none_or(|descriptor| {
                !matches!(
                    descriptor.shading,
                    TransitionShading::CrossfadeAlpha | TransitionShading::FadeFromColor { .. }
                )
            })
    })
}

pub(super) fn check_geometry(clip: &Clip, first: TimeCode, last: TimeCode) -> Result<(), String> {
    if let Some(transition) = spatial_transition(clip)
        && first.0 < transition.duration.0 - 1
    {
        return Err("A spatial transition overlaps the follower range. Move the range after the transition or remove it.".into());
    }
    for effect in &clip.effects {
        if switch_stays(
            effect.enabled,
            effect.enabled_curve.as_ref(),
            first,
            last,
            false,
        ) {
            continue;
        }
        if effect.name == "corner_pin" {
            return Err("Disable the corner pin before attaching a motion track.".into());
        }
        let descriptor = effect_descriptor(&effect.name)
            .ok_or_else(|| format!("Cannot map the unknown effect {}.", effect.name))?;
        for parameter in descriptor.parameters {
            use EffectUniform as U;
            if !matches!(
                parameter.uniform,
                U::Scale
                    | U::ScaleX
                    | U::ScaleY
                    | U::ScaleFine
                    | U::OffsetX
                    | U::OffsetY
                    | U::OffsetXBasisPoints
                    | U::OffsetYBasisPoints
                    | U::Rotation
                    | U::AnchorX
                    | U::AnchorY
            ) {
                continue;
            }
            let value = effect
                .integer_parameter_at(parameter.name, first)
                .unwrap_or(parameter.neutral);
            if !switch_stays(
                effect.enabled,
                effect.enabled_curve.as_ref(),
                first,
                last,
                true,
            ) || !parameter_stays(effect, parameter.name, first, last, value..=value)
            {
                return Err(format!(
                    "The layer transform changes {} during the follower range. Use a static transform or a shorter range.",
                    parameter.name
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{ClipId, EffectId, ParamValue};

    fn effect(id: u64, name: &str, parameters: &[(&str, i64)]) -> Effect {
        Effect {
            id: EffectId(id),
            name: name.into(),
            parameters: parameters
                .iter()
                .map(|&(name, value)| (name.into(), ParamValue::Integer(value)))
                .collect(),
            keyframes: std::collections::BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        }
    }

    fn clip(effects: Vec<Effect>) -> Clip {
        let mut clip = Clip::showing(
            ClipId(1),
            ClipContent::Media,
            TimeCode(0)..TimeCode(100),
            TimeCode(40),
        );
        clip.effects = effects;
        clip
    }

    fn sample(frame: i64, centre: [u16; 2], held: bool) -> MotionSample {
        MotionSample {
            frame: TimeCode(frame),
            center: centre,
            scale_basis_points: 10_000,
            rotation_centidegrees: 0,
            confidence: 10_000,
            held,
            pose_carried: false,
            recovered: false,
        }
    }

    fn automation(keys: &[(i64, i64)]) -> AutomationCurve {
        AutomationCurve {
            keyframes: keys
                .iter()
                .map(|&(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .collect(),
            motion: None,
        }
    }

    fn matte(id: u64, node: &str, count: i64) -> Effect {
        effect(
            id,
            node,
            &[("matte_enabled", 1), ("matte_window_count", count)],
        )
    }

    fn values(curves: &[(&str, AutomationCurve)]) -> Vec<Vec<i64>> {
        curves
            .iter()
            .map(|(_, curve)| curve.keyframes.iter().map(|key| key.value).collect())
            .collect()
    }

    fn bake(
        clip: &Clip,
        effect: usize,
        window: Option<u8>,
        samples: &[MotionSample],
    ) -> Result<Vec<(&'static str, AutomationCurve)>, String> {
        curves(
            &Document::default(),
            clip,
            &clip.effects[effect],
            window,
            samples,
        )
    }

    #[test]
    fn centres_are_absolute_subject_positions_in_clip_local_time_and_keep_holds() {
        let clip = clip(vec![effect(
            1,
            "mask",
            &[("center_x_percent", 10), ("center_y_percent", 20)],
        )]);
        let samples = [
            sample(45, [2549, 7500], false),
            sample(50, [2549, 7500], true),
            sample(60, [6000, 2000], false),
        ];
        let curves = bake(&clip, 0, None, &samples).unwrap();
        assert_eq!(values(&curves), vec![vec![25, 25, 60], vec![75, 75, 20]]);
        assert_eq!(
            curves.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            ["center_x_percent", "center_y_percent"]
        );
        for (_, curve) in curves {
            assert_eq!(
                curve.keyframes.iter().map(|key| key.at).collect::<Vec<_>>(),
                [TimeCode(5), TimeCode(10), TimeCode(20)]
            );
            assert_eq!(curve.value_at(TimeCode(19)), Some(curve.keyframes[1].value));
            assert_eq!(
                curve.keyframes[1].interpolation,
                KeyframeInterpolation::Hold
            );
            assert!(curve.motion.is_none());
        }
    }

    #[test]
    fn stacked_axis_scales_offsets_and_last_anchor_map_to_layer_coordinates() {
        let clip = clip(vec![
            effect(
                1,
                "transform",
                &[
                    ("scale_percent", 200),
                    ("scale_x_percent", 50),
                    ("scale_fine_hundredths", 5000),
                    ("x_percent", 10),
                    ("y_percent", -5),
                    ("anchor_x_basis_points", 1000),
                ],
            ),
            effect(
                2,
                "transform",
                &[
                    ("scale_y_percent", 75),
                    ("x_basis_points", 250),
                    ("y_basis_points", 1000),
                    ("anchor_x_basis_points", 2500),
                    ("anchor_y_basis_points", 2500),
                ],
            ),
            matte(3, "primary_correction", 2),
        ]);
        let [x, y] = [4000_u16, 6000];
        let anchor = 2500;
        let offset = [1000 + 250, 1000 - 500];
        let screen = [
            anchor + (x - anchor) / 2 + offset[0],
            anchor + (y - anchor) / 4 * 3 + offset[1],
        ];
        let curves = bake(&clip, 2, Some(1), &[sample(45, screen, false)]).unwrap();
        assert_eq!(
            values(&curves),
            vec![vec![i64::from(x)], vec![i64::from(y)]]
        );
        assert_eq!(curves[0].0, "matte_window1_center_x_basis_points");
        assert_eq!(curves[1].0, "matte_window1_center_y_basis_points");
    }

    #[test]
    fn clockwise_rotation_uses_output_aspect_and_noncentral_anchor() {
        let clip = clip(vec![
            effect(
                1,
                "transform",
                &[
                    ("rotation_centidegrees", 4500),
                    ("anchor_x_basis_points", 2500),
                    ("anchor_y_basis_points", 2500),
                ],
            ),
            effect(
                2,
                "transform",
                &[
                    ("rotation_centidegrees", 4500),
                    ("anchor_x_basis_points", 2500),
                    ("anchor_y_basis_points", 2500),
                ],
            ),
            matte(3, "primary_correction", 1),
        ]);
        let document = Document {
            resolution: (200, 100),
            ..Document::default()
        };
        let [x, y] = [3500_u16, 5500];
        let anchor = 2500;
        let aspect = u16::try_from(document.resolution.0 / document.resolution.1).unwrap();
        let rotated = [
            anchor - (y - anchor) / aspect,
            anchor + (x - anchor) * aspect,
        ];
        let curves = curves(
            &document,
            &clip,
            &clip.effects[2],
            Some(0),
            &[sample(45, rotated, false)],
        )
        .unwrap();
        assert_eq!(
            values(&curves),
            vec![vec![i64::from(x)], vec![i64::from(y)]]
        );
    }

    #[test]
    fn animated_count_cannot_link_the_slot_used_by_add_window() {
        let mut node = matte(1, "primary_correction", 0);
        node.keyframes
            .insert("matte_window_count".into(), automation(&[(0, 1)]));
        let mut layer = clip(vec![node]);
        let samples = [
            sample(45, [5000, 5000], false),
            sample(55, [5500, 5000], false),
        ];
        assert!(targets(&layer, TimeCode(5)).is_empty());
        assert!(bake(&layer, 0, Some(0), &samples).is_err());
        layer.effects[0]
            .parameters
            .insert("matte_window_count".into(), ParamValue::Integer(1));
        assert_eq!(targets(&layer, TimeCode(5)).len(), 1);
        assert!(bake(&layer, 0, Some(0), &samples).is_ok());
    }

    #[test]
    fn targets_offer_only_the_rendered_mask_and_enabled_active_windows() {
        let mut disabled = effect(2, "mask", &[]);
        disabled.enabled = false;
        let mut bypassed = matte(5, "color_wheels", 4);
        bypassed
            .parameters
            .insert("bypass".into(), ParamValue::Integer(1));
        let clip = clip(vec![
            effect(1, "mask", &[]),
            disabled,
            effect(3, "mask", &[]),
            matte(4, "primary_correction", 2),
            bypassed,
            effect(6, "primary_correction", &[("matte_window_count", 4)]),
        ]);
        assert_eq!(
            targets(&clip, TimeCode(5)),
            vec![
                super::super::Target::Mask {
                    effect: EffectId(3)
                },
                super::super::Target::MatteWindow {
                    effect: EffectId(4),
                    window: 0
                },
                super::super::Target::MatteWindow {
                    effect: EffectId(4),
                    window: 1
                },
            ]
        );
        assert!(
            bake(&clip, 0, None, &[sample(45, [5000, 5000], false)])
                .unwrap_err()
                .contains("shadows")
        );
        assert!(names("", Some(4)).is_err() && names("mask", Some(4)).is_err());
    }

    #[test]
    fn a_mask_offers_its_windows_or_its_single_shape() {
        let mask = |count| effect(1, "mask", &[("window_count", count)]);
        let single = clip(vec![mask(0)]);
        let effect = EffectId(1);
        assert_eq!(
            targets(&single, TimeCode(5)),
            [super::super::Target::Mask { effect }]
        );
        let samples = [
            sample(45, [2549, 7500], false),
            sample(50, [2549, 7500], true),
        ];
        assert!(bake(&single, 0, Some(0), &samples).is_err());

        let mut windows = clip(vec![mask(2)]);
        assert_eq!(
            targets(&windows, TimeCode(5)),
            [0, 1].map(|window| super::super::Target::MaskWindow { effect, window })
        );
        let curves = bake(&windows, 0, Some(1), &samples).unwrap();
        assert_eq!(curves[0].0, "window1_center_x_basis_points");
        assert_eq!(curves[1].0, "window1_center_y_basis_points");
        assert_eq!(values(&curves), vec![vec![2549, 2549], vec![7500, 7500]]);
        assert_eq!(
            curves[0].1.keyframes[1].interpolation,
            KeyframeInterpolation::Hold,
            "a lost subject keeps the window where it was"
        );
        assert!(bake(&windows, 0, Some(2), &samples).is_err());
        assert!(
            bake(&windows, 0, None, &samples)
                .unwrap_err()
                .contains("holds windows")
        );
        windows.effects[0]
            .keyframes
            .insert("window_count".into(), automation(&[(0, 2), (8, 1)]));
        assert!(bake(&windows, 0, Some(1), &samples).is_err());
        assert!(bake(&windows, 0, Some(0), &samples).is_ok());
        // The single shape is not offered while keys bring windows in.
        let mut keyed = clip(vec![mask(0)]);
        keyed.effects[0]
            .keyframes
            .insert("window_count".into(), automation(&[(0, 0), (8, 1)]));
        assert_eq!(targets(&keyed, TimeCode(5)), []);
        windows.effects.push(effect_mask(2));
        assert!(
            bake(&windows, 0, Some(0), &samples)
                .unwrap_err()
                .contains("shadows")
        );
    }

    fn effect_mask(id: u64) -> Effect {
        effect(id, "mask", &[])
    }

    #[test]
    fn changes_between_samples_are_refused_but_disabled_transforms_are_ignored() {
        let mut transform = effect(1, "transform", &[]);
        transform.keyframes.insert(
            "x_basis_points".into(),
            automation(&[(5, 0), (10, 1000), (15, 0)]),
        );
        let mut clip = clip(vec![transform, effect(2, "mask", &[])]);
        let samples = [
            sample(45, [5000, 5000], false),
            sample(55, [5000, 5000], false),
        ];
        assert!(
            bake(&clip, 1, None, &samples)
                .unwrap_err()
                .contains("transform changes")
        );
        clip.effects[0].enabled = false;
        assert_eq!(
            values(&bake(&clip, 1, None, &samples).unwrap()),
            vec![vec![50, 50], vec![50, 50]]
        );
        clip.effects[0].enabled_curve = Some(automation(&[(5, 0), (10, 1), (15, 0)]));
        assert!(bake(&clip, 1, None, &samples).is_err());
    }

    #[test]
    fn matte_deactivation_and_mask_shadowing_between_samples_are_refused() {
        let samples = [
            sample(45, [5000, 5000], false),
            sample(55, [5000, 5000], false),
        ];
        for (name, off, on) in [
            ("matte_enabled", 0, 1),
            ("matte_window_count", 0, 1),
            ("matte_mix_basis_points", 0, 10_000),
        ] {
            let mut node = matte(1, "primary_correction", 1);
            node.keyframes
                .insert(name.into(), automation(&[(5, on), (10, off), (15, on)]));
            let clip = clip(vec![node]);
            assert!(bake(&clip, 0, Some(0), &samples).is_err());
        }
        let mut later = effect(2, "mask", &[]);
        later.enabled_curve = Some(automation(&[(5, 0), (10, 1), (15, 0)]));
        let clip = clip(vec![effect(1, "mask", &[]), later]);
        assert!(
            bake(&clip, 0, None, &samples)
                .unwrap_err()
                .contains("shadows")
        );
    }

    #[test]
    fn mask_bounds_are_not_clamped_and_matte_uses_its_wider_descriptor_bounds() {
        let clip = clip(vec![
            effect(1, "transform", &[("scale_percent", 50)]),
            effect(2, "mask", &[]),
            matte(3, "primary_correction", 1),
        ]);
        let samples = [sample(45, [0, 5000], false)];
        assert!(bake(&clip, 1, None, &samples).is_err());
        assert_eq!(
            values(&bake(&clip, 2, Some(0), &samples).unwrap()),
            vec![vec![-5000], vec![5000]]
        );
        let mut clip = clip;
        clip.effects[0]
            .parameters
            .insert("scale_percent".into(), ParamValue::Integer(10));
        assert!(bake(&clip, 2, Some(0), &samples).is_err());
    }

    #[test]
    fn a_pin_between_samples_prevents_a_bake_only_while_active() {
        let mut pin = effect(2, "corner_pin", &[("tl_x", 60_000)]);
        pin.enabled_curve = Some(automation(&[(5, 0), (10, 1), (15, 0)]));
        let clip = clip(vec![effect(1, "mask", &[]), pin]);
        let samples = [45, 55].map(|at| sample(at, [5000, 5000], false));
        assert!(
            bake(&clip, 0, None, &samples)
                .unwrap_err()
                .contains("corner pin")
        );
        assert!(bake(&clip, 0, None, &samples[1..]).is_ok());
    }

    #[test]
    fn spatial_transitions_are_refused_until_their_final_frame() {
        let mut clip = clip(vec![effect(1, "mask", &[])]);
        clip.transition_in = Some(kinewright_core::Transition {
            name: "slide_left".into(),
            duration: TimeCode(10),
        });
        assert!(
            bake(&clip, 0, None, &[sample(45, [5000, 5000], false)])
                .unwrap_err()
                .contains("spatial transition")
        );
        assert!(bake(&clip, 0, None, &[sample(49, [5000, 5000], false)]).is_ok());
    }
}
