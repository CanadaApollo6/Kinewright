use std::collections::BTreeMap;

use kinewright_core::{
    AutomationCurve, ClipId, Document, Effect, EffectId, Keyframe, KeyframeInterpolation,
    MASK_MOTION_IDENTITY, MASK_MOTION_NAMES, MASK_PATH_KNOT_LIMIT, MaskPathKnot, OpError,
    Operation, ParamValue, SolidColor, TimeCode, Track, TrackId, TrackKind, effect_descriptor,
    is_hold_only_parameter, mask_motion, mask_path, mask_path_parameter_names,
    mask_window_conversion,
};

const CLIP: ClipId = ClipId(1);
const LENGTH: TimeCode = TimeCode(120);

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
            duration: LENGTH,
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

const fn knot(point: [i64; 2], handle_in: [i64; 2], handle_out: [i64; 2]) -> MaskPathKnot {
    MaskPathKnot {
        point,
        handle_in,
        handle_out,
    }
}

const ELLIPSE: [MaskPathKnot; 4] = [
    knot([0, -10_000], [-5_523, -10_000], [5_523, -10_000]),
    knot([10_000, 0], [10_000, -5_523], [10_000, 5_523]),
    knot([0, 10_000], [5_523, 10_000], [-5_523, 10_000]),
    knot([-10_000, 0], [-10_000, 5_523], [-10_000, -5_523]),
];

#[test]
fn a_mask_appends_its_path_controls_in_order() {
    let descriptor = effect_descriptor("mask").unwrap();
    let shape = descriptor.parameter("shape_token").unwrap();
    assert_eq!((shape.min, shape.max, shape.neutral), (1, 3, 1));
    assert_eq!(MASK_PATH_KNOT_LIMIT, 12);
    assert_eq!(descriptor.parameters.len(), 41 + 1 + 12 * 6 + 8);
    let count = &descriptor.parameters[41];
    assert_eq!(
        (count.name, count.min, count.max, count.neutral),
        ("path_count", 3, 12, 4)
    );
    assert!(is_hold_only_parameter("mask", "path_count"));
    let mut expected = Vec::new();
    for index in 0..12 {
        for suffix in ["x", "y", "in_x", "in_y", "out_x", "out_y"] {
            expected.push(format!("path{index}_{suffix}"));
        }
    }
    let appended = &descriptor.parameters[42..114];
    assert_eq!(
        appended.iter().map(|p| p.name).collect::<Vec<_>>(),
        expected
    );
    for parameter in appended {
        assert_eq!((parameter.min, parameter.max), (-40_000, 40_000));
        assert!(!is_hold_only_parameter("mask", parameter.name));
    }
    let listed: Vec<_> = (0..12)
        .flat_map(|index| *mask_path_parameter_names(index).unwrap())
        .collect();
    assert_eq!(listed, expected);
    assert!(mask_path_parameter_names(12).is_none());
}

#[test]
fn an_untouched_path_is_a_clockwise_ellipse_from_the_top() {
    assert_eq!(
        mask_path(&mask(&[("shape_token", 3)])),
        Some(ELLIPSE.to_vec())
    );
    let all = mask_path(&mask(&[("shape_token", 3), ("path_count", 12)])).unwrap();
    assert_eq!(all[..4], ELLIPSE);
    assert_eq!(all[4..], [knot([0, 0], [0, 0], [0, 0]); 8]);
}

#[test]
fn a_mask_reads_its_path_only_while_it_draws_one() {
    assert_eq!(mask_path(&mask(&[])), None);
    assert_eq!(mask_path(&mask(&[("shape_token", 2)])), None);
    assert_eq!(
        mask_path(&mask(&[("shape_token", 3), ("window_count", 1)])),
        None
    );
    let knots = mask_path(&mask(&[
        ("shape_token", 3),
        ("path_count", 3),
        ("path1_x", 40_000),
        ("path1_in_y", -40_000),
        ("path2_out_x", 17),
    ]))
    .unwrap();
    assert_eq!(knots.len(), 3);
    assert_eq!(knots[1].point, [40_000, 0]);
    assert_eq!(knots[1].handle_in, [10_000, -40_000]);
    assert_eq!(knots[2].handle_out, [17, 10_000]);
}

