//! Masks that hold several windows: stored parameters, the switch from a
//! single shape, and the links that keep a window in place.

use std::collections::BTreeMap;

use kinewright_core::{
    AutomationCurve, ClipId, Document, Effect, EffectId, Keyframe, KeyframeInterpolation,
    MAIN_TIMELINE, MATTE_WINDOW_LIMIT, MotionFollower, MotionSample, MotionTarget, MotionTrack,
    OpError, Operation, ParamValue, ProtectedFrames, SolidColor, TimeCode, Track, TrackId,
    TrackKind, TrackMotion, effect_descriptor, is_hold_only_parameter, mask_window_conversion,
    mask_window_parameter_names, mask_windows, matte_window_parameters,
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

#[test]
fn mask_windows_share_the_colour_windows_bounds_and_neutrals() {
    let descriptor = effect_descriptor("mask").unwrap();
    assert_eq!(descriptor.parameters.len(), 114);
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
            for operation in mask_window_conversion(CLIP, effect(&document), LENGTH) {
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
            assert!(mask_window_conversion(CLIP, effect(&document), LENGTH).is_empty());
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
    for operation in mask_window_conversion(CLIP, &before, LENGTH) {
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

fn convert(document: &mut Document) {
    for operation in mask_window_conversion(CLIP, effect(document), LENGTH) {
        operation.apply(document).unwrap();
    }
}

/// How far the edges of the window stand from those of the single shape, at
/// most, over the whole clip. In thousandths of a percent of the picture.
fn furthest_edge(before: &Effect, after: &Effect) -> i64 {
    let mut most = 0;
    for frame in 0..LENGTH.0 {
        let at = TimeCode(frame);
        let old = |name| before.integer_parameter_at(name, at).unwrap();
        let window = mask_windows(&after.evaluated_at(at)).unwrap().windows[0];
        for (percent, half) in [
            (old("width_percent"), window.half_width_bp),
            (old("height_percent"), window.half_height_bp),
        ] {
            let single = single_edge(percent, old("feather_percent"));
            let now = window_edge(half, window.feather_bp);
            for edge in 0..2 {
                most = most.max((now[edge] - single[edge]).abs());
            }
        }
    }
    most
}

fn eased() -> [KeyframeInterpolation; 6] {
    [
        KeyframeInterpolation::Hold,
        KeyframeInterpolation::Linear,
        KeyframeInterpolation::EaseInOut,
        KeyframeInterpolation::EaseIn,
        KeyframeInterpolation::EaseOut,
        KeyframeInterpolation::Bezier {
            x1: 220,
            y1: 10,
            x2: 30,
            y2: 250,
        },
    ]
}

#[test]
fn a_window_keeps_the_edge_while_the_size_and_the_feather_move() {
    let (mut most, mut most_keys) = (0, 0);
    for size in eased() {
        for feather in eased() {
            let mut document = document(mask(&[]));
            for (name, curve) in [
                ("width_percent", keys(&[(0, 80), (100, 20)], size)),
                (
                    "height_percent",
                    keys(&[(10, 10), (55, 100), (90, 40)], feather),
                ),
                (
                    "feather_percent",
                    keys(&[(0, 0), (30, 100), (70, 15), (110, 60)], feather),
                ),
            ] {
                set_keys(name, curve).apply(&mut document).unwrap();
            }
            let before = effect(&document).clone();
            convert(&mut document);
            let after = effect(&document);
            let far = furthest_edge(&before, after);
            // While it moves, the shape itself is up to a quarter of a percent
            // from where its keys put it: it draws whole percents.
            assert!(far <= 600, "{size:?} with {feather:?}: {far}");
            most = most.max(far);
            let count: usize = (after.keyframes.values())
                .map(|curve| curve.keyframes.len())
                .max()
                .unwrap();
            most_keys = most_keys.max(count);
            assert!(count <= 60, "{size:?} with {feather:?}: {count} keys");
        }
    }
    println!("furthest edge: {most} thousandths of a percent, most keys: {most_keys}");
}

/// The review's case: the feather's keys lie between those of a size that
/// stands still.
#[test]
fn a_window_follows_feather_keys_the_size_does_not_have() {
    let mut document = document(mask(&[]));
    let linear = KeyframeInterpolation::Linear;
    for (name, values) in [
        ("width_percent", vec![(0, 80), (100, 80)]),
        ("height_percent", vec![(0, 80), (100, 80)]),
        ("feather_percent", vec![(0, 0), (30, 100), (100, 0)]),
    ] {
        set_keys(name, keys(&values, linear))
            .apply(&mut document)
            .unwrap();
    }
    let before = effect(&document).clone();
    convert(&mut document);
    let after = effect(&document);
    let width = &after.keyframes["window0_half_width_basis_points"];
    assert_eq!(width.value_at(TimeCode(30)), Some(3_000));
    assert!(furthest_edge(&before, after) <= 250);
}

/// Keys that nothing pulls apart keep their places, easing and fit to the
/// clip's length. Added keys are fitted to the clip as it is now.
#[test]
fn converted_keys_keep_their_timing() {
    let fitted = |values: &[(i64, i64)]| {
        let mut curve = keys(values, KeyframeInterpolation::EaseInOut);
        curve
            .fit_motion(ProtectedFrames { intro: 5, outro: 5 }, TimeCode(60), LENGTH)
            .unwrap();
        curve
    };
    let mut document = document(mask(&[("feather_percent", 20)]));
    let width = fitted(&[(0, 20), (30, 90), (59, 40)]);
    set_keys("width_percent", width.clone())
        .apply(&mut document)
        .unwrap();
    let single = document.clone();
    convert(&mut document);
    let moved = &effect(&document).keyframes["window0_half_width_basis_points"];
    assert_eq!(moved.motion, width.motion);
    for (now, before) in moved.keyframes.iter().zip(&width.keyframes) {
        assert_eq!(
            (now.at, now.interpolation),
            (before.at, before.interpolation)
        );
    }
    let mut document = single;
    set_keys("feather_percent", fitted(&[(0, 0), (20, 100), (59, 0)]))
        .apply(&mut document)
        .unwrap();
    convert(&mut document);
    let merged = &effect(&document).keyframes["window0_half_width_basis_points"];
    assert_eq!(
        merged.motion.as_ref().unwrap().protected(),
        ProtectedFrames { intro: 5, outro: 5 }
    );
    document.validate().unwrap();
}

/// The window values a mask still stores, by value or by keys.
fn window_values(effect: &Effect) -> Vec<&str> {
    (effect.parameters.keys())
        .chain(effect.keyframes.keys())
        .map(String::as_str)
        .filter(|name| {
            *name == "combine_token" || (name.starts_with("window") && *name != "window_count")
        })
        .collect()
}

/// A mask of two windows with values on both, one of them keyed.
fn two_windows() -> Document {
    let mut document = document(mask(&[("window_count", 2), ("width_percent", 40)]));
    for (name, value) in [
        ("window0_invert", 1),
        ("window1_rotation_centidegrees", 4_500),
        ("combine_token", 1),
    ] {
        set(name, value).apply(&mut document).unwrap();
    }
    let moving = keys(&[(0, 100), (9, 900)], KeyframeInterpolation::Linear);
    set_keys("window1_center_x_basis_points", moving)
        .apply(&mut document)
        .unwrap();
    document
}

fn key_edit(at: i64, value: Option<i64>) -> Operation {
    let (clip, effect, name) = (CLIP, EffectId(1), "window_count".to_owned());
    match value {
        Some(value) => Operation::UpsertEffectKeyframe {
            clip,
            effect,
            name,
            key: keys(&[(at, value)], KeyframeInterpolation::Hold).keyframes[0],
        },
        None => Operation::RemoveEffectKeyframe {
            clip,
            effect,
            name,
            at: TimeCode(at),
        },
    }
}

/// Whichever edit takes the last window away takes its values along, so the
/// mask can be added again and new windows start clean.
#[test]
fn the_last_window_takes_every_window_value_with_it() {
    let hold = KeyframeInterpolation::Hold;
    let clear = Operation::ClearEffectKeyframes {
        clip: CLIP,
        effect: EffectId(1),
        name: "window_count".into(),
    };
    for (way, last) in [
        // A count of 0 with no keys, then the ways keys can end at 0.
        (vec![], set("window_count", 0)),
        (
            vec![
                set_keys("window_count", keys(&[(0, 2)], hold)),
                set("window_count", 0),
            ],
            clear,
        ),
        (
            vec![
                set_keys("window_count", keys(&[(0, 2)], hold)),
                set("window_count", 0),
            ],
            set_keys("window_count", keys(&[(0, 0), (9, 0)], hold)),
        ),
        (
            vec![
                set_keys("window_count", keys(&[(4, 1)], hold)),
                set("window_count", 0),
            ],
            key_edit(4, Some(0)),
        ),
        (
            vec![
                set_keys("window_count", keys(&[(0, 0), (4, 1)], hold)),
                set("window_count", 0),
            ],
            key_edit(4, None),
        ),
        (
            vec![set_keys("window_count", keys(&[(0, 0)], hold))],
            key_edit(0, None),
        ),
    ] {
        let mut document = two_windows();
        for operation in &way {
            operation.apply(&mut document).unwrap();
            // While a value or a key shows a window, they all stay.
            assert_eq!(window_values(effect(&document)).len(), 4, "{operation:?}");
        }
        last.apply(&mut document).unwrap();
        let bare = effect(&document).clone();
        assert_eq!(window_values(&bare), Vec::<&str>::new(), "{last:?}");
        assert_eq!(bare.static_integer_parameter("width_percent"), Some(40));
        let mut other = self::document(mask(&[]));
        let again = Effect {
            id: EffectId(2),
            ..bare
        };
        Operation::AddEffect {
            clip: CLIP,
            effect: again,
        }
        .apply(&mut other)
        .unwrap();
    }
}

/// A project can hold window values its mask never shows. They change nothing
/// until windows appear, and then they are gone, all four windows' alike.
#[test]
fn windows_never_start_with_values_left_behind() {
    let left_behind = {
        let mut document = document(mask(&[("width_percent", 40)]));
        let mask = &mut document.tracks[0].clips[0].effects[0];
        for name in [
            "window0_rotation_centidegrees",
            "window1_invert",
            "window3_feather_basis_points",
            "combine_token",
        ] {
            mask.parameters.insert(name.into(), ParamValue::Integer(1));
            let curve = keys(&[(0, 1)], KeyframeInterpolation::Hold);
            mask.keyframes.insert(name.into(), curve);
        }
        document.validate().unwrap();
        document
    };
    assert_eq!(mask_windows(effect(&left_behind)), None);
    let raise = keys(&[(0, 0), (9, 4)], KeyframeInterpolation::Hold);
    for raised in [set("window_count", 4), set_keys("window_count", raise)] {
        let mut document = left_behind.clone();
        raised.apply(&mut document).unwrap();
        assert_eq!(window_values(effect(&document)), Vec::<&str>::new());
    }
    let mut document = left_behind;
    convert(&mut document);
    let left: Vec<_> = (window_values(effect(&document)).into_iter())
        .filter(|name| !name.starts_with("window0_"))
        .collect();
    assert_eq!(left, Vec::<&str>::new());
    let window = mask_windows(effect(&document)).unwrap().windows[0];
    assert_eq!((window.rotation_cd, window.half_width_bp), (0, 2_000));
}

/// A track holds on to its window: no edit that would take it away is made,
/// and the values stay as they were.
#[test]
fn a_followed_window_and_its_values_stay() {
    let mut document = two_windows();
    follow(MotionTarget::MaskWindow { window: 1 })
        .apply(&mut document)
        .unwrap();
    let hold = KeyframeInterpolation::Hold;
    // Keys may hide it, the count beneath them keeps it.
    set_keys("window_count", keys(&[(4, 0)], hold))
        .apply(&mut document)
        .unwrap();
    let linked = document.clone();
    for operation in [set("window_count", 0), key_edit(4, None)] {
        assert_eq!(
            operation.apply(&mut document),
            Err(OpError::LinkedColourWindows)
        );
        assert_eq!(document, linked);
    }
}

/// No edit stores a window's value on a mask that shows none.
#[test]
fn a_mask_without_windows_takes_no_window_values() {
    let hold = KeyframeInterpolation::Hold;
    let name = "window0_center_x_basis_points";
    let refused = |name: &str| {
        Err(OpError::MaskHasNoWindows {
            name: name.to_owned(),
        })
    };
    let mut single = document(mask(&[]));
    let untouched = single.clone();
    let key = Keyframe {
        at: TimeCode(3),
        value: 1,
        interpolation: hold,
        tangent_in: 0,
        tangent_out: 0,
    };
    for operation in [
        set(name, 1),
        set_keys(name, keys(&[(0, 1)], hold)),
        Operation::UpsertEffectKeyframe {
            clip: CLIP,
            effect: EffectId(1),
            name: name.into(),
            key,
        },
        Operation::AddEffect {
            clip: CLIP,
            effect: Effect {
                id: EffectId(2),
                ..mask(&[(name, 1)])
            },
        },
    ] {
        assert_eq!(operation.apply(&mut single), refused(name));
    }
    assert_eq!(
        set("combine_token", 1).apply(&mut single),
        refused("combine_token")
    );
    assert_eq!(single, untouched);
    // Keyed windows are windows.
    set_keys("window_count", keys(&[(0, 0), (9, 2)], hold))
        .apply(&mut single)
        .unwrap();
    set(name, 1).apply(&mut single).unwrap();
}

/// Copying a mask over another never leaves window values nothing shows.
#[test]
fn a_copied_mask_brings_no_window_values_it_does_not_show() {
    let hold = KeyframeInterpolation::Hold;
    let mut document = document(mask(&[("width_percent", 40)]));
    let add = Operation::AddSolidClip {
        track: TrackId(1),
        timeline_start: LENGTH,
        duration: LENGTH,
        color: SolidColor { r: 9, g: 9, b: 9 },
    };
    add.apply(&mut document).unwrap();
    let windowed = Operation::AddEffect {
        clip: ClipId(2),
        effect: mask(&[("window_count", 1)]),
    };
    windowed.apply(&mut document).unwrap();
    let name = "window0_center_x_basis_points";
    Operation::SetEffectKeyframes {
        clip: ClipId(2),
        effect: EffectId(1),
        name: name.into(),
        curve: keys(&[(0, 10), (9, 90)], hold),
    }
    .apply(&mut document)
    .unwrap();
    Operation::CopyClipAttributes {
        from_clip: CLIP,
        to_clip: ClipId(2),
        names: None,
        include_keyframes: false,
    }
    .apply(&mut document)
    .unwrap();
    let copied = &document.clip(ClipId(2)).unwrap().effects[0];
    assert!(copied.keyframes.is_empty(), "{copied:?}");
    assert_eq!(copied.parameters, effect(&document).parameters);

    // Keys a mask held without showing them stay hidden under copied windows.
    let hidden = &mut document.tracks[0].clips[1].effects[0];
    (hidden.keyframes).insert(name.into(), keys(&[(0, 10)], hold));
    set("window_count", 1).apply(&mut document).unwrap();
    Operation::CopyClipAttributes {
        from_clip: CLIP,
        to_clip: ClipId(2),
        names: None,
        include_keyframes: false,
    }
    .apply(&mut document)
    .unwrap();
    let copied = &document.clip(ClipId(2)).unwrap().effects[0];
    assert_eq!(copied.static_integer_parameter("window_count"), Some(1));
    assert!(copied.keyframes.is_empty(), "{copied:?}");
}

#[test]
fn a_followed_single_shape_gets_no_windows() {
    let hold = KeyframeInterpolation::Hold;
    let mut document = document(mask(&[]));
    Operation::AddSolidClip {
        track: TrackId(1),
        timeline_start: LENGTH,
        duration: LENGTH,
        color: SolidColor { r: 9, g: 9, b: 9 },
    }
    .apply(&mut document)
    .unwrap();
    let mut keyed = mask(&[]);
    keyed
        .keyframes
        .insert("window_count".into(), keys(&[(0, 2)], hold));
    Operation::AddEffect {
        clip: ClipId(2),
        effect: keyed,
    }
    .apply(&mut document)
    .unwrap();
    follow(MotionTarget::Mask).apply(&mut document).unwrap();
    let linked = document.clone();
    for operation in [
        set("window_count", 1),
        set_keys("window_count", keys(&[(0, 0), (9, 1)], hold)),
        Operation::CopyClipAttributes {
            from_clip: ClipId(2),
            to_clip: CLIP,
            names: None,
            include_keyframes: true,
        },
    ] {
        assert_eq!(
            operation.apply(&mut document),
            Err(OpError::LinkedColourWindows)
        );
    }
    assert_eq!(document, linked);
    // A mask whose keys show windows is not a single shape to follow.
    let mut other = linked.clone();
    other.motion_tracks.clear();
    set_keys("window_count", keys(&[(0, 0), (9, 1)], hold))
        .apply(&mut other)
        .unwrap();
    assert!(follow(MotionTarget::Mask).apply(&mut other).is_err());
}

#[test]
fn copied_values_cannot_uncover_a_rotation_hidden_in_the_source() {
    let mut doc = document(mask(&[("width_percent", 40)]));
    let destination = ClipId(2);
    let count = keys(&[(0, 0), (10, 1)], KeyframeInterpolation::Hold);
    let mut target = mask(&[]);
    target
        .keyframes
        .insert("window_count".into(), count.clone());
    Operation::AddSolidClip {
        track: TrackId(1),
        timeline_start: LENGTH,
        duration: LENGTH,
        color: SolidColor { r: 9, g: 9, b: 9 },
    }
    .apply(&mut doc)
    .unwrap();
    Operation::AddEffect {
        clip: destination,
        effect: target,
    }
    .apply(&mut doc)
    .unwrap();

    // A single shape can still have dormant values in a saved file.
    let name = "window0_rotation_centidegrees";
    doc.tracks[0].clips[0].effects[0]
        .parameters
        .insert(name.into(), ParamValue::Integer(4500));
    doc.validate().unwrap();
    let source = effect(&doc).clone();
    Operation::CopyClipAttributes {
        from_clip: CLIP,
        to_clip: destination,
        names: None,
        include_keyframes: false,
    }
    .apply(&mut doc)
    .unwrap();
    assert_eq!(effect(&doc), &source);
    let copied = &doc.clip(destination).unwrap().effects[0];
    assert_eq!(copied.static_integer_parameter("width_percent"), Some(40));
    assert_eq!(copied.keyframes["window_count"], count);
    assert_eq!(copied.static_integer_parameter(name), None);
}
