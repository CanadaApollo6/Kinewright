//! Masks that hold several windows: stored parameters, the switch from a
//! single shape, and the links that keep a window in place.

use std::collections::BTreeMap;

use kinewright_core::{
    AutomationCurve, ClipId, Document, Effect, EffectId, Keyframe, KeyframeInterpolation,
    MAIN_TIMELINE, MATTE_WINDOW_LIMIT, MotionFollower, MotionSample, MotionTarget, MotionTrack,
    OpError, Operation, ParamValue, SolidColor, TimeCode, Track, TrackId, TrackKind, TrackMotion,
    effect_descriptor, is_hold_only_parameter, mask_window_conversion, mask_window_parameter_names,
    mask_windows, matte_window_parameters,
};

const CLIP: ClipId = ClipId(1);

fn mask(parameters: &[(&str, i64)]) -> Effect {
    Effect {
        id: EffectId(1),
        name: "mask".into(),
        parameters: parameters
            .iter()
            .map(|&(name, value)| (name.into(), ParamValue::Integer(value)))
            .collect(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn document(effect: Effect) -> Document {
    let mut document = Document::default();
    for operation in [
        Operation::AddTrack {
            track: Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            },
        },
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            color: SolidColor { r: 9, g: 9, b: 9 },
        },
        Operation::AddEffect { clip: CLIP, effect },
    ] {
        operation.apply(&mut document).unwrap();
    }
    document
}

fn keys(values: &[(i64, i64)], interpolation: KeyframeInterpolation) -> AutomationCurve {
    AutomationCurve {
        keyframes: values
            .iter()
            .map(|&(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
        motion: None,
    }
}

fn set(name: &str, value: i64) -> Operation {
    Operation::SetEffectParam {
        clip: CLIP,
        effect: EffectId(1),
        name: name.into(),
        value: ParamValue::Integer(value),
    }
}

fn set_keys(name: &str, curve: AutomationCurve) -> Operation {
    Operation::SetEffectKeyframes {
        clip: CLIP,
        effect: EffectId(1),
        name: name.into(),
        curve,
    }
}

fn effect(document: &Document) -> &Effect {
    &document.clip(CLIP).unwrap().effects[0]
}

#[test]
fn mask_windows_share_the_colour_windows_bounds_and_neutrals() {
    let descriptor = effect_descriptor("mask").unwrap();
    assert_eq!(descriptor.parameters.len(), 41);
    for window in 0..MATTE_WINDOW_LIMIT {
        let names = mask_window_parameter_names(window).unwrap();
        for (name, colour) in names.iter().zip(matte_window_parameters(window).unwrap()) {
            let own = descriptor.parameter(name).unwrap();
            assert_eq!(format!("matte_{name}"), colour.name);
            assert_eq!(
                (own.min, own.max, own.neutral),
                (colour.min, colour.max, colour.neutral)
            );
            assert_eq!(
                is_hold_only_parameter("mask", name),
                name.ends_with("shape_token") || name.ends_with("invert"),
            );
        }
    }
    assert!(mask_window_parameter_names(MATTE_WINDOW_LIMIT).is_none());
    assert!(is_hold_only_parameter("mask", "window_count"));
    assert!(is_hold_only_parameter("mask", "combine_token"));
    assert!(!is_hold_only_parameter("mask", "center_x_percent"));
}

#[test]
fn a_mask_reads_its_windows_only_while_it_has_some() {
    assert_eq!(mask_windows(&mask(&[("width_percent", 40)])), None);
    let params = mask_windows(&mask(&[
        ("window_count", 2),
        ("combine_token", 1),
        ("invert", 1),
        ("window1_shape_token", 2),
        ("window1_rotation_centidegrees", -4_500),
        ("window1_invert", 1),
    ]))
    .unwrap();
    assert_eq!(params.window_count, 2);
    assert!(params.intersects() && params.is_inverted() && params.has_matte());
    let turned = params.window(1).unwrap();
    assert!(turned.is_ellipse() && turned.is_inverted());
    assert_eq!(turned.rotation_cd, -4_500);
    assert_eq!(turned.half_width_bp, 2_500);
}

#[test]
fn bad_window_values_and_moving_switches_are_refused() {
    let mut document = document(mask(&[("window_count", 1)]));
    for (name, value) in [
        ("window_count", 5),
        ("combine_token", 2),
        ("window0_half_width_basis_points", 0),
        ("window3_center_y_basis_points", 20_001),
        ("window4_center_y_basis_points", 0),
    ] {
        assert!(set(name, value).apply(&mut document).is_err(), "{name}");
    }
    for name in ["window_count", "combine_token", "window0_invert"] {
        assert!(matches!(
            set_keys(name, keys(&[(0, 0), (9, 1)], KeyframeInterpolation::Linear))
                .apply(&mut document),
            Err(OpError::NonHoldKeyframeParameter { .. })
        ));
        set_keys(name, keys(&[(0, 0), (9, 1)], KeyframeInterpolation::Hold))
            .apply(&mut document)
            .unwrap();
    }
}

/// Where the falling edge of a single shape starts and ends, in thousandths of
/// a percent of the picture from its centre.
fn single_edge(percent: i64, feather: i64) -> [i64; 2] {
    let half = percent * 500;
    [half - half * feather / 200, half]
}

fn window_edge(half: i64, feather: i64) -> [i64; 2] {
    [
        half * 10 - half * feather / 1_000,
        half * 10 + half * feather / 1_000,
    ]
}

#[test]
fn a_single_shape_becomes_a_window_with_the_same_edge() {
    for percent in [1, 7, 40, 100, 200] {
        for feather in [0, 1, 25, 60, 100] {
            let mut document = document(mask(&[
                ("shape_token", 2),
                ("center_x_percent", 25),
                ("width_percent", percent),
                ("height_percent", 80),
                ("feather_percent", feather),
                ("invert", 1),
            ]));
            for operation in mask_window_conversion(CLIP, effect(&document)) {
                operation.apply(&mut document).unwrap();
            }
            let params = mask_windows(effect(&document)).unwrap();
            let window = params.windows[0];
            assert!(params.is_inverted() && window.is_ellipse() && !window.is_inverted());
            assert_eq!(params.window_count, 1);
            assert_eq!((window.center_x_bp, window.center_y_bp), (2_500, 5_000));
            let edge = window_edge(window.half_width_bp, window.feather_bp);
            for (now, before) in edge.into_iter().zip(single_edge(percent, feather)) {
                assert!(
                    (now - before).abs() <= 11,
                    "{percent}% feathered {feather}%: {edge:?}"
                );
            }
            assert!(mask_window_conversion(CLIP, effect(&document)).is_empty());
        }
    }
}

#[test]
fn a_single_shape_hands_its_keys_to_the_window() {
    let mut document = document(mask(&[("width_percent", 50), ("feather_percent", 10)]));
    for (name, values) in [
        ("center_x_percent", [(0, 10), (20, 90)]),
        ("feather_percent", [(5, 0), (15, 100)]),
    ] {
        set_keys(name, keys(&values, KeyframeInterpolation::Linear))
            .apply(&mut document)
            .unwrap();
    }
    let before = effect(&document).clone();
    for operation in mask_window_conversion(CLIP, &before) {
        operation.apply(&mut document).unwrap();
    }
    let after = effect(&document);
    let mut moving: Vec<_> = after.keyframes.keys().map(String::as_str).collect();
    moving.sort_unstable();
    assert_eq!(
        moving,
        [
            "window0_center_x_basis_points",
            "window0_feather_basis_points",
            "window0_half_height_basis_points",
            "window0_half_width_basis_points",
        ]
    );
    for frame in 0..30 {
        let at = TimeCode(frame);
        let window = mask_windows(&after.evaluated_at(at)).unwrap().windows[0];
        let old = |name| before.integer_parameter_at(name, at).unwrap();
        assert!((window.center_x_bp - old("center_x_percent") * 100).abs() <= 50);
        // The size follows the feather, which the old shape cut inwards.
        let outer = window_edge(window.half_width_bp, 0)[1];
        let expected = 25_000 - 25_000 * old("feather_percent") / 400;
        assert!(
            (outer - expected).abs() <= 50,
            "{frame}: {outer} {expected}"
        );
    }
}

fn follow(target: MotionTarget) -> Operation {
    Operation::SetMotionTrack {
        name: "Subject".into(),
        track: Some(Box::new(MotionTrack {
            timeline: MAIN_TIMELINE,
            source_clip: Some(CLIP),
            source_signature: "b".repeat(64),
            center: [5_000, 5_000],
            box_size: [1_000, 1_000],
            step_frames: 10,
            corrections: Vec::new(),
            motion: TrackMotion::Position,
            samples: [0, 10]
                .map(|frame| MotionSample {
                    frame: TimeCode(frame),
                    center: [5_000, 5_000],
                    scale_basis_points: 10_000,
                    rotation_centidegrees: 0,
                    confidence: 10_000,
                    held: false,
                    pose_carried: false,
                    recovered: false,
                })
                .to_vec(),
            followers: vec![MotionFollower {
                clip: CLIP,
                effect: EffectId(1),
                target,
                signature: "a".repeat(64),
            }],
        })),
    }
}

#[test]
fn a_track_follows_one_window_and_keeps_it_from_being_removed() {
    let mut document = document(mask(&[("window_count", 2)]));
    for target in [
        MotionTarget::Mask,
        MotionTarget::MaskWindow { window: 2 },
        MotionTarget::MatteWindow { window: 0 },
    ] {
        assert!(follow(target).apply(&mut document).is_err(), "{target:?}");
    }
    follow(MotionTarget::MaskWindow { window: 1 })
        .apply(&mut document)
        .unwrap();
    assert_eq!(
        set("window_count", 1).apply(&mut document),
        Err(OpError::LinkedColourWindows)
    );
    set("window_count", 3).apply(&mut document).unwrap();
    let saved = serde_json::to_value(&document.motion_tracks["Subject"]).unwrap();
    assert_eq!(
        saved["followers"][0]["target"],
        serde_json::json!({"mask_window": {"window": 1}})
    );
}

#[test]
fn a_followed_single_shape_is_detached_before_it_holds_windows() {
    let mut document = document(mask(&[]));
    follow(MotionTarget::Mask).apply(&mut document).unwrap();
    assert_eq!(
        set("window_count", 1).apply(&mut document),
        Err(OpError::LinkedColourWindows)
    );
    assert_eq!(document.motion_tracks["Subject"].followers.len(), 1);
}