#[test]
fn path_coordinates_move_with_keys_and_its_count_holds() {
    let linear = KeyframeInterpolation::Linear;
    let mut document = document(mask(&[("shape_token", 3)]));
    for (name, value) in [("path0_y", -40_001), ("path11_out_y", 40_001)] {
        assert!(set(name, value).apply(&mut document).is_err(), "{name}");
    }
    for count in [2, 13] {
        assert!(set("path_count", count).apply(&mut document).is_err());
    }
    assert!(matches!(
        set_keys("path_count", keys(&[(0, 4), (9, 5)], linear)).apply(&mut document),
        Err(OpError::NonHoldKeyframeParameter { .. })
    ));
    set_keys(
        "path_count",
        keys(&[(0, 4), (9, 5)], KeyframeInterpolation::Hold),
    )
    .apply(&mut document)
    .unwrap();
    set_keys("path0_x", keys(&[(0, -2_000), (10, 2_000)], linear))
        .apply(&mut document)
        .unwrap();
    let at = |frame| mask_path(&effect(&document).evaluated_at(TimeCode(frame))).unwrap();
    assert_eq!((at(0).len(), at(8).len(), at(9).len()), (4, 4, 5));
    assert_eq!(at(5)[0].point, [0, -10_000]);
    assert_eq!(at(10)[0].point, [2_000, -10_000]);
    document.validate().unwrap();
}

#[test]
fn a_path_is_never_turned_into_a_window() {
    let hold = KeyframeInterpolation::Hold;
    let stored = document(mask(&[("shape_token", 3), ("path0_x", 100)]));
    assert!(mask_window_conversion(CLIP, effect(&stored), LENGTH).is_empty());
    let mut keyed = document(mask(&[]));
    set_keys("shape_token", keys(&[(0, 1), (9, 3)], hold))
        .apply(&mut keyed)
        .unwrap();
    assert!(mask_window_conversion(CLIP, effect(&keyed), LENGTH).is_empty());
    let mut plain = document(mask(&[("shape_token", 2), ("path0_x", 100)]));
    for operation in mask_window_conversion(CLIP, effect(&plain), LENGTH) {
        operation.apply(&mut plain).unwrap();
    }
    assert_eq!(
        effect(&plain).static_integer_parameter("path0_x"),
        Some(100)
    );
    assert_eq!(
        effect(&plain).static_integer_parameter("window_count"),
        Some(1)
    );
}

#[test]
fn tracked_motion_follows_the_path_controls() {
    let appended = &effect_descriptor("mask").unwrap().parameters[114..];
    assert_eq!(
        appended.iter().map(|p| p.name).collect::<Vec<_>>(),
        MASK_MOTION_NAMES
    );
    assert_eq!(
        appended.iter().map(|p| p.neutral).collect::<Vec<_>>(),
        MASK_MOTION_IDENTITY
    );
    for parameter in appended {
        let most = 1_000_000;
        assert_eq!((parameter.min, parameter.max), (-most, most));
        assert!(!is_hold_only_parameter("mask", parameter.name));
    }
}

#[test]
fn tracked_motion_reads_stored_keyed_and_missing_values() {
    assert_eq!(mask_motion(&mask(&[])), MASK_MOTION_IDENTITY);
    assert_eq!(
        mask_motion(&mask(&[("mask_tx", 2_000_000), ("mask_py", -7)])),
        [1_000_000, 0, 62_500, 0, 0, 62_500, 0, -7]
    );
    let mut document = document(mask(&[]));
    assert!(set("mask_tx", 1_000_001).apply(&mut document).is_err());
    assert!(set("mask_xy", -1_000_001).apply(&mut document).is_err());
    set_keys(
        "mask_xx",
        keys(&[(0, 62_500), (10, 125_000)], KeyframeInterpolation::Linear),
    )
    .apply(&mut document)
    .unwrap();
    let halfway = effect(&document).evaluated_at(TimeCode(5));
    assert_eq!(mask_motion(&halfway)[2], 93_750);
    document.validate().unwrap();
}

#[test]
fn a_moving_mask_is_never_turned_into_a_window() {
    let stored = document(mask(&[("mask_tx", 1)]));
    assert!(mask_window_conversion(CLIP, effect(&stored), LENGTH).is_empty());
    let mut keyed = document(mask(&[]));
    set_keys(
        "mask_px",
        keys(&[(0, 0), (9, 5)], KeyframeInterpolation::Linear),
    )
    .apply(&mut keyed)
    .unwrap();
    assert!(mask_window_conversion(CLIP, effect(&keyed), LENGTH).is_empty());
    let still = document(mask(&[("mask_xx", 62_500)]));
    assert!(!mask_window_conversion(CLIP, effect(&still), LENGTH).is_empty());
}
